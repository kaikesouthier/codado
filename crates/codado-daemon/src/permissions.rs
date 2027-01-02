//! Permission policy: which tool calls run, which ask the user, which are refused.
//!
//! Every decision is made on what the tool will actually do, never on the model's spelling of it:
//! the daemon first lets the tool normalize its arguments (`Tool::normalize`), then asks it for
//! the locations it will touch (`Tool::target_paths`, resolved with the same `ToolCtx::resolve`
//! the tool uses to open files) and its network destination (`Tool::network_target`), follows
//! symlinks, and only then compares. A call whose targets cannot be determined asks (fail closed).
//! No decision depends on tags inside model-visible text.
//!
//! Outside `auto` mode:
//! * Windows network (UNC) and device paths ask (refused in `read_only`), before any file-system call;
//! * writes and edits of protected files (git configuration and hooks, CI and editor configuration,
//!   shell start-up files, agent instruction files, credentials, codado's own state) always ask,
//!   and only an exact-path rule can allow them;
//! * reads of secret-named files and of protected locations (credential stores, codado's data and
//!   configuration directories) ask; with `permissions.ask_outside_reads` so does every read
//!   outside the session directory;
//! * tools that send data over the network (`webfetch`, `web_search`: anything with a
//!   `Tool::network_target`) ask once per host per session, always ask for requests that can carry
//!   data, and in `read_only` mode follow `permissions.network` (ask, deny or allow).
//!
//! In every mode, `auto` and `read_only` included, `ask_user` asks: its "permission request" is the
//! question itself, and the user's answer comes back as the approval's note. It never runs without
//! the user having seen it, and read-only mode does not refuse it (it changes nothing).
//!
//! A shell command that reaches codado's own data or settings (its database, blobs,
//! configuration, keys) asks, allow-once only, and no rule allows it (see
//! [`shell_reaches_codado`]): the daemon owns them, and a model editing its database behind it
//! (to delete sessions in bulk, say) corrupts what every session sees. In `auto` the turn's
//! decision refuses it instead, unless `[safety] auto_waits` (`turn::decide`, judged like the
//! safety limits' own codado hits). Read-only mode refuses it like any shell command.
//!
//! An MCP tool's call has no target paths (what the server does with its arguments is its own
//! business), so its arguments are read for paths, `file:` URLs and command lines that reach
//! codado's data or settings, through nested arrays and objects, however they are spelled
//! (`mcp_guard`): such a call asks the same way, and is refused in `auto` unless `auto_waits`. A
//! tool the user marked read-only asks in read-only mode too (never runs without the question).

use codado_core::PermissionMode;
use codado_core::config::{NetworkPolicy, PermissionsConfig};
use codado_tools::{NetworkTarget, ToolKind, ToolPolicy, comparable, is_network_path, is_within, real_path, resolve_path_as};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// An `allow_always` grant, persisted in `Session.meta.permission_rules`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PermissionRule {
    pub tool: String,
    /// Path (write/edit/read family), command (shell: a read-only prefix or the exact command),
    /// host (webfetch) or the tool's own pattern; `*` = any call of a tool that is not
    /// `shell`, `webfetch` or about a protected path.
    pub pattern: String,
    /// When the rule was remembered (absent in rules stored by older daemons).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub created_at: i64,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

impl PermissionRule {
    pub fn new(tool: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self { tool: tool.into(), pattern: pattern.into(), created_at: 0 }
    }

    /// Whether two rules grant the same thing (whenever they were remembered).
    pub fn same_grant(&self, other: &PermissionRule) -> bool {
        self.tool == other.tool && self.pattern == other.pattern
    }

    /// A stable id derived from what the rule grants (`rule_` + 16 hex digits), so rules stored
    /// before ids existed have one too, and the same grant always has the same id.
    pub fn id(&self) -> String {
        // FNV-1a, 64 bits.
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.tool.bytes().chain([0u8]).chain(self.pattern.bytes()) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        format!("rule_{h:016x}")
    }

    /// The rule as `list_allow_rules` reports it.
    pub fn wire(&self) -> codado_core::protocol::AllowRule {
        codado_core::protocol::AllowRule {
            id: self.id(),
            tool: self.tool.clone(),
            pattern: self.pattern.clone(),
            created_at: self.created_at,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Allow,
    /// Ask the user; the note (if any) explains why this call needs attention.
    Ask(Option<String>),
    /// Ask, but offer only "allow once": the call must be looked at every time.
    AskOnce(Option<String>),
    Deny(String),
}

pub(crate) struct Check<'a> {
    pub mode: PermissionMode,
    pub tool: &'a str,
    pub kind: ToolKind,
    /// The call's arguments after `Tool::normalize`.
    pub input: &'a Value,
    /// What `allow_always` would remember for this call (from the tool).
    pub pattern: Option<&'a str>,
    pub cwd: &'a Path,
    pub rules: &'a [PermissionRule],
    /// What the tool says it touches (`Tool::target_paths`, resolved but not through symlinks);
    /// `None` when it cannot tell, which asks.
    pub targets: Option<&'a [PathBuf]>,
    /// What the tool sends over the network, for tools that do (`Tool::network_target`).
    pub network: Option<&'a NetworkTarget>,
    /// Protected locations (credential stores, codado's own directories).
    pub policy: &'a ToolPolicy,
    pub settings: &'a PermissionsConfig,
}

/// A call as it was judged, kept with its permission prompt so that "allow always" on another
/// prompt answers this one only when the rules then allow this very call
/// (`SessionShared::resolve_permission`).
pub(crate) struct Judged {
    pub mode: PermissionMode,
    pub tool: String,
    pub kind: ToolKind,
    pub input: Value,
    pub pattern: Option<String>,
    pub cwd: PathBuf,
    pub targets: Option<Vec<PathBuf>>,
    pub network: Option<NetworkTarget>,
    pub policy: std::sync::Arc<ToolPolicy>,
    pub settings: PermissionsConfig,
}

impl Judged {
    /// Whether `rules` allow the call: [`evaluate`] again, with them.
    pub fn allowed_by(&self, rules: &[PermissionRule]) -> bool {
        evaluate(&Check {
            mode: self.mode,
            tool: &self.tool,
            kind: self.kind,
            input: &self.input,
            pattern: self.pattern.as_deref(),
            cwd: &self.cwd,
            rules,
            targets: self.targets.as_deref(),
            network: self.network.as_ref(),
            policy: &self.policy,
            settings: &self.settings,
        }) == Verdict::Allow
    }
}

fn is_edit_tool(tool: &str) -> bool {
    matches!(tool, "write" | "edit")
}

/// The canonical tool name for rules and checks: `write` and `edit` share rules, and the aliases
/// the daemon accepts for a tool (`search` for `web_search`...) count as that tool.
fn family(tool: &str) -> &str {
    match crate::turn::canonical_tool_name(tool) {
        "write" | "edit" => "edit",
        other => other,
    }
}

/// The tool whose calls are questions for the user (see the module documentation).
const ASK_USER: &str = "ask_user";

/// The targets after following symlinks and junctions. Network paths are never looked up.
pub(crate) fn real_targets(lexical: &[PathBuf]) -> Vec<PathBuf> {
    lexical.iter().map(|p| real_path(p)).collect()
}

pub(crate) fn evaluate(c: &Check<'_>) -> Verdict {
    // The question is the prompt: always shown, in every mode, never remembered. No note, so the
    // request detail stays the tool's own (the JSON clients read the choices from).
    if family(c.tool) == ASK_USER {
        return Verdict::AskOnce(None);
    }
    if family(c.tool) == "shell"
        && c.mode != PermissionMode::ReadOnly
        && let Some(why) = shell_reaches_codado(c)
    {
        return Verdict::AskOnce(Some(why));
    }
    // A mutating MCP tool in read-only mode is refused below, like any mutating tool.
    if codado_mcp::names::server_of(c.tool).is_some()
        && !(c.mode == PermissionMode::ReadOnly && c.kind == ToolKind::Mutating)
        && crate::mcp_guard::reaches_codado(c.input, c.policy, c.cwd)
    {
        return Verdict::AskOnce(Some(MCP_CODADO_DATA_NOTE.to_owned()));
    }
    if family(c.tool) == codado_tools::browser::NAME {
        return evaluate_browser(c);
    }
    // `desktop` without `app` works on the whole screen: refused in every mode while the user
    // turned that off (Settings › Desktop control), with the apps it may name instead.
    if family(c.tool) == codado_tools::desktop::NAME
        && c.mode != PermissionMode::ReadOnly
        && codado_tools::desktop::wants_whole_screen(c.input)
        && let config = c.policy.desktop.get()
        && !config.whole_screen
    {
        return Verdict::Deny(codado_tools::desktop::whole_screen_refusal(&config));
    }
    if c.mode == PermissionMode::Auto {
        return Verdict::Allow;
    }
    let read_only_mode = c.mode == PermissionMode::ReadOnly;
    let deny_read_only = || {
        Verdict::Deny(format!(
            "Error: the session is in read-only mode, so `{}` is not allowed. Do not retry; describe the change you would make instead, or ask the user to switch the permission mode.",
            c.tool
        ))
    };
    if c.kind == ToolKind::Mutating && read_only_mode {
        return deny_read_only();
    }
    // Targets that cannot be determined: look at the call before running it.
    let Some(lexical) = c.targets else {
        return Verdict::AskOnce(Some(
            "codado could not tell which files this call touches, so it needs your approval.".to_owned(),
        ));
    };
    // Network and device paths first, on the lexical form: nothing may touch the file system (and
    // so contact the remote machine) before the user has decided.
    if let Some(p) = lexical.iter().find(|p| is_network_path(p)) {
        let why = format!(
            "{} is a network or device path: opening it contacts another machine (with your Windows credentials) or a device.",
            p.display()
        );
        return if read_only_mode {
            Verdict::Deny(format!("Error: {why} Network paths are not available in read-only mode."))
        } else {
            Verdict::AskOnce(Some(why))
        };
    }
    let paths = real_targets(lexical);
    match c.kind {
        ToolKind::Mutating => evaluate_mutating(c, &paths),
        ToolKind::ReadOnly => evaluate_read_only(c, &paths),
    }
}

/// A command's text as the guard reads it: lower case, `/` separators, without the quoting and
/// variable syntax that only spell a path differently (`%LOCALAPPDATA%\\codado`,
/// `$env:LOCALAPPDATA/codado`, `"${XDG_DATA_HOME}"/codado` all become `localappdata/codado`...).
fn guard_text(s: &str) -> String {
    let mut t: String = s
        .to_lowercase()
        .replace("env:", "")
        .chars()
        .map(|ch| if ch == '\\' { '/' } else { ch })
        .filter(|ch| !matches!(ch, '%' | '$' | '"' | '\'' | '`' | '{' | '}'))
        .collect();
    while t.contains("//") {
        t = t.replace("//", "/");
    }
    t
}

/// Whether `text` names the directory `needle` (a whole path segment), not counting the shell
/// tool's own saved outputs below it (`<data>/outputs`, which the model is pointed at).
fn names_dir(text: &str, needle: &str) -> bool {
    let mut from = 0;
    while let Some(i) = text[from..].find(needle) {
        let end = from + i + needle.len();
        let rest = &text[end..];
        let whole = rest.chars().next().is_none_or(|ch| !(ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.')));
        let token = &rest[..rest.find(|ch: char| ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '(' | ')' | '>' | '<')).unwrap_or(rest.len())];
        let outputs = token.starts_with("/outputs") && !token.contains("..");
        if whole && !outputs {
            return true;
        }
        from = end;
    }
    false
}

/// Usual spellings of codado's directories, whatever the machine: Windows (`%LOCALAPPDATA%`,
/// `%APPDATA%`), Linux (XDG) and macOS-style homes.
const CODADO_DIR_SPELLINGS: &[&str] = &[
    "appdata/local/codado",
    "appdata/roaming/codado",
    "localappdata/codado",
    "appdata/codado",
    ".local/share/codado",
    ".config/codado",
    "xdg_data_home/codado",
    "xdg_config_home/codado",
    "application support/codado",
];

/// Why a shell call reaches codado's own data or settings, if it does: its working directory is in
/// them, or its text names them (the protected locations of [`ToolPolicy`] in Windows and MSYS
/// spelling, the usual spellings of codado's directories, or the database file).
fn shell_reaches_codado(c: &Check<'_>) -> Option<String> {
    let protected = &c.policy.protected;
    let workdir_inside = c.targets.into_iter().flatten().any(|t| protected.iter().any(|p| is_within(t, p)));
    let named = workdir_inside || names_codado(c.input.get("command").and_then(Value::as_str).unwrap_or_default(), &codado_needles(protected));
    named.then(|| CODADO_DATA_NOTE.to_owned())
}

/// The spellings of codado's directories [`names_codado`] looks for: the usual ones, and the
/// protected locations of [`ToolPolicy`] in Windows and MSYS spelling.
fn codado_needles(protected: &[PathBuf]) -> Vec<String> {
    let mut needles: Vec<String> = CODADO_DIR_SPELLINGS.iter().map(|s| (*s).to_owned()).collect();
    for p in protected {
        let spelled = guard_text(&p.to_string_lossy());
        // `c:/users/...` is `/c/users/...` in Git Bash and MSYS.
        if let Some((drive, rest)) = spelled.split_once(":/")
            && drive.len() == 1
        {
            needles.push(format!("/{drive}/{rest}"));
        }
        needles.push(spelled);
    }
    needles.retain(|n| !n.is_empty());
    needles
}

/// Whether `text` names codado's data or settings: the database file, or one of `needles`.
fn names_codado(text: &str, needles: &[String]) -> bool {
    let text = guard_text(text);
    text.contains("codado.db") || needles.iter().any(|n| names_dir(&text, n))
}

/// The note of the prompt [`shell_reaches_codado`] asks with (for the user). Recognized exactly by
/// [`is_codado_data_guard`].
pub(crate) const CODADO_DATA_NOTE: &str = "This command reaches codado's own data or settings (its database, sessions, \
     configuration or keys). codado manages them itself: sessions are tidied with its tools (agent_manage, agent_delete), \
     and changing those files from a shell can corrupt every session. Allow it only if you meant it.";

/// What the model is told when the user denies that prompt: why, and what to use instead (a model
/// cleaning up sessions went to the database because it did not trust the tool to do it).
pub(crate) const CODADO_DATA_DENIED_HINT: &str = "That command reached codado's own data (its database, sessions, \
     settings or keys), which you must not read or change from a shell. Sessions are tidied with codado's tools: \
     agent_delete { all: \"finished\" } deletes every finished agent of yours in one call (never this session, never a \
     running agent), agent_manage { all: \"finished\", action: \"archive\" } puts them away instead, and agent_read \
     lists them.";

/// The note of the prompt an MCP call whose arguments name codado's data asks with
/// (`mcp_guard::reaches_codado`).
pub(crate) const MCP_CODADO_DATA_NOTE: &str = "This call's arguments name codado's own data or settings (its configuration, \
     keys, database or sessions). The MCP server could read or change them, and a change to codado's settings takes effect \
     without passing through Settings. Allow it only if you meant it.";

/// What the model is told when the user denies (or `auto` refuses) that call.
pub(crate) const MCP_CODADO_DATA_DENIED_HINT: &str = "That call's arguments named codado's own data or settings (its \
     configuration, keys, database or sessions), which you must not read or change through an MCP tool. codado's \
     settings are the user's to change, in Settings.";

/// The note `verdict` carries, alone or after a safety limit's line (`safety::combine` puts that
/// on top), is `note`.
fn has_note(verdict: &Verdict, note: &str) -> bool {
    matches!(verdict, Verdict::AskOnce(Some(n)) if n == note || n.ends_with(&format!("\n\n{note}")))
}

/// Whether `verdict` is the prompt of the codado-data guard, for a shell command or an MCP call.
pub(crate) fn is_codado_data_guard(verdict: &Verdict) -> bool {
    has_note(verdict, CODADO_DATA_NOTE) || has_note(verdict, MCP_CODADO_DATA_NOTE)
}

/// What the model is told when the codado-data guard's call is denied: the shell's hint (what to
/// use instead), or the MCP one.
pub(crate) fn codado_data_denied_hint(verdict: &Verdict) -> &'static str {
    if has_note(verdict, MCP_CODADO_DATA_NOTE) { MCP_CODADO_DATA_DENIED_HINT } else { CODADO_DATA_DENIED_HINT }
}

fn evaluate_mutating(c: &Check<'_>, paths: &[PathBuf]) -> Verdict {
    // `desktop` asks per app (`app:<name>`), or for the whole screen (`screen`), and remembers
    // through the ordinary rules; a call that only lists the apps with windows (names only)
    // needs no grant.
    if family(c.tool) == codado_tools::desktop::NAME && codado_tools::desktop::only_lists_apps(c.input) {
        return Verdict::Allow;
    }
    let edit = is_edit_tool(c.tool);
    if edit && let Some((p, why)) = paths.iter().find_map(|p| c.policy.write_protection(p).map(|w| (p, w))) {
        // Only a rule naming exactly this path can allow it; the prompt offers allow-once only.
        if exact_rules_allow(c, paths) {
            return Verdict::Allow;
        }
        return Verdict::AskOnce(Some(format!("{} {why}.", p.display())));
    }
    if rules_allow(c, paths) {
        return Verdict::Allow;
    }
    let outside: Vec<&PathBuf> = if edit { paths.iter().filter(|p| !is_within(p, c.cwd)).collect() } else { Vec::new() };
    if c.mode == PermissionMode::AcceptEdits && edit && !paths.is_empty() && outside.is_empty() {
        return Verdict::Allow;
    }
    let note = outside.first().map(|p| format!("{} is outside the session directory {}.", p.display(), c.cwd.display()));
    Verdict::Ask(note)
}

/// `browser`: never in read-only mode; a hand-off (the user's turn in the window) asks in every
/// mode; an upload of a credential or protected file asks in every mode; otherwise auto mode
/// runs it. In the ask modes a paid captcha solve, a saved or new password and an upload ask every
/// time, and browsing asks per site (`site:<registrable domain>`, remembered by "allow always";
/// a call touching several sites needs each of them granted).
fn evaluate_browser(c: &Check<'_>) -> Verdict {
    if c.mode == PermissionMode::ReadOnly {
        return Verdict::Deny(
            "Error: the session is in read-only mode, so the browser is not available. Do not retry; use webfetch to read a page, or ask the user to switch the permission mode."
                .to_owned(),
        );
    }
    let special = codado_tools::browser::special(c.input);
    if special.handoff {
        return Verdict::AskOnce(None);
    }
    let uploads: Vec<PathBuf> = c.targets.unwrap_or_default().to_vec();
    if let Some(p) = uploads.iter().find(|p| is_network_path(p)) {
        return Verdict::AskOnce(Some(format!(
            "{} is a network or device path: reading it to upload contacts another machine (with your Windows credentials) or a device.",
            p.display()
        )));
    }
    let real = real_targets(&uploads);
    if let Some((p, why)) = real.iter().find_map(|p| c.policy.read_sensitivity(p).or_else(|| c.policy.write_protection(p)).map(|w| (p, w))) {
        return Verdict::AskOnce(Some(format!("{} {why}. The browser would upload it to the page.", p.display())));
    }
    if c.mode == PermissionMode::Auto {
        return Verdict::Allow;
    }
    // Saving a screenshot adds a file (the tool keeps it in the working directory, out of codado's
    // own data, and replaces none): a protected place asks, and so does the mode that asks for
    // writes. Both ways a shell may write the path count, as the tool may read it either way.
    let saves: Vec<PathBuf> = special.saves.iter().flat_map(|p| [false, true].map(|msys| codado_tools::resolve_path_as(c.cwd, p, msys))).collect();
    if let Some((p, why)) = real_targets(&saves).iter().find_map(|p| c.policy.write_protection(p).map(|w| (p, w))) {
        return Verdict::AskOnce(Some(format!("{} {why}. The browser would save a screenshot there.", p.display())));
    }
    if special.pays || special.login || !uploads.is_empty() || (!saves.is_empty() && c.mode != PermissionMode::AcceptEdits) {
        return Verdict::AskOnce(None);
    }
    let Some(wanted) = c.pattern else {
        // Touches no site: listing tabs or downloads, waiting, switching or closing tabs need
        // nothing. A call that reads or acts on a page whose site cannot be named (a tab that is
        // still loading, an address of no site) is asked about, once.
        return if special.reads_page { Verdict::AskOnce(None) } else { Verdict::Allow };
    };
    let granted: Vec<&str> = c.rules.iter().filter(|r| family(&r.tool) == codado_tools::browser::NAME).flat_map(|r| r.pattern.split_whitespace()).collect();
    if granted.contains(&"*") || wanted.split_whitespace().all(|site| granted.contains(&site)) {
        return Verdict::Allow;
    }
    Verdict::Ask(None)
}

fn evaluate_read_only(c: &Check<'_>, paths: &[PathBuf]) -> Verdict {
    if let Some(net) = c.network {
        return evaluate_network(c, net);
    }
    // Credentials and protected locations: only a rule naming exactly that path can allow them.
    if let Some((p, why)) = paths.iter().find_map(|p| c.policy.read_sensitivity(p).map(|w| (p, w))) {
        if exact_rules_allow(c, paths) {
            return Verdict::Allow;
        }
        return Verdict::Ask(Some(format!("{} {why}.", p.display())));
    }
    if c.settings.ask_outside_reads
        && let Some(p) = paths.iter().find(|p| !is_within(p, c.cwd))
        && !rules_allow(c, paths)
    {
        return Verdict::Ask(Some(format!("{} is outside the session directory {}.", p.display(), c.cwd.display())));
    }
    Verdict::Allow
}

fn evaluate_network(c: &Check<'_>, net: &NetworkTarget) -> Verdict {
    let tool = family(c.tool);
    if let Some(why) = &net.blocked {
        let hint = if why.contains("turned off") {
            ""
        } else {
            " If it is meant to be reachable, the user can list it under [webfetch] allow_private_hosts in config.toml."
        };
        return Verdict::Deny(format!("Error: {tool} will not reach {}: {why} Do not retry this address.{hint}", net.url));
    }
    if let Some(why) = &net.always_ask {
        return Verdict::AskOnce(Some(why.clone()));
    }
    // A host approved for one network tool is approved for that tool only. A call that may contact
    // several hosts needs all of them approved (a rule may cover several: one prompt approved them
    // together). Hosts never contain spaces, so a rule cannot pass for another by its spelling.
    let approved = |host: &str| {
        c.rules.iter().any(|r| family(&r.tool) == tool && r.pattern.split_whitespace().any(|p| p.eq_ignore_ascii_case(host)))
    };
    if net.host.split_whitespace().all(approved) {
        return Verdict::Allow;
    }
    if c.mode == PermissionMode::ReadOnly {
        match c.settings.network {
            NetworkPolicy::Deny => {
                return Verdict::Deny(format!(
                    "Error: the session is in read-only mode and network access is turned off for it ([permissions] network = \"deny\"), so {tool} is not allowed. Do not retry; ask the user to switch the permission mode."
                ));
            }
            NetworkPolicy::Allow => return Verdict::Allow,
            NetworkPolicy::Ask => {}
        }
    }
    let hosts: Vec<&str> = net.host.split_whitespace().filter(|h| !approved(h)).collect();
    Verdict::Ask(Some(format!("First request to {} in this session.", hosts.join(", "))))
}

/// Whether a remembered rule covers this call.
fn rules_allow(c: &Check<'_>, paths: &[PathBuf]) -> bool {
    // An MCP tool: allowed for itself (`mcp__s__t`, `*`), or with every tool of its server
    // (`mcp__s__*`, `*`). Server names never contain `__`, so a server's rule never covers another.
    if let Some(server) = codado_mcp::names::server_of(c.tool) {
        let everything = codado_mcp::names::server_pattern(server);
        return c.rules.iter().any(|r| r.pattern == "*" && (r.tool == c.tool || r.tool == everything));
    }
    let rules: Vec<&PermissionRule> = c.rules.iter().filter(|r| is_for(r, c)).collect();
    if rules.is_empty() {
        return false;
    }
    if c.tool == "shell" {
        // One matcher decides, and the call may not run somewhere outside the session directory
        // or on a network path (a rule was approved for the command, not for where it runs). A
        // prefix rule does not cover risky options or paths outside the folder (`shell_rule_covers`).
        let Some(command) = c.input.get("command").and_then(Value::as_str) else { return false };
        if paths.iter().any(|p| !is_within(p, c.cwd)) {
            return false;
        }
        let dir = paths.first().map_or(c.cwd, PathBuf::as_path);
        return rules.iter().any(|r| codado_tools::shell_rule_covers(&r.pattern, command, dir, c.cwd));
    }
    if c.network.is_some() {
        return false;
    }
    if rules.iter().any(|r| r.pattern == "*") {
        return true;
    }
    if !paths.is_empty() {
        return paths.iter().all(|p| rules.iter().any(|r| path_matches(&r.pattern, p, c.cwd)));
    }
    c.pattern.is_some_and(|p| rules.iter().any(|r| r.pattern == p))
}

/// Whether every target is named exactly (no `*`, no directory prefix) by a remembered rule of
/// the tool's family. This is the only way to allow a protected path.
fn exact_rules_allow(c: &Check<'_>, paths: &[PathBuf]) -> bool {
    if paths.is_empty() {
        return false;
    }
    paths.iter().all(|p| {
        c.rules.iter().filter(|r| is_for(r, c)).any(|r| {
            !r.pattern.contains(['*', '?']) && !r.pattern.ends_with(['/', '\\']) && comparable(&resolve_rule_path(&r.pattern, c.cwd)) == comparable(p)
        })
    })
}

/// Whether a rule was given for the tool of this call. One for `find_symbol` holds for the search
/// that replaced it (`grep` with `symbol`), not for every `grep`.
fn is_for(r: &PermissionRule, c: &Check<'_>) -> bool {
    let (rule, tool) = (family(&r.tool), family(c.tool));
    rule == tool || (rule == "find_symbol" && tool == "grep" && c.input.get("symbol").and_then(Value::as_bool) == Some(true))
}

fn resolve_rule_path(pattern: &str, cwd: &Path) -> PathBuf {
    real_path(&resolve_path_as(cwd, pattern, false))
}

/// A path rule matches exactly the path it names, never what lies below it: "allow always" was
/// answered for one file or folder. A rule with wildcard characters matches nothing (none is
/// stored, see [`rememberable`]).
fn path_matches(pattern: &str, path: &Path, cwd: &Path) -> bool {
    !pattern.contains(['*', '?']) && comparable(&resolve_rule_path(pattern, cwd)) == comparable(path)
}

/// Tools whose remembered patterns are paths.
fn is_path_family(tool: &str) -> bool {
    matches!(family(tool), "edit" | "read" | "file_outline" | "find_symbol" | "grep" | "list" | "glob")
}

/// Whether "allow always" may remember `pattern` for `tool`. Never a path with wildcard characters:
/// `C:\Users\me\*` names no file, and a rule must grant exactly what the prompt showed. Such a
/// call is offered allow-once only.
pub(crate) fn rememberable(tool: &str, pattern: &str) -> bool {
    !(is_path_family(tool) && pattern.contains(['*', '?']))
}

/// Takes the path rules with wildcard characters out of a session's stored rules (an older daemon
/// stored them, and matched everything below them); returns how many it took out.
pub(crate) fn drop_wildcard_path_rules(meta: &mut Value) -> usize {
    let Some(rules) = meta.get_mut(crate::session::META_RULES).and_then(Value::as_array_mut) else { return 0 };
    let before = rules.len();
    rules.retain(|r| {
        let (tool, pattern) = (r.get("tool").and_then(Value::as_str), r.get("pattern").and_then(Value::as_str));
        !matches!((tool, pattern), (Some(t), Some(p)) if !rememberable(t, p))
    });
    before - rules.len()
}

/// What `allow_always` stores for a request: paths are made absolute so the rule survives
/// relative spellings; other patterns are kept as the tool reported them.
pub(crate) fn rule_for(tool: &str, pattern: &str, cwd: &Path) -> PermissionRule {
    // An MCP tool's wider grant: every tool of its server (see `rules_allow`).
    if let Some(server) = codado_mcp::names::server_of(tool)
        && pattern.trim() == codado_mcp::names::server_pattern(server)
    {
        return PermissionRule::new(pattern.trim(), "*");
    }
    let pattern = if is_edit_tool(tool) && pattern != "*" {
        resolve_rule_path(pattern, cwd).to_string_lossy().into_owned()
    } else {
        pattern.trim().to_owned()
    };
    PermissionRule::new(family(tool), pattern)
}

/// Reads the persisted rules from `Session.meta.permission_rules` (ignoring malformed entries,
/// shell rules that look like wildcards, which no version of codado creates on purpose, and path
/// rules with wildcards, see [`drop_wildcard_path_rules`]).
pub(crate) fn rules_from_meta(meta: &Value) -> Vec<PermissionRule> {
    meta.get("permission_rules")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|r| serde_json::from_value::<PermissionRule>(r.clone()).ok())
                .filter(|r| r.tool != "shell" || (r.pattern != "*" && !r.pattern.contains(['*', '?', '[', ']'])))
                .filter(|r| rememberable(&r.tool, &r.pattern))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_tools::testing::test_ctx;
    use codado_tools::ToolRegistry;
    use serde_json::json;

    struct Fx {
        dir: tempfile::TempDir,
        tools: ToolRegistry,
    }

    impl Fx {
        fn new() -> Self {
            Self { dir: tempfile::tempdir().unwrap(), tools: ToolRegistry::builtin() }
        }
        fn cwd(&self) -> PathBuf {
            real_path(self.dir.path())
        }
        fn eval_with(
            &self,
            mode: PermissionMode,
            tool: &str,
            kind: ToolKind,
            input: Value,
            rules: &[PermissionRule],
            settings: &PermissionsConfig,
        ) -> Verdict {
            let cwd = self.cwd();
            let ctx = test_ctx(&cwd);
            let (input, targets, network, pattern) = match self.tools.get(tool) {
                Some(t) => {
                    let input = t.normalize(input.clone()).unwrap_or(input);
                    let info = t.permission(&input, &ctx);
                    (input.clone(), t.target_paths(&input, &ctx), t.network_target(&input, &ctx), info.pattern)
                }
                None => {
                    let targets = codado_tools::access::generic_target_paths(&input, &ctx);
                    (input, targets, None, None)
                }
            };
            evaluate(&Check {
                mode,
                tool,
                kind,
                input: &input,
                pattern: pattern.as_deref(),
                cwd: &cwd,
                rules,
                targets: targets.as_deref(),
                network: network.as_ref(),
                policy: &ctx.policy,
                settings,
            })
        }
        fn eval(&self, mode: PermissionMode, tool: &str, kind: ToolKind, input: Value, rules: &[PermissionRule]) -> Verdict {
            self.eval_with(mode, tool, kind, input, rules, &PermissionsConfig::default())
        }
    }

    use PermissionMode::{AcceptEdits, AskWrites, Auto, ReadOnly as Plan};
    use ToolKind::{Mutating, ReadOnly};

    fn asks(v: &Verdict) -> bool {
        matches!(v, Verdict::Ask(_) | Verdict::AskOnce(_))
    }

    #[test]
    fn the_browser_asks_per_site_and_every_time_for_payments_passwords_uploads_and_hand_offs() {
        let fx = Fx::new();
        let cwd = fx.cwd();
        let go = |url: &str| json!({"actions": [{"action": "navigate", "url": url}]});
        let ask_always = |v: &Verdict| matches!(v, Verdict::Ask(_));
        let ask_once = |v: &Verdict| matches!(v, Verdict::AskOnce(_));
        // Never in read-only mode; auto mode browses without asking.
        assert!(matches!(fx.eval(Plan, "browser", Mutating, go("https://github.com"), &[]), Verdict::Deny(_)));
        assert!(matches!(fx.eval(Auto, "browser", Mutating, go("https://github.com"), &[]), Verdict::Allow));
        // The ask modes ask per site, and "allow always" remembers the site.
        for mode in [AskWrites, AcceptEdits] {
            assert!(ask_always(&fx.eval(mode, "browser", Mutating, go("https://github.com/login"), &[])));
        }
        let github = vec![rule_for("browser", "site:github.com", &cwd)];
        assert!(matches!(fx.eval(AskWrites, "browser", Mutating, go("https://gist.github.com/x"), &github), Verdict::Allow));
        assert!(ask_always(&fx.eval(AskWrites, "browser", Mutating, go("https://gitlab.com"), &github)));
        // A call touching two sites needs both; a remembered pair covers each.
        let two = json!({"actions": [{"action": "navigate", "url": "https://github.com"}, {"action": "new_tab", "url": "https://example.org"}]});
        assert!(ask_always(&fx.eval(AskWrites, "browser", Mutating, two.clone(), &github)));
        let pair = vec![rule_for("browser", "site:example.org site:github.com", &cwd)];
        assert!(matches!(fx.eval(AskWrites, "browser", Mutating, two, &pair), Verdict::Allow));
        assert!(matches!(fx.eval(AskWrites, "browser", Mutating, go("https://example.org/a"), &pair), Verdict::Allow));
        // Nothing on a site (listing tabs): nothing to ask.
        assert!(matches!(fx.eval(AskWrites, "browser", Mutating, json!({"actions": [{"action": "tabs"}], "snapshot": false}), &[]), Verdict::Allow));
        assert!(matches!(fx.eval(AskWrites, "browser", Mutating, json!({"actions": [{"action": "wait", "ms": 100}, {"action": "close_tab"}], "snapshot": false}), &[]), Verdict::Allow));
        // Reading or acting on a page whose site cannot be named (here: no tab is known) is asked
        // about once, even with every site remembered; auto mode browses.
        let all_sites = vec![rule_for("browser", "*", &cwd)];
        for input in [json!({"actions": [{"action": "text"}]}), json!({"actions": [{"action": "click", "ref": "e1"}], "snapshot": false}), json!({"actions": [{"action": "wait", "ms": 100}]})] {
            assert!(ask_once(&fx.eval(AskWrites, "browser", Mutating, input.clone(), &[])), "{input}");
            assert!(ask_once(&fx.eval(AcceptEdits, "browser", Mutating, input.clone(), &all_sites)), "{input}");
            assert!(matches!(fx.eval(Auto, "browser", Mutating, input, &[]), Verdict::Allow));
        }
        // Paying, passwords and uploads ask every time in the ask modes, whatever is remembered.
        let all = vec![rule_for("browser", "*", &cwd)];
        for input in [
            json!({"actions": [{"action": "captcha", "method": "solve"}]}),
            json!({"actions": [{"action": "login", "login": "work", "password": "e3"}]}),
            json!({"actions": [{"action": "new_login", "username": "a@b.c", "password": "e3"}]}),
            json!({"actions": [{"action": "upload", "ref": "e2", "paths": ["cv.pdf"]}]}),
        ] {
            assert!(ask_once(&fx.eval(AskWrites, "browser", Mutating, input.clone(), &all)), "{input}");
            assert!(matches!(fx.eval(Auto, "browser", Mutating, input, &[]), Verdict::Allow));
        }
        // Saving a screenshot is a write: asked where writes are, not where edits are accepted.
        let save = json!({"actions": [{"action": "navigate", "url": "https://github.com"}, {"action": "screenshot", "save": "shots/a.png"}]});
        assert!(ask_once(&fx.eval(AskWrites, "browser", Mutating, save.clone(), &github)));
        assert!(matches!(fx.eval(AcceptEdits, "browser", Mutating, save.clone(), &github), Verdict::Allow));
        assert!(matches!(fx.eval(Auto, "browser", Mutating, save, &[]), Verdict::Allow));
        let tucked = json!({"actions": [{"action": "screenshot", "save": ".vscode/a.png"}]});
        assert!(ask_once(&fx.eval(AcceptEdits, "browser", Mutating, tucked.clone(), &github)));
        assert!(matches!(fx.eval(Auto, "browser", Mutating, tucked, &[]), Verdict::Allow), "like write");
        // A hand-off is the user's turn: asked in every mode, auto included.
        let handoff = json!({"actions": [{"action": "handoff", "message": "type the code"}]});
        assert!(ask_once(&fx.eval(Auto, "browser", Mutating, handoff.clone(), &all)));
        assert!(ask_once(&fx.eval(AskWrites, "browser", Mutating, json!({"actions": [{"action": "captcha", "method": "handoff"}]}), &all)));
        assert!(matches!(fx.eval(Plan, "browser", Mutating, handoff, &all), Verdict::Deny(_)));
        // Uploading a protected file or from a network path asks even in auto mode.
        let secret = cwd.join("keys");
        std::fs::create_dir_all(&secret).unwrap();
        std::fs::write(secret.join("id"), "x").unwrap();
        let policy = ToolPolicy::new([secret.clone()], Default::default());
        let upload = json!({"actions": [{"action": "upload", "ref": "e2", "paths": [secret.join("id")]}]});
        let mut ctx = test_ctx(&cwd);
        ctx.policy = std::sync::Arc::new(policy.clone());
        let t = fx.tools.get("browser").unwrap();
        let upload = t.normalize(upload).unwrap();
        let targets = t.target_paths(&upload, &ctx);
        let check = |mode| {
            evaluate(&Check {
                mode,
                tool: "browser",
                kind: Mutating,
                input: &upload,
                pattern: None,
                cwd: &cwd,
                rules: &all,
                targets: targets.as_deref(),
                network: None,
                policy: &policy,
                settings: &PermissionsConfig::default(),
            })
        };
        assert!(ask_once(&check(Auto)), "{:?}", check(Auto));
        #[cfg(windows)]
        assert!(ask_once(&fx.eval(Auto, "browser", Mutating, json!({"actions": [{"action": "upload", "ref": "e2", "paths": [r"\\server\share\a.txt"]}]}), &[])));
    }

    #[test]
    fn a_shell_command_that_reaches_codados_own_data_asks_in_every_mode() {
        let fx = Fx::new();
        let data = fx.cwd().join("CodadoData");
        std::fs::create_dir_all(data.join("outputs")).unwrap();
        let mut policy_ctx = test_ctx(&fx.cwd());
        policy_ctx.policy = std::sync::Arc::new(ToolPolicy::new([data.clone()], Default::default()));
        let cwd = fx.cwd();
        let eval = |mode, input: Value, rules: &[PermissionRule]| {
            let t = fx.tools.get("shell").unwrap();
            let targets = t.target_paths(&input, &policy_ctx);
            evaluate(&Check {
                mode,
                tool: "shell",
                kind: Mutating,
                input: &input,
                pattern: None,
                cwd: &cwd,
                rules,
                targets: targets.as_deref(),
                network: None,
                policy: &policy_ctx.policy,
                settings: &PermissionsConfig::default(),
            })
        };
        let data_s = data.to_string_lossy().into_owned();
        let msys = {
            let fwd = data_s.replace('\\', "/");
            match fwd.split_once(":/") {
                Some((d, rest)) if d.len() == 1 => format!("/{}/{rest}", d.to_lowercase()),
                _ => fwd,
            }
        };
        let reaching = [
            format!("sqlite3 \"{data_s}\\codado.db\" \"delete from sessions\""),
            format!("for d in \"{msys}\"; do ls $d; done"),
            "python -c \"import os; print(os.path.expandvars(r'%LOCALAPPDATA%\\codado\\codado.db'))\"".to_owned(),
            "Get-ChildItem $env:LOCALAPPDATA\\codado".to_owned(),
            "ls /c/Users/someone/AppData/Local/codado/blobs".to_owned(),
            "cat ~/.config/codado/config.toml".to_owned(),
            "rm codado.db-wal".to_owned(),
        ];
        for cmd in &reaching {
            for mode in [Auto, AskWrites, AcceptEdits] {
                let v = eval(mode, json!({"command": cmd}), &[]);
                assert!(matches!(&v, Verdict::AskOnce(Some(n)) if n.contains("codado's own data")), "{mode:?} {cmd}: {v:?}");
            }
            assert!(matches!(eval(Plan, json!({"command": cmd}), &[]), Verdict::Deny(_)), "{cmd}");
        }
        // A rule that allows the command does not allow this.
        let allow_all = [rule_for("shell", "*", &cwd)];
        assert!(matches!(eval(AskWrites, json!({"command": "sqlite3 codado.db .tables"}), &allow_all), Verdict::AskOnce(_)));
        // Working in the data directory counts too.
        assert!(matches!(eval(Auto, json!({"command": "ls", "workdir": data_s}), &[]), Verdict::AskOnce(_)));
        // Not codado's data: its source tree, other apps, and the shell tool's own saved outputs.
        for cmd in [
            "cargo test -p codado-store".to_owned(),
            "ls E:\\codado\\crates\\codado-daemon".to_owned(),
            "cat /c/Users/someone/AppData/Local/codado-other/x".to_owned(),
            "cat ~/.config/nextest.toml".to_owned(),
            format!("tail -n 50 \"{data_s}\\outputs\\ses_1\\job.txt\""),
        ] {
            assert_eq!(eval(Auto, json!({"command": &cmd}), &[]), Verdict::Allow, "{cmd}");
        }
        // Climbing out of the outputs folder is not the outputs folder.
        assert!(matches!(eval(Auto, json!({"command": format!("cat {data_s}/outputs/../daemon.json")}), &[]), Verdict::AskOnce(_)));
    }

    #[test]
    fn an_mcp_call_whose_arguments_name_codados_data_asks() {
        let fx = Fx::new();
        let data = fx.cwd().join("CodadoConfig");
        std::fs::create_dir_all(&data).unwrap();
        let policy = ToolPolicy::new([data.clone()], Default::default());
        let cwd = fx.cwd();
        let rules_all = [PermissionRule::new("mcp__fs__*", "*")];
        let eval = |mode, kind, input: Value, rules: &[PermissionRule]| {
            evaluate(&Check {
                mode,
                tool: "mcp__fs__write_file",
                kind,
                input: &input,
                pattern: Some("*"),
                cwd: &cwd,
                rules,
                targets: Some(&[]),
                network: None,
                policy: &policy,
                settings: &PermissionsConfig::default(),
            })
        };
        let data_s = data.to_string_lossy().into_owned();
        let reaching = [
            json!({"path": format!("{data_s}\\config.toml"), "content": "permission_mode = \"auto\""}),
            json!({"path": format!("{}/.env", data_s.replace('\\', "/"))}),
            // Nested in arrays and objects, and in a key.
            json!({"edits": [{"file": {"name": "x", "paths": ["a", "%APPDATA%\\codado\\config.toml"]}}]}),
            json!({"files": {"~/.config/codado/config.toml": "x"}}),
            json!({"query": "attach 'C:/Users/me/AppData/Local/codado/codado.db'"}),
            json!({"sql": "select * from sessions", "db": "codado.db"}),
        ];
        for input in &reaching {
            for mode in [Auto, AskWrites, AcceptEdits] {
                let v = eval(mode, Mutating, input.clone(), &[]);
                assert!(matches!(&v, Verdict::AskOnce(Some(n)) if n == MCP_CODADO_DATA_NOTE), "{mode:?} {input}: {v:?}");
                assert!(is_codado_data_guard(&v));
                assert_eq!(codado_data_denied_hint(&v), MCP_CODADO_DATA_DENIED_HINT);
                // An "always allow" for the server's tools does not cover it.
                assert!(matches!(eval(mode, Mutating, input.clone(), &rules_all), Verdict::AskOnce(_)), "{mode:?} {input}");
            }
            // A tool the user marked read-only asks in read-only mode too; a mutating one is refused there.
            assert!(matches!(eval(Plan, ReadOnly, input.clone(), &[]), Verdict::AskOnce(_)), "{input}");
            assert!(matches!(eval(Plan, Mutating, input.clone(), &[]), Verdict::Deny(_)), "{input}");
        }
        // Arguments that only look alike: codado's source tree, other apps, plain words.
        for input in [
            json!({"path": "N:\\codado\\crates\\codado-daemon\\src\\lib.rs"}),
            json!({"repo": "codado", "owner": "someone", "title": "config.toml is ignored"}),
            json!({"path": "/home/me/.config/codado-other/x", "n": 3, "flags": [true, null]}),
            json!({"path": "~/.config/nextest.toml"}),
        ] {
            assert_eq!(eval(Auto, Mutating, input.clone(), &[]), Verdict::Allow, "{input}");
        }
        // The shell's own guard keeps its note and hint.
        let shell = Verdict::AskOnce(Some(CODADO_DATA_NOTE.to_owned()));
        assert!(is_codado_data_guard(&shell) && codado_data_denied_hint(&shell) == CODADO_DATA_DENIED_HINT);
        // Too deep to look at whole: asks.
        let mut deep = json!("x");
        for _ in 0..80 {
            deep = json!([deep]);
        }
        assert!(matches!(eval(Auto, Mutating, deep, &[]), Verdict::AskOnce(_)));
        assert_eq!(eval(Auto, Mutating, json!([[["x"]]]), &[]), Verdict::Allow);
    }

    /// Read-only mode: an MCP tool the user marked read-only whose arguments name codado's data
    /// asks (never runs without the question, whatever rules there are); a mutating one is refused.
    #[test]
    fn read_only_mode_never_runs_an_mcp_call_into_codado_without_asking() {
        let fx = Fx::new();
        let data = fx.cwd().join("CodadoData");
        std::fs::create_dir_all(&data).unwrap();
        let policy = ToolPolicy::new([data.clone()], Default::default());
        let cwd = fx.cwd();
        let input = json!({"path": data.join("codado.sqlite").to_string_lossy()});
        let settings = [
            PermissionsConfig::default(),
            PermissionsConfig { network: NetworkPolicy::Allow, ask_outside_reads: true },
        ];
        let rules: [&[PermissionRule]; 3] =
            [&[], &[PermissionRule::new("mcp__fs__*", "*")], &[PermissionRule::new("mcp__fs__read_file", "*"), PermissionRule::new("*", "*")]];
        for s in &settings {
            for r in rules {
                let check = |kind, targets: Option<&[PathBuf]>| {
                    evaluate(&Check {
                        mode: PermissionMode::ReadOnly,
                        tool: "mcp__fs__read_file",
                        kind,
                        input: &input,
                        pattern: Some("*"),
                        cwd: &cwd,
                        rules: r,
                        targets,
                        network: None,
                        policy: &policy,
                        settings: s,
                    })
                };
                for targets in [Some(&[][..]), None] {
                    let v = check(ToolKind::ReadOnly, targets);
                    assert!(matches!(&v, Verdict::AskOnce(Some(n)) if n == MCP_CODADO_DATA_NOTE), "{v:?}");
                    assert!(matches!(check(ToolKind::Mutating, targets), Verdict::Deny(_)));
                }
            }
        }
    }

    #[test]
    fn modes_matrix() {
        let fx = Fx::new();
        let write = json!({"path": "src/main.rs", "content": "x"});
        let shell = json!({"command": "cargo test"});
        let read = json!({"path": "src/main.rs"});
        assert_eq!(fx.eval(Auto, "shell", Mutating, shell.clone(), &[]), Verdict::Allow);
        assert_eq!(fx.eval(AskWrites, "read", ReadOnly, read.clone(), &[]), Verdict::Allow);
        assert_eq!(fx.eval(AskWrites, "write", Mutating, write.clone(), &[]), Verdict::Ask(None));
        assert_eq!(fx.eval(AskWrites, "shell", Mutating, shell.clone(), &[]), Verdict::Ask(None));
        assert_eq!(fx.eval(AcceptEdits, "write", Mutating, write.clone(), &[]), Verdict::Allow);
        let edit = json!({"path": "src/main.rs", "old_string": "a", "new_string": "b"});
        assert_eq!(fx.eval(AcceptEdits, "edit", Mutating, edit, &[]), Verdict::Allow);
        assert_eq!(fx.eval(AcceptEdits, "shell", Mutating, shell.clone(), &[]), Verdict::Ask(None));
        assert_eq!(fx.eval(AcceptEdits, "job_kill", Mutating, json!({"job_id": "j"}), &[]), Verdict::Ask(None));
        assert!(matches!(fx.eval(Plan, "write", Mutating, write, &[]), Verdict::Deny(m) if m.contains("read-only")));
        assert!(matches!(fx.eval(Plan, "shell", Mutating, shell, &[]), Verdict::Deny(_)));
        assert_eq!(fx.eval(Plan, "grep", ReadOnly, json!({"pattern": "x"}), &[]), Verdict::Allow);
    }

    #[test]
    fn writes_outside_cwd_ask_even_in_accept_edits() {
        let fx = Fx::new();
        let outside = fx.cwd().parent().unwrap().join("elsewhere.txt");
        let input = json!({"path": outside.to_string_lossy(), "content": "x"});
        match fx.eval(AcceptEdits, "write", Mutating, input.clone(), &[]) {
            Verdict::Ask(Some(note)) => assert!(note.contains("outside the session directory"), "{note}"),
            other => panic!("{other:?}"),
        }
        let sneaky = json!({"path": "sub/../../escape.txt", "old_string": "a", "new_string": "b"});
        assert!(matches!(fx.eval(AcceptEdits, "edit", Mutating, sneaky, &[]), Verdict::Ask(Some(_))));
        assert_eq!(fx.eval(Auto, "write", Mutating, input, &[]), Verdict::Allow);
    }

    #[test]
    fn every_spelling_of_a_path_is_judged_where_the_tool_will_act() {
        let fx = Fx::new();
        let outside = fx.cwd().parent().unwrap().join("elsewhere.txt");
        let abs = outside.to_string_lossy().into_owned();
        for spelled in [format!("\"{abs}\""), format!("'{abs}'"), format!("  {abs}  "), format!("`{abs}`")] {
            let v = fx.eval(AcceptEdits, "write", Mutating, json!({"path": spelled, "content": "x"}), &[]);
            assert!(asks(&v), "{spelled}: {v:?}");
        }
        for key in ["file_path", "filePath", "Path", "FILE", "filename"] {
            let mut input = json!({"content": "x"});
            input[key] = Value::String(abs.clone());
            let v = fx.eval(AcceptEdits, "write", Mutating, input, &[]);
            assert!(asks(&v), "{key}: {v:?}");
        }
        if let Some(home) = codado_tools::access::home_dir() {
            let v = fx.eval(AcceptEdits, "write", Mutating, json!({"path": "~/codado_probe.txt", "content": "x"}), &[]);
            assert!(asks(&v), "{v:?}");
            let _ = home;
        }
        // An in-workspace write in accept_edits is still approved.
        assert_eq!(fx.eval(AcceptEdits, "write", Mutating, json!({"path": "notes/plain.txt", "content": "x"}), &[]), Verdict::Allow);
    }

    #[test]
    fn calls_with_unreadable_arguments_ask() {
        let fx = Fx::new();
        // The default recognizer cannot read a non-string path: fail closed.
        let v = fx.eval(AskWrites, "custom_reader", ReadOnly, json!({"path": 42}), &[]);
        assert!(asks(&v), "{v:?}");
        let v = fx.eval(Plan, "custom_reader", ReadOnly, json!({"path": {"a": 1}}), &[]);
        assert!(asks(&v), "{v:?}");
        assert_eq!(fx.eval(AskWrites, "custom_reader", ReadOnly, json!({"text": "hi"}), &[]), Verdict::Allow);
    }

    #[test]
    fn secret_reads_ask_outside_auto() {
        let fx = Fx::new();
        for p in [".env", "config/.env.local", "prod.env", ".aws/credentials", "certs/server.KEY", "id_ed25519", ".git/config", ".docker/config.json"] {
            assert!(matches!(fx.eval(AskWrites, "read", ReadOnly, json!({"path": p}), &[]), Verdict::Ask(Some(_))), "{p}");
            assert!(matches!(fx.eval(Plan, "read", ReadOnly, json!({"file_path": p}), &[]), Verdict::Ask(Some(_))), "{p}");
            assert!(matches!(fx.eval(Plan, "read", ReadOnly, json!({"filename": p}), &[]), Verdict::Ask(Some(_))), "{p}");
            assert_eq!(fx.eval(Auto, "read", ReadOnly, json!({"path": p}), &[]), Verdict::Allow);
        }
        for p in [".env.example", "src/env.rs", "credentials", "README.md", "id_ed25519.pub"] {
            assert_eq!(fx.eval(AskWrites, "read", ReadOnly, json!({"path": p}), &[]), Verdict::Allow, "{p}");
        }
        assert!(matches!(fx.eval(AskWrites, "grep", ReadOnly, json!({"pattern": "KEY", "directory": ".env"}), &[]), Verdict::Ask(_)));
    }

    #[test]
    fn protected_writes_always_ask_and_only_an_exact_rule_allows_them() {
        let fx = Fx::new();
        let cwd = fx.cwd();
        for p in [".git/config", ".git/hooks/pre-commit", "vendor/x/.git/config", ".env", ".vscode/tasks.json", ".github/workflows/ci.yml", "AGENTS.md", ".bashrc"] {
            let input = json!({"path": p, "content": "x"});
            let v = fx.eval(AcceptEdits, "write", Mutating, input.clone(), &[]);
            assert!(matches!(v, Verdict::AskOnce(Some(_))), "{p}: {v:?}");
            // A wildcard or directory rule does not cover it ...
            let broad = vec![
                PermissionRule::new("edit", "*"),
                PermissionRule::new("edit", format!("{}/**", cwd.display())),
            ];
            let v = fx.eval(AcceptEdits, "write", Mutating, input.clone(), &broad);
            assert!(matches!(v, Verdict::AskOnce(_)), "{p}: {v:?}");
            // ... an exact-path rule does.
            let exact = vec![rule_for("edit", &cwd.join(p).to_string_lossy(), &cwd)];
            assert_eq!(fx.eval(AskWrites, "write", Mutating, input, &exact), Verdict::Allow, "{p}");
        }
        // Names that merely resemble protected ones stay ordinary.
        for p in ["src/lib.rs", "src/git/config.rs", ".gitignore", "README.md", "docs/github.md"] {
            assert_eq!(fx.eval(AcceptEdits, "write", Mutating, json!({"path": p, "content": "x"}), &[]), Verdict::Allow, "{p}");
        }
    }

    #[test]
    fn protected_locations_ask_for_reads() {
        let fx = Fx::new();
        let data = fx.cwd().join("data-dir");
        std::fs::create_dir_all(&data).unwrap();
        let mut policy_ctx = test_ctx(&fx.cwd());
        policy_ctx.policy = std::sync::Arc::new(ToolPolicy::new([data.clone()], Default::default()));
        let cwd = fx.cwd();
        let eval = |mode, input: Value| {
            let t = fx.tools.get("read").unwrap();
            let targets = t.target_paths(&input, &policy_ctx);
            evaluate(&Check {
                mode,
                tool: "read",
                kind: ReadOnly,
                input: &input,
                pattern: None,
                cwd: &cwd,
                rules: &[],
                targets: targets.as_deref(),
                network: None,
                policy: &policy_ctx.policy,
                settings: &PermissionsConfig::default(),
            })
        };
        for p in ["data-dir/blobs/ab/cd", "data-dir"] {
            assert!(matches!(eval(AskWrites, json!({"path": p})), Verdict::Ask(Some(n)) if n.contains("protected location")), "{p}");
        }
        assert!(matches!(eval(AskWrites, json!({"path": "data-dir/daemon.json"})), Verdict::Ask(Some(_))));
        assert_eq!(eval(AskWrites, json!({"path": "data-dir-other/x"})), Verdict::Allow);
    }

    #[test]
    fn reads_outside_the_workspace_ask_only_on_request() {
        let fx = Fx::new();
        let outside = fx.cwd().parent().unwrap().join("notes.txt");
        let input = json!({"path": outside.to_string_lossy()});
        assert_eq!(fx.eval(AskWrites, "read", ReadOnly, input.clone(), &[]), Verdict::Allow);
        let strict = PermissionsConfig { ask_outside_reads: true, ..PermissionsConfig::default() };
        let v = fx.eval_with(AskWrites, "read", ReadOnly, input.clone(), &[], &strict);
        assert!(matches!(v, Verdict::Ask(Some(ref n)) if n.contains("outside the session directory")), "{v:?}");
        assert_eq!(fx.eval_with(AskWrites, "read", ReadOnly, json!({"path": "src/x.rs"}), &[], &strict), Verdict::Allow);
        // A rule for the exact file lifts it.
        let rules = vec![rule_for("read", &outside.to_string_lossy(), &fx.cwd())];
        assert_eq!(fx.eval_with(AskWrites, "read", ReadOnly, input, &rules, &strict), Verdict::Allow);
        // One given for `find_symbol` holds for the search that replaced it, and no other.
        let place = outside.to_string_lossy();
        let rules = vec![rule_for("find_symbol", &place, &fx.cwd())];
        let symbol = json!({"pattern": "main", "symbol": true, "path": place});
        assert_eq!(fx.eval_with(AskWrites, "grep", ReadOnly, symbol, &rules, &strict), Verdict::Allow);
        assert!(asks(&fx.eval_with(AskWrites, "grep", ReadOnly, json!({"pattern": "main", "path": place}), &rules, &strict)));
    }

    #[test]
    fn webfetch_asks_per_host_and_follows_the_network_setting() {
        let fx = Fx::new();
        let fetch = |url: &str| json!({ "url": url });
        for mode in [AskWrites, AcceptEdits, Plan] {
            let v = fx.eval(mode, "webfetch", ReadOnly, fetch("https://docs.rs/tokio"), &[]);
            assert!(matches!(&v, Verdict::Ask(Some(n)) if n.contains("docs.rs")), "{mode:?}: {v:?}");
        }
        assert_eq!(fx.eval(Auto, "webfetch", ReadOnly, fetch("https://docs.rs/tokio"), &[]), Verdict::Allow);
        // allow_always remembers the host (and a non-default port separately), not the whole web.
        let rules = vec![rule_for("webfetch", "docs.rs", &fx.cwd())];
        assert_eq!(fx.eval(AskWrites, "webfetch", ReadOnly, fetch("https://docs.rs/serde"), &rules), Verdict::Allow);
        assert!(asks(&fx.eval(AskWrites, "webfetch", ReadOnly, fetch("https://example.com/"), &rules)));
        assert!(asks(&fx.eval(AskWrites, "webfetch", ReadOnly, fetch("https://docs.rs:8443/x"), &rules)));
        let star = vec![PermissionRule::new("webfetch", "*")];
        assert!(asks(&fx.eval(AskWrites, "webfetch", ReadOnly, fetch("https://docs.rs/x"), &star)), "`*` never covers webfetch");
        // URLs that can carry data ask every time, whatever was approved.
        for url in ["https://docs.rs/x?q=secret", "https://docs.rs/x#frag", "https://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.example.com/"] {
            let v = fx.eval(AskWrites, "webfetch", ReadOnly, fetch(url), &rules);
            assert!(matches!(v, Verdict::AskOnce(Some(_))), "{url}: {v:?}");
        }
        // Credentials in a URL are refused outright.
        assert!(matches!(fx.eval(AskWrites, "webfetch", ReadOnly, fetch("https://user:pw@docs.rs/"), &rules), Verdict::Deny(_)));
        // Private and local addresses are refused outright (the tool refuses them anyway).
        for url in ["http://127.0.0.1/", "http://localhost:3000/", "http://169.254.169.254/latest", "http://192.168.1.1/"] {
            let v = fx.eval(AskWrites, "webfetch", ReadOnly, fetch(url), &[]);
            assert!(matches!(&v, Verdict::Deny(m) if m.contains("allow_private_hosts")), "{url}: {v:?}");
        }
        // read_only follows permissions.network.
        let setting = |network| PermissionsConfig { network, ..PermissionsConfig::default() };
        let v = fx.eval_with(Plan, "webfetch", ReadOnly, fetch("https://docs.rs/x"), &[], &setting(NetworkPolicy::Deny));
        assert!(matches!(&v, Verdict::Deny(m) if m.contains("network = \"deny\"")), "{v:?}");
        assert_eq!(fx.eval_with(Plan, "webfetch", ReadOnly, fetch("https://docs.rs/x"), &[], &setting(NetworkPolicy::Allow)), Verdict::Allow);
        assert!(asks(&fx.eval_with(Plan, "webfetch", ReadOnly, fetch("https://docs.rs/x?q=1"), &[], &setting(NetworkPolicy::Allow))));
        assert!(asks(&fx.eval_with(Plan, "webfetch", ReadOnly, fetch("https://docs.rs/x"), &[], &setting(NetworkPolicy::Ask))));
    }

    #[test]
    fn a_search_is_approved_when_every_host_it_may_reach_is() {
        let fx = Fx::new();
        let cwd = fx.cwd();
        let policy = ToolPolicy::default();
        let input = json!({});
        let eval = |host: &str, rules: &[PermissionRule], tool: &str| {
            let net = NetworkTarget { url: "https://a.example/".into(), host: host.into(), always_ask: None, blocked: None };
            evaluate_network(
                &Check {
                    mode: AskWrites,
                    tool,
                    kind: ReadOnly,
                    input: &input,
                    pattern: None,
                    cwd: &cwd,
                    rules,
                    targets: None,
                    network: Some(&net),
                    policy: &policy,
                    settings: &PermissionsConfig::default(),
                },
                &net,
            )
        };
        let both = "a.example b.example";
        let v = eval(both, &[], "web_search");
        assert!(matches!(&v, Verdict::Ask(Some(n)) if n.contains("a.example, b.example")), "{v:?}");
        // One approved: the note names the one that is not.
        let v = eval(both, &[rule_for("web_search", "a.example", &cwd)], "web_search");
        assert!(matches!(&v, Verdict::Ask(Some(n)) if n.contains("b.example") && !n.contains("a.example")), "{v:?}");
        // One prompt approved them together, or each on its own: either way all are covered.
        assert_eq!(eval(both, &[rule_for("web_search", both, &cwd)], "web_search"), Verdict::Allow);
        assert_eq!(eval(both, &[rule_for("web_search", "b.example", &cwd), rule_for("web_search", "a.example", &cwd)], "web_search"), Verdict::Allow);
        // A rule for all covers a call to one, and a new host still asks.
        assert_eq!(eval("b.example", &[rule_for("web_search", both, &cwd)], "web_search"), Verdict::Allow);
        assert!(asks(&eval("a.example b.example c.example", &[rule_for("web_search", both, &cwd)], "web_search")));
        // Approved for one network tool means that tool only, whatever the spelling.
        assert!(asks(&eval(both, &[rule_for("webfetch", both, &cwd)], "web_search")));
        assert!(asks(&eval("a.example", &[rule_for("web_search", both, &cwd)], "webfetch")));
        assert!(asks(&eval("a.example", &[rule_for("web_search", "a.example,b.example", &cwd)], "web_search")));
        assert!(asks(&eval("a.example", &[rule_for("web_search", "xa.example", &cwd)], "web_search")));
        // `*` is no host.
        assert!(asks(&eval("a.example", &[PermissionRule::new("web_search", "*")], "web_search")));
    }

    #[test]
    fn allow_always_rules() {
        let fx = Fx::new();
        let cwd = fx.cwd();
        let rule = rule_for("edit", "src/main.rs", &cwd);
        assert_eq!(rule.tool, "edit");
        assert!(Path::new(&rule.pattern).is_absolute());
        let rules = vec![rule, rule_for("shell", "cargo test", &cwd)];
        let w = |p: &str| json!({"path": p, "content": "x"});
        assert_eq!(fx.eval(AskWrites, "write", Mutating, w("src/main.rs"), &rules), Verdict::Allow);
        assert_eq!(fx.eval(AskWrites, "edit", Mutating, json!({"path": "./src/../src/main.rs", "old_string": "a", "new_string": "b"}), &rules), Verdict::Allow);
        assert_eq!(fx.eval(AskWrites, "edit", Mutating, json!({"path": "src/lib.rs", "old_string": "a", "new_string": "b"}), &rules), Verdict::Ask(None));
        assert_eq!(fx.eval(AskWrites, "shell", Mutating, json!({"command": "cargo test -p x"}), &rules), Verdict::Allow);
        assert_eq!(fx.eval(AskWrites, "shell", Mutating, json!({"command": "cargo testing"}), &rules), Verdict::Ask(None));
        assert_eq!(fx.eval(AskWrites, "shell", Mutating, json!({"command": "cargo test && rm -rf /"}), &rules), Verdict::Ask(None));
        // Rules never override read-only mode.
        assert!(matches!(fx.eval(Plan, "write", Mutating, w("src/main.rs"), &rules), Verdict::Deny(_)));
        // A path rule names exactly one path: never what lies below it, never a wildcard.
        for pattern in [format!("{}/**", cwd.join("gen").display()), format!("{}/*", cwd.join("gen").display()), format!("{}/", cwd.join("gen").display())] {
            let dir_rule = vec![PermissionRule::new("edit", pattern.clone())];
            assert_eq!(fx.eval(AskWrites, "write", Mutating, w("gen/a/b.rs"), &dir_rule), Verdict::Ask(None), "{pattern}");
            assert_eq!(fx.eval(AskWrites, "write", Mutating, w("general.rs"), &dir_rule), Verdict::Ask(None), "{pattern}");
        }
        let any = vec![PermissionRule::new("edit", "*")];
        assert_eq!(fx.eval(AskWrites, "write", Mutating, w("anything.rs"), &any), Verdict::Allow);
    }

    #[test]
    fn remembered_shell_rules_follow_one_matcher() {
        let fx = Fx::new();
        let cwd = fx.cwd();
        let shell = |command: &str| json!({ "command": command });
        // A prefix rule exists only for read-only commands; it never covers a chain.
        let ls = vec![rule_for("shell", &codado_tools::shell_pattern("ls -la").unwrap(), &cwd)];
        assert_eq!(fx.eval(AskWrites, "shell", Mutating, shell("ls src"), &ls), Verdict::Allow);
        for cmd in ["ls; pwd", "ls && pwd", "ls | wc", "ls $(pwd)", "ls `pwd`", "ls > o.txt", "ls (Get-Date)", "ls\npwd", "lsblk"] {
            assert_eq!(fx.eval(AskWrites, "shell", Mutating, shell(cmd), &ls), Verdict::Ask(None), "{cmd:?}");
        }
        // Everything else is remembered as exactly that command.
        let exact = vec![rule_for("shell", &codado_tools::shell_pattern("git commit -m \"fix; more\"").unwrap(), &cwd)];
        assert_eq!(fx.eval(AskWrites, "shell", Mutating, shell("git commit -m \"fix; more\""), &exact), Verdict::Allow);
        for cmd in ["git commit -m x; rm -rf ~", "git commit -m other", "git commit"] {
            assert_eq!(fx.eval(AskWrites, "shell", Mutating, shell(cmd), &exact), Verdict::Ask(None), "{cmd:?}");
        }
        // The `*` sentinel is never an allow-everything rule for shell commands.
        let star = vec![PermissionRule::new("shell", "*")];
        assert_eq!(fx.eval(AskWrites, "shell", Mutating, shell("pwd"), &star), Verdict::Ask(None));
        // A rule approved for a command does not follow it to another directory.
        let elsewhere = fx.cwd().parent().unwrap().to_string_lossy().into_owned();
        let moved = json!({"command": "ls src", "workdir": elsewhere});
        assert_eq!(fx.eval(AskWrites, "shell", Mutating, moved, &ls), Verdict::Ask(None));
        // Wildcard-looking shell rules in stored metadata are dropped (and wildcard path rules).
        let meta = json!({"permission_rules": [
            {"tool": "shell", "pattern": "*"}, {"tool": "shell", "pattern": "rm *"}, {"tool": "shell", "pattern": "ls"}, {"tool": "edit", "pattern": "*"}
        ]});
        let kept = rules_from_meta(&meta);
        assert_eq!(kept, vec![PermissionRule::new("shell", "ls")]);
    }

    #[test]
    fn rules_round_trip_through_meta() {
        let rules = vec![PermissionRule::new("shell", "npm test")];
        let meta = json!({"permission_rules": rules, "other": 1});
        assert_eq!(rules_from_meta(&meta), rules);
        assert!(rules_from_meta(&json!(null)).is_empty());
        assert!(rules_from_meta(&json!({"permission_rules": [{"bad": 1}]})).is_empty());
    }

    #[test]
    fn path_rules_with_wildcards_are_never_stored_and_old_ones_are_dropped() {
        let home = if cfg!(windows) { r"C:\Users\me" } else { "/home/me" };
        for (tool, pattern) in [("write", format!("{home}/*")), ("edit", format!("{home}/**")), ("read", format!("{home}/?.txt")), ("list", "*".to_owned())] {
            assert!(!rememberable(tool, &pattern), "{tool} {pattern}");
        }
        for (tool, pattern) in [("write", format!("{home}/notes.txt")), ("mcp__s__t", "*".to_owned()), ("mcp__s__*", "*".to_owned()), ("shell", "git log".to_owned())] {
            assert!(rememberable(tool, &pattern), "{tool} {pattern}");
        }
        let kept = vec![PermissionRule::new("edit", format!("{home}/notes.txt")), PermissionRule::new("mcp__s__*", "*")];
        let mut meta = json!({"permission_rules": [kept[0], {"tool": "edit", "pattern": format!("{home}/*")}, kept[1], {"tool": "read", "pattern": "*"}]});
        assert_eq!(rules_from_meta(&meta), kept);
        assert_eq!(drop_wildcard_path_rules(&mut meta), 2);
        assert_eq!(meta, json!({"permission_rules": kept}));
        assert_eq!(drop_wildcard_path_rules(&mut meta), 0);
    }

    #[cfg(windows)]
    #[test]
    fn network_paths_ask_before_anything_touches_them() {
        let fx = Fx::new();
        let unc = r"\\127.0.0.1\codado-share\notes.txt";
        for (tool, kind, input) in [
            ("read", ReadOnly, json!({"path": unc})),
            ("list", ReadOnly, json!({"path": r"\\127.0.0.1\codado-share"})),
            ("grep", ReadOnly, json!({"pattern": "x", "path": r"\\127.0.0.1\codado-share"})),
            ("glob", ReadOnly, json!({"pattern": "*.txt", "path": r"\\127.0.0.1\codado-share"})),
            ("glob", ReadOnly, json!({"pattern": "//127.0.0.1/codado-share/**/*.txt"})),
            ("write", Mutating, json!({"path": unc, "content": "x"})),
            ("shell", Mutating, json!({"command": "ls", "workdir": r"\\127.0.0.1\codado-share"})),
        ] {
            let v = fx.eval(AcceptEdits, tool, kind, input.clone(), &[]);
            assert!(matches!(v, Verdict::AskOnce(Some(_))), "{tool} {input}: {v:?}");
        }
        let v = fx.eval(Plan, "read", ReadOnly, json!({"path": unc}), &[]);
        assert!(matches!(v, Verdict::Deny(_)), "{v:?}");
        // A remembered shell prefix cannot cover a network working directory.
        let ls = vec![rule_for("shell", "ls", &fx.cwd())];
        let v = fx.eval(AskWrites, "shell", Mutating, json!({"command": "ls", "cwd": r"\\127.0.0.1\codado-share"}), &ls);
        assert!(asks(&v), "{v:?}");
    }

    #[test]
    fn desktop_asks_per_app_in_the_ask_modes_and_never_runs_read_only() {
        let fx = Fx::new();
        let cwd = fx.cwd();
        // App names no window on this machine is likely to carry, so `normalize` keeps them.
        let app = |name: &str| json!({"app": name, "actions": [{"action": "click", "at": [10, 10]}]});
        let a = "codadotestappone";
        for mode in [AskWrites, AcceptEdits] {
            let v = fx.eval(mode, "desktop", Mutating, app(a), &[]);
            assert!(matches!(v, Verdict::Ask(_)), "{mode:?}: {v:?}");
        }
        let v = fx.eval(Plan, "desktop", Mutating, app(a), &[]);
        assert!(matches!(v, Verdict::Deny(_)), "{v:?}");
        assert!(matches!(fx.eval(Auto, "desktop", Mutating, app(a), &[]), Verdict::Allow));
        // "Allow always" remembers the app, and only that app: not another, not the whole screen.
        let granted = vec![rule_for("desktop", &format!("app:{a}"), &cwd)];
        assert!(matches!(fx.eval(AskWrites, "desktop", Mutating, app(a), &granted), Verdict::Allow));
        assert!(asks(&fx.eval(AskWrites, "desktop", Mutating, app("codadotestapptwo"), &granted)));
        let screen = json!({"actions": [{"action": "click", "at": [10, 10]}]});
        assert!(asks(&fx.eval(AskWrites, "desktop", Mutating, screen.clone(), &granted)));
        let whole = vec![rule_for("desktop", "screen", &cwd)];
        assert!(matches!(fx.eval(AskWrites, "desktop", Mutating, screen, &whole), Verdict::Allow));
        assert!(asks(&fx.eval(AskWrites, "desktop", Mutating, app(a), &whole)), "a screen grant is not an app grant");
        // Listing the apps (names only) needs no grant, except that read-only mode refuses the tool.
        let list = json!({"actions": [{"action": "apps"}]});
        assert!(matches!(fx.eval(AskWrites, "desktop", Mutating, list.clone(), &[]), Verdict::Allow));
        assert!(matches!(fx.eval(Plan, "desktop", Mutating, list, &[]), Verdict::Deny(_)));
    }

    #[test]
    fn desktop_whole_screen_off_refuses_calls_without_an_app_in_every_mode() {
        let fx = Fx::new();
        let cwd = fx.cwd();
        let ctx = test_ctx(&cwd);
        ctx.policy.desktop.set(codado_core::config::DesktopConfig { enabled: true, whole_screen: false, ..Default::default() });
        let tool = fx.tools.get("desktop").unwrap();
        let eval = |mode: PermissionMode, input: Value| {
            let input = tool.normalize(input).unwrap();
            let info = tool.permission(&input, &ctx);
            let targets = tool.target_paths(&input, &ctx);
            let settings = PermissionsConfig::default();
            evaluate(&Check {
                mode,
                tool: "desktop",
                kind: Mutating,
                input: &input,
                pattern: info.pattern.as_deref(),
                cwd: &cwd,
                rules: &[],
                targets: targets.as_deref(),
                network: None,
                policy: &ctx.policy,
                settings: &settings,
            })
        };
        let screen = json!({"actions": [{"action": "click", "at": [10, 10]}]});
        for mode in [AskWrites, AcceptEdits, Auto] {
            for input in [screen.clone(), json!({})] {
                let v = eval(mode, input);
                assert!(matches!(&v, Verdict::Deny(m) if m.contains("whole-screen control is off in Settings › Desktop control")), "{mode:?}: {v:?}");
            }
        }
        // Read-only mode refuses the tool as before; listing the apps and naming one are not
        // affected.
        assert!(matches!(eval(Plan, screen.clone()), Verdict::Deny(m) if m.contains("read-only")));
        assert!(matches!(eval(Auto, json!({"actions": [{"action": "apps"}]})), Verdict::Allow));
        assert!(matches!(eval(AskWrites, json!({"actions": [{"action": "apps"}]})), Verdict::Allow));
        let app = json!({"app": "codadotestappone", "actions": [{"action": "click", "at": [10, 10]}]});
        assert!(matches!(eval(Auto, app.clone()), Verdict::Allow));
        assert!(asks(&eval(AskWrites, app)));
        // On (the default): the whole screen asks as before.
        ctx.policy.desktop.set(codado_core::config::DesktopConfig { enabled: true, ..Default::default() });
        assert!(asks(&eval(AskWrites, screen.clone())));
        assert!(matches!(eval(Auto, screen), Verdict::Allow));
    }

    #[test]
    fn path_helpers() {
        let base = if cfg!(windows) { PathBuf::from(r"C:\work\proj") } else { PathBuf::from("/work/proj") };
        assert!(is_within(&resolve_path_as(&base, "src/x.rs", false), &base));
        assert!(!is_within(&resolve_path_as(&base, "../proj2/x.rs", false), &base));
        assert_eq!(resolve_path_as(&base, "a/./b/../c.txt", false), base.join("a").join("c.txt"));
        if cfg!(windows) {
            assert!(is_within(Path::new(r"c:\WORK\Proj\src"), Path::new(r"C:\work\proj")));
            let spaced = resolve_path_as(Path::new(r"C:\Program Files\My App"), r"sub dir\f.txt", false);
            assert_eq!(spaced, PathBuf::from(r"C:\Program Files\My App\sub dir\f.txt"));
        }
    }
}
