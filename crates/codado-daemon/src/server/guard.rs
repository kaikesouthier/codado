//! Router-wide screening of every request, applied once by a single middleware layer so that a
//! route added later is covered by default:
//!
//! * the `Host` header must name the loopback interface (DNS-rebinding defence);
//! * an `Origin` header (only browsers send one) must be on an exact allowlist: the desktop
//!   webview's origins plus the dev origins an operator configured. No wildcard ports, no `null`;
//! * CORS for the attachment routes, built from the same allowlist: a preflight is answered here
//!   and responses to allowed origins carry the CORS headers. `/v1/health` and `/v1/ws` never do;
//! * every response gets `nosniff`, `no-referrer` and `no-store`.
//!
//! The token is still required by the handlers: Origin and Host checks are defence in depth, the
//! token is the barrier (see docs/desktop/PROTOCOL_ADDITIONS.md, "Security rules").

use super::error_response;
use crate::util::constant_time_eq;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;

/// Origins of codado's own pages: the desktop webview (Tauri 2 uses `tauri://localhost` on macOS
/// and Linux and `http(s)://tauri.localhost` on Windows). Nothing else is allowed by default.
pub(crate) const BUILTIN_ORIGINS: &[&str] = &["tauri://localhost", "http://tauri.localhost", "https://tauri.localhost"];

/// Comma-separated extra origins for development (the Vite dev server, Playwright). Read from the
/// daemon's own environment, which neither a page nor the agent's tools can change.
pub(crate) const DEV_ORIGINS_ENV: &str = "CODADO_DEV_ORIGINS";

/// Largest value `Access-Control-Max-Age` takes in browsers that cap it.
const PREFLIGHT_MAX_AGE: &str = "600";

/// The exact set of browser origins that may talk to the daemon.
#[derive(Clone, Debug)]
pub(crate) struct OriginPolicy {
    allowed: Arc<[String]>,
}

impl OriginPolicy {
    /// The built-in origins plus `extra`. Entries that are not a plain `scheme://host[:port]`
    /// origin (wildcards, `null`, paths, userinfo) are dropped and returned for logging.
    pub(crate) fn new<I>(extra: I) -> (Self, Vec<String>)
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        let mut allowed: Vec<String> = BUILTIN_ORIGINS.iter().map(|s| (*s).to_owned()).collect();
        let mut rejected = Vec::new();
        for raw in extra {
            let raw = raw.as_ref().trim();
            if raw.is_empty() {
                continue;
            }
            match normalize_origin(raw) {
                Some(origin) => {
                    if !allowed.contains(&origin) {
                        allowed.push(origin);
                    }
                }
                None => rejected.push(raw.to_owned()),
            }
        }
        (Self { allowed: allowed.into() }, rejected)
    }

    /// The policy for this process: built-ins plus `CODADO_DEV_ORIGINS`.
    pub(crate) fn from_env() -> Self {
        let list = std::env::var(DEV_ORIGINS_ENV).unwrap_or_default();
        let (policy, rejected) = Self::new(list.split(','));
        for origin in rejected {
            tracing::warn!("ignoring {DEV_ORIGINS_ENV} entry {origin:?}: it must be an exact origin like http://localhost:5173");
        }
        policy
    }

    /// Whether the `Origin` header value is exactly one of the allowed origins.
    #[cfg(test)]
    pub(crate) fn allows(&self, origin: &str) -> bool {
        normalize_origin(origin).is_some_and(|o| self.allowed.contains(&o))
    }

    /// `origin` as it must be echoed in `Access-Control-Allow-Origin`, when allowed.
    fn canonical(&self, origin: &str) -> Option<&str> {
        let o = normalize_origin(origin)?;
        self.allowed.iter().map(String::as_str).find(|a| *a == o)
    }
}

/// `scheme://host[:port]` in lowercase, or `None` for anything else: `null`, wildcards, paths,
/// queries, userinfo, empty hosts, non-numeric ports.
fn normalize_origin(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    let (scheme, authority) = s.split_once("://")?;
    let mut chars = scheme.chars();
    let scheme_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.'));
    if !scheme_ok {
        return None;
    }
    let (host, port) = split_host_port(authority)?;
    let host_ok = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(addr) => !addr.is_empty() && addr.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.'),
        None => {
            !host.is_empty()
                && !host.starts_with('.')
                && !host.ends_with('.')
                && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        }
    };
    if !host_ok {
        return None;
    }
    match port {
        None => Some(format!("{scheme}://{host}")),
        Some(p) => {
            let digits = !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| p.parse::<u16>().ok()).flatten().filter(|n| *n != 0).map(|n| format!("{scheme}://{host}:{n}"))
        }
    }
}

/// Splits `host[:port]`, keeping the brackets of an IPv6 literal on the host.
fn split_host_port(authority: &str) -> Option<(&str, Option<&str>)> {
    if authority.starts_with('[') {
        let close = authority.find(']')?;
        let (host, tail) = authority.split_at(close + 1);
        let port = match tail {
            "" => None,
            t => Some(t.strip_prefix(':')?),
        };
        Some((host, port))
    } else {
        Some(authority.split_once(':').map_or((authority, None), |(h, p)| (h, Some(p))))
    }
}

/// Rejects DNS-rebinding attempts: the Host must name the loopback interface.
pub(crate) fn host_allowed(headers: &HeaderMap, port: u16) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else { return true };
    let host = host.trim().to_ascii_lowercase();
    let (name, host_port) = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((addr, tail)) => (format!("[{addr}]"), tail.strip_prefix(':')),
            None => return false,
        }
    } else {
        match host.rsplit_once(':') {
            Some((n, p)) => (n.to_owned(), Some(p)),
            None => (host.clone(), None),
        }
    };
    let loopback = matches!(name.as_str(), "127.0.0.1" | "localhost" | "[::1]");
    loopback && host_port.is_none_or(|p| p.parse::<u16>().ok() == Some(port))
}

/// What a request's `Origin` header says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RequestOrigin<'a> {
    /// No header: a non-browser client (CLI, TUI, handoff).
    None,
    Present(&'a str),
    /// More than one header, or one that is not text.
    Malformed,
}

pub(crate) fn request_origin(headers: &HeaderMap) -> RequestOrigin<'_> {
    let mut values = headers.get_all(header::ORIGIN).iter();
    let Some(first) = values.next() else { return RequestOrigin::None };
    if values.next().is_some() {
        return RequestOrigin::Malformed;
    }
    first.to_str().map_or(RequestOrigin::Malformed, RequestOrigin::Present)
}

/// The state of the request-screening middleware.
#[derive(Clone)]
pub(crate) struct Guard {
    pub port: u16,
    pub origins: OriginPolicy,
}

/// `/v1/attachments` and `/v1/attachments/<id>`: the only routes a browser page may call.
fn is_attachment_route(path: &str) -> bool {
    path == "/v1/attachments" || path.strip_prefix("/v1/attachments/").is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

/// The middleware: Host, then Origin, then CORS for the attachment routes, then hardened headers.
pub(crate) async fn screen(State(guard): State<Guard>, req: Request, next: Next) -> Response {
    if !host_allowed(req.headers(), guard.port) {
        return finish(error_response(StatusCode::FORBIDDEN, "forbidden", "invalid Host header"));
    }
    let allowed_origin = match request_origin(req.headers()) {
        RequestOrigin::None => None,
        RequestOrigin::Present(o) => match guard.origins.canonical(o) {
            Some(canonical) => Some(canonical.to_owned()),
            None => {
                return finish(error_response(StatusCode::FORBIDDEN, "forbidden", "this Origin is not allowed"));
            }
        },
        RequestOrigin::Malformed => {
            return finish(error_response(StatusCode::FORBIDDEN, "forbidden", "invalid Origin header"));
        }
    };
    let cors = allowed_origin.filter(|_| is_attachment_route(req.uri().path()));
    if let Some(origin) = &cors
        && req.method() == Method::OPTIONS
        && req.headers().contains_key("access-control-request-method")
    {
        return finish(preflight(req.headers(), origin));
    }
    let mut resp = next.run(req).await;
    if let Some(origin) = &cors {
        add_cors(resp.headers_mut(), origin);
    }
    finish(resp)
}

/// Answers a CORS preflight for an allowed origin (no token: browsers never send credentials
/// with a preflight; the real request is still authenticated by its handler).
fn preflight(request: &HeaderMap, origin: &str) -> Response {
    let method_ok = request
        .get("access-control-request-method")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|m| matches!(m.trim().to_ascii_uppercase().as_str(), "GET" | "POST"));
    if !method_ok {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    let h = resp.headers_mut();
    add_cors(h, origin);
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST"));
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("Authorization, Content-Type"));
    h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static(PREFLIGHT_MAX_AGE));
    resp
}

fn add_cors(h: &mut HeaderMap, origin: &str) {
    if let Ok(v) = HeaderValue::from_str(origin) {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        h.append(header::VARY, HeaderValue::from_static("Origin"));
        // The only response header a page needs beyond the CORS-safelisted ones.
        h.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, HeaderValue::from_static("Content-Disposition"));
    }
}

/// Headers every response carries, whatever route produced it.
fn finish(mut resp: Response) -> Response {
    if resp.status() == StatusCode::SWITCHING_PROTOCOLS {
        return resp;
    }
    let h = resp.headers_mut();
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

/// What a request presented as credentials.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Credentials {
    Valid,
    /// A token was presented and it is wrong.
    Invalid,
    /// No token anywhere (a WebSocket may still authenticate in its first frame).
    Absent,
}

/// The token from `Authorization: Bearer <token>`.
pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.trim().split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Checks the credentials of a request against the daemon token.
///
/// The `Authorization` header is always accepted. The `?token=` query form exists for non-browser
/// clients and WebSocket handshakes; on a request that carries an `Origin` header (a browser) it
/// is honoured only when `query_for_browsers` is set (the WebSocket, which cannot send headers),
/// so a page's HTTP calls must use the header.
pub(crate) fn credentials(
    token: &str,
    headers: &HeaderMap,
    query_token: Option<&str>,
    query_for_browsers: bool,
) -> Credentials {
    let from_query = query_token.filter(|_| query_for_browsers || !headers.contains_key(header::ORIGIN));
    let presented = [from_query, bearer_token(headers)];
    if presented.iter().flatten().any(|t| constant_time_eq(t.as_bytes(), token.as_bytes())) {
        Credentials::Valid
    } else if presented.iter().any(Option::is_some) {
        Credentials::Invalid
    } else {
        Credentials::Absent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderName;

    fn headers(pairs: &[(HeaderName, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(k.clone(), HeaderValue::from_str(v).unwrap());
        }
        h
    }

    fn policy(extra: &[&str]) -> OriginPolicy {
        OriginPolicy::new(extra.iter().copied()).0
    }

    #[test]
    fn builtin_origins_are_the_desktop_webview_only() {
        let p = policy(&[]);
        for ok in ["tauri://localhost", "http://tauri.localhost", "https://tauri.localhost", "TAURI://LocalHost"] {
            assert!(p.allows(ok), "{ok}");
        }
        for bad in [
            "null",
            "",
            "https://evil.com",
            "http://localhost",
            "http://localhost:3000",
            "https://127.0.0.1",
            "http://127.0.0.1:5173",
            "http://[::1]:8080",
            "http://localhost.evil.com",
            "http://tauri.localhost.evil.com",
            "http://tauri.localhost:8080",
            "tauri://localhost/",
            "tauri://localhost/x",
            "http://tauri.localhost@evil.com",
            "file://",
            "chrome-extension://x",
        ] {
            assert!(!p.allows(bad), "{bad:?}");
        }
    }

    #[test]
    fn configured_origins_are_exact_and_never_wildcards() {
        let (p, rejected) = OriginPolicy::new([
            "http://localhost:5173",
            " http://127.0.0.1:4173 ",
            "https://app.example",
            "null",
            "*",
            "http://localhost:*",
            "http://*.example",
            "http://localhost:5173/",
            "http://user@localhost:1",
            "http://localhost:0",
            "http://localhost:99999",
            "localhost:5173",
            "http://",
            "http://:5173",
            "",
        ]);
        assert!(p.allows("http://localhost:5173"));
        assert!(p.allows("http://127.0.0.1:4173"));
        assert!(p.allows("https://app.example"));
        assert!(!p.allows("http://localhost:5174"), "no port wildcard");
        assert!(!p.allows("http://localhost"), "the port is part of the origin");
        assert!(!p.allows("null"));
        assert_eq!(
            rejected,
            [
                "null",
                "*",
                "http://localhost:*",
                "http://*.example",
                "http://localhost:5173/",
                "http://user@localhost:1",
                "http://localhost:0",
                "http://localhost:99999",
                "localhost:5173",
                "http://",
                "http://:5173",
            ]
        );
    }

    #[test]
    fn ipv6_origins_normalize() {
        assert_eq!(normalize_origin("http://[::1]:8080").as_deref(), Some("http://[::1]:8080"));
        assert_eq!(normalize_origin("HTTP://[::1]").as_deref(), Some("http://[::1]"));
        assert_eq!(normalize_origin("http://[]:80"), None);
        assert_eq!(normalize_origin("http://[::1"), None);
    }

    #[test]
    fn hosts() {
        assert!(host_allowed(&HeaderMap::new(), 80));
        assert!(host_allowed(&headers(&[(header::HOST, "127.0.0.1:4242")]), 4242));
        assert!(host_allowed(&headers(&[(header::HOST, "localhost:4242")]), 4242));
        assert!(host_allowed(&headers(&[(header::HOST, "[::1]:4242")]), 4242));
        assert!(host_allowed(&headers(&[(header::HOST, "localhost")]), 4242));
        assert!(!host_allowed(&headers(&[(header::HOST, "127.0.0.1:1")]), 4242));
        assert!(!host_allowed(&headers(&[(header::HOST, "evil.com:4242")]), 4242));
        assert!(!host_allowed(&headers(&[(header::HOST, "127.0.0.1.nip.io:4242")]), 4242));
        assert!(!host_allowed(&headers(&[(header::HOST, "localhost.evil.com")]), 4242));
    }

    #[test]
    fn request_origin_shapes() {
        assert_eq!(request_origin(&HeaderMap::new()), RequestOrigin::None);
        assert_eq!(request_origin(&headers(&[(header::ORIGIN, "null")])), RequestOrigin::Present("null"));
        let mut two = HeaderMap::new();
        two.append(header::ORIGIN, HeaderValue::from_static("tauri://localhost"));
        two.append(header::ORIGIN, HeaderValue::from_static("https://evil.com"));
        assert_eq!(request_origin(&two), RequestOrigin::Malformed);
        let mut binary = HeaderMap::new();
        binary.insert(header::ORIGIN, HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap());
        assert_eq!(request_origin(&binary), RequestOrigin::Malformed);
    }

    #[test]
    fn attachment_routes_only() {
        assert!(is_attachment_route("/v1/attachments"));
        assert!(is_attachment_route("/v1/attachments/att_01"));
        assert!(!is_attachment_route("/v1/attachments/"));
        assert!(!is_attachment_route("/v1/attachments/a/b"));
        assert!(!is_attachment_route("/v1/health"));
        assert!(!is_attachment_route("/v1/ws"));
        assert!(!is_attachment_route("/v1/attachmentsx"));
    }

    #[test]
    fn credentials_prefer_the_header_and_restrict_the_query_form_for_browsers() {
        let bearer = |t: &str| headers(&[(header::AUTHORIZATION, &format!("Bearer {t}"))]);
        assert_eq!(credentials("tok", &bearer("tok"), None, false), Credentials::Valid);
        assert_eq!(credentials("tok", &bearer("nope"), None, false), Credentials::Invalid);
        assert_eq!(credentials("tok", &HeaderMap::new(), None, false), Credentials::Absent);
        assert_eq!(credentials("tok", &HeaderMap::new(), Some("tok"), false), Credentials::Valid);
        assert_eq!(credentials("tok", &HeaderMap::new(), Some("bad"), false), Credentials::Invalid);
        // Case-insensitive scheme, extra spaces tolerated.
        assert_eq!(credentials("tok", &headers(&[(header::AUTHORIZATION, "bearer  tok")]), None, false), Credentials::Valid);
        assert_eq!(credentials("tok", &headers(&[(header::AUTHORIZATION, "Basic tok")]), None, false), Credentials::Absent);
        // A browser request (Origin present): the query token only counts where headers are impossible.
        let with_origin = headers(&[(header::ORIGIN, "tauri://localhost")]);
        assert_eq!(credentials("tok", &with_origin, Some("tok"), false), Credentials::Absent);
        assert_eq!(credentials("tok", &with_origin, Some("tok"), true), Credentials::Valid);
        let mut both = with_origin.clone();
        both.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer tok"));
        assert_eq!(credentials("tok", &both, Some("bad"), false), Credentials::Valid);
    }
}
