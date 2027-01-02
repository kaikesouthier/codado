use super::*;
use std::sync::atomic::AtomicUsize;

fn session() -> SessionId {
    static N: AtomicUsize = AtomicUsize::new(0);
    SessionId::from(format!("ses_term_{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

fn spec(session: &SessionId, shell: Option<&str>) -> OpenSpec {
    OpenSpec {
        session: session.clone(),
        cwd: std::env::temp_dir(),
        shell: shell.map(str::to_owned),
        cols: 120,
        rows: 30,
        config: ShellConfig::default(),
        listener: Arc::new(|_, _| {}),
    }
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn text(id: &str) -> String {
    tool::text_of(&find(id).unwrap()).join("\n")
}

#[test]
fn what_is_typed_is_what_was_shown() {
    assert_eq!(typeable("\n npm test  \r\n").unwrap(), " npm test");
    assert_eq!(typeable("a\r\nb").unwrap(), "a\nb");
    assert_eq!(typeable("a\tb").unwrap(), "a    b", "a tab would complete a name");
    for bad in ["", "  \n", "echo a\u{1b}[2J", "echo \u{202e}fdp.exe", "rm\u{200b} x", "a\u{3}b", "a\u{7f}"] {
        assert!(typeable(bad).is_err(), "{bad:?}");
    }
    assert!(typeable(&"x".repeat(MAX_COMMAND + 1)).is_err());
    assert!(typeable("echo \u{e9}\u{4f60} \u{1f600}").is_ok());
    for hidden in ["a\u{3164}b", "a\u{e0041}", "a\u{2028}b", "a\u{61c}b"] {
        assert!(typeable(hidden).is_err(), "{hidden:?}");
    }
    assert!(typeable(&format!("npm test{}; other", " ".repeat(300))).is_err(), "its end is out of sight");
    assert!(typeable(&format!("if x\n{}y", " ".repeat(60))).is_ok(), "only indented");
}

#[test]
fn an_unfinished_statements_prompt_is_not_a_free_one() {
    for (line, first, free) in [
        ("PS C:\\b>", "PS C:\\a>", true),
        (">>", "PS C:\\a>", false),
        (">", "user@pc ~ $", false),
        ("user@pc ~/x $", "user@pc ~ $", true),
        ("quote>", "pc%", false),
        ("heredoc>", "me>", false),
        ("me>", "me>", true),
        (">", ">", true),
        ("More?", "C:\\a>", false),
        ("~/x \u{e0b0}", "~ \u{e0b0}", true),
        ("Password:", "~ $", false),
    ] {
        assert_eq!(is_prompt(line, first), free, "{line:?} after {first:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn run_never_joins_an_unfinished_statement_and_loses_nothing_typed_early() {
    let s = session();
    let shell = installed().iter().map(|(_, k, _)| shell_id(*k)).find(|k| ["bash", "sh", "powershell"].contains(k)).unwrap();
    // A key pressed while the shell starts follows the command.
    let first = run(spec(&s, Some(shell)), "echo one-$(1+1)").await.unwrap();
    input(&first.id, "echo ty").unwrap();
    until("the command and what was typed", || text(&first.id).lines().any(|l| l.trim_end().ends_with("echo ty"))).await;
    assert!(text(&first.id).contains("echo one-"), "{}", text(&first.id));
    input(&first.id, "ped\r").unwrap();
    until("its output", || text(&first.id).lines().any(|l| l.trim() == "typed")).await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    // An open quote: the next Run goes elsewhere.
    input(&first.id, "echo 'open\r").unwrap();
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let other = run(spec(&s, Some(shell)), "echo two").await.unwrap();
    assert_ne!(other.id, first.id, "{}", text(&first.id));
    close_session(&s);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_viewer_gets_the_modes_that_scrolled_out() {
    let s = session();
    let t = find(&open(spec(&s, None)).unwrap().id).unwrap();
    t.printed(b"\x1b[?1049h\x1b[?1h");
    for _ in 0..40 {
        t.printed(&b"x".repeat(40_000));
    }
    t.printed(b"\x1b[2J\x1b[3;3Hthe-end");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (viewer, _) = view(&t.id, 120, 30, tx).unwrap();
    let mut client = vt100::Parser::new(size(120, 30).0, size(120, 30).1, 0);
    let mut first = true;
    while let Ok(Some(o)) = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
        assert_eq!(o.reset, first);
        first = false;
        client.process(&o.data);
        viewer.ack(o.offset);
    }
    assert!(client.screen().alternate_screen() && client.screen().application_cursor());
    assert!(client.screen().contents().contains("the-end"));
    close_session(&s);
}

#[test]
fn an_emulators_answers_are_not_typing() {
    for a in ["\x1b[I", "\x1b[O", "\x1b[12;4R", "\x1b[?1;2c", "\x1b[>0;276;0c", "\x1b]10;rgb:ff/ff/ff\x07"] {
        assert!(is_answer(a), "{a:?}");
    }
    for k in ["a", "\r", "\x1b[A", "\x1b[3~", "\x1b[200~rm\x1b[201~", "\x1b"] {
        assert!(!is_answer(k), "{k:?}");
    }
}

#[test]
fn questions_are_found_even_when_cut_in_two() {
    assert_eq!(queries(b"", b"ab\x1b[6ncd\x1b[c"), [(6, Query::Cursor), (11, Query::Attributes)]);
    assert_eq!(queries(b"a\x1b[", b"6nx"), [(2, Query::Cursor)]);
    assert_eq!(queries(b"\x1b[c", b"x"), [], "answered with the last chunk");
    assert_eq!(queries(b"", b"\x1b[6m\x1b[31;5n"), []);
}

#[test]
fn unknown_shells_are_named() {
    assert!(pick_shell(Some("perl")).unwrap_err().contains("perl"));
    assert!(!shells().is_empty());
    assert!(pick_shell(None).is_ok());
}

/// Each shell this computer has: opens at its prompt, runs, and is found free again.
#[tokio::test(flavor = "multi_thread")]
async fn every_shell_opens_and_runs_a_command() {
    for shell in shells() {
        let ses = session();
        let t = run(spec(&ses, Some(&shell.id)), "echo ready-$((40+2))-%OS%").await.unwrap_or_else(|e| panic!("{}: {e}", shell.id));
        let want = match shell.id.as_str() {
            "cmd" => "-Windows_NT",
            "powershell" => "ready-42-%OS%",
            _ => "ready-42-%OS%",
        };
        until(&format!("{} prints", shell.id), || text(&t.id).lines().any(|l| l.contains(want) && !l.contains("echo"))).await;
        until(&format!("{} is free", shell.id), || find(&t.id).unwrap().is_free()).await;
        // The next one goes into the same terminal.
        let again = run(spec(&ses, Some(&shell.id)), "echo second-one").await.unwrap();
        assert_eq!(again.id, t.id, "{}", shell.id);
        until(&format!("{} prints again", shell.id), || text(&t.id).lines().any(|l| l.trim() == "second-one")).await;
        // Several lines that are one command.
        let (many, last) = match shell.id.as_str() {
            "cmd" => ("echo one\necho last-one", "last-one"),
            "powershell" => ("foreach ($i in 1..3) {\n  \"n-$i\"\n}", "n-3"),
            _ => ("for i in 1 2 3; do\n  echo n-$i\ndone", "n-3"),
        };
        until(&format!("{} is free again", shell.id), || find(&t.id).unwrap().is_free()).await;
        run(spec(&ses, Some(&shell.id)), many).await.unwrap();
        until(&format!("{} runs several lines", shell.id), || text(&t.id).lines().any(|l| l.trim() == last)).await;
        close(&t.id).unwrap();
        assert!(list(&ses).is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn run_leaves_half_typed_lines_and_running_programs_alone() {
    let ses = session();
    let t = open(spec(&ses, None)).unwrap();
    until("a prompt", || find(&t.id).unwrap().is_free()).await;
    input(&t.id, "echo mine").unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let other = run(spec(&ses, None), "echo theirs").await.unwrap();
    assert_ne!(other.id, t.id, "something is half typed in the first");
    until("it ran", || text(&other.id).lines().any(|l| l.trim() == "theirs")).await;
    assert!(!text(&t.id).contains("theirs"));
    // A program that waits for input gets nothing typed into it.
    until("free", || find(&other.id).unwrap().is_free()).await;
    let waits = if cfg!(windows) { "cmd /c pause" } else { "cat" };
    input(&other.id, &format!("{waits}\r")).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let third = run(spec(&ses, None), "echo third").await.unwrap();
    assert!(third.id != other.id && third.id != t.id);
    assert_eq!(list(&ses).len(), 3);
    close_session(&ses);
    assert!(list(&ses).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_gets_the_past_then_only_as_much_as_it_takes() {
    let ses = session();
    let t = run(spec(&ses, None), "echo before-you-came").await.unwrap();
    until("printed", || text(&t.id).lines().any(|l| l.trim() == "before-you-came")).await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (viewer, _) = view(&t.id, 120, 30, tx).unwrap();
    let first = rx.recv().await.unwrap();
    assert!(first.reset && first.replay);
    assert!(String::from_utf8_lossy(&first.data).contains("before-you-came"));
    viewer.ack(first.offset);
    until("free", || find(&t.id).unwrap().is_free()).await;
    // A flood: without acknowledging, no more than the window comes.
    let line = "x".repeat(100);
    let flood = if shell_id(find(&t.id).unwrap().kind) == "powershell" { format!("[Console]::Write(('{line}' + [char]10) * 12000); 'flood-end'") } else { format!("for i in $(seq 12000); do echo {line}; done; echo flood-end") };
    input(&t.id, &format!("{flood}\r")).unwrap();
    until("the flood ended", || tool::text_of(&find(&t.id).unwrap()).iter().any(|l| l.trim() == "flood-end")).await;
    let (mut bytes, mut last) = (0usize, 0u64);
    while let Ok(p) = rx.try_recv() {
        bytes += p.data.len();
        last = p.offset;
        assert!(!p.replay);
    }
    assert!(bytes as u64 <= WINDOW + CHUNK as u64, "{bytes}");
    // Acknowledged: it goes on, and says that it skipped what is no longer kept.
    let (mut all, mut resets) = (Vec::new(), 0);
    viewer.ack(last);
    while !String::from_utf8_lossy(&all).contains("\nflood-end") {
        let p = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("more output").unwrap();
        resets += usize::from(p.reset);
        viewer.ack(p.offset);
        all.extend(p.data);
    }
    assert!(resets <= 1, "{resets}");
    drop(viewer);
    close(&t.id).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_shell_is_announced_with_its_code() {
    let ses = session();
    let seen: Arc<Mutex<Vec<(TerminalInfo, bool)>>> = Arc::default();
    let sink = seen.clone();
    let mut s = spec(&ses, None);
    s.listener = Arc::new(move |i, closed| lock(&sink).push((i, closed)));
    let t = open(s).unwrap();
    until("a prompt", || find(&t.id).unwrap().is_free()).await;
    input(&t.id, "exit 3\r").unwrap();
    until("it ended", || lock(&seen).iter().any(|(i, _)| !i.running)).await;
    assert_eq!(list(&ses)[0].exit_code, Some(3));
    close(&t.id).unwrap();
    assert!(lock(&seen).last().unwrap().1);
}

#[test]
fn codados_keys_stay_out_and_the_users_own_come_in() {
    if codado_testkit::rerun_in_own_process() {
        return;
    }
    // SAFETY: this test runs alone in its process.
    unsafe {
        std::env::set_var("DEEPSEEK_API_KEY", "x");
        std::env::set_var("LOADED_ONE", "x");
        std::env::set_var("CODADO_LOADED_SECRETS", "LOADED_ONE");
        std::env::set_var("MY_TOKEN", "x");
    }
    let gone: Vec<String> = crate::childenv::own_removals(&ShellConfig::default()).iter().map(|n| n.to_string_lossy().into_owned()).collect();
    for n in ["DEEPSEEK_API_KEY", "LOADED_ONE", "CODADO_LOADED_SECRETS"] {
        assert!(gone.iter().any(|g| g == n), "{n}");
    }
    assert!(!gone.iter().any(|g| g == "MY_TOKEN"));
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_ends_what_runs_and_waits_for_nothing() {
    let ses = session();
    let t = open(spec(&ses, None)).unwrap();
    until("a prompt", || find(&t.id).unwrap().is_free()).await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (_viewer, _) = view(&t.id, 110, 20, tx).unwrap();
    input(&t.id, if cfg!(windows) { "ping -t 127.0.0.1\r" } else { "sleep 100\r" }).unwrap();
    let pid = find(&t.id).unwrap().pid.unwrap();
    let kind = find(&t.id).unwrap().kind;
    until("it runs", || procs::has_children(pid, kind)).await;
    // A new view while it prints, like a page that reloads.
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let (_second, _) = view(&t.id, 90, 25, tx2).unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let began = Instant::now();
    close_session(&ses);
    assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
    until("nothing of it is left", || !procs::has_children(pid, kind)).await;
    while tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("the view ends").is_some() {}
}
