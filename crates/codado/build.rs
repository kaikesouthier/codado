//! Stamps the `codado` binary with the git commit it was built from (`codado version`,
//! `hello.build`), so the desktop app can tell an older running daemon from the one it ships.
//! `CODADO_BUILD_COMMIT` / `CODADO_BUILD_COMMIT_TIME` override it (builds outside a git checkout).

use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() {
    println!("cargo:rerun-if-env-changed=CODADO_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=CODADO_BUILD_COMMIT_TIME");
    // Re-stamp when HEAD moves (commit, checkout, merge) or the index changes.
    let mut watched = vec!["HEAD".to_owned(), "index".to_owned(), "packed-refs".to_owned()];
    if let Some(head_ref) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watched.push(head_ref);
    }
    for name in watched {
        if let Some(p) = git(&["rev-parse", "--git-path", &name])
            && Path::new(&p).exists()
        {
            println!("cargo:rerun-if-changed={p}");
        }
    }

    let commit = std::env::var("CODADO_BUILD_COMMIT").ok().or_else(|| git(&["rev-parse", "--short=12", "HEAD"])).unwrap_or_else(|| "unknown".into());
    let commit_time = std::env::var("CODADO_BUILD_COMMIT_TIME")
        .ok()
        .or_else(|| git(&["log", "-1", "--format=%ct", "HEAD"]))
        .and_then(|t| t.parse::<i64>().ok())
        .unwrap_or(0);
    let dirty = git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    println!("cargo:rustc-env=CODADO_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=CODADO_BUILD_COMMIT_TIME={commit_time}");
    println!("cargo:rustc-env=CODADO_BUILD_DIRTY={}", u8::from(dirty));
}
