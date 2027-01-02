# Agents in their own git worktrees

Status: built 2026-12-14 (`crates/codado-daemon/src/worktree.rs`, `agents.rs`; the `agent_merge`
tool; the desktop worktree bar and diff view under an agent's banner; TUI `/worktree`). Phase 4 of
[SUBAGENTS_PLAN.md](SUBAGENTS_PLAN.md).


## Why

Every agent works in its lead's folder. Two `general` agents that write code edit the same files
at the same time, and an agent's half-done edit breaks the lead's build while the lead works. A
`git worktree` per agent gives each one its own checkout of the same repository on its own branch:
the agents cannot step on each other, and the lead decides afterwards what to take.

## Opting in

`task { worktree: true }` starts the agent in a new worktree on a new branch cut from the lead's
current `HEAD`. `carry_changes: true` also copies the lead's uncommitted changes into it (see
below). A session can make worktrees the default for its `general` agents
(`set_agent_options { worktrees: true }`, desktop: the agents menu; TUI: `/worktrees on`);
`worktree: false` still opts one out. `explore` agents never get one (they change nothing).

- **Branch:** `codado/<slug of the description>-<8 hex>`, cut from the lead's `HEAD` commit.
- **Directory:** the agent's working directory is the worktree (the same subfolder as the lead's,
  when the lead works below the repository's top; a subfolder `HEAD` does not have, new or ignored,
  is made in the worktree, empty: the agent never falls back to the worktree's top, which would
  widen its scope to the whole repository), so its permission scope is the worktree: writes
  outside it ask in the ask modes, as for any session. A worktree agent's `write`/`edit` into its
  lead's checkout is refused in every mode, with the matching path in its worktree: that is the
  mistake worktrees exist to prevent (the lead's prompt names the lead's absolute paths). The guard
  covers the agents such an agent starts and forks of it (they work in the same worktree): they
  inherit it as `meta.worktree_guard` (`[{ path, repo }]`, daemon-written). A target left in a
  network or device spelling (`\\localhost\C$\…`, `\\?\UNC\…`, `\\.\…`), which can name the lead's
  checkout under another name, is refused too.
- **Permission:** creating a worktree runs git in the lead's repository (a checkout, which runs the
  repository's content filters), so `task` with a worktree is a mutating call: it asks in the ask
  modes ("allow always" remembers it for the session), runs in `auto`, and is refused in
  read-only mode.

### Where worktrees live

`<codado data dir>-worktrees/<repo name>-<8 hex>/<8 hex>` (Windows:
`%LOCALAPPDATA%\codado-worktrees\…`, Linux: `~/.local/share/codado-worktrees/…`, with `CODADO_HOME`:
`<home>/data-worktrees/…`). Not inside the repository (`.codado/worktrees/` was the alternative):
test runners and bundlers that walk the tree without git's ignore rules (vitest, jest's haste map)
would pick up every agent's copy of the project. Not inside codado's data directory either: that
directory is protected, and a shell command whose working directory is there asks in every mode,
so every command an agent ran would ask. A sibling of the data directory is codado's own,
unprotected, on the user's disk, and the same for every repository. The repository part of the
name is a hash of the repository's common git directory, so two clones never share a folder.

## Uncommitted changes

A worktree cut from `HEAD` does not have the lead's uncommitted changes. This bit us: an agent fixed
code that only existed uncommitted in the lead's folder. So:

- `task`'s result says it when the lead's folder has uncommitted changes ("Your folder has 3
  uncommitted changes (a.rs, b.rs, …); the agent's worktree is cut from HEAD abc1234 and does not
  have them. carry_changes: true copies them in."), and so do the agent's brief and the desktop
  banner (`meta.agent.worktree.dirty_at_start`, `carried`).
- `carry_changes: true` copies them: the lead's tracked changes (`git diff --binary HEAD`, staged and
  unstaged) and its untracked, not ignored files, committed on the agent's branch as one snapshot
  commit (`carried_commit`). The agent's own changes are everything after that commit. Merging such
  a branch applies only the agent's own changes, as uncommitted changes in the lead's checkout
  (`git apply`, all or nothing): its lead's work was uncommitted too, and the snapshot would clash
  with it.
- Only the lead's folder counts and travels (when the lead works below the top: the warning, the
  count and the copy are of that folder). Secret-named files (`.env`, keys, `.npmrc`:
  `codado_tools::is_secret_file`) are never copied, tracked or not; nor are untracked files over
  20 MiB, or past 200 MiB in all. What was left out is named in `task`'s result.

## Secret-named files

codado never writes a secret-named file into the repository: the snapshot commits (carried changes,
the agent's uncommitted work at a merge or a delete) leave them out (they stay as in `HEAD`), and a
merge's answer names the ones that stayed behind (they go with the worktree). The diff view does not
show an untracked secret file's content. Summaries (the report line, the diff view) write nothing
into the repository at all: they compare the worktree's files with `git diff <start>` and read its
untracked files.

## Discovery

Every git command codado runs for worktrees stops looking for a repository below the home folder
(`GIT_CEILING_DIRECTORIES`), and a repository whose top is the home folder, a folder above it or a
drive root (a dotfiles repository) is refused: it is not "this project's" repository.

## Refused

- not a git repository, a bare repository, inside `.git`;
- a repository with submodules (a new worktree has them empty, so the agent would build a broken
  tree), and a repository that is itself a submodule;
- a repository without commits (no `HEAD` to cut from);
- read-only mode.

The error says why and that `task` without `worktree` runs the agent in the lead's folder.

## When the agent finishes

Its report gains one line: the branch, commits on it, files changed (+/−) and uncommitted files,
against where it started (`base`, or `carried_commit`). The lead and the user then decide:

- **Merge** (`agent_merge`, desktop Merge, TUI `/worktree merge`): codado records the
  agent's uncommitted work on its branch as a snapshot commit (like `git stash`: plumbing, no hooks),
  then runs `git merge --no-ff --no-gpg-sign` of the branch in the lead's checkout (on whatever
  branch is checked out there now). Refused with nothing changed when the branch changes files
  outside the folder the agent works in (the lead's folder; the answer lists them: merge the
  branch yourself if you want them), when the lead's checkout is on a detached `HEAD` (the merge
  commit would be lost at the next checkout; a carried agent's changes, applied uncommitted, are
  not refused), mid-merge or mid-rebase, has staged changes, or has uncommitted changes in files the
  merge touches ("commit or stash them first"). **Conflicts are reported, never resolved:** the
  merge is aborted, the lead's checkout is as it was, and the answer names the conflicting files
  and suggests asking the agent to merge the lead's branch into its own and resolve them in its
  worktree (`agent_send`). A merge git does not finish (stopped after five minutes) is undone with
  `git merge --abort`, and the answer says so, or what state the checkout may be in (a lock file
  left behind, files partly changed). After a merge the worktree is removed and the branch deleted.
- **Keep:** the branch and worktree stay as they are; codado stops offering to merge. Deleting the
  agent later removes the worktree but keeps the branch.
- **Discard:** the worktree is removed and the branch deleted (asks: the work is lost).

`agent_merge` takes one agent (`agent_id`), several (`agent_ids`) or all of them (`all: "finished"`: the
session's own agents that are done, and whose own agents are, with a worktree that is still open; a kept one is
only taken by name). One after another in the order they finished, a line each; a conflict or refusal is
reported and the others go on (the same reason for several agents is said once). The user is asked once, with the branches listed; an agent that finishes after the
question is not taken along. How to merge is said once for all: at the end of `agent_wait`, and in the report of the
last agent to finish.

A branch somebody merged by hand, with nothing new since, is not merged again: Merge says so and removes the worktree
and the branch, also while the checkout has staged changes or is mid-merge; not on a detached `HEAD`.

Merge and Discard wait for the agent: they are refused while it runs (stop it first); Keep is not.
Into one checkout they go one at a time, whoever asks (an agent, the app, the TUI).
One that has begun goes on to its end and is recorded, even when the turn that asked is stopped; a daemon that
stops waits for it (20 s at most). `carry_changes` reads the lead's files between merges, never during one.
A merged or discarded agent can no longer be continued (`agent_send` says why): its folder is gone.

`agent_merge` is mutating: it asks in the ask modes, runs in `auto`, is refused read-only. Agents
that cannot start agents (the `leaf` profile, at `max_agent_depth`) do not get it. Merging
changes the lead's files, so it follows the lead's mode; an agent merging its own agents' work
follows its own, never looser than its parent's. The user's Merge / Keep / Discard in a client is
the user's own action (`resolve_agent_worktree`) and asks nothing more (the desktop confirms a
discard).

## Lifecycle

- **Delete** (agent or its lead): the worktree directory is removed (`git worktree remove --force`,
  then `git worktree prune`). The branch is deleted unless it holds work nobody merged: commits after
  the base, or uncommitted changes (first recorded on the branch as a snapshot commit), or the user
  chose Keep. So deleting never loses an agent's work; the branch stays for the user to look at.
  Only a folder of codado's own is removed (`<root>/<repository>/<id>` below a worktree root, by its
  real path), and git is asked to only when `git worktree list` lists it as a worktree of the
  repository; otherwise (git refused, the repository is gone) the folder goes by hand.
- **Archive** keeps everything: unarchived, the agent works in its worktree again.
- **Restart:** the worktree is on disk and `meta.agent.worktree` in the store; nothing to do. At start
  the daemon re-creates the directory of an active worktree that went missing (from its branch),
  and removes worktree folders under its own root whose agent is gone (the previous daemon stopped
  between a delete and the cleanup), with the same branch rule as a delete. Folders younger than ten
  minutes are left alone: an agent being created right then has no session in the store yet. The
  sweep removes the folder it found, and only when git names that same folder as the checkout's top
  (a `.git` file can point anywhere).

## Protocol

- `meta.agent.worktree` (daemon-owned, in `AgentMeta`): `path`, `branch`, `base`, `repo` (the lead's
  checkout top level, where merges go), `lead_branch`, `dirty_at_start`, `carried`,
  `carried_commit`, `state` (`active` | `merged` | `kept` | `discarded`), `resolved_at`.
- `meta.worktree_guard` (daemon-written): `[{ path, repo }]`, the worktree guards an agent of a
  worktree agent, or a fork of one, inherited (see Directory above).
- `agent_worktree_diff { session_id }` (optional) → `{ worktree, commits, files: [{ path, status,
  additions, deletions }], uncommitted, patch, truncated }`: what the agent changed, for the diff view.
- `resolve_agent_worktree { session_id, action: merge|keep|discard }` (optional) → `{ outcome:
  merged|applied|kept|discarded|conflict|blocked|nothing, message, conflicts, commit }`.
- `set_agent_options { session_id, worktrees?, manager? }` (optional): the session's defaults, in
  `meta.agent_options` (daemon-owned: `edit_meta` refuses it).
- Clients: the desktop shows a bar under an agent's banner (branch, state, the uncommitted-changes
  warning, Changes / Merge / Keep / Discard, conflicts with their files) and a diff dialog; the
  header's "⋯" menu has "Agents in git worktrees". The TUI has `/worktree [diff|merge|keep|discard]`
  for the focused agent and `/worktrees on|off` for a top-level session.

## Tests

`crates/codado-daemon/tests/it/agent_worktrees.rs` (a real git, in the `git` nextest group):
creation (branch, directory, cwd, brief), the dirty-tree warning and carrying, refusals (no
repository, no commits, submodules, read-only), merge, a conflict (reported, checkout unchanged),
blocked by local changes, discard, keep, delete cleanup (branch kept with unmerged work, deleted
without), restart survival (a missing folder comes back), the permission prompts in the ask modes
and the write guard; a lead in a subfolder (the agent works there, a merge refuses changes outside
it, a detached `HEAD` is refused, a repository that signs commits with a missing program still
merges, a folder `HEAD` lacks is made), carrying only the folder's changes and never secret-named
files (no secret's content ever becomes an object, the diff view writes none), and the guard of an
agent's own agents and forks (with a network spelling of the checkout). Unit tests in `worktree.rs`
(guards and their inheritance, the folder check, a merge git did not finish, `remove` leaving a
folder that is not codado's), `forks.rs` (a fork keeps the guard). Desktop: `src/components/agents/worktrees.test.tsx`
(bar, warning, buttons, conflicts, discard confirmation, diff dialog). TUI: `/worktree` and
`/worktrees` in `app/tests.rs` and `commands.rs`.

## Open decisions

- Location (sibling of the data directory, above) vs. `.codado/worktrees/` in the repository.
- Hooks do not run for codado's own git commands (the hardened invocation sets
  `core.hooksPath` to nothing), the merge commit included. Nor does signing: `commit.gpgSign` and
  `tag.gpgSign` are off and every `gpg.*` program is `false`, so a repository's configured signing
  program never runs (a merge commit is unsigned).
- The repository's own merge drivers (`merge.<driver>.driver` with `.gitattributes` `merge=`) and
  content filters (`filter.<name>.clean/smudge`) still run in a merge and a checkout: git has no
  switch to turn configured drivers off for one command. They are the repository's code, like its
  build scripts; that is one reason creating a worktree and merging one ask in the ask modes.
- A merged worktree is removed and its branch deleted (the merge commit keeps the history):
  continuing that agent afterwards is refused.
- A carried agent's work is applied as uncommitted changes rather than merged (its branch holds
  the lead's changes too).
- `auto` mode creates worktrees without asking, also in repositories whose content filters run on
  checkout (as `git checkout` would).
- Decided (owner, 2026-12-14): the session's worktree default (`set_agent_options { worktrees:
  true }`, the agents menu, `/worktrees on`) counts as consent. With it on, a `general` agent the
  model starts without `worktree` in the call gets a worktree without a prompt, in the ask modes
  too (the call is judged by its input: only an explicit `worktree: true` makes `task` a mutating
  call that asks). The user turned the default on for that session; read-only mode still gives no
  worktree.
