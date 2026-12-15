//! What Settings › MCP and the TUI call: `list_mcp_servers`, `add_mcp_server`,
//! `update_mcp_server`, `remove_mcp_server`, `restart_mcp_server`, `mcp_server_log`,
//! `trust_mcp_server`, `mcp_sign_in`, `mcp_sign_out`.
//!
//! User servers are `[mcp.servers.<name>]` tables of `config.toml`, edited in place (comments
//! and formatting kept). A value the client marks secret goes to `<config_dir>/.env` as
//! `CODADO_MCP_<SERVER>_<NAME>` (headers: `CODADO_MCP_<SERVER>_H_<NAME>`) and the entry refers
//! to it as `${...}`: the value itself is never written to `config.toml`, never sent back, and
//! never inherited by a shell command.

use super::ServerKey;
use crate::hub::{HubError, HubInner, HubResult};
use crate::settings;
use codado_core::mcp::{
    DEFAULT_STARTUP_TIMEOUT_SECS, DEFAULT_TOOL_TIMEOUT_SECS, ListMcpServersResult, MAX_STARTUP_TIMEOUT_SECS, MAX_TOOL_TIMEOUT_SECS, McpServerConfig,
    McpServerEdit, McpServerLogResult, McpServerResult, McpSignInResult, McpTransportKind, McpValueEdit,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use toml_edit::{Item, TableLike};

/// Entries of `env` or `headers` a server may have.
const MAX_ENTRIES: usize = 64;
/// Characters of one value.
const MAX_VALUE_CHARS: usize = 8_192;
const MAX_ARGS: usize = 256;
const MAX_TOOL_PATTERNS: usize = 256;
const MAX_STARTUP_SECS: u64 = MAX_STARTUP_TIMEOUT_SECS;
const MAX_TOOL_SECS: u64 = MAX_TOOL_TIMEOUT_SECS;
/// What a command says about a name that is not a server name.
const BAD_NAME: &str = "server names are 1 to 32 characters of a-z, A-Z, 0-9, - and _ (no __, no _ at either end)";

fn invalid(msg: impl Into<String>) -> HubError {
    HubError::Invalid(msg.into())
}

fn upper(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect()
}

/// The `.env` variable of a secret value of `server`.
fn secret_var(server: &str, name: &str, header: bool) -> String {
    format!("CODADO_MCP_{}_{}{}", upper(server), if header { "H_" } else { "" }, upper(name))
}

/// The secrets this server's entry stores itself: each value that is exactly `${<its own
/// variable>}` for its key. A prefix match would also take another server's (`a` and `a_b` share
/// `CODADO_MCP_A_`), and removing `a` would then delete `a_b`'s secrets.
fn own_vars(server: &str, cfg: &McpServerConfig) -> Vec<String> {
    let mine = |k: &str, v: &str, header: bool| {
        let var = secret_var(server, k, header);
        (v.trim() == format!("${{{var}}}")).then_some(var)
    };
    let mut out: Vec<String> =
        cfg.env.iter().filter_map(|(k, v)| mine(k, v, false)).chain(cfg.headers.iter().filter_map(|(k, v)| mine(k, v, true))).collect();
    out.sort();
    out.dedup();
    out
}

/// Every variable an entry refers to.
fn referenced(cfg: &McpServerConfig) -> Vec<String> {
    super::variables_of(cfg)
}

/// Refuses secrets whose `.env` variable another server (or another key of this one) uses
/// already: `a` + `B_C` and `a_b` + `C` are both `CODADO_MCP_A_B_C`, and one would overwrite, or
/// read, the other's secret.
fn check_collisions(server: &str, cfg: &McpServerConfig, secrets: &[(String, String)], others: &BTreeMap<String, McpServerConfig>) -> HubResult<()> {
    for (var, _) in secrets {
        let refers = |v: &String| codado_mcp::names::referenced_vars(v).contains(var);
        let keys: Vec<String> = cfg
            .env
            .iter()
            .filter(|(_, v)| refers(v))
            .map(|(k, _)| format!("env {k}"))
            .chain(cfg.headers.iter().filter(|(_, v)| refers(v)).map(|(k, _)| format!("header {k}")))
            .collect();
        if keys.len() > 1 {
            return Err(invalid(format!("{} would be stored under the same name ({var}); rename one", keys.join(" and "))));
        }
        if let Some((other, _)) = others.iter().find(|(n, c)| n.as_str() != server && referenced(c).contains(var)) {
            return Err(invalid(format!(
                "the secret would be stored as {var}, which the server `{other}` already uses; rename the server or the variable"
            )));
        }
    }
    Ok(())
}

fn check_value(what: &str, v: &str, one_line: bool) -> HubResult<()> {
    if v.chars().count() > MAX_VALUE_CHARS {
        return Err(invalid(format!("{what}: at most {MAX_VALUE_CHARS} characters")));
    }
    if v.contains('\0') || (one_line && v.contains(['\r', '\n'])) {
        return Err(invalid(format!("{what}: no line breaks or NUL characters")));
    }
    Ok(())
}

fn check_env_name(k: &str) -> HubResult<()> {
    let ok = !k.is_empty()
        && k.len() <= 128
        && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !k.starts_with(|c: char| c.is_ascii_digit());
    if ok { Ok(()) } else { Err(invalid(format!("`{}` is not a variable name (letters, digits and _)", settings::redact_text(k)))) }
}

fn check_header_name(k: &str) -> HubResult<()> {
    let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
    if k.is_empty() || k.len() > 128 || !k.chars().all(token) {
        return Err(invalid(format!("`{}` is not a header name", settings::redact_text(k))));
    }
    if ["host", "content-length", "content-type", "accept", "mcp-session-id", "mcp-protocol-version"].contains(&k.to_ascii_lowercase().as_str()) {
        return Err(invalid(format!("the `{k}` header is set by codado itself")));
    }
    Ok(())
}

/// One `env` or `headers` map after an edit, and the secrets to store.
fn edited_values(
    server: &str,
    current: &BTreeMap<String, String>,
    edit: &BTreeMap<String, McpValueEdit>,
    header: bool,
    secrets: &mut Vec<(String, String)>,
) -> HubResult<BTreeMap<String, String>> {
    if edit.len() > MAX_ENTRIES {
        return Err(invalid(format!("at most {MAX_ENTRIES} {}", if header { "headers" } else { "variables" })));
    }
    let mut out = BTreeMap::new();
    for (k, e) in edit {
        let k = k.trim();
        if header { check_header_name(k)? } else { check_env_name(k)? }
        let value = match &e.value {
            None => current.get(k).cloned().ok_or_else(|| invalid(format!("`{k}` has no value yet")))?,
            Some(v) => {
                check_value(&format!("the value of `{k}`"), v, header)?;
                if e.secret {
                    if v.trim().is_empty() {
                        return Err(invalid(format!("the secret `{k}` is empty")));
                    }
                    let var = secret_var(server, k, header);
                    secrets.push((var.clone(), v.clone()));
                    format!("${{{var}}}")
                } else {
                    v.clone()
                }
            }
        };
        out.insert(k.to_owned(), value);
    }
    Ok(out)
}

/// The entry after `edit`: over `current` (`update_mcp_server`) or the defaults (`add`).
fn apply(server: &str, current: Option<&McpServerConfig>, edit: &McpServerEdit) -> HubResult<(McpServerConfig, Vec<(String, String)>)> {
    let mut cfg = current.cloned().unwrap_or_default();
    let mut secrets = Vec::new();
    let text = |v: &Option<String>| v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    if edit.command.is_some() {
        cfg.command = text(&edit.command);
    }
    if let Some(args) = &edit.args {
        if args.len() > MAX_ARGS {
            return Err(invalid(format!("at most {MAX_ARGS} arguments")));
        }
        for a in args {
            check_value("an argument", a, false)?;
        }
        cfg.args = args.clone();
    }
    if edit.cwd.is_some() {
        cfg.cwd = text(&edit.cwd);
    }
    if edit.url.is_some() {
        let new = text(&edit.url);
        // Clients are shown the address without its query (it may hold a key): the same text sent
        // back means "unchanged", not "drop the query".
        let unchanged = matches!((&new, &cfg.url), (Some(n), Some(c)) if *n == super::shown_url(c) && *n != *c);
        if !unchanged {
            cfg.url = new;
        }
    }
    if let Some(t) = edit.transport {
        cfg.transport = Some(t);
    }
    if let Some(env) = &edit.env {
        cfg.env = edited_values(server, &cfg.env, env, false, &mut secrets)?;
    }
    if let Some(headers) = &edit.headers {
        cfg.headers = edited_values(server, &cfg.headers, headers, true, &mut secrets)?;
    }
    if let Some(e) = edit.enabled {
        cfg.enabled = e;
    }
    if let Some(s) = edit.startup_timeout_secs {
        if !(1..=MAX_STARTUP_SECS).contains(&s) {
            return Err(invalid(format!("startup_timeout_secs is 1 to {MAX_STARTUP_SECS}")));
        }
        cfg.startup_timeout_secs = s;
    }
    if let Some(s) = edit.tool_timeout_secs {
        if !(1..=MAX_TOOL_SECS).contains(&s) {
            return Err(invalid(format!("tool_timeout_secs is 1 to {MAX_TOOL_SECS}")));
        }
        cfg.tool_timeout_secs = s;
    }
    let patterns = |list: &Vec<String>, what: &str| -> HubResult<Vec<String>> {
        if list.len() > MAX_TOOL_PATTERNS {
            return Err(invalid(format!("{what}: at most {MAX_TOOL_PATTERNS} entries")));
        }
        let out: Vec<String> = list.iter().map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect();
        for p in &out {
            check_value(what, p, true)?;
        }
        Ok(out)
    };
    if let Some(l) = &edit.read_only_tools {
        cfg.read_only_tools = patterns(l, "read_only_tools")?;
    }
    if let Some(l) = &edit.disabled_tools {
        cfg.disabled_tools = patterns(l, "disabled_tools")?;
    }
    if let Some(c) = &cfg.command {
        check_value("command", c, true)?;
    }
    match (&cfg.command, &cfg.url) {
        (Some(_), Some(_)) => return Err(invalid("a server has either a `command` (stdio) or a `url` (remote), not both")),
        (None, None) => return Err(invalid("a server needs a `command` (stdio) or a `url` (remote)")),
        (Some(_), None) if matches!(cfg.transport, Some(McpTransportKind::Http | McpTransportKind::Sse)) => {
            return Err(invalid("a server with a `command` uses the stdio transport"));
        }
        (None, Some(u)) => {
            if cfg.transport == Some(McpTransportKind::Stdio) {
                return Err(invalid("a server with a `url` uses the http or sse transport"));
            }
            check_value("url", u, true)?;
            if !u.contains("${") {
                codado_mcp::transport::http::check_url(u).map_err(|e| invalid(format!("url: {e}")))?;
            }
        }
        _ => {}
    }
    if cfg.transport_kind() == McpTransportKind::Unknown {
        return Err(invalid("transport is one of stdio, http and sse"));
    }
    Ok((cfg, secrets))
}

fn implicit_table() -> Item {
    let mut t = toml_edit::Table::new();
    t.set_implicit(true);
    Item::Table(t)
}

fn put(table: &mut dyn TableLike, key: &str, value: Option<toml_edit::Value>) {
    match value {
        None => {
            table.remove(key);
        }
        Some(mut v) => match table.get_mut(key) {
            Some(Item::Value(old)) => {
                *v.decor_mut() = old.decor().clone();
                *old = v;
            }
            _ => {
                table.insert(key, Item::Value(v));
            }
        },
    }
}

fn strings(v: &[String]) -> toml_edit::Value {
    toml_edit::Value::Array(v.iter().map(String::as_str).collect())
}

fn map(m: &BTreeMap<String, String>) -> toml_edit::Value {
    let mut t = toml_edit::InlineTable::new();
    for (k, v) in m {
        t.insert(k, v.as_str().into());
    }
    toml_edit::Value::InlineTable(t)
}

/// config.toml with `[mcp.servers.<name>]` set to `cfg` (`None`: removed), edited in place.
fn file_with_server(text: &str, name: &str, cfg: Option<&McpServerConfig>) -> HubResult<String> {
    let (mut doc, bom) = settings::config_doc(text)?;
    let root = doc.as_table_mut();
    if cfg.is_none() && !root.contains_key("mcp") {
        return Ok(text.to_owned());
    }
    if !root.contains_key("mcp") {
        root.insert("mcp", implicit_table());
    }
    let mcp = root.get_mut("mcp").and_then(Item::as_table_like_mut).ok_or_else(|| invalid("`mcp` in config.toml is not a table; fix it by hand"))?;
    if !mcp.contains_key("servers") {
        mcp.insert("servers", implicit_table());
    }
    let servers =
        mcp.get_mut("servers").and_then(Item::as_table_like_mut).ok_or_else(|| invalid("`mcp.servers` in config.toml is not a table; fix it by hand"))?;
    match cfg {
        None => {
            servers.remove(name);
        }
        Some(cfg) => {
            if !servers.get(name).is_some_and(Item::is_table_like) {
                servers.insert(name, Item::Table(toml_edit::Table::new()));
            }
            let t = servers.get_mut(name).and_then(Item::as_table_like_mut).ok_or_else(|| invalid("the server entry is not a table"))?;
            put(t, "command", cfg.command.as_deref().map(Into::into));
            put(t, "args", (!cfg.args.is_empty()).then(|| strings(&cfg.args)));
            put(t, "env", (!cfg.env.is_empty()).then(|| map(&cfg.env)));
            put(t, "cwd", cfg.cwd.as_deref().map(Into::into));
            put(t, "url", cfg.url.as_deref().map(Into::into));
            put(t, "transport", cfg.transport.map(|k| k.as_str().into()));
            // `type` is the other spelling of `transport`: only one may be there.
            t.remove("type");
            put(t, "headers", (!cfg.headers.is_empty()).then(|| map(&cfg.headers)));
            put(t, "enabled", (!cfg.enabled).then(|| false.into()));
            let int = |n: u64| toml_edit::Value::from(i64::try_from(n).unwrap_or(i64::MAX));
            put(t, "startup_timeout_secs", (cfg.startup_timeout_secs != DEFAULT_STARTUP_TIMEOUT_SECS).then(|| int(cfg.startup_timeout_secs)));
            put(t, "tool_timeout_secs", (cfg.tool_timeout_secs != DEFAULT_TOOL_TIMEOUT_SECS).then(|| int(cfg.tool_timeout_secs)));
            put(t, "read_only_tools", (!cfg.read_only_tools.is_empty()).then(|| strings(&cfg.read_only_tools)));
            put(t, "disabled_tools", (!cfg.disabled_tools.is_empty()).then(|| strings(&cfg.disabled_tools)));
        }
    }
    if servers.is_empty() {
        mcp.remove("servers");
    }
    if mcp.is_empty() {
        root.remove("mcp");
    }
    settings::finish_doc(&doc, bom)
}

fn project_key(name: &str, project: Option<&str>) -> HubResult<ServerKey> {
    if !codado_mcp::names::valid_server_name(name) {
        return Err(invalid(BAD_NAME));
    }
    let project = match project.map(str::trim).filter(|p| !p.is_empty()) {
        None => None,
        Some(p) => {
            let p = PathBuf::from(p);
            if !p.is_absolute() {
                return Err(invalid("`project` is an absolute directory"));
            }
            Some(p)
        }
    };
    Ok(ServerKey { project, name: name.to_owned() })
}

impl HubInner {
    pub(crate) fn list_mcp_servers(&self, cwd: Option<&str>) -> ListMcpServersResult {
        let cwd = cwd.map(str::trim).filter(|c| !c.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
        ListMcpServersResult { servers: self.mcp.list(cwd.as_deref()), tool_search: self.config().mcp.tool_search }
    }

    /// Writes the entry (and its secrets), then makes it the live configuration.
    async fn save_mcp_server(self: &Arc<Self>, name: &str, cfg: Option<McpServerConfig>, secrets: Vec<(String, String)>) -> HubResult<()> {
        let live = self.config();
        if let Some(c) = &cfg {
            check_collisions(name, c, &secrets, &live.mcp.servers)?;
        }
        let before = live.mcp.servers.get(name).map(|c| own_vars(name, c)).unwrap_or_default();
        let after = cfg.as_ref().map(|c| own_vars(name, c)).unwrap_or_default();
        // A variable another server still refers to stays (its entry was written by hand).
        let used_elsewhere: Vec<String> = live.mcp.servers.iter().filter(|(n, _)| n.as_str() != name).flat_map(|(_, c)| referenced(c)).collect();
        let current = self.config_text()?;
        let text = file_with_server(&current, name, cfg.as_ref())?;
        // Secrets first: a configuration that refers to a variable not written yet would fail.
        let dir = self.config_dir.clone();
        let stale: Vec<String> = before.into_iter().filter(|v| !after.contains(v) && !used_elsewhere.contains(v)).collect();
        let (writes, removes) = (secrets.clone(), stale.clone());
        tokio::task::spawn_blocking(move || -> HubResult<()> {
            for (var, value) in &writes {
                settings::write_env_file(&dir, var, Some(value))?;
            }
            for var in &removes {
                settings::write_env_file(&dir, var, None)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| HubError::Internal(format!("writing the secrets failed: {e}")))??;
        self.write_config_file(&text)?;
        let mut next = (*live).clone();
        for (var, value) in secrets {
            self.mcp.set_var(&var, Some(value));
            settings::record_loaded_secret(&var);
            // No shell command may ever see it.
            if !next.shell.env_deny.iter().any(|d| d.eq_ignore_ascii_case(&var)) {
                next.shell.env_deny.push(var);
            }
        }
        for var in stale {
            self.mcp.set_var(&var, None);
        }
        match cfg {
            Some(c) => next.mcp.servers.insert(name.to_owned(), c),
            None => next.mcp.servers.remove(name),
        };
        self.set_config(next);
        self.announce_config();
        Ok(())
    }

    pub(crate) async fn add_mcp_server(self: &Arc<Self>, name: &str, edit: McpServerEdit) -> HubResult<McpServerResult> {
        let _guard = self.settings_lock.lock().await;
        self.reload_if_edited(crate::config_watch::ReloadMode::Client).await;
        if !codado_mcp::names::valid_server_name(name) {
            return Err(invalid(BAD_NAME));
        }
        if self.config().mcp.servers.contains_key(name) {
            return Err(invalid(format!("there is already an MCP server `{name}`")));
        }
        let (cfg, secrets) = apply(name, None, &edit)?;
        self.save_mcp_server(name, Some(cfg), secrets).await?;
        let key = ServerKey::user(name);
        self.mcp.start(&key);
        self.mcp_result(&key)
    }

    pub(crate) async fn update_mcp_server(self: &Arc<Self>, name: &str, edit: McpServerEdit) -> HubResult<McpServerResult> {
        if !codado_mcp::names::valid_server_name(name) {
            return Err(invalid(format!("{BAD_NAME}; fix the name in config.toml by hand")));
        }
        let _guard = self.settings_lock.lock().await;
        self.reload_if_edited(crate::config_watch::ReloadMode::Client).await;
        let live = self.config();
        let current = live.mcp.servers.get(name).ok_or_else(|| HubError::NotFound(format!("there is no MCP server `{name}`")))?;
        let (cfg, secrets) = apply(name, Some(current), &edit)?;
        self.save_mcp_server(name, Some(cfg), secrets).await?;
        let key = ServerKey::user(name);
        self.mcp.start(&key);
        self.mcp_result(&key)
    }

    pub(crate) async fn remove_mcp_server(self: &Arc<Self>, name: &str) -> HubResult<()> {
        if !codado_mcp::names::valid_server_name(name) {
            return Err(invalid(format!("{BAD_NAME}; remove the entry from config.toml by hand")));
        }
        let _guard = self.settings_lock.lock().await;
        self.reload_if_edited(crate::config_watch::ReloadMode::Client).await;
        if !self.config().mcp.servers.contains_key(name) {
            return Err(HubError::NotFound(format!("there is no MCP server `{name}`")));
        }
        self.save_mcp_server(name, None, Vec::new()).await?;
        self.mcp.forget(&ServerKey::user(name));
        Ok(())
    }

    pub(crate) async fn restart_mcp_server(&self, name: &str, project: Option<&str>) -> HubResult<McpServerResult> {
        let key = project_key(name, project)?;
        let server = self.mcp.restart(&key).await.map_err(HubError::Invalid)?;
        Ok(McpServerResult { server })
    }

    pub(crate) fn mcp_server_log(&self, name: &str, project: Option<&str>) -> HubResult<McpServerLogResult> {
        let key = project_key(name, project)?;
        Ok(McpServerLogResult { lines: self.mcp.log(&key) })
    }

    /// `fingerprint`: the entry the user was shown (required to approve).
    pub(crate) async fn trust_mcp_server(&self, project: &str, name: &str, allow: Option<bool>, fingerprint: Option<&str>) -> HubResult<McpServerResult> {
        let key = project_key(name, Some(project))?;
        let dir = key.project.clone().ok_or_else(|| invalid("`project` is required"))?;
        let server = self.mcp.trust(&dir, name, allow, fingerprint).await.map_err(HubError::Invalid)?;
        Ok(McpServerResult { server })
    }

    pub(crate) async fn mcp_sign_in(&self, name: &str, project: Option<&str>) -> HubResult<McpSignInResult> {
        let key = project_key(name, project)?;
        let url = self.mcp.sign_in(&key).await.map_err(HubError::Invalid)?;
        Ok(McpSignInResult { url })
    }

    pub(crate) async fn mcp_sign_out(&self, name: &str, project: Option<&str>) -> HubResult<()> {
        let key = project_key(name, project)?;
        self.mcp.sign_out(&key).await.map_err(HubError::Invalid)
    }

    fn mcp_result(&self, key: &ServerKey) -> HubResult<McpServerResult> {
        self.mcp.status(key).map(|server| McpServerResult { server }).ok_or_else(|| HubError::NotFound(format!("there is no MCP server `{}`", key.name)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(v: serde_json::Value) -> McpServerEdit {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn an_added_server_is_written_in_place_with_secrets_referenced() {
        let e = edit(serde_json::json!({
            "command": "npx", "args": ["-y", "srv"],
            "env": { "GITHUB_TOKEN": { "value": "ghp_secretvalue", "secret": true }, "MODE": { "value": "fast" } },
        }));
        let (cfg, secrets) = apply("gh", None, &e).unwrap();
        assert_eq!(secrets, [("CODADO_MCP_GH_GITHUB_TOKEN".to_owned(), "ghp_secretvalue".to_owned())]);
        assert_eq!(cfg.env["GITHUB_TOKEN"], "${CODADO_MCP_GH_GITHUB_TOKEN}");
        let text = file_with_server("# mine\n[ui]\ntheme = \"dark\"\n", "gh", Some(&cfg)).unwrap();
        assert!(text.starts_with("# mine\n[ui]"), "{text}");
        assert!(!text.contains("ghp_secretvalue"), "{text}");
        assert!(text.contains("[mcp.servers.gh]"), "{text}");
        let parsed = crate::config_load::parse_config(&text).unwrap();
        assert_eq!(parsed.mcp.servers["gh"], cfg);
        // Keeping a secret without sending it again, and removing the entry.
        let keep = edit(serde_json::json!({ "env": { "GITHUB_TOKEN": {} } }));
        let (kept, s2) = apply("gh", Some(&cfg), &keep).unwrap();
        assert!(s2.is_empty());
        assert_eq!(kept.env.len(), 1);
        assert_eq!(own_vars("gh", &cfg), ["CODADO_MCP_GH_GITHUB_TOKEN"]);
        let gone = file_with_server(&text, "gh", None).unwrap();
        assert!(!gone.contains("mcp"), "{gone}");
    }

    #[test]
    fn edits_are_checked() {
        let bad = |v: serde_json::Value| apply("s", None, &edit(v)).unwrap_err().to_string();
        assert!(bad(serde_json::json!({})).contains("needs a `command`"));
        assert!(bad(serde_json::json!({"command": "x", "url": "https://h/mcp"})).contains("not both"));
        assert!(bad(serde_json::json!({"url": "ftp://h/x"})).contains("url"));
        assert!(bad(serde_json::json!({"command": "x", "env": {"BAD NAME": {"value": "1"}}})).contains("variable name"));
        assert!(bad(serde_json::json!({"url": "https://h/mcp", "headers": {"Host": {"value": "x"}}})).contains("set by codado"));
        assert!(bad(serde_json::json!({"url": "https://h/mcp", "headers": {"X-A": {"value": "a\nb"}}})).contains("line breaks"));
        assert!(bad(serde_json::json!({"command": "x", "tool_timeout_secs": 0})).contains("tool_timeout_secs"));
        assert!(apply("s", None, &edit(serde_json::json!({"url": "${BASE}/mcp"}))).is_ok());
        assert!(bad(serde_json::json!({"command": "x", "startup_timeout_secs": 601})).contains("startup_timeout_secs"));
    }

    #[test]
    fn names_are_checked_by_every_command() {
        assert!(project_key("../../evil", None).unwrap_err().to_string().contains("server names"));
        assert!(project_key("a/b", Some("/p")).is_err());
        assert!(project_key("ok-name", None).is_ok());
    }

    #[test]
    fn secrets_of_two_servers_never_share_a_variable() {
        // `a` + `B_C` and `a_b` + `C` are both CODADO_MCP_A_B_C.
        let (a, _) = apply("a", None, &edit(serde_json::json!({"command": "x", "env": {"B_C": {"value": "secret-of-a", "secret": true}}}))).unwrap();
        let others = BTreeMap::from([("a".to_owned(), a.clone())]);
        let (ab, secrets) = apply("a_b", None, &edit(serde_json::json!({"command": "x", "env": {"C": {"value": "secret-of-a_b", "secret": true}}}))).unwrap();
        let e = check_collisions("a_b", &ab, &secrets, &others).unwrap_err().to_string();
        assert!(e.contains("CODADO_MCP_A_B_C") && e.contains("`a`"), "{e}");
        // An env key and a header of one server that land on the same name.
        let (both, secrets) = apply(
            "s",
            None,
            &edit(serde_json::json!({"url": "https://h/mcp", "headers": {"X": {"value": "header-secret", "secret": true}}})),
        )
        .unwrap();
        let mut both = both;
        both.env.insert("H_X".into(), "${CODADO_MCP_S_H_X}".into());
        assert!(check_collisions("s", &both, &secrets, &BTreeMap::new()).unwrap_err().to_string().contains("same name"));
        // A server with no clash is fine, and its own names are only the ones it made.
        let (b, secrets) = apply("b", None, &edit(serde_json::json!({"command": "x", "env": {"TOKEN": {"value": "secret-of-b", "secret": true}}}))).unwrap();
        assert!(check_collisions("b", &b, &secrets, &others).is_ok());
        let mut hand = a.clone();
        hand.env.insert("OTHER".into(), "${CODADO_MCP_A_B_C}".into());
        hand.env.insert("MORE".into(), "${CODADO_MCP_A_SOMETHING}".into());
        assert_eq!(own_vars("a", &hand), ["CODADO_MCP_A_B_C"]);
        assert!(own_vars("a_b", &a).is_empty(), "`a`'s variable is not `a_b`'s to delete");
    }

    #[test]
    fn an_address_sent_back_as_shown_keeps_its_query() {
        let (cfg, _) = apply("s", None, &edit(serde_json::json!({"url": "https://h.example/mcp?key=abc123"}))).unwrap();
        let shown = super::super::shown_url(cfg.url.as_deref().unwrap());
        assert!(!shown.contains("abc123"), "{shown}");
        let (same, _) = apply("s", Some(&cfg), &edit(serde_json::json!({"url": shown}))).unwrap();
        assert_eq!(same.url.as_deref(), Some("https://h.example/mcp?key=abc123"));
        let (changed, _) = apply("s", Some(&cfg), &edit(serde_json::json!({"url": "https://other.example/mcp"}))).unwrap();
        assert_eq!(changed.url.as_deref(), Some("https://other.example/mcp"));
    }
}
