//! `list` tool: a compact directory tree.

use crate::access::{WalkFilter, network_path_error};
use crate::args::{normalize_args, parse_args};
use crate::fsutil::not_found_message;
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

pub struct ListTool;

#[derive(Deserialize)]
struct ListArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    depth: Option<i64>,
}

const ALIASES: &[(&str, &str)] =
    &[("dir", "path"), ("directory", "path"), ("dir_path", "path"), ("max_depth", "depth"), ("level", "depth")];

/// Directories never descended into (shown with a marker instead).
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", ".hg", ".svn", "__pycache__", ".venv", ".mypy_cache"];
/// Entries shown at most.
const MAX_ENTRIES: usize = 500;
const MAX_DEPTH: usize = 10;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "Directory to list (default: the working directory)"},
            "depth": {"type": "integer", "minimum": 1, "maximum": 10, "description": "How many levels deep to list (default 2)"}
        },
        "additionalProperties": false
    })
}

#[async_trait]
impl Tool for ListTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list".to_owned(),
            description: "List a directory as an indented tree (directories first, marked with a trailing /), \
                default depth 2. Skips .gitignored entries and does not descend into .git, node_modules, \
                target and similar directories. Large trees are cut at 500 entries, keeping the shallow \
                levels; directories whose contents are not shown carry an entry count. Use glob to find \
                files by pattern."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        Some(parsed(input).and_then(|a| a.path).unwrap_or_else(|| ".".to_owned()))
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let root = ctx.resolve(parsed(input).and_then(|a| a.path).as_deref().unwrap_or("."));
        PermissionInfo {
            title: format!("List {}", root.display()),
            detail: root.display().to_string(),
            pattern: Some(root.display().to_string()),
        }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<ListArgs>("list", input, &schema(), ALIASES)
    }

    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        let args = parsed(input)?;
        Some(vec![ctx.resolve(args.path.as_deref().unwrap_or("."))])
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: ListArgs = match parse_args("list", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let root = ctx.resolve(args.path.as_deref().unwrap_or("."));
        if crate::is_network_path(&root) {
            return ToolOutput::error(network_path_error(&root));
        }
        let depth = args.depth.unwrap_or(2).clamp(1, MAX_DEPTH as i64) as usize;
        let cancel = ctx.cancel.clone();
        let filter = ctx.policy.walk_filter();
        match tokio::task::spawn_blocking(move || list_blocking(&root, depth, &cancel, &filter)).await {
            Ok(out) => out,
            Err(e) => ToolOutput::error(format!("Error: list failed unexpectedly: {e}")),
        }
    }
}

/// The call's arguments as `run` reads them, or `None` when they are not valid.
fn parsed(input: &Value) -> Option<ListArgs> {
    parse_args::<ListArgs>("list", input.clone(), &schema(), ALIASES).ok()
}

struct Entry {
    name: String,
    path: PathBuf,
    depth: usize,
    is_dir: bool,
    is_link: bool,
    skipped: bool,
}

fn list_blocking(root: &Path, depth: usize, cancel: &CancellationToken, filter: &WalkFilter) -> ToolOutput {
    match std::fs::metadata(root) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return ToolOutput::error(format!(
                "Error: {} is a file, not a directory. Use read to see its content.",
                root.display()
            ));
        }
        Err(_) => return ToolOutput::error(not_found_message(root)),
    }
    let skipped: Arc<Mutex<Vec<(PathBuf, usize)>>> = Arc::new(Mutex::new(Vec::new()));
    let skipped_w = skipped.clone();
    let walk_filter = filter.clone();
    let mut wb = ignore::WalkBuilder::new(root);
    wb.hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .parents(true)
        .require_git(false)
        .follow_links(false)
        .max_depth(Some(depth))
        .filter_entry(move |e| {
            let is_dir = e.file_type().is_some_and(|t| t.is_dir());
            if e.depth() > 0 && !is_dir && walk_filter.skips(e.path(), false) {
                // A secret-named file: left out, and counted in the note at the end.
                return false;
            }
            let skip = e.depth() > 0
                && is_dir
                && (SKIP_DIRS.contains(&e.file_name().to_string_lossy().as_ref()) || walk_filter.skips(e.path(), true));
            if skip {
                skipped_w.lock().unwrap_or_else(|p| p.into_inner()).push((e.path().to_path_buf(), e.depth()));
            }
            !skip
        });
    let mut entries: Vec<Entry> = Vec::new();
    for item in wb.build() {
        if cancel.is_cancelled() {
            return ToolOutput::error("Error: list cancelled.");
        }
        let Ok(e) = item else { continue };
        if e.depth() == 0 {
            continue;
        }
        let ft = e.file_type();
        entries.push(Entry {
            name: e.file_name().to_string_lossy().into_owned(),
            path: e.path().to_path_buf(),
            depth: e.depth(),
            is_dir: ft.is_some_and(|t| t.is_dir()),
            is_link: e.path_is_symlink(),
            skipped: false,
        });
        if entries.len() > 200_000 {
            break;
        }
    }
    for (path, d) in skipped.lock().unwrap_or_else(|p| p.into_inner()).drain(..) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        entries.push(Entry { name, path, depth: d, is_dir: true, is_link: false, skipped: true });
    }

    // Keep complete levels while they fit in the budget.
    let mut per_depth = vec![0usize; depth + 2];
    for e in &entries {
        per_depth[e.depth] += 1;
    }
    let mut shown_depth = 0;
    let mut cumulative = 0;
    for (d, &n) in per_depth.iter().enumerate().skip(1) {
        if n == 0 {
            continue;
        }
        if cumulative + n > MAX_ENTRIES {
            break;
        }
        cumulative += n;
        shown_depth = d;
    }
    let level_cut = shown_depth < depth && per_depth.iter().skip(shown_depth + 1).any(|&n| n > 0);

    let mut children: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    let mut child_counts: HashMap<PathBuf, usize> = HashMap::new();
    for (i, e) in entries.iter().enumerate() {
        let parent = e.path.parent().map(Path::to_path_buf).unwrap_or_default();
        *child_counts.entry(parent.clone()).or_default() += 1;
        children.entry(parent).or_default().push(i);
    }
    for list in children.values_mut() {
        list.sort_by(|&a, &b| {
            let (ea, eb) = (&entries[a], &entries[b]);
            eb.is_dir.cmp(&ea.is_dir).then_with(|| ea.name.to_lowercase().cmp(&eb.name.to_lowercase()))
        });
    }

    let mut out = String::new();
    let root_display = root.display().to_string();
    let sep = std::path::MAIN_SEPARATOR;
    if root_display.ends_with(sep) {
        let _ = writeln!(out, "{root_display}");
    } else {
        let _ = writeln!(out, "{root_display}{sep}");
    }
    let mut dirs = 0usize;
    let mut files = 0usize;
    let mut printed = 0usize;
    let mut omitted_top = 0usize;
    let mut stack: Vec<usize> = Vec::new();
    if let Some(top) = children.get(root) {
        stack.extend(top.iter().rev());
    }
    // Depth-first; levels deeper than `shown_depth` collapse into entry counts, and when even the
    // first level is over budget it is cut at MAX_ENTRIES.
    while let Some(i) = stack.pop() {
        let e = &entries[i];
        if shown_depth == 0 && printed >= MAX_ENTRIES {
            omitted_top += 1;
            continue;
        }
        let indent = "  ".repeat(e.depth);
        if e.is_dir {
            dirs += 1;
            let mut line = format!("{indent}{}/", e.name);
            if e.skipped {
                line.push_str(" (not listed)");
            } else {
                if e.depth < shown_depth {
                    if let Some(list) = children.get(&e.path) {
                        stack.extend(list.iter().rev());
                    }
                } else {
                    let n = if e.depth >= depth {
                        count_dir(&e.path)
                    } else {
                        Some(child_counts.get(&e.path).copied().unwrap_or(0))
                    };
                    match n {
                        Some(0) => line.push_str(" (empty)"),
                        Some(1) => line.push_str(" (1 entry)"),
                        Some(n) if n >= 1000 => line.push_str(" (1000+ entries)"),
                        Some(n) => {
                            let _ = write!(line, " ({n} entries)");
                        }
                        None => {}
                    }
                }
            }
            out.push_str(&line);
        } else {
            files += 1;
            out.push_str(&indent);
            out.push_str(&e.name);
            if e.is_link {
                out.push('@');
            }
        }
        out.push('\n');
        printed += 1;
    }
    if omitted_top > 0 {
        let _ = writeln!(out, "  ... {omitted_top} more entries not shown");
    }
    if entries.is_empty() {
        out.push_str("  (empty directory)\n");
    }
    let _ = write!(out, "{dirs} directories, {files} files");
    if level_cut {
        let _ = write!(out, " (deeper levels omitted to stay under {MAX_ENTRIES} entries; list a subdirectory to see more)");
    }
    if let Some(note) = filter.note() {
        let _ = write!(out, "\n[{note}]");
    }
    ToolOutput::ok(out).with_metadata(json!({"directories": dirs, "files": files, "depth": depth}))
}

/// Entries directly inside `dir` (stops counting at 1000).
fn count_dir(dir: &Path) -> Option<usize> {
    let rd = std::fs::read_dir(dir).ok()?;
    Some(rd.take(1000).count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_lists_dirs_first_and_skips() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/inner")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();
        std::fs::write(root.join("src/inner/deep.rs"), "").unwrap();
        std::fs::write(root.join("Cargo.toml"), "").unwrap();
        std::fs::write(root.join("a.txt"), "").unwrap();
        let out = list_blocking(root, 2, &CancellationToken::new(), &crate::ToolPolicy::default().walk_filter());
        assert!(!out.is_error, "{}", out.content);
        let lines: Vec<&str> = out.content.lines().collect();
        assert_eq!(lines[1], "  node_modules/ (not listed)");
        assert_eq!(lines[2], "  src/");
        assert_eq!(lines[3], "    inner/ (1 entry)");
        assert_eq!(lines[4], "    main.rs");
        assert_eq!(lines[5], "  a.txt");
        assert_eq!(lines[6], "  Cargo.toml");
        assert!(out.content.ends_with("3 directories, 3 files"), "{}", out.content);
    }
}
