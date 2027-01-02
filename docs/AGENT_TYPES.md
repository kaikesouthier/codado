# Agent types

When a chat hands work to an agent, it can choose what kind of agent: one that builds, one that only
checks, one that looks things up. Each type has its own way of working, its own tools, and a fixed kind of
report. You can use the built-in ones, change them, and make your own.

## The built-in types

| Type | For | Its report has |
|---|---|---|
| `general` | any work, with every tool | – |
| `explore` | looking things up; changes nothing | – |
| `builder` | writing or changing code for a clear part | what changed, checks, open |
| `fixer` | finding the cause of a bug and repairing it | cause, fix, proof |
| `designer` | screens, pages and pictures | what it is, looked at, open |
| `writer` | documents and texts | text, sources, open |
| `researcher` | questions, from the web and documents; changes nothing | answer, findings, not sure |
| `analyst` | data: tables, logs, numbers | conclusion, numbers, limits |
| `tester` | trying the result like a person would | verdict, tried, broken |
| `reviewer` | checking code or plans; changes nothing | verdict, findings, checked |
| `fact-checker` | checking a text against its sources; changes nothing | verdict, claims |
| `editor` | making a text clear without changing what it says | what changed, for the author |

The chat picks one by itself. You can also ask: "let a reviewer look at this". **Settings › Agent types**
shows what each one is told.

## Making your own

In **Settings › Agent types**, press *New agent type*, or open a built-in one and press *Make my own copy*.
Three things matter most:

- **When to use it**: one line. The chat chooses by it, so name the job, not the qualities.
- **How it works**: what it pays attention to, in your own words. A few clear rules work better than many.
- **Its report must have**: the parts you want to read every time. If one is missing, codado asks the agent
  once more. If it is still missing, the report is marked incomplete.

A type of yours with the name of a built-in one is used instead of it.

## The files

Each type is a text file you can also write yourself:

- for every project: the folder `agents` beside codado's `config.toml`
  (Windows: `%APPDATA%\codado\agents`);
- for one project: `.codado/agents` in that project.

```markdown
---
name: tone-checker
description: Checks that texts for customers sound friendly and clear
base: explore
models: [glm/glm-5.3, deepseek/deepseek-flash]
effort: high
tools: [read, grep, glob]
result: [verdict, findings]
limits: {steps: 100, usd: 1, minutes: 30}
---
Read each text as a customer who is in a hurry.

- Flag words a customer would not use.
- For each, give the sentence you would write instead.
```

| Line | Means |
|---|---|
| `name` | a-z, 0-9 and `-`, 32 at most. Without it, the file's name |
| `description` | required, 120 characters at most |
| `base` | `general` (may change files and run commands) or `explore` (only reads). Without it, `general` |
| `models` | the first one that can be used. Without it, the chat decides |
| `context` | a model that holds at least this much, such as `256k` |
| `effort` | `off`, `low`, `high` or `max`. Without it, the chat's |
| `tools` | keep only these. It can only take away. `mcp` keeps the tools of MCP servers, `mcp__name` those of one |
| `result` | the parts the report must have |
| `limits` | `steps`, `usd`, `minutes` of work (waiting does not count). They only warn: the agent and the chat are told, nothing stops |
| `worktree` | `true`: it works in its own copy of the code (a git worktree). Without it, as the chat is set |

A file with a mistake is not used, nor is one with characters nobody can see. Settings says what is wrong with
it, and the others go on working. A file named `README.md` is left alone.

## Types that come with a project

A project you download can bring its own types. None is used until you have read and approved it: codado
shows a line above the chat, and **Settings › Agent types** shows the whole text. If the file changes, it asks
again. If a type would be used instead of a built-in one or one of yours, it says so. A type you make for a
project in Settings is approved by that.

## Good to know

- A type never gives an agent more rights than the chat has. An agent kept to some tools can only start agents
  kept to them too.
- If a report lacks a part, codado asks for it once, when the agent's own agents are done.
- An agent keeps the type it started with. A change counts for the next agent.
- If the chat names a model for an agent, that goes before the type's. If you chose which models the chat's
  agents may use, types keep to that list.
- The chat sees the descriptions of your first 20 types, and only the names of the rest.
- Types that take jobs from a list by themselves (`run`), or that watch something (`trigger`), come later.
  Until then a file with those lines is reported as a mistake.
