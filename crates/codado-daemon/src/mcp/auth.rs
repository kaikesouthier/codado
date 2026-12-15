//! OAuth for remote MCP servers (see `docs/MCP_PLAN.md` §8): the tokens codado holds, and the
//! sign-in flow.
//!
//! Tokens live in `<data_dir>/mcp/oauth/<id>.json` (owner-only, written atomically), one file per
//! server, never in a client message or an event. A token is bound to the server's URL: when the
//! configuration points the server somewhere else, the old token is never sent there.

use super::lock;
use async_trait::async_trait;
use codado_core::mcp::McpOAuthConfig;
use codado_core::now_ms;
use codado_mcp::oauth::{self, ClientCredentials, Discovery, Pkce, Tokens};
use codado_mcp::transport::http::Auth;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use sha2::Digest as _;
use std::time::Duration;

/// How long a sign-in waits for the browser to come back.
pub(crate) const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    /// The server URL the token is for.
    url: String,
    resource: String,
    token_endpoint: String,
    client: ClientCredentials,
    tokens: Tokens,
}

pub(crate) struct TokenStore {
    dir: PathBuf,
    cache: Mutex<HashMap<String, Option<Saved>>>,
    /// One refresh at a time (two requests that both got a 401 refresh once).
    refreshing: tokio::sync::Mutex<()>,
}

impl TokenStore {
    pub fn new(dir: PathBuf) -> Arc<Self> {
        Arc::new(Self { dir, cache: Mutex::new(HashMap::new()), refreshing: tokio::sync::Mutex::new(()) })
    }

    /// The token file of `id`. Ids are made of server names (letters, digits, `-`, `_`); anything
    /// else (a name that slipped past the checks) is hashed, so it can never name a path outside
    /// the token directory.
    fn path(&self, id: &str) -> PathBuf {
        let plain = !id.is_empty() && id.len() <= 100 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if plain {
            self.dir.join(format!("{id}.json"))
        } else {
            self.dir.join(format!("h-{}.json", &hex::encode(sha2::Sha256::digest(id.as_bytes()))[..32]))
        }
    }

    fn load(&self, id: &str) -> Option<Saved> {
        if let Some(v) = lock(&self.cache).get(id) {
            return v.clone();
        }
        let saved = std::fs::read(self.path(id)).ok().and_then(|b| serde_json::from_slice::<Saved>(&b).ok());
        lock(&self.cache).insert(id.to_owned(), saved.clone());
        saved
    }

    fn save(&self, id: &str, saved: Option<Saved>) -> Result<(), String> {
        let path = self.path(id);
        match &saved {
            Some(s) => {
                codado_core::paths::ensure_private_dir(&self.dir).map_err(|e| format!("cannot create {}: {e}", self.dir.display()))?;
                let bytes = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
                crate::util::write_atomic(&path, &bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            }
            None => match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot remove {}: {e}", path.display())),
            },
        }
        lock(&self.cache).insert(id.to_owned(), saved);
        Ok(())
    }

    /// Whether codado holds a token for this server at `url`.
    pub fn signed_in(&self, id: &str, url: &str) -> bool {
        self.load(id).is_some_and(|s| same_url(&s.url, url))
    }

    pub fn sign_out(&self, id: &str) -> Result<(), String> {
        self.save(id, None)
    }

    /// The `Auth` a transport to `url` uses.
    pub fn auth_for(self: &Arc<Self>, id: &str, url: &str) -> Arc<dyn Auth> {
        Arc::new(ServerAuth { store: self.clone(), id: id.to_owned(), url: url.to_owned() })
    }

    /// The tokens (and client secret) codado holds for `id`.
    pub fn values_of(&self, id: &str) -> Vec<String> {
        self.load(id)
            .map(|s| [Some(s.tokens.access_token), s.tokens.refresh_token, s.client.client_secret].into_iter().flatten().collect())
            .unwrap_or_default()
    }

    /// Every token codado holds (masked wherever text is stored or shown).
    pub fn secret_values(&self) -> Vec<String> {
        lock(&self.cache)
            .values()
            .flatten()
            .flat_map(|s| [Some(s.tokens.access_token.clone()), s.tokens.refresh_token.clone(), s.client.client_secret.clone()])
            .flatten()
            .collect()
    }

    async fn refresh(&self, id: &str, url: &str, rejected: Option<&str>) -> bool {
        let _one = self.refreshing.lock().await;
        let Some(saved) = self.load(id).filter(|s| same_url(&s.url, url)) else { return false };
        // Someone else already refreshed the token that was refused.
        if rejected.is_some_and(|r| r != saved.tokens.access_token) {
            return true;
        }
        let Some(rt) = saved.tokens.refresh_token.clone() else { return false };
        match oauth::refresh(&saved.token_endpoint, &saved.resource, &saved.client, &rt).await {
            Ok(tokens) => self.save(id, Some(Saved { tokens, ..saved })).is_ok(),
            Err(e) => {
                tracing::info!(server = id, "refreshing the MCP token failed: {e}");
                false
            }
        }
    }

    /// Starts signing in: discovery, registration, PKCE. Returns the address to open and the flow
    /// to finish ([`SignIn::finish`]). `challenge_scope`: the scope the server's 401 asked for.
    pub async fn begin(
        self: &Arc<Self>,
        id: &str,
        url: &str,
        resource_metadata: Option<&str>,
        challenge_scope: Option<&str>,
        cfg: Option<&McpOAuthConfig>,
    ) -> Result<(String, SignIn), String> {
        let server_url = url::Url::parse(url).map_err(|_| "the server's url is not valid".to_owned())?;
        let discovery = oauth::discover(&server_url, resource_metadata).await.map_err(|e| e.to_string())?;
        let (listener, redirect) = oauth::callback_listener().await.map_err(|e| e.to_string())?;
        let client = match cfg.and_then(|c| c.client_id.clone()).filter(|c| !c.trim().is_empty()) {
            Some(client_id) => ClientCredentials { client_id, client_secret: None },
            None => oauth::register(&discovery, &redirect).await.map_err(|e| e.to_string())?,
        };
        // The user's own scopes, else what the server's 401 asked for (the MCP authorization
        // spec's order), else every scope its metadata lists.
        let challenged: Vec<String> = challenge_scope.map(|s| s.split_whitespace().map(str::to_owned).collect()).unwrap_or_default();
        let scopes = cfg
            .map(|c| c.scopes.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| (!challenged.is_empty()).then_some(challenged))
            .unwrap_or_else(|| discovery.scopes.clone());
        let pkce = Pkce::new();
        let address = oauth::authorize_url(&discovery, &client, &redirect, &pkce, &scopes).map_err(|e| e.to_string())?;
        Ok((address, SignIn { store: self.clone(), id: id.to_owned(), url: url.to_owned(), discovery, client, pkce, redirect, listener }))
    }
}

/// A sign-in waiting for the browser.
pub(crate) struct SignIn {
    store: Arc<TokenStore>,
    id: String,
    url: String,
    discovery: Discovery,
    client: ClientCredentials,
    pkce: Pkce,
    redirect: String,
    listener: tokio::net::TcpListener,
}

impl SignIn {
    /// Waits for the code (at most [`SIGN_IN_TIMEOUT`]), trades it for tokens and keeps them.
    pub async fn finish(self) -> Result<(), String> {
        let code = oauth::wait_for_code(self.listener, &self.pkce.state, SIGN_IN_TIMEOUT).await.map_err(|e| e.to_string())?;
        let tokens = oauth::exchange_code(&self.discovery, &self.client, &code, &self.pkce, &self.redirect).await.map_err(|e| e.to_string())?;
        self.store.save(
            &self.id,
            Some(Saved {
                url: self.url,
                resource: self.discovery.resource,
                token_endpoint: self.discovery.server.token_endpoint,
                client: self.client,
                tokens,
            }),
        )
    }
}

struct ServerAuth {
    store: Arc<TokenStore>,
    id: String,
    url: String,
}

#[async_trait]
impl Auth for ServerAuth {
    async fn token(&self) -> Option<String> {
        let saved = self.store.load(&self.id).filter(|s| same_url(&s.url, &self.url))?;
        if saved.tokens.is_stale(now_ms()) && saved.tokens.refresh_token.is_some() && self.store.refresh(&self.id, &self.url, None).await {
            return self.store.load(&self.id).map(|s| s.tokens.access_token);
        }
        Some(saved.tokens.access_token)
    }

    async fn refresh(&self, rejected: Option<&str>) -> bool {
        self.store.refresh(&self.id, &self.url, rejected).await
    }
}

fn same_url(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_files_stay_in_their_directory() {
        let dir = tempfile::tempdir().unwrap();
        let oauth = dir.path().join("oauth");
        let store = TokenStore::new(oauth.clone());
        assert_eq!(store.path("user-gh"), oauth.join("user-gh.json"));
        for id in ["user-../../evil", "user-a/b", "user-a\\b", "", "user-c:d"] {
            let p = store.path(id);
            assert_eq!(p.parent(), Some(oauth.as_path()), "{id}");
            assert!(p.file_name().unwrap().to_string_lossy().starts_with("h-"), "{id}");
        }
    }

    #[test]
    fn a_servers_oauth_tokens_are_masked_in_what_it_says() {
        let dir = tempfile::tempdir().unwrap();
        let store = TokenStore::new(dir.path().join("oauth"));
        let saved = Saved {
            url: "https://h.example/mcp".into(),
            resource: "https://h.example/mcp".into(),
            token_endpoint: "https://h.example/token".into(),
            client: ClientCredentials { client_id: "codado".into(), client_secret: Some("client-secret-1".into()) },
            tokens: Tokens { access_token: "access-token-1".into(), refresh_token: Some("refresh-token-1".into()), expires_at: None, scope: None },
        };
        store.save("user-gh", Some(saved)).unwrap();
        assert_eq!(store.values_of("user-gh"), ["access-token-1", "refresh-token-1", "client-secret-1"]);
        assert!(store.values_of("user-other").is_empty());
        let (changed, _rx) = tokio::sync::mpsc::unbounded_channel();
        let env = super::super::server::Env { lookup: Box::new(|_| Ok(None)), env_remove: Vec::new(), tokens: Some(store.clone()), changed };
        let cfg = codado_core::mcp::McpServerConfig { url: Some("https://h.example/mcp".into()), ..Default::default() };
        let server = super::super::server::Server::new(super::super::ServerKey::user("gh"), cfg, String::new(), env, 0);
        assert_eq!(server.mask("Authorization: Bearer access-token-1 (refresh-token-1)"), "Authorization: Bearer [redacted] ([redacted])");
    }
}
