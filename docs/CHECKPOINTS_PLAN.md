# File checkpoints: rewinding the agent's file edits

Status: built (2026-12-14). The user asked for: undo the agent's file edits, rewinding the files to
how they were before any message of a session, like Claude Code's rewind. Removing messages
(docs/FORKS_PLAN.md) only changes what the model remembers; until now nothing but git rolled back
the files, which matters most in Auto mode, where nothing asks before a write.

## What the user can do

| Action | Where | Result |
|---|---|---|
| **Rewind files to here** | menu of one of your messages (desktop), `/rewind files` (TUI) | A preview lists every file the agent and its agents changed from that message on, with a diff each. Applying puts them back as they were just before the message. The conversation is untouched. |
| **Rewind conversation and files** | same menu | The same, and the message and everything after it leave the context (the existing "Rewind to here"). The message goes back to the composer. |
| **Undo the rewind** | the notice after a rewind, the message menu, `/rewind undo` | The files the rewind changed go back to how they were just before it. |

Nothing changes until the user applies the preview. A rewind runs on an idle session only, while
none of its agents runs (an agent could write a file the rewind is restoring) and while no
background job (`shell` with `background`) of the session or its agents runs: a job outlives the
turn that started it and could change a file being restored. The refusal names the jobs.

## Decisions and why

**The tools record, the daemon keeps.** `write` and `edit` already read a file's whole content
before they change it (to keep its encoding and line endings) and hold the path lock while they
write. They hand that content and the bytes they wrote to a `FileHistory` hook in `ToolCtx`, once
the write succeeded; the daemon stores it. So what is recorded is exactly what the tool replaced,
with no second read that a concurrent change could slip into. A change that did not happen (an
error, a write of identical content) records nothing.

**Every change keeps its prior content.** Content goes into the existing content-addressed blob
store, so identical content is stored once however often it recurs (edit loops that come back to the
same text, several sessions on one file). Keeping only the first change per message would be
smaller, but an agent's changes are selected by time (below), and any change can then be the first
one a rewind needs.

**Which changes a rewind covers.** For the session itself: the changes made by calls in the target
message and every later one (by `seq`, exact). For its agents (child sessions with `meta.agent`, at
any depth): the changes made at or after the target message's time. "Rewind files to here" means
"as the files were when I sent this", and agents keep working in the background while the lead
talks to the user. Forks are not agents: a fork's own changes are its own, and a fork does not
reach into its source's changes.

**Per file, a plan.** The changes a rewind covers are ordered by when they were recorded. For each
path, the *target* is the prior content of the earliest change (or "did not exist": the rewind
deletes the file), and the *expected* content is what the latest change wrote. The file on disk
decides the state:

| State | When | Applying |
|---|---|---|
| `ready` | the file is exactly what the agent left (content hash) | restores the target (or deletes the file) |
| `conflict` | it changed since the agent's last change: the user, an editor, a formatter, a command | **kept** unless the user chooses to overwrite it, file by file |
| `unchanged` | it already is the target | nothing |
| `unavailable` | the prior content was not kept (too large, over the session budget, expired, erased with its message, its recording failed), or the path is now a link, a hard link (more than one name) or not a regular file, is larger than `max_file_mb`, or its folder now leads elsewhere | nothing; says why |

A file that someone else changed *between* two of the agent's changes (the prior content of a change
differs from what the change before it wrote) is flagged `changed_between`: rewinding it also undoes
that other change. The preview says so.

**Never clobber silently.** Conflicts are listed with a diff from what is on disk to what the rewind
would write, and they are kept unless the request names them in `overwrite`. Apply computes the plan
again: a file that became a conflict after the preview is kept and reported, never overwritten.
Applying holds the tools' per-path lock (`codado_tools::lock_path`, the one `write` and `edit` take)
from evaluating a file to writing it, and right before writing checks the file again (folder, link,
regular file, one name, size, and the same content the plan saw; otherwise it is reported as
failed). The content goes to a new file in the same folder that is renamed over the path, so the
write never goes through a link that appeared meanwhile; a file restored over keeps its
permissions (on Unix its mode). A file the rewind recreates (it was gone) gets the default
permissions: the mode a file had is not recorded. On Windows the renamed file takes the folder's
inherited permissions, not explicit ones the old file may have had.

**A rewind is a change too.** Before writing a file, the rewind records the file's current content
like a tool change (`tool = "rewind"`, grouped by a `rewind_id`), with the `seq` of the session's
last message, so a later rewind to that message or an earlier one sees it (and one to a message sent
after the rewind does not), and undoing a rewind is the same plan over that
rewind's own changes: their prior content is the target, what the rewind wrote is the expected
content, and anything changed since is a conflict again. The last rewinds are listed in
`Session.meta.file_rewinds` (at most 20), which is how clients offer the undo.

**Links and moved folders.** A change records the real (canonical) folder of the file. At rewind
time a path that is now a symbolic link, or whose folder now resolves somewhere else, is
`unavailable`: an agent could otherwise plant a link so the rewind writes old content into another
file. So is a file with more than one name (a hard link: writing it would change the other names
too) and anything but a regular file (a pipe would block the session). The checks are made on the
open file, so a link swapped in after the first look is noticed (Unix: opened without following a
link and without waiting on a pipe; Windows: compared with the file the path itself names). A file
larger than `max_file_mb` is not read at all, and is `unavailable` too: the rewind could not keep
it for its undo. Network paths are never recorded (the tools refuse them).

**The `shell` tool is not covered.** A command can change any file; codado does not know which, or
what they held before. Options weighed:
- Snapshotting the git working tree around each command means running `git status` (and reading
  every changed file) before and after every command. `git status` runs filters named in the
  repository's own configuration, which codado only does in `[git] trusted_dirs`; it costs a walk of
  the tree per command; and it would still miss ignored and untracked-then-deleted files and
  everything outside the repository. It would promise more than it can keep.
- A walk of the working directory (mtime and size) per command could only *list* changed files, not
  restore them, at the price of a full walk per command.
So the rewind says plainly that files changed by commands are not restored, and does what is cheap
and true: the preview lists the commands that ran in the rewound range (the lead's and its agents'),
and a file the agent changed with `write`/`edit` that a command changed afterwards shows up as a
`conflict` through its content hash, so a command's change to such a file is never overwritten
unasked.

**Folders.** A rewind deletes a file the agent created; a folder the tool created for it stays (it may
hold other files by then). The preview's delete count makes this visible.

**What the model learns.** After a rewind the session's read-before-edit tracking (`FileTimes`)
forgets every rewound path in the session and its agents, so the model must read a file again before
it edits it. If the conversation continues, a daemon note (queued, it never starts a turn) tells the
model which files were rewound to the state before which message, and which were not (kept by the
user's choice, unavailable, changed by commands). Undoing a rewind withdraws that note if the model
has not seen it yet, and queues its own. With "Rewind conversation and files" the removed messages
are out of the context, so the note names only what is *not* as the model last saw it: the kept and
unavailable files, and the commands.

## Limits and retention

`[checkpoints]` in config.toml:

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Record changes. Off: nothing is recorded; earlier records stay usable. |
| `max_file_mb` | `8` | Prior content larger than this is not kept (the change is recorded, its state is `unavailable`). A file larger than this at rewind time is not read and stays as it is (`unavailable`). |
| `session_budget_mb` | `256` | Kept prior content per session. Over it, the oldest records lose their content first (recent work is what one undoes). |
| `keep_days` | `30` | Records older than this are dropped by the daily housekeeping. The latest of them per file and session stays as a stub (`expired`: no content, no digest), so a rewind that reaches back that far shows the file `unavailable` instead of taking a later change for the first. |

Binary files are kept like text (blobs are bytes); the preview shows no diff for them, only sizes.

Records go with their session: `delete_session` purges them in its background rounds (and their
blobs once nothing else names them), `erase_messages` drops the content the records of the erased
messages kept (the records stay, marked `erased`, so a rewind past those messages shows their files
`unavailable` rather than restoring a later version), and the blob sweep counts them as references
so it never deletes kept content.

**What is kept, plainly.** The prior content is the whole file as it was before each `write` and
`edit`, whatever the file: files outside the workspace the user approved and secret files such as
`.env` are kept like any other, as plain (unencrypted) blobs in the data folder, for up to
`keep_days` (30 days by default). `session_budget_mb` is per session, and every agent is a session
of its own with its own budget: there is no cap across sessions. `erase_messages` drops the content
kept for the erased messages' changes, not what those messages wrote: that stays on disk, and is
kept as the prior content of any later change to the same file (a later edit, or a rewind).

## Storage

The table is created with `CREATE TABLE IF NOT EXISTS` when the store opens, outside the numbered
migrations: the schema version stays 2, so an older daemon still opens the database (it ignores the
table, and the blob sweep of a daemon that does not know it could delete kept content, which only
makes those changes `unavailable`).

```sql
CREATE TABLE file_changes (
    id          INTEGER PRIMARY KEY,    -- the order changes were recorded in
    session_id  TEXT NOT NULL,
    message_id  TEXT,                   -- NULL for a rewind's own changes
    seq         INTEGER NOT NULL,       -- the message's seq (a rewind: the session's next seq)
    call_id     TEXT,
    tool        TEXT NOT NULL,          -- write | edit | rewind
    rewind_id   TEXT,
    path        TEXT NOT NULL,
    real_parent TEXT,                   -- the folder, resolved, when the change was made
    created_at  INTEGER NOT NULL,
    before_sha  TEXT,                   -- sha256 of the prior content; NULL: there was no file
    before_size INTEGER NOT NULL DEFAULT 0,
    blob        TEXT,                   -- the blob holding it; NULL: not kept (see `dropped`)
    dropped     TEXT,                   -- why not: too_large | budget | expired | erased | error
    after_sha   TEXT                    -- sha256 of what the change wrote; NULL: it deleted the file
);
```

## Protocol

```
preview_file_rewind { session_id, message_id? | rewind_id? }
  -> { files: [RewindFile], commands: [{ session_id, command }], command_count, agents, truncated }
rewind_files { session_id, message_id? | rewind_id?, overwrite?: [path], skip?: [path],
               conversation?: bool, allow_summary_reset?: bool }
  -> { rewind_id?, restored: [path], deleted: [path], kept: [path], failed: [{ path, error }], discarded? }

RewindFile = { path, display, action: restore | delete | none, state: ready | conflict | unchanged | unavailable,
               reason?, diff?, added, removed, binary, size_now?, size_after?, changed_between, sessions, changes }
```

`message_id` rewinds to just before that message; `rewind_id` undoes that rewind. Both commands are
optional: clients hide the actions against an older daemon (a preview for an unknown session answers
`session_not_found`, which is how the desktop probes for them). `invalid` while the session or one
of its agents runs, compacts or has queued user messages, or while a background job of the session
or of one of its agents runs; with `conversation`, the refusals of
`discard_messages` (`scope: from_here`) apply too, before any file is touched. `skip` wins over
`overwrite`. Unchanged files are in no list; `kept` holds conflicts not overwritten, skipped and
unavailable files, including a file that became a conflict between the preview and the apply.

The preview lists at most 500 files (`truncated`) and diffs up to 2 MB in all; applying covers every
file of the plan, listed or not (conflicts among the unlisted ones are kept, like the others).
Paths in the lists are absolute, as the tools resolved them.

## Surfaces

- **Desktop**: the user-message menu gets "Rewind files to here" and "Rewind conversation and
  files"; both open the preview (files with their state, a diff per file, a keep/overwrite choice per
  conflict, the commands that were not covered), then apply. A notice with Undo follows; the
  message menu offers "Undo file rewind" while the rewind is in `file_rewinds` and not undone.
- **TUI**: `/rewind files` previews the rewind to your last message as a notice (each file with what
  applying does, the commands not covered); `/rewind files!` applies it (conflicts are kept);
  `/rewind undo` undoes the latest rewind that is not undone.

## Tests

- Store: records round-trip in order, the budget drops the oldest content, retention (with a stub
  per file), purge with the session (rows and blobs), erase drops a message's content (the records
  stay), the blob sweep keeps referenced content.
- Tools: `write`/`edit` report exactly the prior and written bytes; no record for a failed or no-op
  change; creation records "did not exist".
- Daemon (`tests/it/checkpoints.rs`, mock provider, in nextest's `shell` group because one agent
  runs a command): rewind restores, deletes created files, keeps a user-edited file unless
  overwritten, `changed_between`, agents' edits and commands included, a rewind undone (and its
  unseen note withdrawn), a rewind of conversation and files, the model's note and `FileTimes`,
  too-large files (kept content and the file on disk), checkpoints off, refusal while running and
  while a background job runs, a file swapped for a link (skipped on Windows without the privilege),
  a hard link and a folder swapped for a junction, permissions kept (Unix), expired and erased
  history not taken for a later version, records gone after delete, the commands over the
  WebSocket with the client. Unit tests: inspecting a file (size, folder, hard link, a pipe on
  Unix), the check right before writing, a failed recording never read as "did not exist".
- TUI: parsing of `/rewind files|files!|undo`, the preview and result notices.
- Core: protocol fixtures, `COMMAND_COUNT`.
- Desktop: menu entries, preview rendering and the choices it sends, undo notice, mock daemon.
