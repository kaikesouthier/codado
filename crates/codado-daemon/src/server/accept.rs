//! The daemon's accept loop. `axum::serve` runs hyper without a timer, which silently disables
//! its header-read timeout, and puts no limit on connections, so an unauthenticated local process
//! could hold the server's sockets open forever. This loop adds:
//!
//! * a header-read timeout: a connection that does not deliver a complete request head in time is
//!   closed (this also reaps idle keep-alive connections and connections that never send a byte);
//! * a write-stall timeout: a peer that stops reading cannot pin a response (or a socket) forever;
//! * a connection cap: a permit is taken before `accept`, so excess connections wait in the
//!   kernel backlog and the permit travels with the socket, including after a WebSocket upgrade;
//! * graceful shutdown: when the daemon stops, idle connections close, running requests get a
//!   short grace period to finish, and the rest are cut.

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Sleep;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// Largest request head (request line plus headers) hyper buffers per connection.
const MAX_HEAD_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Time a client gets to deliver a complete request head.
    pub header_read_timeout: Duration,
    /// Longest a write may make no progress before the connection is dropped.
    pub write_stall_timeout: Duration,
    /// Sockets open at once, WebSockets included.
    pub max_connections: usize,
    /// How long a request that is still running when the daemon stops may take to finish.
    pub drain_grace: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            header_read_timeout: Duration::from_secs(10),
            write_stall_timeout: Duration::from_secs(60),
            max_connections: 256,
            drain_grace: Duration::from_secs(3),
        }
    }
}

/// Serves `app` on `listener` until `closing` fires, then drains the connections.
pub(crate) async fn serve(listener: TcpListener, app: Router, closing: CancellationToken, limits: Limits) -> io::Result<()> {
    let slots = Arc::new(Semaphore::new(limits.max_connections.max(1)));
    let connections = TaskTracker::new();
    loop {
        let permit = tokio::select! {
            _ = closing.cancelled() => break,
            permit = slots.clone().acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => break,
            },
        };
        let stream = tokio::select! {
            _ = closing.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _peer)) => stream,
                Err(e) => {
                    handle_accept_error(&e).await;
                    continue;
                }
            },
        };
        let _ = stream.set_nodelay(true);
        let io = TokioIo::new(Limited::new(stream, permit, limits.write_stall_timeout));
        connections.spawn(serve_connection(io, app.clone(), closing.clone(), limits));
    }
    connections.close();
    connections.wait().await;
    Ok(())
}

/// Connection-level accept errors are the peer's problem; anything else (out of descriptors) is
/// retried after a pause so the loop does not spin.
async fn handle_accept_error(e: &io::Error) {
    use io::ErrorKind::{ConnectionAborted, ConnectionRefused, ConnectionReset};
    if !matches!(e.kind(), ConnectionRefused | ConnectionAborted | ConnectionReset) {
        tracing::warn!("accept failed: {e}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn serve_connection(io: TokioIo<Limited>, app: Router, closing: CancellationToken, limits: Limits) {
    let conn = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(limits.header_read_timeout)
        .max_buf_size(MAX_HEAD_BYTES)
        .serve_connection(io, TowerToHyperService::new(app))
        .with_upgrades();
    tokio::pin!(conn);
    let result = tokio::select! {
        result = conn.as_mut() => result,
        _ = closing.cancelled() => {
            conn.as_mut().graceful_shutdown();
            match tokio::time::timeout(limits.drain_grace, conn.as_mut()).await {
                Ok(result) => result,
                // Dropping the connection closes the socket: a stuck request must not hold up
                // the daemon's shutdown.
                Err(_) => return,
            }
        }
    };
    if let Err(e) = result {
        tracing::debug!("connection ended with an error: {e}");
    }
}

/// A socket that owns its connection-cap permit and gives up on a write that makes no progress.
/// Reads are bounded by hyper's header-read timeout (and by the WebSocket handlers), not here:
/// an upgraded WebSocket may legitimately sit idle.
struct Limited {
    inner: TcpStream,
    _permit: OwnedSemaphorePermit,
    stall: Duration,
    /// Armed while a write is pending.
    stalled: Option<Pin<Box<Sleep>>>,
}

impl Limited {
    fn new(inner: TcpStream, permit: OwnedSemaphorePermit, stall: Duration) -> Self {
        Self { inner, _permit: permit, stall, stalled: None }
    }

    /// Called when the socket returned `Pending` for a write: errors once it has stayed so for
    /// the stall timeout.
    fn pending_write<T>(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<T>> {
        let stall = self.stall;
        let timer = self.stalled.get_or_insert_with(|| Box::pin(tokio::time::sleep(stall)));
        match timer.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "the peer stopped reading"))),
            Poll::Pending => Poll::Pending,
        }
    }

    fn write_progressed<T>(&mut self, result: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        self.stalled = None;
        result
    }
}

impl AsyncRead for Limited {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Limited {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write(cx, buf) {
            Poll::Pending => self.pending_write(cx),
            ready => self.write_progressed(ready),
        }
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write_vectored(cx, bufs) {
            Poll::Pending => self.pending_write(cx),
            ready => self.write_progressed(ready),
        }
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_flush(cx) {
            Poll::Pending => self.pending_write(cx),
            ready => self.write_progressed(ready),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct Server {
        port: u16,
        closing: CancellationToken,
        task: tokio::task::JoinHandle<io::Result<()>>,
    }

    async fn start(limits: Limits) -> Server {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new()
            .route("/ok", get(|| async { "fine" }))
            .route("/big", get(|| async { vec![b'x'; 64 << 20] }));
        let closing = CancellationToken::new();
        let task = tokio::spawn(serve(listener, app, closing.clone(), limits));
        Server { port, closing, task }
    }

    impl Server {
        async fn connect(&self) -> TcpStream {
            TcpStream::connect(("127.0.0.1", self.port)).await.unwrap()
        }

        fn request(&self, path: &str, close: bool) -> String {
            let conn = if close { "Connection: close\r\n" } else { "" };
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{conn}\r\n", self.port)
        }

        async fn stop(self) {
            self.closing.cancel();
            tokio::time::timeout(Duration::from_secs(5), self.task).await.expect("serve returns").unwrap().unwrap();
        }
    }

    /// Reads until the peer closes or `within` passes; returns what arrived and whether it closed.
    async fn read_to_close(sock: &mut TcpStream, within: Duration) -> (Vec<u8>, bool) {
        let mut out = Vec::new();
        let mut chunk = [0u8; 4096];
        let deadline = tokio::time::Instant::now() + within;
        loop {
            match tokio::time::timeout_at(deadline, sock.read(&mut chunk)).await {
                Err(_) => return (out, false),
                Ok(Ok(0)) | Ok(Err(_)) => return (out, true),
                Ok(Ok(n)) => out.extend_from_slice(&chunk[..n]),
            }
        }
    }

    #[tokio::test]
    async fn serves_requests_and_keeps_connections_alive() {
        let s = start(Limits::default()).await;
        let mut sock = s.connect().await;
        for _ in 0..3 {
            sock.write_all(s.request("/ok", false).as_bytes()).await.unwrap();
            let mut buf = [0u8; 512];
            let n = sock.read(&mut buf).await.unwrap();
            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
            assert!(text.starts_with("HTTP/1.1 200"), "{text}");
            assert!(text.ends_with("fine"), "{text}");
        }
        drop(sock);
        s.stop().await;
    }

    #[tokio::test]
    async fn silent_and_half_sent_connections_are_closed_by_the_header_timeout() {
        let limits = Limits { header_read_timeout: Duration::from_millis(300), ..Limits::default() };
        let s = start(limits).await;
        let mut silent = s.connect().await;
        let mut partial = s.connect().await;
        partial.write_all(b"GET /ok HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Slow: ").await.unwrap();
        let started = Instant::now();
        let (_, silent_closed) = read_to_close(&mut silent, Duration::from_secs(5)).await;
        let (_, partial_closed) = read_to_close(&mut partial, Duration::from_secs(5)).await;
        assert!(silent_closed, "a connection that never sends anything must be closed");
        assert!(partial_closed, "a half-sent request head must be closed");
        assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
        s.stop().await;
    }

    #[tokio::test]
    async fn idle_keep_alive_connections_are_reaped() {
        let limits = Limits { header_read_timeout: Duration::from_millis(300), ..Limits::default() };
        let s = start(limits).await;
        let mut sock = s.connect().await;
        sock.write_all(s.request("/ok", false).as_bytes()).await.unwrap();
        let mut buf = [0u8; 512];
        assert!(sock.read(&mut buf).await.unwrap() > 0);
        let (_, closed) = read_to_close(&mut sock, Duration::from_secs(5)).await;
        assert!(closed, "the idle connection must be closed after the timeout");
        s.stop().await;
    }

    #[tokio::test]
    async fn connection_cap_holds_extra_clients_until_a_slot_frees_up() {
        let limits = Limits { header_read_timeout: Duration::from_millis(1500), max_connections: 1, ..Limits::default() };
        let s = start(limits).await;
        // The first connection takes the only slot and says nothing.
        let mut hog = s.connect().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut second = s.connect().await;
        second.write_all(s.request("/ok", true).as_bytes()).await.unwrap();
        // Not served while the hog holds the slot ...
        let (early, closed) = read_to_close(&mut second, Duration::from_millis(500)).await;
        assert!(early.is_empty() && !closed, "served despite the cap: {:?}", String::from_utf8_lossy(&early));
        // ... but served once the header timeout has reaped it.
        let (late, _) = read_to_close(&mut second, Duration::from_secs(5)).await;
        assert!(String::from_utf8_lossy(&late).starts_with("HTTP/1.1 200"), "{:?}", String::from_utf8_lossy(&late));
        let (_, hog_closed) = read_to_close(&mut hog, Duration::from_secs(1)).await;
        assert!(hog_closed);
        s.stop().await;
    }

    #[tokio::test]
    async fn a_peer_that_stops_reading_is_dropped() {
        let limits = Limits { write_stall_timeout: Duration::from_millis(400), max_connections: 1, ..Limits::default() };
        let s = start(limits).await;
        // Ask for 64 MiB and never read it: the socket buffers fill and the write stalls.
        let mut stuck = s.connect().await;
        stuck.write_all(s.request("/big", true).as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        // The only slot must be free again, so a well-behaved client is served.
        let mut next = s.connect().await;
        next.write_all(s.request("/ok", true).as_bytes()).await.unwrap();
        let (reply, _) = read_to_close(&mut next, Duration::from_secs(5)).await;
        assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 200"), "{:?}", String::from_utf8_lossy(&reply));
        drop(stuck);
        s.stop().await;
    }

    #[tokio::test]
    async fn shutdown_does_not_wait_for_a_stuck_request() {
        let limits = Limits { drain_grace: Duration::from_millis(300), ..Limits::default() };
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route(
            "/stuck",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(600)).await;
                "never"
            }),
        );
        let closing = CancellationToken::new();
        let task = tokio::spawn(serve(listener, app, closing.clone(), limits));
        let mut sock = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        sock.write_all(format!("GET /stuck HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let started = Instant::now();
        closing.cancel();
        tokio::time::timeout(Duration::from_secs(5), task).await.expect("serve returns").unwrap().unwrap();
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        let (_, closed) = read_to_close(&mut sock, Duration::from_secs(2)).await;
        assert!(closed, "the stuck connection is cut");
    }

    #[tokio::test]
    async fn shutdown_closes_idle_connections_and_returns() {
        let s = start(Limits::default()).await;
        let mut sock = s.connect().await;
        sock.write_all(s.request("/ok", false).as_bytes()).await.unwrap();
        let mut buf = [0u8; 512];
        assert!(sock.read(&mut buf).await.unwrap() > 0);
        let closing = s.closing.clone();
        closing.cancel();
        let (_, closed) = read_to_close(&mut sock, Duration::from_secs(5)).await;
        assert!(closed, "an idle keep-alive connection must be closed at shutdown");
        s.stop().await;
    }
}
