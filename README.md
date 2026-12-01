<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/art/wordmark-dark.svg">
    <img src="docs/art/wordmark-light.svg" alt="codado" width="380">
  </picture>
</p>

<p align="center"><b>Coding agents on your own machine, with any model you like.</b></p>

<p align="center">
  <a href="https://github.com/kaikesouthier/codado/actions/workflows/ci.yml"><img src="https://github.com/kaikesouthier/codado/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-4F62CF" alt="MIT license"></a>
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/version-0.4.1-4F62CF" alt="Version 0.4.1"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux-5f5a51" alt="Windows and Linux">
</p>

<p align="center">
  <img src="docs/art/screenshots/hero.png" alt="The codado desktop app: a session asking to approve an edit, with its diff, plan, context meter and background jobs" width="960">
</p>

codado is a coding agent that runs where your code is. One background **daemon** owns every
session, model stream, tool call and background job; the **desktop app**, the **terminal UI** and
the **CLI** attach to it over a local WebSocket. Close a window and the work goes on; open another
and it is all still there, live.

## Highlights

- **One daemon, every client.** Many sessions run side by side and survive closed windows and
  daemon upgrades (`codado upgrade` swaps the binary under running turns). The desktop app and the
  terminal show the same session live.
- **Agents that work together.** A session starts agents with a fresh context or with a summary of
  the conversation; agents message each other, start agents of their own and share one budget. The
  lead clears, compacts, archives or deletes them, a hundred at a time if need be.
- **You decide what runs.** Permission modes (`read_only`, `ask_writes`, `accept_edits`, `auto`)
  are enforced by the daemon, not by what the model reads. Edits arrive as diffs to approve,
  protected files always ask, and **Steer now** moves a long command to the background so the agent
  answers you at once.
- **Long sessions stay sharp.** Structured compaction that keeps plans and decisions, a per-step
  budget for huge tool output, a live context meter, and prompt-cache aware requests. Fork any
  message, rewind, or take a single answer out of the context.
- **Any model.** DeepSeek, GLM and OpenRouter built in; OpenAI, Gemini, xAI, Mistral, Groq,
  Moonshot, Qwen and more in two clicks; local Ollama, LM Studio, vLLM or llama.cpp; any
  OpenAI-compatible server. Spend is tracked per request, including on reseller gateways.
- **23 built-in tools.** Files (`read`, `write`, `edit`, `file_outline`, `find_symbol`, `grep`,
  `glob`, `list`), execution (`shell`, `job_output`, `job_kill`, `git`), the web (`web_search`
  across Serper, DeepSeek, Brave, Tavily, Exa and SearXNG at once, `webfetch`), planning (`todo`,
  `ask_user`) and agents (`task`, `agent_read`, `agent_send`, `agent_wait`, `agent_stop`,
  `agent_manage`, `agent_delete`).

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
   [Releases](https://github.com/kaikesouthier/codado/releases), or build it yourself (below). It
   installs per user (default `%LOCALAPPDATA%\Programs\codado`) and needs no admin rights. It is
   not code-signed yet, so SmartScreen warns: choose "More info", then "Run anyway".
2. Open **codado**. The app starts the daemon by itself (the `codado.exe` bundled in the install
   folder) and leaves it running when you close the window.
3. In **Settings › Providers**, paste a key for DeepSeek, GLM or OpenRouter, or press **Add
   provider** for any other service or a local model server. Pick a project folder on Home and send
   a message.

Uninstalling keeps your sessions, settings and keys.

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

The same commands build it on Linux (XDG paths, owner-only files, tray). Every test passes on
Ubuntu 24.04, including the packaged app, but releases ship only the Windows installer for now, so
build the AppImage or `.deb` yourself. On Ubuntu 24.04 the AppImage needs `libfuse2t64`, like most
AppImages. Reports are welcome.

## Quick start from the terminal

The installer ships the CLI without putting it on `PATH`: add
`%LOCALAPPDATA%\Programs\codado\resources\bin`, or use the one you built.

```powershell
codado                              # terminal UI in the current folder (starts the daemon if needed)
codado --new "fix the failing test" # new session with a first message
codado run "explain src/main.rs"    # headless: the answer on stdout, tool lines on stderr
codado run --json --auto "..."      # one JSON event per line; allow every tool call for this run
codado sessions                     # list sessions
codado providers add groq           # add a provider preset: asks for the key, tests it, saves it
codado providers add ollama         # a local server: no key
codado upgrade                      # replace the running daemon with this binary
codado stop                         # stop the daemon (running turns finish first; --now cancels them)
codado version                      # version and the commit it was built from
```

## Providers

codado speaks the OpenAI Chat Completions streaming API to every provider, with a profile per
service for what differs: the output-limit field, where reasoning arrives and whether it must be
sent back, tool-call id rules, which listed models can chat.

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
| Provider keys (`.env`, written by Settings or by hand) | `%APPDATA%\codado\.env` | `~/.config/codado/.env` |
| Sessions database, attachments, saved output, logs | `%LOCALAPPDATA%\codado\` | `~/.local/share/codado/` |
| Desktop app window state and settings | `%APPDATA%\codado-desktop\` | `~/.config/codado-desktop/` |

`CODADO_HOME=<dir>` moves everything under one folder. Without a `config.toml` the defaults apply:
providers `deepseek`, `glm` and `openrouter`, model `deepseek/deepseek-flash`, permission mode
`ask_writes` (reads run, writes and shell commands ask).

## How it works

```mermaid
flowchart LR
  subgraph clients [Clients]
    desktop["Desktop app<br/>Electron + React"]
    tui["Terminal UI"]
    cli["CLI · codado run"]
  end
  subgraph daemon [codado daemon]
    sessions["Sessions and agents<br/>one actor each"]
    perms["Permissions"]
    tools["23 tools"]
  end
  desktop -- "WebSocket + token" --> sessions
  tui --> sessions
  cli --> sessions
  sessions --> perms --> tools
  sessions --> providers["LLM providers<br/>streaming"]
  sessions --> store[("SQLite + blobs")]
```

| Crate | What it is |
|---|---|
| `codado-core` | shared types: sessions, messages and parts, the protocol, the config schema |
| `codado-provider` | the streaming client: SSE parsing, provider profiles, retries, model catalog, prices |
| `codado-tools` | the 23 tools, path safety, output caps, background jobs |
| `codado-store` | SQLite on a single writer thread, content-addressed blobs, full-text search |
| `codado-daemon` | the session actors, agent loop, permissions, compaction, agents, WebSocket server |
| `codado-client` | the WebSocket client the CLI and TUI use |
| `codado-tui`, `codado-view` | the terminal UI and its transcript renderer |
| `codado` | the `codado` binary: TUI, headless runs, daemon control |

`apps/desktop` is the Electron app: the main process holds the daemon connection, the sandboxed
page renders it. More in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
[AGENTS.md](AGENTS.md).

## Security model

- **Local and authenticated.** The daemon listens on 127.0.0.1 with a random token created at every
  start, readable only by your user, plus Host and Origin checks.
- **The daemon decides.** Every path is resolved the way the tool will use it; writes outside the
  workspace, protected files (`.git` hooks, `.env`, `~/.ssh`, codado's own data) and secret-named
  files ask; `webfetch` asks per host and refuses loopback, private and metadata addresses.
- **Keys stay with the daemon.** They are never shown back, never logged, stripped from every
  child process, and never sent to a provider's new address when it moves.
- **The desktop page is sandboxed.** It never sees the token, has no network, and renders no raw
  HTML.

Found a vulnerability? See [SECURITY.md](SECURITY.md).

## Contributing

Issues and pull requests are welcome: [CONTRIBUTING.md](CONTRIBUTING.md) has the build steps and
what to check before sending a change. Changes are listed in [CHANGELOG.md](CHANGELOG.md).

## License

[MIT](LICENSE) © 2026 Kaike Southier. The third-party components codado ships with are listed in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
