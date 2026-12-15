//! The client against the fake server (`codado_testkit::fake_lsp`) over in-memory streams.

use super::langs::Lang;
use super::report::{Severity, Status};
use super::server::{CheckOpts, MAX_OPEN_DOCS, Outcome, Server};
use codado_testkit::fake_lsp;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::BufReader;
use tokio_util::sync::CancellationToken;

async fn fake(lang: Lang, root: &Path, script: &str) -> Server {
    std::fs::write(root.join(".fake-lsp.json"), script).unwrap();
    let (client, server) = tokio::io::duplex(1 << 20);
    let (sr, sw) = tokio::io::split(server);
    tokio::spawn(async move { fake_lsp::serve(BufReader::new(sr), sw).await });
    let (cr, cw) = tokio::io::split(client);
    Server::start(lang, "fake", root, BufReader::new(cr), cw, None).await.unwrap()
}

fn opts(wait_ms: u64) -> CheckOpts {
    CheckOpts { wait: Duration::from_millis(wait_ms), created: false, cancel: CancellationToken::new() }
}

async fn check(server: &Server, path: &Path, text: &str, wait_ms: u64) -> Outcome {
    std::fs::write(path, text).unwrap();
    server.check(path, text, "rust", &opts(wait_ms)).await.expect("not cancelled")
}

fn ws() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().to_path_buf();
    (t, root)
}

/// Waits until the fake server journaled a line starting with `prefix`.
async fn journaled(root: &Path, prefix: &str) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if fake_lsp::journal(root).iter().any(|l| l.starts_with(prefix)) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn errors_are_reported_with_positions_and_a_fix_clears_them() {
    let (_t, root) = ws();
    let s = fake(Lang::Rust, &root, "{}").await;
    let file = root.join("lib.rs");
    let out = check(&s, &file, "fn a() {}\nlet é = 1; ERROR: mismatched types\n    WARN: unused\n", 2000).await;
    assert_eq!(out.status, Status::Ok);
    assert_eq!(out.items.len(), 2);
    let e = &out.items[0];
    assert_eq!((e.line, e.column, e.severity, e.message.as_str()), (2, 12, Severity::Error, "mismatched types"));
    assert_eq!((out.items[1].line, out.items[1].severity), (3, Severity::Warning));
    let out = check(&s, &file, "fn a() {}\nlet x = 1;\n", 2000).await;
    assert_eq!(out.status, Status::Ok);
    assert!(out.items.is_empty());
    // Every request the server made was answered.
    assert!(journaled(&root, "reply").await);
}

#[tokio::test]
async fn other_files_the_change_breaks_are_reported_once() {
    let (_t, root) = ws();
    let s = fake(Lang::Rust, &root, "{}").await;
    let file = root.join("a.rs");
    let out = check(&s, &file, "pub fn a() {} // OTHER(b.rs): expected 2 arguments\n", 2000).await;
    assert_eq!(out.others.len(), 1, "{:?}", out.others);
    assert!(out.others[0].0.ends_with("b.rs"));
    assert_eq!(out.others[0].1[0].message, "expected 2 arguments");
    // The same errors in b.rs again: nothing new to report.
    let out = check(&s, &file, "pub fn a() {} // OTHER(b.rs): expected 2 arguments\n// more\n", 2000).await;
    assert!(out.others.is_empty(), "{:?}", out.others);
}

#[tokio::test]
async fn a_server_that_does_not_repeat_itself_is_not_waited_for_until_the_deadline() {
    let (_t, root) = ws();
    let s = fake(Lang::Rust, &root, r#"{"dedupe": true}"#).await;
    let file = root.join("lib.rs");
    let first = check(&s, &file, "fn a() {} ERROR: bad\n", 5000).await;
    assert_eq!(first.items.len(), 1);
    // Same result: the server says nothing; the previous result stands.
    let t = Instant::now();
    let out = check(&s, &file, "fn a() {} ERROR: bad\n// comment\n", 5000).await;
    assert_eq!(out.status, Status::Ok);
    assert_eq!(out.items.len(), 1);
    assert!(t.elapsed() < Duration::from_millis(2500), "took {:?}", t.elapsed());
}

#[tokio::test]
async fn a_silent_server_never_reads_as_no_errors() {
    let (_t, root) = ws();
    let s = fake(Lang::Typescript, &root, r#"{"never_publish": true}"#).await;
    let out = check(&s, &root.join("a.ts"), "let x: number = 'a';\n", 600).await;
    assert_eq!(out.status, Status::Loading);
    assert!(out.items.is_empty());
}

#[tokio::test]
async fn an_unversioned_late_publish_is_still_the_result() {
    let (_t, root) = ws();
    let s = fake(Lang::Typescript, &root, r#"{"unversioned": true, "delay_ms": 150}"#).await;
    let out = check(&s, &root.join("a.ts"), "x ERROR: late\n", 3000).await;
    assert_eq!(out.status, Status::Ok);
    assert_eq!(out.items[0].message, "late");
}

#[tokio::test]
async fn the_check_on_save_is_waited_for_and_named_when_it_runs_long() {
    let (_t, root) = ws();
    let s = fake(Lang::Rust, &root, r#"{"check_on_save_ms": 200}"#).await;
    let file = root.join("lib.rs");
    let out = check(&s, &file, "fn a() {} // SAVE_ERROR: borrowed value does not live long enough\n", 3000).await;
    assert_eq!(out.status, Status::Ok);
    assert_eq!(out.items.len(), 1, "{:?}", out.items);
    assert!(out.items[0].message.starts_with("borrowed value"));

    let (_t2, root) = ws();
    let s = fake(Lang::Rust, &root, r#"{"check_on_save_ms": 4000}"#).await;
    let out = check(&s, &root.join("lib.rs"), "fn a() {} ERROR: quick\n", 800).await;
    assert_eq!(out.status, Status::Partial);
    assert_eq!(out.detail.as_deref(), Some("cargo check"));
    assert_eq!(out.items.len(), 1, "the file's own quick result is there");
}

#[tokio::test]
async fn a_server_still_indexing_says_so() {
    let (_t, root) = ws();
    let s = fake(Lang::Rust, &root, r#"{"startup_ms": 3000}"#).await;
    // Let the progress begin.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let out = check(&s, &root.join("lib.rs"), "fn a() {} ERROR: x\n", 500).await;
    assert_eq!(out.status, Status::Loading);
    assert_eq!(out.detail.as_deref(), Some("Indexing"));
}

#[tokio::test]
async fn open_files_changed_on_disk_are_sent_again_and_old_ones_closed() {
    let (_t, root) = ws();
    let s = fake(Lang::Rust, &root, "{}").await;
    let a = root.join("a.rs");
    check(&s, &a, "fn a() {}\n", 2000).await;
    std::fs::write(&a, "fn a() { /* changed by a shell command */ }\n").unwrap();
    check(&s, &root.join("b.rs"), "fn b() {}\n", 2000).await;
    assert!(fake_lsp::journal(&root).contains(&"textDocument/didChange a.rs 2".to_owned()), "{:?}", fake_lsp::journal(&root));

    for i in 0..MAX_OPEN_DOCS {
        let p = root.join(format!("f{i}.rs"));
        std::fs::write(&p, "fn f() {}\n").unwrap();
        s.open(&p, "fn f() {}\n", "rust").await;
    }
    assert_eq!(s.open_docs(), MAX_OPEN_DOCS);
    assert!(journaled(&root, "textDocument/didClose a.rs").await, "the least recently used document is closed");
}

#[tokio::test]
async fn a_stopped_turn_ends_the_wait_at_once() {
    let (_t, root) = ws();
    let s = fake(Lang::Typescript, &root, r#"{"never_publish": true}"#).await;
    let file = root.join("a.ts");
    std::fs::write(&file, "x").unwrap();
    let o = CheckOpts { wait: Duration::from_secs(30), created: true, cancel: CancellationToken::new() };
    let cancel = o.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    });
    let t = Instant::now();
    assert!(s.check(&file, "x", "typescript", &o).await.is_none());
    assert!(t.elapsed() < Duration::from_secs(5));
    // A new file is announced as created.
    assert!(journaled(&root, "workspace/didChangeWatchedFiles").await);
}

#[tokio::test]
async fn stop_asks_the_server_to_shut_down() {
    let (_t, root) = ws();
    let s = fake(Lang::Go, &root, "{}").await;
    s.stop().await;
    assert!(s.is_closed());
    let j = fake_lsp::journal(&root);
    assert!(j.iter().any(|l| l.starts_with("shutdown")) && j.iter().any(|l| l.starts_with("exit")), "{j:?}");
}
