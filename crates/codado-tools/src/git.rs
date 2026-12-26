//! `git` tool: read-only repository inspection (status, diff, log, branch) without the shell.
//!
//! Every call goes through the hardened invocation of [`crate::gitcmd`]: an empty environment (no
//! provider keys), no system configuration, no repository locks (`--no-optional-locks`, so
//! `status` never rewrites the index), and every setting that could run a program overridden.
//! `status` and `diff` read the working tree, which can run content filters named by the
//! repository's own configuration; they run only in folders listed under `[git] trusted_dirs`
//! (`ToolPolicy::git`). Elsewhere the tool refuses them with a message that names the
//! alternatives: `log` and `branch` (which never read the working tree), the shell tool (which the
//! user approves), or trusting the folder. Even in a trusted folder they only run on a repository
//! found inside that folder ([`crate::gitcmd::confine`]).
//!
//! `status` and `diff` show the session folder (or the named path), never the rest of a larger
//! repository, and leave out changed files whose names suggest secrets or that lie in protected
//! locations (the rule the walking tools follow, [`crate::ToolPolicy::read_sensitivity`]), with a
//! note saying how many. Output is capped while it is read and again to `tool_output_chars`.

use crate::access::network_path_error;
use crate::args::{normalize_args, parse_args};
use crate::fsutil::display_relative;
use crate::text::{head_chars, truncate_middle};
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind, ToolPolicy};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

pub struct GitTool;

#[derive(Deserialize)]
struct GitArgs {
    #[serde(default = "default_action")]
    action: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    max_entries: Option<i64>,
}

fn default_action() -> String {
    "status".to_owned()
}

const ALIASES: &[(&str, &str)] = &[
    ("cmd", "action"),
    ("command", "action"),
    ("subcommand", "action"),
    ("target", "path"),
    ("file", "path"),
    ("limit", "max_entries"),
];

const TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_ENTRIES: usize = 20;
const MAX_ENTRIES: usize = 100;
/// stderr kept for the error message.
const MAX_STDERR_BYTES: usize = 16 * 1024;
/// The list of changed files read to find the ones to leave out.
const MAX_LISTING_BYTES: usize = 8 * 1024 * 1024;
/// Command-line room for the pathspecs that leave files out (Windows allows 32K characters).
const MAX_EXCLUDE_CHARS: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Status,
    Diff,
    Log,
    Branch,
}

impl Action {
    fn parse(raw: &str) -> Result<Action, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "status" | "st" => Ok(Action::Status),
            "diff" => Ok(Action::Diff),
            "log" | "history" => Ok(Action::Log),
            "branch" | "branches" => Ok(Action::Branch),
            other => Err(format!(
                "Error: unsupported git action `{other}`. Supported: status, diff, log, branch. For anything else use \
                 the shell tool."
            )),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Action::Status => "status",
            Action::Diff => "diff",
            Action::Log => "log",
            Action::Branch => "branch",
        }
    }

    /// Whether the action reads the working tree (and so may run content filters).
    fn reads_worktree(self) -> bool {
        matches!(self, Action::Status | Action::Diff)
    }
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["status", "diff", "log", "branch"],
                "description": "status: changed files; diff: working tree changes against HEAD; log: recent commits; branch: local and remote branches"
            },
            "path": {
                "type": "string",
                "description": "Optional file or directory to limit status, diff or log to"
            },
            "max_entries": {
                "type": "integer",
                "minimum": 1,
                "maximum": 100,
                "description": "Commits (log) or branches (branch) to return (default 20)"
            }
        },
        "additionalProperties": false
    })
}

fn parsed(input: &Value) -> Option<GitArgs> {
    parse_args::<GitArgs>("git", input.clone(), &schema(), ALIASES).ok()
}

/// The file or directory the call names (resolved like `run` does), if any.
fn path_target(args: &GitArgs, ctx: &ToolCtx) -> Option<PathBuf> {
    args.path.as_deref().map(str::trim).filter(|p| !p.is_empty()).map(|p| ctx.resolve(p))
}

#[async_trait]
impl Tool for GitTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "git".to_owned(),
            description: "Inspect the repository in the working directory without the shell: status (changed \
                files), diff (working tree changes against HEAD), log (recent commits) and branch (branch list). \
                Read-only. Outside auto mode, status and diff only run in folders the user trusts ([git] trusted_dirs), because \
                reading the working tree can run programs named by the repository's configuration; elsewhere \
                use log and branch, or the shell. Long output is truncated: narrow it with path."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let args = parsed(input)?;
        let action = Action::parse(&args.action).map_or("?", Action::name);
        Some(match args.path.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => format!("git {action} {p}"),
            None => format!("git {action}"),
        })
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let Some(args) = parsed(input) else { return crate::write::unreadable("git", input) };
        let action = Action::parse(&args.action).map_or("?", Action::name);
        let mut detail = format!("git {action} in {}", ctx.cwd.display());
        if let Some(p) = path_target(&args, ctx) {
            detail.push_str(&format!(" (limited to {})", p.display()));
        }
        PermissionInfo { title: format!("git {action}"), detail, pattern: None }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<GitArgs>("git", input, &schema(), ALIASES)
    }

    /// The repository it reads (the working directory) and the path it is limited to.
    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        let args = parsed(input)?;
        let mut out = vec![ctx.cwd.clone()];
        out.extend(path_target(&args, ctx));
        Some(out)
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: GitArgs = match parse_args("git", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let action = match Action::parse(&args.action) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let max_entries = args.max_entries.map_or(DEFAULT_ENTRIES, |n| (n.max(1) as usize).min(MAX_ENTRIES));
        if crate::is_network_path(&ctx.cwd) {
            return ToolOutput::error(network_path_error(&ctx.cwd));
        }
        let path = path_target(&args, &ctx);
        if let Some(p) = &path
            && crate::is_network_path(p)
        {
            return ToolOutput::error(network_path_error(p));
        }
        let cwd = ctx.cwd.clone();
        let git_config = ctx.policy.git.get();
        let auto = ctx.mode == codado_core::PermissionMode::Auto;
        let root = move || {
            crate::gitcmd::trusted_root(&cwd, &git_config).or_else(|| auto.then(|| crate::gitcmd::auto_root(&cwd)).flatten())
        };
        let trusted_root = match tokio::task::spawn_blocking(root).await {
            Ok(t) => t,
            Err(e) => return ToolOutput::error(format!("Error: git trust check failed: {e}")),
        };
        let trusted = trusted_root.is_some();
        if action.reads_worktree() && !trusted {
            return ToolOutput::error(untrusted_message(action, &ctx.cwd)).with_metadata(json!({
                "action": action.name(),
                "trusted": false,
            }));
        }
        // A pathspec relative to the repository directory when it lies inside it, else absolute.
        let pathspec = path.as_ref().map(|p| match p.strip_prefix(&ctx.cwd) {
            Ok(_) => display_relative(p, &ctx.cwd),
            Err(_) => p.display().to_string(),
        });
        let cap_chars = ctx.limits.tool_output_chars.max(1000);
        let runner = Runner {
            dir: ctx.cwd.clone(),
            cap_bytes: cap_chars.saturating_mul(4),
            cancel: ctx.cancel.clone(),
            confine_to: if action.reads_worktree() { trusted_root } else { None },
        };
        let mut skipped = 0;
        let result = match action {
            Action::Status | Action::Diff => {
                // A file named explicitly was judged by the permission layer: it is shown.
                let named_file = match &path {
                    Some(p) => tokio::fs::metadata(p).await.is_ok_and(|m| m.is_file()),
                    None => false,
                };
                let scope = match scope(&runner, pathspec.as_deref(), named_file, action, &ctx.policy).await {
                    Ok(s) => s,
                    Err(e) => return ToolOutput::error(e),
                };
                skipped = scope.skipped;
                if action == Action::Status { status(&runner, &scope).await } else { diff(&runner, &scope).await }
            }
            Action::Log => log(&runner, pathspec.as_deref(), max_entries).await,
            Action::Branch => branch(&runner, max_entries).await,
        };
        let (text, cut_while_reading) = match result {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(e),
        };
        let (content, truncated) = if cut_while_reading {
            let note = "\n[... output stopped here: it is too long; narrow it with path ...]";
            let head = head_chars(&text, cap_chars.saturating_sub(note.len()));
            (format!("{}{note}", head.trim_end()), true)
        } else {
            truncate_middle(&text, cap_chars, "narrow it with path")
        };
        let mut content = content;
        if skipped > 0 {
            content.push_str(&format!(
                "\n[{skipped} secret-named or protected file(s) skipped; name one with path to see it (you will be asked \
                 first)]"
            ));
        }
        let mut out = ToolOutput::ok(content).with_metadata(json!({
            "action": action.name(),
            "path": pathspec,
            "trusted": trusted,
            "skipped": skipped,
        }));
        out.truncated = truncated;
        out
    }
}

fn untrusted_message(action: Action, cwd: &Path) -> String {
    format!(
        "Error: `git {}` was not run: {} is not a trusted folder. status and diff read the working tree, which \
         can run programs named by the repository's own configuration (content filters), so the git tool runs \
         them only in folders listed under [git] trusted_dirs in codado's config.toml. Use `log` or `branch` \
         here, run the git command with the shell tool (the user is asked first), or ask the user to add this \
         folder to [git] trusted_dirs. Do not retry this call unchanged.",
        action.name(),
        cwd.display()
    )
}

/// One git run's settings: where, how much stdout to keep, the cancellation token, and for the
/// commands that read the working tree, the trusted folder the repository must lie in.
struct Runner {
    dir: PathBuf,
    cap_bytes: usize,
    cancel: CancellationToken,
    confine_to: Option<PathBuf>,
}

struct GitRun {
    success: bool,
    stdout: String,
    stderr: String,
    /// stdout went past the cap and the process was stopped.
    cut: bool,
}

impl Runner {
    /// Runs `git <global> <args>` with the hardened command and the caps. Pathspecs come from
    /// [`literal`] and [`Scope`] (the model's path is matched literally, never as a pattern or
    /// `:(magic)`).
    async fn run(&self, args: &[&str]) -> Result<GitRun, String> {
        self.run_capped(args, self.cap_bytes).await
    }

    /// [`Runner::run`] keeping up to `cap` bytes of stdout.
    async fn run_capped(&self, args: &[&str], cap: usize) -> Result<GitRun, String> {
        let mut cmd = crate::gitcmd::command(&self.dir);
        if let Some(root) = &self.confine_to {
            crate::gitcmd::confine(&mut cmd, root);
        }
        cmd.args(args).stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "Error: git is not installed or not on PATH.".to_owned()
            } else {
                format!("Error: could not start git: {e}")
            }
        })?;
        let mut stdout = child.stdout.take().ok_or("Error: git produced no output pipe.")?;
        let mut stderr = child.stderr.take().ok_or("Error: git produced no error pipe.")?;
        let read_out = async move {
            let mut buf = Vec::new();
            let mut chunk = vec![0u8; 64 * 1024];
            loop {
                match stdout.read(&mut chunk).await {
                    Ok(0) | Err(_) => return (buf, false),
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.len() > cap {
                            buf.truncate(cap);
                            return (buf, true);
                        }
                    }
                }
            }
        };
        let read_err = async move {
            let mut buf = Vec::new();
            let mut chunk = vec![0u8; 8 * 1024];
            loop {
                match stderr.read(&mut chunk).await {
                    Ok(0) | Err(_) => return buf,
                    Ok(n) => {
                        let room = MAX_STDERR_BYTES.saturating_sub(buf.len());
                        buf.extend_from_slice(&chunk[..n.min(room)]);
                    }
                }
            }
        };
        let work = async {
            // stderr is drained alongside, so a chatty git never blocks on it.
            let err_task = tokio::spawn(read_err);
            let (out, cut) = read_out.await;
            if cut {
                // Stop git now: it would block on the full pipe until the timeout.
                let _ = child.start_kill();
            }
            let status = child.wait().await;
            let err = err_task.await.unwrap_or_default();
            (out, cut, err, status)
        };
        let (out, cut, err, status) = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Err("Error: git was cancelled.".to_owned()),
            _ = tokio::time::sleep(TIMEOUT) => {
                return Err(format!("Error: git did not finish within {} seconds.", TIMEOUT.as_secs()))
            }
            r = work => r,
        };
        let success = cut || status.is_ok_and(|s| s.success());
        Ok(GitRun {
            success,
            stdout: String::from_utf8_lossy(&out).into_owned(),
            stderr: String::from_utf8_lossy(&err).trim().to_owned(),
            cut,
        })
    }

    /// Like [`Runner::run`], with a failed run turned into the message for the model.
    async fn run_ok(&self, args: &[&str]) -> Result<GitRun, String> {
        let r = self.run(args).await?;
        if !r.success {
            return Err(failure(&r));
        }
        Ok(r)
    }

    /// Whether the repository has a commit checked out (`HEAD` resolves).
    async fn has_head(&self) -> Result<bool, String> {
        let r = self.run(&["rev-parse", "--verify", "-q", "HEAD"]).await?;
        if r.success {
            return Ok(true);
        }
        // Not inside a repository at all: report that instead of "no commits".
        let inside = self.run(&["rev-parse", "--is-inside-work-tree"]).await?;
        if !inside.success {
            return Err(failure(&inside));
        }
        Ok(false)
    }
}

fn failure(r: &GitRun) -> String {
    let msg = if !r.stderr.is_empty() {
        r.stderr.as_str()
    } else if !r.stdout.trim().is_empty() {
        r.stdout.trim()
    } else {
        "git failed without a message"
    };
    let msg: String = msg.chars().take(2000).collect();
    format!("git error: {msg}")
}

/// A pathspec that matches `path` literally (never as a pattern or `:(magic)`), relative to the
/// directory git runs in.
fn literal(path: &str) -> String {
    format!(":(literal){path}")
}

fn with_pathspecs<'a>(mut args: Vec<&'a str>, pathspecs: &'a [String]) -> Vec<&'a str> {
    if !pathspecs.is_empty() {
        args.push("--");
        args.extend(pathspecs.iter().map(String::as_str));
    }
    args
}

/// What `status` and `diff` look at: the named path or the session folder, minus the changed files
/// left out (see [`scope`]).
struct Scope {
    pathspecs: Vec<String>,
    skipped: usize,
}

/// The [`Scope`] of a `status` or `diff` run. The repository must lie inside the trusted folder
/// (the ceiling set by [`crate::gitcmd::confine`] already keeps git's search there; this check
/// does not depend on how git compares paths). Changed files that [`ToolPolicy::read_sensitivity`]
/// names (secret-named files, protected locations) are left out with `:(exclude)` pathspecs,
/// unless `named_file`: a file named explicitly was already judged by the permission layer.
async fn scope(r: &Runner, path: Option<&str>, named_file: bool, action: Action, policy: &ToolPolicy) -> Result<Scope, String> {
    let mut pathspecs = vec![literal(path.unwrap_or("."))];
    let top = r.run(&["rev-parse", "--show-toplevel"]).await?;
    if !top.success {
        let mut msg = failure(&top);
        if let Some(root) = &r.confine_to {
            msg.push_str(&format!(
                " (status and diff only use a repository inside the trusted folder {}; use log or branch, or ask \
                 the user to trust the repository's folder)",
                root.display()
            ));
        }
        return Err(msg);
    }
    let top = PathBuf::from(top.stdout.trim_end_matches(['\n', '\r']));
    if let Some(root) = &r.confine_to
        && !crate::is_within(&crate::real_path(&top), root)
    {
        return Err(format!(
            "Error: `git {}` was not run: the repository at {} starts above the trusted folder {}. Use log or \
             branch, or ask the user to add the repository's folder to [git] trusted_dirs.",
            action.name(),
            top.display(),
            root.display()
        ));
    }
    if named_file {
        return Ok(Scope { pathspecs, skipped: 0 });
    }
    // Every changed path (`XY path`; renames and copies are followed by their source path), relative
    // to the top of the repository.
    let listing = r
        .run_capped(&with_pathspecs(vec!["status", "--porcelain", "-z", "--untracked-files=normal"], &pathspecs), MAX_LISTING_BYTES)
        .await?;
    if !listing.success {
        return Err(failure(&listing));
    }
    if listing.cut {
        return Err(format!("Error: too many changed files to show with `git {}`; narrow it with path.", action.name()));
    }
    let mut excluded: Vec<&str> = Vec::new();
    let mut fields = listing.stdout.split('\0').filter(|f| !f.is_empty());
    while let Some(entry) = fields.next() {
        let xy = entry.get(..2).unwrap_or("");
        let mut names = vec![entry.get(3..).unwrap_or("")];
        if xy.contains(['R', 'C']) {
            names.extend(fields.next());
        }
        // diff never shows untracked files.
        if action == Action::Diff && xy == "??" {
            continue;
        }
        for name in names {
            if !name.is_empty() && !excluded.contains(&name) && policy.read_sensitivity(&top.join(name)).is_some() {
                excluded.push(name);
            }
        }
    }
    let exclusions: Vec<String> = excluded.iter().map(|name| format!(":(top,literal,exclude){name}")).collect();
    if exclusions.iter().map(|e| e.len() + 1).sum::<usize>() > MAX_EXCLUDE_CHARS {
        return Err(format!(
            "Error: {} changed secret-named or protected files are in the way of `git {}`; narrow it with path.",
            excluded.len(),
            action.name()
        ));
    }
    pathspecs.extend(exclusions);
    Ok(Scope { pathspecs, skipped: excluded.len() })
}

async fn status(r: &Runner, scope: &Scope) -> Result<(String, bool), String> {
    let out = r.run_ok(&with_pathspecs(vec!["status", "--short", "--branch", "--untracked-files=normal"], &scope.pathspecs)).await?;
    let text = out.stdout.trim_end();
    // `## branch` alone: nothing changed.
    let clean = text.lines().all(|l| l.starts_with("## "));
    let mut s = text.to_owned();
    if clean {
        s.push_str(if s.is_empty() { "" } else { "\n" });
        s.push_str(if scope.skipped > 0 {
            "No other modified or untracked files."
        } else {
            "Working tree clean (no modified or untracked files)."
        });
    }
    Ok((s, out.cut))
}

async fn diff(r: &Runner, scope: &Scope) -> Result<(String, bool), String> {
    const FLAGS: [&str; 4] = ["--no-ext-diff", "--no-textconv", "--no-color", "--no-renames"];
    let paths = &scope.pathspecs;
    if r.has_head().await? {
        let mut args = vec!["diff"];
        args.extend(FLAGS);
        args.push("HEAD");
        let out = r.run_ok(&with_pathspecs(args, paths)).await?;
        let text = out.stdout.trim_end();
        let s = if !text.is_empty() {
            text.to_owned()
        } else if scope.skipped > 0 {
            "No other differences against HEAD (untracked files are not shown; see status).".to_owned()
        } else {
            "No differences against HEAD (untracked files are not shown; see status).".to_owned()
        };
        return Ok((s, out.cut));
    }
    // No commit yet: staged changes (against the empty tree) and unstaged ones (against the index).
    let mut staged_args = vec!["diff", "--cached"];
    staged_args.extend(FLAGS);
    let staged = r.run_ok(&with_pathspecs(staged_args, paths)).await?;
    let mut unstaged_args = vec!["diff"];
    unstaged_args.extend(FLAGS);
    let unstaged = if staged.cut { None } else { Some(r.run_ok(&with_pathspecs(unstaged_args, paths)).await?) };
    let mut s = String::from("The repository has no commits yet.\n");
    let section = |title: &str, body: &str| {
        if body.trim().is_empty() { format!("{title}: none\n") } else { format!("{title}:\n{}\n", body.trim_end()) }
    };
    s.push_str(&section("Staged changes (git diff --cached)", &staged.stdout));
    if let Some(u) = &unstaged {
        s.push_str(&section("Unstaged changes (git diff)", &u.stdout));
    }
    let cut = staged.cut || unstaged.as_ref().is_some_and(|u| u.cut);
    Ok((s.trim_end().to_owned(), cut))
}

async fn log(r: &Runner, path: Option<&str>, max_entries: usize) -> Result<(String, bool), String> {
    if !r.has_head().await? {
        return Ok(("No commits yet on the current branch.".to_owned(), false));
    }
    let n = max_entries.to_string();
    let pathspecs: Vec<String> = path.map(literal).into_iter().collect();
    let out = r
        .run_ok(&with_pathspecs(vec!["log", "--oneline", "--decorate=short", "--no-show-signature", "--no-color", "-n", &n], &pathspecs))
        .await?;
    let text = out.stdout.trim_end();
    let s = if text.is_empty() { "No commits touch that path.".to_owned() } else { text.to_owned() };
    Ok((s, out.cut))
}

async fn branch(r: &Runner, max_entries: usize) -> Result<(String, bool), String> {
    let out = r.run_ok(&["branch", "-a", "--no-color", "--no-column"]).await?;
    let lines: Vec<&str> = out.stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return Ok(("No branches yet (the repository has no commits).".to_owned(), false));
    }
    let mut s = lines.iter().take(max_entries).copied().collect::<Vec<_>>().join("\n");
    if lines.len() > max_entries || out.cut {
        let more = if out.cut { "more".to_owned() } else { format!("{} more", lines.len() - max_entries) };
        s.push_str(&format!("\n[{more} branches not shown; raise max_entries (up to {MAX_ENTRIES})]"));
    }
    Ok((s, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_parse_and_unknown_ones_are_refused() {
        assert_eq!(Action::parse("Status").unwrap(), Action::Status);
        assert_eq!(Action::parse("").unwrap(), Action::Status);
        assert_eq!(Action::parse("diff").unwrap(), Action::Diff);
        assert!(Action::parse("push").unwrap_err().contains("unsupported git action"));
        assert!(Action::Status.reads_worktree() && Action::Diff.reads_worktree());
        assert!(!Action::Log.reads_worktree() && !Action::Branch.reads_worktree());
    }
}
