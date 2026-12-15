# Connected agents — a session and its agents as one working group

Status: phase 1 built and tested (2026-11-11); phase 2 built and tested (2026-12-14), apart from
cross-machine agents (another plan).

## The idea

Run many agents that work *together*: ask each other for help, hand work across, and spawn new
teammates when they need them. The user's session stays the master — the true controller — but
spends its time managing the group rather than answering the user turn by turn. The agents also
manage themselves.

## What exists today

- Agents are child sessions (`parent_id` + `meta.agent`); one index maps parent → children.
- Communication is strictly parent ↔ child: the parent sends (origin `Session(parent)`, queued or
  steered), the child reports back (a capped note that wakes the parent within `limits.agent_wakes`).
- Only `general` agents below `limits.max_agent_depth` get the agent tools; everyone else cannot
  spawn or manage agents. The running cap (`limits.max_subagents`) is counted per parent.
- Default `max_agent_depth` is 1, so agents cannot spawn: today it is a one-level star, no sideways
  links.

## The shape we want

A **tree** — the master session at the root, agents below it, agents below them — where **any member
can talk to any other member of the same tree**, any `general` agent can **spawn teammates**, and the
whole tree shares **one running budget**.

## Design decisions

1. **One budget for the whole tree.** `limits.max_subagents` is redefined as the most agents running
   at once *anywhere in a session's tree* (the root is not an agent and is not counted). "16 agents"
   keeps meaning the same thing while nesting is allowed, and a nested fan-out cannot exceed it.
   Enforced under a per-tree spawn lock so concurrent spawns from different parents cannot overshoot.
2. **Depth stays bounded.** `limits.max_agent_depth` caps how deep the tree nests (default raised
   1 → 3). The running budget is the real limiter; depth is a sanity bound.
3. **Messaging is tree-scoped, never global.** A member may `agent_read` / `agent_send` / `agent_wait`
   any other member of its own tree, and `agent_stop` anyone in its own subtree. It can never reach a
   session outside its tree. A sideways message carries origin `Session(sender)` and a one-line
   teammate header (the sender's description) so the recipient knows who is asking.
4. **Replies are just messages.** A message wakes an idle teammate (within that teammate's
   `agent_wakes` budget); it works, and its outcome reports to its own parent as before. To get an
   answer back, the sender messages or waits. Symmetric, no special reply channel.
5. **Three roles, by tool profile.** *full* (spawn + message: the root and `general` agents below
   `max_depth`), *message-only* (`general` agents at `max_depth`: can help and be helped, cannot
   spawn), *explore* (read-only research, stays isolated — no agent tools).
6. **The master stays in control.** The root sees the whole tree (`agent_read` with no id is the tree
   map), can message or stop anyone in it, and its `agent_wakes` budget still gates how often agents
   pull it back. Nothing an agent does leaves the tree or reaches the user except through the root's
   budget.

## Loop and cost safety

Three independent bounds hold the mesh: the tree-wide running cap, the depth cap, and each session's
`agent_wakes` budget per user message (ping-pong between two agents spends their wake budgets, then
waits). Cost is already summed over the tree and shown to the user.

## Phase 1 — the mesh (building now)

- Tree accounting in the agent index (root, members, running count); a per-tree spawn lock.
- A tree-scoped resolver for `agent_read` / `agent_send` / `agent_wait`, the caller's subtree for
  `agent_stop`, and the whole-tree map for `agent_read` with no id.
- The teammate header on sideways messages.
- Profiles split so a `max_depth` agent keeps the messaging tools but loses `task`.
- Config: `max_subagents` tree-wide, `max_agent_depth` default 3.
- Daemon integration tests, and this doc.

## Phase 2 — built

- **Manager disposition.** `set_agent_options { session_id, manager: true }` (desktop: "Manager mode"
  in the header's "⋯" menu, with a Manager pill; TUI: `/manager on`) marks a top-level session in
  `meta.agent_options`. Its system prompt is `SYSTEM_PROMPT` followed by `MANAGER_GUIDANCE`
  (`prompt.rs`): orchestrate with agents, brief them completely, give parallel code changes
  worktrees, use the board, interrupt the user rarely and only for what is theirs to decide. Only
  the root's prompt changes; agents keep theirs. `SYSTEM_PROMPT` itself, and so its pinned hash, is
  unchanged, and a manager's prompt is static too (one cached prefix). The wake budget
  (`limits.agent_wakes`) stays as it is.
- **The board.** `agent_board { action?: read|post, text?, since?, limit? }`: every member of a group
  (the root and every agent below it, `explore` agents excepted: they stay isolated) reads the latest
  posts or appends one (at most 4000 characters). Posts wake nobody; messaging is still
  `agent_send`. It is a JSON-lines file in the root's saved-output folder, so it goes with the root;
  at most 2000 posts per group. Read-only (`ReadOnly` kind: it touches only codado's own folder), so
  it never asks.
- **Links.** The daemon records what passes between members: spawns, messages (`agent_send`, the
  lead's or a teammate's), reports, board posts and merges, as `AgentLink { from, to, kind, at, text }`,
  sent as the `agent_link` event (`session_id` = the group's root) and kept in memory (the latest 200
  per group, since the daemon started). `get_agent_group { session_id }` returns the root, the latest
  100 board posts and those links.
- **Desktop live graph.** "Group" in the agents strip opens a panel above it: the tree as a graph
  (one row per member, its state and cost; edges carry message and report counts and light up for
  ten seconds after traffic; teammate-to-teammate messages are dashed side edges), the group's total
  cost, the latest activity in words (the graph's text alternative) and the board. Links arrive
  live; the board reloads when someone posts.
- **Per-agent worktrees:** [AGENT_WORKTREES_PLAN.md](AGENT_WORKTREES_PLAN.md).
- **Not here:** cross-machine agents (SSH) are another plan's.

Where it differs from the first sketch: the "shared tree workspace" is a board of short posts,
not a shared folder (agents that need files share them through the repository or their worktrees);
links are not persisted (the transcripts are the record).

Tests: `agent_worktrees::the_group_shares_a_board_and_its_links_are_recorded`,
`agent_worktrees::the_manager_disposition_changes_only_the_roots_system_prompt`, the profiles in
`agents::`, `prompt.rs` unit tests, and the desktop's `worktrees.test.tsx` (graph, activity, board,
the header toggles).

## Tests

- Nesting within the depth cap; refused at it.
- The tree-wide running cap holds across concurrent spawns from different parents.
- A peer message reaches a sibling with the teammate header; an id outside the tree is refused.
- `agent_read` with no id returns the whole tree; the root can stop a grandchild; an agent cannot
  stop a session outside its own subtree.
