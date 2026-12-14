# AGENTS.md — Codado Project Guide for AI Agents

Welcome to **Codado**! This file contains essential architectural knowledge, tool references, development workflows, and guidelines for AI agents (including Claude) working in or on this codebase.

---

## 1. Project Overview & Architecture

Codado is a high-performance autonomous coding harness designed for local-first execution.
- **Daemon (`crates/codado-daemon`)**: Background process owning sessions, model streaming, tool execution, background jobs, agents (child sessions), and persistence. Listens on loopback WebSocket with token authentication.
- **Desktop Client (`apps/desktop`)**: Primary UI built with Electron, React, Vite, and TypeScript. Supports live reasoning/thinking streaming, interactive tool cards, diff previews, image rendering, permission controls, and multi-session tabs.
- **CLI / TUI (`crates/codado`, `crates/codado-tui`)**: Terminal UI and headless command-line client (`codado run`, `codado daemon`, `codado upgrade`).
- **Core (`crates/codado-core`)**: Shared types, session/turn models, protocol events/commands, configuration schemas.
- **Tools (`crates/codado-tools`)**: 24 built-in tools covering filesystem, shell, search, inspection, agents, user interaction, and (opt-in) desktop control.
- **Provider (`crates/codado-provider`)**: Streaming client with support for DeepSeek, GLM, OpenRouter, and any OpenAI-compatible provider.
- **Store (`crates/codado-store`)**: SQLite database (`codado.db`) with append-only logs and content-addressed blob storage.

---

## 2. Available Built-in Tools (24 Tools)

Codado provides 24 first-class tools available during agent turns:

### File System & Code Exploration
1. **`read`**:
   - Inspect files with line numbering (`offset`, `limit`).
   - Supports images (PNG, JPG, GIF, WebP, BMP) — returns image attachments for vision-capable models.
   - Preserves UTF-8 BOM, transcodes UTF-16, refuses binary files.
2. **`write`**:
   - Create or overwrite files. Preserves existing line endings (CRLF/LF).
3. **`edit`**:
   - Replace exact snippets (`old_string` $\rightarrow$ `new_string`).
   - Multi-tier matching ladder (exact match $\rightarrow$ LF match $\rightarrow$ unicode/typographic space match $\rightarrow$ trailing whitespace tolerance).
   - Fails safely if multiple matches exist unless `replace_all: true`.
4. **`file_outline`**:
   - Fast syntax-aware symbol overview without consuming token budget on full file contents.
   - Detects functions, structs, classes, interfaces, traits, enums, impls, types across Rust, TypeScript, JavaScript, Python, Go, and C/C++.
   - Returns symbol kinds, line numbers, signatures, and indentation.
   - **Guidance:** Use `file_outline` on large files (100+ lines) before reading to identify exact line ranges.
5. **`find_symbol`**:
   - Fast workspace symbol search using `.gitignore`-aware walk.
   - Automatically prioritizes definitions (`fn`, `struct`, `class`, `def`, `interface`, `type`, `const`, `let`) above references.
6. **`grep`**:
   - Fast regex/literal search across files with `.gitignore` filtering. Paged with deterministic sorting.
7. **`glob`**:
   - Filename and path pattern matching (`*.rs`, `src/**/*.tsx`). Newest files first.
8. **`list`**:
   - Directory hierarchy tree. Automatically collapses large subdirectories like `node_modules` and `target`.

### Execution & System
9. **`shell`**:
   - Run system commands with timeout and cancellation protection.
   - On Windows: Runs inside a Job Object with `KILL_ON_JOB_CLOSE`, ensuring entire process trees are cleaned up.
   - Supports `background: true` for long-running processes (dev servers, watchers).
   - **codado's own data:** a command that reaches codado's data or settings directories (the database, blobs, configuration, keys: by path, by `%LOCALAPPDATA%`/`$env:`/XDG spelling, or by working there) asks in every mode, `Auto` included, allow-once only; no rule allows it. Sessions are tidied with `agent_manage`/`agent_delete`, never by editing the database.
   - **Steer now:** when the user steers the session (`Delivery::Steer`, or promoting a queued message) while a command runs, the command gets one more second, then moves to a background job without being killed (`ToolCtx::detach`, `TurnCtl::detach_tools`). The call returns the output so far and the job id (metadata `moved_to_background: true`), so the steer is delivered at once instead of after the command. Only the user's steers do this, not daemon notes or a parent's messages.
10. **`job_output`**:
    - Inspect stdout/stderr from background jobs started by `shell`.
    - A `wait_ms` wait also ends when the user steers the session.
11. **`job_kill`**:
    - Terminate background jobs and clean up child processes.
12. **`git`**:
    - Dedicated read-only Git operations: `action: "status" | "diff" | "log" | "branch"`.
    - Protected by `GIT_TERMINAL_PROMPT=0` and timeout guards. Bypasses shell execution overhead.
    - `status` and `diff` run only in folders listed under `[git] trusted_dirs` in config.toml.

### Search & Network
13. **`web_search`**:
    - Web search with rich results (title, snippet, clean destination URL). See [docs/SEARCH_PLAN.md](docs/SEARCH_PLAN.md).
    - By default every engine with a key is asked at once and the results merged (reciprocal rank fusion, one entry per page, at most 8 results however many engines ran). `engine` names one instead (`serper`, `deepseek`, `brave`, `tavily`, `exa`, `searxng`, `github`, `bing`, `duckduckgo`), or `all` forces every engine. `[search] mode = "first"` asks one at a time with fallback.
    - Keys: set in Settings › Web search (`set_search_key`) or in the environment (`SERPER_API_KEY`, `BRAVE_API_KEY`, `TAVILY_API_KEY`, `EXA_API_KEY`, optional `GITHUB_SEARCH_TOKEN`). DeepSeek search borrows the key of a provider on DeepSeek's own address. `github` runs only when named.
    - Bing's and DuckDuckGo's pages are a last resort, used only when every API failed or none is set up. Results that fail the on-topic check are dropped, not shown. DuckDuckGo is off by default.
    - Codado does not try to get past a bot check. A refusal rests that engine (30 minutes, doubling to 4 hours); HTTP 429 obeys `Retry-After`; a rejected key rests until the key changes. Answers are cached for 15 minutes. All of this is in memory.
    - A long query is shortened for each engine without a model call, and the output says how. A long query that finds nothing useful is tried once more with its key words.
    - One permission prompt names every host a search may reach; `allow_always` remembers them all (`NetworkTarget.host` is a space-separated list).
    - Aliases: `search`, `websearch`, `google_search`.
14. **`webfetch`**:
    - Fetch and render web pages (HTTP/HTTPS) as Markdown/plain text.
    - SSRF protection: Refuses loopback, link-local, private, and cloud-metadata addresses.

### Planning & Interaction
15. **`todo`**:
    - Maintain structured progress across multi-step tasks. Exactly one item in progress at a time.
16. **`ask_user`**:
    - Ask the user for decisions, clarifications, or preferences.
    - Parameters: `question` (string), `options` (optional list of choices), `allow_custom` (optional boolean, default true).
    - Renders interactive multiple-choice pills and custom text entry in the Desktop UI. Returns `User answered: "<choice>"`.
17. **`task` (Agents)**:
    - Start an agent: a child session (`Session.parent_id` + `Session.meta.agent`) with a fresh context, its own actor, transcript, queue, permission prompts and usage. It runs on its own while the session continues; the call returns at once with the agent's id (its session id).
    - Parameters: `prompt`, `description?`, `kind?` (`explore` | `general`, default `general`), `wait?` (default false: `true` waits for the report, interruptible by the user), `model?` (`provider/model`), `context?` (`none` | `summary`, default `none`: `summary` starts the agent with a summary of the lead's conversation ahead of the prompt, the lead's context left as it is; agents started together share one summary).
    - Kinds:
      - `explore`: read-only tools only (plus `ask_user`); cannot start agents.
      - `general`: every tool; the agent tools only below `limits.max_agent_depth` (default 1: agents do not start agents).
    - **Reports:** when an agent's turn ends, its outcome reaches the parent exactly once: to a running `agent_wait`, to an `agent_read`, or as a `subagent:<id>` message (data from another agent) that can start a turn of an idle parent, at most `limits.agent_wakes` (default 6) times per user message.
    - **Permissions:** an agent starts in its parent's current mode and is never looser: tightening the parent tightens its agents, loosening it does not loosen them. In `Auto` mode agents run in `Auto`. Its prompts are its own session's.
    - **Limits and lifecycle:** at most `limits.max_subagents` (default 4) running agents per session. Stop on the parent stops its agents; deleting it deletes them. Agents survive daemon restarts like any session.
18. **`agent_read`**: Without `agent_id`, one line per agent (status, current tool, tokens, cost, age); with it, the agent's status, messages since a cursor (`since`, from the previous read's `next`) and its final report. A report or message longer than the view shows is saved whole in the reader's saved-output folder, and the view names the file first; the lead opens it with `read` in any mode (also from the report note, which shows the first 4,000 characters).
19. **`agent_send`**: `{ agent_id, message, delivery?: "steer" | "queue" }`. Steers a running agent, or continues a finished one with its context intact.
20. **`agent_wait`**: `{ agent_ids?, until?: "any" | "all", timeout_secs? (default 600, max 1800) }`. Returns when the agents finish, on timeout, or as soon as the user sends a message (the message is delivered right after).
21. **`agent_stop`**: `{ agent_id }`. Stops the agent's running turn; its transcript stays readable.
22. **`agent_manage`**: `{ agent_id | agent_ids | all: "finished", action: "clear" | "compact" | "archive" | "unarchive" }`. Tidies the caller's own agents (its subtree) for reuse, one, several or every finished one per call (`compact` at most 20): `clear` takes its whole conversation out of its context (the user can restore it) so the next `agent_send` starts it fresh; `compact` summarizes it; `archive` / `unarchive` take it (and its agents) out of the user's session list and back. `clear` and `compact` are refused while it runs. Never asks.
23. **`agent_delete`**: `{ agent_id | agent_ids | all: "finished" }`. Deletes the caller's own agents and every agent below them for good: one, several (up to 1000), or every finished one (running ones, and ones with a running agent below, stay; a named running one is stopped first). Only the top of each branch is deleted, which takes the rest along. Asks in the ask modes (one prompt for the batch), allowed in `Auto`, refused in read-only mode.
24. **`desktop`**: `{ app?, actions: [...], screenshot?, coords? }`. Sees and operates apps on the user's screen (Windows, and Linux on X11, where element refs come from AT-SPI when the accessibility bus is there; Wayland is refused with the reason): several actions per call (`screenshot`, `zoom`, `elements` with `[eN]` refs from UI Automation or AT-SPI, `click`, `drag`, `scroll`, `type`, `key`, `set_value`, `invoke`, `wait_for`, `activate`, `windows`, `apps`), a settle wait after each action instead of sleeps, a report of what changed, and one screenshot at the end unless `screenshot: false`. With `app`, screenshots show only that app's windows (other apps greyed out), scaled to at most 1568 px / 1.15 MP; coordinates are pixels of the latest image. Opt-in (`[desktop] enabled`, Settings › Session defaults); the daemon leaves it out of sessions otherwise, and `explore` agents never get it. `Mutating`: refused in read-only mode, asks per app in the ask modes (`app:<name>`; the whole screen is the separate `screen` grant; a call that only lists apps needs none), allowed in `Auto`. Never acts on codado itself, credential or UAC prompts, password managers, elevated apps, or (unless `[desktop] allow_apps` lifts it) terminals; never types into password fields; refuses system shortcuts while operating one app. A "codado is controlling" indicator frames the app while a call runs; the user moving the mouse or typing stops the call, and Ctrl+Alt+Esc ends the turn and pauses the tool until the user writes again. Design: [docs/DESKTOP_CONTROL_PLAN.md](docs/DESKTOP_CONTROL_PLAN.md).

---

## 3. Key Conventions & Best Practices

1. **Investigate Before Editing**:
   - Always locate and read code before editing. Never guess filenames, exports, or implementations.
   - Use `file_outline` or `find_symbol` to quickly pinpoint code in large files.
2. **System Prompt Hash Pinning**:
   - `crates/codado-daemon/src/prompt.rs` has a static system prompt verified by a unit test (`system_prompt_is_static_and_free_of_volatile_data`).
   - If the system prompt text in `prompt.rs` is intentionally modified, the pinned FNV-1a hash must be updated to match the test output.
3. **Image Support**:
   - Codado supports inline images. Vision-capable models receive images via `read` on image files.
   - In responses, display images to the user using standard Markdown: `![caption](relative/or/absolute/path.png)`.
4. **Agents**:
   - Delegate heavy codebase sweeps or web research to agents using `task(kind: "explore", prompt: "...")`. Agents run independently with clean contexts while the session continues; their reports arrive as messages. The design is in `docs/SUBAGENTS_PLAN.md`.
5. **Preserve User Code & Style**:
   - Make minimal, surgical edits. Do not reformat untouched code or add unrequested refactors.

---

## 4. Development & Build Commands

### Build
- **Build release binaries** (the `codado` CLI and daemon):
  ```powershell
  cargo build --release -p codado
  ```
- **Live upgrade running daemon**:
  ```powershell
  target/release/codado.exe upgrade
  ```
- **Desktop app** (`apps/desktop`): typecheck, run on the mock daemon, package the Windows installer:
  ```powershell
  npm --prefix apps/desktop run typecheck
  npm --prefix apps/desktop run dev
  npm --prefix apps/desktop run dist
  ```
  `dist` produces `apps/desktop/release/codado-<version>-win-x64.exe` (the version in `Cargo.toml`, see docs/VERSIONING.md).

## Forks, rewind, Optimize prompt

- **Forks** (`docs/FORKS_PLAN.md`, `crates/codado-daemon/src/forks.rs`): a fork is a session built from
  the stored rows of its source (`parent_id` + `meta.fork`, no `meta.agent`), so any old chat can fork.
  Copies carry no `usage`: the spend summary sums every row.
- **Removing** marks messages `discarded` + `removed_at`; the converter, compaction and resume already skip
  discarded rows. Idle sessions only. Files are not rewound: the model gets a one-time note about them.
- **Optimize prompt** (`docs/PROMPT_HELPER_PLAN.md`, `crates/codado-daemon/src/prompt_helper.rs`): a hidden,
  short-lived session (`meta.prompt_helper`) with its own `ToolProfile` (read-only tools, its own system
  prompt, a step limit, never asks). Clients filter it with `isHiddenSession`.

