# Changelog

Notable changes to codado. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and versions follow [Semantic Versioning](https://semver.org/) (see [docs/VERSIONING.md](docs/VERSIONING.md)).

## [Unreleased]

## [0.5.1] - 2026-12-14

### Fixed

- **A lead gets all of an agent's report, however long.** Reports reached the lead cut to 4,000
  characters in the note and 8,000 in `agent_read`, whose own text promised the full transcript,
  and an `explore` agent (read-only) had no way to save the rest. A report longer than the note is
  now saved whole in the lead's saved-output folder when it arrives; the note, `agent_read` and
  `agent_wait` name the file first, and the lead reads all of it with `read`, in any permission
  mode. Messages `agent_read` shortens are saved the same way.

## [0.5.0] - 2026-12-12

### Added

- **Desktop control, for vision models (opt-in).** A new `desktop` tool lets a model see and
  operate your apps. One call runs a batch of actions (screenshots, zoom, click, drag, scroll,
  typing, keys, waits) and returns one screenshot at the end, with references to the controls on
  screen from the accessibility tree, so the model clicks a button rather than guessing pixels, and
  a report of what changed after each step. It is off until you turn it on in Settings › Session
  defaults. In the ask modes it asks once per app; it never runs read-only, and it always refuses
  codado itself, sign-in prompts, password managers, apps running as administrator and password
  fields. An orange frame shows while it acts, moving the mouse or typing stops it, and Ctrl+Alt+Esc
  ends the turn. Windows and Linux (X11; Wayland is refused with a reason).

### Security

- **Dependency updates.** `serde_json` 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650,
  RUSTSEC-2026-0659), and patch releases in place of the yanked `serde` 1.0.229, `pin-project-lite`
  0.2.17 and `owned_ttf_parser` 0.25.1. The dependency audit (`scripts/audit.ps1`) passes.

### Fixed

- **Providers that describe their models in detail can be added.** Some gateways (OpenScale and
  others serving model-spec lists) give each model's modalities as objects carrying its limits,
  parameters and prices, not as plain names. codado read none of their models as chat models and
  refused the provider ("no discovered model passed model_filter [] and curation"). It now reads
  the context window, output limit, vision, tool and reasoning support, effort levels and prices
  from them, and the error, when nothing fits, says what was wrong.
- **A provider's models are there as soon as it is added.** Adding one answered before its models
  were discovered, so for a moment the model picker could lack them; it now waits for them when the
  connection test succeeded.
- **Deleting a chat is immediate.** It leaves the sidebar the moment you confirm, with its agents,
  and comes back with an error if the delete fails. In the daemon, a chat that is not open is
  deleted without loading its whole transcript first, a chat's agents are deleted together instead
  of one after another, and the cleanup that follows a delete no longer holds up running sessions'
  writes for up to half a second at a time.

## [0.4.1] - 2026-12-01

### Fixed

- **Scrolling up while an answer streams holds.** A scroll that moved up but ended within 48 px of
  the end (a trackpad, a smooth wheel tick, ArrowUp, the start of a scrollbar drag) pinned the view
  to the end again, so the next streamed token pulled it straight back down. Moving up now always
  leaves the end; only scrolling back down to it follows the stream again.
- **Linux: live activity once a second again.** The sidebar's activity for sessions you are not
  looking at (Thinking, the running tool, tokens per second) went out every two seconds on Linux, and
  states shorter than that, such as Thinking before the first text, never showed. Each tick measured
  a few microseconds short of the one-second minimum and was skipped.
- **Linux and macOS: a daemon the desktop app starts no longer keeps the app's files open.**
  Electron hands every process it starts about a hundred open descriptors (Chromium's sockets, its
  caches in the app's data, the app's own output pipes), and the daemon kept them for life: a script
  or test waiting for the app's output to end waited forever. The daemon now starts with only its
  null stdio, as on Windows.
- **Linux packages.** `npm run dist` on Linux makes the `.deb` too (electron-builder wanted a
  homepage), and the AppImage and `.deb` ship the bundled `codado` without its debug info: 44 MB
  instead of 172 MB.

## [0.4.0] - 2026-12-01

### Added

- **Restart daemon, in Settings.** Settings › Daemon & about restarts the daemon with the live
  hand-off of `codado upgrade`: running turns pause and continue on the new daemon. When a newer codado
  is installed than the one running (a newer app, `CODADO_BIN`, PATH), the restart comes back on it;
  otherwise it restarts on the same build, never an older one. The row says which version it will be
  before you click, and asks first while sessions or background jobs run. The daemon now reports the
  file it runs from in `hello` (`exe`), and restarting from its private copy no longer copies it again.

### Changed

- **Settings, regrouped.** Seven pages instead of ten, one page per nav item in one column, grouped by
  who a setting applies to: Every client (Providers, Web search, Session defaults, Daemon & about) and
  This app (Appearance, Notifications, Keyboard). General is gone (the title bar switch is under
  Appearance, the config file under Daemon & about), Permissions joined Session defaults, About joined
  the daemon page, and "Resume interrupted turns" sits next to Restart. Each page says where its
  settings are saved. Search finds single rows on every page, and a result opens its page with the
  row highlighted. The duplicated version readouts and the SSH placeholder are gone.
- The connection banner's emergency button is now "Force restart", so it is not confused with the
  hand-off restart in Settings.

## [0.3.0] - 2026-12-01

### Added

- **Archive sessions.** Archive a session with its agents from the sidebar (Stop and archive while it
  runs); archived sessions leave the lists, stay searchable and come back under Show › Archived.
- **A lead tidies its own agents.** `agent_manage` clears an agent's context for a fresh task,
  compacts it, archives or brings it back; `agent_delete` deletes one for good (it asks first in the
  ask modes).
- **Agents that know the conversation.** `task { context: "summary" }` starts an agent with a summary of
  the lead's conversation ahead of its task; agents started together share one summary.
- **Steer now moves a long command to the background.** A shell command still running when you steer
  gets a second to finish, then goes on as a background job, so the session answers you at once.
- **Prices from reseller gateways.** An OpenAI-compatible gateway running new-api (many resellers do)
  lists no prices with its models; codado reads them from its pricing page, so spend is counted.
- **Clean up hundreds of agents in one call.** `agent_delete` and `agent_manage` take several agents
  or every finished one (`all: "finished"`), with one approval for the batch.
- **codado's own data is off limits to shell commands.** A command that reaches codado's database,
  sessions, settings or keys asks first in every mode, Auto included.
- **The model reaches for the one-call cleanup itself.** The agent tools say plainly that `all:
  "finished"` never touches the calling session and works out the tree on its own; a denied
  codado-data prompt tells the model what to use instead; the agent overview mentions the one-call
  cleanup once five or more agents have finished.

### Fixed

- **Long autonomous turns no longer lose the plot after compaction.** One step of huge reads or
  fetches is shortened to the room left in the context; the compaction summary stays under a length
  budget and is asked for again, shorter, when cut off; past the model's window compaction always
  runs. This was also how a 128k model could show 250k of context.

### Security

- Dependency updates for seven RustSec findings: SQLite 3.54.1 (`rusqlite` 0.41,
  RUSTSEC-2026-0459), `rustls-webpki` 0.103.17 and `webpki-root-certs` 1.0.12 (distrusted
  intermediates), `url` 2.5.9, `pulldown-cmark` 0.13.6, `rustix` 1.1.6, and `clipboard-win` 5.4.3
  in place of a yanked release.

### Repository

- A new README with screenshots of the app in the house mark, the MIT `LICENSE`, and the
  artwork in `docs/art` (mark, wordmarks, screenshots, social preview).
- `SECURITY.md`, `CONTRIBUTING.md`, `THIRD_PARTY_NOTICES.md` (from `scripts/third-party-notices.mjs`)
  and a Rust CI workflow (tests, doc tests, clippy on Linux and Windows).

## [0.2.0] - 2026-12-01

The first numbered release. Every build since the first commit on 2026-10-19 said 0.1.0 and was told
apart only by its commit.

### Added

- **Agents as child sessions.** `task` starts an agent that runs on its own while the session keeps
  answering; `agent_read`, `agent_send`, `agent_wait` and `agent_stop` reach it. Agents survive daemon
  restarts.
- **Connected agents.** A session and its agents work as one group: agents message their teammates,
  spawn agents of their own (up to `limits.max_agent_depth`, default 3) and share one running budget
  (`limits.max_subagents`) for the whole tree.
- **Forks and rewind.** Fork a session at any message, edit and resend, rewind, remove turns from the
  context, restore them or delete them for good. The model's answer can now be removed on its own.
- **Optimize prompt.** A short helper session that asks questions and proposes a better prompt.
- **Web search across engines at once** (Serper, DeepSeek, Brave, Tavily, Exa, SearXNG), with keys in
  Settings.
- **Watchguard**, a supervisor that keeps a session working toward an objective.
- **Providers**: presets for OpenAI-compatible services, editable providers, Mistral and Gemini
  reasoning round-trips.
- **Stop only this session**: with agents running, Stop asks whether they stop too.
- **Versioning**: one version for the workspace and the app (`scripts/version.mjs`), this changelog, and
  the daemon's commit in Settings › About.

### Changed

- **Deleting a session returns at once.** Its rows are purged in the background between other writes;
  deleting a long session no longer freezes every other session for seconds.
- **The session list holds still.** Rows sort by your last message and move only when you act; a
  session you scrolled up in comes back where you left it.
- Permission prompts show characters that draw as nothing.
- The desktop app upgrades an older daemon it finds running.

## [0.1.0] - 2026-10-19

The first build: the background daemon with its store, providers and tools, the WebSocket client,
the CLI and terminal UI, and the Electron desktop app.
