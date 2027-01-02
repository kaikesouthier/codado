# The canvas

Status: built (2027-01). Models such as DeepSeek write good code and weak designs: they never see what they
made. The canvas lets the model look, tells it what is measurably wrong, teaches it how to design, and shows
the user the same page live.

## For the agent: the `canvas` tool

`crates/codado-tools/src/canvas/`

- `path`: an .html, .svg or picture file, or a page of a development server on this computer.
- `sizes` (desktop, laptop, tablet, phone, WIDTHxHEIGHT), `full_page`, `dark`.
- `steps`: the page while it is used: `scroll 50%`, `scroll #id`, `click SELECTOR` (or a button's words),
  `hover`, `set SELECTOR VALUE`, `key`, `wait`; one picture after each. `zoom SELECTOR` is a close-up of a part,
  `film 1500` is six moments of a fresh load, to judge how the page comes in. After a step only new
  problems are reported. This is how a scroll-driven or 3D page
  is seen; a page that keeps a large part in place says so.
- `guide: true`: the design guide (`guide.md`): brief, direction, build, look; showpieces with 3D and motion.
- The result: pictures, and what the checks found (`checks.js`): text cut off, covered, overlapping, too faint
  or too small, pictures and fonts that did not load, sideways scrolling, small tap targets, script errors. For
  a model that cannot see pictures, also an outline of what is where.
- After `write` or `edit` changes what is shown, the result says to look again.

It runs in a hidden Chromium of its own (`engine.rs`): own profile, a private window per look, ended after three
quiet minutes. It works with the `browser` tool turned off.

## For the user: the canvas pane

Opened by itself at the agent's first look, from the header, and from the chat: the cards under an answer
(`transcript/OpenCards.tsx`) and a design's file name in the text. Pages and drawings the agent wrote without a look
count as designs too (templates do not), when they are in the session's folder and not hidden there: the live page shows
no others. A file the agent only writes never replaces the design on show; one it looks at does.

`apps/desktop/src/components/canvas/`, `electron/canvas-files.ts`. Ctrl+Shift+D; opens by itself at the first look.

- The live page in a frame, at the size the agent used or a screen of choice; it reloads when one of its files
  changes, whoever changed it, and keeps its scroll position.
- Versions: every look of the agent, to go back and compare.
- Point: click something in the page, parts of a drawing (SVG) included, and it is named in the message being
  written; Shift+click adds more.
- Fill the window: the page alone, as large as it goes.
- Without a live page (a development server's page, a file outside the workspace, the web preview of the app)
  the last picture shows.

## What a design may do

A design is code a model wrote, so it gets nothing:

- It loads its own folder's files of kinds pages are made of (never hidden or credential files, never through a
  link out of the workspace), and from the network only a fixed list of font, library and photo hosts, by GET over
  https. The daemon and the app keep the same list (a test compares them).
- In the app and in the agent's look: an opaque origin (`sandbox` in the CSP), no storage, no pop-ups, no downloads;
  every request is answered or refused by codado. WebSockets fall under the CSP; WebRTC, which nothing else sees, is
  taken out of the page and each of its frames before any script runs (the preload's only job there).
- In the app each design has an address nobody can guess, and its CSP names only that one: it cannot ask for the files
  of another project that is open.
- The agent's hidden browser looks up no name outside the list. In the app a page can still make the browser look up a
  name (`preconnect`), which carries a few characters out at most; the listed hosts see what is asked of them.
- A page that takes the keyboard when it loads gives it back to whoever was typing.
- Messages from the page count only as text for the composer, and only while the user is pointing.
- A development server's page (agent's look only) may reach servers on this computer, not codado's own port
  (a WebSocket there is turned away by the daemon: Origin and token). Looking never asks; `click`, `set` and `key` on
  such a page ask in the ask modes, and are refused in read-only mode and for `explore` agents. A `confirm()` is
  answered with Cancel, and a new window is closed before it loads.
