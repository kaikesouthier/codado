<p align="center">
  <img src="docs/art/hero.png" alt="codado. Close the window. The work goes on. The open-source coding agent that runs on any model you choose." width="100%">
</p>

<p align="center">
  <a href="https://github.com/kaikesouthier/codado/releases/latest"><img src="https://img.shields.io/github/v/release/kaikesouthier/codado?color=4F62CF&label=release" alt="Latest release"></a>
  <a href="https://github.com/kaikesouthier/codado/actions/workflows/ci.yml"><img src="https://github.com/kaikesouthier/codado/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-4F62CF" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux-5f5a51" alt="Windows and Linux">
</p>

<p align="center">
  <a href="https://github.com/kaikesouthier/codado/releases/latest"><b>Download for Windows or Linux</b></a>
  &nbsp;·&nbsp; <a href="#get-started">Get started</a>
  &nbsp;·&nbsp; <a href="docs/GUIDE.md">Guide</a>
  &nbsp;·&nbsp; <a href="#found-something-broken">Report a problem</a>
</p>

**codado** is a coding agent you run on your own computer, with the models you pick: DeepSeek, GLM,
OpenRouter, any OpenAI-compatible service, or a model on your own machine. It reads, edits, runs and
searches in your project, from a desktop app, a terminal or a script.

A small Rust service in the background owns every session. Close the window in the middle of a task
and it keeps going. Open it again, anywhere, and it is all there, live.

<p align="center">
  <img src="docs/art/demo.webp" alt="A session from start to finish: typing a task, searching for a model, the answer streaming in, approving an edit shown as a diff, and the edit done." width="100%">
  <br><sub>One task from start to finish, recorded in the app's demo mode.</sub>
</p>

## What you get

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/art/icons/running.svg" width="28" alt=""><br>
      <b>Work that outlives the window.</b> Sessions, agents and background jobs keep running with
      every window closed, and an upgrade hands running turns to the new version.
    </td>
    <td width="50%" valign="top">
      <img src="docs/art/icons/models.svg" width="28" alt=""><br>
      <b>Any model, one picker.</b> Search every provider at once and compare context and prices.
      OpenAI, Gemini, Groq and Mistral are a preset away; Ollama and LM Studio need no key.
    </td>
  </tr>
  <tr>
    <td valign="top">
      <img src="docs/art/icons/agents.svg" width="28" alt=""><br>
      <b>Agents that work as a team.</b> They run side by side, message each other, share one budget,
      and can each take a git worktree of their own, merged when you say so.
    </td>
    <td valign="top">
      <img src="docs/art/icons/search.svg" width="28" alt=""><br>
      <b>Six search engines, one answer.</b> Every engine you have a key for is asked at once, and the
      results are merged and ranked. <a href="#search-that-finds-the-page">See how</a>
    </td>
  </tr>
  <tr>
    <td valign="top">
      <img src="docs/art/icons/desktop.svg" width="28" alt=""><br>
      <b>A real browser, and your desktop.</b> Turn them on and codado can test the site you are
      building, fill in forms, and use the apps on your screen. Passwords stay hidden from the model.
    </td>
    <td valign="top">
      <img src="docs/art/icons/control.svg" width="28" alt=""><br>
      <b>You decide what runs.</b> Four modes, from read-only to fully automatic. Edits arrive as
      diffs, and <b>Rewind files</b> puts back what they changed.
    </td>
  </tr>
  <tr>
    <td valign="top">
      <img src="docs/art/icons/spend.svg" width="28" alt=""><br>
      <b>Every cent in view.</b> The cost of each request and session, with cache hits, also on
      gateways that publish their own prices.
    </td>
    <td valign="top">
      <img src="docs/art/icons/terminal.svg" width="28" alt=""><br>
      <b>At home on Windows.</b> PowerShell, cmd or Git Bash as written, Stop that stops everything it
      started, and line endings left as they were. Linux too.
    </td>
  </tr>
</table>

**New in 0.9:** agents see the pages and posters they design, live beside the chat. Your own terminal sits
under it, with a Run button on the commands they give you. And they remember: decisions and preferences
carry over to the next session, and your project's rules come back when a long chat is summarized.

It also brings [any MCP server's tools](docs/GUIDE.md#mcp-servers), with a cloned project's servers off
until you approve them.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/art/screenshots/session.png">
  <img src="docs/art/screenshots/session-light.png" alt="A session in the desktop app: a diff, test results, a command waiting for approval, and the plan, changed files and background jobs on the right." width="100%">
</picture>

## Get started

1. **Download** the [latest release](https://github.com/kaikesouthier/codado/releases/latest).
   - Windows: the `.exe`. It needs no admin rights. It is not code-signed yet, so Windows warns the first time:
     choose **More info**, then **Run anyway**.
   - Linux: the `.AppImage` (make it executable), or the `.deb` for Debian and Ubuntu.
2. **Add a model** in **Settings › Providers**: paste a key, or press **Add provider** for a local
   server.
3. **Pick a folder**, say what you want, and press Enter.

Prefer the terminal?

```powershell
codado                              # the terminal UI, in this folder
codado run "explain src/main.rs"    # one answer, for scripts; --json for events
```

[The guide](docs/GUIDE.md) has the rest: every command, provider presets, search keys, MCP, where files
live, and building from source.

## Found something broken?

**Please say so. It is the most useful thing you can do for codado right now.** The project is young, and
every setup it has not met yet is where the bugs are.

- **[Report a bug](https://github.com/kaikesouthier/codado/issues/new?template=bug_report.yml)**: something failed or
  behaved oddly.
- **[Share a rough edge](https://github.com/kaikesouthier/codado/issues/new?template=feedback.yml)**: it works, but it
  confused you, felt slow or got in the way. One sentence is enough.
- **[Ask for something](https://github.com/kaikesouthier/codado/issues/new?template=feature_request.yml)**: what would make
  you use it every day?

Especially wanted: Linux desktops other than Ubuntu, local models, providers added by address, large
repositories, and long runs with several agents.

If codado is useful to you, a star helps other people find it.

## Search that finds the page

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/art/search-dark.png">
  <img src="docs/art/search-light.png" alt="One question goes to Serper, DeepSeek, Brave Search, Tavily, Exa and SearXNG at once, and the answers are merged into one ranked list. Measured: the right page in the top 5 for 10 of 10 specific and 6 of 6 long queries, against 7 of 20 and 2 of 12 for scraped Bing; DuckDuckGo scraping answered 0 of 62 requests." width="100%">
</picture>

An agent is only as good as what it reads. codado asks real search APIs, all at the same time, and pages
that several engines agree on rise to the top. With no key at all, searches use codado's own free server. Several of them have a free allowance:
[which keys to get](docs/GUIDE.md#search-engines).

## One service, every screen

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/art/daemon-dark.png">
  <img src="docs/art/daemon-light.png" alt="Open it anywhere, it is the same session: the desktop app is closed while the terminal UI and a script stay attached to the codado daemon, which runs a refactor, an agent searching the web, a background test job and a session waiting for approval." width="100%">
</picture>

It is quick, too: a streamed word reaches the screen in 18 ms, and a session of 10,000 messages opens in
0.43 s and scrolls at 60 fps.
<sub>Release build on Windows 11, Core i9-14900K, 19 October 2026, with a mock model so only codado is timed.</sub>

## Your code, your keys

- **Local.** The service listens only on your computer and asks for a token made fresh at each start.
  What the model reads goes to the provider you chose, and web searches go to the search engines.
- **Asks first.** Out of the box, edits and commands wait for your yes. Fully automatic mode runs
  without asking, so choose it for work you can afford to let run.
- **Keys stay put.** They are never shown again, never logged, and kept out of the commands codado runs.
- **Signed updates.** The app installs an update only when it carries the project's signature.

Found a vulnerability? Please report it privately: [SECURITY.md](SECURITY.md).

## More

[Guide](docs/GUIDE.md) · [How codado compares](docs/COMPARISON.md) · [What changed](CHANGELOG.md) ·
[Architecture](docs/ARCHITECTURE.md) · [Contributing](CONTRIBUTING.md)

[MIT](LICENSE) © 2026 Kaike Southier. Third-party components:
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
