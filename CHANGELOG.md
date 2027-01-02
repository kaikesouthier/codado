# Changelog

Notable changes to codado. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and versions follow [Semantic Versioning](https://semver.org/) (see [docs/VERSIONING.md](docs/VERSIONING.md)).

## [Unreleased]

## [0.10.0] - 2027-01-02

### Added

- **Shared SSH connections.** When agents use `ssh` or `scp`, codado now keeps one connection per server open and
  all agents share it, instead of signing in again for every command. Commands start much faster, and many agents
  on one server no longer look like an attack to it. It works by itself in PowerShell, Command Prompt, Git Bash and on
  Linux, with your keys and `~/.ssh/config`, with PuTTY's `plink` and `pscp` (saved sessions and known host keys
  included), with passwords (never saved) and through one jump host. If a server refuses a sign-in three times,
  codado stops trying it for a minute so your address does not get blocked. First visits to a server and anything
  unusual use the normal program as before. To switch it off: `share = false` under `[ssh]` in config.toml.
- **Open what the agent made, from the chat.** Under an answer there is now a card for each page or drawing the
  agent made (with a small picture), for the browser and for the terminal: one click opens it beside the chat. The
  file's name in the answer opens it too, and while the agent is at work in a closed browser or canvas there is a
  link to watch. Pages an agent wrote without looking at them show in the canvas as well.
- **Agents can save browser screenshots** into the project, for a report or a README. Before, they could only look
  at them, and some went to great lengths to get a picture out.
- **Quick replies while codado works.** Write during a turn and codado answers in a few words right away, while the
  work goes on. The reply shows under your message, and the work knows what you were told. Each one costs one small
  extra request. To switch it off: Settings › Session defaults › Quick reply.
- **Choose which models agents may use.** Beside the chat's own model you can now pick a list for its agents, from
  any provider. The chat chooses one for each job, and an agent whose job would not fit well in its model gets a
  larger one from the list. If a provider does not say how much a model holds, codado shows that it assumes a size,
  and you can correct it. Without a list everything works as before.
- **Agent types.** A chat can hand work to a builder, fixer, designer, writer, researcher, analyst, tester, reviewer,
  fact-checker or editor, each with its own way of working and a fixed kind of report. Make your own in Settings ›
  Agent types or as files. Types that come with a project are only used once you approve them. See
  [docs/AGENT_TYPES.md](docs/AGENT_TYPES.md).
- **MCP prompts and resources.** Type `/` for the prompts of your MCP servers: a small form asks for what they need,
  and you can edit the text before you send it. Type `@` to attach something from a server; it is read when you
  send. In the terminal UI: `/server:prompt`. A project's server that asks is told the
  project's folder; your own servers are told where they are used only with `roots = true` under the server.
- **Limits of your provider's plan.** Under Edit provider you can set how many requests go out at once and per
  minute. Left empty, codado finds out by itself.

### Changed

- **Agents start with about 40% less tool documentation** in their context, so requests are smaller and more room is
  left for the work. The browser and desktop tools explain their details when an agent asks for them.
- **Many agents on a busy provider take turns** instead of being refused again and again, and your own messages go
  before those of agents. A chat or agent that waits for the provider says so.
- Builds and tests started by many agents wait for free memory instead of slowing the computer down.
- `grep` can find where a name is defined and used (`symbol: true`). This replaces the `find_symbol` tool; older
  sessions keep working.
- An agent that reads, searches or lists files through the shell is reminded now and then of the better tool.
- **Long chats with many screenshots are lighter and cost less.** Old pictures leave the requests in groups instead of
  one by one, so the provider's cache keeps working, and older ones are sent smaller. If a provider refuses the
  pictures, codado goes on with the latest ones instead of none. Your originals stay as they are.
- A chat can merge, keep or discard the work of all its finished agents in one step. You are asked once, with the
  branches listed, and a conflict in one does not stop the others.

### Fixed

- Merging the work of several agents into the same folder at once no longer fails: the merges go one by one.
  Stopping a turn or codado during a merge no longer leaves your files half merged, and work you merged yourself is
  recognised and cleaned up.
- An agent model that does not exist is refused with the models that do, so agents no longer guess names.
- In the terminal UI, a message that was already delivered no longer stays listed as "queued" until the turn ends.
- The browser's `login` action now says at once everything it needs.

## [0.9.0] - 2027-01-02

### Added

- **A real terminal.** Ctrl+` opens your own shells under the chat: PowerShell, Command Prompt or Git Bash, in
  tabs, in the session's folder. They keep running when you close the window. Commands an agent gives you have a
  Run button that runs them there, and the agent can read what came out when you ask about it.
- **The canvas: agents see what they design.** For pages, posters, logos and screens an agent now looks at its
  work in a hidden browser while it makes it, at desktop and phone size, while scrolling and clicking, and is told
  what is wrong: text that is cut off, covered or too faint, pictures that did not load, a page too wide for a
  phone. A design guide helps it choose a direction first. You see the page live beside the chat (Ctrl+Shift+D),
  with every version, and can point at something to talk about it.
- **Memory.** codado now writes down what was decided and why, how you like things done and what went wrong
  before, and knows it in the next session. Notes are kept per project or about you, saved on your computer.
  Settings › Memory shows them all: read, correct, delete or add one, or turn memory off.

### Changed

- **32 agents at once.** A session now runs up to 32 agents instead of 4, and more than that wait in line and
  start by themselves as others finish, instead of being refused. Agents a provider turned away together no
  longer all try again at the same moment, and one a provider has no room for yet waits for it. To choose another
  number, set `max_subagents` under `[limits]` in config.toml.

### Fixed

- **Your project's rules survive a compaction.** When a long chat is summarized, the rules and context files the
  agent had read come back with it, freshly read from disk, whatever they are called and whichever folder they
  are in. Before, only AGENTS.md (or CLAUDE.md) stayed and the rest was forgotten.
- **Searching large folders on Windows is much faster**, above all the first time. A search that would take
  minutes stops after about 45 seconds and says it is incomplete, instead of hanging.
- **Many heavy commands at once no longer fill the memory.** The memory guard now also looks at all running
  commands together, not only at each one.

### Security

- Updated the libraries that read web pages and talk to the Linux desktop, which had known vulnerabilities.

## [0.8.3] - 2026-12-27

### Added

- **A runaway command no longer takes the computer down.** If a command codado started uses at least half
  the RAM and almost nothing is left, codado stops that command and tells the agent why. Before, the
  computer ran out of memory and codado crashed with it. Heavy builds that fit run as before. To turn it
  off, set `memory_guard = false` under `[limits]` in config.toml.
- **The window keeps a log of its crashes and freezes**, with how much memory was left: `logs/window.log` in
  the app's folder. It has no chats and no keys in it.
- **The browser can open insecure sites.** Settings › Browser › Allow insecure sites opens plain http sites and
  sites with a self-signed or expired certificate, such as your own server or panel. It is off by default, and
  codado now says when a site was refused for this and where to allow it.

### Fixed

- **"has not been read in this session" no longer blocks good edits.** codado forgot which files a chat had
  read each time it restarted or updated, and did not count a file the model had seen through a command. It
  now remembers across restarts, and an edit whose text matches the file exactly once just goes through.
- **Changing a browser setting on a slow computer no longer fails the next browser call** with "started and
  closed at once". codado now waits until the old browser has really ended.

### Security

- **The library the app talks to codado's service with (ws) is updated**, for several ways a harmful server
  could make it run out of memory or crash (GHSA-37g9-w4hg-h9qr and others).

## [0.8.2] - 2026-12-27

There is no 0.8.1: a security fix came in before it was released.

### Added

- **Write while codado works, and it reads your message right away.** Enter now adds your message to the
  running turn: codado sees it at its next step and carries on, without stopping a running command. Ctrl+Enter
  still delivers it at once, by moving a long command to the background. If you want Enter to wait until the
  turn ends, as before: Settings › Keyboard.
- **A background command that finishes wakes codado.** Before, codado only heard about it when you wrote
  again. After you press Stop it stays quiet.

### Changed

- **A time limit no longer kills a command.** Models guess limits badly: too short, and a good build was
  killed; too long, and codado sat waiting. Now a command that runs over its limit goes on in the background.
- **Waiting for a background command works better.** codado can wait up to 30 minutes for one (it was 10), stops
  waiting as soon as you write, and no longer asks "is it done yet?" over and over.

### Security

- **Linux: a library codado uses to operate apps (zbus) is updated.** A malformed message could cut the old one
  off from the desktop's message bus (RUSTSEC-2026-0724).

## [0.8.0] - 2026-12-26

### Added

- **Web search works without any key.** Codado Search is a free search server run for codado. It answers
  when you have no search key, and steps in when your own engines are out of credit, fail or find nothing
  useful. It keeps no record of searches. You can turn it off in Settings › Web search. In the modes that
  ask, codado asks once before the first search that may use it.
- **LangSearch, a free search engine made for AI agents.** Its key is free: Settings › Web search, "Get a
  key".

### Fixed

- **A web search answer cut off by a dropped connection is asked for again.** It used to fail with
  "the DeepSeek answer is not JSON". If it keeps breaking, the error now says so.

## [0.7.1] - 2026-12-26

### Fixed

- **Updating from inside the app works.** In every version up to 0.7.0, "Install and restart" failed with
  "Redirect was cancelled". Those versions cannot repair themselves: download this one once from the
  releases page and run it over the old one. Your chats and settings stay.

## [0.7.0] - 2026-12-26

### Known problem

- **"Install and restart" under Updates fails** with "Redirect was cancelled", in this version and every
  one before it. Download 0.7.1 or later once from the
  [releases page](https://github.com/kaikesouthier/codado/releases/latest) and run it over this one; your
  chats and settings stay. Updating from inside the app works from 0.7.1 on.

### Added

- **The agent knows the time and how full its context is.** Each message you send carries the time, how
  long you were away, how full the context is, and what changed meanwhile: the permission mode, the git
  branch, the project's instructions, or that you stopped the last answer. During long work it is told
  again. It also knows that compaction is automatic, so it no longer cuts its thinking short to save room.
- **Work goes on through outages.** When a provider that worked stops answering (network down, server
  errors, rate limits), the session waits and asks again by itself, for up to 12 hours
  (`[limits] outage_wait_secs`; 0 ends it at once). A message from you makes it try right away. Wrong
  keys, empty balances and refused requests still stop at once.
- **Cut-off and empty answers continue by themselves**, up to three times in a row.
- **The agent hears when it goes in circles**: the third identical call with the same result says so.
  Nothing is blocked.
- **codado stays in the tray when you close the window**, so it can still notify you, and **the computer
  stays awake while a session runs** (not on battery). Both have a switch in Settings › Notifications.
- **"Since you left" says what each chat did**: its last answer and the files it changed.
- **The first start helps you connect a model**: add a key, or use Ollama, LM Studio or another service. An
  answer that failed because a key is missing has an "Add a key" button.
- **Report a problem** in Settings › Daemon & about opens the bug form on GitHub, filled in. Text that
  looks like a key, an email address or your name is taken out, and you see the result before it opens.

### Changed

- **`git` status and diff work in Auto** without adding the folder to `[git] trusted_dirs`. Never in the
  home folder or above it. The other modes are as before.
- **Slow commands are no longer killed after two minutes.** They move to a background job and keep running,
  unless the model set a time limit itself.
- **A failed edit shows the file's real lines** at the place that looks most like the text it wanted.
- **Compaction reads more of the conversation** on models with a large window, drops old tool output before
  anything said, tries once more when the provider fails, and keeps the whole previous summary if it
  has to do without the model.
- **Finished notifications say what the session answered**, how many files it changed and its cost.
- The agent is told which background jobs a restart, or switching to read-only, stopped.
- `codado run` says when a command it started is still running in the background (`running_jobs` with
  `--json`).
- An agent's worktree is not merged or discarded while its background jobs still run there.

### Fixed

- **A key you replace in codado stays replaced.** When the system also had a variable of that name
  (such as `DEEPSEEK_API_KEY`), the old key came back the next time codado's service started. The key
  saved in codado now always wins.

## [0.6.3] - 2026-12-23

### Changed

- **A new model picker, built for many providers.** Search looks across every provider at once. A
  list on the left holds "Your models" (favourites and recently used), then each provider with its
  model count, with those that need attention (rate limited, no key, key rejected, unreachable) in a
  group of their own. Rows have room to breathe, with context and prices in line. On a new chat it
  opens below the message box and no longer covers it. ← and → move between providers.
- **Providers settings: one line each.** Providers are grouped into Needs attention, Ready and Not set
  up, and a line opens on click. Local servers that need no key show their real state instead of "Not
  configured".
- **A calmer session screen.** The model, its effort and the permission mode are in the message box
  only, and the session's cost in the header only. The status bar counts working providers and names
  only those with a problem.
- **A simpler new chat screen**: smaller project cards, one row of suggestions, the last three chats.
- **Agents are one line in the sidebar** under their chat, and open on click.
- **Requests from other chats are one line** above the message box, and open on click. The approval
  keys act only once the request is open.

### Fixed

- **The chat keeps following after you click Allow.** Clicking a button in an approval card made the
  view stop at that point instead of following the rest of the answer.

## [0.6.2] - 2026-12-23

### Changed

- **Safety limits note in Auto instead of refusing.** In `Auto`, a call a safety limit would ask
  about (`Ask`, the default for most categories) now runs and is noted: the tool card and the
  model's output say so, and the session is no longer stopped or left without the step, so
  ordinary work such as `chmod` on a test folder, `scp` to a new host or writing `~/.ssh/config`
  does not stall an unattended run. `Refuse` still stops the call in every mode, codado's own
  guards (its settings, data and keys) still refuse in `Auto`, and "Wait for me in Auto"
  (`[safety] auto_waits`) still asks and waits. In the ask modes nothing changes: an ask is an
  allow-once prompt. Stricter after outside content also only notes in `Auto`.
- **Browser checks are tried as a page opens.** When a page the agent opens greets it with a
  "verify you are human" checkbox, codado tries it for free at once, with real input as soon as the
  box is drawn, instead of waiting for the model to ask. A picture challenge is still left to you or
  the paid service. The browser also no longer reports itself as automated (`navigator.webdriver`),
  which made such checks fail even when you clicked them yourself.

### Fixed

- **The Windows daemon runs on a fresh PC.** `codado.exe` linked the Visual C++ runtime
  dynamically, so on a Windows install without the VC++ Redistributable (no `VCRUNTIME140.dll`) it
  failed to load and the app could not start the daemon. The Windows build now links the C runtime
  statically and needs only what Windows itself ships.
- **Agents in a large run keep reporting to the lead without the user writing again.** The wake
  budget (`limits.agent_wakes`, report-started turns per user message) defaulted to 6, and each
  agent finishing on its own woke the lead once, so a big orchestration's later reports queued
  until the user sent a message. The default is now 64 (still a loop bound, and still settable in
  `config.toml`); an agent's report that arrives while a turn runs was already steered into it and
  still is.
- **Browser fixes.** A document that is not `http` or `https` (a `blob:` frame) is no longer
  refused by the URL rules, and a screenshot falls back to the page's own view when the window's
  surface is not drawing. A headless browser can draw with WebGL without a GPU, which it needs on a
  machine with no graphics card, and a call no longer waits out a page's own polling before it goes
  on.
- **The model picker stays on the composer.** Opening it from a composer or the header could keep
  the default centred placement (both a `top` and a `bottom`, and a leftover translate), which
  squeezed or shifted the list; it is now placed from the column it belongs to, and re-measured.
  While the daemon has not listed its models yet it says "Loading models…" instead of "No models
  yet", and fills in as the catalog arrives.
- **The command palette never offers the previous query's sessions.** While a new search loaded,
  the old hits stayed on screen, and Enter could open a session that did not match what was typed.
- **"Jump to latest" only when there is something to jump to.** A view nudged just off the end
  while a turn streamed kept the pill on screen; it now needs to be really away from the end.

## [0.6.0] - 2026-12-15

### Added

- **A web browser the agent operates (opt-in).** A new `browser` tool drives a real Chrome, Edge,
  Brave or Chromium (or Chrome for Testing, downloaded from Settings): open pages, read them as an
  element tree with refs or as text, click, type, fill forms, tabs, dialogs, downloads and
  screenshots, several actions per call. Sign-ins stay in codado's own browser profile. The agent
  never types a password it knows: it fills logins you saved for a site, makes and saves a strong
  one when it signs up for you (you see it in Settings, it never does), or hands you the window.
  Captchas are tried for free first; then you solve them in the window, or a paid service does
  (2Captcha or CapMonster Cloud, with your key, a price shown and a daily cap, off by default).
  Cloudflare's "Just a moment" page is yours to pass: no paid service is ever sent it.
  For web development it reads the page's console, uncaught errors and network requests (headers
  that carry credentials are never shown), runs JavaScript on local development pages only (never
  on a public site), and shows the page as a phone or tablet, with touch and dark mode.
  Turn it on in Settings › Browser. In the ask modes it asks once per site, and every time before
  paying, typing a password or uploading a file; it never runs read-only.
- **The browser in the app.** In the desktop app the browser shows in a pane beside the session,
  live: watch the agent browse, click and type in the page yourself, answer its dialogs, and
  finish a login or a check the agent hands you right there (even with the browser headless).
  **Pop out** shows it as its own window, **Dock back** returns it. Browser windows open on the
  monitor codado is on: the app's, or in the terminal on Windows, the terminal's. Settings ›
  Browser can keep the browser in its own window instead.
- **Take over a hand-off.** A check like Cloudflare's no longer goes round "Verifying you are
  human" when you solve it yourself: press **Take over** in the page (or pop the window out) and
  codado stops watching the page until you press Done. The `desktop` tool leaves codado's browser
  windows alone.

- **Safety limits: hard limits that hold in every permission mode, Auto included.** Before every
  tool call codado reads what it would do and stops the steps a prompt-injected or confused model
  could use against your machine or accounts: running code from the network (`curl … | sh`,
  `iex (iwr …)`, a file an earlier command downloaded, remote shells), installing software outside
  the project, persistence (startup entries, scheduled tasks, services, shell profiles, git hooks),
  weakening security (firewall, antivirus, sudo, certificates), credentials and exfiltration (keys,
  tokens, browser data, secrets in URLs, files sent to other hosts) and hidden commands (encoded or
  assembled). By default each asks, once, in the ask modes and is refused in Auto, so an unattended
  session never stalls on it; a new dependency runs with a note so you can catch a typosquatted
  name. After a turn reads a web page, search results, a download, git history, a background
  job's output, an agent's report or another tool's output, the limits are stricter for the rest
  of it, and agents it starts begin that way. Agents inherit them. Commands are read with parsers
  for bash, PowerShell and cmd, and obfuscation pushes a call toward ask or refuse. Measured on a
  corpus of 992 commands (359 harmless, 633 hazardous, with encodings, wildcards and look-alikes):
  no false positive and no miss. `cargo build`, `npm ci`, `pip install -r` in a venv and the like keep flowing.
- **Settings › Safety.** What each limit does (Off, Note, Ask, Refuse), whether Auto waits for you
  instead of refusing, the stricter-after-outside-content switch, and narrow exceptions (one
  command, or one host). Only you change them: the agent cannot, in any mode. A call a limit
  stopped shows a card in the transcript with "Allow this command" or "Allow <host>", and the app
  notifies you of a refusal even when the session is not open (new `safety_hit` event).
- **Deploying to your own servers is not stopped.** `scp`, `sftp`, `pscp` and `rsync` over SSH may
  copy project files, without a stop, to a host you already use: one in `~/.ssh/known_hosts`
  (hashed entries included) or `~/.ssh/config`, as they were when the daemon started. Secrets
  (`.env`, keys, credential files), files outside the project, other hosts and SSH options that
  change where it connects still stop, and the card says why ("a host not in your SSH
  known_hosts or config"). Writing `~/.ssh/known_hosts` or `~/.ssh/config` is itself stopped, so
  the agent cannot make a host one of yours; `StrictHostKeyChecking=no` now counts for `scp`,
  `sftp` and rsync too.

- **MCP servers.** codado is now a client of the Model Context Protocol: plug in any MCP server and
  the model uses its tools (`mcp__<server>__<tool>`) next to the built-in ones. Servers run as a
  command (stdio) or at an address (Streamable HTTP, or the older SSE), and remote ones that need it
  sign in with OAuth from the browser. Add them under `[mcp.servers.<name>]` in `config.toml` or in
  the new **Settings › MCP** (state, tools, the server's log, restart, sign in); `/mcp` lists them in
  the terminal. Text, images (attached like `read`'s) and resource links come back to the model,
  capped like every tool's output; a server that changes its tools is picked up on the next step.
  With many tools, the model searches for the ones it needs (`mcp_search`) instead of carrying
  every schema in every request (`[mcp] tool_search`).
  - **Permissions.** The ask modes ask per tool, with "always" for that tool or the whole server;
    `Auto` runs them; read-only mode refuses them, except tools you mark read-only (those of a
    remote server follow `[permissions] network`). A server's own "read-only" hint is shown but
    never trusted. `explore` agents get only the tools you marked.
  - **Project servers never start on their own.** A repository's `.mcp.json` servers wait until
    you approve each one (Settings › MCP, the banner in its sessions, or `/mcp trust`, which asks
    for `y`), after seeing exactly what would run, every argument and every variable it reads; a
    changed entry asks again and stops the old one, an entry with both a command and an address or
    a working directory outside the project never runs, and they cannot read codado's keys.
  - **Secrets stay hidden.** Environment values and headers marked secret go to the daemon's `.env`,
    are never shown back in full, are kept out of child processes, and are masked in tool output,
    as are a server's OAuth tokens and the query of its address.
  - **Servers are shared and looked after.** One process per server for every session, started
    when first needed, in its own process group; restarted after a crash with backoff; a call
    times out (`tool_timeout_secs`) and Stop cancels it on the server too; servers close with the
    daemon and start again after `codado upgrade`.

- **Errors after every edit, from language servers.** After `edit` or `write` changes a source file,
  the tool result now reports the errors a language server finds in it, and in the other files the
  change broke, with line numbers, so the model fixes them in its next step without a build.
  rust-analyzer, typescript-language-server, pyright (or basedpyright), gopls and clangd are used
  when they are on PATH; codado never downloads one. The wait is short and adaptive, and the result
  says plainly when a server is still loading. A language server runs the project's own code (build
  scripts, proc macros, the project's TypeScript), so servers start only in Auto or in a folder you
  trusted: an edit elsewhere offers "Trust folder" on its card, and Settings › Session defaults ›
  Language servers holds the switch, warnings and the trusted folders. Servers stop when idle
  (`[lsp] idle_minutes`), at most `[lsp] max_servers` run at once, and the desktop's edit card shows
  the errors under the diff. See [docs/LSP_PLAN.md](docs/LSP_PLAN.md).

- **Agents in their own git worktrees.** `task { worktree: true }` (or "Agents in git worktrees" in
  a session's "⋯" menu, `/worktrees on` in the TUI) starts a `general` agent in its own checkout on
  a new branch cut from your `HEAD`, so agents changing code in parallel no longer step on each
  other or on you. Your uncommitted changes are not in it unless you ask (`carry_changes: true`);
  the tool result and the app say so. Folders that are not git checkouts, repositories without
  commits and repositories with submodules are refused with the reason. The agent's report gives
  its branch and what it changed. Then Merge, Keep or Discard: the lead with the new `agent_merge`
  tool, you from the bar under the agent's banner (with a diff view) or `/worktree` in the TUI. A
  conflict is reported with its files and changes nothing. Deleting an agent removes its worktree
  and keeps its branch if it holds work nobody merged; worktrees survive daemon restarts. Starting
  a worktree agent and merging ask in the ask modes.
- **Agent groups: manager mode, a shared board, a live graph.** "Manager mode" (the "⋯" menu,
  `/manager on`) makes a session orchestrate its agents and interrupt you rarely. Agents in a group
  share a board (`agent_board`) for findings and decisions. "Group" in the agents strip shows the
  group as a live graph: who started whom, who talks to whom, each member's cost and the group's
  total, the latest activity and the board.

- **Rewind the agent's file edits.** Every change `write` and `edit` make now keeps the file's
  earlier content, so the files can go back to how they were before any of your messages. A
  message's menu in the desktop app has **Rewind files to here** (the conversation stays) and
  **Rewind conversation and files**; the terminal UI has `/rewind files` (a preview), `/rewind
  files!` and `/rewind undo`. The preview lists every file the session and its agents changed from
  that message on, with a diff each. A file changed since the agent's last edit (by you, an editor,
  a formatter, a command) is kept unless you choose to overwrite it, file by file. A rewind can be
  undone, and the model is told which files went back and must read them again before editing.
  Changes made by shell commands are not covered: the preview lists those commands. Limits in
  `[checkpoints]` of config.toml: 8 MB per file, 256 MB per session, 30 days
  ([docs/CHECKPOINTS_PLAN.md](docs/CHECKPOINTS_PLAN.md)).

- **In-app updates.** The desktop app checks GitHub for a newer release at start-up and every six
  hours (Settings › Daemon & about › Updates has "Check now" and a switch to turn the checks off).
  A newer version shows in the status bar and in Settings; nothing is installed until you click.
  Releases are signed by the maintainer on their own computer, and the app installs only a release
  whose `SHA256SUMS.txt` carries that signature, checked against a key built into the app: someone
  who got hold of the GitHub account or the release workflow still cannot ship you an update. The
  click downloads the file for this computer, checks it against the signed sums (again from disk
  right before it runs), and installs it: on Windows the installer runs silently and codado
  restarts; an AppImage is replaced in place; a `.deb` is downloaded and checked, with a command
  that checks it once more as root before `apt` installs it. An install for all users (Program
  Files) is updated from the release page instead, until installers are code-signed. The new
  version hands the running daemon over, so sessions keep running, and says what happened. See
  [docs/UPDATES_PLAN.md](docs/UPDATES_PLAN.md).
- **`codado update --check`** says whether a newer codado is released (`--json` for scripts).
- **Linux downloads on every release.** Releases carry the Linux AppImage and `.deb` next to the
  Windows installer, all built from the tagged commit by a release workflow and listed in
  `SHA256SUMS.txt`.
- **See when the desktop tool may act.** From a reply's first screen action until the reply
  ends, a frame around the app and a pill at the top of the screen stay on: dimmed ("codado may
  act on Notepad") while the model thinks, bright while it acts. Ctrl+Alt+Esc stops the reply at
  any point, also between actions, and the model cannot touch the screen again until you write.
  Settings › Desktop control can show them only while an action runs instead.
- **Settings › Desktop control**, a tab of its own: the switch, the signal, whether the whole
  screen may be used, the apps it may act on (a terminal you trust) or must never touch, and its
  recent activity: which app each call acted on, when, and how it ended.

### Changed

- **Desktop screenshots show only what is needed.** They cover the app the model works in, and
  after an action only the part that changed is sent (with where it sits in the last full image),
  as long as that full image is still in the model's context. Whole-screen use can be turned off.
- **codado itself is off limits to the agent.** Writing codado's settings or data, and reading its
  client token (`daemon.json`), are refused in every mode (reading the token used to ask); shell
  commands that reach codado (by name, through a wildcard such as `~/.local/share/c?dado`, or by
  looking the program up) ask in the ask modes and are refused in Auto, unless Settings › Safety ›
  "Wait for me in Auto" is on (they used to ask even in Auto). codado's folders are also recognized by
  their literal path, so they stay protected where Windows redirects `%APPDATA%` (MSIX).
- **Edits to config.toml apply without a restart.** A hand edit is picked up within a second (the
  webfetch settings at the next start; a new shell runs the next command, and the shell tool's
  description names it from the next start); one that does not parse keeps the settings codado has
  and is shown in Settings. A file caught in the middle of a save is not applied (an emptied file
  only once it stays empty for a few seconds). Changes made in the app are made on the file as it
  is in effect, so they no longer drop exceptions, trusted folders or other entries added by hand,
  and never write over an edit that has not been applied yet (the app tries again).
- **Unknown keys in config.toml are listed** in Settings and the log, with "did you mean" when one
  is close, instead of being ignored without a word (also `enabled = false` and other keys whose
  value is false or empty).
- **Testing a provider no longer holds up other settings changes**; a change made meanwhile is
  checked again before the provider is saved.
- **Turning a desktop or browser call down says where to turn it on** (Settings › Desktop control,
  Settings › Browser) instead of "unknown tool", and a tool call that failed, was denied or stopped
  no longer reads as done in the app.
- **A linked config.toml stays a link:** codado writes the file it points at. A linked `.env` is
  replaced by a file of codado's own when a key is saved: keys never go where a link points.
- **codado warns when it runs inside a packaged Windows app** (a terminal installed from the Store
  or as MSIX), which has its own copy of AppData and so another config.toml and other sessions: at
  start, in the status commands, and in Settings › Daemon.

### Security

- **`explore` agents get only the MCP tools marked read-only also with the browser on** (they got
  every MCP tool when the browser was turned on).
- **An MCP call whose arguments name codado's data or settings is guarded like a shell command
  that does:** it asks allow-once in the ask modes (a tool marked read-only too, in read-only mode)
  and is refused in Auto (unless "Wait for me in Auto" is on). Paths are read the way the server
  would use them (`..`, a trailing dot, 8.3 short names, links, `%APPDATA%`, `$HOME`, `~`,
  percent-encoded `file:` URLs) and command lines through the shell's own safety checks; prose and
  file contents that only mention codado's folders (writing codado's docs, say) pass.
- **Safety settings made less strict outside Settings are shown.** They still apply, but codado
  compares them with the settings you last acknowledged (made in the app, or seen and dismissed): a
  looser mode or limit, a new exception, desktop or browser control turned on, another shell, a new
  trusted folder, another address or headers for a provider, a new or changed MCP server or language
  server (its command, environment, folder, address or headers) and the like are logged and shown in
  one notice in Settings and over the session until you dismiss it, also after a restart.
- **"Allow this command" on a safety card allows exactly that command.** One that ended in ` *`
  (a glob) used to become an exception for every command it starts; it is now an `exact_command`
  exception, which an older codado refuses instead of reading as a prefix (with such a daemon the
  card offers no exception for a command with a wildcard). Exceptions written by hand work as
  before.
- **A remembered read-only command no longer covers risky options.** "Allow always" for `git log`,
  `ls`, `cargo test`... does not cover options that write, run programs or change configuration
  (`--output`, `-c`, `--config`, `--script-shell`...) or paths outside the session folder: those
  ask. Approving one call answers only the waiting calls the new rule really covers.
- **"Allow always" for a file covers that file only.** A path with `*` or `?` is offered once, and
  wildcard path rules stored by earlier versions are dropped (with a log line) when a session loads.
- **The desktop tool cannot reach codado's prompts.** The window in front is checked before every
  chord and every chunk of typed text; Alt+F4, Alt+Tab, Win+… and other system shortcuts are
  refused in every mode; the app ignores its approval keys while a desktop call runs.
- **More is off limits to the desktop tool:** the Run dialog and Task Manager (like terminals), a
  drag that ends on another app, and the TUI's terminal (titled `codado` while it runs).
  Whole-screen screenshots grey out the windows it does not operate.
- **Desktop approval prompts show the whole typed text** (up to 400 characters), every Enter as ⏎.
- **The shell approval card always names the real folder** (the prompt's last line), so a command
  cannot fake one.
- **webfetch asks every time for a URL whose path could carry data out:** a segment over 64
  characters, a long hex or base64-looking one, or a path over 200 characters.
- **More credential files are secrets** (asked before reading outside Auto): `.credentials.json`,
  `.my.cnf`, `.yarnrc.yml`, `rclone.conf`, Copilot, Gradle, Maven, Hugging Face and Fly tokens, and
  token or credential files in a dot-folder of your home.
- **More files always ask before a write, accept-edits included:** `.hg`, `.claude/settings*.json`,
  `.yarnrc`, `Directory.Build.*`, `conftest.py`, `.pre-commit-config.yaml`.
- **Shell commands no longer inherit bare credential variables** (`TOKEN`, `API_KEY`, `PASSWORD`,
  `SECRET`...), not only `*_TOKEN`-style names.
- **`codado run --auto` no longer approves what the ask modes ask every time** (protected files and
  other calls never remembered): those are denied, with a line saying so.
- **A link to a network share is seen without following it** (Windows): paths through it count as
  network paths and approval previews never read through it, so no prompt signs in to another machine.
- **A `.env` in codado's config folder that others can read is made owner-only (0600)** at start,
  with a warning in the log (Linux, macOS).
- **A bad transcript item no longer takes the window down.** A code block, tool or file named like
  `constructor` or `__proto__` crashed the app (and a reload reopened the same session); each
  transcript row and approval card now fails on its own, and a broken approval card can still be
  denied.
- **Image links name their site.** A remote image in an answer shows the host it opens next to its
  alt text, and link tooltips always show the real address, not just the model's title.
- **codado no longer opens `.csv` and `.tsv` files** in their default app (usually a spreadsheet,
  which runs formulas in cells); Reveal still shows them.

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
