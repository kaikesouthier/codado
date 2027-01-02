# AGENTS.md — Codado Project Guide for AI Agents

Welcome to **Codado**! This file contains essential architectural knowledge, tool references, development workflows, and guidelines for AI agents (including Claude) working in or on this codebase.

---

## 1. Project Overview & Architecture

Codado is a high-performance autonomous coding harness designed for local-first execution.
- **Daemon (`crates/codado-daemon`)**: Background process owning sessions, model streaming, tool execution, background jobs, agents (child sessions), and persistence. Listens on loopback WebSocket with token authentication.
- **Desktop Client (`apps/desktop`)**: Primary UI built with Electron, React, Vite, and TypeScript. Supports live reasoning/thinking streaming, interactive tool cards, diff previews, image rendering, permission controls, and multi-session tabs. Finds newer releases and installs them on the user's click, handing the daemon over (`electron/updater.ts`, docs/UPDATES_PLAN.md).
- **CLI / TUI (`crates/codado`, `crates/codado-tui`)**: Terminal UI and headless command-line client (`codado run`, `codado daemon`, `codado upgrade`, `codado update --check`).
- **Core (`crates/codado-core`)**: Shared types, session/turn models, protocol events/commands, configuration schemas.
- **Tools (`crates/codado-tools`)**: 29 built-in tools covering filesystem, shell, search, inspection, agents, user interaction, and (opt-in) desktop control and a web browser; agents can work in their own git worktrees.
- **Provider (`crates/codado-provider`)**: Streaming client with support for DeepSeek, GLM, OpenRouter, and any OpenAI-compatible provider.
- **Store (`crates/codado-store`)**: SQLite database (`codado.db`) with append-only logs and content-addressed blob storage.
- **Shared SSH (`crates/codado-ssh`, `crates/codado/src/ssh.rs`)**: `ssh` and `scp` in an agent's command (any shell), and on Windows PuTTY's `plink` and `pscp`, run over one connection per server that the daemon keeps, passwords included; the real program does whatever it does not cover. See [docs/SHARED_SSH_PLAN.md](docs/SHARED_SSH_PLAN.md).
- **MCP (`crates/codado-mcp`, `crates/codado-daemon/src/mcp/`)**: an in-house Model Context Protocol client (stdio, Streamable HTTP, legacy SSE, OAuth) and the daemon's shared MCP servers, whose tools sessions use next to the built-in ones. See [docs/MCP_PLAN.md](docs/MCP_PLAN.md).

---

## 2. Available Built-in Tools (25 Tools)

Codado provides 25 first-class tools available during agent turns:

### File System & Code Exploration
1. **`read`**:
   - Inspect files with line numbering (`offset`, `limit`).
   - Supports images (PNG, JPG, GIF, WebP, BMP) — returns image attachments for vision-capable models.
   - Preserves UTF-8 BOM, transcodes UTF-16, refuses binary files.
2. **`write`**:
   - Create or overwrite files. Preserves existing line endings (CRLF/LF).
   - Hands what it replaced to `ToolCtx::history` after a successful write (so does `edit`), for "Rewind files" (see below).
3. **`edit`**:
   - Replace exact snippets (`old_string` $\rightarrow$ `new_string`).
   - Multi-tier matching ladder (exact match $\rightarrow$ LF match $\rightarrow$ unicode/typographic space match $\rightarrow$ trailing whitespace tolerance).
   - Fails safely if multiple matches exist unless `replace_all: true`.
4. **`file_outline`**:
   - Fast syntax-aware symbol overview without consuming token budget on full file contents.
   - Detects functions, structs, classes, interfaces, traits, enums, impls, types across Rust, TypeScript, JavaScript, Python, Go, and C/C++.
   - Returns symbol kinds, line numbers, signatures, and indentation.
   - **Guidance:** Use `file_outline` on large files (100+ lines) before reading to identify exact line ranges.
5. **`grep`**:
   - Fast regex/literal search across files with `.gitignore` filtering. Paged with deterministic sorting.
   - `symbol: true`: the pattern is one whole name; definitions (`fn`, `struct`, `class`, `def`, `interface`, `type`, `const`, `let`) come above references. This was the `find_symbol` tool, which still runs when an older session calls it but is not offered to models.
6. **`glob`**:
   - Filename and path pattern matching (`*.rs`, `src/**/*.tsx`). Newest files first.
7. **`list`**:
   - Directory hierarchy tree. Automatically collapses large subdirectories like `node_modules` and `target`.

### Execution & System
8. **`shell`**:
   - Run system commands with cancellation protection. A command still running after `limits.shell_timeout_ms` (2 min), or after the call's `timeout_ms`, is never killed: it goes on as a background job. When a job ends the session is told, and an idle one starts a turn for it (`limits.agent_wakes`; not after Stop, not in an agent's session).
   - On Windows: Runs inside a Job Object with `KILL_ON_JOB_CLOSE`, ensuring entire process trees are cleaned up.
   - **Memory guard** (`crates/codado-tools/src/memguard.rs`, `limits.memory_guard`, on by default): every process tree codado starts (commands, jobs, MCP and language servers) is watched. When the computer is almost out of memory and one tree uses at least half the RAM, that tree is stopped and the result says why. On Windows the job object also has a memory ceiling that follows what is left. Tests make the computer seem small with `memguard::pretend`; never fill real memory.
   - Supports `background: true` for long-running processes (dev servers, watchers).
   - **Hints** (`crates/codado-tools/src/hints.rs`): a command that only reads, searches or lists files (`cat`, `grep -r`, `find -name`, `Get-Content`) gets one line naming the tool for it, now and then (at most 4 per session), never when it pipes, writes or computes. It is in the result's metadata (`hint`): the model reads it, the person's view of the command does not show it.
   - **codado's own data:** a command that reaches codado's data or settings directories (the database, blobs, configuration, keys: by path, by `%LOCALAPPDATA%`/`$env:`/XDG spelling, or by working there) asks in the ask modes, allow-once only, and is refused in `Auto` unless `[safety] auto_waits` is on (then it asks); no rule allows it. Sessions are tidied with `agent_manage`/`agent_delete`, never by editing the database.
   - **Safety limits** (every tool, every mode, `Auto` included, and agents; [docs/security/HARD_LIMITS_PLAN.md](docs/security/HARD_LIMITS_PLAN.md)): `codado_tools::safety` reads the command (bash, PowerShell and cmd parsers) or the paths and URL of a call and reports hits by category (`download_run`, `install`, `new_dependency`, `persistence`, `weakening`, `credentials`, `hidden`, `codado`); `crates/codado-daemon/src/safety.rs` judges them under `[safety]` and combines the verdict with the ordinary one in `turn.rs::decide` (the marked `// ---- safety limits ----` call; the stricter wins). In `Auto` a hit whose category is `ask` runs and is noted (the session is never stopped; `refuse`, and codado's own fixed category, still refuse), unless `[safety] auto_waits` is on; in the ask modes an ask is a permission prompt, allow-once only. Refused calls end `denied` with `metadata.safety` and a `safety_hit` event. Only the user changes `[safety]` (Settings › Safety, `update_config`, config.toml). The corpus is `crates/codado-tools/tests/it/safety_corpus/`: add a line for every rule change, and never run a corpus command.
   - **Steer now:** when the user steers the session (`Delivery::Steer`, or promoting a queued message) while a command runs, the command gets one more second, then moves to a background job without being killed (`ToolCtx::detach`, `TurnCtl::detach_tools`). The call returns the output so far and the job id (metadata `moved_to_background: true`), so the steer is delivered at once instead of after the command. A plain Enter while codado works sends `delivery: steer` with `keep_tools: true`: it joins the turn at the next step and leaves the command alone (`Settings › Keyboard` can make it wait for the end of the turn). Only the user's steers do this, not daemon notes or a parent's messages.
9. **`job_output`**:
    - Inspect stdout/stderr from background jobs started by `shell`.
    - `wait_ms` (up to 30 min) waits for the job's end. Without it the call returns new output at once, or waits up to a minute for some.
    - A wait also ends when a message of the user joins the turn (`ToolCtx::wait_over`).
10. **`job_kill`**:
    - Terminate background jobs and clean up child processes.
11. **`git`**:
    - Dedicated read-only Git operations: `action: "status" | "diff" | "log" | "branch"`.
    - Protected by `GIT_TERMINAL_PROMPT=0` and timeout guards. Bypasses shell execution overhead.
    - `status` and `diff` run only in folders listed under `[git] trusted_dirs` in config.toml; in `Auto`, also in the session's own repository (never the home folder or above).

### Search & Network
12. **`web_search`**:
    - Web search with rich results (title, snippet, clean destination URL). See [docs/SEARCH_PLAN.md](docs/SEARCH_PLAN.md).
    - By default every engine with a key is asked at once and the results merged (reciprocal rank fusion, one entry per page, at most 8 results however many engines ran). `engine` names one instead (`serper`, `deepseek`, `brave`, `tavily`, `exa`, `langsearch`, `searxng`, `github`, `codado`, `bing`, `duckduckgo`), or `all` forces every engine. `[search] mode = "first"` asks one at a time with fallback.
    - Keys: set in Settings › Web search (`set_search_key`) or in the environment (`SERPER_API_KEY`, `BRAVE_API_KEY`, `TAVILY_API_KEY`, `EXA_API_KEY`, `LANGSEARCH_API_KEY`, optional `GITHUB_SEARCH_TOKEN`). DeepSeek search borrows the key of a provider on DeepSeek's own address. `github` runs only when named.
    - `codado` (Codado Search, codado's own server at `search.proxycore.io`, no key, on unless switched off) is the backup: asked when no engine above gave anything useful, or none is set up.
    - Bing's and DuckDuckGo's pages are a last resort, used only when all of that failed. Results that fail the on-topic check are dropped, not shown. DuckDuckGo is off by default.
    - Codado does not try to get past a bot check. A refusal rests that engine (30 minutes, doubling to 4 hours); HTTP 429 obeys `Retry-After`; a rejected key rests until the key changes. Answers are cached for 15 minutes. All of this is in memory.
    - A long query is shortened for each engine without a model call, and the output says how. A long query that finds nothing useful is tried once more with its key words.
    - One permission prompt names every host a search may reach; `allow_always` remembers them all (`NetworkTarget.host` is a space-separated list).
    - Aliases: `search`, `websearch`, `google_search`.
13. **`webfetch`**:
    - Fetch and render web pages (HTTP/HTTPS) as Markdown/plain text.
    - SSRF protection: Refuses loopback, link-local, private, and cloud-metadata addresses.

### Planning & Interaction
14. **`todo`**:
    - Maintain structured progress across multi-step tasks. Exactly one item in progress at a time.
15. **`ask_user`**:
    - Ask the user for decisions, clarifications, or preferences.
    - Parameters: `question` (string), `options` (optional list of choices), `allow_custom` (optional boolean, default true).
    - Renders interactive multiple-choice pills and custom text entry in the Desktop UI. Returns `User answered: "<choice>"`.
16. **`task` (Agents)**:
    - Start an agent: a child session (`Session.parent_id` + `Session.meta.agent`) with a fresh context, its own actor, transcript, queue, permission prompts and usage. It runs on its own while the session continues; the call returns at once with the agent's id (its session id).
    - Parameters: `prompt`, `description?`, `kind?` (`explore` | `general`, default `general`, or an agent type: built in such as `builder` or `reviewer`, the user's or an approved one of the project; [docs/AGENT_TYPES.md](docs/AGENT_TYPES.md)), `wait?` (default false: `true` waits for the report, interruptible by the user), `model?` (`provider/model`; when the session has a list of models for agents, one of those), `context?` (`none` | `summary`, default `none`: `summary` starts the agent with a summary of the lead's conversation ahead of the prompt, the lead's context left as it is; agents started together share one summary), `worktree?` (a `general` agent works in its own `git worktree` on a new branch cut from the lead's `HEAD`; default: the session's `agent_options.worktrees`; then the call is `Mutating` and asks in the ask modes), `carry_changes?` (with a worktree: copy the lead's uncommitted changes into it; without, the result warns that they are not there). Refused, with the reason, outside a git checkout, in a repository without commits or with submodules. Design: [docs/AGENT_WORKTREES_PLAN.md](docs/AGENT_WORKTREES_PLAN.md).
    - Kinds:
      - `explore`: read-only tools only (plus `ask_user`); cannot start agents.
      - `general`: every tool; the agent tools only below `limits.max_agent_depth` (default 1: agents do not start agents).
    - **Reports:** when an agent's turn ends, its outcome reaches the parent exactly once: to a running `agent_wait`, to an `agent_read`, or as a `subagent:<id>` message (data from another agent) that can start a turn of an idle parent, at most `limits.agent_wakes` (default 200) times per user message.
    - **Permissions:** an agent starts in its parent's current mode and is never looser: tightening the parent tightens its agents, loosening it does not loosen them. In `Auto` mode agents run in `Auto`. Its prompts are its own session's.
    - **Limits and lifecycle:** at most `limits.max_subagents` (default 32) running agents per session tree; more that the lead starts wait in line (`agents.rs`, `wait_for_place`), an agent's own are refused. Stop on the parent stops its agents; deleting it deletes them. Agents survive daemon restarts like any session.
17. **`agent_read`**: Without `agent_id`, one line per agent (status, current tool, tokens, cost, age); with it, the agent's status, messages since a cursor (`since`, from the previous read's `next`) and its final report. A report or message longer than the view shows is saved whole in the reader's saved-output folder, and the view names the file first; the lead opens it with `read` in any mode (also from the report note, which shows the first 4,000 characters).
18. **`agent_send`**: `{ agent_id, message, delivery?: "steer" | "queue" }`. Steers a running agent, or continues a finished one with its context intact.
19. **`agent_wait`**: `{ agent_ids?, until?: "any" | "all", timeout_secs? (default 600, max 1800) }`. Returns when the agents finish, on timeout, or as soon as the user sends a message (the message is delivered right after).
20. **`agent_stop`**: `{ agent_id }`. Stops the agent's running turn; its transcript stays readable.
21. **`agent_manage`**: `{ agent_id | agent_ids | all: "finished", action: "clear" | "compact" | "archive" | "unarchive" }`. Tidies the caller's own agents (its subtree) for reuse, one, several or every finished one per call (`compact` at most 20): `clear` takes its whole conversation out of its context (the user can restore it) so the next `agent_send` starts it fresh; `compact` summarizes it; `archive` / `unarchive` take it (and its agents) out of the user's session list and back. `clear` and `compact` are refused while it runs. Never asks.
22. **`agent_delete`**: `{ agent_id | agent_ids | all: "finished" }`. Deletes the caller's own agents and every agent below them for good: one, several (up to 1000), or every finished one (running ones, and ones with a running agent below, stay; a named running one is stopped first). Only the top of each branch is deleted, which takes the rest along. Asks in the ask modes (one prompt for the batch), allowed in `Auto`, refused in read-only mode.
23. **`desktop`**: `{ app?, actions: [...], screenshot?, coords?, guide? }`. `guide: true` returns what every action and argument does (the schema only names them) and does nothing else. Sees and operates apps on the user's screen (Windows, and Linux on X11, where element refs come from AT-SPI when the accessibility bus is there; Wayland is refused with the reason): several actions per call (`screenshot`, `zoom`, `elements` with `[eN]` refs from UI Automation or AT-SPI, `click`, `drag`, `scroll`, `type`, `key`, `set_value`, `invoke`, `wait_for`, `activate`, `windows`, `apps`), a settle wait after each action instead of sleeps, a report of what changed, and one screenshot at the end unless `screenshot: false`. With `app`, screenshots show only that app's windows (other apps greyed out), scaled to at most 1568 px / 1.15 MP; coordinates are pixels of the latest image. Opt-in (`[desktop] enabled`, Settings › Session defaults); the daemon leaves it out of sessions otherwise, and `explore` agents never get it. `Mutating`: refused in read-only mode, asks per app in the ask modes (`app:<name>`; the whole screen is the separate `screen` grant; a call that only lists apps needs none), allowed in `Auto`. Never acts on codado itself or its browser's windows, credential or UAC prompts, password managers, elevated apps, or (unless `[desktop] allow_apps` lifts it) terminals; never types into password fields; refuses system shortcuts while operating one app. A "codado is controlling" indicator frames the app while a call runs; the user moving the mouse or typing stops the call, and Ctrl+Alt+Esc ends the turn and pauses the tool until the user writes again. Design: [docs/DESKTOP_CONTROL_PLAN.md](docs/DESKTOP_CONTROL_PLAN.md).
24. **`browser`**: `{ actions: [...], tab?, private?, snapshot?, screenshot?, guide? }`. `guide: true` returns what every action and argument does (the schema only names them) and does nothing else. A real Chromium-family browser (an installed Chrome, Edge, Brave or Chromium, else Chrome for Testing downloaded from Settings) driven over the DevTools protocol (`--remote-debugging-pipe`, no port): several actions per call (`navigate`, `back`, `forward`, `reload`, `snapshot` with `[eN]` refs from the accessibility tree, `text`, `screenshot`, `click`, `hover`, `type`, `fill`, `select`, `check`, `key`, `scroll`, `upload`, `tabs`, `new_tab`, `switch_tab`, `close_tab`, `dialog`, `downloads`, `wait`, `wait_for`, `captcha`, `handoff`, `login`, `new_login`, `console`, `network`, `evaluate`, `viewport`), a settle wait after each input, a snapshot of the page at the end. One shared codado profile keeps sign-ins (`private: true` uses a throwaway context); per-session tabs `t1`, `t2`…; popups become tabs; downloads land in the session's saved-output folder; a visible window by default, headless as a setting. Never types passwords the model knows: `login` fills a saved login bound to its site (`browser-logins.json` beside config.toml), `new_login` makes, types and saves a strong password the model never sees, `handoff` gives the window to the user. Captchas: `auto` (free: the widget's box is activated with real input as soon as it is drawn; a check that greets a page a call has just opened is tried this way without being asked), `handoff` (the user), `solve` (2Captcha or CapMonster Cloud, a key in Settings › Browser, within `[browser] daily_cap_usd`; reCAPTCHA and Turnstile widgets only: the Cloudflare "Just a moment" page is hand-off only and `solve` refuses it). The browser starts with `--disable-blink-features=AutomationControlled`: attached over DevTools, Chromium otherwise reports `navigator.webdriver` as true and a check reads the window as a robot. Addresses follow the `webfetch` rules (http/https only, no link-local or metadata addresses, private ones only if allowed, never the daemon's port). Opt-in (`[browser] enabled`, Settings › Browser); `explore` agents get a read-only variant on private tabs (it reads the console and the network, and runs no scripts). Web development: `console` (messages and uncaught errors since the last look; listening turns on by itself only on local development pages, since page scripts can detect it; an action that makes the page throw says so, `metadata.errors`), `network` (the tab's requests, filterable; `id` gives headers and the response body; headers that carry credentials are never shown), `evaluate` (JavaScript in the page, its value as JSON, top-level await; only on `localhost`, `127.0.0.1`, `[::1]` and private hosts `[webfetch] allow_private_hosts` allows, never a public site in any mode), `viewport` (size, scale, mobile, touch, color scheme, presets `mobile`/`tablet`/`desktop`, per tab until reset). In the desktop app: a live view in a pane (`browser_view`: screencast frames, one in flight, acknowledged by the client; `browser_input`: the user's mouse, keys, address bar, history and dialog answers), the real window parked off screen and out of the taskbar while a pane is open (it keeps drawing: `--disable-backgrounding-occluded-windows`, no native occlusion), `browser_window` to pop it out or dock it back; a hand-off the user takes over (the bar's Take over, or popping the window out) runs unwatched, with no frame attached and nothing held to the URL rules, until they press Done or Skip, and the page is taken back before the agent acts (a page left on a refused address is cleared); clients say which monitor they are on (`browser_client`: the app's window, the TUI's terminal on Windows) and windows open there. `Mutating`: refused in read-only mode, asks per site in the ask modes (`site:<registrable domain>`) and every time for a paid solve, a password or an upload; a hand-off asks in every mode; otherwise allowed in `Auto`. A call stops when the page moves to a site it was not approved for (except in `Auto`). Design: [docs/BROWSER_PLAN.md](docs/BROWSER_PLAN.md).
25. **`agent_merge`**: `{ agent_id, action?: "merge" | "keep" | "discard" }`. Takes the work of one of the caller's own agents that ran in a git worktree: `merge` records its uncommitted work on its branch, then merges the branch into the caller's checkout (`git merge --no-ff`; a carried agent's work is applied as uncommitted changes), removes the worktree and deletes the branch; a conflict, or local changes in the way, are reported with the files and change nothing (never force-resolved). `keep` leaves the branch for the user; `discard` removes the worktree and deletes the branch. Merge and discard wait for the agent to finish. `Mutating`: asks in the ask modes, allowed in `Auto`, refused read-only. The user has the same choices in the desktop (the worktree bar under the agent's banner) and the TUI (`/worktree merge|keep|discard|diff`).
26. **`agent_board`**: `{ action?: "read" | "post", text?, since?, limit? }`. The board an agent group shares (the lead and every agent below it; `explore` agents do not get it): read the latest posts, or post a short note (at most 4000 characters) for every member. Posts wake nobody. Stored in the group root's saved-output folder, at most 2000 posts. Never asks. Design: [docs/CONNECTED_AGENTS_PLAN.md](docs/CONNECTED_AGENTS_PLAN.md) phase 2, with the manager disposition (`set_agent_options { manager: true }`) and the desktop's live group graph.
27. **`terminal`**: `{ id?, lines?, wait_ms? }`. Read-only: what the user's own terminals of this session printed. The user opens them in the desktop app (Ctrl+`), or an agent's fenced `powershell` / `bash` / `cmd` block gives them a Run button. It cannot type. Not for `explore` agents. Design: [docs/TERMINAL_PLAN.md](docs/TERMINAL_PLAN.md).
28. **`canvas`**: `{ path?, sizes?, full_page?, dark?, steps?, guide? }`. Read-only: renders a design (an .html, .svg or picture file, or a development page on this computer) in a hidden browser of its own and returns pictures plus what is measurably wrong (cut-off, covered, faint or overlapping text, missing pictures and fonts, sideways scrolling, script errors); `steps` scroll, click, hover, set a field, press a key, wait, zoom into a part or film a moment, with a picture after each; `guide: true` returns the design guide. A page reaches only its own folder's files and a fixed list of font and library hosts. The desktop app shows the same page live in the canvas pane (Ctrl+Shift+D). Design: [docs/CANVAS_PLAN.md](docs/CANVAS_PLAN.md).
29. **`memory`**: `{ action: "save" | "read" | "list" | "delete", name?, description?, text?, kind?, about?: "project" | "user" }`. Notes for later sessions about the project or the user (decisions, preferences, lessons, references), as Markdown files in codado's data folder. Never asks; refuses what looks like a secret; not for `explore` agents. The list of notes is in a session's context from its start and again after a compaction, together with the project documents the session had read. Off: `[memory] enabled = false`. Design: [docs/MEMORY_PLAN.md](docs/MEMORY_PLAN.md).

### MCP servers' tools
Besides the 29 built-in tools, a session gets the tools of the user's MCP servers (`[mcp.servers.<name>]` in `config.toml`, Settings › MCP) and of the approved servers of its project (`.mcp.json`), named **`mcp__<server>__<tool>`** with the server's own JSON schemas. Design: [docs/MCP_PLAN.md](docs/MCP_PLAN.md).
- **Tool search:** when the servers' schemas would take more than `[mcp] tool_search_threshold` percent (default 10) of the context window (`tool_search = "auto"`; also `on` / `off`), the request carries **`mcp_search { query, max_results? }`** (keywords, or `select:<name>,<name>`) instead of them; the tools it finds are loaded for the rest of the session (`Session.meta.mcp.loaded`).
- **Kinds and permissions:** every MCP tool is `Mutating` unless the user lists it in the server's `read_only_tools` (a server's `readOnlyHint` is shown, never trusted). Ask modes ask per call, with "always" for the tool (`{tool: "mcp__s__t", pattern: "*"}`) or the whole server (`mcp__s__*`, offered through `PermissionRequest.always_options`); `Auto` runs them; read-only mode refuses all but the marked ones. `explore` agents get only the marked ones; prompt helpers none.
- **Results:** text, images (attachments, like `read`'s) and resource links, capped by `limits.tool_output_chars` with the rest saved like other long output; a server's secrets are masked in it. A server's `notifications/tools/list_changed` reaches the next request; Stop sends `notifications/cancelled`; `tool_timeout_secs` (default 300) ends a call.
- **Project servers never run before the user approves them** (per directory and per server, bound to a hash of the entry; a changed entry asks again), cannot expand codado's own secrets, and lose to a user server of the same name. `.mcp.json` stays a protected file for the file tools.

---

## 3. Key Conventions & Best Practices

1. **Investigate Before Editing**:
   - Always locate and read code before editing. Never guess filenames, exports, or implementations.
   - Use `file_outline` or `grep` with `symbol: true` to quickly pinpoint code in large files.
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
  `dist` produces `apps/desktop/release/codado-<version>-win-x64.exe` on Windows, and `codado-<version>-linux-x86_64.AppImage` and `codado-<version>-linux-amd64.deb` on Linux (the version in `Cargo.toml`). Releases are built by the tag-triggered release workflow (`publish/overlay/.github/workflows/release.yml`), which lists every file in `SHA256SUMS.txt` (`scripts/release-files.mjs`); the file names are a contract with the updater (docs/VERSIONING.md).

## Forks, rewind, Optimize prompt

- **Forks** (`docs/FORKS_PLAN.md`, `crates/codado-daemon/src/forks.rs`): a fork is a session built from
  the stored rows of its source (`parent_id` + `meta.fork`, no `meta.agent`), so any old chat can fork.
  Copies carry no `usage`: the spend summary sums every row.
- **Removing** marks messages `discarded` + `removed_at`; the converter, compaction and resume already skip
  discarded rows. Idle sessions only. Files are not rewound: the model gets a one-time note about them.
- **Rewinding files** (`docs/CHECKPOINTS_PLAN.md`, `crates/codado-daemon/src/checkpoints.rs`): `write` and
  `edit` report each change (prior bytes, written bytes) to the `FileHistory` hook in `ToolCtx`; the daemon
  keeps the prior content in the blob store and a row in `file_changes` (session, message `seq`, call).
  `preview_file_rewind` / `rewind_files` plan per file (ready, conflict, unchanged, unavailable) from a
  message on, the session's agents included by time; conflicts are kept unless named in `overwrite`. A
  rewind records its own changes (`tool = "rewind"`), which is how it is undone (`meta.file_rewinds`).
  `shell` is not covered. A `ToolCtx` built outside the daemon sets `history: None`.
- **Optimize prompt** (`docs/PROMPT_HELPER_PLAN.md`, `crates/codado-daemon/src/prompt_helper.rs`): a hidden,
  short-lived session (`meta.prompt_helper`) with its own `ToolProfile` (read-only tools, its own system
  prompt, a step limit, never asks). Clients filter it with `isHiddenSession`.

