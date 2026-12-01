# Connected agents — a session and its agents as one working group

Status: phase 1 built and tested (2026-11-11). Phase 2 is the next step.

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

## Phase 2 — later

- A "manager" disposition for the root (guidance to orchestrate and rarely interrupt the user).
- A shared tree workspace: a blackboard every member can read and append for broadcast coordination.
- Desktop: the tree as a live graph — who is talking to whom, per-tree cost, link activity.
- Cross-machine agents (SSH), per-agent worktrees.

## Tests

- Nesting within the depth cap; refused at it.
- The tree-wide running cap holds across concurrent spawns from different parents.
- A peer message reaches a sibling with the teammate header; an id outside the tree is refused.
- `agent_read` with no id returns the whole tree; the root can stop a grandchild; an agent cannot
  stop a session outside its own subtree.
