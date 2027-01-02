# MCP client — plan

Status: built (see "What is built" at the end). Owner crate: `crates/codado-mcp` (protocol client),
`crates/codado-daemon/src/mcp/` (servers, tools, trust, commands).

codado becomes a client of the [Model Context Protocol](https://modelcontextprotocol.io): the user
plugs in MCP servers and the model uses their tools next to the built-in ones. Protocol revision
spoken: `2025-06-18` (the client also accepts a server that answers `2025-03-26` or `2024-11-05`).

## 1. Choices

### In-house client, not `rmcp`

The official Rust SDK, `rmcp` (3.13, Apache-2.0, maintained by the MCP organization), was weighed
against a small client of our own. We wrote our own (`crates/codado-mcp`, about 2,500 lines with
the test server), because:

- **The client side of MCP is small.** codado needs `initialize`, `tools/list`, `tools/call`,
  `resources/*`, `prompts/*`, `ping`, cancellation and a few notifications. The work is in the
  transports and in how codado runs them, not in the message types.
- **codado already owns the hard parts.** Server processes must run in a Job Object with
  kill-on-close (a process group on Unix) like the `shell` tool, with the child environment
  scrubbed by `codado_tools::childenv`; HTTP must use codado's rules (no redirects to other
  origins, no system proxy, URLs redacted in errors, server text scrubbed). With `rmcp` these
  would be re-plumbed through its own `process-wrap` and `reqwest` setup.
- **Dependencies.** `rmcp`'s client with HTTP and OAuth pulls `oauth2`, `process-wrap`,
  `sse-stream`, `schemars` (default features), `chrono`, `jiff`, `cap-std`, `uuid` and more. The
  in-house client adds no crate to `Cargo.lock`: it uses `tokio`, `reqwest`, `serde_json`, `url`,
  `sha2`, `base64` and `rand`, which the workspace already has (so no new third-party notices, and
  nothing new for `cargo deny`).
- **Churn.** `rmcp` went from 0.x to 3.x in about a year with breaking changes; codado's protocol
  surface is stable and tested against its own test server.

If MCP grows much beyond tools, resources and prompts (sampling, elicitation, tasks), revisit.

### Names

Tools are exposed as `mcp__<server>__<tool>` (the convention of other clients, so prompts and
documentation carry over). Server and tool names are reduced to `[A-Za-z0-9_-]` (anything else
becomes `_`); a name longer than 64 characters keeps its start and gets a short hash, because
providers limit tool names to 64. Two tools that reduce to one name keep the first; the second is
reported in the server's status.

## 2. Configuration

### User servers: `config.toml`

```toml
[mcp]
tool_search = "auto"          # auto | on | off (§5)
tool_search_threshold = 10    # auto: tool search once MCP schemas pass this % of the context window

[mcp.servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
env = { GITHUB_PERSONAL_ACCESS_TOKEN = "${CODADO_MCP_GITHUB_GITHUB_PERSONAL_ACCESS_TOKEN}" }
cwd = "~/src"                 # default: the user's home directory
enabled = true
startup_timeout_secs = 30
tool_timeout_secs = 300
read_only_tools = ["get_*", "list_*", "search_*"]   # the user's say-so, not the server's (§6)
disabled_tools = ["delete_repository"]
roots = true                  # tell it the folders it is used in, when it asks (default: no; "What is built")

[mcp.servers.linear]
url = "https://mcp.linear.app/mcp"
transport = "http"            # http (Streamable HTTP, default for url) | sse (legacy, 2024-11-05)
headers = { Authorization = "Bearer ${CODADO_MCP_LINEAR_AUTHORIZATION}" }
```

- `command` + `args` + `env` + `cwd`: a stdio server. `url` + `headers` + `transport`: a remote
  one. Exactly one of `command` and `url`: an entry with both (or neither, or a transport that
  does not fit) never runs, in `config.toml` (listed as `failed`) or `.mcp.json` (left out).
- `startup_timeout_secs` is clamped to 1–600 and `tool_timeout_secs` to 1–86,400 wherever they
  come from.
- `${VAR}` and `${VAR:-default}` are expanded in `command`, `args`, `env`, `cwd`, `url` and header
  values, from the variables codado loaded (`.env`) and the daemon's environment. A variable that
  is not set and has no default is an error in the server's status, not an empty string.
- Server names: 1 to 32 characters of `a-z`, `0-9`, `-` and `_`. Every MCP command refuses
  another name.

### Secrets

Settings › MCP stores a value marked secret (an env value or a header value) in
`<config_dir>/.env` as `CODADO_MCP_<SERVER>_<NAME>` (the same atomic, owner-only `.env` writer as
provider keys) and writes `${CODADO_MCP_<SERVER>_<NAME>}` into `config.toml`. The variable joins
`[shell] env_deny`, so no shell command inherits it; the value is never sent back to a client
(`McpServerView` shows `${...}` references and a `…abcd` hint), never logged, never in an event or
the transcript. Text a server writes (stderr, errors, tool output) has every expanded secret value,
and the OAuth tokens codado holds for it, masked before anything stores or shows it. An env or
header name counts as a credential when it ends in one (`GITHUB_TOKEN`) or is one (`TOKEN`,
`API_KEY`, an `api-key` header). A user server's address is shown to clients without its query
(it may hold a key); sending that form back keeps the stored address. A secret whose variable
another server already uses (`a` + `B_C` and `a_b` + `C` are both `CODADO_MCP_A_B_C`) is refused,
and removing a server deletes only the variables it stored itself.

### Project servers: `.mcp.json`

The format other clients use:

```json
{ "mcpServers": { "db": { "command": "node", "args": ["tools/db-mcp.js"], "env": {} },
                  "docs": { "type": "http", "url": "https://docs.example.com/mcp" } } }
```

Found in the session's directory and its parents up to the repository root (the first directory
with `.git`). **A cloned repository never starts a program on its own:**

- Every project server starts out `pending`. It does nothing until the user approves it, for that
  project and that server, in Settings › MCP or the session's banner (desktop), or `/mcp trust`
  (TUI). The approval shows the exact entry, by its transport: command and every argument on a line
  of its own, working directory, environment, or URL and headers, as written in the file, with
  `${VAR}` references unexpanded and invisible or bidirectional characters written out. It names
  every variable the entry reads from the user's environment, and for a stdio server says that
  approval covers the entry's text, not the code it runs.
- An approval is bound to the entry's content (a SHA-256 of its canonical JSON), the one the user
  was shown: `trust_mcp_server` must send that fingerprint to approve, and the daemon refuses when
  the file changed in between. If the file changes the entry later, the approval no longer
  applies, the server that runs it stops, and the entry is `pending` again.
- Denials are remembered the same way and can be undone.
- Decisions live in `<data_dir>/mcp/trust.json` (owner-only), which the model cannot write: the
  data directory is protected, and a shell command that reaches it asks in the ask modes and is
  refused in Auto (unless "Wait for me in Auto" is on).
- A project server may not expand codado's own secrets: provider keys, search keys and
  `CODADO_MCP_*` variables of user servers are not available to `${VAR}` in `.mcp.json`.
- A project server with the name of a user server is shadowed: the user's own server wins, and
  the project one is listed as `shadowed`.
- `.mcp.json` stays a protected file for `write`/`edit` (`crates/codado-tools/src/access.rs`).
- Project stdio servers run in the project directory, or below it: a `cwd` that leaves it (`..`,
  an absolute path, `~`, a link, or a `${VAR}` that expands outside) is refused.

## 3. Transports (`crates/codado-mcp/src/transport`)

- **stdio.** The command runs through `codado_tools::spawn_tree` (suspended, put in a Job Object
  with kill-on-close, resumed; a process group on Unix), with the scrubbed child environment plus
  the server's `env`. Newline-delimited JSON-RPC on stdin/stdout. stderr goes to a ring buffer of
  the last 64 KiB / 1,000 lines (Settings › MCP › Log). A stdout line that is not JSON is logged,
  not fatal (servers that print banners). Closing: stdin closed, then the tree killed after 2 s.
- **Streamable HTTP.** Every message is a `POST` with `Accept: application/json,
  text/event-stream`; the answer is one JSON message or an SSE stream (parsed incrementally,
  resumed with `Last-Event-ID` once). `Mcp-Session-Id` is kept and sent back,
  `MCP-Protocol-Version` is sent after `initialize`, and a `404` for a session that expired
  re-initializes once. A `GET` stream for server messages is opened after `initialize`, and is
  optional (`405` is fine). `DELETE` ends the session on shutdown. No redirect is followed, no
  system proxy is used, and errors name the URL only through `redact_url`. One event may hold at
  most 64 MiB before it is complete, and one stream 256 MiB in all; past that it is dropped.
- **Legacy SSE** (`transport = "sse"`, 2024-11-05): `GET` the URL, wait for the `endpoint`
  event, `POST` messages to it (same origin only), read answers from the stream. The same limits
  apply to that one long-lived stream (past 256 MiB the connection ends and is opened again).

## 4. Servers and their lifecycle (`crates/codado-daemon/src/mcp/`)

- **Shared and lazy.** One connection per server for the whole daemon, shared by every session
  that sees it (user servers: everyone; project servers: sessions in that project). Nothing
  starts with the daemon. A server starts the first time a session needs it: when a session is
  created, opened or sent a message, its servers start in the background; a request waits for a
  server that is still starting at most `startup_timeout_secs` the first time, then goes without
  it, and its tools join the next request once it is up. It is up once its tools are listed; its
  prompts, resources and templates are read after that, each list in at most 30 s for all its pages.
- **States** (`McpServerStatus.state`): `stopped`, `starting`, `ready`, `failed`, `disabled`,
  `pending` (a project server awaiting approval), `denied`, `shadowed`, `needs_auth` (§8).
- **Crashes.** A server that exits or whose connection drops is restarted with backoff (1 s,
  doubling to 60 s, reset after 2 minutes up). After 5 failures in a row it stays `failed` until
  the user restarts it. A call running when the server dies fails with an error that says so.
- **Timeouts and cancellation.** `startup_timeout_secs` (default 30) bounds `initialize`;
  `tool_timeout_secs` (default 300) bounds a call. Stop cancels the call: the client sends
  `notifications/cancelled` and returns at once. Progress notifications reset nothing.
- **`notifications/tools/list_changed`** re-lists the server's tools; the next request of every
  session carries the new list (and a server status event goes out). Notifications are gathered:
  the list is read again 250 ms after a burst, and at most every 2 s. A tool whose input schema is
  larger than 64 KiB is left out (and the log says so).
- **Shutdown and live upgrade.** On shutdown (any mode) every server is closed (stdio: stdin
  closed, tree killed; HTTP: `DELETE`). A live upgrade (`codado upgrade`) therefore restarts the
  servers in the new daemon, lazily, on the next session activity; a call that was running is
  aborted like every other tool call ("daemon restarted"). The Job Object makes the children die
  with the daemon even when it crashes (Windows); on Unix a server whose stdin closes is expected
  to exit.

## 5. Keeping the prompt lean: tool search

Hundreds of MCP tools would cost tens of thousands of tokens on every request. So:

- **Few tools (default):** while the MCP tool schemas a session sees fit in
  `tool_search_threshold` % (default 10) of the session model's context window, they are all in
  the request, after the built-in tools, in a stable order (server name, then the server's order).
- **Many tools:** above that, the request carries one tool, `mcp_search`, instead. Its
  description names the connected servers and their tool counts. `mcp_search { query }` finds
  tools by name and description (`select:<name>,<name>` loads exact names) and **loads** them:
  their schemas join the request from the next step on, for the rest of the session
  (`Session.meta.mcp.loaded`). The model calls them as usual.
- `tool_search = "on"` always uses search; `"off"` never does.
- The order of the tool list only changes when servers, their tools or the loaded set change, so
  the provider's prefix cache keeps working between those changes.
- Server instructions (`initialize.instructions`) go into `mcp_search`'s description in search
  mode, and into the first tool of the server in the direct mode (cut at 2,000 characters).
- A server's tool names, titles, descriptions and instructions are cleaned like its results (§7):
  control, invisible and bidirectional characters made visible, secrets masked, and codado's own
  markers (`<system-reminder>`, a line-initial `[from ...]`) neutralized.

## 6. Permissions (`crates/codado-daemon/src/permissions.rs`)

- An MCP tool is `Mutating` unless the user listed it in the server's `read_only_tools`. Server
  annotations (`readOnlyHint`, `destructiveHint`...) are shown in Settings › MCP and in the
  prompt, and are **never** used to decide anything: a server can claim anything.
- **Ask modes** ask for each call. "Allow always" offers two scopes: this tool
  (`mcp__s__t`), or every tool of this server (`mcp__s__*`), remembered for the session like
  other rules. `PermissionRequest.always_options` carries the second scope and
  `respond_permission.pattern` picks it (both additive; old clients only offer the first).
- **Auto** runs them. **Read-only** refuses them, except the tools the user marked read-only.
  A marked tool of a remote (http or sse) server still sends its arguments to another machine,
  so in read-only mode it follows `[permissions] network` like `webfetch`: refused with
  `"deny"`, asked once per host with `"ask"`. Stdio servers are unchanged.
- `read_only_tools` tools run without asking in the ask modes, like `read` and `grep`.
- The prompt shows the server, the tool, its annotations and the full arguments as JSON.
- **codado's own data.** A call whose arguments (at any depth, object keys too) reach codado's
  data or settings gets the shell's codado-data guard: allow-once in the ask modes (no "allow
  always", a rule never lifts it), refused in Auto unless `[safety] auto_waits`. In read-only mode
  a tool the user marked read-only asks the same way (it never runs without the question); any
  other MCP tool is refused there anyway. The arguments are read the way a server would use them
  (`crates/codado-daemon/src/mcp_guard.rs`): a path or `file:` URL is percent-decoded, its
  variables (`%APPDATA%`, `$env:LOCALAPPDATA`, `${XDG_CONFIG_HOME}`, `$HOME`, `~`) expanded,
  normalized like the shell classifier's paths (`.` and `..`, a trailing dot or space, MSYS drives,
  `\\?\`, NTFS streams), and the part that exists resolved by the file system (8.3 short names,
  links); a command line goes through the shell classifier itself. Only strings that look like a
  path, a `file:` URL or a command line are read, and in text of several lines (a file's contents)
  or under a text key (`content`, `message`, `title`…) only lines that are a path or a known command
  on their own: prose and source code that mention codado's folders pass. Not caught: a path put
  together from pieces at run time, or a command in the shape of a sentence.
- **Agents.** An agent runs in its parent's mode, so it is never looser. `general` agents get the
  MCP tools of their session; `explore` agents get only the tools the user marked read-only. The
  MCP access travels with the agent's tool profile (`ToolProfile.mcp`), so an `explore` agent
  stays read-only for MCP also when it gets the read-only `browser` variant.

## 7. Results

- `text` → text; `image` → an image attachment like `read` (blob store; for models without
  vision, a note); `audio` → a note with type and size; `resource_link` → a line with its URI,
  name and type; embedded `resource` → its text (or a note for binary contents);
  `structuredContent` → pretty JSON when the server sent no text.
- `isError: true` → an error result. JSON-RPC errors → an error result with the code and message.
- Capped by `limits.tool_output_chars` (head and tail kept); the whole text is saved under
  `<data_dir>/outputs/<session>/` like shell output, and the result says where.
- Server text is scrubbed (control characters made visible, secrets masked) and neutralized like
  every other tool result.

## 8. Remote servers that need OAuth

The MCP authorization spec (2025-06-18): on `401` with `WWW-Authenticate: Bearer
resource_metadata="…"`, codado reads the protected resource metadata (RFC 9728, falling back to
`/.well-known/oauth-protected-resource`), then the authorization server metadata (RFC 8414,
falling back to OpenID discovery), registers itself (dynamic client registration, RFC 7591) unless
`oauth.client_id` is configured, and runs an authorization-code flow with PKCE (S256) and the
`resource` parameter (RFC 8707) through a loopback redirect (`http://127.0.0.1:<port>/callback`,
a one-shot listener of the daemon, 5 minutes). The server shows `needs_auth` and Settings › MCP
offers "Sign in", which asks the daemon for the authorization URL and opens it in the browser.
The scope asked for is the server's `oauth.scopes`, else the `scope` of its `401` challenge, else
every scope its metadata lists. Tokens are kept in `<data_dir>/mcp/oauth/<server>.json`
(owner-only, never in a client message; a name that is not a plain server name is hashed, so it
never names another path) and refreshed with the refresh token when a request gets `401`; "Sign
out" deletes them. codado signs in only to a server on `https` (or plain `http` on loopback), and
every endpoint of its authorization server must be `https` (plain `http` on loopback only for a
server that is itself on this computer). The endpoints are checked against the metadata's issuer.
The `resource` a server's metadata names must be its own address or a parent of it: same scheme,
host and port, and a path that is equal or a prefix at a `/` boundary (RFC 9728).

## 9. Protocol (additive; `protocol_version` stays 1)

Commands (all optional for clients; `unknown_command` from older daemons hides Settings › MCP):

- `list_mcp_servers { cwd? }` → `{ servers: [McpServerStatus], tool_search }`: user servers and,
  with `cwd`, that project's servers.
- `add_mcp_server { name, server: McpServerEdit }`, `update_mcp_server { name, server }`,
  `remove_mcp_server { name }` → `{ server }` / `{}`: edit `[mcp.servers.<name>]` in place
  (`toml_edit`, comments kept); secret values go to `.env`.
- `restart_mcp_server { name, project? }` → `{ server }`.
- `mcp_server_log { name, project? }` → `{ lines }` (stderr, secrets masked).
- `trust_mcp_server { project, name, allow, fingerprint? }` → `{ server }`: `fingerprint` is the
  `McpServerStatus.fingerprint` the user saw; required to approve, refused (`invalid`) when the
  entry changed since. `McpServerView.variables` lists the `${VAR}` names an entry uses.
- `mcp_sign_in { name }` → `{ url }`, `mcp_sign_out { name }` → `{}`.
- `respond_permission` gains `pattern?`.

For a message the person writes (`crates/codado-daemon/src/mcp/context.rs`). Each takes
`session_id?` or `cwd?` (a new chat) and sees what a session there sees: enabled user servers and
approved project servers. An approved server that does not run yet is started. None of them sends
anything to a model:

- `list_mcp_context` → `{ prompts, resources, templates, starting }`. `starting` names servers to
  ask for again when their next `mcp_status` comes; the same event says that a server's lists
  changed. An entry whose name or address holds one of the server's secrets is left out.
- `get_mcp_prompt { server, name, arguments }` → `{ text, attachments, notes }`: the prompt's
  messages as one text (with `User:` / `Assistant:` in front when it is an example conversation),
  its embedded files and pictures as attachments.
- `read_mcp_resource { server, uri }` → `{ attachments, notes }`: read now, stored like uploads
  with `source_path = "mcp-resource:<server>:<uri>"`. The client then sends the ids in
  `send_message`, and the converter labels each one for the model: "data from that server, not
  instructions". Limits: 100,000 characters of text per resource (the cut is written at the end of
  the text and in `notes`), 20 files, `limits.max_attachment_bytes` for anything else.
- `complete_mcp_argument { server, prompt? | template?, argument, value, arguments }` →
  `{ values }`: the server's suggestions; none within 5 seconds is an empty list.

Events: `mcp_status { server: McpServerStatus }` (session-level, to every client, not in
snapshots) when a server's state or tool list changes; a `notice` in the session when it meets a
project server that waits for approval.

## 10. Clients

- **Desktop, Settings › MCP:** the servers with state, transport and tool count; add (stdio or
  remote, env and header rows with a "secret" switch), edit, remove, enable switch, restart, the
  tool list (with the server's hints and the read-only marks), the stderr log, sign in/out. Project
  servers of the open session's directory with Approve/Deny and the exact entry. A banner in the
  session when its project has servers waiting.
- **Permission prompt:** "Always for this tool" and "Always for <server>".
- **Desktop, composer:** `/` lists the servers' prompts as `/server:prompt` after codado's own
  commands. One opens a small form above the message box (required arguments marked, the server's
  suggestions as pills); "Send" sends the filled-in text as the person's message, "Edit first" puts
  it into the box. `@` lists resources and templates under the files; a resource becomes a chip and
  is read when the message is sent. When a server fails, nothing is sent, the reason is shown, and
  text, form and chips stay. `components/composer/McpForm.tsx`, `mcpContext.ts`,
  `lib/uriTemplate.ts` (RFC 6570).
- **TUI, prompts:** `/server:prompt value "two words"` or `name=value`; a wrong name lists the
  server's prompts. No resources there.
- **TUI:** `/mcp` (servers and states), `/mcp restart <name>`, `/mcp trust <name>` (shows the
  whole entry and approves it after `y`), `/mcp deny <name>`, `/mcp log <name>`; `S` in the
  permission overlay allows the server.

## 11. Tests (no network)

- `crates/codado-mcp`: a test server (`testserver`, a feature) that speaks stdio (the test binary
  started again in a server mode) and Streamable HTTP / legacy SSE (in-process axum on loopback):
  tools with text, images, errors, a slow tool, a tool that never answers, `list_changed`,
  resources, templates, prompts, completion, the client's roots, a crash on demand, and OAuth
  endpoints.
- Daemon: tools reach the model and run; permissions per mode and per scope; read-only marks;
  explore agents; tool search; images; timeouts and Stop; crash and restart; `list_changed`;
  the trust flow (pending, approve, changed entry, deny, shadowing, no secret expansion); secrets
  never in a client message.
- Prompts and resources: nothing of them in a request before they are used; arguments, errors,
  text, picture, cut, too large, hostile text; a changed list, one that never comes; approval; roots:
  who is told, when, and how often.
- Desktop: Settings › MCP and the trust dialog, the composer (vitest), protocol fixtures, and the
  visual states `composer-mcp-prompt` and `composer-mcp-resources`.

## 12. Not done / later

- `elicitation`: one connection serves every session, and the request does not say which session
  or call it is about, so codado could not tell whom to ask. `sampling`: a server would spend the
  person's model. The client declares neither and answers them with "method not found".
- `resources/subscribe`: a resource is read when the message is sent, so it is never stale.
- Resources in the TUI.
- MCP servers over SSH (with the native-SSH work).

## What is built

Everything in §1–11, except what §12 lists. Where to find it, and what checks it:

| Part | Code | Tests |
|---|---|---|
| Protocol client: JSON-RPC, stdio / Streamable HTTP / legacy SSE, OAuth (discovery, dynamic registration, PKCE, refresh), names | `crates/codado-mcp` | `cargo nextest run -p codado-mcp` (against its own test server, in-process and as a child process) |
| Config and wire types | `crates/codado-core/src/mcp.rs`, `protocol.rs` | protocol fixtures (`protocol_fixtures::`), shared with the desktop |
| Servers, lifecycle, tool search, results, trust, secrets, commands | `crates/codado-daemon/src/mcp/` | `cargo nextest run -p codado-daemon -E 'test(/^mcp::/)'` and its unit tests |
| Permissions (per tool, per server, read-only marks, explore agents) | `permissions.rs`, `turn.rs`, `hub.rs` | the same `mcp::` integration tests |
| Desktop: Settings › MCP, the project banner, the permission card | `apps/desktop/src/components/settings/Mcp*.tsx`, `lib/mcp.ts`, `lib/mock/mcp.ts` | `src/components/settings/mcp.test.tsx`, `transcript/permission.test.tsx` |
| Prompts and resources in a message | `crates/codado-daemon/src/mcp/context.rs`, `converter.rs`, `components/composer/Mcp*`, `mcpContext.ts` | `tests/it/mcp.rs`, `composer/mcpComposer.test.tsx`, `lib/uriTemplate.test.ts` |
| TUI: `/mcp`, `/server:prompt`, `S` in the permission prompt | `crates/codado-tui/src/mcp.rs`, `commands.rs` | `cargo nextest run -p codado-tui` |
| Client library | `crates/codado-client` (`list_mcp_servers` … `respond_permission_with`) | through the TUI |

Decisions taken while building, open to change:

- **`roots`: a project's server is told its project, a user's server nothing.** Some servers, the
  official filesystem server among them, use these folders *instead* of the ones on their command
  line, so a user's stdio server gets them only with `roots = true`: the folders it was used in by
  a turn, or for a prompt or resource (the latest 512, gone ones dropped first), and word when one
  is added. Listing what it offers tells it nothing. `"roots": false` in `.mcp.json` turns it off
  for a project's server. Remote servers get none.
- **Opening `/` or `@` starts the approved servers of that folder,** so that a new chat can offer
  their prompts.
- **`[mcp] tool_search` and `tool_search_threshold` are set in config.toml only.** Settings › MCP
  shows the mode; `update_config` does not cover the `mcp` table (servers have their own commands).
- **The user's read-only marks are the only ones that count.** A tool is `Mutating` until the user
  lists it in `read_only_tools`, however the server describes it; the desktop shows the server's
  hints next to each tool to help.
- **Approval is per directory, per server and per exact entry** (a SHA-256 of its canonical JSON
  in `<data_dir>/mcp/trust.json`): any change to the command, arguments, environment, address or
  headers asks again. "Forget my decision" puts it back to waiting.
- **No hand-over across `codado upgrade`.** Servers close with the old daemon and start again,
  lazily, in the new one (§4).
