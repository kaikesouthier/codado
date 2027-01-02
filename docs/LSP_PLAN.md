# Language-server diagnostics after edits — plan

Status: built (see "What was built" at the end).

## Why

After an `edit` or `write`, the model learns about compiler or type errors only when it runs a
build. Cheap models (DeepSeek Flash, GLM, OpenRouter models) make many small type errors and are
slow to notice them; a build per edit is slow and burns tokens on build output. Editors solve
this with language servers. codado now does the same: after `edit` or `write` changes a source
file, the tool result reports the errors the language server finds in that file and in the other
files the change broke. The model fixes them in its next step, without a build.

## Scope

- Servers: rust-analyzer (Rust), typescript-language-server (TypeScript and JavaScript), pyright or
  basedpyright (Python), gopls (Go), clangd (C and C++). Used when found on PATH or configured in
  `config.toml`. codado never downloads a server.
- After `edit`/`write`: sync the file, wait briefly and adaptively, report capped errors with line
  numbers, say plainly when the server is still loading or still checking.
- The desktop tool card and the TUI show the result; the desktop's Settings › Language servers
  shows which servers were found and which run, and holds the switch and the trusted folders.
- Out of scope, for later: go-to-definition and references through the language server for
  `grep` with `symbol: true`; code actions and quick fixes; formatting; installing servers from Settings
  (see "Decisions for the user").

## Where it lives

- `crates/codado-tools/src/lsp/`: the client. It reuses the `shell` tool's process groups
  (`process.rs`: Job Object with kill-on-close on Windows, its own process group on Unix) and the
  child-environment scrub (`childenv`), which is why it sits in the tools crate.
  - `rpc.rs`: JSON-RPC over stdio (`Content-Length` framing), requests and replies, the server's
    own requests answered.
  - `server.rs`: one running server: start, `initialize`, document sync, the diagnostics it
    published, progress, stop.
  - `langs.rs`: the languages: file extensions, server candidates, workspace roots, settings,
    install hints.
  - `manager.rs`: every server of the daemon, keyed by (language, workspace root): lazy start,
    idle stop, the cap on running servers, crash backoff, settings changes.
  - `report.rs`: the text for the model and the metadata for the clients.
- `crates/codado-daemon/src/lsp.rs`: the glue. After a successful `edit` or `write` in
  `turn.rs::run_call` it decides trust, asks the manager for a report, appends the text to the
  tool output and puts the details in `metadata.diagnostics`. It also warms a server when a
  session that can edit reads a source file, and stops every server when the daemon stops.
- The `edit` and `write` tools themselves do not change, and neither does `ToolCtx`.

## The trigger

- `edit` or `write` finished without error and changed a file (`write` of identical content does
  nothing), the file's extension belongs to a language with a server, `[lsp] enabled` is on and
  the workspace is trusted (below).
- Warm-up: when a session whose tool set includes `edit` reads a source file in a trusted
  workspace, the server starts in the background (if it is not running) and the file is opened
  on it. The first edit then finds the server loaded, and the files the model read are the "open
  documents" whose breakage is reported (typescript-language-server, pyright and clangd report on
  open files only). At most 30 open documents per server; the least recently used is closed.

## Workspace roots, one server each

One server per (language, root), shared by every session and agent working there.

| Language | Root |
|---|---|
| Rust | the outermost `Cargo.toml` with `[workspace]` above the file's nearest `Cargo.toml`, else that one; `rust-project.json` too |
| TypeScript/JavaScript | the git repository root, else the nearest `tsconfig.json`, `jsconfig.json` or `package.json` (tsserver finds each file's project itself) |
| Python | the nearest `pyrightconfig.json` or `pyproject.toml`, else `setup.py`/`setup.cfg`, else the git root |
| Go | the outermost `go.work`, else the nearest `go.mod` |
| C/C++ | the nearest folder with `compile_commands.json`, `compile_flags.txt` or `.clangd`, else the git root |

Without any marker: the session's folder if the file is in it, else the file's folder. The walk
never stops at the home folder or above it (a stray `package.json` in the home folder must not make
it a TypeScript project).

## Trust: a language server runs project code

rust-analyzer runs build scripts and proc macros and, on save, `cargo check`; cargo reads the
repository's `.cargo/config.toml` (which can name a `rustc` wrapper) and `rust-toolchain.toml`
(which makes rustup download a toolchain). typescript-language-server runs the project's own
`node_modules/typescript`; pyright runs the Python interpreter of the project's configured
environment; gopls runs `go list`, which can download a toolchain a `go.mod` asks for. A language
server in a freshly cloned repository is code from that repository running without anyone asking.

So codado starts language servers only in trusted workspaces:

- In `auto` mode, every workspace is trusted: there every shell command runs without asking, and a
  server runs nothing a `cargo check` the model may start would not.
- Otherwise the workspace root must be inside a folder listed in `[lsp] trusted_dirs`. The user
  trusts a folder with one click: an edit in an untrusted workspace that a server could check gets
  a line in its tool card ("rust-analyzer could check this file; it would run this project's build
  scripts and proc macros. Trust K:\codado"), and Settings › Language servers lists the trusted
  folders. The TUI shows the same line with the config key.
- Trusting a folder means the agent's own edits there can make its language servers run the
  project's code in every mode (see "Decisions for the user", 1): the card's line, the "Trust
  folder" button and Settings › Trusted folders say so.
- The folder offered is the git repository's top when the root is in one (cargo reads
  `.cargo/config.toml` above the workspace, typescript-language-server looks for
  `node_modules/typescript` upward: trusting the root alone would also run what the folders above
  it hold), else the root (`metadata.diagnostics.root` of an `untrusted` report). Never the home
  folder, a folder above it or a drive root: then nothing is offered (no `root`), the card says why
  (`detail`), `update_config` refuses such an entry in `lsp.trusted_dirs`, and one set by hand in
  config.toml trusts nothing.
- A server an `auto` session started in an untrusted workspace stops when a session that does not
  trust it (any other mode) edits or reads a file there: it must not go on running the project's
  code for that session. The next `auto` edit starts it again. (Switching a session out of `auto`
  stops nothing by itself: there is no hook for it in the manager; the server stops at the next
  non-`auto` check or warm-up there, or when idle.)
- An untrusted workspace costs the model nothing: its tool result says nothing about language
  servers, and it works as before.
- No prompt during a turn. An extra permission prompt after an edit would block unattended
  sessions in `accept_edits` mode, which promise not to ask for edits.
- `update_config` may change `lsp.enabled`, `lsp.warnings` and `lsp.trusted_dirs` (the user's own
  choices, like approving a prompt). Which program runs (`lsp.servers`) and the limits are for
  config.toml by hand, as `shell.*` is.

## Waiting for the result, without making every edit slow

Push diagnostics (`textDocument/publishDiagnostics`) only: every one of the five servers sends
them, and announcing pull support makes some servers (pyright, rust-analyzer) stop pushing for
open files.

After the tool wrote the file: re-send any open document that changed on disk since it was sent
(a `shell` command may have changed it), then `didOpen` (or a full-text `didChange`) and `didSave`
for the edited file, and `workspace/didChangeWatchedFiles` when the file is new. Then wait for the
first of:

1. **A result for this version arrived and things are quiet**: a `publishDiagnostics` for the file
   after the change (with a version at least ours, when the server sends versions), then 150 ms
   without another publish while no work is in progress.
2. **Nothing changed**: rust-analyzer and gopls send nothing when a file's diagnostics are the same
   as before. With no publish and no work in progress for a quiet window, the previous result
   stands. The window adapts: twice the server's usual time to publish (a running average),
   between 250 ms and the deadline.
3. **The deadline**: `[lsp] wait_ms`, 2,500 ms by default.

"Work in progress" is any `$/progress` the server began and has not ended (indexing, `cargo check`,
loading packages) and rust-analyzer's `experimental/serverStatus` while it is not quiescent. When
the server's checks keep outlasting the deadline (the last three did), later edits stop waiting for
them and return once the file's own result is in.

What the report then says:

- the result is complete: the errors, or "no errors";
- the deadline hit while work was in progress: the errors so far, and "rust-analyzer is still
  checking (cargo check); errors found later are not included";
- the server is still starting or loading the project and has said nothing about the file:
  "rust-analyzer is still loading the project (12 s so far); no type-check results for this
  edit yet". Never "no errors" in that case. rust-analyzer can take a minute on a large workspace,
  and the edit does not wait for it.

The wait ends at once when the user stops the turn or steers it (`ToolCtx::detach`).

## The report

For the model, appended to the tool's own output after a blank line, errors only by default:

```text
rust-analyzer: 2 errors in src/lib.rs
src/lib.rs:42:9: error[E0308]: mismatched types: expected `u32`, found `&str`
src/lib.rs:57:5: error[E0425]: cannot find value `foo` in this scope
Errors in other files after this change:
src/main.rs:12:20: error[E0061]: this function takes 2 arguments but 1 argument was supplied
```

- At most 20 lines for the edited file and 10 for at most 5 other files; messages cut to their
  first line and 300 characters; then "and N more".
- Paths relative to the session folder; line and column 1-based, the column counted in
  characters (the server counts UTF-16 units; the file text converts them).
- "Other files" are files whose errors are new or different since just before this edit's sync,
  among every file the server reports on (all of a crate's files for `cargo check`, gopls's
  packages, the open documents elsewhere).
- Warnings are counted ("and 3 warnings") but listed only with `[lsp] warnings = true`.
- A clean file: `rust-analyzer: no errors in src/lib.rs.`

For the clients, `metadata.diagnostics`:

```jsonc
{
  "server": "rust-analyzer", "language": "rust", "root": "K:\\codado",
  "status": "ok" | "partial" | "loading" | "untrusted" | "unavailable",
  "detail": "cargo check",               // what is still running, or why it is unavailable
  "elapsed_ms": 812,
  "errors": 2, "warnings": 1,            // in the edited file
  "items": [{ "path", "line", "column", "severity", "code", "source", "message" }],  // at most 50
  "other_files": [{ "path", "errors" }],
  "truncated": false
}
```

`unavailable` (the server would not start: not installed, crashed) and `untrusted` reach the
clients only; the model hears nothing about servers it cannot use.

What a server sends is bounded and cleaned before it reaches the model or a client: a header line
over 8 KiB is skipped without being kept; diagnostics are taken only for local absolute paths
inside the server's workspace (not network paths, not paths with control characters), for at most
2,000 files (the oldest result of a file that is not open goes first); at most 64 pieces of work in
progress are followed (tokens up to 256 bytes); titles, codes and sources are one line without
control characters; the busy text names at most 3 pieces of work ("and N more"), 200 characters.

## Lifecycle, memory and CPU

- **Lazy start.** A server starts on the first edit (or warm-up read) in its workspace. If it is not
  ready within the edit's wait, the edit returns "still starting" and the start continues.
- **Idle stop.** A server unused for `[lsp] idle_minutes` (10) gets `shutdown` and `exit`, and is
  killed 2 s later if still there.
- **Cap.** At most `[lsp] max_servers` (4) run at once, all sessions together, those still starting
  counted (their processes run already); starting another stops the least recently used, one start
  at a time, and again once it runs. A start stopped that way is not made again by the check that
  waited for it: that check reports the server unavailable ("stopped while it started").
- **Priority.** Servers run below normal priority (Windows `BELOW_NORMAL_PRIORITY_CLASS`, Unix
  `nice` 10), so indexing never makes the user's machine sluggish.
- **Process group.** Each server runs in a Job Object with kill-on-close (Windows) or a process group
  of its own (Unix), so its helpers (`cargo check`, tsserver, proc-macro servers) go with it. The
  environment is scrubbed like the shell tool's: no provider key reaches a server. On Windows a
  server also gets `NoDefaultCurrentDirectoryInExePath=1` (set last, over a configured value): it
  runs in the project's folder, and without it a `cargo.exe` or `node.exe` placed there would run
  instead of the real one when the server, or `cmd.exe` under it, starts a tool by name.
- **Crashes.** An unexpected exit marks the server failed with the last lines of its stderr. The
  next edit restarts it after a backoff (2 s, doubling to 5 minutes); after 5 crashes in 10 minutes
  it stays off until the settings change or the daemon restarts. A server that exits at once
  (a rustup proxy without the rust-analyzer component prints "Unknown binary") is `unavailable`
  with that reason.
- **Daemon stop, `codado upgrade`.** The old daemon asks each server to shut down (1 s each, then
  kills the group). The new daemon starts servers again on the next edit or warm-up read. Servers
  also exit on their own when their stdin closes, and the Node-based ones watch the `processId`
  codado gives them, so a crashed daemon leaves nothing behind.
- **Settings changes.** Turning LSP off, changing a server's command or removing a folder from the
  trusted list stops the servers concerned.

Per-server settings that keep the cost down:

- rust-analyzer: `cargo check` on save into `target/rust-analyzer` (`cargo.targetDir = true`), so
  it never holds the build-directory lock the model's own `cargo build` or `cargo test` needs; no
  cache priming at start.
- typescript-language-server: `--stdio`, no automatic type acquisition (it downloads `@types`
  packages from npm).
- pyright/basedpyright: `--stdio`, open files only; basedpyright in `standard` mode unless the
  project configures it (its default is much stricter than most projects).
- gopls: defaults.
- clangd: `--background-index=false --log=error` (diagnostics need no index of the whole project).

## Configuration

```toml
[lsp]
enabled = true          # type-check feedback after edits
trusted_dirs = []       # folders where language servers may run (they run project code); auto mode trusts all
warnings = false        # also list warnings to the model (errors always)
wait_ms = 2500          # the most an edit waits for diagnostics
idle_minutes = 10       # a server unused this long stops
max_servers = 4         # running at once, all sessions together

[lsp.servers.rust]      # rust, typescript, python, go, c
enabled = true
command = ["rust-analyzer"]          # replaces the built-in candidates; the program is looked up on PATH
env = { RA_LOG = "error" }           # added to the server's environment
```

## The `diagnostics` tool: not now

A tool to ask for a file's or the project's problems on demand would cost every request its spec,
on models where every tool in the list makes choosing harder. What it would give is covered better
elsewhere: the after-edit report covers the edited file and what it broke; a project-wide check is
what the build is for (and typescript-language-server and pyright only know about open files, so
"the project's problems" from them would be wrong by omission). If the report proves too narrow,
the next step is a `diagnostics` parameter on `read`, not a new tool.

## Protocol

- `metadata.diagnostics` on `edit` and `write` outputs (free-form metadata: no protocol change).
- `Config.lsp` and `ConfigView.lsp` (`[lsp]`), additive with defaults.
- `lsp_status` → `{ enabled, servers: [{ language, name, command, path?, available, install_hint,
  running: [{ root, state, pid?, started_at, detail? }] }] }`, for Settings › Language servers.
  Optional, probed by clients (`unknown_command` from an older daemon).

## Tests

- A fake language server, deterministic, no real servers: the client logic runs against it in
  process (over `tokio::io::duplex`); spawning, process groups, crash restart and idle stop run
  it as a child process (the test binary started again as the server, the way
  `rerun_in_own_process` starts it as a test). It reports a diagnostic for each `ERROR:` or
  `WARN:` marker in a file's text, and a `.fake-lsp.json` in the workspace scripts the rest:
  delay, versioned or not, deduplicated publishes, progress, other files, crashing, exiting at
  once.
- Daemon end to end: the mock provider makes an `edit`, the fake server reports, and the tool
  result and its metadata carry the errors; untrusted and `auto` mode; a stopped turn.
- Real servers, opt-in (`CODADO_LSP_E2E=1`) and skipped when the server is not installed: a tiny
  project per language with one type error, checked through the same path.
- Desktop: the tool card renders `metadata.diagnostics` (each status), Settings › Language servers.
- TUI: the edit card's diagnostics lines.

## Decisions for the user

1. **Trust.** `auto` mode trusts every workspace; otherwise a folder needs one click (or
   `[lsp] trusted_dirs`). The alternative is to trust the session's own folder by default, which is
   more convenient and wrong for a freshly cloned repository. Decided (owner, 2026-12-14): in a
   trusted folder the agent's own edits make its language server run the project's code (a
   changed `build.rs` or proc macro, the project's own tsserver) in every mode, `accept_edits`
   included, without a prompt. That stays; codado warns instead: the edit card's "Trust folder"
   line and button and Settings › Language servers › Trusted folders say it plainly.
2. **Clients may change `lsp.trusted_dirs`**, unlike `git.trusted_dirs`, so trusting is one click.
   A compromised renderer could already switch a session to `auto`, so this opens nothing new.
3. **rust-analyzer checks into `target/rust-analyzer`**: no fight for the build lock with the
   model's builds, at the price of a second build directory (disk space, one more full check
   after a clean).
4. **Errors only** for the model by default; warnings counted.
5. **No `diagnostics` tool** (above).
6. **No install button yet.** Settings shows each missing server's install command
   (`rustup component add rust-analyzer`, `npm i -g typescript-language-server typescript`,
   `pip install pyright`, `go install golang.org/x/tools/gopls@latest`, LLVM's clangd). A button
   that runs it after the user confirms is a follow-up.
