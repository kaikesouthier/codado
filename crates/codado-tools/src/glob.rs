//! `glob` tool: find files by name pattern, newest first.

use crate::access::{WalkFilter, network_path_error};
use crate::args::{normalize_args, parse_args};
use crate::fsutil::{display_relative, not_found_message};
use crate::grep::{walk_builder, walk_share};
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkState;
use serde::Deserialize;
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};
use tokio_util::sync::CancellationToken;

pub struct GlobTool;

#[derive(Deserialize)]
struct GlobArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    include_ignored: bool,
}

const ALIASES: &[(&str, &str)] = &[
    ("glob", "pattern"),
    ("name", "pattern"),
    ("file_pattern", "pattern"),
    ("dir", "path"),
    ("directory", "path"),
    ("root", "path"),
    ("no_ignore", "include_ignored"),
    ("all", "include_ignored"),
];

/// Longest a search that found nothing looks among the ignored files for a hint. Build output and
/// installed packages are most of many projects, and the hint is only a courtesy.
const IGNORED_HINT_TIME: Duration = Duration::from_millis(700);

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "pattern": {"type": "string", "description": "Glob such as `**/*.rs`, `src/**/mod.rs`, `*.{json,toml}`; `*` does not cross `/`, `**` does"},
            "path": {"type": "string", "description": "Directory to search (default: the working directory)"},
            "include_ignored": {"type": "boolean", "default": false, "description": "Also return files excluded by .gitignore (e.g. build output)"}
        },
        "required": ["pattern"],
        "additionalProperties": false
    })
}

#[async_trait]
impl Tool for GlobTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "glob".to_owned(),
            description: "Find files whose path matches a glob pattern, e.g. `**/*.rs`, `src/**/*.test.ts`, \
                `**/Cargo.toml`. `*` matches within one directory level and `**` across levels; a pattern \
                without `/` that matches nothing at the top level is retried as `**/pattern`. Returns paths \
                relative to the searched directory, most recently modified first, at most 1000. Respects \
                .gitignore unless include_ignored is true; .git is always skipped. Use grep to search \
                file contents."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let args = parsed(input)?;
        Some(match args.path.as_deref() {
            Some(p) => format!("{} in {p}", args.pattern),
            None => args.pattern,
        })
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let root = ctx.resolve(parsed(input).and_then(|a| a.path).as_deref().unwrap_or("."));
        PermissionInfo {
            title: format!("Find files: {}", self.title(input).unwrap_or_default()),
            detail: root.display().to_string(),
            pattern: Some(root.display().to_string()),
        }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<GlobArgs>("glob", input, &schema(), ALIASES)
    }

    /// The searched directory and, for a pattern with a literal absolute prefix, the directory
    /// that prefix names (which is where the walk really starts).
    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        let args = parsed(input)?;
        let root = ctx.resolve(args.path.as_deref().unwrap_or("."));
        let (base, _) = split_pattern(&root, &args.pattern, crate::shell::uses_msys_paths(&ctx.shell));
        let mut out = vec![root];
        if out[0] != base {
            out.push(base);
        }
        Some(out)
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: GlobArgs = match parse_args("glob", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let root = ctx.resolve(args.path.as_deref().unwrap_or("."));
        let msys = crate::shell::uses_msys_paths(&ctx.shell);
        let (base, _) = split_pattern(&root, &args.pattern, msys);
        if let Some(bad) = [&root, &base].into_iter().find(|p| crate::is_network_path(p)) {
            return ToolOutput::error(network_path_error(bad));
        }
        let cwd = ctx.cwd.clone();
        let cancel = ctx.cancel.clone();
        let max = ctx.limits.glob_max_results.max(1);
        let filter = ctx.policy.walk_filter();
        match tokio::task::spawn_blocking(move || glob_blocking(&args, &root, &cwd, max, msys, &cancel, filter)).await {
            Ok(out) => out,
            Err(e) => ToolOutput::error(format!("Error: glob failed unexpectedly: {e}")),
        }
    }
}

/// The call's arguments as `run` reads them, or `None` when they are not valid.
fn parsed(input: &Value) -> Option<GlobArgs> {
    parse_args::<GlobArgs>("glob", input.clone(), &schema(), ALIASES).ok()
}

fn has_glob_meta(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

/// Splits a pattern into its literal leading directories and the glob remainder.
/// Absolute patterns (`C:/x/**/*.rs`, `/x/**`) take their literal prefix as the root; `msys`
/// resolves that prefix the way Git Bash does (see [`crate::ToolCtx::resolve`]).
fn split_pattern(root: &Path, pattern: &str, msys: bool) -> (PathBuf, String) {
    let pat = if cfg!(windows) { pattern.replace('\\', "/") } else { pattern.to_owned() };
    let mut pat = pat.trim().trim_start_matches("./").to_owned();
    if pat.ends_with('/') {
        pat.push_str("**");
    }
    let parts: Vec<&str> = pat.split('/').collect();
    let mut literal = Vec::new();
    for part in &parts[..parts.len().saturating_sub(1)] {
        if has_glob_meta(part) {
            break;
        }
        literal.push(*part);
    }
    if literal.is_empty() {
        return (root.to_path_buf(), pat);
    }
    let rest = parts[literal.len()..].join("/");
    let prefix = literal.join("/");
    let base = if prefix.is_empty() {
        PathBuf::from("/")
    } else if cfg!(windows) && prefix.ends_with(':') {
        PathBuf::from(format!("{prefix}\\"))
    } else {
        crate::ctx::resolve_path_as(root, &prefix, msys)
    };
    (base, rest)
}

fn compile(pattern: &str) -> Result<GlobMatcher, String> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .case_insensitive(cfg!(windows))
        .backslash_escape(!cfg!(windows))
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| format!("Error: invalid glob `{pattern}`: {e}"))
}

struct Found {
    total: usize,
    newest: Vec<(SystemTime, String)>,
}

fn search(
    base: &Path,
    matcher: &GlobMatcher,
    display_base: &Path,
    include_ignored: bool,
    max: usize,
    cancel: &CancellationToken,
    filter: &WalkFilter,
) -> Found {
    let heap: Mutex<BinaryHeap<Reverse<(SystemTime, String)>>> = Mutex::new(BinaryHeap::new());
    let total = AtomicUsize::new(0);
    let mut wb = walk_builder(base, true, include_ignored, filter.clone());
    let share = walk_share();
    wb.threads(share.threads);
    wb.build_parallel().run(|| {
        let heap = &heap;
        let total = &total;
        Box::new(move |entry| {
            if cancel.is_cancelled() {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else { return WalkState::Continue };
            if !entry.file_type().is_some_and(|t| t.is_file() || t.is_symlink()) {
                return WalkState::Continue;
            }
            let Ok(rel) = entry.path().strip_prefix(base) else { return WalkState::Continue };
            if !matcher.is_match(rel) {
                return WalkState::Continue;
            }
            total.fetch_add(1, Ordering::Relaxed);
            let mtime = entry.metadata().ok().and_then(|m| m.modified().ok()).unwrap_or(SystemTime::UNIX_EPOCH);
            let display = display_relative(entry.path(), display_base);
            let mut h = heap.lock().unwrap_or_else(|p| p.into_inner());
            h.push(Reverse((mtime, display)));
            if h.len() > max {
                h.pop();
            }
            WalkState::Continue
        })
    });
    let mut newest: Vec<(SystemTime, String)> =
        heap.into_inner().unwrap_or_else(|p| p.into_inner()).into_iter().map(|Reverse(x)| x).collect();
    newest.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Found { total: total.into_inner(), newest }
}

fn glob_blocking(
    args: &GlobArgs,
    root: &Path,
    cwd: &Path,
    max: usize,
    msys: bool,
    cancel: &CancellationToken,
    filter: WalkFilter,
) -> ToolOutput {
    if args.pattern.trim().is_empty() {
        return ToolOutput::error("Error: `pattern` is empty.");
    }
    if !root.is_dir() {
        if root.exists() {
            return ToolOutput::error(format!("Error: {} is a file, not a directory.", root.display()));
        }
        return ToolOutput::error(not_found_message(root));
    }
    let (base, rest) = split_pattern(root, &args.pattern, msys);
    let display_base: PathBuf = if base.starts_with(root) { root.to_path_buf() } else { base.clone() };
    if !base.is_dir() {
        return ToolOutput::ok(format!(
            "No files found: directory {} does not exist.",
            base.display()
        ));
    }
    let matcher = match compile(&rest) {
        Ok(m) => m,
        Err(e) => return ToolOutput::error(e),
    };
    let mut found = search(&base, &matcher, &display_base, args.include_ignored, max, cancel, &filter);
    let mut note = String::new();
    if found.total == 0 && !rest.contains('/') && !rest.starts_with("**") {
        let retry = format!("**/{rest}");
        if let Ok(m) = compile(&retry) {
            let again = search(&base, &m, &display_base, args.include_ignored, max, cancel, &filter);
            if again.total > 0 {
                note = format!("(no match for `{}` at the top level; showing matches for `{retry}`)\n", args.pattern);
                found = again;
            }
        }
    }
    if cancel.is_cancelled() {
        return ToolOutput::error("Error: glob cancelled.");
    }
    if found.total == 0 {
        let mut msg = format!("No files found matching `{}` in {}.", args.pattern, base.display());
        if !args.include_ignored {
            let anywhere = if rest.contains('/') || rest.starts_with("**") { None } else { compile(&format!("**/{rest}")).ok() };
            let ignored = count_ignored_matches(&base, anywhere.as_ref().unwrap_or(&matcher), cancel, &filter);
            if ignored > 0 {
                let _ = write!(msg, " {ignored} file(s) excluded by .gitignore match; set include_ignored=true to see them.");
            }
        }
        if let Some(note) = filter.note() {
            let _ = write!(msg, "\n[{note}]");
        }
        return ToolOutput::ok(msg).with_metadata(json!({"count": 0}));
    }
    let mut out = String::new();
    if display_base != cwd {
        let _ = writeln!(out, "(paths are relative to {})", display_base.display());
    }
    out.push_str(&note);
    for (_, p) in &found.newest {
        out.push_str(p);
        out.push('\n');
    }
    if let Some(note) = filter.note() {
        let _ = writeln!(out, "\n[{note}]");
    }
    let truncated = found.total > found.newest.len();
    if truncated {
        let _ = writeln!(
            out,
            "\n[showing the {} most recently modified of {} matches; use a more specific pattern or path]",
            found.newest.len(),
            found.total
        );
    }
    let mut result = ToolOutput::ok(out.trim_end().to_owned()).with_metadata(json!({
        "count": found.total,
        "shown": found.newest.len(),
    }));
    result.truncated = truncated;
    result
}

fn count_ignored_matches(base: &Path, matcher: &GlobMatcher, cancel: &CancellationToken, filter: &WalkFilter) -> usize {
    let n = AtomicUsize::new(0);
    let until = Instant::now() + IGNORED_HINT_TIME;
    let mut wb = walk_builder(base, true, true, filter.clone());
    let share = walk_share();
    wb.threads(share.threads);
    wb.build_parallel().run(|| {
        let n = &n;
        Box::new(move |entry| {
            if cancel.is_cancelled() || Instant::now() > until {
                return WalkState::Quit;
            }
            if let Ok(entry) = entry
                && entry.file_type().is_some_and(|t| t.is_file())
                && let Ok(rel) = entry.path().strip_prefix(base)
                && matcher.is_match(rel)
            {
                n.fetch_add(1, Ordering::Relaxed);
            }
            WalkState::Continue
        })
    });
    n.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_prefix_split() {
        let root = Path::new("root");
        assert_eq!(split_pattern(root, "**/*.rs", false), (root.to_path_buf(), "**/*.rs".to_owned()));
        assert_eq!(split_pattern(root, "src/**/*.rs", false), (root.join("src"), "**/*.rs".to_owned()));
        assert_eq!(split_pattern(root, "./src/a/*.rs", false), (root.join("src").join("a"), "*.rs".to_owned()));
        assert_eq!(split_pattern(root, "*.rs", false), (root.to_path_buf(), "*.rs".to_owned()));
        #[cfg(windows)]
        {
            assert_eq!(split_pattern(root, r"C:\x\**\*.rs", false), (PathBuf::from(r"C:\x"), "**/*.rs".to_owned()));
            let tmp = crate::fsutil::normalize_lexically(&std::env::temp_dir());
            assert_eq!(split_pattern(root, "/tmp/**/*.log", true), (tmp, "**/*.log".to_owned()));
        }
        #[cfg(unix)]
        assert_eq!(split_pattern(root, "/x/**/*.rs", false), (PathBuf::from("/x"), "**/*.rs".to_owned()));
    }

    #[test]
    fn star_does_not_cross_directories() {
        let m = compile("*.rs").unwrap();
        assert!(m.is_match("a.rs"));
        assert!(!m.is_match("src/a.rs"));
        let m = compile("**/*.rs").unwrap();
        assert!(m.is_match("a.rs"));
        assert!(m.is_match("src/deep/a.rs"));
    }
}
