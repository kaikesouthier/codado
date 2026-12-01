# A stable sidebar and a transcript that stays where you left it

Status: built (2026-11-05). The user runs 15 or more sessions at once. Rows kept jumping up and down,
and coming back to a session sometimes landed on its first message.

## What was wrong

- **Back at the start.** The position was saved in a passive effect cleanup, after React had cleared the
  scroller's ref, so it always read 0. Any session you had scrolled up in came back at the top
  (measured: position 0 of 732,082 after scrolling up 600 px). Pinned sessions were fine.
- **No way back down.** "Jump to latest" showed only while a session ran or had new rows, and `Ctrl+End`
  did nothing right after clicking a session: the sidebar's Home/End handling took the key.
- **Rows jumping.** Sessions sorted by `updated_at`, which the daemon bumps on every model step. Project
  groups sorted by their newest row, so whole blocks moved. Rows also changed height between one and two
  lines.

## The rule

Rows move only when you do something. Status changes in place.

## Sidebar

- `Session.last_user_at`: when the user last sent this session a message. Set when `send_message` arrives
  with origin `user`, so a queued message counts at once. Agent turns, watchguard nudges and other
  sessions' messages leave it alone. The store fills it in once for older chats, from their newest user
  message, when it opens (behind a `meta` flag, not a schema version, so an older daemon can still open
  the database). The sort key is `last_user_at`, else `created_at`.
- Sort menu: **Your last message** (default), **Created**, **Name**, **Last activity** (the old behaviour).
- Project groups are ordered by the newest session created in them; only starting a session moves a group.
  With Last activity they keep following the rows, as before.
- Recency groups (Today, Yesterday...) bucket by the same time as the sort, so a running session does not
  hop between them.
- Every row has two lines of a fixed height. Idle rows say `Idle · 4 messages · $0.04`: the time is already
  in the row's right column. Compact density makes every row one line, so the height never depends on
  status.
- While the pointer moves over the list, the order holds; it applies 700 ms after the pointer leaves, or
  after 5 s of the pointer resting there, so a forgotten pointer cannot freeze the list. Live status keeps
  updating. New sessions wait at the end of their group.
- The list opts out of browser scroll anchoring, and the active row stays in view when you navigate
  without clicking it.
- A collapsed group's header says what it hides: `1 needs you · 3 running`.
- The TUI sorts the same way.

## Transcript

- The position is saved while the scroller still exists.
- It is restored once the messages are there, also for a session whose history was released, and also when
  its messages arrive after the view mounts. Until then the list is empty, which looks like being at the
  end, so the follow logic ignores scroll events. If the anchor row is gone, you go to the end.
- Within one screen of the end when you left: you come back to the end.
- Further up: you come back to that spot, unless you were away more than 30 minutes; then the end.
- "Jump to latest" shows whenever you are more than a screen from the end, and counts what arrived while
  you were away.
- `Ctrl+End` works from the sidebar: the list's roving keys ignore modified keys.

## Later, not in this build

Pinning sessions and drag-to-reorder, if the stable order turns out not to be enough.

## Tests

- `e2e/layout/scroll-memory.spec.ts`: each bug. Run against a build of the old code, 6 of its 7 fail; the
  seventh (left at the end, back at the end) always worked.
- `e2e/layout/sidebar-order.spec.ts`: the sort choice, the hold, one row height, collapsed summaries.
- `e2e/live/sidebar-order.spec.ts`: four sessions working on the real daemon, order unchanged, and a message
  moves its row. With the old sort (Last activity) the same test fails.
- Unit tests: `sessionOrder`, `scrollMemory`, `listOrder`, `sessionLine2`. The mock does not reproduce the
  churn from model steps, which is why the live test exists.
- `crates/codado-daemon/tests/it/session_order.rs`: `last_user_at` moves only for the user, a queued message
  counts at once, a fork starts fresh. `crates/codado-store/tests/it/last_user_at.rs`: filling in older chats.
