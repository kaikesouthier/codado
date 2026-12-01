# Changelog

Notable changes to codado. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and versions follow [Semantic Versioning](https://semver.org/) (see [docs/VERSIONING.md](docs/VERSIONING.md)).

## [Unreleased]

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
