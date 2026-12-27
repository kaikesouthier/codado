# codado desktop — plan

The primary client is a real desktop application for Windows and Linux, with the look and feel
of the Claude desktop app and opencode desktop: a calm, polished chat UI with live thinking,
rich tool cards, diffs, images and many sessions. The daemon/protocol design does not change:
the desktop app is one more client of the daemon. The ratatui TUI stays as a secondary client
for terminal/SSH use (`codado tui`).

## Shell decision update (2026-10-18, night): Electron, not Tauri

Research (docs/research/tauri.md) changed the shell choice; everything else below still holds.
- Tauri builds fine here, but **agents cannot open a WebView2 window on this machine** (the
  antivirus blocks msedgewebview2.exe spawned from agent processes), so the real app could not be
  validated tonight. **Electron launches and is fully drivable by Playwright's `_electron` API**
  (probe verified: window, screenshot, text) → real-app E2E and vision checks are possible.
- **opencode moved its desktop app from Tauri to Electron in April 2026** (WebKitGTK rendering
  slower/inconsistent on Linux). Electron = the same Chromium on Windows and Linux, so one set of
  visual goldens and perf numbers covers both. Claude desktop is Electron too.
- Newer WebView2 (≥143) blocks webview→127.0.0.1 traffic (Local Network Access); with Electron the
  daemon connection lives in the **main process**, so the renderer never touches the network and
  **never sees the daemon token** (security review WP10 satisfied by construction).
- Cost: ~90 MB installer and higher idle RAM than Tauri — acceptable for a desktop dev tool.

Resulting architecture: `apps/desktop/` = Electron main + preload (TypeScript, esbuild) + renderer
(React 19 + Vite + Tailwind v4, design from docs/design/DESIGN.md + tokens.css). The main process
discovers/spawns the daemon (`codado daemon --detach`, same daemon.json rules as codado-client),
holds the WebSocket, and bridges to the renderer over a MessagePort (events + request/response);
attachments go renderer → main (ArrayBuffer) → daemon HTTP. Native: dialogs, notifications, tray,
single-instance lock, window state, clipboard images (`clipboard.readImage()`), drag-drop of files
(Electron gives real paths via `webUtils.getPathForFile`). Packaging: electron-builder — NSIS on
Windows (buildable here), AppImage + deb on Linux (CI). A browser mode (direct WS, token from a
dev-only URL param) exists only for tests/dev and the future phone view.
The table below is the original Tauri-era plan; read "Tauri" as "Electron" for the shell row.

## Stack decision

| Layer | Choice | Why |
|---|---|---|
| Shell | **Tauri 2** (stable 2.12), Rust | Native windows on Windows (WebView2, Chromium-based) and Linux (WebKitGTK); small binaries; Rust side reuses `codado-client`/daemon discovery and spawning; native dialogs, notifications, tray, single-instance, window-state plugins. opencode desktop uses Tauri too. Electron = 150 MB+ and a second runtime; egui/iced/Slint cannot reach "Claude-level" typography, markdown, selection and image UX in reasonable time. |
| UI | **React 19 + TypeScript + Vite** | Largest ecosystem for polished components (Radix primitives, shadcn-style), best tooling for tests. Streaming perf handled by architecture, not framework (below). |
| Styling | Tailwind CSS v4 + CSS variables design tokens. **Dark theme is the DEFAULT** (the user asked for it); light and "follow system" are options in Settings. | One token set, themeable, fast iteration. Original palette (inspired by, not copying, any vendor brand); the dark theme gets the most polish. |
| State | Zustand store fed by a WS client outside React; rAF-batched notifications | Token deltas never trigger more than one React commit per frame. |
| Lists | TanStack Virtual (dynamic row heights, stick-to-bottom) | 10k-message sessions stay smooth. |
| Markdown | `marked` lexer → memoized block components; only the unfinished tail block re-parses per frame | Streaming answers cost O(tail), not O(answer). |
| Code | Shiki (lazy, in a Web Worker) for finished code blocks; plain monospace while streaming | Beautiful highlighting without blocking the main thread. |
| Icons | lucide-react | |
| Protocol types | `ts-rs` derives on codado-core types → generated `protocol.ts` | Rust and TS can never drift. |
| Tests | Vitest (+ Testing Library) unit/component; **Playwright** E2E + visual snapshots on Chromium (≈ WebView2) **and WebKit (≈ WebKitGTK)** against a real daemon + mock provider | Validates both platforms' engines from this Windows machine. |

## How the app talks to the daemon

> **Outdated.** This section is the Tauri-era plan and is kept for the reasoning only. The shipped
> app is Electron, and it follows the hardened rules (`docs/ARCHITECTURE.md`, Protocol; WP9 of
> `docs/security/SECURITY_REVIEW.md`): the **main process** reads `daemon.json`, checks the daemon's
> identity proof, and owns the WebSocket (`Authorization: Bearer`, no `Origin` header, the token
> in no URL and never in the webview); the renderer talks to the main process over IPC
> (`apps/desktop/electron/transport.ts`). `get_daemon_info` and `ws://...?token=` from the webview
> (points 1 and 2 below) do not exist. A renderer that must open the WebSocket itself in a plain
> browser (`npm run dev:web` with `?daemon=<port>&token=<token>`, Playwright against a real daemon)
> sends an `Origin`, so the daemon has to be started with `CODADO_DEV_ORIGINS=<that exact origin>`
> (for example `http://127.0.0.1:5199`); see `apps/desktop/README.md`.

1. Tauri (Rust) on startup: read `daemon.json`; if no daemon answers, spawn it (same logic as
   `codado-client`: detached, from the copied exe in `<data_dir>/bin`). Expose
   `get_daemon_info() -> {port, token}` to the webview as a Tauri command.
2. The webview opens `ws://127.0.0.1:<port>/v1/ws?token=…` directly and uploads attachments with
   `fetch` to `/v1/attachments`. No Rust hop on the hot path.
3. Daemon additions: Origin allowlist for Tauri (`tauri://localhost`, `http(s)://tauri.localhost`)
   and the Vite dev origin in dev mode; CORS for the attachment endpoints.
4. Reconnect: same semantics as `codado-client` (backoff, re-read daemon info via the Tauri command,
   re-hello, re-subscribe, re-fetch snapshots). Live daemon upgrade never closes the window.
5. Bonus: the same built frontend can be served by the daemon at `/app` for browser/phone access
   (Phase 5 remote view) with token login.

New protocol commands (additive): `list_files {session_id, query, limit}` (fuzzy @-mention over an
ignore-aware walk, cached per cwd), `get_config` / `update_config` (settings dialog; writes
config.toml), `set_api_key {provider, key}` (writes the config-dir .env, never echoes keys back),
`search_sessions {query}` (titles + message text; SQLite FTS5).

## Screens and components (target look: Claude desktop / opencode desktop)

- **Sidebar**: "New session" button, search, sessions grouped by project (cwd) and recency
  (Today / Yesterday / Previous 7 days), live status (spinner running, amber dot needs permission,
  blue dot unread, red error), hover actions (rename, delete), collapsible.
- **Header**: editable session title, project path chip, model + effort, context-usage ring with
  tooltip (tokens / window, cache-hit %, cost), permission-mode pill.
- **Transcript** (centered column, max ~820 px, comfortable typography):
  - User messages: soft rounded bubble, attachment thumbnails (click → lightbox), origin label
    for watchguard/orchestrator messages.
  - Assistant: markdown with headings, lists, tables, quotes, inline code; code blocks with
    language label + copy button + highlighting.
  - **Thinking block**: live-streaming muted text with a subtle shimmer header "Thinking…";
    collapses to "Thought for 8s · 2.5k tokens ⌄" when done; click to expand.
  - **Tool cards**: icon + verb + target (`Read src/main.rs`, `Edit app.tsx +12 −3`,
    `Ran cargo test`), status (spinner / check / error / denied), expandable body: syntax-colored
    unified diff (split view on wide windows), terminal-styled output with ANSI colors, file
    preview, image results.
  - **Permission card** inline: what will run (command / diff preview), buttons Allow once /
    Always allow / Deny (+ note); keyboard: Enter/A/D.
  - Error / interrupted footers, retry button, copy message, per-message token/cost on hover.
  - "Jump to latest" floating button when scrolled up during streaming.
- **Composer**: auto-growing rounded textarea; paperclip attach (native file dialog), drag-and-drop
  overlay for files/images anywhere in the window, paste images from clipboard; attachment chips
  with thumbnails and remove; `/` command palette popover; `@` file mention popover (daemon
  `list_files`); model picker (searchable, curated list, ctx/price/vision/reasoning badges); effort
  selector; Send ↔ Stop button; while running Enter adds to the running turn
  (Settings › Keyboard: or waits for its end) and Ctrl+Enter steers now.
- **Right panel** (toggle): todo list, files changed this session, background jobs, session info.
- **Command palette** (Ctrl+K): switch session, new session, change model, toggle theme, settings.
- **Settings**: providers + API keys (masked; stored via daemon), default model/effort, permission
  defaults, theme (light/dark/system), font sizes, notifications.
- **Split view**: two sessions side by side (multi-session work).
- Native: OS notifications when a background session finishes or needs permission; tray icon with
  running count; single instance; window size/position persistence; native folder picker for new
  sessions; Ctrl+N / Ctrl+K / Ctrl+W / Ctrl+Tab / Esc shortcuts.

## Performance targets (Playwright-measured)

| Metric | Target |
|---|---|
| Token arrival at daemon → painted, p50 / p99 (300 tok/s) | < 25 ms / < 50 ms |
| Main-thread long tasks (> 50 ms) while streaming | 0 |
| Scroll a 10 000-message session | ≥ 55 fps, no blank rows after settle |
| Switch between two 5 000-message sessions | < 150 ms to first paint |
| Cold app start → interactive (daemon running) | < 800 ms |
| Memory with 5 sessions × 2 000 messages open | < 400 MB (webview) |

## Validation plan

1. Unit/component tests (Vitest): event application (mirrors `codado_core::state::SessionView`
   semantics; shared JSON fixtures generated from Rust), markdown streaming equivalence
   (incremental render == full render), store batching, composer behaviors.
2. E2E (Playwright, Chromium + WebKit) against a real daemon (`CODADO_HOME` temp dir) and the
   `codado-mock` scripted provider: send → live thinking → tool cards → permission approve/deny →
   abort → queue/steer → attachments (drag-drop + paste) → model switch → multi-session →
   daemon restart/upgrade reconnect → settings/API key flow.
3. Visual review: Playwright screenshots of ~25 key states × light/dark × 2 window sizes, reviewed
   by independent vision judges against the design spec; golden images for regressions.
4. Native shell smoke test: build the Windows bundle, launch it, capture the real window to PNG,
   vision-check; verify notifications, folder picker, drag-drop of real files.
5. Linux: identical frontend validated on Playwright WebKit; Tauri Linux bundle (.deb/.AppImage)
   built by a CI workflow (`.github/workflows/desktop.yml`, ubuntu + windows matrix). Not
   buildable on this machine (no WSL/Docker) — needs the user's OK for CI or a Linux VM.
6. Bug hunt: multi-dimension finders + adversarial verification + fixes, as for the core.

## Work plan

1. Research (parallel): Tauri 2 Windows/Linux specifics verified by building a hello app here;
   frontend streaming/virtualization architecture; Playwright on Windows incl. WebKit.
2. Design judge panel: three independent designers build static HTML mockups of the key screens
   (light + dark); vision judges score them against the brief; synthesize the winner + best ideas
   into `docs/design/DESIGN.md` + design tokens.
3. Contract: generated `protocol.ts`, store API, component inventory (written before fan-out).
4. Implementation (parallel, disjoint directories): Tauri shell; frontend data layer; UI
   components/screens; daemon additions; `codado-mock` + Playwright harness.
5. Integration, E2E, visual review loops, perf benchmarks, bug hunt, native smoke test.
