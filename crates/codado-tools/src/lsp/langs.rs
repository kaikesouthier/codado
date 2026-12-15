//! The languages codado type-checks: file extensions, server candidates, workspace roots, the
//! settings each server gets and how to install it.

use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lang {
    Rust,
    Typescript,
    Python,
    Go,
    C,
}

/// One way to run a language's server.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Candidate {
    /// What the user reads ("rust-analyzer", "pyright").
    pub name: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
}

impl Lang {
    pub const ALL: [Lang; 5] = [Lang::Rust, Lang::Typescript, Lang::Python, Lang::Go, Lang::C];

    /// The key of `[lsp.servers.<key>]`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Typescript => "typescript",
            Self::Python => "python",
            Self::Go => "go",
            Self::C => "c",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::Typescript => "TypeScript and JavaScript",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::C => "C and C++",
        }
    }

    /// The language of a file and the LSP `languageId` of its document.
    pub fn of_path(path: &Path) -> Option<(Self, &'static str)> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "rs" => (Self::Rust, "rust"),
            "ts" | "mts" | "cts" => (Self::Typescript, "typescript"),
            "tsx" => (Self::Typescript, "typescriptreact"),
            "js" | "mjs" | "cjs" => (Self::Typescript, "javascript"),
            "jsx" => (Self::Typescript, "javascriptreact"),
            "py" | "pyi" => (Self::Python, "python"),
            "go" => (Self::Go, "go"),
            "c" | "h" => (Self::C, "c"),
            "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "inl" => (Self::C, "cpp"),
            _ => return None,
        })
    }

    pub(crate) fn candidates(self) -> &'static [Candidate] {
        match self {
            Self::Rust => &[Candidate { name: "rust-analyzer", program: "rust-analyzer", args: &[] }],
            Self::Typescript => {
                &[Candidate { name: "typescript-language-server", program: "typescript-language-server", args: &["--stdio"] }]
            }
            Self::Python => &[
                Candidate { name: "pyright", program: "pyright-langserver", args: &["--stdio"] },
                Candidate { name: "basedpyright", program: "basedpyright-langserver", args: &["--stdio"] },
            ],
            Self::Go => &[Candidate { name: "gopls", program: "gopls", args: &[] }],
            Self::C => &[Candidate { name: "clangd", program: "clangd", args: &["--background-index=false", "--log=error"] }],
        }
    }

    /// How to install the server, for Settings.
    pub fn install_hint(self) -> &'static str {
        match self {
            Self::Rust => "rustup component add rust-analyzer",
            Self::Typescript => "npm install -g typescript-language-server typescript",
            Self::Python => "npm install -g pyright (or: pip install basedpyright)",
            Self::Go => "go install golang.org/x/tools/gopls@latest",
            Self::C => "install clangd (it comes with LLVM)",
        }
    }

    /// After the server published a result, how long without another publish counts as done.
    /// rust-analyzer gets longer: its on-save check begins shortly after the native result.
    pub(crate) fn settle_ms(self) -> u64 {
        match self {
            Self::Rust => 300,
            _ => 150,
        }
    }

    /// The settings tree `workspace/configuration` is answered from (by dotted section).
    pub(crate) fn settings(self, server: &str) -> Value {
        match self {
            Self::Rust => json!({ "rust-analyzer": rust_analyzer_settings() }),
            Self::Python => {
                let analysis = json!({
                    "diagnosticMode": "openFilesOnly",
                    "autoSearchPaths": true,
                    "useLibraryCodeForTypes": true,
                });
                let mut based = analysis.clone();
                // basedpyright's own default is far stricter than most projects; a project's own
                // configuration file still wins over this.
                based["typeCheckingMode"] = json!("standard");
                json!({
                    "python": { "analysis": analysis },
                    "pyright": {},
                    "basedpyright": { "analysis": if server == "basedpyright" { based } else { json!({}) } },
                })
            }
            Self::Go => json!({ "gopls": {} }),
            Self::Typescript | Self::C => json!({}),
        }
    }

    pub(crate) fn initialization_options(self) -> Value {
        match self {
            Self::Rust => rust_analyzer_settings(),
            Self::Typescript => json!({
                // Automatic type acquisition downloads `@types` packages from npm.
                "disableAutomaticTypingAcquisition": true,
                "tsserver": { "logVerbosity": "off" },
            }),
            Self::Python | Self::Go | Self::C => Value::Null,
        }
    }

    /// The folder the language's server should run in for `file` (one server per root and
    /// language). `cwd` is the session's folder, the fallback for a file inside it. Never the
    /// home folder or above it.
    pub fn find_root(self, file: &Path, cwd: &Path) -> PathBuf {
        let start = file.parent().unwrap_or(file);
        let home = crate::access::home_dir();
        let dirs: Vec<&Path> = start
            .ancestors()
            .take_while(|d| home.as_deref().is_none_or(|h| !h.starts_with(d)))
            .collect();
        let has = |d: &Path, names: &[&str]| names.iter().any(|n| d.join(n).exists());
        let nearest = |names: &[&str]| dirs.iter().find(|d| has(d, names)).map(|d| d.to_path_buf());
        let git = || nearest(&[".git"]);
        let found = match self {
            Self::Rust => {
                if let Some(p) = nearest(&["rust-project.json"]) {
                    Some(p)
                } else {
                    let first = dirs.iter().position(|d| d.join("Cargo.toml").is_file());
                    first.map(|i| {
                        dirs[i..]
                            .iter()
                            .find(|d| is_cargo_workspace(&d.join("Cargo.toml")))
                            .unwrap_or(&dirs[i])
                            .to_path_buf()
                    })
                }
            }
            // The folder whose TypeScript the server will run, else the project, else the repo.
            Self::Typescript => nearest(&["node_modules/typescript/package.json"])
                .or_else(|| nearest(&["tsconfig.json", "jsconfig.json", "package.json"]))
                .or_else(git),
            Self::Python => nearest(&["pyrightconfig.json", "pyproject.toml"]).or_else(|| nearest(&["setup.py", "setup.cfg"])).or_else(git),
            Self::Go => dirs.iter().rev().find(|d| d.join("go.work").is_file()).map(|d| d.to_path_buf()).or_else(|| nearest(&["go.mod"])),
            Self::C => nearest(&["compile_commands.json", "compile_flags.txt", ".clangd"]).or_else(git),
        };
        found.unwrap_or_else(|| if file.starts_with(cwd) { cwd.to_path_buf() } else { start.to_path_buf() })
    }
}

/// The folder to offer for trust when a server could run in `root`: the git repository's top when
/// `root` is in one (cargo reads `.cargo/config.toml` above the workspace, typescript-language-
/// server looks for `node_modules/typescript` upward: trusting the root alone would also run what
/// the folders above it hold), else `root`. Never the home folder, a folder above it or a drive
/// root (`None`): language servers there would run the code of every project below. The search
/// for the repository stops below the home folder, as [`Lang::find_root`]'s does.
pub(crate) fn trust_folder(root: &Path) -> Option<PathBuf> {
    let home = crate::access::home_dir();
    let top = root
        .ancestors()
        .take_while(|d| home.as_deref().is_none_or(|h| !h.starts_with(d)))
        .find(|d| d.join(".git").exists())
        .unwrap_or(root);
    (!crate::gitcmd::is_home_or_above(top)).then(|| top.to_path_buf())
}

/// rust-analyzer's settings (also its initialization options).
fn rust_analyzer_settings() -> Value {
    json!({
        // `cargo check` on save goes to target/rust-analyzer: it never holds the build-directory
        // lock the model's own `cargo build` or `cargo test` waits for.
        "cargo": { "targetDir": true },
        "checkOnSave": true,
        "check": { "command": "check" },
        // Indexing every crate up front costs minutes of CPU on a large workspace; diagnostics of
        // the edited files do not need it.
        "cachePriming": { "enable": false },
        // codado does not watch files for the server.
        "files": { "watcher": "server" },
        "diagnostics": { "enable": true },
    })
}

fn is_cargo_workspace(manifest: &Path) -> bool {
    std::fs::read_to_string(manifest).is_ok_and(|t| t.lines().any(|l| l.trim_start().starts_with("[workspace]")))
}

/// `program` as an absolute path: a path is taken as it is (if it exists), a bare name is looked
/// up in the absolute folders of PATH (with `.exe`, `.cmd` and `.bat` on Windows), never in the
/// current folder.
pub(crate) fn find_program(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 || p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    let names: Vec<String> = if cfg!(windows) && p.extension().is_none() {
        vec![format!("{program}.exe"), format!("{program}.cmd"), format!("{program}.bat")]
    } else {
        vec![program.to_owned()]
    };
    std::env::split_paths(&path).filter(|d| d.is_absolute()).find_map(|dir| {
        names.iter().map(|n| dir.join(n)).find(|c| is_executable(c))
    })
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

/// Section `section` (dotted, `python.analysis`) of a settings tree; `null` when absent.
pub(crate) fn settings_section(tree: &Value, section: Option<&str>) -> Value {
    let Some(section) = section.filter(|s| !s.is_empty()) else { return tree.clone() };
    let mut at = tree;
    for part in section.split('.') {
        match at.get(part) {
            Some(v) => at = v,
            None => return Value::Null,
        }
    }
    at.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions() {
        assert_eq!(Lang::of_path(Path::new("a/b.RS")), Some((Lang::Rust, "rust")));
        assert_eq!(Lang::of_path(Path::new("x.tsx")), Some((Lang::Typescript, "typescriptreact")));
        assert_eq!(Lang::of_path(Path::new("x.mjs")), Some((Lang::Typescript, "javascript")));
        assert_eq!(Lang::of_path(Path::new("x.pyi")), Some((Lang::Python, "python")));
        assert_eq!(Lang::of_path(Path::new("x.hpp")), Some((Lang::C, "cpp")));
        assert_eq!(Lang::of_path(Path::new("x.h")), Some((Lang::C, "c")));
        assert_eq!(Lang::of_path(Path::new("x.md")), None);
        assert_eq!(Lang::of_path(Path::new("Makefile")), None);
        for l in Lang::ALL {
            assert_eq!(Lang::from_key(l.key()), Some(l));
            assert!(!l.candidates().is_empty());
        }
    }

    #[test]
    fn roots() {
        let t = tempfile::tempdir().unwrap();
        let w = t.path().join("ws");
        let touch = |p: &str, text: &str| {
            let p = w.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        touch("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
        touch("crates/a/Cargo.toml", "[package]\nname = \"a\"\n");
        touch("crates/a/src/lib.rs", "");
        touch("solo/Cargo.toml", "[package]\nname = \"solo\"\n");
        touch("solo/src/main.rs", "");
        touch("web/package.json", "{}");
        touch("web/node_modules/typescript/package.json", "{}");
        touch("web/pkg/tsconfig.json", "{}");
        touch("web/pkg/src/a.ts", "");
        touch("go/go.work", "");
        touch("go/mod/go.mod", "");
        touch("go/mod/x.go", "");
        touch("py/pyproject.toml", "");
        touch("py/pkg/m.py", "");
        touch("loose/a.c", "");
        let cwd = w.clone();
        assert_eq!(Lang::Rust.find_root(&w.join("crates/a/src/lib.rs"), &cwd), w);
        // The outer manifest has [workspace], so solo is part of it only if listed; codado takes
        // the outer workspace (rust-analyzer finds the package's own place in it).
        assert_eq!(Lang::Rust.find_root(&w.join("solo/src/main.rs"), &cwd), w);
        assert_eq!(Lang::Typescript.find_root(&w.join("web/pkg/src/a.ts"), &cwd), w.join("web"));
        assert_eq!(Lang::Go.find_root(&w.join("go/mod/x.go"), &cwd), w.join("go"));
        assert_eq!(Lang::Python.find_root(&w.join("py/pkg/m.py"), &cwd), w.join("py"));
        // No marker: the session folder.
        assert_eq!(Lang::C.find_root(&w.join("loose/a.c"), &cwd), cwd);
        // No marker, outside the session folder: the file's folder.
        let other = t.path().join("elsewhere");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(Lang::C.find_root(&other.join("b.c"), &cwd), other);
    }

    #[test]
    fn the_folder_offered_for_trust_is_the_repository_and_never_home_or_a_root() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        let web = repo.join("web");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&web).unwrap();
        assert_eq!(trust_folder(&web), Some(repo.clone()), "the repository's top");
        assert_eq!(trust_folder(&repo), Some(repo.clone()));
        let loose = t.path().join("loose");
        std::fs::create_dir_all(&loose).unwrap();
        assert_eq!(trust_folder(&loose), Some(loose.clone()), "no repository: the root itself");
        assert_eq!(trust_folder(Path::new(if cfg!(windows) { r"C:\" } else { "/" })), None);
        if let Some(home) = crate::access::home_dir() {
            assert_eq!(trust_folder(&home), None, "the home folder");
            if let Some(above) = home.parent() {
                assert_eq!(trust_folder(above), None, "a folder above it");
            }
        }
    }

    #[test]
    fn settings_sections() {
        let tree = Lang::Python.settings("basedpyright");
        assert_eq!(settings_section(&tree, Some("basedpyright.analysis"))["typeCheckingMode"], "standard");
        assert_eq!(settings_section(&tree, Some("python.analysis"))["diagnosticMode"], "openFilesOnly");
        assert!(settings_section(&tree, Some("python.analysis"))["typeCheckingMode"].is_null());
        assert!(settings_section(&tree, Some("nope.x")).is_null());
        assert!(settings_section(&Lang::Python.settings("pyright"), Some("basedpyright.analysis")).get("typeCheckingMode").is_none());
        assert_eq!(settings_section(&Lang::Rust.settings("rust-analyzer"), Some("rust-analyzer"))["cargo"]["targetDir"], true);
    }

    #[test]
    fn programs_are_found_on_path_only_by_absolute_folders() {
        assert!(find_program("definitely-not-a-real-program-xyz").is_none());
        let t = tempfile::tempdir().unwrap();
        let exe = t.path().join(if cfg!(windows) { "tool.exe" } else { "tool" });
        std::fs::write(&exe, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(find_program(exe.to_str().unwrap()), Some(exe.clone()));
        assert!(find_program(t.path().join("missing").to_str().unwrap()).is_none());
    }
}
