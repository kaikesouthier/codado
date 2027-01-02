# Protocol additions for the desktop app (contract)

All additive (protocol_version stays 1; old clients ignore them). Implemented in
codado-core (types) + codado-daemon (handlers) + codado-store (FTS) by the desktop-backend agent;
consumed by `apps/desktop`. JSON shown exactly as on the wire.

## Commands

### list_files — `@` mentions
```jsonc
{ "type": "list_files", "session_id": "ses_…", "query": "src/ma", "limit": 50 }
// session_id optional; then "cwd": "C:\\path" is required
→ { "files": [ { "path": "src/main.rs", "is_dir": false, "size": 1834 } ], "truncated": false }
```
Fuzzy (subsequence, path-segment and basename boosted) over an ignore-aware walk of the session
cwd, cached per cwd (invalidated after 10 s or on write/edit tool runs), capped at 50 000 entries.
Empty query → most recently modified files.

### list_search_engines / set_search_key / test_search_engine — Settings › Web search
```jsonc
{ "type": "list_search_engines" } → { "engines": [SearchEngineStatus] }   // by priority
{ "type": "set_search_key", "engine": "serper", "key": "…" }              // key null = remove
  → { "engine": "serper", "has_api_key": true, "api_key_hint": "…c2d4" }
{ "type": "test_search_engine", "engine": "serper" }                      // one real search
  → { "ok": true, "latency_ms": 1830, "results": 10, "error": null }
```
`SearchEngineStatus`: `id`, `label`, `host`, `role` (`api`, `named_only`, `last_resort`), `enabled`,
`state` (`ready`, `off`, `needs_key`, `needs_url`, `resting`, `bad_key`, `out_of_credit`), `detail`,
`resting_until`, `needs_key`, `takes_key`, `has_api_key`, `api_key_hint`, `key_var`, `key_url`,
`price_per_1000`, `note`. Keys follow the rules of `set_api_key` below: validated, written to
`<config_dir>/.env`, kept in memory, only a hint ever sent back. DeepSeek is refused here: it uses the
key of a provider on DeepSeek's own address. The other settings are `update_config` with
`{ "search": { mode, order, disabled, max_results, cache_minutes, searxng_url } }`, each field
checked (engine names, ranges, and `searxng_url` under the rules of a provider's address).
`test_search_engine` never fails for an engine that rejects it (`ok: false` with a reason), goes past
rests and the cache, and spends a search on engines that charge.

### get_config / update_config / set_api_key / test_provider — Settings
```jsonc
{ "type": "get_config" } → { "config": ConfigView }
{ "type": "update_config", "patch": { "default_model": "openrouter/z-ai/glm-5.3", "ui": { "theme": "dark" } }, "base_revision": 3 }
  → { "config": ConfigView }        // JSON merge-patch on config.toml; api keys rejected here
{ "type": "dismiss_config_notice", "id": "loosened" } → { "config": ConfigView }
{ "type": "set_api_key", "provider": "openrouter", "key": "sk-or-…" }   // key null = remove
  → { "provider": "openrouter", "has_api_key": true, "api_key_hint": "sk-or-…b1a" }
{ "type": "test_provider", "provider": "deepseek" }
  → { "ok": true, "latency_ms": 412, "models": 2, "error": null }
```
`ConfigView` = `Config` serialized with the redactions in "Security rules" below; every provider
gets `has_api_key: bool` and `api_key_hint: string|null` ("…" + last 4 chars). Keys are written
to `<config_dir>/.env` as `<api_key_env>=<key>` (default env name `<PROVIDER>_API_KEY`), handed to
the provider through the daemon's in-memory secret map, the provider rebuilt and its models refreshed. A key is never
sent back to any client, logged, or included in events.

`Config.ui` gains `theme: "dark" | "light" | "system"` (default **"dark"**), `font_size: u8`
(default 14), `notifications: bool` (default true). Unknown ui keys are preserved.

**Edits by hand** (`crates/codado-daemon/src/config_watch.rs`). config.toml is read again when it
changes (checked every second, and before every settings command), so a hand edit applies without a
restart and every client hears `config_updated`. Everything applies to what comes next except
`[webfetch]`, which waits for the next start (logged); a new `[shell]` program runs the next
command, and the shell tool's description names it from the next start. A new version applies only
once it has settled (read the same twice; a client's check reads it again after 200 ms), and a file
that suddenly became empty only after it stayed so for 3 seconds (an editor truncating it before it
writes). A file that does not parse keeps the running settings, and `update_config` refuses to write
over it until it is fixed. A change is made on exactly the text the settings in effect were parsed
from: when config.toml on disk is another version not applied yet, `update_config` (and the
provider and MCP server commands) answer `stale` ("try again in a moment") and write nothing.
`ConfigView.revision` moves on with every change that reaches the daemon, and is always read with
the configuration it belongs to; an `update_config` with `base_revision` (optional) is refused
`stale` when the settings moved since, so a client rebuilds a list change on the settings as they
are now instead of dropping what a hand edit added.
`ConfigView.notices` (`{id, kind, title, items, at}`, kind `loosened` | `unknown_keys` | `invalid`)
are what the user should know about the file. `loosened` (id `loosened`) is one standing notice: every
safety-relevant setting that is less strict than the ones the user last acknowledged (changes made
through a client are acknowledged as they are made; dismissing the notice acknowledges the settings
in effect; kept in the store, so it survives restarts), including another program, arguments,
environment, folder, address or headers for the shell, a language server, a provider or an MCP
server (compared as SHA-256 fingerprints, never shown). `unknown_keys` lists keys the parser ignored
(collected while it parses, whatever their value, with a "did you mean"), `invalid` an edit that does
not parse. Each stays until `dismiss_config_notice`. The writes follow a symbolic link to config.toml
and replace the file it points at, keeping the link; a `.env` that is a link is replaced by a file of
codado's own (keys are never written where a link points).

`hello.features` has `safety_exact` when `safety.allow` entries may be `{category, exact_command}`:
one command matched exactly as written, never as a prefix (a trailing ` *` is part of it). A client
sends one only to such a daemon; an older daemon sees an entry with neither `command` nor `host`,
which it refuses and which covers nothing. Unknown keys in an entry are refused, so no entry can
mean more than its sender meant.

`hello` carries `app_container` when the daemon runs inside a packaged (MSIX) Windows app: such an
app has its own copy of AppData, so that daemon reads another config.toml and keeps other sessions.

### search_sessions
```jsonc
{ "type": "search_sessions", "query": "parser bug", "limit": 30 }
→ { "results": [ { "session_id": "ses_…", "title": "…", "snippet": "…the parser bug…",
                   "highlights": [[8, 14]], "message_id": "msg_…", "updated_at": 1792350000000 } ] }
```
SQLite FTS5 over session titles and Text/Reasoning parts (store maintains the index on part
upsert; existing rows are back-filled by a migration).

### abort (result shape)
```jsonc
{ "type": "abort", "session_id": "ses_…" } → { "returned_queue": [ QueuedMessage, … ] }
```
Queued messages are NOT run after an abort; they are removed from the session and returned so the
client can put them back into the composer.

## Design-driven additions (docs/design/DESIGN.md §11)

```jsonc
// 1. Live activity for EVERY session (sidebar line 2, stall detection). Session-level event,
//    at most 1 Hz per running session, plus one when the session goes idle.
{ "type": "session_activity", "session_id": "ses_…", "kind": "thinking" | "text" | "tool" | "waiting" | "idle",
  "tool": "shell" | null, "title": "cargo test -p codado-daemon" | null, "tokens_per_sec": 84.2 | null,
  "step": 37, "turn_started_at": 1792350000000 | null, "last_token_at": 1792350123000 | null }

// 2. Spend totals (status bar "today", "since you left").
{ "type": "usage_summary", "since": 1792300000000 }
→ { "total_usd": 11.86, "by_provider": [ { "provider": "deepseek", "usd": 4.2, "input_tokens": 0, "output_tokens": 0, "cache_read_tokens": 0 } ],
    "by_day": [ { "day": "2026-10-18", "usd": 11.86 } ], "sessions_finished": 4, "sessions_failed": 1 }

// 3. Provider health.
{ "type": "list_providers" } → { "providers": [ ProviderStatus ] }
{ "type": "provider_status", "status": ProviderStatus }        // event, session-level, on change
ProviderStatus = { "id": "openrouter", "profile": "openrouter", "has_api_key": true, "connected": true | false | null,
                   "latency_ms": 182 | null, "rate_limited_until": 1792350400000 | null,
                   "last_error": { "code": "401", "message": "key rejected", "at": 1792350000000 } | null, "models": 8 }

// 4. Workspace info (header row 2, project cards). Safe git invocation (no repo hooks/fsmonitor; WP4).
{ "type": "get_workspace_info", "cwd": "C:\\Users\\alice\\Documents\\codado" }
→ { "cwd": "…", "is_git": true, "branch": "perf/mention-index", "dirty_count": 3, "ahead": 1, "behind": 0, "remote_host": "github.com" | null }

// 5. Remembered allow rules.
{ "type": "list_allow_rules", "session_id": "ses_…" } → { "rules": [ { "id": "rule_…", "tool": "shell", "pattern": "cargo test", "created_at": 0 } ] }
{ "type": "remove_allow_rule", "session_id": "ses_…", "rule_id": "rule_…" } → {}

// 6. Background jobs.
{ "type": "list_jobs", "session_id": "ses_…" | null } → { "jobs": [ Job ] }
{ "type": "job_started", "job": Job }  /  { "type": "job_exited", "job": Job }   // events, session-level
Job = { "job_id": "job_…", "session_id": "ses_…", "command": "pnpm dev", "pid": 1234, "started_at": 0,
        "status": "running" | "exited", "exit_code": 0 | null, "ended_at": 0 | null }

// 7. Editing the queue.
{ "type": "update_queued", "session_id": "ses_…", "message_id": "msg_…", "text": "…" } → {}
{ "type": "remove_queued", "session_id": "ses_…", "message_id": "msg_…" } → {}
{ "type": "promote_queued", "session_id": "ses_…", "message_id": "msg_…" } → {}   // becomes delivery=steer

// 8. usage_updated gains an optional estimated breakdown of the live context.
{ "type": "usage_updated", "session_id": "ses_…", "totals": UsageTotals,
  "context": { "system": 18900, "tools": 0, "conversation": 331700, "reasoning": 61700 } | null }
```
Clients must treat every one of these as optional: an `unknown_command` error (older daemon) hides
the dependent UI instead of breaking it.

## Security rules for these commands (from docs/security/SECURITY_REVIEW.md, WP9/WP10)

- **update_config field allowlist.** Accept only: `ui.*`, `default_model`, `default_effort`,
  `permission_mode`, `resume_on_start`, `quick_reply`, `providers.<id>.{model_filter, curate_models,
  discover_models}`. Reject (error `forbidden_field`): `base_url`, `headers`, `api_key`,
  `api_key_env`, `shell.*`, adding or removing providers, `limits.*`. Those require editing
  config.toml by hand; Settings offers an "Open config file" button (native opener, Tauri side).
  Providers are added, changed and removed with `add_provider`, `update_provider` and
  `remove_provider`, under the rules below.
- **update_provider.** `{ "type": "update_provider", "id", "base_url"?, "headers"?: { name: value |
  null }, "model_filter"?, "curate_models"?, "discover_models"?, "max_concurrent"?,
  "requests_per_minute"?, "api_key"?, "force"? }` →
  `{ provider, updated, test: TestProviderResult | null, key_cleared }`. Fields left out stay as
  they are; 0 removes one of the two limits; `headers` is a merge-patch (values are write-only, like keys). The address follows
  `add_provider`'s rules. Nothing the provider has reaches a different origin (scheme, host or
  port): the entry gets a new key variable, picked like `add_provider`'s (empty, unless it is the
  preset's or built-in provider's own variable on that service's own address), the in-memory key
  is dropped, a header keeps its value only when the same command sends it again, and an entry
  with a literal `api_key` cannot move (`invalid`). Only `api_key` goes to the new address
  (`key_cleared: true` says the old key stayed behind). Header names are tokens, not one codado
  sets itself (`Host`, `Content-Length`, …); values are printable ASCII on one line. A changed
  address, header or key is tested before anything is written; a failed test saves nothing unless
  `force` (`updated: false`). `test` is null when only the model-list settings changed.
- **config.toml writes keep the file.** `update_config` and the provider commands edit the
  document in place: comments, key order and every key they do not change stay as written, and
  only the `[providers.<id>]` entries concerned change. A `[providers.<id>]` entry extends the
  built-in providers (`deepseek`, `glm`, `openrouter`): one named after a built-in provider changes
  only the fields it sets (unless it names another `profile`, which replaces it), so the built-in
  defaults are never copied into the file; `enabled = false` removes a provider, which is how
  `remove_provider` keeps a built-in one out.
- **set_api_key validation.** Provider must exist; key is 8–512 printable ASCII chars with no
  whitespace (rejects newline/`=` injection into .env). Written atomically to `<config_dir>/.env`
  with owner-only permissions. The daemon keeps keys in an in-memory secret map handed to providers,
  NOT via `std::env::set_var`, and never puts them in child-process environments.
- **ConfigView redaction.** Remove `api_key`; replace every `headers` value with `"<redacted>"`;
  strip userinfo from `base_url`; `api_key_hint` is `"…"` + last 4 chars only.
- **test_provider** only contacts the provider's configured endpoint and returns redacted errors
  (no URLs with credentials, no header echoes); it cannot read arbitrary environment variables.
- **search_sessions snippets are plain text** plus highlight ranges, never HTML:
  `"snippet": "…the parser bug…", "highlights": [[8, 14]]` (char offsets).
- **Token handling for the webview.** The Tauri (Rust) side reads daemon.json and gives the token
  to the webview through an `invoke` command — never in a URL. WebSocket auth (implemented):
  `hello` has an optional `token` field; when the upgrade request has neither `?token=` nor an
  `Authorization: Bearer` header, the first frame must be `hello{token,...}` within 5 s or the
  socket is closed (`unauthorized`, close code 1008). HTTP attachment calls use
  `Authorization: Bearer <token>` (preflight allows `Authorization, Content-Type`); the `?token=`
  query form is accepted only for requests **without an `Origin` header** (non-browser clients),
  and for the WebSocket handshake, which a page cannot give a header.
- **Daemon identity.** Clients challenge the listener before sending it the token: `GET
  /v1/health?nonce=<hex>` answers `proof = hex(HMAC-SHA256(token, "codado-daemon-v1" || nonce))`
  (see `codado-client`'s `identity`). `/v1/health` itself returns only `{ok:true}` without a token.
- **Webview hardening.** Strict CSP (`default-src 'self'; script-src 'self'; connect-src
  ws://127.0.0.1:* http://127.0.0.1:*; img-src 'self' data: blob: http://127.0.0.1:*`), no remote
  content, markdown never renders raw HTML (escaped), links open in the OS browser via the opener
  plugin after a confirmation for non-http(s) schemes. Attachment downloads are served with
  `Content-Disposition: attachment`, `X-Content-Type-Options: nosniff` and
  `Content-Security-Policy: sandbox`; the UI displays images via blob URLs it creates itself.

## Events
```jsonc
{ "type": "config_updated", "config": ConfigView }   // session-level (to every client)
```

## HTTP / origins
- **Page origins are an exact allowlist** (implemented in `crates/codado-daemon/src/server/guard.rs`,
  one router-wide layer): `tauri://localhost`, `http://tauri.localhost`, `https://tauri.localhost`,
  plus the exact origins in the `CODADO_DEV_ORIGINS` env var (comma list, e.g.
  `http://localhost:5173` for the Vite dev server or Playwright; read once when the daemon starts)
  and, once `codado-core`'s `Config` has a `server` table, `[server] allowed_origins = [...]`.
  Entries must be a plain `scheme://host[:port]`; wildcards, paths and `null` are ignored.
  *Changed from the first draft of this section, which allowed `null` and any-port
  `http(s)://localhost` / `127.0.0.1`: both made the Origin check decorative (SECURITY_REVIEW
  NET-03).* A request **without** an `Origin` header (CLI, TUI, the Electron main process, the
  handoff) is allowed; the `Host` must name 127.0.0.1/localhost on the daemon's port. Everything
  else is 403, on every route including `/v1/health`.
- CORS for `/v1/attachments` (POST, GET) only: an `OPTIONS` preflight from an allowed origin is
  answered without a token (`204`, `Access-Control-Allow-Origin` echoed, `Vary: Origin`,
  `Access-Control-Allow-Methods: GET, POST`, `Access-Control-Allow-Headers: Authorization,
  Content-Type`, `Access-Control-Max-Age: 600`); responses to an allowed origin echo
  `Access-Control-Allow-Origin` and expose `Content-Disposition`. `/v1/health` and `/v1/ws` never
  carry CORS headers.
- The token is still required on every request except the bare `/v1/health`; Origin checks are
  defense in depth. Every response carries `X-Content-Type-Options: nosniff`,
  `Referrer-Policy: no-referrer` and `Cache-Control: no-store`.

## Implementation notes (daemon, 2026-10-19)
Everything above is implemented in codado-daemon (typed in `codado_core::protocol` /
`codado_core::config`, helpers in codado-client). Details a client can rely on:
- Errors: an unknown command type → `unknown_command`; a known type with bad fields →
  `bad_request`; `forbidden_field` (update_config), `stale` (update_config with an old
  `base_revision`), `provider_not_found` (set_api_key,
  test_provider), `not_found` (a queued message already delivered or removed, an unknown allow
  rule id), `invalid` (bad values: a key that fails validation, an empty queued text, a relative or
  protected directory for list_files, a malformed patch value), `session_not_found`.
- `list_files`: paths are relative and `/`-separated; directories are listed too (`is_dir`, size
  0); an empty query lists files only, newest first; `truncated` = more matches than `limit`
  (default 50, at most 1000) or the directory has more than 50 000 entries.
- `get_workspace_info` adds `dirty_known: bool` (false when the folder is not in `[git]
  trusted_dirs`: `dirty_count` is then 0, because `git status` runs repository-defined filters)
  and `upstream: string | null` (`origin/main`); `ahead`/`behind` are 0 without an upstream;
  `branch` is null on a detached HEAD.
- `test_provider` never fails for an unreachable or rejecting provider: that is `ok: false` with a
  redacted `error`. A profile that needs a key and has none answers `ok: false` without contacting
  anything.
- `set_api_key` with a key while config.toml holds a literal `api_key` for that provider is
  `invalid` (change it in the file). `key: null` removes the `.env` line; a variable from the
  user's own environment keeps working (the answer then still says `has_api_key: true`).
- `update_config`: `null` resets a field to its default (merge-patch); unknown `ui` keys are kept;
  `default_model` must name a configured provider. config.toml is edited in place (its comments
  and other keys stay); a provider field set to null takes the built-in provider's value again.
- `session_activity`: `waiting` covers the wait for the model's first token and for a permission
  answer (then `tool`/`title` name the request); `step` counts model requests in the turn; the
  `idle` event has `turn_started_at: null` and the turn's last `step`.
- `provider_status.profile` is `custom` for a provider that is not in the configuration;
  `latency_ms` is the time to the first stream event of the last successful request (or to the
  model list of `test_provider`).
- Job events: `job_started` is sent once per job and always before its `job_exited` (also for a
  job that ended before the call that started it returned); `pid` is null when unknown.
- Activity, provider, job and config events are not part of a `get_session` snapshot and are
  never dropped by the snapshot ordering.

## Backend additions (verified 2026-10-19)
Verifier pass after the store and daemon lanes: `cargo build --workspace --all-targets`,
`cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` are clean,
and the release daemon was driven live over a real WebSocket (an isolated `CODADO_HOME`, a Node
24 client authenticating with `?token=` and no `Origin`, real DeepSeek and OpenRouter keys). Every
command and event above answered as specified. Where the shipped behaviour differs from, or is
more precise than, the text above:

1. **`test_provider` on OpenRouter (fixed by the verifier).** OpenRouter serves `/models` and
   `/models/user` for any key, even a made-up one, so a wrong key used to answer `ok: true` and
   mark the provider `connected`. The daemon now also asks OpenRouter's `GET <base_url>/key`
   (the same configured endpoint; `Provider::verify_key` in codado-provider): a rejected key is
   `{ ok: false, error: "HTTP 401: …" }`, `provider_status.connected: false`,
   `last_error.code: "401"`. An OpenRouter provider *without* a key now answers
   `ok: false` ("no API key…") without contacting anything, like the other profiles that need a
   key (it used to list the public models and say `ok: true`). `latency_ms` is still the time to
   the model list.
2. **`search_sessions`.** `limit` defaults to 30 and is clamped to 1..=200 (so `0` returns at
   most one hit, not `[]`). One hit per session; `message_id` is `null` when the title matched (the
   snippet is then the title). `highlights` count **Unicode scalar values, not UTF-16 units**: in
   JS index `Array.from(snippet)`, never `snippet.slice`. The last word of the query matches as a
   prefix while it is typed (`kumq` finds `kumquat`); FTS5 operators are plain words. Deleted
   sessions never appear.
3. **`usage_summary`.** `day` is the local calendar day of the daemon's machine (not UTC).
   Spend is `Message.usage.cost_usd`, which the daemon now always fills (the provider's billed
   figure, else the catalog price), so the sum equals the sessions' `usage.cost_usd` totals.
   `since` defaults to 0 (everything). A session counts as finished or failed by its latest
   turn-ending assistant message; aborted turns count as neither.
4. **`list_files`.** `limit` defaults to 50 and is clamped to 1..=1000. Directories are listed
   (`is_dir: true`, `size: 0`) except for an empty query, which lists files only, newest first.
   Secret-named files (`.env`…), `.git` and protected locations are never listed, and listing
   codado's own config or data directory is `invalid`.
5. **`get_workspace_info`** adds `dirty_known` and `upstream` (see the implementation notes). In a
   repository without commits `branch` is the unborn branch's name (e.g. `master`).
6. **`session_activity` is sampled at 1 Hz.** A phase shorter than the sampling gap may never be
   reported: a 2.4 s turn showed only `waiting` → `idle`; a 10 s turn with a shell call showed
   `waiting` (first token) → `waiting` with `tool: "shell"`, `title: "Run: …"` (permission) →
   `tool` (`title` = the command) → `waiting` (step 2) → `text` (`tokens_per_sec: 184.8`) →
   `idle`. The first event of a turn can have `step: 0` (before the first request). The UI
   must not assume every kind appears, and should derive elapsed times from `turn_started_at` /
   `last_token_at`. Events reach clients that never subscribed to the session.
7. **`usage_updated.context`** is an estimate that always adds up exactly to
   `totals.last_context_tokens`; `reasoning` is the earlier turns' reasoning still in the
   context (0 on a turn's first request).
8. **`set_api_key`** writes `VAR="…"` into `<config_dir>/.env` (other lines kept) and on Windows
   also names the variable in `CODADO_LOADED_SECRETS`; it is `invalid` while config.toml holds a
   literal `api_key` for that provider. `api_key_hint` is `"…"` + the last 4 characters.
9. **`update_config`** rewrites config.toml without its comments; `null` resets a field;
   `ConfigView` has no `api_key` field at all (not even `null`).
10. **Clients.** The Electron app talks to the daemon from its main process (no `Origin`), so the
    page-origin allowlist (`tauri://localhost`, `http(s)://tauri.localhost`,
    `CODADO_DEV_ORIGINS`) only matters for a renderer that connects directly; `[server]
    allowed_origins` is still not in `Config`.

Live smoke (release build, isolated home; keys never printed): `hello`; an unknown type →
`unknown_command`, a known type with missing fields → `bad_request`; `list_providers` (3
providers); `get_config` without key material (checked: no 8-character window of any `.env`
secret in any of the 119 frames received); `update_config` (`ui` change and reset;
`base_url` and `shell.*` → `forbidden_field`); `set_api_key` (unknown provider →
`provider_not_found`; short or newline keys → `invalid`; a fake OpenRouter key → hint `…test`,
`config_updated` sent, `test_provider` → `ok: false`, HTTP 401; the real key restored from memory
→ `ok: true`, 8 models; the isolated `.env` equal to the original afterwards); `list_files` on the
repository (`protocol.rs` ranked first, `.env` never listed); `get_workspace_info` (`is_git: true`,
`branch: "master"`, `dirty_known: false`); `usage_summary` and `search_sessions` before and after
two real turns on `deepseek/deepseek-flash` (one with a read tool call, one with a shell call
approved through `respond_permission`): total $0.00156 for 4 requests, `sessions_finished: 2`,
`search_sessions "kumquat"` → the session with highlight `[[0, 7]]`. The daemon logs contained no
key material, and the v1 → v2 store migration ran on an existing database.

### Follow-ups (daemon lane, 2026-10-19)
Typed in `codado_core` (`Message.finished_at`, `Message.discarded`, `Command::RetryTurn`,
`Command::KillJob`, `KillJobResult`, `Event::MessagesDiscarded`), helpers in codado-client
(`Client::retry_turn`, `Client::kill_job`), covered by `crates/codado-daemon/tests/it/follow_ups.rs`.
Clients must still treat the commands as optional (`unknown_command` from an older daemon).

11. **`Message.finished_at`** (`number | null`, ms since the epoch; always serialized, `null`
    when unknown). An assistant message gets it when its response ends, stopped or failed ones
    included: it is exactly the `finished_at` of its `message_finished` event, which gains the
    field. A user message (and a daemon note) gets it when it enters the history (=
    `created_at`). `null` while an answer streams, for an answer a crash or shutdown cut off (the
    next daemon's recovery finishes it without a time), and in messages stored by older daemons.
    Exact turn duration = `finished_at` of the turn's last assistant message − `created_at` of its
    user message.
    ```jsonc
    { "type": "message_finished", "session_id": "ses_…", "message_id": "msg_…", "usage": Usage,
      "finish": "stop", "error": null, "finished_at": 1792350041000 }
    ```
12. **Cost of every request in `Message.usage.cost_usd`.** Every request that reports usage
    gets a cost: the provider's billed figure when it sends one (OpenRouter), else the catalog
    price (`Pricing::cost`: cache misses, cache hits and output at the model's prices; DeepSeek and
    GLM direct report no cost, so this is what fills theirs). `cost_usd` stays `null` only for a
    model without a price. When one message took several requests (the daemon asks again after
    garbled output, or without images after a refusal), the message's `usage` is their sum, cost
    included; the session's `usage` totals add one entry per request (`requests`,
    `last_context_tokens` = the last request's input). So `usage_summary` (which sums
    `Message.usage.cost_usd`) equals the sessions' `usage.cost_usd` totals. Messages stored before
    this change keep a `null` cost and count as $0.
13. **`retry_turn`** runs the last user turn again after it failed or was stopped, without
    repeating the user's message.
    ```jsonc
    { "type": "retry_turn", "session_id": "ses_…" } → {}
    { "type": "messages_discarded", "session_id": "ses_…", "message_ids": ["msg_…"] }   // event, subscribers
    ```
    - What is discarded: the trailing assistant messages (after the last user message) whose
      `finish` is `error` or `aborted` (or that never finished), skipping ones discarded earlier.
      They get `"discarded": true` (persisted; the field is omitted when false) and stay in the
      history with their parts and `error`, so the UI can show them as a failed attempt; one
      `messages_discarded` event lists them (it is part of the snapshot). Such answers never ran a
      tool (tools run only after a response ended normally), so nothing they did is lost.
    - Then a new turn starts (`session_status: running`, a new assistant message) and continues
      from the last answer that did not fail: the user's message is answered again, or, when the
      turn was stopped while its tools ran, the model sees their (aborted) results and goes on.
      Steps that ran tools are never discarded or re-run.
    - Prompt caching: a discarded answer is never sent to the model again, in this or any later
      request. Because it was the tail of the history, the retried request is byte-identical to
      the failed one up to that point (full prefix-cache hit), and later requests keep that same
      prefix. Spend is not refunded: a discarded message keeps its `usage` and counts in
      `usage_summary`.
    - Errors: `session_not_found`; `invalid` while a turn runs ("stop it before retrying"), when
      the session has no message yet, or when the last turn completed (once failures are set
      aside, the history ends with an answer that has no unseen tool results), which also covers a
      second `retry_turn` after a successful one; `shutting_down`.
14. **`kill_job`** stops a background job for the user, without a permission prompt (a trusted
    client's own action; the model's `job_kill` tool still asks).
    ```jsonc
    { "type": "kill_job", "job_id": "job_…" } → { "job": Job }
    ```
    The whole process tree is killed (the codado-tools `JobRegistry` path the `job_kill` tool
    uses) and the daemon waits up to 5 s for it to be reaped. The answer is the job afterwards:
    `status: "exited"`, `exit_code: null` (killed), `ended_at` set, and a `job_exited`
    (session-level) with the same job is sent too (the daemon emits it before answering, but the
    socket sends answers first, so it can arrive just after the answer). A job that had already ended is returned as it is, with no new
    event (killing twice is harmless). A job still not reaped after 5 s comes back `running` and
    its `job_exited` follows when it exits. The session gets a daemon note for the model's next
    request ("The user stopped background job job_… (`pnpm dev`)…"); it starts no turn by itself.
    Errors: `not_found` (unknown job, or one the registry already forgot: it keeps the last 20
    exited jobs per session; a deleted session's jobs are gone).

### Desktop leftovers (daemon + desktop, 2026-10-20)
Typed in `codado_core` (`Command::SendMessage.client_msg_id`, `QueuedMessage.client_msg_id`,
`Message.client_msg_id`, `SendResult.duplicate`, `HelloResult.features` / `protocol::FEATURES`,
`SessionSnapshot.context`), covered by `crates/codado-daemon/tests/it/client_msg_id.rs` and
`tests/it/session_meta.rs`. All additive; older clients ignore the new fields.

15. **Exactly-once sends: `client_msg_id`.** `send_message` takes an optional client id for the
    send (1 to 128 printable ASCII characters, else `invalid`). A send whose id the session
    already has, still queued or as a user message of the history (also after a daemon
    restart: the id is stored with the message), adds nothing, starts or stops no turn (a
    duplicate `interrupt` does not interrupt) and answers the earlier message with
    `duplicate: true`. A message that left the queue without running (`remove_queued`, `abort`)
    no longer counts. The id is echoed on `QueuedMessage` and on the user `Message` (omitted when
    the send had none). `hello` names the behaviour in `features`, so a client knows whether a
    re-send is safe before it sends one:
    ```jsonc
    { "type": "send_message", "session_id": "ses_…", "text": "run the tests", "client_msg_id": "cli_3f1c…" }
    → { "message_id": "msg_…", "queued": true }                     // first time
    → { "message_id": "msg_…", "queued": true, "duplicate": true }  // the same id again
    { "type": "hello", … } → { "protocol_version": 1, "daemon_version": "0.1.0", "pid": 4242, "features": ["client_msg_id"] }
    ```
    The desktop outbox sends every message with a fresh id and repeats it on every re-send; a
    send whose answer was lost is matched by id (`features` has `client_msg_id`) and simply sent
    again, so it runs once. Against an older daemon (no `features`) it falls back to matching text
    and attachments, which is not exact.
16. **Estimated usage on the wire.** A request the provider never reported (stopped, cut off by a
    shutdown or crash, or failed after it streamed output) is estimated and priced by the daemon
    (about four characters per token; the earlier requests' measured context as a cache hit):
    ```jsonc
    Usage        = { …, "cost_usd": 0.0012, "estimated": true }   // "estimated" omitted when false
    UsageTotals  = { …, "cost_usd": 0.17, "estimated_cost_usd": 0.02 }   // the estimated part, included in cost_usd
    UsageSummary = { "total_usd": 11.86, …, "estimated_usd": 0.4 }       // the estimated part, included in total_usd
    ```
    An estimated request never replaces `last_context_tokens` and sends no `usage_updated.context`.
    The desktop shows any amount that includes an estimate as "≈$0.17" (turn footer, header pill
    and tooltip, inspector, status bar "today"), with a line saying how much was estimated.
17. **`session_upserted` after every appended message.** The daemon follows each
    `message_started` (user messages, assistant steps, daemon notes) with a `session_upserted`
    carrying the new `message_count` (session-level: clients that are not subscribed get it too).
    Clients no longer need to count loaded messages to show the right number.
18. **`SessionSnapshot.context`.** `get_session` carries the session's last
    `usage_updated.context` (the daemon keeps it in memory per live session), so an opened session
    shows its context breakdown before the next request. Omitted when the daemon has none (no
    request since it started).
    ```jsonc
    { "session": Session, "messages": [ … ], "pending_permissions": [ … ],
      "context": { "system": 18900, "tools": 4100, "conversation": 331700, "reasoning": 57600 } }
    ```

## Watchguard (daemon module, 2026-10-20)

An objective supervisor for one session (ARCHITECTURE.md, "Modularity"): the user sets an
objective; after every turn end, or every N minutes while the session is idle, a cheap model
reads the objective and a compact digest of the recent messages and decides **on track / stuck /
drifting / done / needs the user**. Stuck or drifting sends a short nudge into the session (a
user-role message with `origin: "watchguard"`, so the UI labels it "Watchguard" and the model
reads `[from watchguard] …`); done, needs-the-user and the limits end the watch and notify.
Implemented in `crates/codado-daemon/src/watchguard/` (started by default with every daemon);
`codado-client` has `set_watch`, `clear_watch` and `get_watch`.

```jsonc
{ "type": "set_watch", "session_id": "ses_…", "objective": "Make the retry tests pass",
  "settings": { "enabled": true, "trigger": "turn_end", "interval_minutes": 10, "max_nudges": 5,
                "model": null, "budget_usd": 0.25 } }        // every settings field is optional
  → { "watch": WatchStatus }
{ "type": "get_watch", "session_id": "ses_…" }  → { "watch": WatchStatus | null }
{ "type": "clear_watch", "session_id": "ses_…" } → {}
// event, session-level (every client), never part of a snapshot:
{ "type": "watch_status", "session_id": "ses_…", "watch": WatchStatus | null, "notify": false }

WatchStatus = { "id": "wg_…", "objective": "…", "settings": WatchSettings,
  "state": "watching" | "nudged" | "done" | "needs_user" | "stopped" | "off",
  "stop_reason": null | "nudge_cap" | "budget",
  "last_verdict": null | { "verdict": "on_track" | "stuck" | "drifting" | "done" | "needs_user",
                           "reason": "one sentence", "at": 1792350000000, "nudged": true },
  "nudges_used": 1, "cost_usd": 0.0012, "checks": 3, "last_error": null | "check failed: …",
  "started_at": 1792349000000, "updated_at": 1792350000000 }
```

- **Settings.** `trigger: "turn_end"` (default) checks shortly (2 s) after each turn ends;
  `"interval"` checks every `interval_minutes` (1 to 1440, default 10) while the session is
  idle. `max_nudges` 0 to 100 (default 5; 0 only reports). `model` is the judge
  (`provider/model`): default `deepseek/deepseek-flash` when a `deepseek` provider is configured,
  else the session's own model. `budget_usd` 0 to 100 (default 0.25) caps what the checks of this
  watch may cost. `enabled: false` keeps the watch (state `off`) but checks nothing.
- **Storage.** The watch is `Session.meta.watchguard` (exactly the `WatchStatus` above), so it
  survives restarts and comes with `list_sessions`, `get_session` and `session_upserted`; module
  bookkeeping never changes the session's `updated_at` (the list does not reorder). The event is
  the same object; `watch: null` means it was cleared. Clients may read either.
- **`set_watch` again.** A different objective starts a new watch (new `id`, counters at 0). The
  same objective keeps `nudges_used`, `cost_usd`, `checks` and `last_verdict`, sets the state to
  `watching` (or `off`) and clears `stop_reason`: raising `max_nudges` or `budget_usd` resumes a
  stopped watch. A watch set on an idle session that has an answer is checked at once.
- **A check.** Skipped while a turn runs or a permission request waits, after a turn the user
  stopped (abort: the user is driving), before the first answer, and (`turn_end`) when nothing
  changed since the last check. The judging request is one system prompt and one user message
  (objective, status, nudges used, waiting permission requests, the plan, and the newest messages
  that fit 6 000 characters: long text keeps its end, tool calls become one line each, reasoning
  is left out); **no tools**, thinking off, at most 600 output tokens. Its cost (the provider's
  figure, else the catalog price, else an estimate) goes to `cost_usd`; it is not part of the
  session's own usage or `usage_summary`. An unusable answer or a provider error is recorded in
  `last_error` and changes nothing else.
- **Verdicts.** `on_track`: state `watching`. `stuck` / `drifting`: a nudge (the judge's text, at
  most 600 characters, control and bidi characters removed; or a plain one built from the
  objective), `nudges_used + 1`, state `nudged`; delivered `queue` (an idle session starts a turn)
  or `steer` when a turn started meanwhile. No nudge when the user wrote a message or a permission
  request appeared while the judge thought. `done` / `needs_user`: the watch ends in that state.
- **Hard limits.** Past `max_nudges` a stuck or drifting verdict ends the watch: `state: "stopped"`,
  `stop_reason: "nudge_cap"`. Once `cost_usd >= budget_usd` the next check does not run:
  `stopped` / `budget`. The watchguard never answers a permission request and never runs a tool:
  it reads sessions, writes its own meta key and sends messages.
- **Notification.** When a watch ends (done, needs the user, stopped) the daemon sends one
  `watch_status` with `"notify": true` and an `info` notice for the session ("Watchguard: the objective
  is met. …", "Watchguard: this session needs you. …", "Watchguard stopped: it sent 5 of 5
  nudges …"). Clients raise their notification on `notify`, never on a replayed state.
- **Errors.** `invalid` (empty objective, over 4 000 characters, a setting out of range, unknown
  trigger), `unknown_model` (the judge's provider is not configured), `session_not_found`. A
  daemon without the module answers `unknown_command`: hide the Watch UI.
- **Testing.** codado-mock answers judging requests (system prompt starting "You are codado's
  watchguard") with the scenario `watchguard`: `[watch:stuck,done]` anywhere in the objective or
  the session's messages gives entry n after n nudges (the last one repeats; `on_track` without the
  directive).

## Forks, rewind and removing messages (2026-11-04)

The design is in `docs/FORKS_PLAN.md`. All optional commands; the desktop probes `discard_messages`
(a made-up id answers `session_not_found`) and hides the actions against an older daemon.

    { "type": "fork_session", "session_id": "ses_…", "message_id": "msg_…", "position": "before" | "after" }
      → { "session": Session, "draft": { "text": "…", "attachments": [] } | null, "changed_files": ["…"], "copied_messages": 4 }
    { "type": "discard_messages", "session_id": "ses_…", "message_id": "msg_…", "scope": "turn" | "from_here", "allow_summary_reset": false }
      → { "message_ids": [], "removed_at": 0, "changed_files": [], "summary_reset": false, "draft": null, "context_tokens": 0 }
    { "type": "restore_messages", "session_id": "ses_…", "message_ids": [], "allow_summary_reset": false }
      → { "message_ids": [], "summary_reset": false, "context_tokens": 0 }
    { "type": "erase_messages", "session_id": "ses_…", "message_ids": [] } → { "message_ids": [] }

- `Message.removed_at`: when the user took it out of the context; everything one action removed shares
  it. Always with `discarded: true`. `retry_turn`'s failed attempts have `discarded` without it.
- Events: `messages_discarded` gains `removed_at`; new `messages_restored` and `messages_erased`.
- `Session.meta.fork = { from_session, from_message, from_seq, position, forked_at, changed_files }`, and
  `parent_id` is the source. A fork has no `meta.agent`, so it is no agent.
- `invalid`: a running or compacting session, unsent user messages, a message being written as a fork
  point, a removal inside the compaction summary without `allow_summary_reset`, erasing what was not
  removed. `not_found`: an unknown message.
- Copied messages have no `usage`, or the spend summary (which sums every row) would count them twice.

## Optimize prompt (2026-11-04)

The design is in `docs/PROMPT_HELPER_PLAN.md`. Optional commands; the desktop probes
`start_prompt_helper` with an empty draft, which is refused before anything starts.

    { "type": "start_prompt_helper", "session_id": "ses_…" | null, "cwd": "…" | null, "draft": "…", "attachments": ["name"], "model": "provider/model" | null }
      → { "helper_id": "ses_…", "model": "provider/model", "session": Session }
    { "type": "close_prompt_helper", "helper_id": "ses_…" } → {}

- A helper is an ordinary session marked `meta.prompt_helper = { of }`: `get_session`, `subscribe`,
  `send_message` and `abort` work on it, and it sends the usual events (clients must keep it out of
  their lists; `list_sessions` and `search_sessions` leave it out).
- Its answers end in `<questions>` (`Q:` and `- option` lines) or `<prompt>` and `<notes>`.
- Closing moves its spend to the parent session and deletes it. Leftovers older than a day are deleted
  when the daemon starts.

## Session order (2026-11-05)

The design is in `docs/SIDEBAR_SCROLL_PLAN.md`.

`Session.last_user_at` (optional integer, ms): when the user last sent this session a message. Absent until
then. Model steps, watchguard nudges and other sessions' messages leave it alone; a fork gets the time it was
made. Clients sort by it, falling back to `created_at`, instead of `updated_at`, which moves with every step.
An older daemon does not send it, and the list then falls back to `created_at`.

## Removing an answer (2026-12-01)

`discard_messages` takes `scope: "answer"`: the model's messages of the message's turn are removed (a tool
call carries its result, so the pair goes together); the user's messages of that turn stay. Refused
(`invalid`) when the turn has no answer left. `draft` is always `null`. An older daemon refuses the
unknown scope; the desktop shows the error.

## Stopping a session without its agents (2026-12-01)

`abort` takes `keep_agents: true`: only that session's turn stops. Its running agents keep working,
and its wake budget (`limits.agent_wakes`) is used up, so their reports wait in its queue until the
user writes again (which renews the budget) instead of starting a turn. Without it, `abort` stops the
session's whole subtree as before. Daemons that honour it list `abort_keep_agents` in
`HelloResult.features`; the desktop offers the choice only then (an older daemon would ignore the
field and stop everything). Esc stays the one kill switch; the Stop button asks while agents run.

## Archiving sessions (2026-12-01)

`Session.archived_at` (optional integer, ms): set while the session is archived. Optional command
`archive_session { session_id, archived }` -> `{}` archives the session and every agent below it, or
brings them back; refused (`invalid`) while any of them runs, `session_not_found` for an unknown id.
Archiving is not activity: `updated_at` does not move. `list_sessions` still returns archived sessions
(marked) and search still finds them; clients leave them out of their default lists. The desktop shows
them under Sidebar › Group and sort › Archived sessions; the TUI leaves them out.

## The browser in the app (2026-12-14)

Per connection, never stored or broadcast (design: [../BROWSER_PLAN.md](../BROWSER_PLAN.md) §11).

```jsonc
// This client shows browser pages in a pane (dock) or not; where it is (physical px on Windows).
// Re-sent after every hello: the claim lasts for the connection.
{ "type": "browser_client", "dock": true, "home": { "x": 1200, "y": 700 } }          // -> {}
// One live view per connection; session_id null stops it. tab null: follow the agent's tab.
{ "type": "browser_view", "session_id": "ses_…", "tab": null, "width": 720, "height": 900, "scale": 1.5 }
                                                                     // -> BrowserViewState
{ "type": "browser_view_ack", "frame": 7 }                           // -> {}; the next frame waits for it
{ "type": "browser_input", "session_id": "ses_…", "tab": null,
  "input": { "kind": "mouse", "action": "down", "x": 412.5, "y": 233, "button": "left",
             "buttons": 1, "click_count": 1, "modifiers": 0 } }      // -> {} or an error
  // kinds: mouse (move|down|up), wheel {delta_x, delta_y}, key {action, key, code, key_code,
  // text, location, repeat}, text, navigate {url}, back, forward, reload, stop,
  // dialog {accept, text}; modifiers: Alt 1, Ctrl 2, Meta 4, Shift 8; x, y in the page's CSS px
{ "type": "browser_window", "session_id": "ses_…", "popped": true }  // -> BrowserViewState
```

Events, only to the connection that holds the view: `browser_frame { session_id, tab, frame,
data (base64 JPEG), width, height (the page's CSS size the picture covers) }` and
`browser_view_state { state }`, where `BrowserViewState` is `{ session_id, running, tabs: [{ name,
title, url, private }], current, viewing, headless, docked, popped, busy, handoff, dialog: { kind,
message } | null }`. Older daemons answer `unknown_command`: the app logs it, the browser stays its
own window (nothing parks it) and the pane stays empty. The app's choice is Settings › Browser ›
*Show the browser* (`browserPane`: `app` or `window`; `window` sends `dock: false`).
