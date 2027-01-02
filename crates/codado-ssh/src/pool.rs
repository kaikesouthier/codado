//! The connections. One per server and way of signing in; a few more only when more commands run
//! at once than the server allows on one.

use crate::config::Target;
use crate::secret::{Secret, SecretId};
use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse, Msg};
use russh::{Channel, MethodKind, MethodSet};
use russh::keys::{PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Clone, Debug)]
pub struct Limits {
    /// Commands at once on one connection (sshd's `MaxSessions` is 10 unless changed).
    pub per_connection: usize,
    /// Connections to one server.
    pub connections: usize,
    /// How long a command waits for a place before it gets a connection of its own.
    pub wait: Duration,
    /// A connection nobody used for this long is closed.
    pub idle: Duration,
    /// After this many refused sign-ins in a row nobody tries again for `pause`.
    pub refusals: u32,
    pub pause: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_connection: 8,
            connections: 4,
            wait: Duration::from_secs(30),
            idle: Duration::from_secs(300),
            refusals: 3,
            pause: Duration::from_secs(60),
        }
    }
}

/// Why a command does not run over a shared connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The real ssh may do it, or says better what is wrong.
    Fallback(String),
    /// The server refused the key or the password. Trying again only brings a block closer.
    /// `paused`: it was not even asked this time.
    Denied { why: String, paused: bool },
}

fn fallback(why: impl std::fmt::Display) -> Refusal {
    Refusal::Fallback(why.to_string())
}

/// Why a connection was not made.
enum NotMade {
    /// The server said no to what it was shown. `last`: the real program has nothing else to show.
    Refused { why: String, last: bool },
    Other(Refusal),
}

impl From<Refusal> for NotMade {
    fn from(r: Refusal) -> Self {
        Self::Other(r)
    }
}

/// What a command needs a place for.
#[derive(Clone, Copy)]
enum Way<'a> {
    Session,
    /// Through this server to another one.
    To(&'a str, u16),
}

struct Conn {
    handle: Handle<Checker>,
    /// The place on the jump host this connection goes through.
    _via: Option<Hold>,
    places: Arc<Semaphore>,
    /// Places taken or asked for.
    busy: AtomicUsize,
    used: Mutex<Instant>,
}

#[derive(Default)]
struct Server {
    conns: Mutex<Vec<Arc<Conn>>>,
    /// The server takes no more commands on a connection than this (learned).
    cap: Mutex<Option<usize>>,
    /// When it let the user in and then took no command at all.
    takes_none: Mutex<Option<Instant>>,
}

/// Who signs in where, and with what. The server counts refusals by this, whatever else two
/// commands differ in.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Who {
    host: String,
    port: u16,
    user: String,
    jump: Option<(String, u16)>,
    password: Option<SecretId>,
    keys: Vec<PathBuf>,
}

impl Who {
    fn of(t: &Target) -> Self {
        Self {
            host: t.host.to_lowercase(),
            port: t.port,
            user: t.user.clone(),
            jump: t.jump.as_ref().map(|j| (j.host.to_lowercase(), j.port)),
            password: t.password.clone(),
            keys: if t.password.is_some() { Vec::new() } else { t.keys.clone() },
        }
    }
}

#[derive(Default)]
struct Tries {
    /// Held while connecting: a server sees one sign-in at a time, however many agents ask.
    connecting: tokio::sync::Mutex<()>,
    refused: Mutex<(u32, Option<Instant>)>,
    /// When the keys were refused and the real program got its turn: it goes straight there for a while.
    passed_on: Mutex<Option<Instant>>,
}

/// A command's place on a connection.
pub struct Place {
    pub channel: Channel<Msg>,
    hold: Hold,
}

/// Keeps the place taken.
struct Hold {
    permit: Option<OwnedSemaphorePermit>,
    conn: Arc<Conn>,
}

impl Hold {
    fn take(conn: &Arc<Conn>) -> Option<Self> {
        let permit = conn.places.clone().try_acquire_owned().ok()?;
        conn.busy.fetch_add(1, SeqCst);
        Some(Self { permit: Some(permit), conn: conn.clone() })
    }

    fn alone(&self) -> bool {
        self.conn.busy.load(SeqCst) == 1
    }

    /// There is no such place.
    fn strike(mut self) {
        if let Some(p) = self.permit.take() {
            p.forget();
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.conn.busy.fetch_sub(1, SeqCst);
        *lock(&self.conn.used) = Instant::now();
    }
}

#[derive(Default)]
pub struct Pool {
    servers: Mutex<HashMap<Target, Arc<Server>>>,
    tries: Mutex<HashMap<Who, Arc<Tries>>>,
    pub limits: Limits,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn has_place(server: &Server) -> bool {
    lock(&server.conns).iter().any(|c| !c.handle.is_closed() && c.places.available_permits() > 0)
}

impl Pool {
    pub fn new(limits: Limits) -> Arc<Self> {
        Arc::new(Self { limits, ..Self::default() })
    }

    /// Open connections, per `user@host:port`.
    pub fn open(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = lock(&self.servers)
            .iter()
            .map(|(t, s)| (format!("{}@{}:{}", t.user, t.host, t.port), lock(&s.conns).iter().filter(|c| !c.handle.is_closed()).count()))
            .filter(|(_, n)| *n > 0)
            .collect();
        out.sort();
        out
    }

    /// Closes what nobody used for a while. Called now and then.
    pub fn sweep(&self) {
        let idle = self.limits.idle;
        lock(&self.servers).retain(|_, s| {
            lock(&s.conns).retain(|c| {
                // A place in use holds the connection too.
                !c.handle.is_closed() && (Arc::strong_count(c) > 1 || lock(&c.used).elapsed() < idle)
            });
            !lock(&s.conns).is_empty() || Arc::strong_count(s) > 1 || self.recent(&s.takes_none)
        });
        let recent = |t: &Tries| lock(&t.refused).1.is_some_and(|t| t.elapsed() < self.limits.pause) || self.recent(&t.passed_on);
        lock(&self.tries).retain(|_, t| Arc::strong_count(t) > 1 || recent(t));
    }

    fn recent(&self, at: &Mutex<Option<Instant>>) -> bool {
        lock(at).is_some_and(|t| t.elapsed() < self.limits.pause)
    }

    /// A place to run one command on `target`.
    /// `secret`: the password `target.password` stands for.
    pub async fn place(&self, target: &Target, secret: Option<&Secret>) -> Result<Place, Refusal> {
        self.way(target, secret, Way::Session).await
    }

    async fn way(&self, target: &Target, secret: Option<&Secret>, way: Way<'_>) -> Result<Place, Refusal> {
        let server = lock(&self.servers).entry(target.clone()).or_default().clone();
        let tries = lock(&self.tries).entry(Who::of(target)).or_default().clone();
        let until = tokio::time::Instant::now() + self.limits.wait;
        loop {
            if matches!(way, Way::Session) && self.recent(&server.takes_none) {
                return Err(fallback("the server takes no commands"));
            }
            self.may_try(&tries, target)?;
            if let Some(p) = self.free_place(&server, way).await? {
                return Ok(p);
            }
            let Ok(_one) = tokio::time::timeout_at(until, tries.connecting.lock()).await else {
                return Err(fallback("no place in time"));
            };
            // Someone else connected, or finished, while this one waited.
            self.may_try(&tries, target)?;
            if has_place(&server) {
                // Taken outside the lock: it costs a round trip, and others wait to take theirs.
                drop(_one);
                if tokio::time::Instant::now() >= until {
                    return Err(fallback("no place in time"));
                }
                continue;
            }
            let n = {
                let mut conns = lock(&server.conns);
                conns.retain(|c| !c.handle.is_closed());
                conns.len()
            };
            if n < self.limits.connections {
                match self.connect(target, secret).await {
                    Ok((handle, via)) => {
                        *lock(&tries.refused) = (0, None);
                        let cap = lock(&server.cap).unwrap_or(self.limits.per_connection);
                        let conn = Arc::new(Conn { handle, _via: via, places: Arc::new(Semaphore::new(cap)), busy: AtomicUsize::new(0), used: Mutex::new(Instant::now()) });
                        lock(&server.conns).push(conn);
                        continue;
                    }
                    Err(NotMade::Refused { why, last }) => {
                        // A wrong password counts even when the real program gets its turn.
                        if last || target.password.is_some() {
                            let mut r = lock(&tries.refused);
                            r.0 += 1;
                            r.1 = Some(Instant::now());
                        } else {
                            *lock(&tries.passed_on) = Some(Instant::now());
                        }
                        return Err(if last { Refusal::Denied { why, paused: false } } else { fallback(why) });
                    }
                    Err(NotMade::Other(e)) => return Err(e),
                }
            }
            drop(_one);
            if tokio::time::Instant::now() >= until {
                return Err(fallback("every place is taken"));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn may_try(&self, tries: &Tries, target: &Target) -> Result<(), Refusal> {
        if self.recent(&tries.passed_on) {
            return Err(fallback("the key was refused a moment ago"));
        }
        let mut r = lock(&tries.refused);
        let Some(last) = r.1.filter(|_| r.0 >= self.limits.refusals) else { return Ok(()) };
        let left = self.limits.pause.saturating_sub(last.elapsed());
        if left.is_zero() {
            // One more try; refused again, the pause begins anew.
            r.0 = self.limits.refusals - 1;
            return Ok(());
        }
        let what = if target.password.is_some() { "password" } else { "key" };
        let why = format!(
            "{}@{} refused this {what} {} times in a row, so codado does not try it again for {} s (a server may block an address that keeps trying). Check the user and the {what} first.",
            target.user,
            target.host,
            r.0,
            left.as_secs().max(1)
        );
        Err(Refusal::Denied { why, paused: true })
    }

    async fn free_place(&self, server: &Server, way: Way<'_>) -> Result<Option<Place>, Refusal> {
        let conns: Vec<Arc<Conn>> = lock(&server.conns).iter().filter(|c| !c.handle.is_closed()).cloned().collect();
        for conn in conns {
            let Some(hold) = Hold::take(&conn) else { continue };
            let open = || {
                tokio::time::timeout(Duration::from_secs(10), async {
                    match way {
                        Way::Session => conn.handle.channel_open_session().await,
                        Way::To(host, port) => conn.handle.channel_open_direct_tcpip(host, port.into(), "127.0.0.1", 0).await,
                    }
                })
            };
            let mut opened = open().await;
            let no = |o: &Result<Result<_, russh::Error>, _>| matches!((o, way), (Ok(Err(russh::Error::ChannelOpenFailure(_))), Way::Session)) && hold.alone();
            if no(&opened) {
                // Not for want of places, unless the server has yet to notice that a command ended.
                tokio::time::sleep(Duration::from_millis(100)).await;
                opened = open().await;
                if no(&opened) {
                    *lock(&server.takes_none) = Some(Instant::now());
                    lock(&server.conns).clear();
                    return Err(fallback("the server takes no commands"));
                }
            }
            match opened {
                Ok(Ok(channel)) => return Ok(Some(Place { channel, hold })),
                // It does not forward, or the other server does not answer: not a matter of places.
                Ok(Err(russh::Error::ChannelOpenFailure(why))) if matches!(way, Way::To(..)) => return Err(fallback(format!("the jump host: {why:?}"))),
                // The server allows fewer at once than thought: this place is gone for good.
                Ok(Err(russh::Error::ChannelOpenFailure(_))) => {
                    hold.strike();
                    let taken = lock(&server.cap).unwrap_or(self.limits.per_connection);
                    *lock(&server.cap) = Some(taken.saturating_sub(1).max(1));
                }
                // The line is dead, or as good as: nothing ran on it, so the next one is used.
                _ => lock(&server.conns).retain(|c| !Arc::ptr_eq(c, &conn)),
            }
        }
        Ok(None)
    }

    /// Opens a connection and signs in.
    async fn connect(&self, t: &Target, secret: Option<&Secret>) -> Result<(Handle<Checker>, Option<Hold>), NotMade> {
        let known = recorded(t)?;
        if known.is_empty() && t.fingerprints.is_empty() && !t.any_host_key {
            return Err(fallback("a server seen for the first time").into());
        }
        let mut preferred = russh::Preferred::default();
        if !known.is_empty() {
            // Ask for a key that is on record, as OpenSSH does.
            let mut keys = preferred.key.to_vec();
            keys.sort_by_key(|a| !known.iter().any(|k| k.algorithm() == *a || (k.algorithm().is_rsa() && a.clone().is_rsa())));
            preferred.key = keys.into();
        }
        let mut config = client::Config::default();
        config.preferred = preferred;
        config.keepalive_interval = Some(Duration::from_secs(15));
        config.keepalive_max = 3;
        config.nodelay = true;
        let config = Arc::new(config);
        // Only where nothing is on record: a key that changed is never looked past.
        let any = t.any_host_key && known.is_empty() && t.fingerprints.is_empty();
        let checker = Checker { known, fingerprints: t.fingerprints.clone(), any };
        let (stream, via) = match &t.jump {
            None => (None, None),
            Some(jump) => {
                let place = Box::pin(self.way(jump, None, Way::To(&t.host, t.port))).await?;
                (Some(place.channel.into_stream()), Some(place.hold))
            }
        };
        let mut handle = tokio::time::timeout(t.connect_timeout.0, async {
            match stream {
                Some(s) => client::connect_stream(config, s, checker).await,
                None => client::connect(config, (t.host.as_str(), t.port), checker).await,
            }
        })
        .await
        .map_err(|_| fallback("no answer in time"))?
        .map_err(fallback)?;
        sign_in(&mut handle, t, secret).await?;
        Ok((handle, via))
    }
}

/// Accepts exactly the host keys the user's files record for this server.
struct Checker {
    known: Vec<PublicKey>,
    fingerprints: Vec<String>,
    any: bool,
}

impl client::Handler for Checker {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => {
                self.any
                    || self.known.iter().any(|k| k.key_data() == key.key_data())
                    || self.fingerprints.contains(&key.fingerprint(russh::keys::HashAlg::Sha256).to_string())
            }
            PublicKeyOrCertificate::Certificate(_) => false,
        })
    }
}

/// The keys recorded for the server. `Err` when a file says more than a plain record can (a
/// revoked key, a certificate authority): that is the real ssh's to judge.
fn recorded(t: &Target) -> Result<Vec<PublicKey>, Refusal> {
    let mut out = Vec::new();
    for key in &t.host_keys {
        out.push(PublicKey::from_openssh(key).map_err(fallback)?);
    }
    // ssh looks for the name in small letters.
    let host = t.host.to_lowercase();
    for file in &t.known_hosts {
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(fallback("known hosts that cannot be read")),
        };
        // A record this library would not find must not pass for none.
        let odd = |l: &str| l.starts_with([' ', '\t']) || l.contains('\t') || l.split(' ').next().is_some_and(|h| h.contains(['*', '?', '!']));
        if t.any_host_key && text.lines().any(|l| !l.trim_start().starts_with('#') && odd(l)) {
            return Err(fallback("host keys for names with a pattern"));
        }
        if text.lines().any(|l| l.trim_start().starts_with('@')) {
            return Err(fallback("marked host keys"));
        }
        // One bad line in a file is no reason to trust or distrust the others.
        out.extend(russh::keys::known_hosts::known_host_keys_path(&host, t.port, file).map_err(fallback)?.into_iter().map(|(_, k)| k));
    }
    Ok(out)
}

/// A key file in OpenSSH's forms or PuTTY's. Not one with a passphrase, or in a form unknown here.
fn load_key(file: &std::path::Path) -> Option<russh::keys::PrivateKey> {
    let text = zeroize::Zeroizing::new(std::fs::read_to_string(file).ok()?);
    if text.starts_with("PuTTY-User-Key-File-") {
        return ssh_key::PrivateKey::from_ppk(text.as_str(), None).ok();
    }
    russh::keys::decode_secret_key(&text, None).ok()
}

async fn answer<T>(asked: impl Future<Output = Result<T, russh::Error>>) -> Result<T, Refusal> {
    tokio::time::timeout(Duration::from_secs(20), asked).await.map_err(|_| fallback("no answer to the sign-in"))?.map_err(fallback)
}

async fn sign_in(handle: &mut Handle<Checker>, t: &Target, secret: Option<&Secret>) -> Result<(), NotMade> {
    let second_step = || NotMade::from(fallback("a second step to sign in"));
    // What the server still takes; nobody has asked yet when this is `None`.
    let mut ways: Option<MethodSet> = None;
    for file in &t.keys {
        let key = load_key(file).ok_or_else(|| fallback("a key that needs the real ssh"))?;
        let hash = handle.best_supported_rsa_hash().await.map_err(fallback)?.flatten();
        match answer(handle.authenticate_publickey(t.user.clone(), PrivateKeyWithHashAlg::new(Arc::new(key), hash))).await? {
            AuthResult::Success => return Ok(()),
            AuthResult::Failure { partial_success: true, .. } => return Err(second_step()),
            // Hung up on, which says nothing about the key.
            AuthResult::Failure { remaining_methods, .. } if remaining_methods.is_empty() => return Err(fallback("connection closed").into()),
            AuthResult::Failure { remaining_methods, .. } => ways = Some(remaining_methods),
        }
    }
    let why = format!("{}@{}: Permission denied", t.user, t.host);
    let refused = match secret {
        // An agent or a password may still do.
        None => NotMade::Refused { why: format!("{why} (publickey)."), last: t.only_keys },
        Some(secret) => {
            let ways = match ways {
                Some(w) => w,
                // As every ssh client begins: servers do not count this one as an attempt.
                None => match answer(handle.authenticate_none(t.user.clone())).await? {
                    AuthResult::Success => return Ok(()),
                    AuthResult::Failure { remaining_methods, .. } => remaining_methods,
                },
            };
            if with_password(handle, t, secret, &ways).await? {
                return Ok(());
            }
            NotMade::Refused { why: format!("{why} (password)."), last: !t.agent }
        }
    };
    let _ = handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    Err(refused)
}

/// Shows the password once, in the one way the server prefers. `false`: refused.
async fn with_password(handle: &mut Handle<Checker>, t: &Target, secret: &Secret, ways: &MethodSet) -> Result<bool, Refusal> {
    use KeyboardInteractiveAuthResponse as Kbd;
    if ways.contains(&MethodKind::KeyboardInteractive) && !t.plain_password {
        let mut asked = answer(handle.authenticate_keyboard_interactive_start(t.user.clone(), None::<String>)).await?;
        let mut shown = false;
        loop {
            let replies = match asked {
                Kbd::Success => return Ok(true),
                Kbd::Failure { partial_success: true, .. } => return Err(fallback("a second step to sign in")),
                Kbd::Failure { .. } if shown => return Ok(false),
                // It had nothing to ask: the plain way below.
                Kbd::Failure { .. } => break,
                Kbd::InfoRequest { ref prompts, .. } if prompts.is_empty() => Vec::new(),
                Kbd::InfoRequest { ref prompts, .. } if prompts.len() == 1 && !prompts[0].echo && prompts[0].prompt.to_lowercase().contains("password") => {
                    if shown {
                        return Ok(false);
                    }
                    shown = true;
                    vec![secret.reveal().to_owned()]
                }
                // A code from a phone, a new password: not this password.
                Kbd::InfoRequest { .. } => return Err(fallback("a question only the real program can put")),
            };
            asked = answer(handle.authenticate_keyboard_interactive_respond(replies)).await?;
        }
    }
    if !ways.contains(&MethodKind::Password) {
        return Err(fallback("no password sign-in"));
    }
    // russh wipes its copy once it is sent.
    match answer(handle.authenticate_password(t.user.clone(), secret.reveal())).await? {
        AuthResult::Success => Ok(true),
        AuthResult::Failure { partial_success: true, .. } => Err(fallback("a second step to sign in")),
        AuthResult::Failure { remaining_methods, .. } if remaining_methods.is_empty() => Err(fallback("connection closed")),
        AuthResult::Failure { .. } => Ok(false),
    }
}
