# codado guide

The reference behind the [README](../README.md): installing, the command line, providers, search
keys, MCP servers, and where codado keeps things.

- [Install](#install)
- [The command line](#the-command-line)
- [Providers](#providers)
- [Search engines](#search-engines)
- [MCP servers](#mcp-servers)
- [Where things live](#where-things-live)
- [Under the hood](#under-the-hood)

## Install

### Windows

1. Download `codado-<version>-win-x64.exe` from
   [Releases](https://github.com/kaikesouthier/codado/releases/latest), or build it yourself (below).
   It installs per user (default `%LOCALAPPDATA%\Programs\codado-desktop`) and needs no admin rights. It is
   not code-signed yet, so SmartScreen warns: choose "More info", then "Run anyway".
2. Open **codado**. The app starts the daemon by itself (the `codado.exe` bundled in the install
   folder). When you close the window, the app stays in the tray to notify you (Settings ›
   Notifications), and the daemon keeps your sessions running either way.
3. In **Settings › Providers**, paste a key for DeepSeek, GLM or OpenRouter, or press **Add
   provider** for any other service or a local model server. Web search works without a key;
   more engines are in **Settings › Web search**. Pick a project folder on Home and send a message.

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

## The command line

The installer ships the CLI without putting it on `PATH`: add
`%LOCALAPPDATA%\Programs\codado-desktop\resources\bin`, or use the one you built.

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

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="art/screenshots/models.png">
  <img src="art/screenshots/models-light.png" alt="The model picker under the message box: your models first, the providers on the left, context and prices for each model." width="100%">
</picture>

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

- **Limits of your plan.** codado notices when a provider takes no more requests and lets agents wait their
  turn; you come first. If you know the limits, set them (Edit provider, or `codado providers edit <id>
  --max-concurrent 4 --requests-per-minute 60`; 0 removes one) and nothing is refused at all.
- **Ollama** cuts prompts at its default context length: set `OLLAMA_CONTEXT_LENGTH` to 32768 or
  more. vLLM needs `--enable-auto-tool-choice` and a `--tool-call-parser` for tools.
- **OpenAI** models that call tools only through the Responses API are not supported yet.
- **Anthropic** has no preset (its OpenAI-compatible layer lacks prompt caching and thinking): use
  Claude models through OpenRouter.

## Search engines

Keys go in **Settings › Web search**, each with a Test button, or in the environment. At the time of
writing:

| Engine | What it is | Free allowance | Key |
|---|---|---|---|
| Serper | Google results | 2,500 searches once, no card | `SERPER_API_KEY` |
| DeepSeek | DeepSeek's search API | billed only when results come back | `DEEPSEEK_API_KEY` |
| Brave Search | its own index | a monthly credit | `BRAVE_API_KEY` |
| Tavily | search built for agents | 1,000 searches a month, no card | `TAVILY_API_KEY` |
| Exa | semantic search | $10 of credit a month, no card | `EXA_API_KEY` |
| LangSearch | search made for agents | free, a daily allowance | `LANGSEARCH_API_KEY` |
| SearXNG | a metasearch server you run | free | its address, in Settings |
| GitHub | issues and pull requests, when asked | 10 searches a minute, 30 with a token | `GITHUB_SEARCH_TOKEN`, optional |
| Codado Search | codado's own public server | free | none |

**Codado Search** needs no setup. It is used when no key is set, or when your own engines fail or find
nothing useful. Your search then goes through codado's server (`search.proxycore.io`, behind Cloudflare),
which passes it to Bing, GitHub, Stack Overflow and others, and keeps no record of it. Turn it off in
Settings if you do not want that; searches your own engines answer never reach it. Only if it fails too
does codado read Bing's page, dropping what is not about your question. How results are merged: [SEARCH_PLAN.md](SEARCH_PLAN.md).

## MCP servers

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

## Where things live

| What | Windows | Linux |
|---|---|---|
| `config.toml` (providers, default model, permissions, limits) | `%APPDATA%\codado\` | `~/.config/codado/` |
| Provider and search keys (`.env`, written by Settings or by hand) | `%APPDATA%\codado\.env` | `~/.config/codado/.env` |
| Sessions database, attachments, saved output, logs, what codado remembers (`memory/`) | `%LOCALAPPDATA%\codado\` | `~/.local/share/codado/` |
| Desktop app window state and settings, and its log of window crashes and freezes (`logs/window.log`) | `%APPDATA%\codado-desktop\` | `~/.config/codado-desktop/` |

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
| `codado-tools` | the 29 tools, path safety, output caps, background jobs, web search, desktop control, the browser, the user's terminals, the canvas, memory |
| `codado-store` | SQLite on a single writer thread, content-addressed blobs, full-text search |
| `codado-daemon` | the session actors, agent loop, permissions, compaction, agents, WebSocket server |
| `codado-client` | the WebSocket client the CLI and TUI use |
| `codado-tui`, `codado-view` | the terminal UI and its transcript renderer |
| `codado` | the `codado` binary: TUI, headless runs, daemon control |

`apps/desktop` is the Electron app: the main process holds the daemon connection, the sandboxed
page renders it. The 29 tools: files (`read`, `write`, `edit`, `file_outline`,
`grep`, `glob`, `list`), execution (`shell`, `job_output`, `job_kill`, `git`), the web
(`web_search`, `webfetch`), planning (`todo`, `ask_user`), notes
for later sessions (`memory`), agents (`task`, `agent_read`,
`agent_send`, `agent_wait`, `agent_stop`, `agent_manage`, `agent_delete`, `agent_merge`,
`agent_board`; agents can work in their own git worktrees), your own terminals (`terminal`),
designs (`canvas`: what a page or poster looks like and what is wrong with it) and, when you turn it
on, desktop control (`desktop`: screenshots, mouse and keyboard on your own apps) and a web
browser (`browser`: sign-ins, forms and captchas in a real Chromium, shown live in a pane of the
desktop app or popped out as its own window; the console, requests and JavaScript of the web app
you are building). More in
[docs/ARCHITECTURE.md](ARCHITECTURE.md) and [AGENTS.md](../AGENTS.md).
