# Subagents as child sessions

Status: approved 2026-11-01. Phases 1 and 2 (daemon, tools) are implemented
(`crates/codado-daemon/src/agents.rs`, `crates/codado-tools/src/agents.rs` and `task.rs`); the
in-memory subagent runner (`subagent.rs`, `SubagentRegistry`) is gone. Phase 3 (desktop) is being
built. Where the implementation had to differ from the first draft, this document was updated and
the change is marked "(implementation note)".

## Why

Today a foreground subagent runs inside the parent's `task` tool call: the parent's step stays
open until the agent finishes, and user messages (even steering, Ctrl+Enter) are only delivered
between steps (`turn.rs`, `deliver(|q| q.delivery == Delivery::Steer)` after each step). The user
cannot reach the session while its agents work. Background agents (`background: true`) live in
memory only (a daemon restart or upgrade loses them), their report waits in the parent's queue
until the user types, and the parent can neither look at them nor talk to them.

## Goals

1. Starting an agent never blocks the session; the user can always talk to it.
2. The session can read its agents (status, current tool, new messages, final report).
3. The session can talk to its agents (steer a running one, continue a finished one).
4. The user can open any agent, read its transcript, chat with it, answer its prompts, stop it.
5. Agents survive daemon restarts and upgrades.
6. An agent is never more permissive than its parent.

Non-goals for now: agents on other machines (SSH), cross-session orchestration (that is the
orchestrator module's job), per-agent git worktrees (phase 4).

## Model: an agent is a child session

An agent is an ordinary session (own actor, own turn loop, persistence, resume, queue, steer,
abort, permission prompts, usage) with:

- `Session.parent_id = Some(<parent session id>)` (the field already exists end to end:
  core model, `create_session`, store, desktop schema; nothing uses it yet);
- `Session.meta["agent"]` (`AGENT_META_KEY = "agent"`, daemon-owned, kept by `merge_meta` like
  `compaction` and `watch`):

```json
{
  "kind": "explore",            // "explore" | "general"
  "description": "Find where retries are configured",
  "spawned_by": "model",        // "model" (task tool) | "user" (a client)
  "parent_call_id": "call_…",   // the parent's task call that started it (null for "user")
  "depth": 1,                   // 1 = child of a top-level session
  "reported_seq": 7             // last message seq whose outcome reached the parent (null: none)
}
```

Its state is the session's own `status` (`running`, `awaiting_permission`, `idle`, `error`,
`interrupted`), and its activity line is the existing `session_activity` event. The title is the
description.

The agent's id is its session id (`ses_…`): `task` returns it, `agent_*` take it, and clients open
it as a session. (Implementation note: the first draft wrote `ag_…`; there is no separate agent id.)

Defaults at spawn:
- `cwd` = the parent's cwd;
- `model` and `effort` = the parent's current ones (an optional `model` argument may override,
  checked like `set_model`);
- `permission_mode` = the parent's current mode, for both kinds. Strictness order: `read_only`
  (strictest) < `ask_writes` < `accept_edits` < `auto`. Later mode changes on the parent do not
  loosen a child; tightening the parent tightens its agents (all of them, running or not; recheck
  happens per call anyway, `turn::recheck_call`). A client may still set an agent's mode itself
  (`set_permission_mode` on the child): that is the user's own choice.

  (Implementation note: the first draft capped `explore` at `read_only` mode. That is looser than
  the parent in one case and needlessly strict in another: in `read_only` mode
  `[permissions] network = "allow"` lets `webfetch`/`web_search` run without asking, so an explore
  agent of an `ask_writes` parent would fetch hosts its parent must ask about; and an `auto`
  parent's explore agents would stop to ask about every host. An `explore` agent is read-only by
  its tool profile instead: it has no tool that changes anything, whatever its mode. Same mode,
  fewer tools: never looser than the parent.)

### What an agent's model sees

`SYSTEM_PROMPT` stays static (its pinned hash keeps provider prefix caching). The agent's role goes
in its first user message, delivered with origin `session:<parent id>`:

```
<agent_brief kind="explore" parent="<parent title>">
You are an `explore` agent started by another codado session. You have a fresh context: everything
you need is below. Work with your tools, then end with a concise report (findings, exact paths and
line numbers, what you changed and verified). Your final message is your report; the parent can
also read your progress and may send you messages while you work.
</agent_brief>

<the task prompt>
```

(`general` gets the same with "complete the task end to end and verify it".)

### Tools per agent

A session's tool set is a *profile* chosen once at creation and fixed for its lifetime (specs are
precomputed per profile so the request prefix stays byte-stable):

| Profile | Tools |
|---|---|
| `full` (top-level sessions) | every tool |
| `general` agent | every tool; the agent tools (`task`, `agent_*`) only while `depth < limits.max_agent_depth` |
| `explore` agent | read-only tools only, plus `ask_user`; never `task`/`agent_*` |

`todo` stays available to agents (it is per session now). `ask_user` works in agents: the question
appears in the agent's own session and in the needs-you tray (`ask_user` is a `Mutating` tool only
so it never runs beside other calls; explore agents keep it). A `meta.agent` the daemon cannot
read gets the `explore` profile (the most restrictive). Profiles are computed once per daemon from
the tool registry (`agents::Profiles`); the turn looks calls up in the session's profile only, so
an `explore` agent naming `write` gets "unknown tool".

## Tools the parent gets

All live in `codado-tools` and reach the daemon through the existing `SubagentRunner` trait (in
`ctx.rs`), extended with one method per tool (`read_agent`, `send_agent`, `wait_agents`,
`stop_agent`; they default to an error for runners that only start agents). Names and aliases go
through `turn::canonical_tool_name`. All five are `ReadOnly` for the permission layer (they change
no file; whatever an agent does is judged in its own session) and target no paths. A session whose
profile has none of them gets no runner (`ToolCtx.subagent = None`).

### `task` (start an agent)

`{ prompt, description?, kind?: "explore"|"general" (default "general"), wait?: bool (default false), model?, context?: "none"|"summary" (default "none") }`

Starts a child session and returns at once:

```
Started agent ses_… (`<description>`, explore). It runs on its own; its report reaches this session
when it finishes. Use agent_read to check on it, agent_send to give it more instructions,
agent_wait to wait for it, agent_stop to stop it.
```

metadata: `{ agent_id, kind, description, background: true }` (`background: false` with `wait`,
plus `wait: { outcome, agents }`, see `agent_wait`).

`wait: true` = start + `agent_wait` for that agent (interruptible, see below; at most 30 minutes),
returning its report as today's foreground `task` did. The wait is registered before the agent's
brief is sent, so even an agent that finishes at once reports to it. Old arguments keep working:
`background: false` maps to `wait: true`; `session_id` (alias `agent_id`) of an existing agent maps
to `agent_send` (continue it); `agent` is an alias of `kind`. `model` must be `provider/model` and
its provider configured.

`context: "summary"` starts the agent with its lead's conversation so far instead of a blank
context. The brief then carries a `<parent_context>` block between the role and the task, marked
as background written by a summarizer. The summary is made like a compaction's (the same
summarizer, the lead's last checkpoint plus what came after it, the deterministic state block),
but the lead's own context is left as it is. Rules:

- It covers the messages before the one holding the `task` call.
- The lead's last checkpoint is reused as it is when nothing was said since.
- One summary per lead is cached (`Agents::context_slot`), keyed by what it covers (last seq,
  messages in context, compactions). Agents started in the same step wait for the first one's
  summary instead of making their own.
- The summarizer's usage is counted on the lead's message whose call made it.
- A failed summarizer gives the simpler checkpoint built from the messages.
- The metadata gains `context: "summary"`.

It takes a while, so the tool description says to use it only when the user asks for it or the
task depends on much of what the conversation established.

At most `limits.max_subagents` agents of the session's tree run at once (default 32). One that the
lead starts beyond it is created and waits in line: its first turn begins when another ends, first
come first served, also after a daemon restart (agents that had begun go first). A finished agent
given more to do (`agent_send`) does not wait in line, so for a while there can be a few more. A provider that
answers 429 or is away is waited for from an agent's first request on, if it has answered its lead. An agent's own `task` call beyond it is refused (the
error says to wait for one or stop one): the caller keeps its place while it waits, so a full group
could otherwise wait for itself. Spawns of one tree are serialized. Also refused at
`limits.max_agent_depth`.

### `agent_read`

`{ agent_id?, since?: cursor, limit?: number (default 20 messages) }`

Without `agent_id`: one line per agent of this session (id, description, kind, status, current
tool, tokens, cost, age). With it: status, current activity, cost, and the agent's messages after
`since` rendered compactly (assistant text, one line per tool call with its result state, user
messages), newest last, plus `next` (the cursor to pass next time). When the agent has finished,
its final report is included (its first 8 000 characters). Reading a finished agent's
report marks it reported (no duplicate report message, see below). A message still being written
is shown again by the next read (`next` stops before it). metadata: `{ agent_id, status, next,
finished }`.

### `agent_send`

`{ agent_id, message, delivery?: "steer"|"queue" (default "steer") }`

Sends `message` to the agent as a user message with origin `session:<parent id>`: steered into its
running turn, or starting a new turn when it is idle (continuing a finished agent). Refused for an
agent that is not this session's.

### `agent_wait`

`{ agent_ids?: [id], until?: "any"|"all" (default "all"), timeout_secs? (default 600, max 1800) }`

Default `agent_ids` = every running agent of this session. Returns when the condition is met
(with each agent's status and the reports of those that finished), on timeout (with their current
status; they keep running), or **as soon as the user sends this session a message**: then it returns
"The user sent a message (below); your agents keep running." and the turn delivers every pending
user message at the step boundary, steered or queued alike (so a queued message cannot be stuck
behind a 30-minute wait). A message already queued when the wait starts ends it at once. "User"
here is any input that is not a daemon note (a parent's message to its agent counts). The signal
is a counter on the running turn (`TurnCtl::input`, bumped by the actor's `Send`), and
`TurnCtl::deliver_all_next` makes the next step boundary deliver everything. A daemon handoff ends
the wait too ("the daemon is restarting; your agents keep running"); a user abort ends it as
aborted, and any report it had received goes to the session's queue. metadata: `{ outcome:
"done"|"timeout"|"user_message"|"daemon_stopping", agents: [{ agent_id, finished, reported }] }`.

### `agent_stop`

`{ agent_id }` aborts the agent's running turn (its queue is handed back to nobody: dropped) and
returns once it has ended. The stopped agent's report reaches the parent like any report (as a
note, without waking it).

### `agent_manage`

`{ agent_id | agent_ids | all: "finished", action: "clear" | "compact" | "archive" | "unarchive" }`
tidies the caller's own agents (anywhere in its subtree, like `agent_stop`) so they can be reused or
put away: one, several, or every finished one per call (see "Batches" below). Read-only for
permissions: nothing is lost.

- `clear`: `discard_messages` from its first message still in context (`from_here`): its whole
  conversation leaves its context, flagged as removed, and the user can restore it. The next
  `agent_send` gives it a fresh task with its tools and settings intact.
- `compact`: `compact_session` on it; the summary replaces its conversation in context.
- `archive` / `unarchive`: `archive_session` on it (with the agents below it).

`clear` and `compact` are refused while the agent runs (stop it or wait first).

### `agent_delete`

`{ agent_id | agent_ids | all: "finished" }` deletes the caller's own agents and every agent below
them for good (`delete_session`; the store purges them in the background). `ToolKind::Mutating`: it
asks in the ask modes, once for the batch ("Delete 3 agents for good", "Delete all your finished
agents for good"), is allowed in `Auto`, and refused in read-only mode. A named running agent is
stopped first.

### Batches

`agent_manage` and `agent_delete` take one agent (`agent_id`), several (`agent_ids`, up to 1000;
a comma-separated string works too), or `all: "finished"`. A lead with hundreds of finished agents
cleans up in one call instead of one call per agent (and does not go looking for another way, such
as codado's database: a shell command that reaches it asks in the ask modes and is refused in
`Auto`, see `permissions.rs`).

- `all: "finished"` is every agent below the caller that is finished with nothing running below
  it: deleting or archiving one takes its agents along, so one with a running agent below stays.
  A running agent always has a live actor, so the others need no loading.
- Deleting and archiving act on the top of each branch only (`AgentRunner::topmost`).
- Ids that are not the caller's own, or the caller itself, are reported, not acted on; the rest
  still go ahead. A cancelled turn stops between agents and reports what is left.
- `compact` takes at most 20 agents per call: one summarizer request each.
- The answer lists up to 20 agents and counts the rest; the metadata carries every id.

Steering the model to it. Asked to clean up, a model (DeepSeek) still went to codado's database
first, because it did not trust the tool to "delete only finished roots and never the current
session". Three nudges answer that:

- The `agent_delete` and `agent_manage` descriptions (and `all`'s) say it outright: `all:
  "finished"` never touches the calling session, leaves running agents (and any with a running one
  below) alone, and works out the branches itself, so it needs no list of ids and no look at
  codado's files.
- Denying the codado-data shell guard's prompt (`permissions::CODADO_DATA_NOTE`, recognized exactly
  by `is_codado_data_guard`) gives the model `CODADO_DATA_DENIED_HINT` after "Permission denied by
  the user.": what to use instead. A plain deny still stops the turn as usual.
- `agent_read`'s overview of the group says, from 5 finished agents of the caller's own
  (`CLEANUP_HINT_AT`), how many have finished and that `agent_delete { all: "finished" }` removes them
  in one call "when they are no longer needed" (neutral: the session may still need them).

## Reports and waking the parent

When an agent's turn ends (`idle`, `error`, `stopped`) with no input left, and its last message
seq is after `reported_seq`, the daemon reports to the parent exactly once:

- if the parent's turn is in an `agent_wait` that covers the agent, the wait returns with the
  report (and marks it reported);
- otherwise the report is queued in the parent as a message from `subagent:<agent id>` (daemon
  note, data from another agent): status, cost, the agent's final text (its first 4 000 chars),
  and "use agent_read <id> for the full transcript".

**Nothing is lost to a cap.** A report longer than a note shows is saved whole where it is claimed,
before anyone receives it: `<data>/outputs/<parent>/agent-<id>-report-<seq>.md`, the parent's
saved-output folder, which `read` opens in every permission mode (reading saved output is exempt
from the data-folder protection; writing is not) and which is removed with the parent. The note,
`agent_read` and `agent_wait` name that file first, then show the start, so a view that is
shortened again for the context still says where the rest is. `agent_read` does the same for the
messages it shortens (`agent-<id>-messages-<first>-<last>-<chars>.md`, in the reader's folder). An
`explore` agent and a read-only lead cannot write a file, so this is how long findings reach the
lead in full.

**Wake:** a queued report starts a parent turn when the parent is idle, the agent was
`spawned_by: "model"`, and the parent's wake budget allows it: `limits.agent_wakes` (default 200)
report-started turns per user message (the counter resets when a user message arrives; stored in
the parent's meta so a restart does not reset it). Out of budget, the report waits like a
normal note and the parent says so in a notice. The budget is a loop bound, not a work bound: a
report that arrives while a turn runs is steered into that turn, so a large orchestration spends
one wake per batch of reports; the default leaves room for a big run to keep the parent waking on
its own, and a session that needs more can raise the value in `config.toml`.

(Implementation notes.) Who delivers a report is decided by `reported_seq` under the agent's own
lock (`agents::claim`): the agent's turn end, a wait, or a read; exactly one of them gets it. The
counter lives in the parent's `meta.agent_wakes` (`{"used": n}`, daemon-owned like `meta.agent`:
`set_meta` can neither change nor add either key, `edit_meta` refuses them). It resets on a
message from the user or from another session (an agent's parent). A report that arrives while
the parent's turn runs is steered into it; if that turn ends before taking it, the report wakes the
parent then (within the budget). A report of a stopped agent never wakes (the stop came from the
user or from the parent itself). When the daemon is stopping, a finished agent's report is left to
the next daemon, which delivers reports still due when it starts (`agents::report_pending`).

## Lifecycle

- **Stop on the parent** stops its running agents too (one kill switch, also when the parent is
  idle); each agent can also be stopped on its own, and its own Stop cascades further down.
- **Deleting the parent** deletes its agents (and their blobs, outputs) after the parent
  (`session_deleted` of the parent comes first). Agents whose parent is gone when the daemon
  starts (it stopped in between) are deleted then.
- **Daemon stop / upgrade:** agents are sessions: they are persisted and resumed by the next
  daemon like any session (`resume_on_start`). The "background subagent lost" note goes away. The
  index of who is whose agent is rebuilt from the store at start. Agents are no longer listed as
  background jobs (`list_jobs`, `kill_job`); clients list them with `list_sessions`.
- **Stop:** stopping a session stops its whole subtree of agents (one kill switch; Esc). Since
  2026-12-01 the Stop button asks while agents run: `abort { keep_agents: true }` stops only the
  session, its agents keep working and their reports wait for the user's next message.
- **Limits:** `limits.max_subagents` (running agents per session tree, default 32; the lead's extra agents wait in line),
  `limits.max_agent_depth` (default 1: agents cannot start agents), `limits.agent_wakes`
  (default 64). The parent's cost shown to users includes its agents (clients sum
  `usage.cost_usd` over the session and its children).
- **Files:** every agent has its own read/write tracking (`FileTimes` per session already), so a
  stale view in one agent cannot silently overwrite another's edit.

## Protocol and clients

No new commands: clients drive agents with the session commands they already use
(`get_session`, `send_message`, `abort`, `respond_permission`, `delete_session`) on the child's id.

- `list_sessions` returns children too (with `parent_id`); clients nest them.
- `Session.meta.agent` is parsed by clients like `meta.compaction` and `meta.watch`.
- `create_session` with `parent_id` from a client stays allowed (forks); such sessions have no
  `meta.agent` unless the daemon set it, and are not agents.
- The `task` tool's metadata carries `agent_id`; desktop tool cards link to the agent.

## Desktop (phase 3)

- **Agents strip** in a session that has agents: one chip per child (status dot, description,
  current tool from `session_activity`, tokens/cost, elapsed); click opens the agent (tab, or split
  with the modifier the app already uses); a menu has Open, Stop.
- **Sidebar:** agents nested under their parent (folded into one line, open on click), with
  the usual status line.
- **Agent session view:** a banner "Agent of <parent title> · explore" with a link back; the
  composer sends to the agent (origin user); everything else is a normal session.
- **Needs-you tray:** an agent's permission prompts and questions, labelled with the agent's
  description and a link to it.
- **Tool cards:** `task` / `agent_*` cards show the agent's live status and link to it.
- **Cost:** the parent header shows its cost including agents ("$0.42 incl. agents").

## Phases

1. **Daemon (done):** child-session agents; non-blocking `task`; brief message; tool profiles;
   permission cap; reports exactly once; wake with budget; Stop/delete cascade; restart survival.
   Remove the in-memory runner and registry (keep reading old `task` parts: their metadata has
   `session_id`, rendered as before).
2. **Tools (done):** `agent_read`, `agent_send`, `agent_wait` (interruptible by user messages),
   `agent_stop`; `task { wait: true }` on top of them; system prompt line about `task` updated
   (update the pinned hash test).
3. **Desktop:** everything in the Desktop section; protocol types for `meta.agent`.
4. **Later:** optional git worktree per `general` agent (built:
   [AGENT_WORKTREES_PLAN.md](AGENT_WORKTREES_PLAN.md)); `max_agent_depth > 1` for orchestrator
   sessions (built: [CONNECTED_AGENTS_PLAN.md](CONNECTED_AGENTS_PLAN.md)); per-agent cost budgets.

## Tests

Daemon integration tests (scripted `FakeProvider`, `crates/codado-daemon/tests/it/agents.rs`; the
provider routes scripts per session with `push_for(session_is(..) | agent_with(..))` and waits for
scripts pushed later, since an agent's id exists only once it does):
- `task` returns at once; the parent's turn continues and ends while the agent runs;
- a user message reaches the parent while its agent runs (it starts or steers a parent turn);
- `agent_wait` returns early when the user sends a message, and the message is delivered;
- `agent_send` steers a running agent; continuing a finished agent starts its turn;
- the report reaches the parent exactly once (via a wait, a read, or a message) and wakes an idle
  parent, respecting `limits.agent_wakes`;
- `explore` agents are read-only and cannot start agents; depth limit; mode never looser than
  the parent;
- Stop on the parent stops its agents; deleting the parent deletes them;
- a daemon restart resumes a running agent and still reports it once.

Desktop unit tests: nesting, strip, banner, tray labels, cost sum; protocol fixtures regenerated
(`CODADO_WRITE_PROTOCOL_FIXTURES=1 cargo test -p codado-core --test it protocol_fixtures::`).
