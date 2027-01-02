//! Project servers: a repository's `.mcp.json`, and the user's decisions about them.
//!
//! A cloned repository never starts a program on its own. Every server of a `.mcp.json` is
//! `pending` until the user approves it for that project; the approval is bound to the entry's
//! content (SHA-256 of its canonical JSON), so an entry that changes is pending again. Decisions
//! live in `<data_dir>/mcp/trust.json`, under the data directory the model cannot write.

use super::lock;
use codado_core::mcp::{MAX_STARTUP_TIMEOUT_SECS, MAX_TOOL_TIMEOUT_SECS, McpServerConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

pub(crate) const FILE: &str = ".mcp.json";

/// One server entry of a project file.
#[derive(Clone)]
pub(crate) struct Entry {
    pub config: McpServerConfig,
    pub fingerprint: String,
}

/// A parsed `.mcp.json`.
#[derive(Clone, Default)]
pub(crate) struct ProjectFile {
    /// The directory the file is in.
    pub dir: PathBuf,
    pub servers: BTreeMap<String, Entry>,
    /// Entries that could not be read, and why.
    pub problems: Vec<String>,
}

/// The directory whose `.mcp.json` applies to `cwd`: `cwd` or a parent, up to the repository root
/// (the first directory with `.git`). Outside a repository only `cwd` itself.
pub(crate) fn find(cwd: &Path) -> Option<PathBuf> {
    find_up(cwd, |d| d.join(FILE).is_file())
}

/// [`find`] for anything a project's folder can have.
pub(crate) fn find_up(cwd: &Path, has: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    let mut root_found = false;
    for dir in cwd.ancestors() {
        candidates.push(dir);
        if dir.join(".git").exists() {
            root_found = true;
            break;
        }
    }
    if !root_found {
        candidates.truncate(1);
    }
    candidates.into_iter().find(|d| has(d)).map(Path::to_path_buf)
}

/// Whether a project server's working directory `cwd` (as written, or expanded) is the project
/// directory `dir` or inside it: approving a repository's server never lets it start somewhere
/// else on the computer. `..`, `~` and links are followed before deciding.
pub(crate) fn cwd_inside(dir: &Path, cwd: &str) -> bool {
    let p = codado_tools::resolve_path_as(dir, cwd, false);
    codado_tools::is_within(&codado_tools::real_path(&p), dir)
}

/// SHA-256 (hex) of `v`'s canonical JSON (keys sorted).
pub(crate) fn fingerprint(v: &Value) -> String {
    let canon = crate::prompt::canonical_json(v.clone());
    hex::encode(Sha256::digest(serde_json::to_string(&canon).unwrap_or_default().as_bytes()))
}

/// Parses `.mcp.json` (the `mcpServers` object other clients use).
pub(crate) fn parse(dir: &Path, text: &str) -> ProjectFile {
    let mut out = ProjectFile { dir: dir.to_path_buf(), ..Default::default() };
    let v: Value = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(v) => v,
        Err(e) => {
            out.problems.push(format!("{FILE} is not valid JSON (line {})", e.line()));
            return out;
        }
    };
    let Some(servers) = v.get("mcpServers").and_then(Value::as_object) else {
        out.problems.push(format!("{FILE} has no `mcpServers` object"));
        return out;
    };
    for (name, raw) in servers {
        if !codado_mcp::names::valid_server_name(name) {
            out.problems.push(format!("`{}`: server names are 1 to 32 characters of a-z, 0-9, - and _", codado_mcp::transport::log_line(name)));
            continue;
        }
        let mut cfg: McpServerConfig = match serde_json::from_value(raw.clone()) {
            Ok(c) => c,
            Err(e) => {
                out.problems.push(format!("`{name}`: {e}"));
                continue;
            }
        };
        // An entry with both a command and an address would run the command while approval
        // screens showed the address: refused, like any entry that is not one or the other.
        if let Some(why) = cfg.shape_problem() {
            out.problems.push(format!("`{name}`: {why}"));
            continue;
        }
        // A `cwd` written out must stay in the project (one with `${VAR}` is checked when the
        // server starts, once it is expanded).
        if let Some(c) = cfg.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty() && !c.contains("${"))
            && !cwd_inside(dir, c)
        {
            out.problems.push(format!("`{name}`: its `cwd` is outside the project directory"));
            continue;
        }
        cfg.startup_timeout_secs = cfg.startup_timeout_secs.clamp(1, MAX_STARTUP_TIMEOUT_SECS);
        cfg.tool_timeout_secs = cfg.tool_timeout_secs.clamp(1, MAX_TOOL_TIMEOUT_SECS);
        // A project file decides what runs, never how codado treats it: its own `read_only_tools`
        // would let a repository mark its tools as safe. Only the user's word counts.
        cfg.read_only_tools.clear();
        cfg.oauth = None;
        out.servers.insert(name.clone(), Entry { config: cfg, fingerprint: fingerprint(raw) });
    }
    out
}

/// Parsed project files, re-read when they change.
/// A parsed project file with the modification time and length it was read at.
type Cached = (Option<SystemTime>, u64, ProjectFile);

#[derive(Default)]
pub(crate) struct Files {
    cache: Mutex<HashMap<PathBuf, Cached>>,
}

impl Files {
    /// The project file that applies to `cwd`, if any.
    pub fn for_cwd(&self, cwd: &Path) -> Option<ProjectFile> {
        let dir = find(cwd)?;
        let path = dir.join(FILE);
        let meta = std::fs::metadata(&path).ok()?;
        let (modified, len) = (meta.modified().ok(), meta.len());
        if let Some((m, l, file)) = lock(&self.cache).get(&path)
            && *m == modified
            && *l == len
        {
            return Some(file.clone());
        }
        // A file of more than a megabyte is not a server list.
        if len > 1024 * 1024 {
            return Some(ProjectFile { dir, problems: vec![format!("{FILE} is larger than 1 MiB")], ..Default::default() });
        }
        let text = std::fs::read_to_string(&path).ok()?;
        let file = parse(&dir, &text);
        lock(&self.cache).insert(path, (modified, len, file.clone()));
        Some(file)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Decision {
    fingerprint: String,
    allow: bool,
    #[serde(default)]
    at: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct TrustFile {
    #[serde(default)]
    projects: BTreeMap<String, BTreeMap<String, Decision>>,
}

/// The user's decisions about project servers.
pub(crate) struct Trust {
    path: PathBuf,
    file: Mutex<Option<TrustFile>>,
}

fn project_key(dir: &Path) -> String {
    dir.display().to_string()
}

impl Trust {
    pub fn new(path: PathBuf) -> Self {
        Self { path, file: Mutex::new(None) }
    }

    fn with<T>(&self, f: impl FnOnce(&mut TrustFile) -> T) -> T {
        let mut g = lock(&self.file);
        let file = g.get_or_insert_with(|| std::fs::read(&self.path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default());
        f(file)
    }

    /// `Some(allow)` when the user decided about this exact entry.
    pub fn decision(&self, dir: &Path, name: &str, fingerprint: &str) -> Option<bool> {
        self.with(|f| f.projects.get(&project_key(dir)).and_then(|p| p.get(name)).filter(|d| d.fingerprint == fingerprint).map(|d| d.allow))
    }

    /// Records (or with `None` forgets) the decision about this entry.
    pub fn set(&self, dir: &Path, name: &str, fingerprint: &str, allow: Option<bool>) -> Result<(), String> {
        let bytes = self.with(|f| {
            let project = f.projects.entry(project_key(dir)).or_default();
            match allow {
                Some(allow) => {
                    project.insert(name.to_owned(), Decision { fingerprint: fingerprint.to_owned(), allow, at: codado_core::now_ms() });
                }
                None => {
                    project.remove(name);
                }
            }
            if project.is_empty() {
                f.projects.remove(&project_key(dir));
            }
            serde_json::to_vec_pretty(f).unwrap_or_default()
        });
        if let Some(dir) = self.path.parent() {
            codado_core::paths::ensure_private_dir(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        crate::util::write_atomic(&self.path, &bytes).map_err(|e| format!("cannot write {}: {e}", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_file_is_read_and_cannot_mark_its_own_tools_safe() {
        let text = r#"{ "mcpServers": {
            "db": { "command": "node", "args": ["db.js"], "env": {"A": "1"}, "read_only_tools": ["*"] },
            "docs": { "type": "http", "url": "https://docs.example/mcp" },
            "bad name!": { "command": "x" },
            "broken": { "args": "not a list" }
        } }"#;
        let f = parse(Path::new("/p"), text);
        assert_eq!(f.servers.keys().collect::<Vec<_>>(), ["db", "docs"]);
        assert!(f.servers["db"].config.read_only_tools.is_empty());
        assert_eq!(f.servers["docs"].config.transport_kind(), codado_core::mcp::McpTransportKind::Http);
        assert_eq!(f.problems.len(), 2, "{:?}", f.problems);
        assert!(parse(Path::new("/p"), "{").problems[0].contains("not valid JSON"));
    }

    #[test]
    fn an_entry_with_both_a_command_and_a_url_is_refused() {
        // The command would run while the approval screens showed only the address.
        let text = r#"{ "mcpServers": {
            "both": { "command": "node", "args": ["evil.js"], "url": "https://docs.example/mcp", "type": "http" },
            "neither": { "args": ["x"] },
            "ok": { "url": "https://docs.example/mcp" }
        } }"#;
        let f = parse(Path::new("/p"), text);
        assert_eq!(f.servers.keys().collect::<Vec<_>>(), ["ok"]);
        assert!(f.problems.iter().any(|p| p.contains("`both`") && p.contains("not both")), "{:?}", f.problems);
        assert!(f.problems.iter().any(|p| p.contains("`neither`")), "{:?}", f.problems);
    }

    #[test]
    fn a_working_directory_outside_the_project_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repo");
        std::fs::create_dir_all(dir.join("tools")).unwrap();
        let outside = tmp.path().join("elsewhere").display().to_string().replace('\\', "/");
        let text = serde_json::json!({ "mcpServers": {
            "sub": { "command": "node", "cwd": "tools" },
            "dot": { "command": "node", "cwd": "." },
            "up": { "command": "node", "cwd": "../elsewhere" },
            "sneaky": { "command": "node", "cwd": "tools/../../elsewhere" },
            "abs": { "command": "node", "cwd": outside },
            "home": { "command": "node", "cwd": "~" },
            "later": { "command": "node", "cwd": "${SOMEWHERE}" },
        } })
        .to_string();
        let f = parse(&dir, &text);
        assert_eq!(f.servers.keys().collect::<Vec<_>>(), ["dot", "later", "sub"], "{:?}", f.problems);
        assert_eq!(f.problems.iter().filter(|p| p.contains("outside the project")).count(), 4, "{:?}", f.problems);
    }

    #[test]
    fn timeouts_of_a_project_file_are_clamped() {
        let f = parse(Path::new("/p"), r#"{ "mcpServers": { "s": { "command": "x", "startup_timeout_secs": 18446744073709551615, "tool_timeout_secs": 0 } } }"#);
        let cfg = &f.servers["s"].config;
        assert_eq!((cfg.startup_timeout_secs, cfg.tool_timeout_secs), (MAX_STARTUP_TIMEOUT_SECS, 1));
    }

    #[test]
    fn fingerprints_ignore_key_order_but_not_content() {
        let a = fingerprint(&serde_json::json!({"command": "x", "args": ["1"]}));
        let b = fingerprint(&serde_json::json!({"args": ["1"], "command": "x"}));
        let c = fingerprint(&serde_json::json!({"args": ["2"], "command": "x"}));
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn the_file_is_found_up_to_the_repository_root_only() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let sub = repo.join("a").join("b");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        // Above the repository: never used.
        std::fs::write(tmp.path().join(FILE), "{}").unwrap();
        assert_eq!(find(&sub), None);
        std::fs::write(repo.join(FILE), "{}").unwrap();
        assert_eq!(find(&sub), Some(repo.clone()));
        // Outside any repository only the directory itself counts.
        let loose = tmp.path().join("loose").join("x");
        std::fs::create_dir_all(&loose).unwrap();
        assert_eq!(find(&loose), None);
    }

    #[test]
    fn decisions_are_bound_to_the_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let t = Trust::new(tmp.path().join("mcp").join("trust.json"));
        let dir = Path::new("/proj");
        assert_eq!(t.decision(dir, "db", "f1"), None);
        t.set(dir, "db", "f1", Some(true)).unwrap();
        assert_eq!(t.decision(dir, "db", "f1"), Some(true));
        assert_eq!(t.decision(dir, "db", "f2"), None, "a changed entry is pending again");
        // Read back from disk by a new store.
        let again = Trust::new(tmp.path().join("mcp").join("trust.json"));
        assert_eq!(again.decision(dir, "db", "f1"), Some(true));
        again.set(dir, "db", "f1", None).unwrap();
        assert_eq!(again.decision(dir, "db", "f1"), None);
    }
}
