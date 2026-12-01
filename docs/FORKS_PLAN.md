# Forks, rewind and removing messages from context

Status: built (2026-11-04). The user asked for: fork any message, send a different message
with the context before it, older chats included, and a way to delete messages from context so a
fork is sometimes not needed.

## What the user can do

| Action | Where | Result |
|---|---|---|
| **Edit a message** | pencil on any of their messages | The bubble turns into an editor (text and attachments). Two ways to send: **Send in a fork** (new session, this one untouched) or **Rewind and send** (same session). |
| **Fork** | fork icon on a message, or on a finished answer | New session with the context up to that point, opened with the message in its composer (nothing sent). On an answer the fork keeps that answer. |
| **Fork session** | sidebar menu, palette, `/fork` | Same, with the whole chat. |
| **Rewind to here** | message menu, `/rewind` (last turn) | This message and everything after it leave the context. The text goes back to the composer. |
| **Remove from context** | message menu | The whole turn leaves the context; the turns after it stay. |
| **Remove an answer** | ⋯ on the answer's footer | The model's part of the turn (its text, tool calls and their results) leaves the context; your message stays. The same menu removes the whole turn. Added 2026-12-01. |
| **Restore** | the "Removed" row | Everything that action removed comes back. |
| **Delete for good** | the "Removed" row | The text, tool output and attachments are erased from disk and from search. Only the spend stays. Cannot be undone, so it asks first. |

Removing is undoable and instant, so it does not ask, with one exception below (a summarized part).

## Decisions and why

**Forks are sessions, not branches inside a session.** A session is one actor with one straight
history; a tree inside it would touch the converter, compaction, resume and every client. A session
also gives forks everything for free: they run in parallel, have their own model, and keep working
if the source is deleted. Lineage is `parent_id` (already defined as "a fork" when `meta.agent` is
absent) plus `meta.fork`.

**One primitive for rewind and remove.** Both set `Message.discarded`, which the converter, compaction
and resume already honour. A new `Message.removed_at` tells them apart from `retry_turn`'s failed
attempts and groups what one action removed, so one Restore brings it all back.

**Older chats need no migration.** A fork is built from the stored rows through the session's actor
(loaded on demand), so sessions from any older daemon work, including inline checkpoints and old
`task` parts.

**Files are not rewound.** Rewinding only changes what the model remembers. So the files changed in
the removed part are listed for the user, and the model gets a one-time note about them (queued as a
daemon note, which never starts a turn), or it would trust a stale memory of those files. Restoring
withdraws the note. File rewind is a later feature (see the end).

## What a fork copies

| Thing | Handling |
|---|---|
| Messages | New ids, seq renumbered from 0, discarded and erased rows left out, `client_msg_id` dropped, `created_at` kept. One atomic store op, so a crash leaves no half fork. |
| `usage` on copies | **Dropped.** The spend summary sums `messages.usage` of every row, so a copy would count the money twice. Totals in the fork start at zero. |
| Unfinished tool calls | Closed as aborted (`resume::fix_messages`). A message still being written cannot be a fork point. |
| Attachments, blobs | Shared (`SHARE_ATTACHMENT`, GC scans parts and session JSON), so deleting the source keeps them. |
| Search index | Copied messages are indexed; the fork is a session of its own. |
| Compaction | Fork point inside the kept part: state copied with `first_kept_seq` remapped, same checkpoint blob. Fork point before it: no compaction state, since the raw rows exist; auto-compaction runs on the next send if it is too big. |
| Todos | Rebuilt from the last `todo` call in the copied part. |
| `meta` | Only `context` (byte-identical, so the provider's prefix cache still hits), `permission_rules`, `compaction`, `fork`. Never `watch`, `agent`, `agent_wakes`. |
| Agents and jobs | Not copied. Old `task` parts stay as history; `agent_read` refuses their ids. |
| Agent as source | Allowed; the fork is a plain session with the full tool set and the agent's mode. |
| Model, effort, mode, cwd, group, tags | Inherited; `model` and `effort` can be overridden. |
| While the source runs | Allowed for any finished point. |

## What removing does

- **Idle only**, like `retry_turn` and `compact_session`: the desktop offers "Stop and rewind".
- **Turn scope** uses `converter::starts_turn`/`ends_turn`, so a turn goes as a whole and history keeps
  its shape. A steering message alone can be removed too.
- **`from_here` scope** cuts at the message; a cut inside a turn leaves a valid history (the finished
  tool steps stay, and the next user message follows them).
- **Part of the chat that was summarized**: removing it, or restoring into it, means the summary no
  longer matches. The daemon refuses unless `allow_summary_reset` is set; the desktop asks first, then
  the compaction state is dropped and the next send summarizes again from the raw rows. Restore does
  not bring the old summary back; a new one is built when needed.
- **Context numbers** are re-estimated at once. `last_context_tokens` would otherwise stay high and
  trigger a needless compaction (`maybe_auto_compact` takes the max with its estimate).
- **Spend stays**: the money was spent. Erasing keeps the header (`usage`) and removes the parts.
- **Agents** started by a removed `task` call are stopped, and their reports never reach the parent.
- **Prefix cache**: a rewind keeps it, removing from the middle loses it for later turns.
- **Status** goes back to idle, and `session.queued` must have no user message.

## Protocol

```
fork_session      { session_id, message_id, position: "before"|"after", title?, model?, effort? }
                  -> { session, draft?: { text, attachments }, changed_files, copied_messages }
discard_messages  { session_id, message_id, scope: "turn"|"from_here"|"answer", allow_summary_reset? }
                  -> { message_ids, removed_at, changed_files, summary_reset, draft?, context_tokens }
restore_messages  { session_id, message_ids, allow_summary_reset? } -> { message_ids, summary_reset, context_tokens }
erase_messages    { session_id, message_ids } -> { message_ids }

events: messages_restored { session_id, message_ids }
        messages_erased   { session_id, message_ids }
        messages_discarded gets an optional removed_at
```

All are optional commands for the desktop, so the buttons hide against an older running daemon.

`invalid` errors: running or compacting session; a message that is not finished; a summary reset
that was not allowed; erasing a message that was not removed first.

`Session.meta.fork = { from_session, from_message, from_seq, position, forked_at, changed_files }`.

## Surfaces

- **Desktop**: hover toolbar on user messages (Copy, Edit, Fork, menu with Rewind and Remove), inline
  editor, fork action on the turn footer, "Removed" row (Restore, Delete for good, peek), fork banner
  at the top of a fork, "2 forks" chip at the fork point, sidebar and palette entries, `/fork` and
  `/rewind`.
- **TUI**: removed messages hidden, `/fork` and `/rewind`.
- **CLI**: `codado fork <session> [--message <id>] [--after] [--title <t>]`.

## Tests

- Store: atomic insert of a session with its messages, erase keeps usage and frees blobs.
- Daemon (`tests/it/forks.rs`): copy rules above one by one, spend not doubled, older-style session
  (inline checkpoint, no `finished_at`), fork after restart, source deleted, removal then send (what
  the provider receives), restore, summary reset, agents stopped, note queued and withdrawn.
- Core: protocol fixtures, `COMMAND_COUNT`.
- Desktop: rows, editor, actions, removed row, banner; the mock daemon implements the commands; one
  live e2e through the real daemon.

## Later, not in this build

- **File checkpoints**: pre-image blobs per turn from `edit`/`write`, offered as "also undo file changes"
  on rewind. New sessions only; shell changes cannot be known.
- **Git worktree per fork**: real isolation for parallel forks.
- **Hide one tool output** from context without removing its turn.
