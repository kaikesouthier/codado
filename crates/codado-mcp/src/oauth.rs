//! The MCP authorization flow (MCP 2025-06-18, "Authorization") for remote servers:
//!
//! 1. Discovery: the protected resource metadata (RFC 9728) named by the server's 401 challenge or
//!    found at `/.well-known/oauth-protected-resource`, then the authorization server's metadata
//!    (RFC 8414, or OpenID discovery). Servers of the 2025-03-26 revision without resource
//!    metadata use their own origin as the authorization server.
//! 2. Dynamic client registration (RFC 7591) unless a client id is configured.
//! 3. Authorization code with PKCE (S256) and the `resource` parameter (RFC 8707), redirected to a
//!    one-shot loopback listener (RFC 8252).
//! 4. Token exchange and refresh.
//!
//! The MCP server itself must be `https` (or `http` on a loopback address), and so must every
//! endpoint of its authorization server: plain `http` on loopback only for a server on this
//! computer. No redirect is followed.

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
#[error("{0}")]
pub struct OAuthError(pub String);

fn err(msg: impl Into<String>) -> OAuthError {
    OAuthError(msg.into())
}

/// What the authorization server says about itself (the fields codado uses).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthServerMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub scopes_supported: Vec<String>,
    pub code_challenge_methods_supported: Vec<String>,
}

/// The outcome of discovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovery {
    pub server: AuthServerMetadata,
    /// The `resource` value to ask tokens for.
    pub resource: String,
    /// Scopes the resource lists (used when the user configured none).
    pub scopes: Vec<String>,
}

/// A registered (or configured) client.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientCredentials {
    pub client_id: String,
    pub client_secret: Option<String>,
}

impl std::fmt::Debug for ClientCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientCredentials").field("client_id", &self.client_id).field("client_secret", &self.client_secret.as_ref().map(|_| "<redacted>")).finish()
    }
}

/// Tokens from the token endpoint.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Ms since the epoch.
    pub expires_at: Option<i64>,
    pub scope: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens").field("expires_at", &self.expires_at).field("has_refresh", &self.refresh_token.is_some()).finish_non_exhaustive()
    }
}

impl Tokens {
    /// Expired, or expiring within a minute.
    pub fn is_stale(&self, now_ms: i64) -> bool {
        self.expires_at.is_some_and(|t| t - 60_000 <= now_ms)
    }
}

/// Whether `url` names this computer (a loopback address or `localhost`).
pub fn is_loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// Whether the MCP server whose `resource` (its address, or a parent of it on the same origin)
/// this is runs on this computer: only then may its authorization server use plain `http`.
fn local_resource(resource: &str) -> bool {
    url::Url::parse(resource).is_ok_and(|u| is_loopback(&u))
}

/// An endpoint codado may talk to: `https`, or, when `loopback_http` (the MCP server is on this
/// computer), `http` on a loopback address. A remote server whose sign-in went over plain `http`
/// would hand codes and tokens to anyone on the way.
pub fn check_endpoint(raw: &str, loopback_http: bool) -> Result<url::Url, OAuthError> {
    let url = url::Url::parse(raw.trim()).map_err(|_| err("the authorization server named an invalid address"))?;
    match url.scheme() {
        "https" => Ok(url),
        "http" if loopback_http && is_loopback(&url) => Ok(url),
        _ => Err(err(format!("{} is not https; codado only signs in over https", codado_provider::redact_url(raw)))),
    }
}

fn client() -> reqwest::Client {
    crate::transport::http::client()
}

async fn get_json(client: &reqwest::Client, url: &url::Url) -> Result<Option<Value>, OAuthError> {
    let resp = client
        .get(url.clone())
        .header("accept", "application/json")
        .header(crate::transport::http::VERSION_HEADER, crate::types::PROTOCOL_VERSION)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| err(format!("{} could not be reached: {}", codado_provider::redact_url(url.as_str()), e.without_url())))?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let body = crate::transport::http::read_body(resp, url).await.map_err(|e| err(e.to_string()))?;
    Ok(serde_json::from_slice(&body).ok())
}

/// `https://host/.well-known/<name><path>` (RFC 8414 §3.1 insertion), and without the path.
fn well_known(base: &url::Url, name: &str) -> Vec<url::Url> {
    let path = base.path().trim_end_matches('/');
    let mut out = Vec::new();
    let mut at = base.clone();
    at.set_query(None);
    at.set_fragment(None);
    if !path.is_empty() {
        at.set_path(&format!("/.well-known/{name}{path}"));
        out.push(at.clone());
    }
    at.set_path(&format!("/.well-known/{name}"));
    out.push(at);
    out
}

/// Finds the authorization server of the MCP server at `server_url`. `resource_metadata` is the
/// address the server's 401 challenge named, if it named one.
pub async fn discover(server_url: &url::Url, resource_metadata: Option<&str>) -> Result<Discovery, OAuthError> {
    let client = client();
    let local = is_loopback(server_url);
    if server_url.scheme() != "https" && !(server_url.scheme() == "http" && local) {
        return Err(err("codado signs in only to servers on https (or on this computer); this server's address is plain http"));
    }
    let resource = canonical_resource(server_url);
    let mut candidates = Vec::new();
    if let Some(m) = resource_metadata {
        let m = check_endpoint(m, local)?;
        if m.origin() != server_url.origin() {
            return Err(err("the server's resource metadata is on another origin"));
        }
        candidates.push(m);
    }
    candidates.extend(well_known(server_url, "oauth-protected-resource"));
    let mut prm: Option<Value> = None;
    for c in candidates {
        if let Some(v) = get_json(&client, &c).await? {
            prm = Some(v);
            break;
        }
    }
    let (issuer, scopes, resource) = match &prm {
        Some(p) => {
            let issuer = p
                .get("authorization_servers")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find_map(Value::as_str))
                .ok_or_else(|| err("the server's resource metadata names no authorization server"))?
                .to_owned();
            let scopes: Vec<String> = p.get("scopes_supported").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
            // The resource the server names for itself, if it is this server's address or a parent
            // of it (RFC 9728); else tokens are asked for this server's own address.
            let named = p.get("resource").and_then(Value::as_str).map(str::trim).filter(|r| !r.is_empty());
            let resource = match named {
                Some(r) if resource_covers(r, server_url) => r.to_owned(),
                _ => resource,
            };
            (issuer, scopes, resource)
        }
        // 2025-03-26: the server's own origin is the authorization server.
        None => (server_url.origin().ascii_serialization(), Vec::new(), resource),
    };
    let issuer_url = check_endpoint(&issuer, local)?;
    let mut meta: Option<AuthServerMetadata> = None;
    let mut urls = well_known(&issuer_url, "oauth-authorization-server");
    urls.extend(well_known(&issuer_url, "openid-configuration"));
    if !issuer_url.path().trim_end_matches('/').is_empty() {
        let mut appended = issuer_url.clone();
        appended.set_path(&format!("{}/.well-known/openid-configuration", issuer_url.path().trim_end_matches('/')));
        urls.push(appended);
    }
    for u in urls {
        if let Some(v) = get_json(&client, &u).await?
            && let Ok(m) = serde_json::from_value::<AuthServerMetadata>(v)
        {
            meta = Some(m);
            break;
        }
    }
    let server = match meta {
        Some(m) => {
            if !same_issuer(&m.issuer, &issuer) {
                return Err(err("the authorization server's metadata names another issuer"));
            }
            m
        }
        None if prm.is_none() => {
            // Default endpoints of the 2025-03-26 revision.
            let base = issuer_url.origin().ascii_serialization();
            AuthServerMetadata {
                issuer: base.clone(),
                authorization_endpoint: format!("{base}/authorize"),
                token_endpoint: format!("{base}/token"),
                registration_endpoint: Some(format!("{base}/register")),
                ..Default::default()
            }
        }
        None => return Err(err("the authorization server publishes no metadata")),
    };
    check_endpoint(&server.authorization_endpoint, local)?;
    check_endpoint(&server.token_endpoint, local)?;
    if let Some(r) = &server.registration_endpoint {
        check_endpoint(r, local)?;
    }
    if !server.code_challenge_methods_supported.is_empty() && !server.code_challenge_methods_supported.iter().any(|m| m == "S256") {
        return Err(err("the authorization server does not support PKCE with S256"));
    }
    Ok(Discovery { server, resource, scopes })
}

fn same_issuer(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

/// Whether the `resource` a server's metadata names covers `server_url` (RFC 9728): same scheme,
/// host and port, no query or fragment, and a path that is the server's own or a parent of it at
/// a `/` boundary. A plain string prefix would let `https://x.example` cover
/// `https://x.example.evil.net/mcp`, and that server would get tokens meant for another.
fn resource_covers(named: &str, server_url: &url::Url) -> bool {
    let Ok(r) = url::Url::parse(named) else { return false };
    if r.scheme() != server_url.scheme() || r.host() != server_url.host() || r.port_or_known_default() != server_url.port_or_known_default() {
        return false;
    }
    if r.query().is_some() || r.fragment().is_some() || !r.username().is_empty() || r.password().is_some() {
        return false;
    }
    let base = r.path().trim_end_matches('/');
    let path = server_url.path();
    path.trim_end_matches('/') == base || path.starts_with(&format!("{base}/"))
}

/// The server's address as the `resource` parameter: no fragment, no query.
pub fn canonical_resource(url: &url::Url) -> String {
    let mut u = url.clone();
    u.set_fragment(None);
    u.set_query(None);
    let s = u.to_string();
    if u.path() == "/" { s.trim_end_matches('/').to_owned() } else { s }
}

/// Registers codado with the authorization server (RFC 7591) for `redirect_uri`.
pub async fn register(d: &Discovery, redirect_uri: &str) -> Result<ClientCredentials, OAuthError> {
    let Some(endpoint) = d.server.registration_endpoint.as_deref() else {
        return Err(err("the authorization server does not let clients register themselves; set `oauth.client_id` for this server in config.toml"));
    };
    let url = check_endpoint(endpoint, local_resource(&d.resource))?;
    let body = json!({
        "client_name": "codado",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    let resp = client()
        .post(url.clone())
        .json(&body)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| err(format!("registering with the authorization server failed: {}", e.without_url())))?;
    let status = resp.status();
    let bytes = crate::transport::http::read_body(resp, &url).await.map_err(|e| err(e.to_string()))?;
    if !status.is_success() {
        return Err(err(format!("the authorization server refused the registration (HTTP {}){}", status.as_u16(), crate::transport::http::snippet(&bytes))));
    }
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| err("the registration answer is not JSON"))?;
    let client_id = v.get("client_id").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| err("the registration answer has no client_id"))?;
    Ok(ClientCredentials { client_id: client_id.to_owned(), client_secret: v.get("client_secret").and_then(Value::as_str).map(str::to_owned) })
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// A PKCE pair and a state value for one sign-in.
#[derive(Clone)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl Pkce {
    pub fn new() -> Self {
        let mut v = [0u8; 32];
        rand::fill(&mut v[..]);
        let mut s = [0u8; 16];
        rand::fill(&mut s[..]);
        let verifier = b64url(&v);
        let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
        Self { verifier, challenge, state: b64url(&s) }
    }
}

impl Default for Pkce {
    fn default() -> Self {
        Self::new()
    }
}

/// The address the user opens to sign in.
pub fn authorize_url(d: &Discovery, client: &ClientCredentials, redirect_uri: &str, pkce: &Pkce, scopes: &[String]) -> Result<String, OAuthError> {
    let mut url = check_endpoint(&d.server.authorization_endpoint, local_resource(&d.resource))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", &client.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &pkce.state)
            .append_pair("resource", &d.resource);
        if !scopes.is_empty() {
            q.append_pair("scope", &scopes.join(" "));
        }
    }
    Ok(url.to_string())
}

async fn token_request(token_endpoint: &str, resource: &str, form: &[(&str, &str)], previous_refresh: Option<&str>) -> Result<Tokens, OAuthError> {
    let url = check_endpoint(token_endpoint, local_resource(resource))?;
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form.iter()).finish();
    let resp = client()
        .post(url.clone())
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .body(body)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| err(format!("the token endpoint could not be reached: {}", e.without_url())))?;
    let status = resp.status();
    let bytes = crate::transport::http::read_body(resp, &url).await.map_err(|e| err(e.to_string()))?;
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !status.is_success() {
        let code = v.get("error").and_then(Value::as_str).unwrap_or("");
        return Err(err(format!("the authorization server refused the token request (HTTP {}{})", status.as_u16(), if code.is_empty() { String::new() } else { format!(", {}", crate::transport::log_line(code)) })));
    }
    let access = v.get("access_token").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| err("the token answer has no access_token"))?;
    let expires_at = v.get("expires_in").and_then(Value::as_i64).map(|s| codado_core::now_ms() + s.max(0) * 1000);
    Ok(Tokens {
        access_token: access.to_owned(),
        refresh_token: v.get("refresh_token").and_then(Value::as_str).map(str::to_owned).or_else(|| previous_refresh.map(str::to_owned)),
        expires_at,
        scope: v.get("scope").and_then(Value::as_str).map(str::to_owned),
    })
}

/// Trades the code the redirect brought for tokens.
pub async fn exchange_code(d: &Discovery, client: &ClientCredentials, code: &str, pkce: &Pkce, redirect_uri: &str) -> Result<Tokens, OAuthError> {
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client.client_id.as_str()),
        ("code_verifier", pkce.verifier.as_str()),
        ("resource", d.resource.as_str()),
    ];
    if let Some(s) = &client.client_secret {
        form.push(("client_secret", s.as_str()));
    }
    token_request(&d.server.token_endpoint, &d.resource, &form, None).await
}

/// A new access token from the refresh token.
pub async fn refresh(token_endpoint: &str, resource: &str, client: &ClientCredentials, refresh_token: &str) -> Result<Tokens, OAuthError> {
    let mut form = vec![("grant_type", "refresh_token"), ("refresh_token", refresh_token), ("client_id", client.client_id.as_str()), ("resource", resource)];
    if let Some(s) = &client.client_secret {
        form.push(("client_secret", s.as_str()));
    }
    token_request(token_endpoint, resource, &form, Some(refresh_token)).await
}

/// A loopback listener for the redirect: `http://127.0.0.1:<port>/callback`.
pub async fn callback_listener() -> Result<(TcpListener, String), OAuthError> {
    let l = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| err(format!("cannot listen for the sign-in redirect: {e}")))?;
    let port = l.local_addr().map_err(|e| err(e.to_string()))?.port();
    Ok((l, format!("http://127.0.0.1:{port}/callback")))
}

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>codado</title><body style=\"font-family:sans-serif;margin:3em\"><h2>Signed in</h2><p>You can close this window and go back to codado.</p>";
const FAILED_PAGE: &str = "<!doctype html><meta charset=utf-8><title>codado</title><body style=\"font-family:sans-serif;margin:3em\"><h2>Sign-in failed</h2><p>Go back to codado and try again.</p>";

/// Waits for the browser to come back with `state`; returns the authorization code. Requests
/// without the right `state` (another page probing the port) are answered and ignored.
pub async fn wait_for_code(listener: TcpListener, state: &str, timeout: Duration) -> Result<String, OAuthError> {
    let wait = async {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                // A failing accept (out of file handles) fails again at once: wait a little
                // instead of spinning until the sign-in times out.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let mut buf = vec![0u8; 8192];
            let mut n = 0;
            let read = tokio::time::timeout(Duration::from_secs(10), async {
                while n < buf.len() {
                    let m = sock.read(&mut buf[n..]).await.unwrap_or(0);
                    if m == 0 {
                        break;
                    }
                    n += m;
                    if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
            })
            .await;
            if read.is_err() {
                continue;
            }
            let head = String::from_utf8_lossy(&buf[..n]);
            let target = head.lines().next().and_then(|l| l.split(' ').nth(1)).unwrap_or("");
            let parsed = url::Url::parse(&format!("http://127.0.0.1{target}")).ok();
            let params: Vec<(String, String)> = parsed.as_ref().map(|u| u.query_pairs().into_owned().collect()).unwrap_or_default();
            let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            let on_path = parsed.as_ref().is_some_and(|u| u.path() == "/callback");
            let ours = on_path && get("state").as_deref() == Some(state);
            let (page, outcome) = if !ours {
                (FAILED_PAGE, None)
            } else if let Some(code) = get("code").filter(|c| !c.is_empty()) {
                (DONE_PAGE, Some(Ok(code)))
            } else {
                let e = get("error").unwrap_or_else(|| "no code".to_owned());
                (FAILED_PAGE, Some(Err(err(format!("the sign-in was not completed ({})", crate::transport::log_line(&e))))))
            };
            let status = if ours { "200 OK" } else { "400 Bad Request" };
            let resp = format!("HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\ncache-control: no-store\r\n\r\n{page}", page.len());
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
            if let Some(o) = outcome {
                return o;
            }
        }
    };
    tokio::time::timeout(timeout, wait).await.map_err(|_| err("the sign-in timed out"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_loopback_endpoints() {
        assert!(check_endpoint("https://auth.example.com/token", false).is_ok());
        assert!(check_endpoint("http://127.0.0.1:9/token", true).is_ok());
        assert!(check_endpoint("http://localhost:9/token", true).is_ok());
        assert!(check_endpoint("http://auth.example.com/token", true).is_err());
        assert!(check_endpoint("javascript:alert(1)", true).is_err());
        // Plain http on loopback only for a server that is itself on this computer.
        assert!(check_endpoint("http://127.0.0.1:9/token", false).is_err());
        assert!(check_endpoint("http://localhost:9/token", false).is_err());
    }

    #[tokio::test]
    async fn no_sign_in_to_a_remote_server_over_plain_http() {
        let e = discover(&url::Url::parse("http://mcp.example.com/mcp").unwrap(), None).await.unwrap_err();
        assert!(e.0.contains("https"), "{e}");
    }

    #[test]
    fn a_named_resource_must_be_this_server_or_a_parent_path_on_the_same_origin() {
        let server = url::Url::parse("https://x.example/tenant/mcp").unwrap();
        for ok in ["https://x.example/tenant/mcp", "https://x.example/tenant/mcp/", "https://x.example/tenant", "https://x.example/tenant/", "https://x.example", "https://x.example/", "https://X.EXAMPLE:443/tenant"] {
            assert!(resource_covers(ok, &server), "{ok}");
        }
        for bad in [
            // A string prefix that is another host, another path segment, another port or scheme.
            "https://x.exam",
            "https://x.example/ten",
            "https://x.example/tenant/mcp-other",
            "https://x.example:8443/tenant",
            "http://x.example/tenant",
            "https://evil.example/tenant/mcp",
            "https://x.example/tenant?q=1",
            "https://x.example/tenant#f",
            "not a url",
        ] {
            assert!(!resource_covers(bad, &server), "{bad}");
        }
        // The evil server `x.example.evil.net` cannot claim tokens for `x.example`.
        assert!(!resource_covers("https://x.example", &url::Url::parse("https://x.example.evil.net/mcp").unwrap()));
    }

    #[test]
    fn well_known_addresses_insert_the_path() {
        let u = url::Url::parse("https://x.example/tenant/mcp?q=1").unwrap();
        let got: Vec<String> = well_known(&u, "oauth-protected-resource").iter().map(|u| u.to_string()).collect();
        assert_eq!(got, ["https://x.example/.well-known/oauth-protected-resource/tenant/mcp", "https://x.example/.well-known/oauth-protected-resource"]);
        assert_eq!(canonical_resource(&url::Url::parse("https://x.example/").unwrap()), "https://x.example");
        assert_eq!(canonical_resource(&url::Url::parse("https://x.example/mcp#f").unwrap()), "https://x.example/mcp");
    }

    #[test]
    fn pkce_challenge_is_the_s256_of_the_verifier() {
        let p = Pkce::new();
        assert!(p.verifier.len() >= 43);
        assert_eq!(p.challenge, b64url(&Sha256::digest(p.verifier.as_bytes())));
        assert_ne!(p.state, Pkce::new().state);
        let d = Discovery {
            server: AuthServerMetadata { authorization_endpoint: "https://a.example/authorize".into(), ..Default::default() },
            resource: "https://x.example/mcp".into(),
            scopes: vec![],
        };
        let url = authorize_url(&d, &ClientCredentials { client_id: "c1".into(), client_secret: None }, "http://127.0.0.1:5/callback", &p, &["read".into()]).unwrap();
        assert!(url.contains("code_challenge_method=S256") && url.contains("resource=https%3A%2F%2Fx.example%2Fmcp") && url.contains("scope=read"));
    }

    #[tokio::test]
    async fn the_callback_listener_ignores_strangers_and_returns_the_code() {
        let (listener, redirect) = callback_listener().await.unwrap();
        let addr = redirect.trim_start_matches("http://").trim_end_matches("/callback").to_owned();
        let wait = tokio::spawn(wait_for_code(listener, "s123", Duration::from_secs(10)));
        let hit = |path: String| {
            let addr = addr.clone();
            async move {
                let mut s = tokio::net::TcpStream::connect(&addr).await.unwrap();
                s.write_all(format!("GET {path} HTTP/1.1\r\nhost: x\r\n\r\n").as_bytes()).await.unwrap();
                let mut out = String::new();
                let _ = s.read_to_string(&mut out).await;
                out
            }
        };
        assert!(hit("/callback?code=evil&state=wrong".into()).await.starts_with("HTTP/1.1 400"));
        assert!(hit("/callback?code=abc&state=s123".into()).await.starts_with("HTTP/1.1 200"));
        assert_eq!(wait.await.unwrap().unwrap(), "abc");
    }
}
