//! What a check found, as text for the model (capped) and as metadata for the clients.

use super::langs::Lang;
use crate::fsutil::display_relative;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Lines of the edited file the model gets.
const MODEL_FILE_LINES: usize = 20;
/// Lines for other files, and how many other files at most.
const MODEL_OTHER_LINES: usize = 10;
const MODEL_OTHER_FILES: usize = 5;
/// A message is cut to this many characters.
const MESSAGE_CHARS: usize = 300;
/// Items in the metadata at most.
const META_ITEMS: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    /// LSP `DiagnosticSeverity` (1 error, 2 warning, 3 information, 4 hint; absent = error).
    /// Information and hints are left out.
    pub(crate) fn from_lsp(v: Option<i64>) -> Option<Self> {
        match v {
            None | Some(1) => Some(Self::Error),
            Some(2) => Some(Self::Warning),
            _ => None,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// One diagnostic, positions 1-based, the column in characters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diag {
    #[serde(skip)]
    pub path: PathBuf,
    pub line: u32,
    pub column: u32,
    pub severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub message: String,
}

impl Diag {
    fn line_text(&self, cwd: &Path) -> String {
        let code = self.code.as_deref().map(|c| format!("[{c}]")).unwrap_or_default();
        format!(
            "{}:{}:{}: {}{}: {}",
            display_relative(&self.path, cwd),
            self.line,
            self.column,
            self.severity.word(),
            code,
            self.message
        )
    }
}

/// A server's message made safe and short: lines trimmed and joined, control characters out,
/// at most [`MESSAGE_CHARS`] characters.
pub(crate) fn clean_message(raw: &str) -> String {
    let joined = raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    let clean: String = joined.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() > MESSAGE_CHARS {
        let mut cut: String = clean.chars().take(MESSAGE_CHARS - 1).collect();
        cut.push('…');
        cut
    } else {
        clean
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The server's result for this change is in.
    Ok,
    /// The file's result is in, but the server was still checking when the wait ended.
    Partial,
    /// The server is starting or loading the project and has no result for the file yet.
    Loading,
    /// Not run: the workspace is not trusted (clients only).
    Untrusted,
    /// The server would not start or stopped (clients only).
    Unavailable,
}

/// The result of one check.
#[derive(Clone, Debug)]
pub struct Report {
    pub server: String,
    pub lang: Lang,
    pub root: PathBuf,
    pub file: PathBuf,
    pub status: Status,
    /// What was still running (`Partial`, `Loading`), or why the server is unavailable.
    pub detail: Option<String>,
    pub elapsed_ms: u64,
    /// For `Loading`: how long the server has been starting.
    pub loading_secs: u64,
    /// The edited file's diagnostics, sorted.
    pub items: Vec<Diag>,
    /// Other files with errors that are new or different since just before the change.
    pub others: Vec<(PathBuf, Vec<Diag>)>,
    /// For `Untrusted`: the folder "Trust folder" offers (the root's repository top, else the
    /// root); `None` when that folder may not be trusted (the home folder or above, a drive root).
    pub trust: Option<PathBuf>,
}

impl Report {
    pub(crate) fn bare(server: &str, lang: Lang, root: &Path, file: &Path, status: Status, detail: Option<String>) -> Self {
        Self {
            server: server.to_owned(),
            lang,
            root: root.to_path_buf(),
            file: file.to_path_buf(),
            status,
            detail,
            elapsed_ms: 0,
            loading_secs: 0,
            items: Vec::new(),
            others: Vec::new(),
            trust: None,
        }
    }

    pub fn errors(&self) -> usize {
        self.items.iter().filter(|d| d.severity == Severity::Error).count()
    }

    pub fn warnings(&self) -> usize {
        self.items.iter().filter(|d| d.severity == Severity::Warning).count()
    }

    /// What the model reads after the tool's own output; `None` when it should hear nothing
    /// (untrusted, unavailable). `warnings`: list warnings too.
    pub fn model_text(&self, cwd: &Path, warnings: bool) -> Option<String> {
        let name = &self.server;
        let file = display_relative(&self.file, cwd);
        let mut out = String::new();
        match self.status {
            Status::Untrusted | Status::Unavailable => return None,
            Status::Loading => {
                return Some(match self.detail.as_deref() {
                    Some(d) => format!(
                        "({name} is still loading the project ({d}) after {} s: no type-check results for this edit yet.)",
                        self.loading_secs
                    ),
                    None => format!(
                        "({name} sent no result for this edit within {:.1} s: no type-check results for it yet.)",
                        self.elapsed_ms as f64 / 1000.0
                    ),
                });
            }
            Status::Ok | Status::Partial => {}
        }
        let shown: Vec<&Diag> = self.items.iter().filter(|d| warnings || d.severity == Severity::Error).collect();
        let errors = self.errors();
        let listed_warnings = if warnings { self.warnings() } else { 0 };
        if shown.is_empty() {
            out.push_str(&format!("{name}: no errors in {file}."));
        } else {
            out.push_str(&format!("{name}: {} in {file}", counts(errors, listed_warnings)));
            push_lines(&mut out, &shown, MODEL_FILE_LINES, cwd);
        }
        let others: Vec<(&PathBuf, Vec<&Diag>)> = self
            .others
            .iter()
            .map(|(p, ds)| (p, ds.iter().filter(|d| d.severity == Severity::Error).collect::<Vec<_>>()))
            .filter(|(_, ds)| !ds.is_empty())
            .collect();
        if !others.is_empty() {
            out.push_str("\nErrors in other files after this change:");
            let mut budget = MODEL_OTHER_LINES;
            let mut files = 0;
            for (_, ds) in others.iter().take(MODEL_OTHER_FILES) {
                if budget == 0 {
                    break;
                }
                files += 1;
                let take = budget.min(ds.len());
                for d in &ds[..take] {
                    out.push('\n');
                    out.push_str(&d.line_text(cwd));
                }
                budget -= take;
                if ds.len() > take {
                    out.push_str(&format!("\n… and {} more in {}", ds.len() - take, display_relative(&ds[0].path, cwd)));
                }
            }
            if others.len() > files {
                out.push_str(&format!("\n… and {} more files with errors", others.len() - files));
            }
        }
        if self.status == Status::Partial {
            let what = self.detail.as_deref().map(|d| format!(": {d}")).unwrap_or_default();
            out.push_str(&format!("\n({name} is still checking{what}; errors it finds later are not included.)"));
        }
        Some(out)
    }

    /// `metadata.diagnostics` for the clients.
    pub fn metadata(&self, cwd: &Path) -> Value {
        let mut items: Vec<Value> = Vec::new();
        let mut truncated = false;
        let all = self.items.iter().chain(self.others.iter().flat_map(|(_, ds)| ds.iter()));
        for d in all {
            if items.len() == META_ITEMS {
                truncated = true;
                break;
            }
            let mut v = serde_json::to_value(d).unwrap_or(Value::Null);
            v["path"] = json!(display_relative(&d.path, cwd));
            items.push(v);
        }
        let others: Vec<Value> = self
            .others
            .iter()
            .map(|(p, ds)| {
                json!({
                    "path": display_relative(p, cwd),
                    "errors": ds.iter().filter(|d| d.severity == Severity::Error).count(),
                })
            })
            .collect();
        // `root` is what a client's "Trust folder" trusts when the check did not run: absent when
        // nothing may be offered.
        let root = match self.status {
            Status::Untrusted => self.trust.as_ref().map(|p| p.display().to_string()),
            _ => Some(self.root.display().to_string()),
        };
        let mut v = json!({
            "server": self.server,
            "language": self.lang,
            "path": display_relative(&self.file, cwd),
            "status": self.status,
            "elapsed_ms": self.elapsed_ms,
            "errors": self.errors(),
            "warnings": self.warnings(),
            "items": items,
            "other_files": others,
            "truncated": truncated,
        });
        if let Some(r) = root {
            v["root"] = json!(r);
        }
        if let Some(d) = &self.detail {
            v["detail"] = json!(d);
        }
        if self.status == Status::Loading {
            v["loading_secs"] = json!(self.loading_secs);
        }
        v
    }
}

fn counts(errors: usize, warnings: usize) -> String {
    let e = if errors == 1 { "1 error".to_owned() } else { format!("{errors} errors") };
    match warnings {
        0 => e,
        1 => format!("{e} and 1 warning"),
        n => format!("{e} and {n} warnings"),
    }
}

fn push_lines(out: &mut String, ds: &[&Diag], max: usize, cwd: &Path) {
    for d in ds.iter().take(max) {
        out.push('\n');
        out.push_str(&d.line_text(cwd));
    }
    if ds.len() > max {
        out.push_str(&format!("\n… and {} more", ds.len() - max));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(path: &Path, line: u32, sev: Severity, msg: &str) -> Diag {
        Diag { path: path.to_path_buf(), line, column: 5, severity: sev, code: Some("E1".into()), source: None, message: msg.into() }
    }

    fn report(status: Status) -> (Report, PathBuf) {
        let cwd = PathBuf::from(if cfg!(windows) { r"C:\ws" } else { "/ws" });
        let file = cwd.join("src").join("lib.rs");
        (Report::bare("rust-analyzer", Lang::Rust, &cwd, &file, status, None), cwd)
    }

    #[test]
    fn clean_and_failing_files() {
        let (mut r, cwd) = report(Status::Ok);
        assert_eq!(r.model_text(&cwd, false).unwrap(), "rust-analyzer: no errors in src/lib.rs.");
        r.items.push(diag(&r.file.clone(), 3, Severity::Warning, "unused"));
        assert_eq!(r.model_text(&cwd, false).unwrap(), "rust-analyzer: no errors in src/lib.rs.", "warnings stay out by default");
        assert_eq!(r.model_text(&cwd, true).unwrap(), "rust-analyzer: 0 errors and 1 warning in src/lib.rs\nsrc/lib.rs:3:5: warning[E1]: unused");
        r.items.insert(0, diag(&r.file.clone(), 2, Severity::Error, "mismatched types"));
        assert_eq!(r.model_text(&cwd, false).unwrap(), "rust-analyzer: 1 error in src/lib.rs\nsrc/lib.rs:2:5: error[E1]: mismatched types");
        let meta = r.metadata(&cwd);
        assert_eq!((meta["errors"].clone(), meta["warnings"].clone(), meta["status"].clone()), (json!(1), json!(1), json!("ok")));
        assert_eq!(meta["items"][0]["path"], "src/lib.rs");
        assert_eq!(meta["items"][0]["severity"], "error");
    }

    #[test]
    fn caps_other_files_and_partial_results() {
        let (mut r, cwd) = report(Status::Partial);
        r.detail = Some("cargo check".into());
        for i in 0..25 {
            r.items.push(diag(&r.file.clone(), i + 1, Severity::Error, "bad"));
        }
        for f in 0..7 {
            let p = cwd.join(format!("f{f}.rs"));
            r.others.push((p.clone(), (0..4).map(|i| diag(&p, i + 1, Severity::Error, "broken")).collect()));
        }
        let text = r.model_text(&cwd, false).unwrap();
        assert!(text.starts_with("rust-analyzer: 25 errors in src/lib.rs\n"), "{text}");
        assert!(text.contains("\n… and 5 more\nErrors in other files after this change:\n"), "{text}");
        assert_eq!(text.matches("broken").count(), 10, "{text}");
        assert!(text.contains("… and 2 more in f2.rs\n… and 4 more files with errors"), "{text}");
        assert!(text.ends_with("(rust-analyzer is still checking: cargo check; errors it finds later are not included.)"), "{text}");
        let meta = r.metadata(&cwd);
        assert_eq!(meta["items"].as_array().unwrap().len(), 50);
        assert_eq!(meta["truncated"], true);
        assert_eq!(meta["other_files"].as_array().unwrap().len(), 7);
        assert_eq!(meta["detail"], "cargo check");
    }

    #[test]
    fn loading_never_claims_no_errors_and_untrusted_says_nothing() {
        let (mut r, cwd) = report(Status::Loading);
        r.loading_secs = 12;
        r.detail = Some("Indexing".into());
        let text = r.model_text(&cwd, false).unwrap();
        assert_eq!(text, "(rust-analyzer is still loading the project (Indexing) after 12 s: no type-check results for this edit yet.)");
        assert!(!text.contains("no errors"));
        r.detail = None;
        r.elapsed_ms = 2500;
        assert_eq!(r.model_text(&cwd, false).unwrap(), "(rust-analyzer sent no result for this edit within 2.5 s: no type-check results for it yet.)");
        let (mut r, cwd) = report(Status::Untrusted);
        assert!(r.model_text(&cwd, false).is_none());
        let meta = r.metadata(&cwd);
        assert_eq!(meta["status"], "untrusted");
        assert!(meta.get("root").is_none(), "nothing to offer: no folder to trust");
        r.trust = Some(cwd.join("repo"));
        assert_eq!(r.metadata(&cwd)["root"], json!(cwd.join("repo").display().to_string()), "the folder to trust");
        let (ok, cwd) = report(Status::Ok);
        assert_eq!(ok.metadata(&cwd)["root"], json!(cwd.display().to_string()), "where the server ran");
    }

    #[test]
    fn messages_are_one_short_line() {
        assert_eq!(clean_message("Type 'a' is not assignable.\n  Property 'x' is missing.\u{1b}[0m"), "Type 'a' is not assignable. Property 'x' is missing.[0m");
        let long = "x".repeat(400);
        assert_eq!(clean_message(&long).chars().count(), MESSAGE_CHARS);
    }
}
