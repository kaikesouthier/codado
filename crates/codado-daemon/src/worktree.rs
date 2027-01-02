//! Agents in git worktrees of their own (see `docs/AGENT_WORKTREES_PLAN.md`): the git side.
//!
//! Every command runs through the hardened invocation (`codado_tools::gitcmd::command`): no
//! hooks, no fsmonitor, no pager or editor, no credential prompts. Content filters cannot be
//! switched off that way, which is why creating a worktree is a mutating call (it asks in the ask
//! modes) and merging one is the user's or an approved tool call's doing.
//!
//! An agent's uncommitted work is recorded on its branch with plumbing (a temporary index,
//! `write-tree`, `commit-tree`, `update-ref`), like `git stash` does: no hook runs, nothing of the
//! user's is touched. Secret-named files (`.env`, keys: `codado_tools::is_secret_file`) are never
//! recorded or carried. The merge into the lead's checkout is an ordinary `git merge --no-ff`.
//!
//! Repository discovery stops below the home folder, and a repository whose top is the home
//! folder or above it is refused: a dotfiles repository in the home folder is not "this project".

use codado_core::now_ms;
use codado_core::protocol::{AgentMeta, AgentWorktree, ResolveOutcome, ResolveWorktreeResult, WorktreeFileChange, WorktreeState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// The longest any one git command may take (a checkout of a large repository, a merge).
const GIT_TIMEOUT: Duration = Duration::from_secs(300);
/// What [`run_with`] says when it stopped git at [`GIT_TIMEOUT`].
const TIMED_OUT: &str = "took longer than";
/// The diff a client gets for its diff view, at most.
pub(crate) const PATCH_MAX_BYTES: usize = 400_000;
/// Uncommitted files named in a warning, at most.
const NAMED_FILES: usize = 5;
/// Files a refused merge names, at most.
const LISTED_FILES: usize = 20;
/// An untracked file larger than this is not carried into a worktree.
const CARRY_MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// Untracked files carried into a worktree, all together, at most; the rest is left out.
const CARRY_MAX_TOTAL_BYTES: u64 = 200 * 1024 * 1024;
/// An untracked file larger than this counts as binary in a summary (its lines are not counted).
const UNTRACKED_TEXT_MAX_BYTES: u64 = 1024 * 1024;
/// The pathspecs leaving secret-named files out of a carried diff, at most (command-line length).
const EXCLUDE_ARGS_MAX_CHARS: usize = 16_000;
/// The identity of codado's own commits when the user has none configured.
const FALLBACK_NAME: &str = "codado";
const FALLBACK_EMAIL: &str = "codado@localhost";

/// Where worktrees live by default: a sibling of codado's data directory (`…/codado-worktrees`).
/// Not inside it (that directory is protected: a shell command working there asks in every mode),
/// and not inside the repository (tools that walk the tree without git's ignore rules would see
/// every agent's copy of the project).
pub(crate) fn default_root(data_dir: &Path) -> PathBuf {
    let name = data_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "codado".to_owned());
    match data_dir.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(format!("{name}-worktrees")),
        _ => data_dir.join("worktrees"),
    }
}

// ---- running git --------------------------------------------------------------------------

struct Out {
    ok: bool,
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

impl Out {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_owned()
    }

    /// What git said, for an error message.
    fn said(&self) -> String {
        let mut s = self.stderr.trim().to_owned();
        if s.is_empty() {
            s = String::from_utf8_lossy(&self.stdout).trim().to_owned();
        }
        let s: String = s.lines().filter(|l| !l.trim().is_empty()).take(12).collect::<Vec<_>>().join("\n");
        if s.is_empty() { format!("git exited with {:?}", self.code) } else { s }
    }
}

#[derive(Default)]
struct Opts<'a> {
    env: Vec<(&'a str, String)>,
    config: Vec<String>,
    stdin: Option<Vec<u8>>,
}

async fn run_with(dir: &Path, args: &[&str], opts: Opts<'_>) -> Result<Out, String> {
    let mut cmd = codado_tools::gitcmd::command(dir);
    codado_tools::gitcmd::below_home(&mut cmd);
    for (k, v) in &opts.env {
        cmd.env(k, v);
    }
    for c in &opts.config {
        cmd.arg("-c").arg(c);
    }
    cmd.args(args).stderr(Stdio::piped());
    if opts.stdin.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let what = format!("git {}", args.first().copied().unwrap_or_default());
    let mut child = cmd.spawn().map_err(|e| format!("cannot run git: {e}"))?;
    if let Some(input) = opts.stdin {
        let mut stdin = child.stdin.take().ok_or("git has no stdin")?;
        // Written while git reads it, so a large patch cannot fill the pipe and stall both sides.
        tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        });
    }
    let out = tokio::time::timeout(GIT_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("{what} {TIMED_OUT} {}s and was stopped", GIT_TIMEOUT.as_secs()))?
        .map_err(|e| format!("{what} failed: {e}"))?;
    Ok(Out { ok: out.status.success(), code: out.status.code(), stdout: out.stdout, stderr: String::from_utf8_lossy(&out.stderr).into_owned() })
}

async fn run(dir: &Path, args: &[&str]) -> Result<Out, String> {
    run_with(dir, args, Opts::default()).await
}

/// `git <args>` that must succeed: its output, or what git said.
async fn ok(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = run(dir, args).await?;
    if out.ok { Ok(out.text()) } else { Err(out.said()) }
}

/// The paths of a `-z` listing (`ls-files -z`, `diff --name-only -z`).
fn paths_z(stdout: &[u8]) -> Vec<String> {
    stdout.split(|b| *b == 0).filter(|f| !f.is_empty()).map(|f| String::from_utf8_lossy(f).into_owned()).collect()
}

/// A repository path (`/`-separated, relative to the top) with a secret-looking name.
fn is_secret(rel: &str) -> bool {
    codado_tools::is_secret_file(Path::new(rel))
}

/// The pathspec of the lead's folder (`prefix`, relative to the top), taken literally; the whole
/// tree at the top.
fn folder_spec(prefix: &str) -> String {
    if prefix.is_empty() { ".".to_owned() } else { format!(":(literal){prefix}") }
}

/// The files of `files` (relative to the top) outside the folder `prefix` (`""`: none).
fn outside_folder(files: &[String], prefix: &str) -> Vec<String> {
    let norm = |s: &str| if cfg!(windows) { s.to_lowercase() } else { s.to_owned() };
    let prefix = norm(prefix.trim_matches('/'));
    if prefix.is_empty() {
        return Vec::new();
    }
    let below = format!("{prefix}/");
    files.iter().filter(|f| {
        let f = norm(f);
        f != prefix && !f.starts_with(&below)
    }).cloned().collect()
}

/// "a.rs, b.rs, … (12 in all)".
fn list_files(files: &[String]) -> String {
    let shown: Vec<&str> = files.iter().take(NAMED_FILES).map(String::as_str).collect();
    if files.len() > NAMED_FILES { format!("{}, … ({} in all)", shown.join(", "), files.len()) } else { shown.join(", ") }
}

/// The user's identity for codado's commits, or codado's own when git has none.
async fn identity(dir: &Path) -> Vec<(&'static str, String)> {
    let has = |key: &'static str| async move { run(dir, &["config", "--get", key]).await.is_ok_and(|o| o.ok && !o.text().is_empty()) };
    if has("user.email").await && has("user.name").await {
        return Vec::new();
    }
    vec![
        ("GIT_AUTHOR_NAME", FALLBACK_NAME.to_owned()),
        ("GIT_AUTHOR_EMAIL", FALLBACK_EMAIL.to_owned()),
        ("GIT_COMMITTER_NAME", FALLBACK_NAME.to_owned()),
        ("GIT_COMMITTER_EMAIL", FALLBACK_EMAIL.to_owned()),
    ]
}

// ---- the lead's repository ----------------------------------------------------------------

/// The lead's checkout, as a worktree is cut from it.
#[derive(Clone, Debug)]
pub(crate) struct Lead {
    /// The checkout's top level.
    pub top: PathBuf,
    /// The lead's folder relative to `top` (`""` at the top), `/`-separated.
    pub prefix: String,
    /// The repository's common git directory (shared by all its worktrees).
    pub common: PathBuf,
    /// `HEAD`'s commit.
    pub head: String,
    /// The checked-out branch (`None`: detached).
    pub branch: Option<String>,
}

/// Reads the lead's repository, or says why an agent cannot get a worktree of it.
pub(crate) async fn inspect(cwd: &Path) -> Result<Lead, String> {
    const FALLBACK: &str = "Start the agent without worktree: it then works in this folder.";
    let inside = run(cwd, &["rev-parse", "--is-inside-work-tree"]).await?;
    if !inside.ok {
        let said = inside.said();
        if said.contains("not a git repository") {
            return Err(format!("{} is not in a git repository, so the agent cannot get a worktree. {FALLBACK}", cwd.display()));
        }
        return Err(format!("git cannot read the repository at {}: {said}. {FALLBACK}", cwd.display()));
    }
    if inside.text() != "true" {
        let bare = ok(cwd, &["rev-parse", "--is-bare-repository"]).await.unwrap_or_default() == "true";
        let what = if bare { "a bare repository (it has no working tree)" } else { "inside a .git directory" };
        return Err(format!("{} is {what}, so the agent cannot get a worktree. {FALLBACK}", cwd.display()));
    }
    let top = PathBuf::from(ok(cwd, &["rev-parse", "--show-toplevel"]).await?);
    if codado_tools::gitcmd::is_home_or_above(&top) {
        return Err(format!(
            "the repository at {} is your home folder (or a folder above it, or a drive root), not this project's repository, so the agent cannot get a worktree of it. {FALLBACK}",
            top.display()
        ));
    }
    if !ok(cwd, &["rev-parse", "--show-superproject-working-tree"]).await.unwrap_or_default().is_empty() {
        return Err(format!("{} is a git submodule; codado does not make worktrees of submodules. {FALLBACK}", top.display()));
    }
    if std::fs::read_to_string(top.join(".gitmodules")).is_ok_and(|s| s.contains("[submodule")) {
        return Err(format!(
            "this repository uses git submodules, which a new worktree would have empty (the agent would work on a broken tree). {FALLBACK}"
        ));
    }
    let head = match run(cwd, &["rev-parse", "--verify", "-q", "HEAD^{commit}"]).await? {
        o if o.ok && !o.text().is_empty() => o.text(),
        _ => return Err(format!("the repository at {} has no commits yet, so there is nothing to cut a worktree from. {FALLBACK}", top.display())),
    };
    let branch = run(cwd, &["symbolic-ref", "-q", "--short", "HEAD"]).await.ok().filter(|o| o.ok).map(|o| o.text()).filter(|b| !b.is_empty());
    let prefix = ok(cwd, &["rev-parse", "--show-prefix"]).await.unwrap_or_default().trim_end_matches('/').to_owned();
    let common = PathBuf::from(ok(cwd, &["rev-parse", "--git-common-dir"]).await?);
    let common = if common.is_absolute() { common } else { cwd.join(common) };
    Ok(Lead { top, prefix, common, head, branch })
}

/// The uncommitted changes in a checkout (paths, `git status --porcelain`), the untracked ones
/// included. Runs the repository's content filters: only after the call was allowed.
pub(crate) async fn uncommitted(dir: &Path) -> Result<Vec<String>, String> {
    uncommitted_in(dir, "").await
}

/// [`uncommitted`] in the folder `prefix` (relative to the top `dir`) only.
async fn uncommitted_in(dir: &Path, prefix: &str) -> Result<Vec<String>, String> {
    let folder = folder_spec(prefix);
    let out = run(dir, &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--ignore-submodules=all", "--", &folder]).await?;
    if !out.ok {
        return Err(out.said());
    }
    let mut files = Vec::new();
    let mut fields = out.stdout.split(|b| *b == 0).filter(|f| !f.is_empty());
    while let Some(entry) = fields.next() {
        let entry = String::from_utf8_lossy(entry);
        if entry.len() < 4 {
            continue;
        }
        let (status, path) = entry.split_at(3);
        // A rename names its source in the next field.
        if status.starts_with('R') || status.starts_with('C') {
            fields.next();
        }
        files.push(path.to_owned());
    }
    Ok(files)
}

/// "3 uncommitted changes (a.rs, b.rs, c.rs)".
pub(crate) fn describe_files(files: &[String]) -> String {
    let n = files.len();
    let mut shown: Vec<&str> = files.iter().take(NAMED_FILES).map(String::as_str).collect();
    if n > NAMED_FILES {
        shown.push("…");
    }
    format!("{n} uncommitted change{} ({})", if n == 1 { "" } else { "s" }, shown.join(", "))
}

// ---- creating one -------------------------------------------------------------------------

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A new short id: 8 hex characters.
pub(crate) fn short_id() -> String {
    let seed = format!("{}-{}", codado_core::SessionId::new(), now_ms());
    format!("{:08x}", fnv(&seed) as u32)
}

/// A branch-name-safe slug of `description`: lowercase ASCII letters and digits, dashes between.
pub(crate) fn slug(description: &str) -> String {
    let mut out = String::new();
    for ch in description.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 32 {
            break;
        }
    }
    let out = out.trim_end_matches('-').to_owned();
    if out.is_empty() { "agent".to_owned() } else { out }
}

/// The folder of a repository's worktrees under `root`: its name and a hash of its common git
/// directory (two clones with the same name never share one).
fn repo_dir(root: &Path, lead: &Lead) -> PathBuf {
    let canonical = std::fs::canonicalize(&lead.common).unwrap_or_else(|_| lead.common.clone());
    let key = canonical.to_string_lossy().replace('\\', "/").to_lowercase();
    let name: String = lead
        .top
        .file_name()
        .map(|n| n.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' }).take(40).collect())
        .unwrap_or_else(|| "repo".to_owned());
    root.join(format!("{name}-{:08x}", fnv(&key) as u32))
}

/// A worktree made for an agent.
#[derive(Debug)]
pub(crate) struct Created {
    pub worktree: AgentWorktree,
    /// The agent's working directory: the lead's folder inside the worktree (made when `HEAD` does
    /// not have it), its top when the lead works at the top.
    pub cwd: PathBuf,
    /// The lead's uncommitted files (in its folder) when the worktree was cut.
    pub dirty: Vec<String>,
    /// Files that were not carried (secret-named, too large, over the total, unreadable).
    pub skipped: Vec<String>,
}

/// Makes a worktree of `lead`'s repository under `root` on a new branch `codado/<slug>-<id>` cut
/// from its `HEAD`; with `carry`, the lead's uncommitted changes in its folder are copied in and
/// recorded as one commit on the branch.
pub(crate) async fn create(root: &Path, lead: &Lead, description: &str, carry: bool) -> Result<Created, String> {
    let dirty = uncommitted_in(&lead.top, &lead.prefix).await.unwrap_or_default();
    let base = repo_dir(root, lead);
    std::fs::create_dir_all(&base).map_err(|e| format!("cannot create {}: {e}", base.display()))?;
    register_root(root);
    let (id, path) = loop {
        let id = short_id();
        let path = base.join(&id);
        if !path.exists() {
            break (id, path);
        }
    };
    let branch = format!("codado/{}-{id}", slug(description));
    let path_arg = path.to_string_lossy().into_owned();
    let added = run(&lead.top, &["worktree", "add", "--quiet", "-b", &branch, &path_arg, &lead.head]).await?;
    if !added.ok {
        let _ = std::fs::remove_dir(&path);
        return Err(format!("git could not create the worktree: {}", added.said()));
    }
    let mut worktree = AgentWorktree {
        path: path_arg,
        branch,
        base: lead.head.clone(),
        repo: lead.top.to_string_lossy().into_owned(),
        lead_branch: lead.branch.clone(),
        dirty_at_start: dirty.len() as u32,
        ..AgentWorktree::default()
    };
    let mut skipped = Vec::new();
    if carry && !dirty.is_empty() {
        match carry_changes(lead, &path).await {
            Ok((commit, left_out)) => {
                worktree.carried = commit.is_some();
                worktree.carried_commit = commit;
                skipped = left_out;
            }
            Err(e) => {
                let _ = remove(&worktree, true).await;
                return Err(format!("cannot copy your uncommitted changes into the worktree: {e}"));
            }
        }
    }
    // The agent works in the lead's folder, never from the repository's top (its scope, and what a
    // merge takes, would widen to the whole repository): a folder `HEAD` does not have (new,
    // ignored) is made, empty.
    let cwd = if lead.prefix.is_empty() {
        path.clone()
    } else {
        let sub = path.join(&lead.prefix);
        let made = std::fs::create_dir_all(&sub);
        if made.is_err() || !codado_tools::is_within(&codado_tools::real_path(&sub), &path) {
            let _ = remove(&worktree, true).await;
            let why = made.err().map_or_else(|| "it leads outside the worktree".to_owned(), |e| e.to_string());
            return Err(format!("cannot make your folder {} in the worktree: {why}", lead.prefix));
        }
        sub
    };
    Ok(Created { worktree, cwd, dirty, skipped })
}

/// Copies the lead's uncommitted changes in its folder into the worktree at `path` and commits
/// them there: tracked changes as a binary patch against `HEAD` (staged and unstaged), untracked
/// files that are not ignored as they are. Secret-named files stay out, and so do untracked files
/// past the size limits. Returns the commit (none when nothing differed) and the files left out.
async fn carry_changes(lead: &Lead, path: &Path) -> Result<(Option<String>, Vec<String>), String> {
    let folder = folder_spec(&lead.prefix);
    let names = run(&lead.top, &["diff", "--name-only", "-z", "--no-ext-diff", "--no-textconv", "--no-renames", "HEAD", "--", &folder]).await?;
    if !names.ok {
        return Err(names.said());
    }
    let mut skipped: Vec<String> = paths_z(&names.stdout).into_iter().filter(|f| is_secret(f)).collect();
    let excludes: Vec<String> = skipped.iter().map(|f| format!(":(exclude,literal){f}")).collect();
    if excludes.iter().map(String::len).sum::<usize>() > EXCLUDE_ARGS_MAX_CHARS {
        return Err(format!("{} secret-named files are among your changes, too many to leave out; commit them or start the agent without carry_changes", skipped.len()));
    }
    let mut args = vec!["diff", "--binary", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", "--src-prefix=a/", "--dst-prefix=b/", "HEAD", "--", &folder];
    args.extend(excludes.iter().map(String::as_str));
    let diff = run(&lead.top, &args).await?;
    if !diff.ok {
        return Err(diff.said());
    }
    if !diff.stdout.is_empty() {
        let applied = run_with(path, &["apply", "--binary", "--whitespace=nowarn", "-"], Opts { stdin: Some(diff.stdout), ..Opts::default() }).await?;
        if !applied.ok {
            return Err(applied.said());
        }
    }
    let listed = run(&lead.top, &["ls-files", "--others", "--exclude-standard", "-z", "--", &folder]).await?;
    if !listed.ok {
        return Err(listed.said());
    }
    let mut total = 0u64;
    for rel in paths_z(&listed.stdout) {
        let from = lead.top.join(&rel);
        let to = path.join(&rel);
        let size = match std::fs::symlink_metadata(&from) {
            Ok(m) if m.is_file() && m.len() <= CARRY_MAX_FILE_BYTES && !is_secret(&rel) => m.len(),
            _ => {
                skipped.push(rel);
                continue;
            }
        };
        if total + size > CARRY_MAX_TOTAL_BYTES {
            skipped.push(rel);
            continue;
        }
        if let Some(dir) = to.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::copy(&from, &to).is_ok() {
            total += size;
        } else {
            skipped.push(rel);
        }
    }
    let (commit, _) = snapshot(path, "codado: the lead's uncommitted changes, carried over").await?;
    Ok((commit, skipped))
}

// ---- recording work, summaries ------------------------------------------------------------

/// The tree of everything in the worktree now (tracked and untracked, not ignored) but the files
/// `exclude` names (they stay as in `HEAD`), written with a temporary index so the worktree's own
/// index is not touched. Writes the files' contents into the repository: only to record work.
async fn current_tree(path: &Path, exclude: &[String]) -> Result<String, String> {
    let git_dir = PathBuf::from(ok(path, &["rev-parse", "--absolute-git-dir"]).await?);
    let index = git_dir.join(format!("codado-index-{}", short_id()));
    let env = || Opts { env: vec![("GIT_INDEX_FILE", index.to_string_lossy().into_owned())], ..Opts::default() };
    let mut specs = b".\0".to_vec();
    for f in exclude {
        specs.extend_from_slice(format!(":(exclude,literal){f}").as_bytes());
        specs.push(0);
    }
    let result = async {
        let read = run_with(path, &["read-tree", "HEAD"], env()).await?;
        if !read.ok {
            return Err(read.said());
        }
        let added = run_with(path, &["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"], Opts { stdin: Some(specs), ..env() }).await?;
        if !added.ok {
            return Err(added.said());
        }
        let tree = run_with(path, &["write-tree"], env()).await?;
        if tree.ok { Ok(tree.text()) } else { Err(tree.said()) }
    }
    .await;
    let _ = std::fs::remove_file(&index);
    result
}

/// Records the worktree's uncommitted work on its branch as one commit (plumbing: no hooks).
/// Returns it (`None` when there was nothing uncommitted), and the uncommitted secret-named files
/// left out of it (`.env`, keys: never written into the repository).
pub(crate) async fn snapshot(path: &Path, message: &str) -> Result<(Option<String>, Vec<String>), String> {
    let secret: Vec<String> = uncommitted(path).await?.into_iter().filter(|f| is_secret(f)).collect();
    let tree = current_tree(path, &secret).await?;
    let head = ok(path, &["rev-parse", "HEAD"]).await?;
    let head_tree = ok(path, &["rev-parse", "HEAD^{tree}"]).await?;
    if tree == head_tree {
        return Ok((None, secret));
    }
    let opts = Opts { env: identity(path).await, config: vec!["commit.gpgSign=false".to_owned()], ..Opts::default() };
    let commit = run_with(path, &["commit-tree", &tree, "-p", &head, "-m", message], opts).await?;
    if !commit.ok {
        return Err(commit.said());
    }
    let commit = commit.text();
    ok(path, &["update-ref", "-m", "codado: record the agent's work", "HEAD", &commit, &head]).await?;
    // The worktree's own index follows the new commit (the files are as they were).
    let _ = run(path, &["reset", "-q"]).await;
    Ok((Some(commit), secret))
}

/// What an agent changed: commits after its start, files (committed and not) and how many are
/// uncommitted. With `patch`, the unified diff too.
pub(crate) struct Summary {
    pub commits: u32,
    pub files: Vec<WorktreeFileChange>,
    pub uncommitted: u32,
    pub patch: Option<(String, bool)>,
}

/// The agent's changes against where it started, read from its worktree (or from its branch when
/// the worktree is gone). Nothing is written into the repository: the worktree's files are
/// compared as they are (`git diff <start>`), its untracked files are read and counted.
pub(crate) async fn summary(wt: &AgentWorktree, patch: bool) -> Result<Summary, String> {
    let path = Path::new(&wt.path);
    let start = wt.start().to_owned();
    if !path.is_dir() {
        let tip = format!("refs/heads/{}", wt.branch);
        let repo = PathBuf::from(&wt.repo);
        let commits = ok(&repo, &["rev-list", "--count", &format!("{start}..{tip}")]).await.ok().and_then(|n| n.parse().ok()).unwrap_or(0);
        let numstat = ok(&repo, &["diff-tree", "-r", "--no-renames", "--numstat", &start, &tip]).await?;
        let status = ok(&repo, &["diff-tree", "-r", "--no-renames", "--name-status", &start, &tip]).await?;
        let patch = if patch {
            let out = run(&repo, &["diff-tree", "-r", "-p", "--no-renames", "--no-color", &start, &tip]).await?;
            Some(cut_patch(String::from_utf8_lossy(&out.stdout).into_owned()))
        } else {
            None
        };
        return Ok(Summary { commits, files: file_changes(&numstat, &status), uncommitted: 0, patch });
    }
    const DIFF: [&str; 4] = ["diff", "--no-renames", "--no-ext-diff", "--no-textconv"];
    let commits = ok(path, &["rev-list", "--count", &format!("{start}..HEAD")]).await.ok().and_then(|n| n.parse().ok()).unwrap_or(0);
    let numstat = ok(path, &[&DIFF[..], &["--numstat", &start, "--"]].concat()).await?;
    let status = ok(path, &[&DIFF[..], &["--name-status", &start, "--"]].concat()).await?;
    let mut files = file_changes(&numstat, &status);
    let uncommitted = uncommitted(path).await.map(|f| f.len() as u32).unwrap_or(0);
    let untracked = run(path, &["ls-files", "--others", "--exclude-standard", "-z"]).await?;
    let untracked = if untracked.ok { paths_z(&untracked.stdout) } else { Vec::new() };
    let mut text = String::new();
    if patch {
        let out = run(path, &[&DIFF[..], &["-p", "--no-color", &start, "--"]].concat()).await?;
        text = String::from_utf8_lossy(&out.stdout).into_owned();
    }
    for rel in untracked {
        let content = std::fs::symlink_metadata(path.join(&rel))
            .ok()
            .filter(|m| m.is_file() && m.len() <= UNTRACKED_TEXT_MAX_BYTES)
            .and_then(|_| std::fs::read(path.join(&rel)).ok())
            .filter(|b| !b.contains(&0))
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        let lines = content.as_deref().map_or(0, |c| c.lines().count() as u32);
        // A secret-named file's content stays out of the diff view.
        if patch && text.len() <= PATCH_MAX_BYTES && !is_secret(&rel) {
            text.push_str(&new_file_patch(&rel, content.as_deref()));
        }
        files.push(WorktreeFileChange { path: rel, status: "added".to_owned(), additions: lines, deletions: 0, binary: content.is_none() });
    }
    Ok(Summary { commits, files, uncommitted, patch: patch.then(|| cut_patch(text)) })
}

/// The patch of an untracked file (`None`: binary or too large to show).
fn new_file_patch(rel: &str, content: Option<&str>) -> String {
    let mut out = format!("diff --git a/{rel} b/{rel}\nnew file mode 100644\n");
    match content {
        None => out.push_str(&format!("Binary files /dev/null and b/{rel} differ\n")),
        Some("") => {}
        Some(text) => {
            let lines: Vec<&str> = text.lines().collect();
            out.push_str(&format!("--- /dev/null\n+++ b/{rel}\n@@ -0,0 +1,{} @@\n", lines.len()));
            for l in &lines {
                out.push('+');
                out.push_str(l);
                out.push('\n');
            }
            if !text.ends_with('\n') {
                out.push_str("\\ No newline at end of file\n");
            }
        }
    }
    out
}

/// A patch cut to [`PATCH_MAX_BYTES`], and whether it was.
fn cut_patch(mut text: String) -> (String, bool) {
    let cut = text.len() > PATCH_MAX_BYTES;
    if cut {
        let mut end = PATCH_MAX_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    (text, cut)
}

/// The files of a `--numstat` and a `--name-status` listing of the same diff.
fn file_changes(numstat: &str, status: &str) -> Vec<WorktreeFileChange> {
    let mut files = Vec::new();
    for (line, st) in numstat.lines().zip(status.lines()) {
        let mut parts = line.splitn(3, '\t');
        let (add, del, file) = (parts.next().unwrap_or("0"), parts.next().unwrap_or("0"), parts.next().unwrap_or_default());
        let status = match st.chars().next() {
            Some('A') => "added",
            Some('D') => "deleted",
            Some('R') => "renamed",
            _ => "modified",
        };
        let binary = add == "-";
        files.push(WorktreeFileChange {
            path: file.to_owned(),
            status: status.to_owned(),
            additions: add.parse().unwrap_or(0),
            deletions: del.parse().unwrap_or(0),
            binary,
        });
    }
    files
}

/// One line about an agent's worktree for its report and `agent_read`: the branch and what changed.
/// What the lead can do with it is said once for all ([`crate::agents::merge_hint`]).
pub(crate) fn report_line(wt: &AgentWorktree, s: Option<&Summary>) -> String {
    match wt.state {
        WorktreeState::Merged => return format!("Worktree branch {} was merged.", wt.branch),
        WorktreeState::Discarded => return format!("Worktree branch {} was discarded.", wt.branch),
        _ => {}
    }
    let Some(s) = s else { return format!("It worked in a git worktree on branch {} ({}).", wt.branch, wt.path) };
    let (add, del) = s.files.iter().fold((0u32, 0u32), |(a, d), f| (a + f.additions, d + f.deletions));
    let changed = if s.files.is_empty() {
        "no changes".to_owned()
    } else {
        let names: Vec<&str> = s.files.iter().take(NAMED_FILES).map(|f| f.path.as_str()).collect();
        let more = if s.files.len() > NAMED_FILES { ", …" } else { "" };
        format!("{} file(s) changed (+{add} -{del}: {}{more})", s.files.len(), names.join(", "))
    };
    let uncommitted = if s.uncommitted > 0 { format!(", {} of them uncommitted", s.uncommitted) } else { String::new() };
    let next = match wt.state {
        WorktreeState::Kept => " Kept for the user.",
        _ => "",
    };
    format!(
        "Worktree: branch {} at {}: {} commit(s), {changed}{uncommitted}.{next}",
        wt.branch, wt.path, s.commits
    )
}

// ---- merge, discard, remove ---------------------------------------------------------------

fn result(outcome: ResolveOutcome, message: impl Into<String>) -> ResolveWorktreeResult {
    ResolveWorktreeResult { outcome, message: message.into(), conflicts: Vec::new(), commit: None }
}

/// Files git named as in the way: the indented lines after "would be overwritten".
fn files_in_the_way(said: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut listing = false;
    for line in said.lines() {
        if line.contains("would be overwritten") || line.contains("would be removed") {
            listing = true;
            continue;
        }
        if listing {
            if let Some(f) = line.strip_prefix('\t').or_else(|| line.strip_prefix("    ")) {
                out.push(f.trim().to_owned());
            } else {
                listing = false;
            }
        }
    }
    out
}

/// Files `git apply --check` could not apply.
fn failed_patches(said: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in said.lines() {
        let l = line.trim();
        let file = l
            .strip_prefix("error: patch failed: ")
            .map(|r| r.rsplit_once(':').map_or(r, |(f, _)| f))
            .or_else(|| l.strip_prefix("error: ").and_then(|r| r.split_once(": ").map(|(f, _)| f)));
        if let Some(f) = file
            && !f.is_empty()
            && !f.starts_with("patch ")
            && !out.iter().any(|o| o == f)
        {
            out.push(f.to_owned());
        }
    }
    out
}

/// Something in progress in the lead's checkout that a merge must not run into.
async fn busy(top: &Path) -> Option<&'static str> {
    for (name, what) in [
        ("MERGE_HEAD", "a merge"),
        ("rebase-merge", "a rebase"),
        ("rebase-apply", "a rebase"),
        ("CHERRY_PICK_HEAD", "a cherry-pick"),
        ("REVERT_HEAD", "a revert"),
    ] {
        if let Ok(p) = ok(top, &["rev-parse", "--git-path", name]).await {
            let p = PathBuf::from(p);
            let p = if p.is_absolute() { p } else { top.join(p) };
            if p.exists() {
                return Some(what);
            }
        }
    }
    None
}

/// How the part of a merge's answer about files left behind begins.
pub(crate) const SECRET_NOTE: &str = " Not merged";

/// Merges the agent's branch into whatever branch is checked out in the lead's checkout
/// (`wt.repo`). The agent's uncommitted work is recorded on the branch first (secret-named files
/// left out). Refused, with nothing changed, when the branch changes files outside `scope` (the
/// lead's folder relative to the top, `/`-separated; `""`: the whole repository), on a detached
/// `HEAD`, and when something is in the way. Conflicts are undone and reported, never resolved.
/// On success the worktree is removed and the branch deleted, and `wt` is updated.
pub(crate) async fn merge(wt: &mut AgentWorktree, scope: &str, description: &str, agent: &str) -> ResolveWorktreeResult {
    match wt.state {
        WorktreeState::Merged => return result(ResolveOutcome::Merged, format!("Branch {} was merged already.", wt.branch)),
        WorktreeState::Discarded => return result(ResolveOutcome::Blocked, format!("Branch {} was discarded; there is nothing to merge.", wt.branch)),
        _ => {}
    }
    let repo = PathBuf::from(&wt.repo);
    let path = PathBuf::from(&wt.path);
    if !repo.is_dir() {
        return result(ResolveOutcome::Blocked, format!("The checkout {} is gone; nothing was merged.", repo.display()));
    }
    let mut secret = Vec::new();
    if path.is_dir() {
        match snapshot(&path, &format!("{description} (codado agent {agent})")).await {
            Ok((_, left_out)) => secret = left_out,
            Err(e) => return result(ResolveOutcome::Blocked, format!("codado could not record the agent's uncommitted work on {}: {e}", wt.branch)),
        }
    }
    // Secret-named files are never recorded, so they are not merged; the worktree goes with them.
    let secret_note = if secret.is_empty() {
        String::new()
    } else {
        format!("{SECRET_NOTE} (secret-named files codado never records; they went with the worktree): {}.", list_files(&secret))
    };
    let branch_ref = format!("refs/heads/{}", wt.branch);
    let ahead: u32 = match ok(&repo, &["rev-list", "--count", &format!("{}..{branch_ref}", wt.start())]).await {
        Ok(n) => n.parse().unwrap_or(0),
        Err(e) => return result(ResolveOutcome::Blocked, format!("Branch {} cannot be read: {e}", wt.branch)),
    };
    if ahead == 0 {
        let _ = remove(wt, true).await;
        wt.state = WorktreeState::Merged;
        wt.resolved_at = Some(now_ms());
        return result(ResolveOutcome::Nothing, format!("The agent changed nothing on {}; there was nothing to merge. Its worktree is removed.{secret_note}", wt.branch));
    }
    // Merged by hand, and nothing new since. Not on a detached HEAD, which may be the only place
    // that has the work: the branch would be deleted.
    if run(&repo, &["symbolic-ref", "-q", "HEAD"]).await.is_ok_and(|o| o.ok)
        && run(&repo, &["merge-base", "--is-ancestor", &branch_ref, "HEAD"]).await.is_ok_and(|o| o.ok)
    {
        let _ = remove(wt, true).await;
        wt.state = WorktreeState::Merged;
        wt.resolved_at = Some(now_ms());
        return result(ResolveOutcome::Merged, format!("Branch {} was merged already; its worktree and branch are removed.{secret_note}", wt.branch));
    }
    // Only changes inside the lead's folder: the agent worked there, and its scope was there.
    let changed = match run(&repo, &["diff-tree", "-r", "-z", "--name-only", "--no-renames", wt.start(), &branch_ref]).await {
        Ok(o) if o.ok => paths_z(&o.stdout),
        Ok(o) => return result(ResolveOutcome::Blocked, format!("Branch {} cannot be read: {}", wt.branch, o.said())),
        Err(e) => return result(ResolveOutcome::Blocked, format!("Branch {} cannot be read: {e}", wt.branch)),
    };
    let outside = outside_folder(&changed, scope);
    if !outside.is_empty() {
        let mut r = result(
            ResolveOutcome::Blocked,
            format!(
                "The agent changed {} file(s) outside your folder {scope} ({}); codado merges only changes inside the folder this session works in. Nothing was changed: look at branch {} and merge it yourself if you want them, or discard it.",
                outside.len(),
                list_files(&outside),
                wt.branch
            ),
        );
        r.conflicts = outside.into_iter().take(LISTED_FILES).collect();
        return r;
    }
    if let Some(what) = busy(&repo).await {
        return result(ResolveOutcome::Blocked, format!("Your checkout {} is in the middle of {what}; finish or abort it, then merge again. Nothing was changed.", repo.display()));
    }
    if wt.carried {
        let mut r = apply_carried(wt, &repo).await;
        if r.outcome == ResolveOutcome::Applied {
            r.message.push_str(&secret_note);
        }
        return r;
    }
    // A merge commit on a detached HEAD is lost at the next checkout (the branch is deleted).
    if !run(&repo, &["symbolic-ref", "-q", "HEAD"]).await.is_ok_and(|o| o.ok) {
        return result(
            ResolveOutcome::Blocked,
            format!("Your checkout {} is on a detached HEAD, where a merge commit would be lost at your next checkout; check out a branch, then merge again. Nothing was changed.", repo.display()),
        );
    }
    // A merge refuses to start over staged changes (they would end up in the merge commit).
    let staged = run(&repo, &["diff", "--cached", "--quiet", "--no-ext-diff", "--no-textconv"]).await;
    if staged.as_ref().is_ok_and(|o| o.code == Some(1)) {
        let files = ok(&repo, &["diff", "--cached", "--name-only", "--no-ext-diff", "--no-textconv"]).await.unwrap_or_default();
        let mut r = result(ResolveOutcome::Blocked, "You have staged changes in your checkout; commit or unstage them, then merge again. Nothing was changed.");
        r.conflicts = files.lines().map(str::to_owned).collect();
        return r;
    }
    let target = match &wt.lead_branch {
        Some(b) => format!("branch {b}"),
        None => "your checkout".to_owned(),
    };
    let message = format!("Merge agent work: {description}\n\nBranch {} of codado agent {agent}.", wt.branch);
    let opts = Opts { env: identity(&repo).await, ..Opts::default() };
    let merged = match run_with(&repo, &["merge", "--no-ff", "--no-edit", "--no-gpg-sign", "-m", &message, &branch_ref], opts).await {
        Ok(o) => o,
        Err(e) => return unfinished(&repo, "merging", &wt.branch, &e).await,
    };
    if merged.ok {
        let commit = ok(&repo, &["rev-parse", "HEAD"]).await.ok();
        let _ = remove(wt, true).await;
        wt.state = WorktreeState::Merged;
        wt.resolved_at = Some(now_ms());
        let now = ok(&repo, &["symbolic-ref", "-q", "--short", "HEAD"]).await.map(|b| format!("branch {b}")).unwrap_or(target);
        let mut r = result(ResolveOutcome::Merged, format!("Merged {} into {now}; its worktree and branch are removed.{secret_note}", wt.branch));
        r.commit = commit;
        return r;
    }
    let conflicts: Vec<String> = ok(&repo, &["diff", "--name-only", "--diff-filter=U", "--no-ext-diff", "--no-textconv"])
        .await
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    let in_progress = busy(&repo).await.is_some();
    if in_progress {
        let _ = run(&repo, &["merge", "--abort"]).await;
    }
    if !conflicts.is_empty() {
        let mut r = result(
            ResolveOutcome::Conflict,
            format!(
                "Merging {} conflicts in {} file(s); the merge was undone and nothing was changed. Ask the agent to merge {} into its branch and resolve them in its worktree, then merge again.",
                wt.branch,
                conflicts.len(),
                wt.lead_branch.as_deref().unwrap_or("your HEAD")
            ),
        );
        r.conflicts = conflicts;
        return r;
    }
    let said = merged.said();
    let in_the_way = files_in_the_way(&said);
    let mut r = if !in_the_way.is_empty() {
        result(
            ResolveOutcome::Blocked,
            "Your uncommitted changes are in files the merge changes; commit or stash them, then merge again. Nothing was changed.",
        )
    } else {
        result(ResolveOutcome::Blocked, format!("git did not merge {}: {said}", wt.branch))
    };
    r.conflicts = in_the_way;
    r
}

/// The merge of an agent that started with the lead's uncommitted changes: its own changes (after
/// the carried commit) are applied to the lead's working tree as uncommitted changes, all or
/// nothing, since the lead's own work was uncommitted too.
async fn apply_carried(wt: &mut AgentWorktree, repo: &Path) -> ResolveWorktreeResult {
    let branch_ref = format!("refs/heads/{}", wt.branch);
    let diff = match run(repo, &["diff-tree", "-r", "-p", "--binary", "--no-renames", wt.start(), &branch_ref]).await {
        Ok(o) if o.ok => o.stdout,
        Ok(o) => return result(ResolveOutcome::Blocked, format!("Branch {} cannot be read: {}", wt.branch, o.said())),
        Err(e) => return result(ResolveOutcome::Blocked, e),
    };
    let check = run_with(repo, &["apply", "--check", "--binary", "--whitespace=nowarn", "-"], Opts { stdin: Some(diff.clone()), ..Opts::default() }).await;
    match check {
        Ok(o) if o.ok => {}
        Ok(o) => {
            let said = o.said();
            let mut r = result(
                ResolveOutcome::Conflict,
                format!(
                    "The agent's changes on {} do not apply to your files as they are now (you changed the same places since it started); nothing was changed. Ask the agent to bring its branch up to date, or merge the branch yourself.",
                    wt.branch
                ),
            );
            r.conflicts = failed_patches(&said);
            return r;
        }
        Err(e) => return result(ResolveOutcome::Blocked, e),
    }
    match run_with(repo, &["apply", "--binary", "--whitespace=nowarn", "-"], Opts { stdin: Some(diff), ..Opts::default() }).await {
        Ok(o) if o.ok => {}
        Ok(o) => return result(ResolveOutcome::Blocked, format!("git could not apply the agent's changes: {}", o.said())),
        Err(e) => return unfinished(repo, "applying the changes of", &wt.branch, &e).await,
    }
    let _ = remove(wt, true).await;
    wt.state = WorktreeState::Merged;
    wt.resolved_at = Some(now_ms());
    result(
        ResolveOutcome::Applied,
        format!("Applied the agent's changes from {} to your checkout as uncommitted changes (it started from your uncommitted work); its worktree and branch are removed.", wt.branch),
    )
}

/// The answer when git did not finish `doing` (`merging`) `branch` in the lead's checkout: it
/// could not start, or it was stopped at [`GIT_TIMEOUT`] part-way. A merge left in progress is
/// undone (`git merge --abort`); the answer says what state the checkout may be in.
async fn unfinished(repo: &Path, doing: &str, branch: &str, error: &str) -> ResolveWorktreeResult {
    let blocked = |msg: String| result(ResolveOutcome::Blocked, msg);
    if busy(repo).await == Some("a merge") {
        return match run(repo, &["merge", "--abort"]).await {
            Ok(o) if o.ok => blocked(format!(
                "git did not finish {doing} {branch} ({error}); codado undid the half-done merge (git merge --abort). Check `git status` in {}.",
                repo.display()
            )),
            Ok(o) => blocked(format!(
                "git did not finish {doing} {branch} ({error}), and undoing it failed ({}): your checkout {} is in the middle of a merge. Run `git merge --abort` there.",
                o.said(),
                repo.display()
            )),
            Err(e) => blocked(format!(
                "git did not finish {doing} {branch} ({error}), and undoing it failed ({e}): your checkout {} is in the middle of a merge. Run `git merge --abort` there.",
                repo.display()
            )),
        };
    }
    let lock = ok(repo, &["rev-parse", "--git-path", "index.lock"]).await.ok().map(PathBuf::from).map(|p| if p.is_absolute() { p } else { repo.join(p) });
    if let Some(lock) = lock.filter(|l| l.exists()) {
        return blocked(format!(
            "git was stopped part-way through {doing} {branch} ({error}): {} was left behind and your checkout {} may be partly changed. If no git command is running there, delete that file, then check `git status`.",
            lock.display(),
            repo.display()
        ));
    }
    if error.contains(TIMED_OUT) {
        return blocked(format!(
            "git was stopped part-way through {doing} {branch} ({error}); your checkout {} may be partly changed: check `git status` there.",
            repo.display()
        ));
    }
    blocked(format!("git could not start {doing} {branch}: {error}. Nothing was changed."))
}

// ---- the folders codado's worktrees live in -----------------------------------------------

/// The folders worktrees are made in (every hub of this process): [`remove`] deletes a folder by
/// hand only below one of them.
static ROOTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Records `root` as a folder codado makes worktrees in.
pub(crate) fn register_root(root: &Path) {
    let real = codado_tools::real_path(root);
    let mut roots = ROOTS.lock().unwrap_or_else(|e| e.into_inner());
    if !roots.contains(&real) {
        roots.push(real);
    }
}

/// Whether `path` is a worktree folder of codado's own: `<root>/<repository>/<id>` below a
/// registered root, by its real path (a link planted there that points elsewhere is not).
fn is_ours(path: &Path) -> bool {
    let real = codado_tools::real_path(path);
    let Some(grandparent) = real.parent().and_then(Path::parent) else { return false };
    let key = codado_tools::comparable(grandparent);
    ROOTS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|r| codado_tools::comparable(r) == key)
}

/// Whether git lists `path` as a linked worktree (not the main one) of the repository at `repo`.
async fn is_linked_worktree(repo: &Path, path: &Path) -> bool {
    let Ok(listed) = ok(repo, &["worktree", "list", "--porcelain"]).await else { return false };
    let key = codado_tools::comparable(&codado_tools::real_path(path));
    listed
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .skip(1)
        .any(|p| codado_tools::comparable(&codado_tools::real_path(Path::new(p))) == key)
}

/// Removes the worktree folder (and git's record of it) and, with `delete_branch`, the branch.
/// Only a folder of codado's own (below a registered root) is removed: by git when git lists it as
/// a worktree of the repository, else (git refused, the repository is gone) by hand.
pub(crate) async fn remove(wt: &AgentWorktree, delete_branch: bool) -> Result<(), String> {
    let repo = PathBuf::from(&wt.repo);
    let path = PathBuf::from(&wt.path);
    let ours = is_ours(&path);
    let mut errors = Vec::new();
    if path.exists() && !ours {
        errors.push(format!("{} is not a worktree folder of codado's, so it was left as it is", path.display()));
    } else if path.exists() {
        if is_linked_worktree(&repo, &path).await {
            match run(&repo, &["worktree", "remove", "--force", "--force", &wt.path]).await {
                Ok(o) if o.ok => {}
                Ok(o) => errors.push(o.said()),
                Err(e) => errors.push(e),
            }
        }
        if path.exists() {
            // git refused (or the repository is gone): the folder goes anyway; prune forgets it.
            let p = path.clone();
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(p)).await;
        }
    }
    if repo.is_dir() {
        let _ = run(&repo, &["worktree", "prune"]).await;
        if delete_branch {
            let exists = run(&repo, &["rev-parse", "--verify", "-q", &format!("refs/heads/{}", wt.branch)]).await.is_ok_and(|o| o.ok);
            if exists {
                match run(&repo, &["branch", "-D", &wt.branch]).await {
                    Ok(o) if o.ok => {}
                    Ok(o) => errors.push(o.said()),
                    Err(e) => errors.push(e),
                }
            }
        }
    }
    if let Some(parent) = path.parent().filter(|_| ours) {
        // The repository's folder under the root goes with its last worktree.
        let _ = std::fs::remove_dir(parent);
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
}

/// Discards the agent's work: worktree and branch go.
pub(crate) async fn discard(wt: &mut AgentWorktree) -> ResolveWorktreeResult {
    match wt.state {
        WorktreeState::Merged => return result(ResolveOutcome::Merged, format!("Branch {} was merged already; there is nothing to discard.", wt.branch)),
        WorktreeState::Discarded => return result(ResolveOutcome::Discarded, format!("Branch {} was discarded already.", wt.branch)),
        _ => {}
    }
    let removed = remove(wt, true).await;
    wt.state = WorktreeState::Discarded;
    wt.resolved_at = Some(now_ms());
    match removed {
        Ok(()) => result(ResolveOutcome::Discarded, format!("Discarded the agent's worktree and deleted branch {}.", wt.branch)),
        Err(e) => result(ResolveOutcome::Discarded, format!("Discarded the agent's worktree (branch {}); git reported: {e}", wt.branch)),
    }
}

/// The agent is deleted: its worktree folder goes; its branch stays when it holds work nobody
/// merged (its uncommitted work is first recorded on it) or the user kept it. Returns a note for
/// the log.
pub(crate) async fn remove_for_delete(wt: &AgentWorktree, description: &str, agent: &str) -> String {
    if matches!(wt.state, WorktreeState::Merged | WorktreeState::Discarded) {
        return String::new();
    }
    let path = PathBuf::from(&wt.path);
    if path.is_dir() {
        match snapshot(&path, &format!("{description} (codado agent {agent}, deleted)")).await {
            Err(e) => tracing::warn!(agent, "cannot record a deleted agent's uncommitted work: {e}"),
            Ok((_, secret)) if !secret.is_empty() => tracing::info!(agent, "secret-named files not recorded on the deleted agent's branch: {}", list_files(&secret)),
            Ok(_) => {}
        }
    }
    let repo = PathBuf::from(&wt.repo);
    let ahead = ok(&repo, &["rev-list", "--count", &format!("{}..refs/heads/{}", wt.start(), wt.branch)])
        .await
        .ok()
        .and_then(|n| n.parse::<u32>().ok())
        .unwrap_or(1);
    let keep = wt.state == WorktreeState::Kept || ahead > 0;
    match remove(wt, !keep).await {
        Err(e) => format!("removing the worktree of {} failed: {e}", wt.branch),
        Ok(()) if keep => format!("branch {} is kept: it holds the agent's unmerged work", wt.branch),
        Ok(()) => String::new(),
    }
}

/// At start: an active (or kept) worktree whose folder went missing is checked out again from
/// its branch.
pub(crate) async fn restore(wt: &AgentWorktree) -> Result<bool, String> {
    if !matches!(wt.state, WorktreeState::Active | WorktreeState::Kept) || Path::new(&wt.path).is_dir() {
        return Ok(false);
    }
    let repo = PathBuf::from(&wt.repo);
    if !repo.is_dir() {
        return Err(format!("the checkout {} is gone", repo.display()));
    }
    let _ = run(&repo, &["worktree", "prune"]).await;
    let branch_ref = format!("refs/heads/{}", wt.branch);
    if !run(&repo, &["rev-parse", "--verify", "-q", &branch_ref]).await.is_ok_and(|o| o.ok) {
        return Err(format!("branch {} is gone", wt.branch));
    }
    let out = run(&repo, &["worktree", "add", "--quiet", &wt.path, &wt.branch]).await?;
    if out.ok { Ok(true) } else { Err(out.said()) }
}

/// How old an unclaimed worktree folder must be before [`sweep`] removes it: a folder an agent
/// is being started in is not claimed yet.
const SWEEP_MIN_AGE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// At start: worktree folders under `root` that no agent claims (the previous daemon stopped
/// between deleting an agent and removing its worktree). They go like a deleted agent's.
/// `claimed` lists the folders agents hold now (asked again for each candidate, as agents start
/// while the sweep runs).
pub(crate) async fn sweep(root: &Path, claimed: impl Fn() -> Vec<PathBuf>) {
    register_root(root);
    let key = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let Ok(repos) = std::fs::read_dir(root) else { return };
    for repo in repos.flatten() {
        let Ok(entries) = std::fs::read_dir(repo.path()) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            // Only checkouts git made (a `.git` file pointing at the repository) that are folders
            // of codado's own (not links to elsewhere), never anything else.
            if !path.join(".git").is_file() || !is_ours(&path) {
                continue;
            }
            let young = std::fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age < SWEEP_MIN_AGE));
            if young || claimed().iter().any(|c| key(c) == key(&path)) {
                continue;
            }
            // The folder itself is what goes, never what git names as its top: a `.git` file can
            // point anywhere (`core.worktree`). One that does not name this folder is left alone.
            let Ok(top) = ok(&path, &["rev-parse", "--show-toplevel"]).await else { continue };
            if key(Path::new(&top)) != key(&path) {
                continue;
            }
            let Ok(branch) = ok(&path, &["symbolic-ref", "-q", "--short", "HEAD"]).await else { continue };
            if !branch.starts_with("codado/") {
                continue;
            }
            let Ok(common) = ok(&path, &["rev-parse", "--git-common-dir"]).await else { continue };
            let common = PathBuf::from(common);
            let common = if common.is_absolute() { common } else { path.join(common) };
            // The main checkout of the repository: the common dir's parent for a normal one.
            let Some(main) = common.parent().map(Path::to_path_buf).filter(|p| p.is_dir()) else { continue };
            let base = ok(&main, &["merge-base", "HEAD", &format!("refs/heads/{branch}")]).await.unwrap_or_default();
            let wt = AgentWorktree {
                path: path.to_string_lossy().into_owned(),
                branch: branch.clone(),
                base,
                repo: main.to_string_lossy().into_owned(),
                state: WorktreeState::Active,
                ..AgentWorktree::default()
            };
            let note = remove_for_delete(&wt, "left behind", "unknown").await;
            tracing::info!(worktree = %path.display(), "removed a worktree whose agent is gone{}", if note.is_empty() { String::new() } else { format!(" ({note})") });
        }
    }
}

// ---- the write guard ----------------------------------------------------------------------

/// The key of `Session.meta` with the worktree guards a session inherited (see [`guards`]).
pub(crate) const GUARD_META_KEY: &str = "worktree_guard";

/// A checkout a session must not change: `repo` (a lead's checkout), except for `path` (the
/// worktree cut from it, where the session works).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Guard {
    pub path: String,
    pub repo: String,
}

/// The guards of a session: its own active (or kept) worktree first (`meta.agent.worktree`), then
/// those it inherited from the session that started it or that it was forked from
/// (`meta.worktree_guard`). The first one's `path` is where the session works.
pub(crate) fn guards(meta: &Value) -> Vec<Guard> {
    let mut out = Vec::new();
    if let Some(wt) = AgentMeta::from_meta(meta).and_then(|a| a.worktree)
        && matches!(wt.state, WorktreeState::Active | WorktreeState::Kept)
    {
        out.push(Guard { path: wt.path, repo: wt.repo });
    }
    if let Some(inherited) = meta.get(GUARD_META_KEY).and_then(|v| serde_json::from_value::<Vec<Guard>>(v.clone()).ok()) {
        out.extend(inherited);
    }
    out
}

/// Hands the guards of the session whose meta is `from` on to a session it starts or a fork of it
/// (`into`): an agent of a worktree agent, or a fork of one, works in that worktree too and must
/// not change the lead's checkout either.
pub(crate) fn inherit(from: &Value, into: &mut Value) {
    let guards = guards(from);
    if guards.is_empty() {
        return;
    }
    if !into.is_object() {
        *into = Value::Object(serde_json::Map::new());
    }
    if let (Some(map), Ok(v)) = (into.as_object_mut(), serde_json::to_value(&guards)) {
        map.insert(GUARD_META_KEY.to_owned(), v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guards_come_from_the_own_worktree_and_are_inherited() {
        let mut agent = serde_json::json!({});
        AgentMeta {
            worktree: Some(AgentWorktree { path: "/w/1".into(), repo: "/lead".into(), ..AgentWorktree::default() }),
            ..AgentMeta::default()
        }
        .store_in(&mut agent);
        assert_eq!(guards(&agent), vec![Guard { path: "/w/1".into(), repo: "/lead".into() }]);
        // Its own agent (or a fork of it) inherits the guard.
        let mut child = serde_json::json!({"other": 1});
        inherit(&agent, &mut child);
        assert_eq!(guards(&child), guards(&agent));
        // One with a worktree of its own (cut from the first) keeps both, its own first.
        let mut nested = child.clone();
        AgentMeta {
            worktree: Some(AgentWorktree { path: "/w/2".into(), repo: "/w/1".into(), ..AgentWorktree::default() }),
            ..AgentMeta::default()
        }
        .store_in(&mut nested);
        let g = guards(&nested);
        assert_eq!((g.len(), g[0].path.as_str(), g[1].repo.as_str()), (2, "/w/2", "/lead"));
        // A merged worktree guards nothing; a session without any inherits nothing.
        let mut merged = serde_json::json!({});
        AgentMeta {
            worktree: Some(AgentWorktree { path: "/w/3".into(), repo: "/lead".into(), state: WorktreeState::Merged, ..AgentWorktree::default() }),
            ..AgentMeta::default()
        }
        .store_in(&mut merged);
        assert!(guards(&merged).is_empty());
        let mut plain = serde_json::json!({});
        inherit(&merged, &mut plain);
        assert!(plain.get(GUARD_META_KEY).is_none());
    }

    #[test]
    fn merges_stay_in_the_leads_folder() {
        let files: Vec<String> = ["app/src/a.rs", "app", "Cargo.lock", "apple/x", "App/b.rs"].map(String::from).to_vec();
        let outside = outside_folder(&files, "app");
        let expected: &[&str] = if cfg!(windows) { &["Cargo.lock", "apple/x"] } else { &["Cargo.lock", "apple/x", "App/b.rs"] };
        assert_eq!(outside, expected);
        assert!(outside_folder(&files, "").is_empty(), "at the top everything is the lead's folder");
        assert_eq!(folder_spec(""), ".");
        assert_eq!(folder_spec("a b/[c]"), ":(literal)a b/[c]");
        assert_eq!(list_files(&(0..7).map(|i| format!("f{i}")).collect::<Vec<_>>()), "f0, f1, f2, f3, f4, … (7 in all)");
    }

    #[test]
    fn untracked_files_read_as_new_file_patches() {
        assert_eq!(new_file_patch("a.txt", Some("x\ny")), "diff --git a/a.txt b/a.txt\nnew file mode 100644\n--- /dev/null\n+++ b/a.txt\n@@ -0,0 +1,2 @@\n+x\n+y\n\\ No newline at end of file\n");
        assert!(new_file_patch("b.bin", None).ends_with("Binary files /dev/null and b/b.bin differ\n"));
        assert_eq!(cut_patch("é".repeat(PATCH_MAX_BYTES)).0.len(), PATCH_MAX_BYTES);
    }

    /// The system's git in `dir`, without the user's configuration; panics when it fails.
    fn git(dir: &Path, args: &[&str]) {
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com", "-c", "commit.gpgSign=false", "-c", "core.autocrlf=false"])
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", null)
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[tokio::test]
    async fn a_merge_git_did_not_finish_is_undone_and_said_truthfully() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path();
        git(repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-q", "-m", "init"]);
        git(repo, &["checkout", "-q", "-b", "side"]);
        std::fs::write(repo.join("a.txt"), "side\n").unwrap();
        git(repo, &["commit", "-q", "-am", "side"]);
        git(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("a.txt"), "main\n").unwrap();
        git(repo, &["commit", "-q", "-am", "main"]);
        // A merge left half-done (as one stopped part-way leaves it).
        let _ = std::process::Command::new("git").arg("-C").arg(repo).args(["-c", "user.name=T", "-c", "user.email=t@x", "merge", "side"]).output();
        assert_eq!(busy(repo).await, Some("a merge"));
        let stopped = format!("git merge {TIMED_OUT} 300s and was stopped");
        let r = unfinished(repo, "merging", "side", &stopped).await;
        assert_eq!(r.outcome, ResolveOutcome::Blocked);
        assert!(r.message.contains("undid the half-done merge"), "{}", r.message);
        assert_eq!(busy(repo).await, None, "the merge was aborted");
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap().replace("\r\n", "\n"), "main\n");
        // A lock left behind: the checkout may be partly changed.
        let lock = repo.join(".git").join("index.lock");
        std::fs::write(&lock, "").unwrap();
        let r = unfinished(repo, "merging", "side", &stopped).await;
        assert!(r.message.contains("index.lock") && r.message.contains("may be partly changed"), "{}", r.message);
        std::fs::remove_file(&lock).unwrap();
        // Stopped with nothing left behind: still not "nothing was changed".
        let r = unfinished(repo, "merging", "side", &stopped).await;
        assert!(r.message.contains("may be partly changed") && !r.message.contains("Nothing was changed"), "{}", r.message);
        // Never started.
        let r = unfinished(repo, "merging", "side", "cannot run git: not found").await;
        assert!(r.message.contains("Nothing was changed"), "{}", r.message);
    }

    #[tokio::test]
    async fn remove_leaves_a_folder_that_is_not_codados_alone() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        // The user's own folder, named as an agent's worktree (a damaged or forged record).
        let theirs = t.path().join("mine");
        std::fs::create_dir_all(&theirs).unwrap();
        std::fs::write(theirs.join("work.txt"), "keep\n").unwrap();
        let wt = AgentWorktree { path: theirs.to_string_lossy().into_owned(), repo: repo.to_string_lossy().into_owned(), branch: "codado/x-1".into(), ..AgentWorktree::default() };
        let e = remove(&wt, true).await.unwrap_err();
        assert!(e.contains("not a worktree folder of codado's"), "{e}");
        assert!(theirs.join("work.txt").is_file());
        assert!(t.path().is_dir(), "its parent stays too");
    }

    #[test]
    fn only_folders_below_a_registered_root_are_ours() {
        let root = tempfile::tempdir().unwrap();
        let wt = root.path().join("repo-1234abcd").join("0badf00d");
        std::fs::create_dir_all(&wt).unwrap();
        assert!(!is_ours(&wt), "an unregistered root");
        register_root(root.path());
        assert!(is_ours(&wt));
        assert!(!is_ours(root.path()), "the root itself");
        assert!(!is_ours(&root.path().join("repo-1234abcd")), "a repository's folder");
        assert!(!is_ours(&wt.join("deeper")));
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(!is_ours(&elsewhere.path().join("a").join("b")));
    }

    #[test]
    fn slugs_and_roots() {
        assert_eq!(slug("Fix the retries: now!"), "fix-the-retries-now");
        assert_eq!(slug("  ✨ "), "agent");
        assert!(slug(&"x".repeat(100)).len() <= 32);
        assert_eq!(short_id().len(), 8);
        let root = default_root(Path::new("/home/a/.local/share/codado"));
        assert_eq!(root, Path::new("/home/a/.local/share/codado-worktrees"));
    }

    #[test]
    fn what_git_says_is_in_the_way() {
        let said = "error: Your local changes to the following files would be overwritten by merge:\n\tsrc/a.rs\n\tsrc/b.rs\nPlease commit your changes or stash them before you merge.\nAborting";
        assert_eq!(files_in_the_way(said), ["src/a.rs", "src/b.rs"]);
        let apply = "error: patch failed: src/a.rs:3\nerror: src/a.rs: patch does not apply\nerror: src/new.rs: already exists in working directory";
        assert_eq!(failed_patches(apply), ["src/a.rs", "src/new.rs"]);
        assert_eq!(describe_files(&["a".into(), "b".into()]), "2 uncommitted changes (a, b)");
        let many: Vec<String> = (0..7).map(|i| format!("f{i}")).collect();
        assert!(describe_files(&many).ends_with("f4, …)"));
    }
}
