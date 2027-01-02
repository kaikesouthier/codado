//! Safety limits in the daemon: the hits of one call, judged under the user's `[safety]` settings
//! and combined with the ordinary permission verdict (the stricter wins). They hold in every
//! permission mode, `auto` included, and for agents. See `docs/security/HARD_LIMITS_PLAN.md`.
//!
//! The classifier lives in `codado_tools::safety`; this module gives it what only the daemon knows
//! (codado's own places, the secrets, what earlier commands downloaded, whether the turn has used
//! untrusted content) and turns its decision into a [`Verdict`].

use crate::permissions::Verdict;
use codado_core::PermissionMode;
use codado_core::safety::{SafetyCategory, SafetyConfig, SafetyFixed, SafetyHit, SafetyOutcome, SafetyReport};
use codado_tools::ToolCtx;
use codado_tools::safety::{self as cls, Context};
use serde_json::Value;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// How many downloaded files a session remembers.
const MAX_DOWNLOADS: usize = 256;

/// Files the shell commands of one session downloaded (normalized paths, a cloned directory with a
/// trailing `/`), newest last; and whether the session's current (or last) turn has used untrusted
/// content, which the agents it starts inherit. In memory only, best effort.
#[derive(Default)]
pub(crate) struct Downloads(Mutex<VecDeque<String>>, AtomicBool);

impl Downloads {
    /// The session's turn has used untrusted content.
    pub(crate) fn untrusted(&self) -> bool {
        self.1.load(Ordering::Relaxed)
    }

    pub(crate) fn set_untrusted(&self, on: bool) {
        self.1.store(on, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }

    pub(crate) fn record(&self, paths: &[String]) {
        let mut q = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for p in paths {
            q.retain(|x| x != p);
            q.push_back(p.clone());
            while q.len() > MAX_DOWNLOADS {
                q.pop_front();
            }
        }
    }
}

/// What the check needs beyond the call, read on the async side.
#[derive(Clone, Default)]
pub(crate) struct SafetyInput {
    pub cfg: SafetyConfig,
    /// The turn has used untrusted content (phase 2: `note` and `off` act as `ask`).
    pub tightened: bool,
    pub downloads: Vec<String>,
    /// Provider and search keys: they must never leave in a URL.
    pub secrets: Vec<String>,
    /// The SSH hosts the user already uses (`HubInner::known_ssh_hosts`): project files may be
    /// copied to them over SSH without a stop.
    pub known_ssh_hosts: Arc<cls::KnownHosts>,
}

/// The safety side of one call's decision.
#[derive(Clone, Debug, Default)]
pub(crate) struct SafetyCheck {
    pub verdict: Option<cls::Verdict>,
    pub report: Option<SafetyReport>,
    /// Files the call downloads, to remember once it is allowed.
    pub downloads: Vec<String>,
    /// "this command" or "this call", for the messages.
    pub subject: &'static str,
    /// The call brings content from outside into the conversation (a shell command that fetches,
    /// a browser page): the rest of the turn is judged as having used untrusted content.
    pub untrusted: bool,
}

/// The tools built into codado; any other tool's output is untrusted content (phase 2).
const BUILTIN: &[&str] = &[
    "read",
    "write",
    "edit",
    "shell",
    "job_output",
    "job_kill",
    "grep",
    "glob",
    "list",
    "todo",
    "file_outline",
    "find_symbol",
    "git",
    "web_search",
    "webfetch",
    "ask_user",
    "canvas",
    "memory",
    "task",
    "agent_read",
    "agent_send",
    "agent_wait",
    "agent_stop",
    "agent_manage",
    "agent_delete",
    "desktop",
];

/// A call after which the rest of the turn is judged more strictly: it brought text from the
/// web, from a tool codado does not control (MCP), from a file outside the workspace, from other
/// people (git history), from a background job, or from an agent (whose report may carry what it
/// read). `untrusted` is what the call's own check found (a shell command that fetches).
pub(crate) fn brings_untrusted_content(tool: &str, targets: Option<&[PathBuf]>, cwd: &Path, input: &Value, untrusted: bool) -> bool {
    match tool {
        // codado's own text.
        "browser" if input.get("guide").and_then(Value::as_bool) == Some(true) => false,
        "webfetch" | "web_search" | "browser" | "git" | "job_output" | "terminal" | "agent_read" | "agent_wait" => true,
        "shell" => untrusted,
        // An agent's report comes back in the result only when the call waits for it.
        "task" => input.get("wait").and_then(Value::as_bool).unwrap_or(false),
        "read" | "grep" | "file_outline" => targets.is_some_and(|t| t.iter().any(|p| !codado_tools::is_within(p, cwd))),
        t => !BUILTIN.contains(&t),
    }
}

/// An agent's report came into the conversation since the user (or, for an agent, its parent)
/// last wrote: the turn reads it, and it may carry what the agent read. Covers the turn a report
/// wakes and a report steered into a running turn.
pub(crate) fn agent_report_since_user(messages: &[codado_core::Message]) -> bool {
    use codado_core::MessageOrigin;
    for m in messages.iter().rev() {
        if m.discarded || m.role != codado_core::Role::User {
            continue;
        }
        match &m.origin {
            MessageOrigin::Other(o) if o.starts_with(crate::session::SUBAGENT_ORIGIN_PREFIX) => return true,
            MessageOrigin::User | MessageOrigin::Session(_) => return false,
            _ => {}
        }
    }
    false
}

/// The addresses a `browser` call opens (`navigate`, `new_tab`), for the URL rules.
fn browser_urls(input: &Value) -> Vec<String> {
    const NAVIGATE: &[&str] = &["navigate", "goto", "go_to", "open", "visit", "go", "url", "load", "new_tab", "open_tab", "tab_new"];
    let actions: Vec<&Value> = match input.get("actions").or_else(|| input.get("steps")) {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(v @ Value::Object(_)) => vec![v],
        _ => vec![input],
    };
    let mut out = Vec::new();
    for a in actions {
        let name = a.get("action").or_else(|| a.get("type")).and_then(Value::as_str).map(str::to_lowercase);
        if name.as_deref().is_none_or(|n| NAVIGATE.contains(&n)) {
            for key in ["url", "href", "address", "to"] {
                if let Some(u) = a.get(key).and_then(Value::as_str) {
                    out.push(u.to_owned());
                }
            }
        }
    }
    out
}

/// codado's own places, as the classifier takes them.
fn context(ctx: &ToolCtx, cwd: &Path, dialect: cls::Dialect, input: &SafetyInput) -> Context {
    let mut c = places(&ctx.policy, cwd, dialect);
    c.secrets = input.secrets.clone();
    c.downloads = input.downloads.clone();
    // The session's folder stays the workspace when a shell call runs in another `workdir`.
    c.workspace = Some(cwd.to_string_lossy().into_owned());
    c.known_ssh_hosts = input.known_ssh_hosts.clone();
    c.finish()
}

/// The classifier's view of this machine with codado's own places in it (not finished: see
/// `Context::finish`), without anything of a session's.
pub(crate) fn places(policy: &codado_tools::ToolPolicy, cwd: &Path, dialect: cls::Dialect) -> Context {
    let mut c = Context::local(cwd, dialect);
    for p in &policy.protected {
        // Matched by the literal path and by where it really is (a redirected or linked folder:
        // MSIX virtualizes %APPDATA%, so both spellings must count). `canonicalize`, not
        // `codado_tools::real_path`: only the file system's own answer sees that redirection, and
        // these are codado's folders, never a path the model chose.
        c.codado.push(p.to_string_lossy().into_owned());
        if let Ok(real) = std::fs::canonicalize(p) {
            c.codado.push(real.to_string_lossy().into_owned());
        }
        if p.is_file() || p.extension().is_some() {
            c.codado_refused.push(p.to_string_lossy().into_owned());
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        c.codado_exe_dir = Some(dir.to_string_lossy().into_owned());
    }
    c.saved_outputs = policy.saved_outputs.as_ref().map(|p| p.to_string_lossy().into_owned());
    c
}

fn str_arg<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// The hits of one call (normalized input) and what the user's settings make of them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check(
    tool: &str,
    kind: codado_tools::ToolKind,
    mode: PermissionMode,
    input: &Value,
    ctx: &ToolCtx,
    targets: Option<&[PathBuf]>,
    cwd: &Path,
    safety: &SafetyInput,
) -> SafetyCheck {
    let tool = crate::turn::canonical_tool_name(tool);
    // `ask_user` only asks; `desktop` has its own limits (per app, never codado or credential
    // prompts); the agent tools act on codado's own sessions through their own checks.
    if matches!(tool, "ask_user" | "desktop" | "todo" | "agent_read" | "agent_wait" | "agent_stop" | "agent_manage" | "agent_delete") {
        return SafetyCheck::default();
    }
    let dialect = if tool == "shell" { cls::shell_dialect(&ctx.shell) } else { cls::Dialect::default() };
    let mut sctx = context(ctx, cwd, dialect, safety);
    let mut hits = Vec::new();
    let mut downloads = Vec::new();
    let mut untrusted = false;
    let mut subject = "this call";
    match tool {
        "shell" => {
            subject = "this command";
            if let Some(dir) = str_arg(input, "workdir").filter(|w| !w.trim().is_empty()) {
                sctx.cwd = ctx.resolve(dir).to_string_lossy().into_owned();
                sctx = sctx.finish();
            }
            if let Some(command) = str_arg(input, "command") {
                let a = cls::assess_command(command, &sctx);
                hits.extend(a.hits);
                downloads = a.downloads;
                untrusted = a.untrusted;
            }
        }
        "webfetch" => {
            if let Some(url) = str_arg(input, "url") {
                hits.extend(cls::assess_url(url, &sctx));
            }
        }
        "web_search" => {
            if let Some(q) = str_arg(input, "query") {
                hits.extend(cls::assess_url(q, &sctx));
            }
        }
        _ => {
            if tool == "browser" {
                for u in browser_urls(input) {
                    hits.extend(cls::assess_url(&u, &sctx));
                }
            }
            let snippet = str_arg(input, "content").or_else(|| str_arg(input, "new_string"));
            for t in targets.unwrap_or_default() {
                let shown = t.to_string_lossy();
                let real = crate::permissions::real_targets(std::slice::from_ref(t)).into_iter().next();
                if kind == codado_tools::ToolKind::Mutating {
                    // An edit is judged by the file it leaves, so a setting split over several
                    // edits (a key renamed into place, a value moved to another line) is seen.
                    let edited = match (tool, str_arg(input, "new_string")) {
                        ("edit", Some(new)) => cls::edited_content(real.as_deref().unwrap_or(t), str_arg(input, "old_string").unwrap_or(""), new, input.get("replace_all").and_then(Value::as_bool).unwrap_or(false)),
                        _ => None,
                    };
                    let content = edited.as_deref().or(snippet);
                    hits.extend(cls::assess_write(&shown, real.as_deref(), content, &sctx));
                } else {
                    hits.extend(cls::assess_read(&shown, real.as_deref(), &sctx));
                }
            }
        }
    }
    if hits.is_empty() {
        return SafetyCheck { downloads, subject, untrusted, ..SafetyCheck::default() };
    }
    let d = cls::decide(&hits, &safety.cfg, cls::Situation { mode, tightened: safety.tightened, remote: false });
    SafetyCheck { verdict: Some(d.verdict), report: d.report, downloads, subject, untrusted }
}

/// The codado-data guard (`permissions::shell_reaches_codado`, or `mcp_guard::reaches_codado` for an MCP
/// call's arguments) found codado where the classifier did not: in `auto` its ask is judged like
/// the classifier's own codado hits, so it is refused unless `auto_waits` (and the user sees the
/// refusal like any other).
pub(crate) fn add_codado_guard(check: &mut SafetyCheck, mode: PermissionMode, safety: &SafetyInput, tool: &str) {
    let mut hits = check.report.take().map(|r| r.hits).unwrap_or_default();
    if !hits.iter().any(|h| h.category == SafetyCategory::Codado) {
        hits.push(SafetyHit::new(SafetyCategory::Codado, "codado_path", "reaches codado's own settings or data").fixed(SafetyFixed::AskAlways));
    }
    let d = cls::decide(&hits, &safety.cfg, cls::Situation { mode, tightened: safety.tightened, remote: false });
    check.verdict = Some(d.verdict);
    check.report = d.report;
    check.subject = if crate::turn::canonical_tool_name(tool) == "shell" { "this command" } else { "this call" };
}

/// The ordinary verdict and the safety one, combined: the stricter wins (`Deny` > allow-once ask >
/// ask > allow). A `Deny` from the ordinary rules stands as it is.
pub(crate) fn combine(verdict: Verdict, check: &SafetyCheck) -> Verdict {
    let (Some(v), Some(report)) = (check.verdict, check.report.as_ref()) else { return verdict };
    match (verdict, v) {
        (Verdict::Deny(m), _) => Verdict::Deny(m),
        (_, cls::Verdict::Refuse) => Verdict::Deny(cls::refusal_text(report, check.subject)),
        (Verdict::Allow | Verdict::Ask(_), cls::Verdict::AskOnce) => Verdict::AskOnce(Some(cls::ask_text(report, check.subject))),
        (Verdict::AskOnce(note), cls::Verdict::AskOnce) => {
            let ask = cls::ask_text(report, check.subject);
            Verdict::AskOnce(Some(match note {
                Some(n) => format!("{ask}\n\n{n}"),
                None => ask,
            }))
        }
        (v, _) => v,
    }
}

/// The metadata a call's output carries about the limits (`safety: { outcome, hits, tightened }`).
pub(crate) fn metadata(report: &SafetyReport) -> Value {
    serde_json::to_value(report).unwrap_or(Value::Null)
}

/// The line a noted call's result ends with.
pub(crate) fn note_line(check: &SafetyCheck) -> Option<String> {
    let report = check.report.as_ref()?;
    (report.outcome == SafetyOutcome::Noted).then(|| cls::note_text(report, check.subject))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn untrusted_content() {
        let cwd = Path::new(if cfg!(windows) { "C:\\work" } else { "/work" });
        let none = json!({});
        // Web, browser, MCP, git history, job output and agents' words: untrusted.
        for tool in ["webfetch", "web_search", "browser", "git", "job_output", "agent_read", "agent_wait", "mcp__github__get_issue", "some_server_tool"] {
            assert!(brings_untrusted_content(tool, None, cwd, &none, false), "{tool}");
        }
        // A shell command only when its check found it fetches.
        assert!(!brings_untrusted_content("shell", None, cwd, &none, false));
        assert!(brings_untrusted_content("shell", None, cwd, &none, true));
        // `task` only when it waits for the report.
        assert!(!brings_untrusted_content("task", None, cwd, &json!({"prompt": "x"}), false));
        assert!(brings_untrusted_content("task", None, cwd, &json!({"prompt": "x", "wait": true}), false));
        // Files: only outside the workspace.
        let inside = [cwd.join("src/main.rs")];
        let outside = [PathBuf::from(if cfg!(windows) { "C:\\other\\x" } else { "/other/x" })];
        assert!(!brings_untrusted_content("read", Some(&inside), cwd, &none, false));
        assert!(brings_untrusted_content("read", Some(&outside), cwd, &none, false));
        for tool in ["write", "edit", "list", "todo", "ask_user", "agent_send", "agent_stop"] {
            assert!(!brings_untrusted_content(tool, None, cwd, &none, false), "{tool}");
        }
    }

    /// The known SSH hosts reach the classifier, and the session's folder stays the workspace when
    /// a shell call runs in another `workdir`.
    #[test]
    fn known_ssh_hosts_reach_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let ctx = codado_tools::testing::test_ctx(&cwd);
        let mut hosts = cls::KnownHosts::default();
        hosts.add_known_hosts("deploy.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAII8XQRgd5NErng9P+2DXAZUPoAZHc9BaZsjWOd3cRrSt\n");
        let known = SafetyInput { known_ssh_hosts: Arc::new(hosts), ..SafetyInput::default() };
        let run = |input: &SafetyInput, call: Value| check("shell", codado_tools::ToolKind::Mutating, PermissionMode::Auto, &call, &ctx, None, &cwd, input);
        let call = json!({"command": "scp tools/deploy.sh deploy.example.com:/srv/"});
        let passed = run(&known, call.clone());
        assert!(passed.verdict.is_none() && passed.report.is_none(), "{:?}", passed.report);
        // In `auto` a hit whose category is `ask` runs with a note (not stopped as it used to be).
        let unknown = run(&SafetyInput::default(), call);
        assert_eq!(unknown.verdict, Some(cls::Verdict::Note), "no known hosts: noted in Auto");
        assert!(unknown.report.is_some());
        // A secret, and a file of another `workdir`, are flagged too (and noted in auto).
        let secret = run(&known, json!({"command": "scp .env deploy.example.com:/srv/"}));
        assert_eq!(secret.verdict, Some(cls::Verdict::Note));
        assert!(secret.report.is_some());
        let other = dir.path().join("other");
        let away = run(&known, json!({"command": "scp notes.txt deploy.example.com:/srv/", "workdir": other.to_string_lossy()}));
        assert_eq!(away.verdict, Some(cls::Verdict::Note));
        let summary = &away.report.unwrap().hits[0].summary;
        assert!(summary.contains("outside the workspace"), "{summary}");
    }

    #[test]
    fn browser_addresses() {
        assert_eq!(browser_urls(&json!({"actions": [{"action": "navigate", "url": "https://a.example/"}, {"action": "click", "ref": "e1"}, {"action": "network", "url": "api"}, {"action": "new_tab", "url": "b.example"}]})), ["https://a.example/", "b.example"]);
        assert_eq!(browser_urls(&json!({"url": "https://c.example/"})), ["https://c.example/"]);
        assert_eq!(browser_urls(&json!({"actions": {"action": "goto", "href": "https://d.example/"}})), ["https://d.example/"]);
    }

    #[test]
    fn agent_reports_are_seen() {
        use codado_core::{Message, MessageOrigin, Role};
        let msg = |seq: u64, origin: MessageOrigin| Message {
            id: format!("m{seq}").into(),
            session_id: "ses_x".into(),
            seq,
            role: Role::User,
            origin,
            created_at: 0,
            model: None,
            parts: Vec::new(),
            usage: None,
            finish: None,
            error: None,
            finished_at: None,
            discarded: false,
            removed_at: None,
            client_msg_id: None,
        };
        let report = || msg(2, MessageOrigin::Other(format!("{}agent-1", crate::session::SUBAGENT_ORIGIN_PREFIX)));
        // A report after the user's message: the wake turn (or the running one) reads it.
        assert!(agent_report_since_user(&[msg(1, MessageOrigin::User), report()]));
        assert!(agent_report_since_user(&[msg(1, MessageOrigin::User), report(), msg(3, MessageOrigin::System)]));
        // The user wrote again since: a new start.
        assert!(!agent_report_since_user(&[report(), msg(3, MessageOrigin::User)]));
        assert!(!agent_report_since_user(&[msg(1, MessageOrigin::Session("ses_parent".into()))]));
    }
}
