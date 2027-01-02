//! The daemon's side of a stand-in: one loopback connection is one command.

use crate::args;
use crate::config::{self, Target};
use crate::pool::{Place, Pool, Refusal};
use crate::secret::Secret;
use crate::wire::{self, Hello, frame};
use russh::ChannelMsg;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};

/// How long what `ssh -G` said about a target holds.
const CONFIG_TTL: Duration = Duration::from_secs(60);

/// How long the other side gets to take in the exit code. Closing with something of its own still
/// unread would throw the code away (Windows resets such a connection).
const LAST_WORDS: Duration = Duration::from_secs(5);

/// What an answer of `ssh -G` holds for.
#[derive(PartialEq, Eq, Hash)]
struct Key {
    program: String,
    cwd: String,
    target: Vec<String>,
    password: bool,
    agent: bool,
    /// When the configuration files were last changed.
    files: Vec<Option<SystemTime>>,
}

impl Key {
    async fn of(hello: &Hello) -> Self {
        let mut files = Vec::new();
        for f in config::sources(hello.program.as_ref(), &hello.target, hello.cwd.as_ref()) {
            files.push(tokio::fs::metadata(f).await.and_then(|m| m.modified()).ok());
        }
        Self { program: hello.program.clone(), cwd: hello.cwd.clone(), target: hello.target.clone(), password: hello.password, agent: hello.agent, files }
    }
}

/// The target, and the names of the variables its server gets.
type Meant = Result<(Target, Vec<String>), String>;
type Configs = Mutex<HashMap<Key, (Instant, Meant)>>;

/// Serves stand-ins until dropped.
pub async fn serve(listener: TcpListener, secret: String, pool: Arc<Pool>) {
    let configs: Arc<Configs> = Arc::default();
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            _ = tick.tick() => pool.sweep(),
            got = listener.accept() => {
                let Ok((stream, _)) = got else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let (pool, configs, secret) = (pool.clone(), configs.clone(), secret.clone());
                tokio::spawn(async move {
                    if let Err(e) = one(stream, &secret, &pool, &configs).await {
                        tracing::debug!("ssh stand-in: {e}");
                    }
                });
            }
        }
    }
}

async fn read(r: &mut OwnedReadHalf) -> std::io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head).await?;
    let mut data = vec![0; wire::length(&head)?];
    r.read_exact(&mut data).await?;
    Ok((head[0], data))
}

async fn say(w: &mut OwnedWriteHalf, kind: u8, data: &[u8]) -> std::io::Result<()> {
    for part in data.chunks(wire::MAX_FRAME) {
        w.write_all(&frame(kind, part)).await?;
    }
    if data.is_empty() {
        w.write_all(&frame(kind, &[])).await?;
    }
    Ok(())
}

async fn one(stream: TcpStream, secret: &str, pool: &Pool, configs: &Configs) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let (mut r, mut w) = stream.into_split();
    let first = Duration::from_secs(10);
    let (wire::CHALLENGE, random) = tokio::time::timeout(first, read(&mut r)).await.map_err(std::io::Error::other)?? else { return Ok(()) };
    say(&mut w, wire::PROOF, &wire::proof(secret, &random)).await?;
    let hello = tokio::time::timeout(first, read(&mut r)).await.map_err(std::io::Error::other)??;
    let hello: Hello = match hello {
        (wire::HELLO, data) => serde_json::from_slice(&data)?,
        _ => return Ok(()),
    };
    if !wire::same(hello.secret.as_bytes(), secret.as_bytes()) {
        return Ok(());
    }
    let mut secret = None;
    if hello.password {
        let (wire::PASSWORD, bytes) = read(&mut r).await? else { return Ok(()) };
        secret = Secret::new(bytes);
        if secret.is_none() {
            return say(&mut w, wire::FALLBACK, b"a password that is not text").await;
        }
    }
    let target = match &hello.direct {
        Some(d) => Target::direct(d).map(|t| (t, Vec::new())),
        None => {
            let key = Key::of(&hello).await;
            let cached = configs.lock().unwrap_or_else(|e| e.into_inner()).get(&key).filter(|(at, _)| at.elapsed() < CONFIG_TTL).map(|(_, t)| t.clone());
            match cached {
                Some(t) => t,
                None => {
                    let t = ask(&mut r, &mut w, &hello).await?;
                    let mut all = configs.lock().unwrap_or_else(|e| e.into_inner());
                    all.retain(|_, (at, _)| at.elapsed() < CONFIG_TTL);
                    all.insert(key, (Instant::now(), t.clone()));
                    t
                }
            }
        }
    };
    let mut env = Vec::new();
    if let Ok((_, names)) = &target
        && !names.is_empty()
    {
        say(&mut w, wire::NEED_ENV, &serde_json::to_vec(names)?).await?;
        let (wire::ENV, data) = read(&mut r).await? else { return Ok(()) };
        env = serde_json::from_slice(&data)?;
    }
    let target = target.map(|(t, _)| Target { password: secret.as_ref().map(Secret::id), agent: hello.agent, ..t });
    let mut nothing = [0u8; 1];
    let place = match target {
        Ok(t) => tokio::select! {
            p = pool.place(&t, secret.as_ref()) => p,
            // The command was stopped while it waited (until it starts, a stand-in says nothing).
            _ = r.peek(&mut nothing) => return Ok(()),
        },
        Err(why) => Err(Refusal::Fallback(why)),
    };
    // Signed in or not, it is of no more use.
    drop(secret);
    match place {
        Ok(p) => run(p, &hello, env, r, w).await,
        Err(Refusal::Fallback(why)) => say(&mut w, wire::FALLBACK, why.as_bytes()).await,
        Err(Refusal::Denied { why, paused }) => {
            let mut text = vec![u8::from(paused)];
            text.extend_from_slice(why.as_bytes());
            say(&mut w, wire::DENIED, &text).await
        }
    }
}

/// Has the stand-in ask the real `ssh` what the command line means, also about a jump host.
async fn ask(r: &mut OwnedReadHalf, w: &mut OwnedWriteHalf, hello: &Hello) -> std::io::Result<Meant> {
    let mut about = hello.target.clone();
    let mut first: Option<(Target, Vec<String>)> = None;
    loop {
        say(w, wire::NEED_CONFIG, &serde_json::to_vec(&about)?).await?;
        let (wire::CONFIG, text) = read(r).await? else { return Err(std::io::Error::other("no configuration")) };
        let asked = config::Asked { ssh: hello.program.as_ref(), cwd: hello.cwd.as_ref(), password: hello.password && first.is_none(), agent: hello.agent };
        let config::Parsed { target: t, jump, send_env } = match config::parse(&String::from_utf8_lossy(&text), asked) {
            Ok(x) => x,
            Err(why) => return Ok(Err(why)),
        };
        match (first.take(), jump) {
            (None, None) => return Ok(Ok((t, send_env))),
            (Some((f, env)), None) => return Ok(Ok((Target { jump: Some(Box::new(t)), ..f }, env))),
            (None, Some(spec)) => match args::jump(&spec, &hello.target) {
                Some(a) => {
                    about = a;
                    first = Some((t, send_env));
                }
                None => return Ok(Err("proxyjump".to_owned())),
            },
            (Some(_), Some(_)) => return Ok(Err("a jump host behind another".to_owned())),
        }
    }
}

async fn run(mut place: Place, hello: &Hello, env: Vec<(String, String)>, mut r: OwnedReadHalf, mut w: OwnedWriteHalf) -> std::io::Result<()> {
    for (name, value) in env {
        // Like ssh, without asking whether the server wants it.
        let _ = place.channel.set_env(false, name, value).await;
    }
    let sent = if hello.subsystem {
        place.channel.request_subsystem(true, hello.command.clone()).await
    } else {
        place.channel.exec(true, hello.command.as_bytes().to_vec()).await
    };
    if sent.is_err() {
        // The line broke before the command left.
        return say(&mut w, wire::FALLBACK, b"connection lost").await;
    }
    // What the server says before it says yes.
    let mut early = Vec::new();
    if hello.confirm {
        loop {
            match tokio::time::timeout(Duration::from_secs(20), place.channel.wait()).await {
                Ok(Some(ChannelMsg::Success)) => break,
                Ok(Some(ChannelMsg::WindowAdjusted { .. })) => {}
                Ok(Some(ChannelMsg::Data { data })) => early.push((wire::STDOUT, data)),
                Ok(Some(ChannelMsg::ExtendedData { data, .. })) => early.push((wire::STDERR, data)),
                _ => return say(&mut w, wire::FALLBACK, b"request refused").await,
            }
        }
    }
    say(&mut w, wire::STARTED, &[]).await?;
    for (kind, data) in early {
        say(&mut w, kind, &data).await?;
    }
    let write = place.channel.make_writer();
    let input = async move {
        let mut write = write;
        loop {
            match read(&mut r).await {
                Ok((wire::STDIN, data)) => {
                    // The command may not want it: it still runs.
                    let _ = write.write_all(&data).await;
                }
                Ok((wire::STDIN_END, _)) => {
                    let _ = write.shutdown().await;
                }
                // The stand-in is gone: stopped.
                _ => return,
            }
        }
    };
    tokio::pin!(input);
    let mut code: Option<i32> = None;
    let mut how = String::new();
    let (mut refused, mut gone) = (false, false);
    loop {
        let msg = tokio::select! {
            m = place.channel.wait() => m,
            () = &mut input => {
                gone = true;
                break;
            }
        };
        match msg {
            Some(ChannelMsg::Data { data }) => say(&mut w, wire::STDOUT, &data).await?,
            Some(ChannelMsg::ExtendedData { data, .. }) => say(&mut w, wire::STDERR, &data).await?,
            Some(ChannelMsg::ExitStatus { exit_status }) => code = Some(exit_status as i32),
            Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                code = Some(255);
                how = signal(&signal_name);
            }
            Some(ChannelMsg::Failure) => {
                refused = true;
                break;
            }
            Some(ChannelMsg::Close) | None => break,
            _ => {}
        }
    }
    let _ = place.channel.close().await;
    let last = match (code, refused) {
        (Some(c), _) => c,
        (None, true) => {
            say(&mut w, wire::STDERR, format!("{} request failed\n", if hello.subsystem { "subsystem" } else { "exec" }).as_bytes()).await?;
            255
        }
        (None, false) => {
            say(&mut w, wire::STDERR, b"Connection closed by remote host (the command may have run in part).\n").await?;
            how = wire::LOST.to_owned();
            255
        }
    };
    drop(place);
    say(&mut w, wire::EXIT, &[&last.to_le_bytes(), how.as_bytes()].concat()).await?;
    if !gone {
        let _ = tokio::time::timeout(LAST_WORDS, input).await;
    }
    Ok(())
}

/// The signal's name as SSH writes it (`KILL`).
fn signal(s: &russh::Sig) -> String {
    match s {
        russh::Sig::Custom(name) => name.clone(),
        known => format!("{known:?}"),
    }
}
