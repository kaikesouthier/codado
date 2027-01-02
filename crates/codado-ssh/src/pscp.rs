//! `pscp` over a shared connection. The real `pscp` runs and copies; only its connection is ours.
//! PuTTY's programs can share one: the first serves it on a named pipe, later ones use it and then
//! neither look up the server nor sign in. Here the stand-in serves that pipe, for this one `pscp`
//! and under a name nobody else knows, and passes the file transfer on to the daemon.
//!
//! On the pipe both sides speak the SSH connection protocol (RFC 4254) without encryption: a
//! length, a message number, the message.

use crate::shim::Real;
use crate::win::Leash;
use crate::wire::{self, frame};
use crate::putty::Pscp;
use aws_lc_rs::digest;
use std::os::windows::io::AsRawHandle;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::{Mutex, Semaphore, SetOnce};
use windows_sys::Win32::Security::Authentication::Identity::{GetUserNameExW, NameUserPrincipal};
use windows_sys::Win32::Security::Cryptography::{CRYPTPROTECTMEMORY_BLOCK_SIZE, CRYPTPROTECTMEMORY_CROSS_PROCESS, CryptProtectMemory};

const WINDOW: u32 = 0x7fff_ffff;

/// `line`: a daemon connection on which the server's sftp has started. `None`: this `pscp` did not
/// take the connection, and nothing was copied.
pub fn run(real: &Real, p: &Pscp, line: std::net::TcpStream) -> Option<i32> {
    line.set_nonblocking(true).ok()?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    let code = rt.block_on(copy(real, p, line));
    rt.shutdown_background();
    code
}

async fn copy(real: &Real, p: &Pscp, line: std::net::TcpStream) -> Option<i32> {
    let line = tokio::net::TcpStream::from_std(line).ok()?;
    let random = crate::secret::random()?;
    let name = format!("codado-{}", hex(&random[..16]));
    let pipes: Vec<NamedPipeServer> = pipes("putty-connshare", &format!("codado@{name}"))
        .iter()
        .filter_map(|p| ServerOptions::new().first_pipe_instance(true).max_instances(1).reject_remote_clients(true).create(p).ok())
        .collect();
    let mut c = real.command(&p.args_for("codado", &name));
    c.stderr(Stdio::piped());
    let mut child = tokio::process::Command::from(c).spawn().ok()?;
    let leash = child.raw_handle().and_then(Leash::tie);
    let (first, second) = (pipes.first()?, pipes.get(1));
    let taken = tokio::select! {
        r = first.connect() => r.ok().map(|()| 0),
        r = async { match second { Some(s) => s.connect().await, None => std::future::pending().await } } => r.ok().map(|()| 1),
        // It went its own way, to a server that does not exist; what it says about that is of no use.
        _ = child.wait() => None,
    };
    let pipe = pipes.into_iter().nth(taken?)?;
    if client(&pipe) != child.id() {
        let _ = child.kill().await;
        return None;
    }
    let mut errors = child.stderr.take()?;
    let relay = async {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = errors.read(&mut buf).await {
            use std::io::Write;
            let _ = std::io::stderr().write_all(&buf[..n]);
        }
    };
    let pass = async {
        // With it the pipe closes, and pscp says so and ends. One that does not is ended.
        let _ = bridge(pipe, line).await;
        tokio::time::sleep(Duration::from_secs(10)).await;
    };
    let code = tokio::select! {
        (s, ()) = async { tokio::join!(child.wait(), relay) } => s.ok().and_then(|s| s.code()).unwrap_or(1),
        () = pass => 1,
    };
    let _ = child.start_kill();
    if let Some(l) = leash {
        l.release();
    }
    Some(code)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// What PuTTY's programs call a pipe of theirs, for each name they may have for the person.
pub(crate) fn pipes(kind: &str, about: &str) -> Vec<String> {
    let Some(hash) = obfuscated(about) else { return Vec::new() };
    users().iter().map(|u| format!(r"\\.\pipe\{kind}.{u}.{hash}")).collect()
}

fn client(pipe: &NamedPipeServer) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: the pipe is open, and the number has its place.
    let ok = unsafe { windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId(pipe.as_raw_handle() as _, &mut pid) };
    (ok != 0).then_some(pid)
}

/// The names PuTTY may use for the person: the first part of the account's full name when it has
/// one, else the plain one.
fn users() -> Vec<String> {
    let mut buf = [0u16; 512];
    let mut size = buf.len() as u32;
    // SAFETY: the buffer and its size.
    let full = unsafe { GetUserNameExW(NameUserPrincipal, buf.as_mut_ptr(), &mut size) };
    let full = full.then(|| String::from_utf16_lossy(&buf[..size as usize])).map(|n| n.split('@').next().unwrap_or_default().to_owned());
    let mut out: Vec<String> = full.into_iter().chain(std::env::var("USERNAME")).filter(|n| !n.is_empty()).collect();
    out.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    out
}

/// How PuTTY hides the server's name in the pipe's: encrypted by Windows with a key of this session,
/// then hashed.
fn obfuscated(name: &str) -> Option<String> {
    let block = CRYPTPROTECTMEMORY_BLOCK_SIZE as usize;
    let mut data = name.as_bytes().to_vec();
    data.resize((name.len() + 1).div_ceil(block) * block, 0);
    // SAFETY: a buffer whose size is a multiple of the block's.
    if unsafe { CryptProtectMemory(data.as_mut_ptr().cast(), data.len() as u32, CRYPTPROTECTMEMORY_CROSS_PROCESS) } == 0 {
        return None;
    }
    let mut h = digest::Context::new(&digest::SHA256);
    h.update(&(data.len() as u32).to_be_bytes());
    h.update(&data);
    Some(hex(h.finish().as_ref()))
}

/// Builds and reads messages.
#[derive(Default)]
struct Message(Vec<u8>);
impl Message {
    fn new(kind: u8) -> Self {
        Self(vec![kind])
    }
    fn num(mut self, n: u32) -> Self {
        self.0.extend_from_slice(&n.to_be_bytes());
        self
    }
    fn text(self, t: &[u8]) -> Self {
        let mut m = self.num(t.len() as u32);
        m.0.extend_from_slice(t);
        m
    }
    fn flag(mut self, on: bool) -> Self {
        self.0.push(on.into());
        self
    }
    async fn send<W: AsyncWrite + Unpin>(self, to: &Mutex<W>) -> std::io::Result<()> {
        let mut all = (self.0.len() as u32).to_be_bytes().to_vec();
        all.extend(self.0);
        to.lock().await.write_all(&all).await
    }
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> std::io::Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or_else(|| std::io::Error::other("short message"))?;
        self.0 = b;
        Ok(a)
    }
    fn num(&mut self) -> std::io::Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().map_err(std::io::Error::other)?))
    }
    fn text(&mut self) -> std::io::Result<&'a [u8]> {
        let n = self.num()? as usize;
        self.take(n)
    }
}

/// One session channel on the pipe is the sftp on `line`.
async fn bridge(pipe: NamedPipeServer, line: tokio::net::TcpStream) -> std::io::Result<()> {
    let (from_pscp, to_pscp) = tokio::io::split(pipe);
    let (mut from_daemon, mut to_daemon) = line.into_split();
    let to_pscp = Mutex::new(to_pscp);
    // pscp's number for the channel and the most it takes at once; how much it takes in all.
    let channel: SetOnce<(u32, usize)> = SetOnce::new();
    let room = Semaphore::new(0);
    to_pscp.lock().await.write_all(b"SSHCONNECTION@putty.projects.tartarus.org-2.0-codado\r\n").await?;
    let up = async {
        let mut r = BufReader::with_capacity(1 << 16, from_pscp);
        let mut version = Vec::new();
        (&mut r).take(512).read_until(b'\n', &mut version).await?;
        let mut used = 0u32;
        loop {
            let n = r.read_u32().await? as usize;
            if n == 0 || n > wire::MAX_FRAME {
                return Err(std::io::Error::other("message size"));
            }
            let mut body = vec![0; n];
            r.read_exact(&mut body).await?;
            let mut m = Reader(&body[1..]);
            let other = channel.get().map_or(0, |c| c.0);
            match body[0] {
                // Disconnect.
                1 => return Ok(()),
                80 => {
                    m.text()?;
                    if m.take(1)?[0] != 0 {
                        Message::new(82).send(&to_pscp).await?;
                    }
                }
                90 => {
                    let kind = m.text()?;
                    let (theirs, window, most) = (m.num()?, m.num()?, m.num()?);
                    if kind == b"session" && channel.set((theirs, most.clamp(1, 1 << 15) as usize)).is_ok() {
                        room.add_permits(window as usize);
                        Message::new(91).num(theirs).num(0).num(WINDOW).num(1 << 15).send(&to_pscp).await?;
                    } else {
                        Message::new(92).num(theirs).num(1).text(b"one file transfer only").text(b"").send(&to_pscp).await?;
                    }
                }
                93 => {
                    m.num()?;
                    room.add_permits(m.num()? as usize);
                }
                94 => {
                    m.num()?;
                    let data = m.text()?;
                    to_daemon.write_all(&frame(wire::STDIN, data)).await?;
                    used += data.len() as u32;
                    if used > WINDOW / 2 {
                        Message::new(93).num(other).num(std::mem::take(&mut used)).send(&to_pscp).await?;
                    }
                }
                96 => to_daemon.write_all(&frame(wire::STDIN_END, &[])).await?,
                98 => {
                    m.num()?;
                    let kind = m.text()?;
                    let wants = m.take(1)?[0] != 0;
                    let yes = kind == b"subsystem" && m.text()? == b"sftp";
                    if wants {
                        Message::new(if yes { 99 } else { 100 }).num(other).send(&to_pscp).await?;
                    }
                }
                _ => {}
            }
        }
    };
    let down = async {
        loop {
            let mut head = [0; 5];
            from_daemon.read_exact(&mut head).await?;
            let mut data = vec![0; wire::length(&head)?];
            from_daemon.read_exact(&mut data).await?;
            // The server may speak (a login script's greeting) before pscp has opened its channel.
            let &(other, most) = channel.wait().await;
            match head[0] {
                kind @ (wire::STDOUT | wire::STDERR) => {
                    let mut rest = &data[..];
                    while !rest.is_empty() {
                        // As much as it takes now: it makes room only once it has used most of it.
                        room.acquire().await.map_err(std::io::Error::other)?.forget();
                        let more = room.available_permits().min(rest.len().min(most) - 1);
                        room.try_acquire_many(more as u32).map_err(std::io::Error::other)?.forget();
                        let (part, after) = rest.split_at(more + 1);
                        rest = after;
                        let m = if kind == wire::STDOUT { Message::new(94).num(other) } else { Message::new(95).num(other).num(1) };
                        m.text(part).send(&to_pscp).await?;
                    }
                }
                wire::EXIT => {
                    let code = data.first_chunk::<4>().map_or(255, |c| u32::from_le_bytes(*c));
                    Message::new(98).num(other).text(b"exit-status").flag(false).num(code).send(&to_pscp).await?;
                    Message::new(96).num(other).send(&to_pscp).await?;
                    return Message::new(97).num(other).send(&to_pscp).await;
                }
                _ => {}
            }
        }
    };
    tokio::pin!(up);
    tokio::select! {
        // pscp is done.
        r = &mut up => r,
        // It may still be reading when the daemon has said the last word. When the daemon is gone
        // there will be none.
        r = down => match r {
            Ok(()) => up.await,
            Err(e) => Err(e),
        },
    }
}
