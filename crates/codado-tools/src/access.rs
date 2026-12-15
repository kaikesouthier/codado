//! Which locations tools may open, list or change without the user being asked.
//!
//! One module answers every "is this path sensitive?" question, for the permission layer in the
//! daemon and for the tools themselves (the search and listing tools skip what it names):
//!
//! * [`real_path`] and [`is_within`]: the symlink-aware path comparison used for workspace checks;
//! * [`is_network_path`]: Windows network (UNC) and device paths, which are never touched
//!   without a prompt because opening them contacts another machine or a device;
//! * [`is_secret_file`]: files that commonly hold credentials, judged by their names;
//! * [`ToolPolicy`]: protected locations (credential stores, codado's own data and configuration)
//!   and what a write must never do silently ([`ToolPolicy::write_protection`]).
//!
//! Paths given to the classifiers are expected to be resolved already (see
//! [`crate::ToolCtx::resolve`]) and, for existing files, to have gone through [`real_path`] so a
//! symlink or junction cannot hide what it points at.

use crate::ToolCtx;
use codado_core::config::{GitConfig, WebfetchConfig};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// `[git]` settings shared by every clone of a [`ToolPolicy`]: a change made with
/// [`GitSettings::set`] applies to the next call of every session.
#[derive(Clone, Debug, Default)]
pub struct GitSettings(Arc<std::sync::RwLock<GitConfig>>);

impl GitSettings {
    pub fn new(config: GitConfig) -> Self {
        Self(Arc::new(std::sync::RwLock::new(config)))
    }

    pub fn get(&self) -> GitConfig {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, config: GitConfig) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = config;
    }
}

/// Policy a tool run carries next to its working directory: locations that need protection and the
/// `webfetch` destination settings. The defaults protect the usual credential stores in the home
/// directory; the daemon adds codado's own data and configuration directories.
#[derive(Clone, Debug, Default)]
pub struct ToolPolicy {
    /// Extra protected locations (files or directories): codado's data and configuration
    /// directories and the `.env` file. Nothing below them is listed, searched or opened silently.
    pub protected: Vec<PathBuf>,
    /// `webfetch` settings (enabled, private hosts it may reach, proxy use).
    pub webfetch: WebfetchConfig,
    /// Where the shell tool keeps the full output of truncated commands, one directory per
    /// session (`<data dir>/outputs`), when the daemon provides one. It lies inside the protected
    /// data directory, but *reading* it is not protected: the tool itself points the model at
    /// these files, and they hold output the model already received in part. Writing there is
    /// still protected.
    pub saved_outputs: Option<PathBuf>,
    /// `[git] trusted_dirs`: the folders where the `git` tool may run `status` and `diff`, which
    /// read the working tree and so may run programs a repository's configuration names (see
    /// [`crate::gitcmd::is_trusted`]). Shared by every session (the daemon updates it when the
    /// settings change). Empty (nothing trusted) unless the daemon sets it.
    pub git: GitSettings,
    /// `web_search`: the user's settings and keys, shared by every session (the daemon updates it
    /// when they change), plus which engines are resting and recent answers.
    pub search: crate::SearchRuntime,
    /// `[desktop]` settings for the `desktop` tool, shared by every session (the daemon updates
    /// them when the user turns the tool on or off). Off unless the daemon sets them.
    pub desktop: crate::DesktopSettings,
    /// `[browser]` settings, solving keys and where the `browser` tool keeps its profile and
    /// saved logins, shared by every session (the daemon updates them). Off unless the daemon
    /// sets them.
    pub browser: crate::BrowserSettings,
}

impl ToolPolicy {
    pub fn new(protected: impl IntoIterator<Item = PathBuf>, webfetch: WebfetchConfig) -> Self {
        Self { protected: protected.into_iter().collect(), webfetch, saved_outputs: None, git: GitSettings::default(), search: crate::SearchRuntime::default(), desktop: crate::DesktopSettings::default(), browser: crate::BrowserSettings::default() }
    }

    /// The same policy with the desktop settings set (see [`ToolPolicy::desktop`]).
    pub fn with_desktop(mut self, desktop: crate::DesktopSettings) -> Self {
        self.desktop = desktop;
        self
    }

    /// The same policy with the browser settings set (see [`ToolPolicy::browser`]).
    pub fn with_browser(mut self, browser: crate::BrowserSettings) -> Self {
        self.browser = browser;
        self
    }

    /// The same policy with the search runtime set (see [`ToolPolicy::search`]).
    pub fn with_search(mut self, search: crate::SearchRuntime) -> Self {
        self.search = search;
        self
    }

    /// The same policy with the git trust list set (see [`ToolPolicy::git`]).
    pub fn with_git(mut self, git: GitConfig) -> Self {
        self.git = GitSettings::new(git);
        self
    }

    /// The same policy with the directory of saved shell outputs set (see
    /// [`ToolPolicy::saved_outputs`]).
    pub fn with_saved_outputs(mut self, dir: impl Into<PathBuf>) -> Self {
        self.saved_outputs = Some(dir.into());
        self
    }

    /// Why reading, listing or searching `path` needs the user's say-so: it is a secret-named
    /// file, or it lies in a protected location. `None` for ordinary files.
    pub fn read_sensitivity(&self, path: &Path) -> Option<String> {
        self.sensitivity(path, false)
    }

    /// Why a write or edit of `path` must always be shown to the user, even inside the workspace:
    /// files that git, editors, CI systems or the shell run or trust later, files that hold
    /// credentials, and codado's own state. `None` for ordinary files.
    pub fn write_protection(&self, path: &Path) -> Option<String> {
        if let Some(why) = self.sensitivity(path, true) {
            return Some(why);
        }
        protected_name(path)
    }

    /// `strict` ignores the exemption for saved shell outputs (writes get none).
    fn sensitivity(&self, path: &Path, strict: bool) -> Option<String> {
        if is_secret_file(path) {
            return Some("may contain secrets".to_owned());
        }
        let comps = comparable(path);
        // A path that still has `..` in it is not trusted to lie where it seems to: no exemption.
        let strict = strict || path.components().any(|c| matches!(c, Component::ParentDir));
        self.roots(strict).containing(&comps).map(|what| format!("is in a protected location ({what})"))
    }

    /// A filter for walking tools (grep, glob, list): skips secret-named files and protected
    /// directories, and counts what it skipped.
    pub fn walk_filter(&self) -> WalkFilter {
        WalkFilter { roots: Arc::new(self.roots(false)), skipped_files: Arc::default(), skipped_dirs: Arc::default() }
    }

    fn roots(&self, strict: bool) -> Roots {
        let mut dirs: Vec<(Vec<String>, String)> = Vec::new();
        let mut add = |p: PathBuf, label: String| dirs.push((comparable(&real_path(&p)), label));
        if let Some(home) = home_dir() {
            let rel = CREDENTIAL_STORES;
            let home_real = real_path(&home);
            for r in rel {
                let mut p = home_real.clone();
                for part in r.split('/') {
                    p.push(part);
                }
                add(p, (*r).to_owned());
            }
        }
        let mut literal = Vec::new();
        for p in &self.protected {
            if p.as_os_str().is_empty() {
                continue;
            }
            add(p.clone(), p.display().to_string());
            // Also by its literal path: where a folder is redirected (MSIX packages virtualize
            // %APPDATA%), the real path of the protected entry and of the path asked about can
            // differ, and either spelling must count.
            if p.is_absolute() {
                literal.push((comparable(p), p.display().to_string()));
            }
        }
        dirs.append(&mut literal);
        let exempt = match (&self.saved_outputs, strict) {
            (Some(dir), false) => comparable(&real_path(dir)),
            _ => Vec::new(),
        };
        Roots { dirs, exempt }
    }
}

/// Credential stores below the home directory (paths relative to it, `/`-separated): never
/// listed or searched, read only after asking, and judged by the safety limits
/// (`crate::safety`) in every mode.
pub const CREDENTIAL_STORES: &[&str] = &[
    ".ssh",
    ".aws",
    ".kube",
    ".docker",
    ".gnupg",
    ".azure",
    ".terraform.d",
    ".config/gh",
    ".config/gcloud",
    ".config/google-chrome",
    ".config/chromium",
    ".config/BraveSoftware",
    ".config/microsoft-edge",
    ".mozilla",
    ".password-store",
    "AppData/Local/Google/Chrome/User Data",
    "AppData/Local/Microsoft/Edge/User Data",
    "AppData/Local/BraveSoftware",
    "AppData/Roaming/Mozilla/Firefox/Profiles",
    "AppData/Roaming/Microsoft/Credentials",
    "AppData/Roaming/Microsoft/Protect",
    "AppData/Roaming/Microsoft/Vault",
    "AppData/Roaming/Microsoft/Windows/PowerShell/PSReadLine",
    "AppData/Roaming/gcloud",
    "AppData/Roaming/GitHub CLI",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Firefox",
    "Library/Keychains",
];

/// Protected directory roots as comparable component lists, each with a label for messages, and
/// one subtree (possibly empty = none) that is not protected.
struct Roots {
    dirs: Vec<(Vec<String>, String)>,
    exempt: Vec<String>,
}

impl Roots {
    fn containing(&self, path: &[String]) -> Option<&str> {
        if !self.exempt.is_empty() && path.len() >= self.exempt.len() && path[..self.exempt.len()] == self.exempt[..] {
            return None;
        }
        self.dirs
            .iter()
            .find(|(root, _)| !root.is_empty() && path.len() >= root.len() && path[..root.len()] == root[..])
            .map(|(_, label)| label.as_str())
    }
}

/// Used while walking a tree: decides per entry whether it may appear in results.
#[derive(Clone)]
pub struct WalkFilter {
    roots: Arc<Roots>,
    skipped_files: Arc<AtomicUsize>,
    skipped_dirs: Arc<AtomicUsize>,
}

impl WalkFilter {
    /// True when `path` must not be listed, searched or descended into. The walk root itself is
    /// never passed here (naming it explicitly is a request the permission layer already judged).
    pub fn skips(&self, path: &Path, is_dir: bool) -> bool {
        if is_dir {
            let comps = comparable(path);
            let hit = self.roots.containing(&comps).is_some();
            if hit {
                self.skipped_dirs.fetch_add(1, Ordering::Relaxed);
            }
            return hit;
        }
        if is_secret_file(path) {
            self.skipped_files.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        false
    }

    /// A note for the model about what was left out, or `None` when nothing was.
    pub fn note(&self) -> Option<String> {
        let files = self.skipped_files.load(Ordering::Relaxed);
        let dirs = self.skipped_dirs.load(Ordering::Relaxed);
        if files == 0 && dirs == 0 {
            return None;
        }
        let mut parts = Vec::new();
        if files > 0 {
            parts.push(format!("{files} secret-named file(s)"));
        }
        if dirs > 0 {
            parts.push(format!("{dirs} protected location(s)"));
        }
        Some(format!("{} skipped; name a specific file to read it (you will be asked first)", parts.join(" and ")))
    }
}

/// The user's home directory (`USERPROFILE` on Windows, `HOME` elsewhere).
pub fn home_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) { var("USERPROFILE").or_else(|| var("HOME")) } else { var("HOME") }
}

// ---- paths ------------------------------------------------------------------------------------

/// Resolves `p` and follows symlinks and junctions of its longest existing ancestor, so a link
/// inside the workspace that points elsewhere is treated as "elsewhere". Network paths are
/// returned unchanged: looking them up would contact the remote machine. So is a path through a
/// link to the network: it comes back as the network location, found without opening it.
pub fn real_path(p: &Path) -> PathBuf {
    if is_network_path(p) {
        return p.to_path_buf();
    }
    #[cfg(windows)]
    if let Some(net) = network_link(p) {
        return net;
    }
    let mut existing = p.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&existing) {
            let mut out = simplify(real);
            for r in rest.iter().rev() {
                out.push(r);
            }
            return out;
        }
        match (existing.file_name().map(|f| f.to_os_string()), existing.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// Where a link in `p` leads to the network, if one does (Windows): the network location with the
/// rest of `p` after it. Links are followed one component at a time and each target is looked at
/// before anything opens it: opening a network target (as `canonicalize` does) makes Windows
/// contact that machine and sign in to it with the user's credentials.
#[cfg(windows)]
fn network_link(p: &Path) -> Option<PathBuf> {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    /// A path's root, and its names after it (`None` for `..`).
    fn split(p: &Path) -> (PathBuf, VecDeque<Option<OsString>>) {
        let mut root = PathBuf::new();
        let mut names = VecDeque::new();
        for c in p.components() {
            match c {
                Component::Prefix(_) | Component::RootDir => root.push(c.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => names.push_back(None),
                Component::Normal(n) => names.push_back(Some(n.to_os_string())),
            }
        }
        (root, names)
    }
    let (mut cur, mut rest) = split(p);
    let mut hops = 0;
    while let Some(name) = rest.pop_front() {
        let Some(name) = name else {
            cur.pop();
            continue;
        };
        let next = cur.join(&name);
        // `symlink_metadata` and `read_link` read the link itself, never its target.
        let meta = std::fs::symlink_metadata(&next).ok()?;
        if !meta.file_type().is_symlink() {
            cur = next;
            continue;
        }
        hops += 1;
        if hops > 40 {
            return None;
        }
        // Absolute, drive-relative (`\x`) or relative to the link's folder.
        let target = cur.join(std::fs::read_link(&next).ok()?);
        if is_network_path(&target) {
            let mut out = target;
            for name in rest {
                match name {
                    Some(n) => out.push(n),
                    None => {
                        out.pop();
                    }
                }
            }
            return Some(simplify(out));
        }
        let (root, names) = split(&target);
        cur = root;
        for n in names.into_iter().rev() {
            rest.push_front(n);
        }
    }
    None
}

/// `\\?\C:\x` becomes `C:\x`, `\\?\UNC\srv\share` becomes `\\srv\share` (what canonicalize
/// returns on Windows).
fn simplify(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    p
}

/// Path components in comparison form: case-folded on Windows (where the file system is case
/// insensitive), without trailing dots or spaces (which Windows ignores in a name).
pub fn comparable(p: &Path) -> Vec<String> {
    p.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| {
            let s = c.as_os_str().to_string_lossy();
            if cfg!(windows) { s.trim_end_matches(['.', ' ']).to_lowercase() } else { s.into_owned() }
        })
        .collect()
}

/// Whether `path` is `dir` or below it (case-insensitive on Windows). `dir` is resolved through
/// symlinks first; `path` should be too.
pub fn is_within(path: &Path, dir: &Path) -> bool {
    let dir = real_path(dir);
    let (p, d) = (comparable(path), comparable(&dir));
    p.len() >= d.len() && p[..d.len()] == d[..]
}

/// Whether `path` is a Windows network (UNC, WebDAV or verbatim UNC) or device path. Purely
/// lexical, so it is safe to call before anything touches the file system. Always false
/// elsewhere.
pub fn is_network_path(p: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        match p.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                // `\\server\share`, `\\?\UNC\server\share`, `\\.\device` and other `\\?\` forms
                // (pipes, `GLOBALROOT`...).
                Prefix::UNC(..) | Prefix::VerbatimUNC(..) | Prefix::DeviceNS(_) | Prefix::Verbatim(_) => return true,
                // `C:\x` and `\\?\C:\x` are local.
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
            },
            _ => {
                // std does not parse every spelling Windows accepts: two leading slashes of
                // either kind always name a network or device location.
                let s = p.as_os_str().to_string_lossy();
                let b = s.as_bytes();
                if b.len() >= 2 && matches!(b[0], b'/' | b'\\') && matches!(b[1], b'/' | b'\\') {
                    return true;
                }
            }
        }
        // Reserved device names open the device, whatever the directory in front of the name.
        p.components().any(|c| matches!(c, Component::Normal(n) if is_reserved_device_name(&n.to_string_lossy())))
    }
    #[cfg(not(windows))]
    {
        let _ = p;
        false
    }
}

/// `CON`, `NUL`, `COM1`... with or without an extension: Windows opens the device, whatever the
/// directory in front of the name.
#[cfg(windows)]
fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches([' ']).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

/// The refusal the file tools give for a network path (see [`is_network_path`]).
pub(crate) fn network_path_error(path: &Path) -> String {
    format!(
        "Error: {} is a network or device path. File tools do not open them, because that contacts another \
         machine (sending the user's Windows credentials) or a device. Map the share to a drive letter or \
         copy the files locally first.",
        path.display()
    )
}

/// The locations named by the path-like parameters of `input` (`path`, `file_path`, `filePath`,
/// `file`, `filename`, `dir`, `directory`, `cwd`, `workdir`, `root`, `paths`... in any case and
/// spelling), resolved with the tool resolver. `None` when such a parameter holds something that
/// is not a string or a list of strings. This is the default of [`crate::Tool::target_paths`];
/// the built-in tools override it with their exact argument model.
pub fn generic_target_paths(input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
    const PATH_KEYS: &[&str] = &[
        "path",
        "filepath",
        "file",
        "filename",
        "dir",
        "directory",
        "dirpath",
        "cwd",
        "workdir",
        "workingdirectory",
        "workingdir",
        "root",
        "paths",
    ];
    let Some(obj) = input.as_object() else { return Some(Vec::new()) };
    let mut out = Vec::new();
    for (key, value) in obj {
        let norm: String = key.chars().filter(|c| !matches!(c, '_' | '-' | ' ')).flat_map(char::to_lowercase).collect();
        if !PATH_KEYS.contains(&norm.as_str()) {
            continue;
        }
        match value {
            Value::Null => {}
            Value::String(s) => out.push(ctx.resolve(s)),
            Value::Array(items) => {
                for item in items {
                    out.push(ctx.resolve(item.as_str()?));
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

// ---- secret files -----------------------------------------------------------------------------

/// Files that commonly hold credentials, judged by name (case-insensitive, final components
/// only). Example and template env files are fine.
pub fn is_secret_file(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_lowercase()) else { return false };
    let name = name.trim_end_matches(['.', ' ']);
    let parent = path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let parent2 = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let benign_env = [".env.example", ".env.sample", ".env.template", ".env.dist", ".env.defaults", ".env.schema"];
    if benign_env.contains(&name) {
        return false;
    }
    // `.env`, `.env.local`, `.env_prod`, `.env-staging`, `prod.env`, `.envrc`.
    if name == ".env"
        || name == ".envrc"
        || name.ends_with(".env")
        || name
            .strip_prefix(".env")
            .is_some_and(|rest| rest.starts_with(['.', '_', '-']))
    {
        return true;
    }
    const EXACT: &[&str] = &[
        ".netrc",
        "_netrc",
        ".pgpass",
        ".npmrc",
        ".pypirc",
        ".git-credentials",
        ".htpasswd",
        ".vault-token",
        ".dockercfg",
        ".s3cfg",
        ".boto",
        "credentials.json",
        "secrets.json",
        "secrets.yaml",
        "secrets.yml",
        "application_default_credentials.json",
        "access_tokens.db",
        "terraform.tfstate",
        "daemon.json",
        "daemon.lock",
        "install_id",
        "codado.db",
        "codado.db-wal",
        "codado.db-shm",
        ".bash_history",
        ".zsh_history",
        ".sh_history",
        ".history",
        ".python_history",
        ".node_repl_history",
        ".psql_history",
        ".mysql_history",
        "consolehost_history.txt",
        ".credentials.json",
        ".my.cnf",
        ".yarnrc.yml",
        "rclone.conf",
    ];
    if EXACT.contains(&name) {
        return true;
    }
    // Private keys: `id_rsa`, `id_ed25519_work`..., never the public half.
    const KEY_STEMS: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", "id_ecdsa_sk", "id_ed25519_sk"];
    if !name.ends_with(".pub") && KEY_STEMS.iter().any(|k| name == *k || name.starts_with(&format!("{k}_")) || name.starts_with(&format!("{k}."))) {
        return true;
    }
    // Names that only mean something next to their directory.
    let qualified = match name {
        "credentials" | "config" if parent == ".aws" => true,
        "credentials" | "credentials.toml" if parent == ".cargo" => true,
        "config" if parent == ".kube" || parent == ".git" => true,
        "config.json" if parent == ".docker" => true,
        "hosts.yml" | "hosts.yaml" if parent == "gh" => true,
        "hosts.json" | "apps.json" if parent == "github-copilot" => true,
        "gradle.properties" if parent == ".gradle" => true,
        "settings.xml" | "settings-security.xml" if parent == ".m2" => true,
        "token" if parent == "huggingface" => true,
        "config.yml" if parent == ".fly" => true,
        "environ" if parent2 == "proc" => true,
        _ => parent == "configstore",
    };
    if qualified {
        return true;
    }
    // Close below a dot-directory of the home folder (`~/.codex/auth.json`,
    // `~/.config/x/credentials`, `~/.local/share/app/access_token`...): `auth.json`, and data files
    // named for a token or a credential (not source code such as `.venv/Lib/token.py`).
    let data_file = matches!(
        Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref(),
        None | Some("json" | "txt" | "yml" | "yaml" | "toml" | "ini" | "conf" | "cfg" | "properties" | "xml" | "db" | "sqlite" | "dat")
    );
    if (name == "auth.json" || (data_file && (name.contains("token") || name.contains("credential")))) && in_home_dot_dir(path) {
        return true;
    }
    if matches!(parent.as_str(), ".ssh" | ".gnupg") && !name.ends_with(".pub") {
        return true;
    }
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    matches!(
        ext,
        "pem" | "key" | "p12" | "pfx" | "keystore" | "jks" | "ppk" | "kdbx" | "gpg" | "tfvars" | "tfstate" | "backup"
            if ext != "backup" || name.ends_with(".tfstate.backup")
    )
}

/// Whether `path` lies at most three levels below a dot-directory of the user's home folder (a
/// tool's own folder, `~/.config`, `~/.local`...). A project folder that merely starts with a dot
/// (`.tmp1234`, `.claude/worktrees/x`) is not one.
fn in_home_dot_dir(path: &Path) -> bool {
    let Some(home) = home_dir() else { return false };
    let homes = [comparable(&home), comparable(&real_path(&home))];
    path.ancestors().skip(1).take(3).any(|d| {
        d.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) && d.parent().is_some_and(|p| homes.contains(&comparable(p)))
    })
}

// ---- protected names for writes ---------------------------------------------------------------

/// Why a write to `path` must always be shown to the user, judged by whole path components (so
/// `.gitignore` and `src/git/config.rs` stay ordinary). `None` for ordinary files.
fn protected_name(path: &Path) -> Option<String> {
    let comps: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
            _ => None,
        })
        .map(|s| if cfg!(windows) { s.trim_end_matches(['.', ' ']).to_lowercase() } else { s })
        .collect();
    #[cfg(windows)]
    if path.components().skip(1).any(|c| matches!(c, Component::Normal(n) if n.to_string_lossy().contains(':'))) {
        return Some("an alternate data stream".to_owned());
    }
    let has = |name: &str| comps.iter().any(|c| c == name);
    let name = comps.last().map(String::as_str).unwrap_or("");
    let at = |a: &str, b: &str| comps.windows(2).any(|w| w[0] == a && w[1] == b);
    if has(".git") {
        return Some("is inside a .git directory (git config, hooks and attributes run or change programs)".to_owned());
    }
    if at(".github", "workflows") || at(".github", "actions") {
        return Some("is a CI workflow".to_owned());
    }
    if has(".hg") {
        return Some("is inside a .hg directory (Mercurial configuration and hooks run programs)".to_owned());
    }
    for dir in [".vscode", ".idea", ".husky", ".githooks", ".devcontainer", ".circleci", ".codado", ".ssh"] {
        if has(dir) {
            return Some(format!("is inside a {dir} directory"));
        }
    }
    if at(".claude", "settings.json") || at(".claude", "settings.local.json") {
        return Some("is Claude Code configuration (its hooks run programs)".to_owned());
    }
    if comps.windows(2).any(|w| w[0] == ".cargo" && (w[1] == "config" || w[1] == "config.toml")) {
        return Some("is cargo configuration (it can name programs cargo runs)".to_owned());
    }
    const FILES: &[(&str, &str)] = &[
        ("agents.md", "is an agent instruction file the next session trusts"),
        ("claude.md", "is an agent instruction file the next session trusts"),
        (".mcp.json", "configures tool servers the agent starts"),
        (".envrc", "is loaded by direnv into the shell"),
        (".gitconfig", "is git configuration"),
        (".gitmodules", "decides which repositories git fetches"),
        (".gitlab-ci.yml", "is a CI workflow"),
        ("azure-pipelines.yml", "is a CI workflow"),
        ("jenkinsfile", "is a CI workflow"),
        (".travis.yml", "is a CI workflow"),
        (".bashrc", "is a shell start-up file"),
        (".bash_profile", "is a shell start-up file"),
        (".bash_login", "is a shell start-up file"),
        (".bash_logout", "is a shell start-up file"),
        (".profile", "is a shell start-up file"),
        (".zshrc", "is a shell start-up file"),
        (".zprofile", "is a shell start-up file"),
        (".zshenv", "is a shell start-up file"),
        (".zlogin", "is a shell start-up file"),
        (".cshrc", "is a shell start-up file"),
        (".tcshrc", "is a shell start-up file"),
        (".inputrc", "is a shell start-up file"),
        ("microsoft.powershell_profile.ps1", "is a PowerShell profile"),
        ("profile.ps1", "is a PowerShell profile"),
        ("config.fish", "is a shell start-up file"),
        (".npmrc", "is npm configuration (it can hold registry credentials)"),
        (".pypirc", "holds package-index credentials"),
        (".yarnrc.yml", "is yarn configuration (it can name programs yarn runs and hold registry credentials)"),
        (".yarnrc", "is yarn configuration (it can name programs yarn runs and hold registry credentials)"),
        ("directory.build.props", "is imported by every MSBuild project below it"),
        ("directory.build.targets", "is imported by every MSBuild project below it"),
        ("directory.build.rsp", "adds arguments to every MSBuild run below it"),
        ("conftest.py", "is run by pytest whenever tests run"),
        (".pre-commit-config.yaml", "names the programs git commit runs"),
    ];
    let lower = name.to_lowercase();
    FILES.iter().find(|(n, _)| *n == lower).map(|(_, why)| (*why).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(p: &str) -> bool {
        is_secret_file(Path::new(p))
    }

    #[test]
    fn secret_names() {
        for p in [
            ".env",
            "config/.env.local",
            "prod.env",
            "a/.env_prod",
            "a/.env-staging",
            "x/.ENV",
            ".aws/credentials",
            "home/.aws/config",
            "certs/server.KEY",
            "id_ed25519",
            "id_rsa_work",
            "a/.git/config",
            "a/.docker/config.json",
            "a/.kube/config",
            "a/.config/gh/hosts.yml",
            "a/.cargo/credentials.toml",
            "a/.cargo/credentials",
            "gcloud/application_default_credentials.json",
            "infra/terraform.tfstate",
            "infra/prod.tfvars",
            "infra/x.auto.tfvars",
            "x/vault.kdbx",
            "x/key.ppk",
            "x/secret.gpg",
            "x/.ssh/known_hosts",
            "x/.gnupg/pubring.kbx",
            "data/daemon.json",
            "data/codado.db-wal",
            "h/.bash_history",
            "/proc/1/environ",
            "h/.claude/.credentials.json",
            "h/.config/github-copilot/hosts.json",
            "h/.config/github-copilot/apps.json",
            "h/.gradle/gradle.properties",
            "h/.m2/settings.xml",
            "h/.yarnrc.yml",
            "h/.cache/huggingface/token",
            "h/.config/rclone/rclone.conf",
            "h/.my.cnf",
            "h/.fly/config.yml",
            "h/.config/configstore/firebase-tools.json",
        ] {
            assert!(secret(p), "{p} should be a secret file");
        }
        for p in [
            ".env.example",
            "src/env.rs",
            "credentials",
            "README.md",
            "id_ed25519.pub",
            ".ssh/id_rsa.pub",
            "src/git/config.rs",
            "a/.gitignore",
            "config",
            "config.json",
            "notes/hosts.yml",
            "x/environ",
            "keyboard.txt",
            "w/gradle.properties",
            "w/settings.xml",
            "w/auth.json",
            "w/src/token.json",
            "w/.venv/Lib/token.py",
            "w/node_modules/.pnpm/google-auth/credentials.js",
            "w/.github/workflows/ci.yml",
            "h/.claude/worktrees/rc/apps/e2e/fixtures/commands/hello_with_token.json",
        ] {
            assert!(!secret(p), "{p} must stay readable");
        }
        // Token and credential files close below a dot-directory of the home folder.
        let home = home_dir().expect("a home folder");
        for rel in [".codex/auth.json", ".config/composer/auth.json", ".local/share/app/access_token", ".config/tool/credentials.toml", ".terraform.d/credentials.tfrc.json"] {
            assert!(is_secret_file(&home.join(rel)), "~/{rel} should be a secret file");
        }
        // Not below a project folder that starts with a dot (a temp folder, a worktree), nor deep down.
        for rel in ["work/.tmp1234/credentials", "work/.tmp1234/auth.json", ".claude/worktrees/rc/src/credentials", ".config/a/b/c/token.json"] {
            assert!(!is_secret_file(&home.join(rel)), "~/{rel} must stay readable");
        }
    }

    #[test]
    fn write_protection_uses_whole_components() {
        let policy = ToolPolicy::default();
        for p in [
            "w/.git/config",
            "w/.git/hooks/pre-commit",
            "w/vendor/dep/.git/hooks/post-checkout",
            "w/.github/workflows/ci.yml",
            "w/.vscode/tasks.json",
            "w/.idea/workspace.xml",
            "w/.cargo/config.toml",
            "w/.cargo/config",
            "w/.envrc",
            "w/.env",
            "w/AGENTS.md",
            "w/claude.md",
            "w/.codado/config.toml",
            "w/.bashrc",
            "w/.zshrc",
            "w/.gitconfig",
            "w/.devcontainer/devcontainer.json",
            "w/.yarnrc.yml",
            "w/.yarnrc",
            "w/.claude/settings.json",
            "w/.claude/settings.local.json",
            "w/Directory.Build.props",
            "w/src/Directory.Build.targets",
            "w/.hg/hgrc",
            "w/tests/conftest.py",
            "w/.pre-commit-config.yaml",
        ] {
            assert!(policy.write_protection(Path::new(p)).is_some(), "{p} should be protected");
        }
        for p in [
            "w/src/lib.rs",
            "w/src/git/config.rs",
            "w/src/git_hooks.rs",
            "w/.gitignore",
            "w/README.md",
            "w/docs/notes.md",
            "w/tests/it.rs",
            "w/.cargo/registry.txt",
            "w/github/workflows.txt",
            "h/.claude/worktrees/rc/src/main.rs",
            "w/.claude/commands/review.md",
        ] {
            assert!(policy.write_protection(Path::new(p)).is_none(), "{p} should be ordinary");
        }
    }

    #[test]
    fn extra_protected_locations_cover_everything_below() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("blobs")).unwrap();
        let policy = ToolPolicy::new([data.clone()], WebfetchConfig::default());
        let real = real_path(&data);
        assert!(policy.read_sensitivity(&real.join("blobs").join("ab").join("blob")).is_some());
        assert!(policy.read_sensitivity(&real).is_some());
        assert!(policy.read_sensitivity(&real_path(dir.path()).join("other.txt")).is_none());
        let filter = policy.walk_filter();
        assert!(filter.skips(&real.join("blobs"), true));
        assert!(!filter.skips(&real_path(dir.path()).join("src"), true));
        assert!(filter.skips(&real_path(dir.path()).join("a").join(".env"), false));
        assert!(!filter.skips(&real_path(dir.path()).join("a").join("main.rs"), false));
        assert!(filter.note().unwrap().contains("secret-named"));
    }

    #[test]
    fn comparison_is_by_component() {
        let base = if cfg!(windows) { PathBuf::from(r"C:\work\proj") } else { PathBuf::from("/work/proj") };
        assert!(is_within(&base.join("src").join("x.rs"), &base));
        assert!(!is_within(&base.parent().unwrap().join("proj2").join("x.rs"), &base));
        if cfg!(windows) {
            assert!(is_within(Path::new(r"c:\WORK\Proj\src"), Path::new(r"C:\work\proj")));
            assert_eq!(simplify(PathBuf::from(r"\\?\C:\a\b")), PathBuf::from(r"C:\a\b"));
            assert_eq!(simplify(PathBuf::from(r"\\?\UNC\srv\share\x")), PathBuf::from(r"\\srv\share\x"));
            // Trailing dots and spaces name the same Windows file.
            assert_eq!(comparable(Path::new(r"C:\a\tasks.json. ")), comparable(Path::new(r"C:\a\tasks.json")));
        }
    }

    #[cfg(windows)]
    #[test]
    fn network_and_device_paths() {
        for p in [
            r"\\server\share\file.txt",
            "//server/share/file.txt",
            r"\\?\UNC\server\share\file.txt",
            r"\\.\PhysicalDrive0",
            r"\\127.0.0.1\c$\x",
            r"\\server@SSL@443\DavWWWRoot\x",
            r"C:\work\NUL",
            r"C:\work\com1.txt",
            r"CON",
        ] {
            assert!(is_network_path(Path::new(p)), "{p}");
        }
        for p in [r"C:\work\file.txt", r"\\?\C:\work\file.txt", r"relative\dir", "/c/Users/x", r"C:\work\console.txt", r"C:\work\com10"] {
            assert!(!is_network_path(Path::new(p)), "{p}");
        }
        // Looking up a network path never touches the network: it comes back unchanged.
        assert_eq!(real_path(Path::new(r"\\127.0.0.1\nope\x")), PathBuf::from(r"\\127.0.0.1\nope\x"));
    }

    #[cfg(windows)]
    #[test]
    fn a_link_to_the_network_is_seen_without_following_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = real_path(dir.path());
        let junction = |target: &Path, link: &Path| {
            let ok = std::process::Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(link).arg(target).output().is_ok_and(|o| o.status.success());
            assert!(ok, "mklink /J {} {}", link.display(), target.display());
        };
        // Local links (junctions need no privilege) resolve as before, through a chain too.
        std::fs::create_dir_all(root.join("inner").join("real")).unwrap();
        junction(&root.join("inner"), &root.join("hop"));
        junction(&root.join("inner").join("real"), &root.join("inner").join("deep"));
        assert_eq!(comparable(&real_path(&root.join("hop").join("deep").join("z"))), comparable(&root.join("inner").join("real").join("z")));
        assert_eq!(comparable(&real_path(&root.join("hop").join("deep").join("..").join("y"))), comparable(&root.join("inner").join("y")));
        // A host that never answers: following the link would wait on the network, then fail and
        // leave the path looking local. A symbolic link to it needs Developer Mode or admin rights.
        let share = r"\\codado-link-test.invalid\share";
        let link = root.join("inner").join("net");
        if std::os::windows::fs::symlink_dir(share, &link).is_err() {
            eprintln!("network part skipped: creating symbolic links needs Developer Mode or administrator rights");
            return;
        }
        let started = std::time::Instant::now();
        for (p, want) in [
            (link.join("x.txt"), format!(r"{share}\x.txt")),
            (link.join("a").join("..").join("b"), format!(r"{share}\b")),
            (root.join("hop").join("net").join("y"), format!(r"{share}\y")),
        ] {
            let real = real_path(&p);
            assert!(is_network_path(&real), "{} -> {}", p.display(), real.display());
            assert_eq!(comparable(&real), comparable(Path::new(&want)), "{}", p.display());
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "the network was contacted");
        // The write and edit previews never read through it.
        assert!(matches!(crate::write::preview_existing(&link.join("x.txt")), crate::write::Preview::Unavailable(_)));
    }

    #[cfg(windows)]
    #[test]
    fn windows_write_protection_ignores_case_dots_and_streams() {
        let policy = ToolPolicy::default();
        for p in [r"C:\w\.GIT\CONFIG", r"C:\w\.vscode\tasks.json.", r"C:\w\.vscode\tasks.json ", r"C:\w\notes.txt:evil", r"C:\w\AGENTS.MD"] {
            assert!(policy.write_protection(Path::new(p)).is_some(), "{p}");
        }
    }
}
