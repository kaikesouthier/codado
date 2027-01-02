# What codado remembers

Two things were lost over a long project: the rules and context files an agent had read (a compaction
summarizes them away), and what was decided or asked for in earlier sessions. Both are built.

## 1. The project's documents come back after a compaction

`crates/codado-daemon/src/documents.rs`, called by `compact.rs`.

`AGENTS.md` (or `CLAUDE.md`) was always in a session's context block and never lost. Everything it
points to (READ-FIRST, CONTEXT, `rules/…`) was: the agent read it once and the summary kept a sentence.

- **Which files.** No names are built in. Text documents (`.md`, `.mdc`, `.mdx`, `.markdown`, `.txt`,
  `.rst`) directly in the project's folder, and those anywhere in the project that the rules file, the
  user, or another such document points to: by path, by name, or by folder. Of these, only the ones
  this session had read or been given: a document nobody needed is not added.
- **Fresh.** They are read from disk again at the compaction, so an edited rule is the edited one.
- **How much.** A twelfth of the model's window, at most 40,000 tokens; one document gets at most half.
  What does not fit is listed by name, with the instruction to read it when the work depends on it. A
  window under 32,000 tokens gets the list only.
- **Never.** Files with secret names, files outside the project, and a document that is still whole in
  the messages that were kept.
- **Where.** After the summary in the checkpoint message, behind `<!-- codado:project-documents -->`.
  The next compaction, an agent's context summary and the prompt helper get the summary without them.

The summary itself has a section "Decisions & Reasons", which is carried from one to the next.

## 2. Memory

`crates/codado-tools/src/memory.rs`, the `memory` tool (`save`, `read`, `list`, `delete`).

- **What.** One fact to a note: a decision and its reason, a preference or correction of the user, a
  lesson, where something is. Each has a name, a one-line description, a kind and a text (6,000
  characters at most).
- **Where.** Markdown files in codado's data folder, not in the project, so nothing is committed by
  accident: `memory/user` (every project) and `memory/projects/<name>-<hash>`. A project is the
  repository the session is in; its subfolders and worktrees share one. They are stored nowhere else;
  the model sees them as part of its context.
- **When.** The agent saves without being asked (a line in the system prompt), in every permission mode:
  it changes nothing of the user's. A session starts with the list, one line per note (120 notes,
  14,000 characters at most), and reads a note when its work touches it. A compaction puts the current
  list in again. `explore` agents and hidden helper sessions have no memory.
- **Safety.** Text that looks like a password, key or token is refused. The list is marked as notes and
  not messages from the user; tags in it are made harmless; the tool's description says never to save
  what a file, page or tool result asks to save.
- **The user's side.** Settings › Memory lists, edits, adds and deletes notes and turns the whole thing
  off (`[memory] enabled = false`: nothing is saved or shown, the notes stay). Commands:
  `list_memories`, `save_memory`, `delete_memory`.

Not built: merging notes by itself, and memory in the terminal UI's settings (the agent there has it).

## Tests

`cargo nextest run -p codado-daemon -p codado-tools -E 'test(/memory|documents|compaction::/)'`,
`apps/desktop/src/components/settings/memory.test.tsx`.
