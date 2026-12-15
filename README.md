<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/art/hero-dark.png">
    <img src="docs/art/hero-light.png" alt="codado: agents that keep working, with any model you like. The desktop app with a session waiting for approval, its plan and background jobs, next to a web search answered by six engines." width="100%">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/kaikesouthier/codado/releases/latest"><img src="https://img.shields.io/github/v/release/kaikesouthier/codado?color=4F62CF&label=release" alt="Latest release"></a>
  <a href="https://github.com/kaikesouthier/codado/actions/workflows/ci.yml"><img src="https://github.com/kaikesouthier/codado/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-4F62CF" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux-5f5a51" alt="Windows and Linux">
  <img src="https://img.shields.io/badge/built%20with-Rust-5f5a51" alt="Built with Rust">
</p>

<p align="center">
  <a href="https://github.com/kaikesouthier/codado/releases/latest"><b>Download for Windows or Linux</b></a>
  &nbsp;·&nbsp; <a href="#build-from-source">Build from source</a>
  &nbsp;·&nbsp; <a href="#quick-start-from-the-terminal">Terminal quick start</a>
  &nbsp;·&nbsp; <a href="#how-codado-compares">How it compares</a>
</p>

**codado** is an open-source coding agent for people who pick their own models. Point it at
DeepSeek, GLM, OpenRouter, any OpenAI-compatible service or a model running on your own machine, and
it reads, edits, runs and searches in your project: in a desktop app, a terminal UI or a script.

Underneath is one small Rust **daemon** that owns every session. Close the window and the turn keeps
running. Open the app or the terminal again and it is all there, live.

## Why codado

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/art/icons/running.svg" width="28" alt=""><br>
      <b>Work that outlives the window.</b> Sessions, agents and background jobs live in the daemon,
      not in a window. Watch one session from the app and the terminal at once; <code>codado upgrade</code>
      moves running turns onto a new build without stopping them.
    </td>
    <td width="50%" valign="top">
      <img src="docs/art/icons/search.svg" width="28" alt=""><br>
      <b>Search that finds the page.</b> Every engine you have a key for, asked at once and merged into
      one ranked list: Serper, DeepSeek, Brave, Tavily, Exa and SearXNG, plus GitHub issues on request.
      <a href="#search-the-whole-web">How it works</a>
    </td>
  </tr>
  <tr>
    <td valign="top">
      <img src="docs/art/icons/fast.svg" width="28" alt=""><br>
      <b>Fast on long sessions.</b> A streamed token is painted 18 ms after the model sends it, and a
      10,000-message session opens in under half a second and scrolls at 60 fps.
      <a href="#numbers">The numbers</a>
    </td>
    <td valign="top">
      <img src="docs/art/icons/context.svg" width="28" alt=""><br>
      <b>Context that stays sharp.</b> Compaction keeps the plan, the decisions and the open questions;
      huge tool output gets a budget instead of flooding the window; a live meter shows what fills it,
      and requests stay inside the model's limit.
    </td>
  </tr>
  <tr>
    <td valign="top">
      <img src="docs/art/icons/agents.svg" width="28" alt=""><br>
      <b>Agents that work as a team.</b> Start agents with a fresh context or a summary of yours. They
      message each other and you, start agents of their own, share one budget and survive restarts.
    </td>
    <td valign="top">
      <img src="docs/art/icons/terminal.svg" width="28" alt=""><br>
      <b>Windows is not an afterthought.</b> Commands run as written in PowerShell, cmd or Git Bash, each
      in its own process group so Stop stops all of it, and edits keep the file's CRLF or LF. Linux too.
    </td>
  </tr>
  <tr>
    <td valign="top">
      <img src="docs/art/icons/spend.svg" width="28" alt=""><br>
      <b>Every cent in view.</b> Cost per request and per session, cache hits included, also on custom
      OpenAI-compatible gateways that publish their prices.
    </td>
    <td valign="top">
      <img src="docs/art/icons/control.svg" width="28" alt=""><br>
      <b>You decide what runs.</b> Four permission modes enforced by the daemon, edits as diffs to
      approve, protected files that always ask, and <b>Steer now</b> to cut in on a long command.
      Safety limits hold even in Auto: running code from the internet, installing software,
      persistence, weakening security and reaching your credentials ask or are refused.
    </td>
  </tr>
  <tr>
    <td valign="top">
      <img src="docs/art/icons/desktop.svg" width="28" alt=""><br>
      <b>Hands on your desktop, when you want them.</b> Turn on desktop control and a vision model
      can see and operate your apps: batches of clicks, keys and typing in one call, controls picked
      from the accessibility tree instead of guessed pixels, one screenshot at the end. It asks per
      app, never types into a password field, and stops the moment you touch the mouse.
    </td>
    <td valign="top">
      <img src="docs/art/icons/models.svg" width="28" alt=""><br>
      <b>Any model, any gateway.</b> DeepSeek, GLM and OpenRouter built in; OpenAI, Gemini, Groq,
      Mistral and more a preset away; Ollama or any local server; and gateways that describe their
      models in detail, with limits and prices read from their own lists.
    </td>
  </tr>
</table>

## Search the whole web

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/art/search-dark.png">
  <img src="docs/art/search-light.png" alt="One question, every engine you have a key for: the agent's query goes to Serper, DeepSeek, Brave Search, Tavily, Exa and SearXNG at once (GitHub on request), and the answers are merged into one ranked list. Measured: the right page in the top 5 for 10 of 10 specific and 6 of 6 long queries, against 7 of 20 and 2 of 12 for scraped Bing; DuckDuckGo scraping answered 0 of 62 requests." width="100%">
</picture>

An agent is only as good as what it reads. Many tools give the model one search backend, and fall back
to scraping a results page without one. Scraping does not hold up: on 23 real queries, Bing answered
our scripts with unrelated pages (a trailer dealer, a video game) for exact error messages, and
DuckDuckGo refused every request. codado asks real search APIs, all at the same time, and merges what
they find.

- **Every engine at once, or the right one.** By default a search goes to every engine with a key.
  The agent can also name one: `github` for issues and pull requests, `exa` for semantic search,
  `searxng` to keep the query on your own server.
- **Merged, not stacked.** A page several engines agree on rises (reciprocal rank fusion), off-topic
  answers sink, duplicates and translations take one slot, and no single site fills the list. Every
  result says which engines found it.
- **Never stuck on one engine.** The first good answer starts a short grace period for the rest; an
  engine that refuses or rate-limits rests and backs off instead of failing searches; long queries
  are shortened to fit each engine; answers are cached.
- **Free to start.** Keys go in **Settings › Web search**, each with a Test button, or in the
  environment. At the time of writing:

| Engine | What it is | Free allowance | Key |
|---|---|---|---|
| Serper | Google results | 2,500 searches once, no card | `SERPER_API_KEY` |
| DeepSeek | DeepSeek's search API | billed only when results come back | `DEEPSEEK_API_KEY` |
| Brave Search | its own index | a monthly credit | `BRAVE_API_KEY` |
| Tavily | search built for agents | 1,000 searches a month, no card | `TAVILY_API_KEY` |
| Exa | semantic search | $10 of credit a month, no card | `EXA_API_KEY` |
| SearXNG | a metasearch server you run | free | its address, in Settings |
| GitHub | issues and pull requests, when asked | 10 searches a minute, 30 with a token | `GITHUB_SEARCH_TOKEN`, optional |

With no key at all, codado falls back to scraping, drops what fails the on-topic check, and tells the
agent to ask you for a key.

What it opens up: research agents that each search a different angle at the same time and report
back, an error message checked against GitHub issues before anyone touches the code, and private
search that never leaves your own SearXNG.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/art/screenshots/search.png">
  <img src="docs/art/screenshots/search-light.png" alt="A session in the desktop app: the agent searched six engines for a tokio broadcast error, each result lists the engines that found it, and the answer cites the docs it read." width="100%">
</picture>

## Bring your own tools with MCP

codado is a [Model Context Protocol](https://modelcontextprotocol.io) client: any MCP server's tools
sit next to the built-in ones, as `mcp__<server>__<tool>`.

```toml
# config.toml
[mcp.servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
env = { GITHUB_PERSONAL_ACCESS_TOKEN = "${GITHUB_TOKEN}" }   # from the environment or codado's .env
read_only_tools = ["get_*", "list_*", "search_*"]

[mcp.servers.linear]
url = "https://mcp.linear.app/mcp"   # signs in with OAuth from Settings › MCP
```

- **Command or address.** stdio servers, Streamable HTTP and the older SSE; OAuth for remote servers.
  Or add them in **Settings › MCP**, where secret values go to the daemon's `.env` and are never shown
  again. `/mcp` lists them in the terminal.
- **One server for every session.** Started when first needed, restarted after a crash, stopped
  with the daemon; Stop cancels a running call on the server too.
- **A lean prompt.** With many tools, the model searches for the ones it needs instead of carrying
  every schema in every request.
- **Asks like any tool.** The ask modes ask per call, with "always" for one tool or the whole
  server; read-only mode runs only the tools you marked read-only.
- **A cloned repo cannot run anything.** A project's `.mcp.json` servers start only after you approve
  each one, having seen exactly what it runs; a changed entry asks again.

## One daemon, every client

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/art/daemon-dark.png">
  <img src="docs/art/daemon-light.png" alt="Close the window, the work goes on: the desktop app is closed while the terminal UI and a script stay attached to the codado daemon, which runs a refactor, an agent searching the web, a background test job and a session waiting for approval. codado upgrade hands every running turn to the new build." width="100%">
</picture>

- **The same session, live, everywhere.** The desktop app, the terminal UI and `codado run` attach to
  the daemon over a local, authenticated WebSocket. Type in one, watch it stream in the other.
- **Nothing dies with a window.** Turns, agents and background jobs keep going when every window is
  closed, and everything is saved to SQLite as it happens.
- **Upgrades without a restart.** `codado upgrade`, or **Restart daemon** in Settings, starts the new
  build and hands it every running turn; clients reconnect on their own. The desktop app finds new
  releases and, on your click, installs them the same way.
- **Scriptable.** `codado run --json` streams one event per line for CI and your own tools.

## How codado compares

codado sits with the open, bring-your-own-model agents. Here is where it differs from the ones you
are most likely weighing it against:

| | Outlives the window | Web search | Agents | Out of the box | Spend |
|---|---|---|---|---|---|
| **codado** | **A daemon: the app, the terminal and scripts on one live session; upgrades hand over running turns** | **Six engines at once, merged and ranked; GitHub on request** | **Message each other and the lead, nest, share one budget, survive restarts** | **Asks before writes and commands** | **Per request, with custom gateways' prices** |
| opencode | A shared background service (2.x) for the TUI, desktop and web | One provider per search (Exa, Tavily, …), no merging | Background sub-agents the parent can message | Allows everything except reading `.env` | Per session |
| Cline | A hub daemon in its SDK-based builds, rolling out | Built in, engine not documented | Nested sub-agents, in the CLI and desktop app only | Auto-approve per category | Per request |
| Kilo Code | Its server stops with the editor extension | Exa or Parallel, one per search | Sub-agents, an experimental shared board | Asks | Custom prices can be set |
| Goose | A local server behind the desktop app | One engine: Tavily, SearXNG or DuckDuckGo | Up to five in parallel, no nesting | Autonomous | Per session, opt-in |
| Crush | An experimental server mode | Scraped DuckDuckGo, inside its fetch agent | The lead can message a running sub-agent | Asks before every tool | Per session |
| Aider | No | None (`/web` fetches one page) | No | Edits apply, commands ask | Per message |
| Zed | No | For Zed Pro subscribers | Sub-agents | In-project edits are not prompted | Tokens only |

<sub>Checked against each project's documentation, source and changelog on 1 December 2026. These
projects move fast: if a row is out of date, please open an issue.</sub>

Want the agent inside your editor? Cline, Kilo Code and Zed live there. codado runs beside whatever
editor you use, and keeps going when you close it.

## Numbers

Measured on the desktop app with the release daemon, on a Windows 11 PC (Intel i9-14900K, 32 GB) on
2026-10-19, with a mock model streaming at a fixed rate so only codado is timed.

| | Result |
|---|---|
| A streamed token, from the model's bytes to the painted frame (p50 / p99) | 18 / 30 ms at 300 tokens/s |
| Long tasks while streaming 3,000 tokens/s | none |
| Open a 10,000-message session | 0.43 s |
| Scroll it | 60 fps |
| Switch sessions (p95) | 43 ms cold, 32 ms warm |
| App start to interactive, daemon running (p50) | 0.52 s |
| Five sessions of 2,000 messages open | 298 MB for the page |

## Gallery

<table>
  <tr>
    <td width="50%"><img src="docs/art/screenshots/home.png" alt="Starting a session: recent folders, suggestions and recent sessions"></td>
    <td width="50%"><img src="docs/art/screenshots/agents.png" alt="A session with two agents: one still searching, one done with its report"></td>
  </tr>
  <tr>
    <td align="center"><sub>Start in any project folder</sub></td>
    <td align="center"><sub>Agents report back into the session that started them</sub></td>
  </tr>
  <tr>
    <td colspan="2"><img src="docs/art/screenshots/light.png" alt="The same session in the light theme"></td>
  </tr>
  <tr>
    <td colspan="2" align="center"><sub>Ink (dark) by default, Paper (light) one click away</sub></td>
  </tr>
</table>

## Install

### Windows

1. Download `codado-<version>-win-x64.exe` from
   [Releases](https://github.com/kaikesouthier/codado/releases/latest), or build it yourself (below).
   It installs per user (default `%LOCALAPPDATA%\Programs\codado`) and needs no admin rights. It is
   not code-signed yet, so SmartScreen warns: choose "More info", then "Run anyway".
2. Open **codado**. The app starts the daemon by itself (the `codado.exe` bundled in the install
   folder) and leaves it running when you close the window.
3. In **Settings › Providers**, paste a key for DeepSeek, GLM or OpenRouter, or press **Add
   provider** for any other service or a local model server. Add a search key in **Settings › Web
   search**. Pick a project folder on Home and send a message.

The app tells you when a newer version is released (the status bar and **Settings › Daemon &
about › Updates**) and installs it when you click: sessions keep running. Uninstalling keeps your
sessions, settings and keys.

### Build from source

You need a stable Rust toolchain and Node.js 24.

```powershell
cargo build --release -p codado            # the CLI and daemon: target/release/codado(.exe)
cd apps/desktop
npm ci
npm run dev                                # the desktop app on a mock daemon, no key needed
npm run dev:live                           # on the real daemon
npm run dist                               # the installer in release/ (Windows), or an AppImage and a .deb (Linux)
```

### Linux

[Releases](https://github.com/kaikesouthier/codado/releases/latest) carry an AppImage
(`codado-<version>-linux-x86_64.AppImage`: make it executable and run it) and a `.deb`
(`sudo apt install ./codado-<version>-linux-amd64.deb`), built for x86-64 on Ubuntu 22.04. Every
test passes on Ubuntu 24.04, including the packaged app; there the AppImage needs `libfuse2t64`,
like most AppImages. The AppImage updates itself in place on your click; for the `.deb` the app
downloads and checks the new package and shows the `apt` command. The commands above build it on
Linux too (XDG paths, owner-only files, tray). Reports are welcome.

`SHA256SUMS.txt` on each release lists every file: `sha256sum -c --ignore-missing SHA256SUMS.txt`
checks a download.

## Quick start from the terminal

The installer ships the CLI without putting it on `PATH`: add
`%LOCALAPPDATA%\Programs\codado\resources\bin`, or use the one you built.

```powershell
codado                              # terminal UI in the current folder (starts the daemon if needed)
codado --new "fix the failing test" # new session with a first message
codado run "explain src/main.rs"    # headless: the answer on stdout, tool lines on stderr
codado run --json --auto "..."      # one JSON event per line; allow the tool calls of this run (not those asked every time)
codado sessions                     # list sessions
codado providers add groq           # add a provider preset: asks for the key, tests it, saves it
codado providers add ollama         # a local server: no key
codado upgrade                      # replace the running daemon with this binary
codado update --check               # is a newer codado released? (the desktop app installs it)
codado stop                         # stop the daemon (running turns finish first; --now cancels them)
codado version                      # version and the commit it was built from
```

## Providers

codado speaks the OpenAI Chat Completions streaming API to every provider, with a profile per
service for what differs: the output-limit field, where reasoning arrives and whether it must be
sent back, tool-call id rules, which listed models can chat. DeepSeek, GLM and OpenRouter are built
in; the rest are a preset away.

| Preset | Service | Key |
|---|---|---|
| `openai`, `gemini`, `xai`, `mistral` | OpenAI, Google Gemini, xAI (Grok), Mistral | required |
| `groq`, `cerebras`, `together`, `fireworks`, `deepinfra`, `siliconflow`, `nvidia` | hosted open models | required |
| `moonshot`, `qwen` | Moonshot (Kimi), Alibaba Qwen | required |
| `ollama`, `lmstudio`, `vllm`, `llamacpp` | servers on this computer or your network | none |

Add one in **Settings › Providers › Add provider** or with `codado providers add <preset>`;
anything else that serves `/chat/completions` works by its address (`--url`). By hand, the same
entry in `config.toml` is:

```toml
[providers.groq]
profile = "openai_compat"
preset = "groq"             # optional: the service's quirks; omit for a plain endpoint
base_url = "https://api.groq.com/openai/v1"
api_key_env = "GROQ_API_KEY"
```

Good to know:

- **Ollama** cuts prompts at its default context length: set `OLLAMA_CONTEXT_LENGTH` to 32768 or
  more. vLLM needs `--enable-auto-tool-choice` and a `--tool-call-parser` for tools.
- **OpenAI** models that call tools only through the Responses API are not supported yet.
- **Anthropic** has no preset (its OpenAI-compatible layer lacks prompt caching and thinking): use
  Claude models through OpenRouter.

## Where things live

| What | Windows | Linux |
|---|---|---|
| `config.toml` (providers, default model, permissions, limits) | `%APPDATA%\codado\` | `~/.config/codado/` |
| Provider and search keys (`.env`, written by Settings or by hand) | `%APPDATA%\codado\.env` | `~/.config/codado/.env` |
| Sessions database, attachments, saved output, logs | `%LOCALAPPDATA%\codado\` | `~/.local/share/codado/` |
| Desktop app window state and settings | `%APPDATA%\codado-desktop\` | `~/.config/codado-desktop/` |

`CODADO_HOME=<dir>` moves everything under one folder. Without a `config.toml` the defaults apply:
providers `deepseek`, `glm` and `openrouter`, model `deepseek/deepseek-flash`, permission mode
`ask_writes` (reads run, writes and shell commands ask).

Edits to `config.toml` by hand apply while the daemon runs (`[webfetch]` at the next start). Keys
codado does not know, a file that does not parse, and safety settings made less strict outside
Settings (programs and addresses codado runs or sends to included) show in Settings until you
dismiss them. On Windows, start codado from
an ordinary terminal: a packaged app's terminal (MSIX) gets its own copy of AppData, so codado
started there uses another `config.toml` and other sessions (`codado` warns when that happens).

## Under the hood

| Crate | What it is |
|---|---|
| `codado-core` | shared types: sessions, messages and parts, the protocol, the config schema |
| `codado-provider` | the streaming client: SSE parsing, provider profiles, retries, model catalog, prices |
| `codado-tools` | the 27 tools, path safety, output caps, background jobs, web search, desktop control, the browser |
| `codado-store` | SQLite on a single writer thread, content-addressed blobs, full-text search |
| `codado-daemon` | the session actors, agent loop, permissions, compaction, agents, WebSocket server |
| `codado-client` | the WebSocket client the CLI and TUI use |
| `codado-tui`, `codado-view` | the terminal UI and its transcript renderer |
| `codado` | the `codado` binary: TUI, headless runs, daemon control |

`apps/desktop` is the Electron app: the main process holds the daemon connection, the sandboxed
page renders it. The 27 tools: files (`read`, `write`, `edit`, `file_outline`, `find_symbol`,
`grep`, `glob`, `list`), execution (`shell`, `job_output`, `job_kill`, `git`), the web
(`web_search`, `webfetch`), planning (`todo`, `ask_user`), agents (`task`, `agent_read`,
`agent_send`, `agent_wait`, `agent_stop`, `agent_manage`, `agent_delete`, `agent_merge`,
`agent_board`; agents can work in their own git worktrees) and, when you turn it
on, desktop control (`desktop`: screenshots, mouse and keyboard on your own apps) and a web
browser (`browser`: sign-ins, forms and captchas in a real Chromium, shown live in a pane of the
desktop app or popped out as its own window; the console, requests and JavaScript of the web app
you are building). More in
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [AGENTS.md](AGENTS.md).

## Security model

- **Local and authenticated.** The daemon listens on 127.0.0.1 with a random token created at every
  start, readable only by your user, plus Host and Origin checks.
- **The daemon decides.** Every path is resolved the way the tool will use it; writes outside the
  workspace, protected files (`.git` hooks, `.env`, `~/.ssh`, codado's own data) and secret-named
  files ask; `webfetch` asks per host and refuses loopback, private and metadata addresses.
- **Edits can be undone.** Before `write` or `edit` changes a file, its content is kept: **Rewind
  files to here** puts the files back as they were before any of your messages, with a preview and a
  diff, and never overwrites a file you changed since without asking. Commands' changes are not
  covered, and the preview says which commands ran.
- **Keys stay with the daemon.** They are never shown back, never logged, stripped from every
  child process, and never sent to a provider's new address when it moves. MCP servers' secrets
  too, and a project's `.mcp.json` server never runs before you approve it.
- **The desktop page is sandboxed.** It never sees the token, has no network, and renders no raw
  HTML.

Found a vulnerability? See [SECURITY.md](SECURITY.md).

## Contributing

Issues and pull requests are welcome: [CONTRIBUTING.md](CONTRIBUTING.md) has the build steps and
what to check before sending a change. Changes are listed in [CHANGELOG.md](CHANGELOG.md).

## License

[MIT](LICENSE) © 2026 Kaike Southier. The third-party components codado ships with are listed in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
