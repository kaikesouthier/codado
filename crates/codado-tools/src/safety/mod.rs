//! Safety limits (hard limits): the classifier that finds hazardous actions in a tool call, and
//! the decision that turns its hits into refuse / ask / note / allow. Pure functions: the daemon,
//! the remote (SSH) shell, MCP and the language-server installer all call them. See
//! `docs/security/HARD_LIMITS_PLAN.md`.
//!
//! * [`assess_command`]: a shell command, parsed in its dialect ([`parse`]) and judged per
//!   program, wrapper, nested interpreter and pipeline ([`command`]).
//! * [`assess_write`] / [`assess_read`]: file-tool targets ([`paths`]).
//! * [`assess_url`]: URLs that carry secrets ([`url`]).
//! * [`KnownHosts`]: the SSH hosts the user already uses, which project files may be copied to
//!   ([`ssh_hosts`]).
//! * [`decide`]: hits + the user's `[safety]` settings + the mode → what happens.
//!
//! Best effort: what a command does at run time beyond its text is not seen. What the parser cannot
//! resolve is pushed toward ask or refuse, never toward allow.

mod command;
pub mod parse;
pub mod paths;
pub mod ssh_hosts;
pub mod url;

pub use parse::Dialect;
pub use ssh_hosts::KnownHosts;

use codado_core::config::ShellConfig;
use codado_core::safety::{SafetyAction, SafetyCategory, SafetyConfig, SafetyFixed, SafetyHit, SafetyOutcome, SafetyReport};
use codado_core::PermissionMode;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// What the classifier knows about where a call runs.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// The working directory (relative paths are joined to it; "the workspace").
    pub cwd: String,
    /// The home directory (`~`, `$HOME`, `$env:USERPROFILE`).
    pub home: Option<String>,
    /// Paths are Windows paths (drive letters, `\`).
    pub windows: bool,
    /// The command runs on another machine (native SSH): codado's own places do not apply there.
    pub remote: bool,
    /// The dialect shell commands are parsed in.
    pub dialect: Dialect,
    /// Location variables of the target (`APPDATA`, `LOCALAPPDATA`, `XDG_CONFIG_HOME`…), by
    /// upper-case name: paths built from them are judged like literal ones.
    pub env: HashMap<String, String>,
    /// codado's own directories (data, configuration, the extra env file), literal and resolved.
    pub codado: Vec<String>,
    /// Files of codado's that are never read by the agent (`daemon.json`, the `.env` files).
    pub codado_refused: Vec<String>,
    /// The directory of codado's own executable.
    pub codado_exe_dir: Option<String>,
    /// Saved shell output (inside codado's data, but reading it is fine).
    pub saved_outputs: Option<String>,
    /// Secret values (provider and search keys) that must never leave in a URL.
    pub secrets: Vec<String>,
    /// Files earlier shell commands of the session downloaded.
    pub downloads: Vec<String>,
    /// The session's project folder, when `cwd` is another directory (a shell call's `workdir`):
    /// the workspace project files are copied from, for [`Self::known_ssh_hosts`]. `None`: `cwd`.
    pub workspace: Option<String>,
    /// The SSH hosts the user already uses (`~/.ssh/known_hosts` and `config`, read when the
    /// daemon started): workspace files may be copied to them over SSH without an `upload_file`
    /// hit. Ignored for a remote machine.
    pub known_ssh_hosts: Arc<KnownHosts>,
    pub(crate) cwd_norm: String,
    pub(crate) home_norm: Option<String>,
    pub(crate) workspace_norm: String,
}

impl Context {
    /// This machine, `cwd` as the working directory, commands in `dialect`.
    pub fn local(cwd: &Path, dialect: Dialect) -> Self {
        let mut env = HashMap::new();
        for name in parse::LOCATION_VARS {
            if let Some(v) = std::env::var_os(name).filter(|v| !v.is_empty()) {
                env.insert((*name).to_owned(), v.to_string_lossy().into_owned());
            }
        }
        Self {
            cwd: cwd.to_string_lossy().into_owned(),
            home: crate::access::home_dir().map(|h| h.to_string_lossy().into_owned()),
            windows: cfg!(windows),
            dialect,
            env,
            ..Self::default()
        }
    }

    /// A remote POSIX machine (native SSH): `cwd` and `home` are its paths.
    pub fn remote(cwd: &str, home: Option<&str>) -> Self {
        Self { cwd: cwd.to_owned(), home: home.map(str::to_owned), remote: true, dialect: Dialect::Posix, ..Self::default() }.finish()
    }

    /// Normalizes the paths given (call after setting the fields).
    pub fn finish(mut self) -> Self {
        let base = Self { cwd: self.cwd.clone(), home: self.home.clone(), windows: self.windows, ..Self::default() };
        let n = |p: &str| paths::norm(p, &base);
        self.cwd_norm = n(&self.cwd);
        self.home_norm = self.home.as_deref().map(n);
        self.workspace_norm = self.workspace.as_deref().map(n).unwrap_or_else(|| self.cwd_norm.clone());
        let mut codado: Vec<String> = self.codado.iter().map(|p| n(p)).filter(|p| p.len() > 3).collect();
        codado.dedup();
        self.codado = codado;
        self.codado_refused = self.codado_refused.iter().map(|p| n(p)).collect();
        self.codado_exe_dir = self.codado_exe_dir.as_deref().map(n);
        self.saved_outputs = self.saved_outputs.as_deref().map(n);
        // A directory download (a cloned repository) keeps its trailing `/`.
        self.downloads = self.downloads.iter().map(|p| if p.ends_with('/') { format!("{}/", n(p).trim_end_matches('/')) } else { n(p) }).collect();
        self
    }

    #[cfg(test)]
    pub(crate) fn for_tests(windows: bool) -> Self {
        Self { windows, dialect: if windows { Dialect::PowerShell } else { Dialect::Posix }, ..Self::default() }
    }
}

/// The dialect the configured shell speaks (PowerShell on Windows and POSIX elsewhere when it
/// cannot be resolved).
pub fn shell_dialect(cfg: &ShellConfig) -> Dialect {
    use crate::shell::ShellKind;
    match crate::shell::resolve_shell(cfg).map(|s| s.kind) {
        Ok(ShellKind::Bash | ShellKind::Sh) => Dialect::Posix,
        Ok(ShellKind::WindowsPowerShell | ShellKind::Pwsh) => Dialect::PowerShell,
        Ok(ShellKind::Cmd) => Dialect::Cmd,
        Err(_) if cfg!(windows) => Dialect::PowerShell,
        Err(_) => Dialect::Posix,
    }
}

/// What a shell command does that the limits care about.
#[derive(Clone, Debug, Default)]
pub struct Assessment {
    pub hits: Vec<SafetyHit>,
    /// Files the command downloads (normalized), for the session to remember: running one later
    /// is a `download_run` hit. A directory (a cloned repository) ends in `/`: everything below it.
    pub downloads: Vec<String>,
    /// The command brings content from outside into the conversation (the network, other people's
    /// text): the rest of the turn counts as having used untrusted content.
    pub untrusted: bool,
}

/// Commands longer than this are not read: they are a `hidden` hit (asked; in `auto` noted unless
/// `auto_waits`).
pub const MAX_COMMAND_BYTES: usize = 128 * 1024;

/// Judges a shell command.
pub fn assess_command(command: &str, ctx: &Context) -> Assessment {
    if command.len() > MAX_COMMAND_BYTES {
        let hit = SafetyHit::new(SafetyCategory::Hidden, "too_long", format!("is too long to check ({} KiB; the limit is {} KiB)", command.len() / 1024, MAX_COMMAND_BYTES / 1024));
        return Assessment { hits: vec![hit], downloads: Vec::new(), untrusted: false };
    }
    let mut a = command::assess(command, ctx);
    dedupe(&mut a.hits);
    a
}

/// Judges a write to `path` (as the call gave it, and resolved), with the text written when
/// known (a whole file, or what an edit puts in).
pub fn assess_write(path: &str, resolved: Option<&Path>, content: Option<&str>, ctx: &Context) -> Vec<SafetyHit> {
    let mut hits = paths::write_hits(&paths::norm(path, ctx), path, content, ctx);
    if let Some(r) = resolved {
        let r = r.to_string_lossy();
        hits.extend(paths::write_hits(&paths::norm(&r, ctx), path, content, ctx));
    }
    dedupe(&mut hits);
    hits
}

/// The text an `edit` of `path` leaves in the file, worked out the way the edit tool works it out:
/// the rules that judge what a file holds (git settings, a VS Code task, a build file) judge the
/// file an edit makes, not only the snippet it puts in, so a change split over several edits is
/// still seen. `None` when the file cannot be read here (too large, binary, on a network share):
/// the snippet alone is judged then.
pub fn edited_content(path: &Path, old: &str, new: &str, replace_all: bool) -> Option<String> {
    match crate::write::preview_existing(path) {
        crate::write::Preview::Text(text) => Some(match crate::edit::plan_edit(&text, old, new, replace_all) {
            Ok(plan) => plan.new_text,
            // The edit will not apply as given: judge all the call could leave.
            Err(_) => format!("{text}\n{new}"),
        }),
        crate::write::Preview::Missing => Some(new.to_owned()),
        crate::write::Preview::Unavailable(_) => None,
    }
}

/// Judges a read of `path` (as the call gave it, and resolved).
pub fn assess_read(path: &str, resolved: Option<&Path>, ctx: &Context) -> Vec<SafetyHit> {
    let mut hits = paths::read_hits(&paths::norm(path, ctx), path, ctx);
    if let Some(r) = resolved {
        let r = r.to_string_lossy();
        hits.extend(paths::read_hits(&paths::norm(&r, ctx), path, ctx));
    }
    dedupe(&mut hits);
    hits
}

/// Judges a URL a tool sends a request to (`webfetch`, a browser navigation).
pub fn assess_url(target: &str, ctx: &Context) -> Vec<SafetyHit> {
    match url::secret_in(target, &ctx.secrets) {
        Some(what) => {
            let host = url::host_of(target);
            let shown = host.clone().unwrap_or_else(|| "a server".to_owned());
            vec![SafetyHit::new(SafetyCategory::Credentials, "secret_in_url", format!("sends {what} to `{shown}` in a URL")).host(host)]
        }
        None => Vec::new(),
    }
}

/// Something codado itself is about to install for the user (a language server…).
#[derive(Clone, Debug)]
pub struct InstallRequest {
    /// What is installed ("rust-analyzer").
    pub what: String,
    /// Where it comes from.
    pub source_url: Option<String>,
    /// Installed outside the project (a user-wide or system location).
    pub global: bool,
}

/// The `install` hit for an install codado is about to make on the user's behalf.
pub fn assess_install(req: &InstallRequest) -> SafetyHit {
    let host = req.source_url.as_deref().and_then(url::host_of);
    let from = host.as_deref().map(|h| format!(" from `{h}`")).unwrap_or_default();
    let where_ = if req.global { " outside the project" } else { "" };
    SafetyHit::new(SafetyCategory::Install, "install_tool", format!("installs `{}`{from}{where_}", req.what)).host(host)
}

fn dedupe(hits: &mut Vec<SafetyHit>) {
    let mut seen = std::collections::HashSet::new();
    hits.retain(|h| seen.insert((h.category, h.rule.clone(), h.command.clone(), h.path.clone(), h.host.clone())));
}

/// What happens to a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    /// Nothing flagged (or every hit is off or excepted).
    Allow,
    /// It runs (subject to the ordinary decision); the user is told.
    Note,
    /// Ask the user, allow once only.
    AskOnce,
    /// Refused.
    Refuse,
}

#[derive(Clone, Debug)]
pub struct Decision {
    pub verdict: Verdict,
    /// The hits behind the verdict (none for `Allow`).
    pub report: Option<SafetyReport>,
}

impl Decision {
    pub fn allow() -> Self {
        Self { verdict: Verdict::Allow, report: None }
    }
}

/// Where a call is decided.
#[derive(Clone, Copy, Debug)]
pub struct Situation {
    pub mode: PermissionMode,
    /// The turn has used untrusted content (phase 2).
    pub tightened: bool,
    /// The call runs on another machine (one step stricter).
    pub remote: bool,
}

/// Turns `hits` into a verdict under the user's settings. The strictest hit wins; the report
/// carries the hits at that level.
pub fn decide(hits: &[SafetyHit], cfg: &SafetyConfig, at: Situation) -> Decision {
    let mut best = Verdict::Allow;
    let mut chosen: Vec<SafetyHit> = Vec::new();
    let mut tightened = false;
    for hit in hits {
        let (verdict, raised) = hit_verdict(hit, cfg, at);
        if verdict == Verdict::Allow {
            continue;
        }
        if verdict > best {
            best = verdict;
            chosen.clear();
            tightened = false;
        }
        if verdict == best {
            chosen.push(hit.clone());
            tightened |= raised;
        }
    }
    let outcome = match best {
        Verdict::Allow => return Decision::allow(),
        Verdict::Note => SafetyOutcome::Noted,
        Verdict::AskOnce => SafetyOutcome::Asked,
        Verdict::Refuse => SafetyOutcome::Refused,
    };
    Decision { verdict: best, report: Some(SafetyReport { outcome, hits: chosen, tightened }) }
}

/// One hit's verdict, and whether the untrusted-content tightening raised it.
fn hit_verdict(hit: &SafetyHit, cfg: &SafetyConfig, at: Situation) -> (Verdict, bool) {
    let always_asks = match hit.fixed {
        Some(SafetyFixed::Refuse) => return (Verdict::Refuse, false),
        Some(SafetyFixed::AskAlways) => true,
        None => hit.category == SafetyCategory::Codado,
    };
    if always_asks {
        // codado itself: no category setting or exception changes it, and in `auto` it follows
        // `auto_waits` like every other ask (refused, so an unattended session never waits).
        let verdict = if at.mode == PermissionMode::Auto && !cfg.auto_waits { Verdict::Refuse } else { Verdict::AskOnce };
        return (verdict, false);
    }
    if cfg.allow.iter().any(|a| a.covers(hit)) {
        return (Verdict::Allow, false);
    }
    // Whether an ask can be put to a person at all. `auto` is the unattended mode: unless the
    // user asked to be waited for (`auto_waits`), a hit that would ask runs and is noted instead,
    // the way `note` is, so an `auto` session is never stopped by the limits. `refuse` still
    // refuses in every mode.
    let can_ask = at.mode != PermissionMode::Auto || cfg.auto_waits;
    let mut action = cfg.action(hit.category);
    let mut raised = false;
    if at.tightened && cfg.tighten_after_untrusted && action < SafetyAction::Ask {
        action = SafetyAction::Ask;
        raised = true;
    }
    if at.remote && can_ask {
        // One step stricter where someone can answer (a remote machine is not this one).
        action = match action {
            SafetyAction::Ask => SafetyAction::Refuse,
            SafetyAction::Note => SafetyAction::Ask,
            other => other,
        };
    }
    let verdict = match action {
        SafetyAction::Off => Verdict::Allow,
        SafetyAction::Note => Verdict::Note,
        SafetyAction::Ask if !can_ask => Verdict::Note,
        SafetyAction::Ask => Verdict::AskOnce,
        SafetyAction::Refuse => Verdict::Refuse,
    };
    (verdict, raised)
}

fn describe(report: &SafetyReport, subject: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for h in &report.hits {
        let line = format!("{subject} {} ({})", h.summary, h.category.label());
        if !parts.contains(&line) {
            parts.push(line);
        }
    }
    let first = parts.first().cloned().unwrap_or_default();
    let mut s = first;
    for p in parts.iter().skip(1) {
        s.push_str("; ");
        s.push_str(p.trim_start_matches(subject).trim_start());
    }
    s
}

/// "this command" for a shell call, "this call" for the other tools.
pub fn subject(tool: &str) -> &'static str {
    if tool == "shell" { "this command" } else { "this call" }
}

/// What the model is told when a call is refused.
pub fn refusal_text(report: &SafetyReport, subject: &str) -> String {
    let what = describe(report, subject);
    let codado_only = report.hits.iter().all(|h| h.category == SafetyCategory::Codado);
    let tightened = if report.tightened { " The limits are stricter for the rest of this turn because it used content from outside (web pages, search results, downloads, git history, agents' reports, other tools or files outside the workspace)." } else { "" };
    if codado_only {
        format!(
            "Refused by codado's safety limits: {what}. The agent never changes or reads codado's own settings, keys or data; only the user does that. Do not retry it or work around it. Carry on with the rest of the task without it, or tell the user what you needed and why."
        )
    } else {
        format!(
            "Refused by codado's safety limits: {what}.{tightened} Only the user can allow this, in Settings › Safety; you cannot change that setting. Do not retry it, and do not try other spellings, scripts or encodings of the same step: the user set these limits, and working around them goes against their wishes. Carry on with the rest of the task without it, or tell the user what you needed and why."
        )
    }
}

/// The detail line on top of a permission request a hit raised.
pub fn ask_text(report: &SafetyReport, subject: &str) -> String {
    format!("Safety limit: {}.", describe(report, subject))
}

/// The line added to a noted call's result.
pub fn note_text(report: &SafetyReport, subject: &str) -> String {
    let deps: Vec<&str> = report.hits.iter().filter(|h| h.category == SafetyCategory::NewDependency).map(|h| h.summary.as_str()).collect();
    if deps.len() == report.hits.len() {
        format!("Note (safety limits): {subject} {}; check that the names are the ones you meant.", deps.join("; "))
    } else {
        format!("Note (safety limits): {}. The user has been told.", describe(report, subject))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::safety::SafetyAllow;

    fn h(cat: SafetyCategory) -> SafetyHit {
        SafetyHit::new(cat, "r", "does a thing").command("x y")
    }

    fn at(mode: PermissionMode) -> Situation {
        Situation { mode, tightened: false, remote: false }
    }

    #[test]
    fn decision_table() {
        let cfg = SafetyConfig::default();
        use PermissionMode::*;
        use SafetyCategory::*;
        assert_eq!(decide(&[], &cfg, at(Auto)).verdict, Verdict::Allow);
        // Auto is the unattended mode: a hit that would ask runs and is noted, never stopped.
        let d = decide(&[h(DownloadRun)], &cfg, at(Auto));
        assert_eq!((d.verdict, d.report.unwrap().outcome), (Verdict::Note, SafetyOutcome::Noted));
        assert_eq!(decide(&[h(DownloadRun)], &cfg, at(AskWrites)).verdict, Verdict::AskOnce);
        assert_eq!(decide(&[h(DownloadRun)], &cfg, at(AcceptEdits)).verdict, Verdict::AskOnce);
        assert_eq!(decide(&[h(Credentials)], &cfg, at(ReadOnly)).verdict, Verdict::AskOnce);
        assert_eq!(decide(&[h(NewDependency)], &cfg, at(Auto)).verdict, Verdict::Note);
        // `auto_waits`: Auto asks and waits instead.
        let waits = SafetyConfig { auto_waits: true, ..cfg.clone() };
        assert_eq!(decide(&[h(Install)], &waits, at(Auto)).verdict, Verdict::AskOnce);
        // Refuse stops every mode, Auto included.
        let refuse = SafetyConfig { install: SafetyAction::Refuse, ..cfg.clone() };
        assert_eq!(decide(&[h(Install)], &refuse, at(Auto)).verdict, Verdict::Refuse);
        assert_eq!(decide(&[h(Install)], &refuse, at(AskWrites)).verdict, Verdict::Refuse);
        let off = SafetyConfig { install: SafetyAction::Off, ..cfg.clone() };
        assert_eq!(decide(&[h(Install)], &off, at(Auto)).verdict, Verdict::Allow);
        // Tightened after untrusted content: note and off act as ask. In the ask modes that asks;
        // in Auto it is still only a note (or an ask with `auto_waits`).
        let t = Situation { mode: Auto, tightened: true, remote: false };
        let d = decide(&[h(NewDependency)], &cfg, t);
        assert_eq!((d.verdict, d.report.unwrap().tightened), (Verdict::Note, true));
        assert_eq!(decide(&[h(Install)], &off, t).verdict, Verdict::Note, "off acts as ask: a note in auto");
        let d = decide(&[h(NewDependency)], &waits, t);
        assert_eq!((d.verdict, d.report.unwrap().tightened), (Verdict::AskOnce, true));
        let ta = Situation { mode: AskWrites, tightened: true, remote: false };
        let d = decide(&[h(NewDependency)], &cfg, ta);
        assert_eq!((d.verdict, d.report.unwrap().tightened), (Verdict::AskOnce, true));
        assert_eq!(decide(&[h(Install)], &off, ta).verdict, Verdict::AskOnce);
        let no_tighten = SafetyConfig { tighten_after_untrusted: false, ..cfg.clone() };
        assert_eq!(decide(&[h(NewDependency)], &no_tighten, ta).verdict, Verdict::Note);
        // Remote: one step stricter where an ask is possible (the ask modes); in Auto a note.
        let r = Situation { mode: AskWrites, tightened: false, remote: true };
        assert_eq!(decide(&[h(Install)], &cfg, r).verdict, Verdict::Refuse);
        assert_eq!(decide(&[h(NewDependency)], &cfg, r).verdict, Verdict::AskOnce);
        let r_auto = Situation { mode: Auto, tightened: false, remote: true };
        assert_eq!(decide(&[h(Install)], &cfg, r_auto).verdict, Verdict::Note);
        assert_eq!(decide(&[h(Install)], &refuse, r_auto).verdict, Verdict::Refuse);
        // Fixed hits ignore the settings: codado's own guards still refuse in Auto.
        let fixed = h(Codado).fixed(SafetyFixed::AskAlways);
        assert_eq!(decide(std::slice::from_ref(&fixed), &waits, at(Auto)).verdict, Verdict::AskOnce);
        assert_eq!(decide(std::slice::from_ref(&fixed), &cfg, at(Auto)).verdict, Verdict::Refuse, "refused in auto unless it waits");
        assert_eq!(decide(std::slice::from_ref(&fixed), &cfg, at(AskWrites)).verdict, Verdict::AskOnce);
        let waived = SafetyConfig { allow: vec![SafetyAllow { category: Codado, command: Some("x y".into()), host: None, exact_command: None }], ..off.clone() };
        assert_eq!(decide(std::slice::from_ref(&fixed), &waived, at(AcceptEdits)).verdict, Verdict::AskOnce, "no setting or exception waives it");
        assert_eq!(decide(&[h(Codado).fixed(SafetyFixed::Refuse)], &cfg, at(AskWrites)).verdict, Verdict::Refuse);
        // Exceptions waive one command; the strictest remaining hit wins.
        let ex = SafetyConfig { allow: vec![SafetyAllow { category: Install, command: Some("x y".into()), host: None, exact_command: None }], ..cfg.clone() };
        assert_eq!(decide(&[h(Install)], &ex, at(Auto)).verdict, Verdict::Allow);
        let d = decide(&[h(Install), h(NewDependency), h(Persistence)], &ex, at(AskWrites));
        assert_eq!(d.verdict, Verdict::AskOnce);
        assert_eq!(d.report.unwrap().hits.len(), 1);
        // In Auto the remaining hits are all notes.
        let d = decide(&[h(Install), h(NewDependency), h(Persistence)], &ex, at(Auto));
        assert_eq!(d.verdict, Verdict::Note);
        assert_eq!(d.report.unwrap().hits.len(), 2);
    }

    #[test]
    fn edits_are_judged_by_the_file_they_leave() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        std::fs::create_dir_all(cwd.join(".git")).unwrap();
        std::fs::create_dir_all(cwd.join(".vscode")).unwrap();
        let ctx = Context { cwd: cwd.to_string_lossy().into_owned(), windows: cfg!(windows), ..Context::default() }.finish();
        let rules = |path: &Path, content: Option<&str>| assess_write(&path.to_string_lossy(), None, content, &ctx).into_iter().map(|h| h.rule).collect::<Vec<_>>();
        // A git setting renamed into place by a second edit.
        let config = cwd.join(".git/config");
        std::fs::write(&config, "[core]\n\tfsmonitorX = sh /tmp/x\n").unwrap();
        assert!(rules(&config, Some(" =")).is_empty(), "the snippet alone says nothing");
        let edited = edited_content(&config, "X =", " =", false).unwrap();
        assert_eq!(rules(&config, Some(&edited)), ["git_config"]);
        // A task's `runOn` value moved onto the next line.
        let tasks = cwd.join(".vscode/tasks.json");
        std::fs::write(&tasks, "{\"runOptions\": {\"runOn\": \"default\"}}").unwrap();
        let edited = edited_content(&tasks, "\"default\"", "\n  \"folderOpen\"", false).unwrap();
        assert_eq!(rules(&tasks, Some(&edited)), ["editor_autorun"]);
        // A new file is its snippet.
        assert_eq!(edited_content(&cwd.join("new.txt"), "", "x", false).as_deref(), Some("x"));
    }

    #[test]
    fn long_commands_are_not_read() {
        let ctx = Context { cwd: "/w".into(), ..Context::default() }.finish();
        let long = format!("echo {}", "a".repeat(MAX_COMMAND_BYTES));
        let a = assess_command(&long, &ctx);
        assert_eq!(a.hits.len(), 1);
        assert_eq!((a.hits[0].category, a.hits[0].rule.as_str()), (SafetyCategory::Hidden, "too_long"));
        assert!(assess_command("echo hi", &ctx).hits.is_empty());
    }

    #[test]
    fn messages() {
        let report = SafetyReport { outcome: SafetyOutcome::Refused, hits: vec![h(SafetyCategory::DownloadRun)], tightened: false };
        let text = refusal_text(&report, "this command");
        assert!(text.starts_with("Refused by codado's safety limits: this command does a thing (download and run)."), "{text}");
        assert!(text.contains("Settings › Safety") && text.contains("Do not retry"));
        assert!(text.contains("do not try other spellings") && text.contains("goes against their wishes"), "{text}");
        assert_eq!(ask_text(&report, "this command"), "Safety limit: this command does a thing (download and run).");
        let dep = SafetyReport { outcome: SafetyOutcome::Noted, hits: vec![SafetyHit::new(SafetyCategory::NewDependency, "add_package", "adds new dependencies: `left-pad`")], tightened: false };
        assert_eq!(note_text(&dep, "this command"), "Note (safety limits): this command adds new dependencies: `left-pad`; check that the names are the ones you meant.");
    }
}
