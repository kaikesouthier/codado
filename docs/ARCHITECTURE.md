# codado — architecture (Phase 1 contract)

codado is a fast coding-agent harness: one background **daemon** owns every session,
model stream, tool run and (later) SSH connection; thin **clients** attach over a local
WebSocket. Closing a client never stops work. The PRIMARY client is the **desktop app**
(Tauri 2 + React, Windows + Linux; see `docs/DESKTOP.md`, under `apps/desktop/`); the ratatui
TUI is a secondary client for terminal/SSH use; the same web frontend can later be served by
the daemon for browser/phone access.

This document is the contract parallel implementers build against. The shared types
live in `crates/codado-core` and are the source of truth; if this doc and core disagree,
core wins and this doc gets fixed.

## Goals that drive every decision

| Pain in opencode | Our answer | Measured by |
|---|---|---|
| Lag in big sessions | Virtualized transcript, per-part render cache, dirty-flag 60 fps cap, append-only storage, no full-history re-serialization per event | `bench render`, `bench store` |
| Thinking not live | Raw SSE parsing (no SDK buffering), reasoning deltas forwarded immediately, client coalesces per frame | `bench latency` (token→frame) |
| Context degradation | Phase 1: hard tool-output caps with head/tail; exact context meter. Phase 3: offload, cache-aware pruning, structured compaction | live meter, Phase 3 benches |
| Many parallel sessions | Daemon multiplexes N sessions; per-session task; WS subscription per session | `bench latency --sessions 50` |
| Images / files | Attachments are first-class parts stored as content-addressed blobs; vision models get image parts; `read` of an image returns an image | e2e tests, vision snapshots |

Performance targets (Phase 1, release build, this machine):
- TUI frame draw p99 < 8 ms with a 10 000-message session; idle CPU ≈ 0.
- Token arrival at daemon → drawn on screen: p50 < 20 ms, p99 < 40 ms, at 300 tok/s, with 1 and 20 concurrent streaming sessions.
- Load a 10 000-message session from SQLite < 300 ms. Daemon cold start < 150 ms. TUI first frame < 100 ms when daemon is up.

## Workspace layout

```
Cargo.toml                 workspace, [workspace.dependencies] pins every version
crates/
  codado-core/             shared types: ids, Session/Message/Part, protocol (commands + events),
                           provider-neutral chat types, Usage, ModelInfo, config schema. No I/O.
  codado-provider/         OpenAI-compatible streaming client: SSE parser, request builder,
                           DeepSeek + GLM profiles, retries, model catalog.
  codado-tools/            Tool trait impls: read, write, edit, shell, grep, glob, list, todo,
                           webfetch, job_output, job_kill, web_search, ask_user,
                           file_outline, git, task. Path safety, output caps, file-time tracking.
  codado-store/            SQLite persistence (dedicated thread + command queue) + blob store.
  codado-mcp/              Model Context Protocol client: JSON-RPC, stdio / Streamable HTTP /
                           legacy SSE transports, OAuth, server names; a test server (feature).
  codado-ssh/              one SSH connection per server for the agents' `ssh`, `scp`, `plink`, `pscp`
                           (docs/SHARED_SSH_PLAN.md); a test server (tests).
  codado-daemon/           session manager, agent loop, permissions, history→request converter,
                           axum HTTP/WS server, daemon.json discovery file; `mcp/` runs the
                           shared MCP servers (docs/MCP_PLAN.md).
  codado-tui/              ratatui client: app state, virtualized transcript, markdown, input editor,
                           sessions sidebar, permission overlay, attachments/clipboard, WS client.
  codado/                  the `codado` binary (CLI entry): `codado` (TUI, autostarts daemon),
                           `codado daemon [--foreground]`, `codado run "<prompt>"` (headless),
                           `codado sessions`, `codado stop`.
```

Dependency direction (no cycles): `core` ← everything. `provider`, `tools`, `store` depend only on
`core`. `daemon` depends on `core, provider, tools, store`. `tui` depends on `core` (+ `render` as a
dev/feature dep for snapshots). `testkit` depends on `core`. `bench` and `codado` depend on all.

## Data model (crates/codado-core/src/model.rs)

- IDs are ULID strings (sortable by creation time): `SessionId`, `MessageId`, `AttachmentId`,
  `RequestId` (permission requests), `JobId` (background shells).
- `Session { id, title, cwd, model: ModelRef, effort, permission_mode, status, created_at,
  updated_at, parent_id, usage: UsageTotals, message_count }`.
- `Message { id, session_id, seq, role: User|Assistant, origin: MessageOrigin, created_at, model,
  parts: Vec<Part>, usage: Option<Usage>, finish: Option<FinishReason>, error: Option<String> }`.
- `Session` also carries `group_id`, `tags`, `meta` and `queued: Vec<QueuedMessage>` (see Modularity).
- `Part` (tagged enum, `#[serde(tag = "type")]`):
  - `Text { text }`
  - `Reasoning { text, duration_ms }` — streamed live; kept for UI; round-tripped to the provider
    according to the provider profile (see Providers).
  - `ToolCall { call_id, name, input: String /* raw JSON, may be partial while streaming */,
    state: ToolState, output: Option<ToolOutput>, started_at, ended_at }`
    - `ToolState = Streaming | Pending | AwaitingPermission | Running | Completed | Error | Denied | Aborted`
    - Tool results live INSIDE the call part (one UI block). The converter expands them into
      `assistant.tool_calls` + `role:"tool"` messages for the API.
  - `Attachment { attachment: AttachmentMeta }` — images and files on user messages (and images
    returned by tools). `AttachmentMeta { id, name, mime, size, sha256, kind: Image{width,height} | Text | Binary }`.
  - `QuickReply { text }` — on a user message sent during a turn: the short answer given at once,
    beside the turn ([QUICK_REPLY.md](QUICK_REPLY.md)).
- `ToolOutput { content: String /* what the model sees */, is_error, truncated, metadata: serde_json::Value /* UI extras: diff, line counts, exit code */, attachments: Vec<AttachmentMeta> }`.
- `Usage { input_tokens, output_tokens, reasoning_tokens, cache_read_tokens, cache_miss_tokens }`;
  `UsageTotals` adds `cost_usd` and `last_context_tokens` (= input tokens of the most recent request,
  i.e. the live context size).

## Protocol (crates/codado-core/src/protocol.rs)

Transport: `axum` on `127.0.0.1:<port>` behind the daemon's own accept loop (port 0 → OS picks).
The daemon writes `<data_dir>/daemon.json = { pid, port, token, version, started_at }` (data_dir =
`%LOCALAPPDATA%\codado` on Windows, `$XDG_DATA_HOME/codado` elsewhere). Clients read it and connect,
but only trust it while a daemon holds `<data_dir>/daemon.lock` and the listener on `port` has
answered the identity challenge below.

- `GET  /v1/ws` → WebSocket. Text frames, JSON. The token goes in `Authorization: Bearer <token>`;
  `?token=<token>` is still accepted (non-browser clients, and browsers that cannot set headers).
  With neither, the upgrade is accepted provisionally and the **first frame must be
  `hello { ..., token }` within 5 s**, or the socket is closed (`unauthorized`, close code 1008);
  at most 8 such sockets wait at once, and a socket that did not authenticate in its upgrade
  request is limited to 8 MiB per message for its whole life (64 MiB otherwise), because the
  socket layer buffers a message before the handler sees it.
- `POST /v1/attachments?session_id=..&name=..` raw body, `Content-Type` = mime → `AttachmentMeta`.
  (Big binaries never go through WS base64.) Token as `Authorization: Bearer`; `?token=` is
  accepted only for requests without an `Origin` header (a page must use the header). Host, Origin
  and token are checked from the request head before a byte of the body is read; the body must
  keep flowing (30 s idle) and finish in 120 s.
- `GET  /v1/attachments/<id>` → raw bytes, same auth. Always `X-Content-Type-Options: nosniff`,
  `Content-Security-Policy: sandbox; default-src 'none'`, `Cross-Origin-Resource-Policy:
  same-origin`, `Cache-Control: private, no-store`. Only sniffed png/jpeg/gif/webp are served
  inline with their image type; everything else is `application/octet-stream` +
  `Content-Disposition: attachment` (the type the uploader declared is never replayed).
- `GET  /v1/health` → `{ ok: true }` for anyone. With `?nonce=<hex>` it adds
  `proof = hex(HMAC-SHA256(key = token, "codado-daemon-v1" || nonce))`: how a client proves it
  reached the daemon that owns the token *before* sending the token. With a valid
  `Authorization: Bearer` it also returns `{ version, pid, sessions }`.

Every route sits behind one router-wide screen (`server/guard.rs`), so routes added later are
covered by default: the `Host` must name the loopback interface (DNS rebinding); an `Origin`
header (only browsers send one) must be on an **exact allowlist** (`tauri://localhost`,
`http://tauri.localhost`, `https://tauri.localhost`, plus `CODADO_DEV_ORIGINS`, comma-separated
exact origins for a dev server; no wildcard ports, never `null`); no `Origin` is allowed (CLI,
TUI, Electron's main process, the handoff). Failures are 403. For the attachment routes only, an
allowed origin gets CORS (`OPTIONS` preflight answered without a token, `Access-Control-Allow-
Origin` echoed, `Vary: Origin`); `/v1/health` and `/v1/ws` never get CORS headers. Every response
carries `nosniff`, `Referrer-Policy: no-referrer` and `Cache-Control: no-store`.

The accept loop (`server/accept.rs`) closes a connection that has not delivered a request head
within 10 s (this also reaps idle keep-alive and silent connections), drops a peer that stops
reading for 60 s, caps open sockets at 256 (WebSockets included), and drains on shutdown.

`codado-client` never puts the token in a URL: it challenges `/v1/health?nonce=` first, refuses a
listener whose proof is missing or wrong (the token is never sent to it), checks that a daemon
holds `daemon.lock` next to a discovered `daemon.json` and that `hello.pid` equals the pid in
`daemon.json`, and then connects with `Authorization: Bearer`. A daemon older than this scheme
cannot answer the challenge; stop it with `codado stop --now` once.

WS envelope:
```jsonc
// client → daemon
{ "id": 7, "cmd": { "type": "send_message", "session_id": "...", "text": "...", "attachments": ["01J..."] } }
// daemon → client: response to a command
{ "type": "response", "id": 7, "ok": true, "result": { ... } }      // or "ok": false, "error": { code, message }
// daemon → client: event
{ "type": "event", "event": { "type": "part_delta", ... } }
```
First command on every socket must be `hello { protocol_version, client, token? }`, else the socket is closed (`token` is required there when the upgrade request carried no credential).

Commands (`Command` enum): `hello`, `list_sessions`, `create_session { cwd, model?, title? }`,
`get_session { session_id }` → `{ session, messages }` (full snapshot), `delete_session`,
`rename_session`, `subscribe { session_id }`, `unsubscribe`, `send_message { session_id, text,
attachments, delivery: queue | steer | interrupt, origin? }`, `abort { session_id }`,
`respond_permission { request_id, decision: allow_once | allow_always | deny, note? }`,
`set_model { session_id, model, effort? }`, `set_permission_mode`, `list_models`, `refresh_models`,
`scrub_store` (the second step of a "delete and scrub": after `delete_session` the daemon truncates
the WAL and rewrites the database without its free pages; it blocks every write while it runs, so
clients offer it as an explicit action and never send it on their own),
`shutdown { mode: graceful | handoff | now }`.

Store-backed queries for the desktop app (`docs/desktop/PROTOCOL_ADDITIONS.md`; `codado-store`
computes them, see "Storage"):
- `search_sessions { query, limit? }` → `{ results: [{ session_id, message_id?, title, snippet,
  highlights: [[start, end]], updated_at }] }`. One hit per session (its best document: the title,
  `message_id` null, or one Text/Reasoning part), ranked by bm25 (title matches weigh most) and
  then by the session's `updated_at`; at most 200. `query` is plain words: ANDed, case- and
  diacritic-insensitive, FTS5 operators mean nothing, CJK matches inside runs without spaces, and
  the last word is a prefix while it is being typed (no trailing whitespace). `snippet` is one
  line of plain text, never HTML (control, bidi and zero-width characters removed, `…` where
  cut); `highlights` are half-open ranges counted in Unicode scalar values, not UTF-16 units (a
  JS client indexes `Array.from(snippet)`).
- `usage_summary { since }` → `{ total_usd, by_provider: [{ provider, usd, input_tokens,
  output_tokens, cache_read_tokens }], by_day: [{ day, usd }], sessions_finished, sessions_failed }`
  over the messages created at or after `since`: spend is `Message.usage.cost_usd` (0 when the
  provider reported none), the provider is `Message.model` before its first `/`, `day` is the
  local `YYYY-MM-DD` of the daemon's machine, and a session counts as finished or failed by its
  latest turn-ending assistant message (`error` finish or error text: failed; `aborted`: neither).
  The daemon writes the cost of every request into `Message.usage.cost_usd` (the provider's own
  figure, else the catalog price), so this sum matches the session totals.

The other desktop additions (same document; additive, `protocol_version` stays 1, and clients
treat each as optional), implemented in `codado-daemon` (see `docs/handoff/codado-daemon.md`):
- `list_files { session_id? | cwd, query, limit? }` → `{ files: [{ path, is_dir, size }],
  truncated }` for `@` mentions: an ignore-aware walk of the directory (`codado_tools::walk`, the
  walk of grep and glob: secret-named files, protected locations and `.git` never listed),
  cached per directory for 10 s or until a `write`, `edit` or `shell` call runs, at most 50 000
  entries, fuzzy-ranked (subsequence; word starts, the file name and short paths win); an empty
  query lists the most recently modified files.
- `get_config` / `update_config { patch }` → `{ config: ConfigView }`. The patch is a JSON
  merge-patch on config.toml limited to `ui.*`, `default_model`, `default_effort`,
  `permission_mode`, `resume_on_start`, `quick_reply`, `agent_models` (the models agents of new
  sessions may use) and `providers.<id>.{model_filter, curate_models, discover_models, context_sizes}`;
  anything else (base URLs, headers, key names, `shell`, `limits`, adding or
  removing a provider) is `forbidden_field`. Written atomically (owner-only) and applied at once
  (new sessions get the new defaults; changed providers are rebuilt). `ConfigView` is `Config`
  without `api_key`, with every header value `"<redacted>"`, `base_url` without credentials, and
  `has_api_key` + `api_key_hint` (`"…"` + last 4 characters) per provider. `config_updated {
  config }` goes to every client.
- `set_api_key { provider, key | null }` → `{ provider, has_api_key, api_key_hint }`: 8-512
  printable ASCII characters without whitespace, written to `<config_dir>/.env` as
  `<api_key_env or profile default or ID_API_KEY>="..."` atomically and owner-only, kept in the
  daemon's in-memory key map and handed to the rebuilt provider; never in the process
  environment (no child can inherit it; the variable name also joins the live `[shell]
  env_deny`, and `CODADO_LOADED_SECRETS` on Windows), never sent back, logged or put in an event. `test_provider { provider }` → `{ ok,
  latency_ms, models, error }` asks the provider's configured endpoint for its model list and,
  for OpenRouter (whose model lists answer any key, even a made-up one), its `GET <base_url>/key`,
  so a rejected key is `ok: false` (errors redacted; no request without a key when the profile
  needs one, OpenRouter included).
- `list_providers` → `{ providers: [ProviderStatus] }`, `get_workspace_info { cwd }` → `{ cwd,
  is_git, branch, dirty_count, ahead, behind, remote_host, dirty_known, upstream }` (the hardened
  git invocation of the session context; here `git status` runs only in `[git] trusted_dirs`, so
  `dirty_known` is false elsewhere; the remote's host only, never its user name or token),
  `list_allow_rules { session_id }` → `{ rules: [{ id, tool, pattern, created_at }] }` with ids
  stable for a rule's content, `remove_allow_rule`, `list_jobs { session_id | null }` → `{ jobs:
  [Job] }`, `update_queued` / `remove_queued` / `promote_queued` (a queued user message; promote
  makes it a steering message).
- `set_watch { session_id, objective, settings }` → `{ watch: WatchStatus }`, `get_watch` →
  `{ watch: WatchStatus | null }`, `clear_watch` → `{}`: the watchguard (see "Modularity").
- `abort` answers `{ "returned_queue": [QueuedMessage] }`. A command type the daemon does not know
  is answered with error code `unknown_command` (a known command with bad fields stays
  `bad_request`). Error codes: `session_not_found`, `request_not_found`, `unknown_model`,
  `invalid`, `shutting_down`, `internal`, `forbidden_field`, `provider_not_found`, `not_found`,
  `bad_request`, `unknown_command`.

Events (`Event` enum). Every client receives session-level events for ALL sessions
(`session_upserted`, `session_deleted`, `session_status`, `usage_updated`, the permission events,
`models_updated`, notices without a session, and the additions `session_activity`,
`provider_status`, `job_started`, `job_exited`, `config_updated`, `watch_status`); message/part events only for
subscribed sessions:
- `message_started { session_id, message }` (empty parts)
- `part_started { session_id, message_id, index, part }`
- `part_delta { session_id, message_id, index, delta }` with `delta = text | reasoning | tool_input | tool_output` (string)
- `part_updated { session_id, message_id, index, part }` (full replacement; tool state changes, finalization)
- `message_finished { session_id, message_id, usage, finish, error }`
- `permission_requested { session_id, request: PermissionRequest }`, `permission_resolved { request_id, decision }`
- `usage_updated { session_id, totals, context? }`: `context = { system, tools, conversation,
  reasoning }` is an estimate (characters / 4 for the system prompt, tool specs and earlier
  reasoning; the rest is conversation) that adds up to `totals.last_context_tokens`
- `notice { session_id?, level, message }` (retries, warnings)
- `session_activity { session_id, kind: thinking | text | tool | waiting | idle, tool?, title?,
  tokens_per_sec?, step, turn_started_at?, last_token_at? }`: at most once a second per running
  session and only when something changed, plus one `idle` when the turn ends (`waiting` = for
  the model's first token or for a permission answer; `step` = model requests in the turn)
- `provider_status { status: { id, profile, has_api_key, connected?, latency_ms?,
  rate_limited_until?, last_error?: { code, message, at }, models } }` when a provider's status
  changes (connectivity and time to first byte from real requests and `test_provider`,
  `rate_limited_until` from 429 / `Retry-After`)
- `job_started { job }` / `job_exited { job }` with `job = { job_id, session_id, command, pid,
  started_at, status: running | exited, exit_code, ended_at }` (a start is always announced
  once, before the exit)
- `config_updated { config: ConfigView }`
- `watch_status { session_id, watch: WatchStatus | null, notify }` (session-level): a session's
  watch changed; `notify` is true once, when a check ended the watch

Activity, provider status, jobs, configuration and watch status are not part of a `SessionSnapshot`
(`Event::in_snapshot()` is false): the socket's snapshot skip window never drops them.

Delta coalescing: the daemon sends the FIRST delta of a part immediately, then batches
subsequent deltas of the same part and flushes every 16 ms or on part end. Clients additionally
coalesce at frame rate. Order of events per session is strictly preserved.

## Providers (crates/codado-provider)

```rust
#[async_trait]
pub trait Provider: Send + Sync {
    fn id(&self) -> &str;
    fn models(&self) -> &[ModelInfo];
    async fn stream(&self, req: ChatRequest, cancel: CancellationToken)
        -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError>;
}
```
- One implementation, `OpenAiCompatProvider`, parameterized by a `ProviderProfile` (DeepSeek, GLM,
  Generic) that encodes quirks: thinking/effort params, reasoning round-trip policy, usage field
  names, image support, error-code mapping. See `docs/research/deepseek.md` and `glm.md`.
- SSE parser is hand-written, incremental, zero-copy where practical; ignores `:` comment lines
  (keep-alives); handles `\r\n`; tolerates `data:` without space; surfaces mid-stream error JSON.
- `StreamEvent = ReasoningDelta(String) | TextDelta(String) | ToolCallStart { index, id, name } |
  ToolCallArgsDelta { index, delta } | Usage(Usage) | Finish(FinishReason)`.
- Retries: connect errors, 429, 500/502/503/504 BEFORE the first streamed byte → exponential backoff
  with jitter (respect `Retry-After`), max 5, emitting `notice` events. After streaming began, a
  failure ends the message with `finish = error` (the user can retry).
- Model catalog: built-in table (context window, max output, modalities, prices) merged with
  `GET /models` when available (`Provider::refresh_models`). `Provider::verify_key` (default:
  nothing to check) is the key check of `test_provider` for providers whose model list does not
  need the key: OpenRouter asks `GET <base_url>/key`.
- Prices from a gateway: a "new-api" gateway (what many OpenAI-compatible resellers run; its
  `/models` entries list `supported_endpoint_types`) lists no prices, so an `openai_compat`
  provider whose models lack them reads `GET <host>/api/pricing`. A per-token model costs
  `model_ratio` × 2 USD per million input tokens times the default group's ratio; output costs
  that times `completion_ratio`, cache hits that times `cache_ratio`. Per-call, expression-billed
  and plugin-billed models get no price. A model without a price costs nothing in the totals.
- Secrets and server text: `base_url` may not carry a user name, password, query or fragment
  (keys go in `api_key`, `api_key_env` or `headers`); logs and errors name URLs only through
  `redact_url`; reqwest errors lose their URL (`without_url`); redirects are not followed; text a
  server sends back is scrubbed before anything stores or shows it (the request's credentials are
  masked, control characters become visible escapes). Types holding secrets must not derive
  `Debug` (`ProviderConfig`, `DaemonInfo`: redacting impls in `codado-core`).

Configuration: `%APPDATA%\codado\config.toml` (`$XDG_CONFIG_HOME/codado` elsewhere):
```toml
default_model = "deepseek/deepseek-flash"
default_effort = "high"
permission_mode = "ask_writes"         # auto | ask_writes | read_only
[providers.deepseek]
profile = "deepseek"
base_url = "https://api.deepseek.com"
api_key_env = "DEEPSEEK_API_KEY"       # or api_key = "..."
max_concurrent = 8                     # optional: the most requests at once, all sessions together
requests_per_minute = 60               # optional; neither is needed (see "The request gate")
[providers.glm]
profile = "glm"
base_url = "https://api.z.ai/api/coding/paas/v4"
api_key_env = "ZAI_API_KEY"
[shell]
program = "auto"                       # auto → Git Bash if found, else pwsh, else powershell
env_deny = []                          # more variable names no child process may inherit
env_passthrough = []                   # credential-looking names children may still inherit (GH_TOKEN...)
[permissions]                          # user-only settings; the model cannot change them
network = "ask"                        # webfetch in read_only mode: ask | deny | allow
ask_outside_reads = false              # true: every read outside the session directory asks
[webfetch]
enabled = true
allow_private_hosts = []               # names, IPs or CIDRs on private networks webfetch may reach
use_system_proxy = false               # a proxy resolves names itself, outside the address checks
[search]                               # how web_search picks engines; keys live in .env (Settings › Web search)
mode = "all"                           # all: every ready engine at once | first: one at a time with fallback
order = ["serper", "deepseek", "brave", "tavily", "exa", "searxng"]   # priority; the scrapers always come last
disabled = ["duckduckgo"]              # engines switched off
max_results = 8                        # unless the model asks otherwise (1 to 30)
cache_minutes = 15                     # 0 keeps nothing
searxng_url = ""                       # your own SearXNG server
[git]
trusted_dirs = []                      # folders where the daemon may run `git status` at session start
[checkpoints]                          # what write/edit replaced, for "Rewind files" (docs/CHECKPOINTS_PLAN.md)
enabled = true
max_file_mb = 8                        # larger prior content is not kept (that file cannot be rewound)
session_budget_mb = 256                # over it, a session's oldest kept content goes first
keep_days = 30                         # 0: kept as long as the session
[ssh]
share = true                           # agents' `ssh` shares one connection per server (docs/SHARED_SSH_PLAN.md)
[ui]                                   # client settings; unknown keys are kept
theme = "dark"                         # dark | light | system (desktop)
font_size = 14
notifications = true
```
The daemon also loads a `.env` file from the config dir (and `CODADO_ENV_FILE` if set) into its
own environment at startup. A key or token in `.env` replaces a variable of that name that is already
set (what the user saved in codado wins); other variables there do not. A `.env` value with a NUL byte or over 32 767 UTF-16 units is skipped
with a warning that names only the variable; a `config.toml` parse error names the line and
column, never the offending text. The daemon resolves each provider's key when it builds the
provider (a key set with `set_api_key` while it runs, else `api_key`, else the variable
`api_key_env`, the profile's default variable or `<ID>_API_KEY`) and hands it over in memory.
`update_config`, `add_provider`, `update_provider` and `remove_provider` edit config.toml in
place through `toml_edit` (comments, key order and untouched keys are kept; only the
`[providers.<id>]` entries concerned change), and `set_api_key` edits `.env` line by line (other
lines and comments are kept). `[providers]` extends the built-in `deepseek`, `glm` and
`openrouter` entries rather than replacing them: an entry named after one changes only the fields
it sets (another `profile` replaces it), and `enabled = false` removes a provider
(`config_load::parse_config`), so the built-in defaults are never copied into the file. Both write atomically and owner-only; `DaemonOptions::config_dir`
(default `codado_core::paths::config_dir()`) says where.

**Child environments.** No process codado starts for the agent (shell commands, background jobs,
`git`, `cmd /c ver`) inherits a provider key, whatever way it reached the daemon: a `.env` file
codado loaded (`CODADO_LOADED_SECRETS`), a user or system variable, the shell that launched the
daemon, or a configured `api_key_env` (the daemon adds each one to `[shell] env_deny`). On top of
that, any variable whose name ends like a credential (`*_API_KEY`, `*_TOKEN`, `*_SECRET`,
`*_PASSWORD`...) or is one (`TOKEN`, `API_KEY`, `PASSWORD`, `SECRET`...) is removed unless listed in `[shell] env_passthrough`, which never overrides the
provider keys. All of it goes through one function, `codado_tools::childenv`; the daemon's own
`git` starts with an empty environment plus an allowlist (`childenv::essential_env`).

## Agent loop (crates/codado-daemon)

Per session one `SessionActor` (tokio task + mpsc inbox). `send_message`:
1. Persist the user message (text + attachment parts). Status → `running`.
2. Build `ChatRequest`: a STATIC system prompt identical for every session (so all sessions
   share the provider's prefix cache) + converted history + tool specs in fixed order. The
   per-session environment block (OS, shell, cwd, date, git summary) and AGENTS.md are computed
   once per session and injected as the leading part of the first user message. History conversion rules:
   tool calls/results expand to API messages; images → image content parts if the model supports
   vision, otherwise a text placeholder; text-file attachments inline as fenced blocks with name;
   reasoning round-trip per profile.
3. Stream. Each `StreamEvent` updates the in-memory message and emits events. Store checkpoints
   the streaming part at most every 500 ms and at part end.
4. On finish with tool calls: for each call parse args (invalid JSON → error result fed back to the
   model), check permission (may emit `permission_requested` and wait), run. Read-only tools run
   concurrently; mutating tools run sequentially in call order. Shell output streams as
   `tool_output` deltas. Then loop to step 2.
5. Stop when the model finishes without tool calls, on abort (cancel token: stream dropped, tools
   killed, parts marked `aborted`), on error, or at `max_steps` (default 500).
Usage per request updates `UsageTotals` (cost from catalog prices; cache-hit tokens priced separately).

A message the user sends during a turn also gets a quick reply (`quick_reply.rs`,
[QUICK_REPLY.md](QUICK_REPLY.md)): one small request beside the turn, built like the turn's own.

Keeping the context inside the window (`turn.rs`, `compact.rs`):
- **Per-step output budget.** Each tool caps its own output (a read up to 90 000 characters, a
  fetch up to 100 000), and nothing used to cap a whole step. Now, when a step's calls start, the
  room below the compaction ceiling is worked out from the last request's measured context and
  its answer. That room, three quarters of it as characters, is shared by the step's outputs
  (`Turn::fit_output`). An output over its share keeps its head and tail with a note: what was
  left out, and to ask for less. The calls still running keep at least 4 000 characters each.
- **Proactive compaction** runs before a step at the ceiling. A summarizer failure leaves the
  history as it is; it is asked again that turn only once the context grew by a thirtieth of the
  ceiling. The exception is past the model's window:
  there it compacts anyway, with the fallback checkpoint if need be. A provider that accepts
  more than the window it lists would otherwise get a context the model is lost in.
- **The summary.** It is asked to stay under about 3,000 words, condensing finished work, so it
  does not grow with every compaction. Its output limit is 16 384 tokens (less if the model
  allows less). One cut off at the limit is asked for once more, shorter, before falling back; one
  that failed on an outage is asked for once more after 3 s. It reads up to 180 000 characters of
  history, or as many characters as the model's window has tokens when that is more; when the history
  is longer, tool outputs are cut further first (`TOOL_OUTPUT_CAPS`).

What the model is told besides the conversation (`situation.rs`): `Part::Note`s, rendered as
`<system-reminder>` text and never rewritten, so the prefix cache holds. One goes with the user's
message (time, time away, context use, a stopped or failed last turn, a changed mode, branch or
instructions file); during a turn another follows after 30 minutes, 20 % more context, a compaction or
a mode change. What was last announced is in `Session.meta.situation`.

**The request gate** (`gate.rs`). Every request to a provider (a turn's, a compaction's, a watchguard
check's) goes through `hub.gate.stream(provider, req, asker, cancel)` instead of `provider.stream(req, cancel)`:
- A *place* covers one request, from sending it to the end of its answer. Not the tools between two
  requests and not the pause before a retry, so whoever holds one never waits for another: no deadlock. It is
  given back when the stream ends, fails, is dropped or cancelled.
- No limit configured and nothing refused: no limit. A 429 teaches one, per provider and model: half of
  what was under way (requests sent before it, refused or answered, neither halve it again nor undo it). One more
  may be tried after a round of answers, later if that was refused. Forgotten after 10 minutes in which it held
  nobody back. A 429 inside an answer counts when the error's status, code or type says so.
- Many keys have one limit for every model together. A model refused with at most one request of its own under way, or
  fewer than it took before, while other models had some, teaches a limit for the whole provider, and the
  agents' free place counts there. Two tries in a row that go through drop it: it was not the provider's.
- `max_concurrent` and `requests_per_minute` hold for the whole provider, whatever is learned.
- Order: sessions of the person (leads, forks, the prompt helper, watchguard checks), first come first
  served; then agents, one agent tree after the other. Where three or more fit, agents leave one place free.
- `Asker::of(hub, session)` decides that by itself; `Asker::person(session)` is for a request a person waits
  for. `.telling(f)` hears when it waits. A turn then shows `waiting`, "for the provider"; a stop ends it at once,
  and a daemon that stops leaves it to the next one.
- The provider announces a retry before its pause (`StreamEvent::Retrying`) and keeps it as a moment, not a
  duration: the gate waits for that moment and a new place, then polls on. `gate::Clock` is for a time limit on a
  request: it stands still while the request waits.

Unattended turns (`turn.rs`):
- **Outages.** A step that fails because the provider is unavailable (`ProviderError::is_outage`, or an
  answer the provider broke off) waits 15 s, doubling to 10 minutes, or as long as `Retry-After` says,
  and asks again, within `limits.outage_wait_secs` (default 12 h). Only when the provider has answered in
  this session before; at most 6 times after an answer had begun (each was paid for). A stop ends
  the wait, a message ends it by asking at once.
- **Unfinished answers.** One cut off at the output limit, or with neither text nor a call, gets a note
  asking it to go on (`Turn::go_on`), at most 3 times in a row.
- **Repeated calls.** From the third identical call with an identical result on, the result says so
  (`Turn::repeated`); waiting tools (`job_output`, `agent_*`, `browser`, `desktop`) do not count.

Permissions (`permissions.rs`, the real trust boundary: the model can be steered by anything it
reads, so every decision is made by the daemon on what a call will actually do):
- Modes. `auto` allows everything (webfetch still refuses private and metadata addresses: that is
  the tool's own check). `accept_edits` auto-allows write/edit inside the cwd but asks for
  shell/job_kill. `ask_writes` (default) auto-allows read/grep/glob/list/todo/job_output and asks for
  write/edit/shell/job_kill. `read_only` denies mutating tools.
- One reading of a call. Before anything looks at it the daemon calls `Tool::normalize` (canonical
  parameter names and coerced values; two spellings of one parameter with different values are an
  error) and uses that single value for the title, the decision, the prompt text and `run`. Paths
  come from `Tool::target_paths`, resolved with the same `ToolCtx::resolve` the tool opens files
  with, then followed through symlinks and junctions (`real_path`); a tool that cannot name its
  targets, or a path parameter that is not a string, makes the call ask (fail closed). Just before a
  call starts the targets are computed again and the call is refused if they changed since the
  decision or since the user approved it, or if the session was switched to `read_only` meanwhile.
  The shell prompt shows the full script text, the resolved workdir and the background flag, taken
  from the normalized arguments; its last line is always `(in <folder>)`, the only line a client
  reads as the folder (a command cannot fake one); a call whose prompt would be empty never reaches
  the user as an empty request.
- Windows network and device paths (`\\server\share`, `//host/x`, `\\?\UNC\...`, `\\.\pipe\...`, `NUL`,
  `COM1`...) ask (are refused in `read_only`) before any file-system call: looking them up would
  already contact the remote machine with the user's credentials. File tools also refuse them.
- Reads. Secret-named files (`.env` variants, SSH/cloud/CLI credential files, `*.pem`, `*.key`,
  `*.tfvars`, `.git/config`, shell history...) and anything under a protected location (codado's data
  and config directories incl. `daemon.json`, `codado.db` and `.env`, `~/.ssh`, `~/.aws`, `~/.kube`,
  `~/.docker`, `~/.gnupg`, `~/.config/gh` and gcloud, browser profiles, token and credential files
  in a dot-folder of the home directory) ask outside `auto`. On Windows, links are followed one
  step at a time and a link to a network share is reported as that network path without opening it.
  `grep`, `glob` and `list` skip secret-named files and protected directories while walking and say
  how many they skipped; naming such a file explicitly asks. A plain read outside the session
  directory does not ask (sibling repositories and dependency sources are legitimate reads) unless
  `[permissions] ask_outside_reads = true`.
- Writes. Protected files always ask, in every mode but `auto`, and only a rule naming exactly that
  path (never `*` or a directory rule) can allow them: anything inside a `.git` directory (config,
  hooks, attributes), CI workflows, `.vscode`/`.idea`/`.husky`/`.devcontainer`, `.cargo/config*`,
  `.envrc`, `AGENTS.md`/`CLAUDE.md`, `.mcp.json`, shell start-up files, `.gitconfig`, `.npmrc`,
  `.hg`, `.claude/settings*.json`, `.yarnrc*`, `Directory.Build.*`, `conftest.py`,
  `.pre-commit-config.yaml`, credential files and codado's own state. Matching is by whole path component (so `.gitignore` and
  `src/git/config.rs` stay ordinary), case-insensitive on Windows, ignoring trailing dots and
  spaces and refusing `:stream` suffixes. `accept_edits` is not a sandbox: edits to build scripts,
  manifests and tests still run on the next build.
- `webfetch` is a network tool. Outside `auto` it asks the first time per host (host and a non-default
  port are one grant) and always asks for URLs that can carry data out (query string, fragment,
  credentials, an unusually long host name, a path with a segment over 64 characters, a hex or
  base64-looking segment of 32 or more, or over 200 characters in all). In `read_only` mode `[permissions] network` decides:
  `ask` (default), `deny` or `allow`. The prompt shows the full normalized URL. The tool itself
  refuses loopback, private (RFC 1918), CGNAT, link-local, unique-local, multicast, documentation
  and cloud-metadata addresses (including IPv4-mapped, NAT64 and 6to4 spellings and names such as
  `localhost`, `*.local`, `*.internal`) on the first URL, on every address a name resolves to (the
  client's own resolver drops non-public answers, so the connection goes to the address that was
  vetted) and on every redirect hop; a redirect to another host is handed back to the model, which
  has to ask again. `[webfetch] allow_private_hosts` lists private hosts the user accepts;
  link-local and metadata addresses stay blocked whatever is listed. The system proxy is not used
  unless `[webfetch] use_system_proxy = true`.
- Rules. `allow_always` remembers a rule for the session: the exact path for write/edit (and the read
  family), the host for webfetch, and for shell either a read-only command prefix from a short
  allowlist (`ls`, `pwd`, `git status|log|diff|show`, `cargo check|clippy|test|build`, `npm test`...)
  or the exact command text; a prefix rule never covers a chain, pipe, redirection or
  substitution, nor options that write, run programs or change configuration (`git --output`,
  `git -c`, `cargo --config`, `cargo -Z`, `npm --script-shell`...) or a path outside the session
  folder; one matcher decides, and a rule never follows a command to another working directory.
  Approving one call answers only the other waiting calls the new rule allows. A path rule names
  exactly one path: a pattern with `*` or `?` is never stored for the path tools (such a call is
  offered once) and such rules stored by older versions are dropped when a session loads. `*` is
  the "any call" rule of the other tools (an MCP tool, the browser's sites) and never covers a
  protected path.
- Prompt text. Control characters, bidi overrides and zero-width characters in a request's title or
  detail are replaced by visible escapes (`\x1b`, `\u{202e}`), the request carries a warning, and a
  pattern containing them is not offered for "allow always". The terminal clients repeat the
  escaping on their own (`codado_view::display_safe`), so they hold for a daemon that does not.
- What "always" would remember is on the prompt. For a shell command the TUI and `codado run` say
  whether the rule is a read-only prefix (`git status (prefix)`: also matches `git status --short`)
  or the exact command (`python build.py (exact)`), using the same allowlist the daemon matches with
  (`codado_core::shellrule`). A request without a pattern (a protected file, a network path, a URL
  that can carry data, a call whose targets cannot be determined) offers allow once or deny only:
  the client shows no "always", and `A` (TUI) or `a` (`codado run`) does nothing instead of
  silently meaning "once".
- In-band text is data. No decision depends on tags inside model-visible text. Tool results, file
  content, attachment names and web pages are neutralized before they reach the model
  (`<system-reminder>` tags and line-initial `[from ...]` prefixes are made inert, so the system
  prompt can give authority to those markers); the origin a client may claim for a message is
  limited to `user`, `session:<id>`, `orchestrator` and `watchguard`.
- Git at session start. The daemon reads the branch and recent commit subjects with `git` started
  from an empty environment (no provider key), without system configuration or optional locks, and
  with every program-running setting (`core.fsmonitor`, pager, hooks path, `diff.external`, ssh and
  credential helpers) overridden on the command line. `git status` (which runs content filters named
  in the repository's own configuration) runs only for folders listed in `[git] trusted_dirs`. The
  `git` tool's `status` and `diff` follow the same rule, except in `auto`, where they also run in the
  session's own repository (`gitcmd::auto_root`: never the home folder or above; the shell could
  run the same commands there unasked).
- Background jobs. Switching a session to `read_only` stops its running jobs (their output stays
  readable with `job_output`) and says so; stopping a turn names the jobs that keep running; on Unix
  the job registry journals each job's process group in `<data_dir>/jobs.json` so the next daemon
  stops leftovers of a crash (Linux; Windows uses a Job Object with kill-on-close).

## Tools (crates/codado-tools)

```rust
#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;                       // name, description, JSON schema
    fn kind(&self) -> ToolKind;                       // ReadOnly | Mutating
    fn title(&self, input: &Value) -> Option<String>;
    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo; // title + detail + allow-always pattern
    // Defaulted, additive: the one reading of a call that every permission decision uses.
    fn normalize(&self, input: Value) -> Result<Value, String>;                 // canonical names, coerced values
    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>>; // None = cannot tell: ask
    fn network_target(&self, input: &Value, ctx: &ToolCtx) -> Option<NetworkTarget>; // webfetch: url, host, flags
    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput;
}
```
`ToolCtx { session_id, cwd, cancel, output: OutputSink /* streaming deltas */, files: Arc<FileTimes>,
blobs: Arc<dyn BlobStore>, limits: Limits, jobs: Arc<JobRegistry>, shell: ShellConfig,
supports_images, policy: Arc<ToolPolicy> /* protected locations, webfetch settings, saved-output directory */ }`.
`codado_tools::access` is the one place that answers "is this path sensitive?" for the permission
layer and for the tools (`is_secret_file`, `is_network_path`, `ToolPolicy`, `WalkFilter`);
`codado_tools::childenv` is the one child-environment scrub; `codado_tools::privdir` creates the
owner-only scratch and saved-output directories, and `codado_core::paths::ensure_private_dir` the
owner-only data directory, log directory and the directory a spawned daemon starts in (one helper,
so no crate creates a private directory with a plain `create_dir_all`).

- `read { path, offset?, limit? }` — numbered lines (`cat -n` style), default 2000 lines, long lines
  cut at 2000 chars; image files return an image attachment (vision); binary → refusal message.
  Records the file's mtime for stale-write detection.
- `write { path, content }` — must have read the file first if it exists and it must be unchanged
  since; creates parent dirs; preserves existing line endings; metadata = diff.
- `edit { path, old_string, new_string, replace_all? }` — exact match; fails clearly when not found
  or not unique; normalizes CRLF for matching and preserves the file's line ending style; metadata = unified diff.
- `shell { command, timeout_ms?, workdir?, background? }` — command is written to a temp script file
  and executed by the configured shell (`bash <file>` / `pwsh -NoProfile -File <file>`), so there is
  NO command-line quoting layer at all. Output (stdout+stderr merged, ANSI stripped) streams live; cap
  30 000 chars to the model (head + tail with a marker), full output kept as a blob. A command
  still running after 120 s, or after its `timeout_ms`, goes on as a background job; it is never killed
  for taking long. A command that takes at least half the RAM while the
  computer is almost out of memory is stopped too (`memguard`, `limits.memory_guard`). A build or test suite
  waits (not counted in its time) while others run and the free RAM has no room for one more; after 10 minutes
  without a start the first in the line starts anyway (`heavy.rs`; same setting). In the background, or once the
  user steers, it waits as a job. `background: true` returns a
  `job_id`; `job_output { job_id }` and `job_kill { job_id }` manage it. The script lives in a
  private scratch directory (Unix: `$XDG_RUNTIME_DIR/codado`, else `<data_dir>/tmp`, mode 0700,
  refused unless owned by the current user; files are created exclusively with mode 0600 and
  `O_NOFOLLOW`; never the shared `/tmp`; Windows: `%TEMP%\codado`, per user). The full text of a
  truncated command is saved under the data directory, in `<data_dir>/outputs/<session id>/
  <job id>.log` (owner-only like the rest), so it goes away with the session (see Storage); the
  model reads or greps it without a prompt although it lies in the protected data directory, and
  the file tools may not write there unasked. A tool context without a data directory (tests)
  keeps the old place, `<scratch>/output`.
- `grep { pattern, path?, glob?, case_insensitive?, output_mode: content|files|count, context?, head_limit? }`
  — ripgrep libraries, .gitignore aware.
- `glob { pattern, path? }` — gitignore aware, newest first, limit 1000.
- `list { path?, depth? }` — tree view, skips .git/node_modules/target.
- `todo { items: [{content, status}] }` — replaces the session todo list (UI shows it).
- `webfetch { url, max_chars? }` — GET, HTML → text. Public internet only (see Permissions): refuses
  private, link-local and metadata addresses on the URL, on DNS answers and on every redirect hop;
  does not follow a redirect to another host; no system proxy by default.
All paths resolve relative to the session cwd; absolute paths allowed. Every tool returns errors as
`ToolOutput { is_error: true }` with an actionable message — never panics.

MCP servers' tools (`mcp__<server>__<tool>`) are not in this registry: the daemon adds them to a
session's `ToolProfile` per turn (`crates/codado-daemon/src/mcp/`, `HubInner::turn_profile`), with
`mcp_search` in their place when their schemas would crowd the context. See docs/MCP_PLAN.md.

## Storage (crates/codado-store)

SQLite (rusqlite, bundled) in `<data_dir>/codado.db`, WAL, `synchronous=NORMAL`, one dedicated
writer thread fed by a channel; reads via a small pool of read-only connections. Tables:
`sessions`, `messages (session_id, seq)`, `parts (message_id, idx) data JSON`, `attachments`
(metadata), `meta` (schema version), and since v2 the search tables (`search_fts`, `search_docs`,
`search_pending`). Blobs (attachment bytes, full tool outputs) are files at
`<data_dir>/blobs/<sha[0..2]>/<sha256>` — content-addressed, written once. `file_changes` holds the
file history for "Rewind files" (one row per change `write`, `edit` or a rewind made, its prior
content a blob; docs/CHECKPOINTS_PLAN.md); it is created outside the numbered migrations, purged
with its session and counted as a reference by the blob sweep.
API is async (`Store` handle, cheap `Clone`). Append-only in spirit: streaming parts are upserted by
`(message_id, idx)`; nothing ever rewrites a whole session.

Search (schema v2, `src/search.rs`): an FTS5 table `search_fts` (columns `title`, `body`,
`thinking`) indexes session titles and Text/Reasoning parts, mapped through `search_docs (doc,
idx)` (message id and part index, or session id and -1 for a title). Text is tokenized in Rust for
both the index and the query (lower case, Latin diacritics folded, `_` and punctuation split words,
one token per CJK character), so snippet highlights always match what FTS5 matched.
`insert_message` indexes its parts at once. A streaming `upsert_part(_nowait)` is only marked in
`search_pending` (checkpoints are never re-tokenized) and indexed when its message header is
written (the message finished) or 2 s after its last write, in small background rounds that run
when no write is waiting, as transactions of their own. Marks are durable, so a crash or a
shutdown loses nothing; the v1→v2 migration queues every existing title and part the same way and
the writer back-fills them after the open. `messages.created_at` is an indexed virtual column over
the header JSON, which `usage_summary` reads by range.

Data at rest (details in `docs/handoff/codado-store.md`):
- **Owner-only on Unix.** The database, its `-wal`/`-shm` files, the blobs directory, the shard
  directories and the blob files are created 0600/0700 (modes set at creation, never a
  process-wide `umask`, which the shell tool's children would inherit); entries left by older
  builds are tightened when the store opens. Windows relies on the per-user profile ACL.
- **Deleting a session deletes its data.** The writer connection runs `secure_delete`, so deleted
  rows are zeroed in the database pages. `delete_session` removes the session row and its search
  title in one small transaction, so the session leaves every listing and search at once; its
  messages, parts, search entries and attachment rows follow in background rounds of 100 messages
  between other writes (`purge.rs`; a 10 000-message session used to block every write for about
  2 s). The last round removes the blob files that no attachment row, part or session refers to
  (after the commit; a blob whose writer has not recorded its reference yet is pinned and kept)
  and truncates the WAL. `Store::purged` waits for it; rows left by a process that ended in the
  middle are purged after the next open. `Store::open` sweeps
  old unreferenced blobs at most once a day, `collect_blobs()` is the same sweep on demand and
  `scrub()` additionally vacuums the file.
- **The search index forgets with the session.** `search_fts` keeps its own copy of the folded
  tokens and runs with FTS5 `secure-delete`, so `delete_session` removes the session's documents
  and their terms from the index in its transaction. (A contentless FTS5 table only tombstones
  deleted rows and keeps their words on disk until a merge.)
- **A blob is trusted only if its content hashes to its name.** `put` replaces a damaged copy,
  `get` and `attachment_bytes` refuse one (`InvalidData`), and `verify_blob(sha)` checks a file
  before a handler streams it from `blob_path`. The daemon's download route calls it first and
  answers a damaged file with `500 blob_corrupt` ("attachment data is damaged: blob <sha> is
  corrupt"), a missing one with `404 not_found`; the model is told the same message when an
  attachment cannot be loaded.
- **Everything else a session leaves behind goes with it.** The daemon removes
  `<data_dir>/outputs/<session id>/` (saved shell output) once `delete_session` succeeded. A
  housekeeping task (`codado-daemon/src/maintenance.rs`) runs once a day while the daemon is up:
  it collects orphaned blobs (a daemon that stays up for days would otherwise sweep only at
  start) and deletes saved shell output older than three days. "Delete and scrub" is
  `delete_session` followed by `scrub_store`.
- **The directories themselves** (data, logs, the daemon's start directory) are made by
  `codado_core::paths::ensure_private_dir`: 0700 on Unix, an existing one of ours tightened, one of
  another user refused. On Windows the per-user profile ACL protects the default locations, and a
  custom `CODADO_HOME` outside the profile only logs a warning.

## TUI (crates/codado-tui)

- Event loop: `tokio::select!` over WS events (apply to state, mark dirty), terminal events
  (crossterm EventStream, Press only), and a 16 ms tick that draws only if dirty.
- Transcript virtualization: every part renders to a cached `Vec<Line>` keyed by `(width, version)`;
  a prefix-sum of line counts maps scroll offset → (part, line) in O(log n); only visible lines are
  drawn. A streaming part is re-rendered at most once per frame. Never build one giant Paragraph.
- Reasoning: shown live (dim) while streaming; collapses to `Thought for 8.2s · 2.5k tokens` when
  done (Ctrl+T toggles). Tool calls: one header line (`● edit src/main.rs  +12 −3`) + expandable output/diff.
- Input: multi-line editor; Enter sends, Alt+Enter / Shift+Enter (when distinguishable) newline;
  Ctrl+V pastes an image from the clipboard as an attachment if present, else text; pasted/dropped
  file paths that point to images or files become attachment chips; `@path` mentions attach files.
- Sidebar (Ctrl+B): sessions with live status (spinner / waiting-permission / idle / error) and
  unread markers; Ctrl+N new, Ctrl+P switcher, Ctrl+X delete (confirm).
- Status bar: model · effort · context used / window (%) · cache-hit % · cost · live tok/s · connection.
- Permission overlay: `a` allow once, `A` always (only when the request offers a pattern; shell rules
  are labelled `(prefix)` or `(exact)`), `d` deny (with optional note). Title, details and pattern
  are shown through `codado_view::display_safe`: control characters, bidi controls and invisible
  characters become visible escapes.
- Text from the model, tools and the daemon in the transcript goes through `wrap::sanitize`: control
  characters and escape sequences are dropped, bidirectional controls (U+202A-202E, U+2066-2069,
  U+200E/F, U+061C) are shown as `\u{202e}`-style escapes instead of reordering the line.
- Slash commands: `/new /sessions /model /effort /mode /rename /delete /attach <path> /help /quit`.
- The `App` state + `render(&mut Frame)` are independent of the real terminal so snapshot tests drive
  them with `TestBackend` and scripted events, and `codado-render` turns frames into PNGs.

## CLI output (crates/codado)

Everything `codado run` and the management commands print that came from a model, a tool, a
provider or the daemon (answer text, reasoning, tool names and titles, permission titles, details
and patterns, notices, error text, session titles, log fields) is untrusted terminal input. It is
written with control characters, bidirectional controls and (in approval text) invisible
characters made visible (`\x1b`, `\u{202e}`), never silently dropped or acted on; newline and tab
stay in running text. `--json` keeps every string value-exact and writes the same characters as
`\uXXXX`. See `src/fmt.rs` (`sanitize_text`, `sanitize_line`, `one_line`, `json_terminal_safe`).

## Modularity, orchestration and live upgrades

Later phases add an **orchestrator** (many sessions cooperating on one planned piece of work, kept in
sync), a **watchguard** (objective supervisor), SSH workspaces and a web client. Phase 1 must make
all of these plug-ins, not rewrites.

**One session API for everyone.** The daemon's core is a `SessionHub` (Rust handle, cheap `Clone`)
with exactly the operations the protocol exposes: create/list/get sessions, send/steer messages,
abort, respond to permissions, subscribe to the event stream. The WS server is just one adapter over
it. Internal modules get the same handle:
```rust
#[async_trait]
pub trait DaemonModule: Send + Sync {
    fn name(&self) -> &'static str;
    async fn run(self: Arc<Self>, ctx: ModuleCtx) -> anyhow::Result<()>; // ctx: hub, store, config, shutdown token
}
```
Registries are open: `ProviderRegistry` and `ToolRegistry` take trait objects at startup, so new
providers, SSH-backed tools, MCP tools or per-session tool sets are additions, not edits.
Modules keep their state in a key of `Session.meta` they own, changed with an atomic
read-modify-write in the session's actor (`SessionHub::edit_meta`, which never touches
`updated_at`), and read a session without copying its history (`SessionHub::inspect`).

**Watchguard (built, `crates/codado-daemon/src/watchguard/`).** The first module; `DaemonOptions`
starts it by default. The user sets an objective (`set_watch`); after every turn end (or every N
minutes while idle) a cheap judge model (`deepseek/deepseek-flash` when configured, else the
session's model) reads the objective and a digest of the newest messages (at most 6 000
characters, no reasoning, tool calls as one line each) and decides on track / stuck / drifting /
done / needs the user. Stuck or drifting sends a nudge with origin `watchguard` (queued, or a
steer when a turn runs); done, needs-the-user, the nudge cap and the cost cap end the watch with
`watch_status { notify: true }` and a notice. It never checks or nudges while a permission request
waits, leaves a turn the user stopped alone, never answers a permission request, and its judging
request offers no tools. State: `Session.meta.watchguard`. Details and wire shapes:
`docs/desktop/PROTOCOL_ADDITIONS.md`, "Watchguard".

**Steering without killing context.** `send_message` takes `delivery`:
- `queue` (default when idle it just starts) — runs after the current turn finishes;
- `steer` — injected at the next step boundary of the running turn (after the current tool batch,
  before the next model call), so an orchestrator/watchguard/user can redirect a session mid-task
  while it keeps its whole context and prompt cache. A running command of the turn moves to the
  background, unless the send has `keep_tools: true` (Enter while codado works): then the message waits for it;
- `interrupt` — aborts the current step, then delivers.
Every message carries `origin: user | orchestrator | watchguard | system | session:<id>` so the UI
shows who said what and agents can be told about it. Updates are always **appended** (never
rewrite the system prompt or old messages), which keeps DeepSeek/GLM prefix caches warm.

**Team hooks reserved now.** `Session` has `group_id: Option<String>` (sessions in one team/plan),
`parent_id`, `tags: Vec<String>` and `meta: serde_json::Value` (free-form module state, e.g. the
watchguard objective). Phase 4 adds shared plan/board tools on top; nothing in Phase 1 assumes a
session is alone.

**Durable sessions.** Everything needed to continue a session lives in SQLite: messages, parts,
queued messages, tool state, permission mode, model. On startup the daemon finds sessions whose
status was `running`: interrupted tool calls are marked `aborted` with the note "daemon restarted",
partial streamed text is kept, and (config `resume_on_start = true`, default) the turn continues
automatically with a short system note appended. Pending permission requests are re-issued.

**Live upgrade (`codado upgrade` / `codado daemon --replace`).** The new daemon starts, connects to
the old one and sends `shutdown { mode: "handoff" }`. The old daemon stops starting new steps, gives
running model streams a grace period (default 20 s) to reach a step boundary, cancels the rest,
flushes the store, deletes `daemon.json` and exits; the new daemon takes the store, writes its own
`daemon.json` and resumes every interrupted session as above. Clients never die: the TUI reconnect
loop backs off, re-reads `daemon.json`, re-`hello`s and re-syncs each open session via `get_session`.

**Protocol evolution.** `hello` exchanges `protocol_version`. Changes are additive: new fields have
`#[serde(default)]`, unknown fields are ignored, and `Event`/`Part`/`Delta` enums carry an
`#[serde(other)] Unknown` variant so an older TUI shows "unsupported item" instead of crashing.
