# How codado compares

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
