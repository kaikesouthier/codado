//! Attachment transfer over the daemon's HTTP endpoints (big binaries never go through WS).

use crate::util::encode_component;
use crate::{ClientError, Result};
use codado_core::protocol::{DaemonInfo, ErrorInfo};
use codado_core::{AttachmentId, SessionId};
use serde::Deserialize;
use std::time::Duration;

/// Error code for an attachment the daemon refuses because of its size.
pub(crate) const TOO_LARGE: &str = "too_large";

pub(crate) fn build_client(request_timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        // The daemon is always local; never route it through a system/corporate proxy.
        .no_proxy()
        // A fresh loopback connection per transfer costs microseconds, and a transfer then never
        // reuses a keep-alive connection the daemon closed meanwhile: a request that breaks
        // midway was really cut off by the daemon (see `Client::upload_attachment`).
        .pool_max_idle_per_host(0)
        .connect_timeout(Duration::from_secs(5))
        .timeout(request_timeout.max(Duration::from_secs(120)))
        .build()
        .map_err(|e| ClientError::Connect(format!("cannot create HTTP client: {e}")))
}

/// The token travels in the `Authorization` header (see `Client::upload_attachment`), never in
/// the URL, where it would end up in logs, error text and proxies.
pub(crate) fn upload_url(info: &DaemonInfo, session_id: Option<&SessionId>, name: &str) -> String {
    let mut url = format!("http://127.0.0.1:{}/v1/attachments?name={}", info.port, encode_component(name));
    if let Some(session_id) = session_id {
        url.push_str("&session_id=");
        url.push_str(&encode_component(session_id.as_str()));
    }
    url
}

pub(crate) fn download_url(info: &DaemonInfo, id: &AttachmentId) -> String {
    format!("http://127.0.0.1:{}/v1/attachments/{}", info.port, encode_component(id.as_str()))
}

pub(crate) fn health_url(info: &DaemonInfo) -> String {
    format!("http://127.0.0.1:{}/v1/health", info.port)
}

/// Error text without the URL (it names attachment ids and the port, and error text is logged).
pub(crate) fn transport_error(what: &str, e: reqwest::Error) -> ClientError {
    ClientError::Connect(format!("{what}: {}", e.without_url()))
}

/// True when a request failed after the daemon accepted the connection, while the request was
/// being sent or answered (not a connect failure, not a timeout).
pub(crate) fn broke_midway(e: &reqwest::Error) -> bool {
    (e.is_request() || e.is_body()) && !e.is_connect() && !e.is_timeout()
}

/// Reads an upload response. A 413 means the body exceeds the daemon's attachment limit; the
/// status says enough, because axum answers it in plain text and the connection is often cut
/// before its body arrives.
pub(crate) async fn read_upload(resp: reqwest::Response, size: usize) -> Result<Vec<u8>> {
    if resp.status().as_u16() != 413 {
        return read_success("attachment upload", resp).await;
    }
    let body = resp.bytes().await.unwrap_or_default();
    match http_error(413, None, &body) {
        // A daemon that explains itself in JSON keeps its own code and message.
        ClientError::Daemon { code, message } if code != "http_413" => Err(ClientError::Daemon { code, message }),
        _ => Err(too_large(size, "it answered HTTP 413")),
    }
}

/// The error for an attachment over the daemon's size limit; `evidence` says how we know.
pub(crate) fn too_large(size: usize, evidence: &str) -> ClientError {
    ClientError::Daemon {
        code: TOO_LARGE.into(),
        message: format!(
            "the attachment ({}) is larger than the daemon accepts ({evidence}); the limit is \
             limits.max_attachment_bytes in its config.toml, 20 MiB by default",
            human_size(size)
        ),
    }
}

/// `12 bytes`, `640 KiB`, `8.0 MiB`, `1.5 GiB`.
pub(crate) fn human_size(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= KIB * KIB * KIB {
        format!("{:.1} GiB", b / (KIB * KIB * KIB))
    } else if b >= KIB * KIB {
        format!("{:.1} MiB", b / (KIB * KIB))
    } else if b >= KIB {
        format!("{:.0} KiB", b / KIB)
    } else {
        format!("{bytes} bytes")
    }
}

pub(crate) async fn read_success(what: &str, resp: reqwest::Response) -> Result<Vec<u8>> {
    let status = resp.status();
    let body = resp.bytes().await.map_err(|e| transport_error(what, e))?;
    if status.is_success() {
        Ok(body.to_vec())
    } else {
        Err(http_error(status.as_u16(), status.canonical_reason(), &body))
    }
}

/// Maps a failed HTTP response to `ClientError::Daemon`, accepting either `{code, message}` or
/// `{error: {code, message}}` bodies and falling back to the status line.
pub(crate) fn http_error(status: u16, reason: Option<&str>, body: &[u8]) -> ClientError {
    #[derive(Deserialize)]
    struct Wrapped {
        error: ErrorInfo,
    }
    if let Ok(e) = serde_json::from_slice::<ErrorInfo>(body) {
        return ClientError::Daemon { code: e.code, message: e.message };
    }
    if let Ok(w) = serde_json::from_slice::<Wrapped>(body) {
        return ClientError::Daemon { code: w.error.code, message: w.error.message };
    }
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    let message = if text.is_empty() {
        format!("HTTP {status} {}", reason.unwrap_or(""))
    } else {
        let mut t: String = text.chars().take(500).collect();
        if t.len() < text.len() {
            t.push('…');
        }
        format!("HTTP {status}: {t}")
    };
    ClientError::Daemon { code: format!("http_{status}"), message: message.trim_end().to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> DaemonInfo {
        DaemonInfo {
            pid: 1,
            port: 4242,
            token: "t/k+n=1".into(),
            version: "0.1.0".into(),
            protocol_version: 1,
            started_at: 0,
        }
    }

    #[test]
    fn urls_never_carry_the_token() {
        let token = info().token;
        let id = AttachmentId::from("att_1");
        for url in [upload_url(&info(), None, "a.txt"), download_url(&info(), &id), health_url(&info())] {
            assert!(!url.contains("token"), "{url}");
            assert!(!url.contains(&encode_component(&token)), "{url}");
        }
    }

    #[test]
    fn upload_url_encodes_every_value() {
        let url = upload_url(&info(), Some(&SessionId::from("ses_1")), "my file ü&x=1.png");
        assert_eq!(url, "http://127.0.0.1:4242/v1/attachments?name=my%20file%20%C3%BC%26x%3D1.png&session_id=ses_1");
        let url = upload_url(&info(), None, "a.txt");
        assert_eq!(url, "http://127.0.0.1:4242/v1/attachments?name=a.txt");
    }

    #[test]
    fn download_url_encodes_path_segment() {
        let url = download_url(&info(), &AttachmentId::from("att_1/../x"));
        assert_eq!(url, "http://127.0.0.1:4242/v1/attachments/att_1%2F..%2Fx");
    }

    #[test]
    fn http_error_shapes() {
        let e = http_error(404, Some("Not Found"), br#"{"code":"not_found","message":"no such attachment"}"#);
        assert!(matches!(e, ClientError::Daemon { ref code, .. } if code == "not_found"));
        let e = http_error(413, None, br#"{"error":{"code":"too_large","message":"20 MiB max"}}"#);
        assert!(matches!(e, ClientError::Daemon { ref code, ref message } if code == "too_large" && message == "20 MiB max"));
        let e = http_error(500, Some("Internal Server Error"), b"");
        assert!(
            matches!(e, ClientError::Daemon { ref code, ref message } if code == "http_500" && message == "HTTP 500 Internal Server Error")
        );
        let long = "x".repeat(2000);
        let e = http_error(400, None, long.as_bytes());
        match e {
            ClientError::Daemon { message, .. } => assert!(message.chars().count() < 600 && message.ends_with('…')),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn too_large_names_size_and_limit() {
        match too_large(8 << 20, "it answered HTTP 413") {
            ClientError::Daemon { code, message } => {
                assert_eq!(code, TOO_LARGE);
                assert!(message.contains("8.0 MiB") && message.contains("HTTP 413"), "{message}");
                assert!(message.contains("limits.max_attachment_bytes"), "{message}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_size(0), "0 bytes");
        assert_eq!(human_size(1023), "1023 bytes");
        assert_eq!(human_size(640 * 1024), "640 KiB");
        assert_eq!(human_size(20 * 1024 * 1024), "20.0 MiB");
        assert_eq!(human_size(3 << 29), "1.5 GiB");
    }

    #[test]
    fn health_url_has_no_token() {
        assert_eq!(health_url(&info()), "http://127.0.0.1:4242/v1/health");
    }
}
