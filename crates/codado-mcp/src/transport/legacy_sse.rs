//! The legacy HTTP+SSE transport (MCP 2024-11-05): a `GET` opens an event stream whose first
//! `endpoint` event names where to `POST` messages; answers come on the stream.

use super::http::{HttpSpec, client, read_body, send_authed, snippet};
use super::{MAX_MESSAGE_BYTES, MAX_STREAM_BYTES, Transport, TransportError, TransportEvent, log_line};
use async_trait::async_trait;
use codado_provider::sse::SseParser;
use futures::StreamExt;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};
use serde_json::Value;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

pub struct LegacySseTransport {
    spec: HttpSpec,
    client: reqwest::Client,
    endpoint: url::Url,
    closed: CancellationToken,
    events: UnboundedSender<TransportEvent>,
}

/// How long the server may take to name its message endpoint.
const ENDPOINT_TIMEOUT: Duration = Duration::from_secs(30);

impl LegacySseTransport {
    /// Opens the event stream and waits for the `endpoint` event.
    pub async fn connect(spec: HttpSpec, events: UnboundedSender<TransportEvent>) -> Result<Self, TransportError> {
        let client = client();
        let mut extra = HeaderMap::new();
        extra.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        let resp = send_authed(&spec, extra, |h| client.get(spec.url.clone()).headers(h)).await?;
        let status = resp.status();
        if !status.is_success() {
            let body = read_body(resp, &spec.url).await.unwrap_or_default();
            return Err(TransportError::Http(format!("the server answered HTTP {}{}", status.as_u16(), snippet(&body))));
        }
        let mut stream = resp.bytes_stream().map(|r| r.map_err(|e| log_line(&e.without_url().to_string())));
        let mut parser = SseParser::new();
        let mut pending: Vec<codado_provider::sse::SseEvent> = Vec::new();
        let mut size = 0usize;
        let endpoint = tokio::time::timeout(ENDPOINT_TIMEOUT, async {
            loop {
                match stream.next().await {
                    Some(Ok(bytes)) => {
                        size += bytes.len();
                        if size > MAX_MESSAGE_BYTES || parser.buffered_bytes() > MAX_MESSAGE_BYTES {
                            return Err(TransportError::Http(format!("the server sent more than {} MiB before naming its endpoint", MAX_MESSAGE_BYTES >> 20)));
                        }
                        let mut found = None;
                        for ev in parser.push(&bytes) {
                            if found.is_none() && ev.event.as_deref() == Some("endpoint") {
                                found = Some(ev.data.trim().to_owned());
                            } else {
                                pending.push(ev);
                            }
                        }
                        if let Some(f) = found {
                            return Ok(f);
                        }
                    }
                    Some(Err(e)) => return Err(TransportError::Http(format!("the event stream failed: {e}"))),
                    None => return Err(TransportError::Http("the server closed the event stream before naming its endpoint".to_owned())),
                }
            }
        })
        .await
        .map_err(|_| TransportError::Http("the server did not name its message endpoint in time".to_owned()))??;
        let endpoint = spec
            .url
            .join(&endpoint)
            .map_err(|_| TransportError::Http("the server named an invalid message endpoint".to_owned()))?;
        if endpoint.origin() != spec.url.origin() {
            return Err(TransportError::Http("the server's message endpoint is on another origin; codado only posts to the server it was given".to_owned()));
        }
        let closed = CancellationToken::new();
        let tx = events.clone();
        let stop = closed.clone();
        tokio::spawn(async move {
            for ev in &pending {
                deliver(&tx, ev);
            }
            let reason = read_stream(stream, parser, &tx, &stop, MAX_MESSAGE_BYTES, MAX_STREAM_BYTES).await;
            let _ = tx.send(TransportEvent::Closed(reason));
        });
        Ok(Self { spec, client, endpoint, closed, events })
    }
}

fn deliver(tx: &UnboundedSender<TransportEvent>, ev: &codado_provider::sse::SseEvent) {
    if !matches!(ev.event.as_deref(), None | Some("message")) || ev.data.trim().is_empty() {
        return;
    }
    let _ = tx.send(match serde_json::from_str::<Value>(&ev.data) {
        Ok(v) => TransportEvent::Message(v),
        Err(_) => TransportEvent::Log(format!("event stream: {}", log_line(&ev.data))),
    });
}

/// Delivers the stream's messages until it ends, is stopped, or grows too big: one event past
/// `max_event` bytes before it is complete, or `max_total` bytes in all (the connection then ends
/// and the server is connected again). Returns why it ended.
async fn read_stream<S>(
    mut stream: S,
    mut parser: SseParser,
    tx: &UnboundedSender<TransportEvent>,
    stop: &CancellationToken,
    max_event: usize,
    max_total: usize,
) -> String
where
    S: futures::Stream<Item = Result<bytes::Bytes, String>> + Unpin,
{
    let mut size = 0usize;
    loop {
        let chunk = tokio::select! {
            _ = stop.cancelled() => return "closed".to_owned(),
            c = stream.next() => c,
        };
        match chunk {
            Some(Ok(bytes)) => {
                size += bytes.len();
                if size > max_total {
                    return format!("the event stream passed {} MiB; codado connects again", max_total >> 20);
                }
                for ev in parser.push(&bytes) {
                    deliver(tx, &ev);
                }
                if parser.buffered_bytes() > max_event {
                    return format!("one event of the stream passed {} MiB", max_event >> 20);
                }
            }
            Some(Err(e)) => return format!("the event stream failed: {e}"),
            None => return "the server closed the event stream".to_owned(),
        }
    }
}

#[async_trait]
impl Transport for LegacySseTransport {
    async fn send(&self, msg: Value) -> Result<(), TransportError> {
        if self.closed.is_cancelled() {
            return Err(TransportError::Closed);
        }
        let resp = send_authed(&self.spec, HeaderMap::new(), |h| self.client.post(self.endpoint.clone()).headers(h).json(&msg)).await?;
        let status = resp.status();
        if !status.is_success() {
            let body = read_body(resp, &self.spec.url).await.unwrap_or_default();
            return Err(TransportError::Http(format!("the server answered HTTP {}{}", status.as_u16(), snippet(&body))));
        }
        Ok(())
    }

    async fn close(&self) {
        if !self.closed.is_cancelled() {
            self.closed.cancel();
        }
        let _ = &self.events;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(parts: Vec<Vec<u8>>) -> impl futures::Stream<Item = Result<bytes::Bytes, String>> + Unpin {
        futures::stream::iter(parts.into_iter().map(|p| Ok(bytes::Bytes::from(p))))
    }

    #[tokio::test]
    async fn the_long_lived_stream_has_limits_too() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stop = CancellationToken::new();
        // One event that never ends.
        let mut parts = vec![b"data: ".to_vec()];
        parts.extend(std::iter::repeat_n(vec![b'x'; 1024], 64));
        let why = read_stream(chunks(parts), SseParser::new(), &tx, &stop, 16 * 1024, 1 << 30).await;
        assert!(why.contains("one event"), "{why}");
        // Many small messages past the total.
        let ev = b"data: {\"jsonrpc\":\"2.0\",\"method\":\"a\"}\n\n".to_vec();
        let why = read_stream(chunks(std::iter::repeat_n(ev, 1000).collect()), SseParser::new(), &tx, &stop, 1 << 20, 4 * 1024).await;
        assert!(why.contains("passed"), "{why}");
        let mut delivered = 0;
        while let Ok(TransportEvent::Message(_)) = rx.try_recv() {
            delivered += 1;
        }
        assert!(delivered > 0 && delivered < 200, "{delivered}");
    }
}
