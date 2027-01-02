# Desktop control — plan

A built-in tool that lets a model see and operate apps on the user's own desktop: screenshots,
mouse and keyboard, plus the accessibility tree so it can act on named elements instead of guessing
pixels. Windows first, then Linux (X11).

Goals, in order: **safe** (it acts on the real desktop), **reliable** (actions land where the model
meant, and it knows what happened), **fast** (few round trips, few screenshots, no subprocesses).

---

## 1. Shape: one tool, `desktop`, with a batch of actions

One tool keeps the prompt small (one schema, one description) and lets a single call do a whole
step: `click → type → key → wait for settle → screenshot`.

```jsonc
desktop {
  "app": "notepad.exe",          // the app to act on (process image name); see §4
  "window": "Untitled",          // optional: title substring when the app has several windows
  "actions": [                   // run in order; the batch stops at the first failure
    { "action": "click", "ref": "e7" },
    { "action": "type", "text": "hello" },
    { "action": "key", "keys": "ctrl+s" },
    { "action": "wait_for", "element": "Save As", "timeout_ms": 3000 }
  ],
  "screenshot": true             // attach one screenshot of the end state (default true)
}
```

Actions:

The schema names the actions and arguments in one line each; `guide: true` returns what they all do
(`crates/codado-tools/src/desktop/guide.md`), so that the explanations cost nothing until a model asks.

| action | arguments | notes |
|---|---|---|
| `screenshot` | `region?` | mid-batch capture (the end-of-batch one is the `screenshot` flag) |
| `zoom` | `region` | a region at full resolution, for small text; does not change coordinates |
| `elements` | `query?`, `max?` | the window's accessibility tree, compact, with refs `e1…` |
| `windows` | — | the app's top-level windows (title, bounds, foreground) |
| `activate` | — | bring the app's window to the front |
| `click` | `x,y` or `ref`, `button?`, `count?` (2 = double), `modifiers?` | |
| `move` | `x,y` or `ref` | hover |
| `drag` | `from`/`to` as points or refs | |
| `scroll` | `x,y` or `ref`, `dy?`, `dx?` (wheel notches) | |
| `type` | `text` | Unicode `SendInput`, layout-independent; refused in password fields |
| `key` | `keys` (`"ctrl+shift+s"`, `"enter"`, `"f5"`), `repeat?` | system-wide chords refused (§5) |
| `set_value` | `ref`, `value` | UI Automation `ValuePattern`: instant and exact; refused in password fields |
| `invoke` | `ref` | `Invoke` / `Toggle` / `SelectionItem` / `ExpandCollapse`, whichever the element has |
| `wait` | `ms` (≤ 5000) | fixed wait; `wait_for` is preferred |
| `wait_for` | `settle` / `element` (appears) / `gone` (disappears), `timeout_ms?` | |

Every acting action is followed by an automatic **settle wait** (below), so the model never needs
fixed sleeps. The text result lists each action's outcome on one line, then what changed, then a
description of the attached screenshot.

Without vision the tool still works: `elements` + refs + `set_value`/`invoke` + change reports are
all text, so text-only models can operate standard apps too (the screenshot flag is ignored and the
output says so).

## 2. Seeing: capture, scale, coordinates

- **Capture** with GDI `BitBlt` (`SRCCOPY | CAPTUREBLT`) from the screen DC into a 32-bit DIB:
  composed by DWM, so it is what the user sees. DXGI Desktop Duplication stays in reserve if GDI
  turns out slow (it adds D3D11 setup for little gain at one capture per step).
- **Scope**: with `app`, images cover the bounding box of **that app's visible windows**, and any
  other app's pixels inside that box are painted grey, so the model never sees the rest of the
  screen. Without `app`, the whole monitor (needs the screen grant, §4), with the windows codado
  never operates (codado itself, credential prompts, password managers, terminals) painted grey.
  The description steers the model to list the apps and name one, and to use the whole screen only
  when no single app will do. With `[desktop] whole_screen = false` (Settings › Desktop control)
  every call without `app` is refused except listing the apps: the daemon refuses it before asking,
  in every mode (`permissions.rs`), and the engine refuses it too; the refusal names the apps with
  open windows and says *"whole-screen control is off in Settings › Desktop control"*.
- **Scale**: each image is downscaled to fit 1568 px on its long side and 1.15 megapixels (never
  upscaled), what vision models take without resizing (a provider-side resize blurs text and breaks
  the coordinate mapping). The output states it: *"Screenshot attached: notepad, 1032x740, scaled
  0.67x from 1548x1110 screen pixels. Coordinates in later calls are pixels of this image."*
- **Coordinates** are pixels of the latest image the model saw of that target (or, with
  `coords: "norm1000"`, 0-1000 on both axes). The tool keeps each image's frame (screen area and
  scale) per session and maps back through it. A point that would land on another app's window, or
  outside the image, is refused before any input. The daemon's desktop worker thread is per-monitor
  DPI aware (`PER_MONITOR_AWARE_V2`), so everything is in physical pixels.
- **Zoom** returns a region at full resolution (up to the same box), labelled as zoom-only:
  coordinates stay those of the main image.
- **Elements**: UI Automation through one cached request per call (`CacheRequest` with name, role,
  bounds, enabled, focus, value, password flag), only visible elements, depth first, capped (default
  150, `query` filters by name/role). One line each, bounds in the same image coordinates:
  `[e7] button "Save" 412,220 80x24`. Refs stay valid until the next `elements` call; a stale or
  vanished ref fails with a clear message.
- **Settle**: after an acting action, small thumbnails of the target are captured every ~40 ms
  until two in a row match (tolerance for a blinking caret), up to 2 s; the result says how long it
  took or what is still changing (a spinner, a video).
- **What changed**: before/after comparison at the end of the batch: changed regions (up to 3
  boxes, % of the window), window changes (a new dialog in front, title change, window closed), and
  the focused element after the batch. Often enough to skip a screenshot: `"screenshot": false`.
- **Only what changed**: at the end of a batch that acted, with its automatic screenshot on, the
  tool compares the target with the model's picture of it (`SessionState.seen`: the latest full
  image's frame and thumbnail, patched with each part sent since). When the frame (screen area and
  scale) is the same, no new window came in front of the target, and the change covers at most half
  of the image, only the changed part is attached: the box around every thumbnail sample that
  changed (one sample per 4x4 pixels; a single one counts, so a ticked box or one typed character
  is never "nothing changed") plus 48 image pixels, cropped from an image at the full image's
  scale. The output says where it sits (its top-left and size in the full image's pixels, also
  `metadata.crop`) and that coordinates stay those of the full image; the frame used for
  coordinates stays the full image's. The crop goes into the picture up to its edges
  (`Frame::image_span_to_screen`), so a change it showed never comes back as another part. Not one
  sample changed: no image, and the output says so. The full image comes back when the window
  moved or was resized, a window came in front, the change is large or scattered, there is no
  earlier image, or the full image may no longer reach the model. A part refers to the full image,
  so it is sent only while that image is surely among the images the model's requests carry (the
  converter sends the latest 20 within 20 MiB of base64): every image of the conversation since
  the call that took it counts, whatever tool attached it (parts, zooms, `read`, the browser, the
  user's), and with the part itself they must stay within half of each limit (`CROP_IMAGES` = 10,
  `CROP_IMAGE_BYTES` = 10 MiB). The daemon counts them for each `desktop` call
  (`converter::image_tally` into `ToolCtx::images`), and when the conversation the model sees is
  cut (a compaction, removed messages, also by `agent_manage` clear or a rewind, a retry) it calls
  `desktop::forget_images(session)`: the next acting call sends a full image. A fork is a new
  session and starts with no picture. A call whose last action is `screenshot` (`full_screenshot`
  in its canonical form), and a call that only looks, get the full image.
- Screenshots are ordinary image attachments on the tool output (as `read` does), stored in the blob
  store; the converter already sends only the latest 20 images per request, so a long session stays
  within provider limits.

## 3. Acting

- **Input** with `SendInput`: absolute mouse moves on the virtual desktop, real button events,
  wheel, `KEYEVENTF_UNICODE` for text (any layout, any script), virtual keys for chords.
- **Before each input action** the tool checks that it lands on the target app: the app's window is
  brought to the front if needed (`activate`), and the window under the point must belong to the
  app's process (otherwise: *"the point is covered by 'Toast' (explorer.exe)"*). Keys go to the
  foreground window, which must be the app. A drag must also end on the app (or bare screen space;
  on the whole screen, anywhere but an off-limits window).
- **Focus is checked again before every chord and every chunk of typed text** (at most 32
  characters, and a chunk ends after each Enter and Tab): when a chord or an Enter moved the focus
  to another window (the app closed, another app's dialog, codado itself), the action stops there.
  Nothing is brought forward mid-action.
- **Element actions**: `click {ref}` clicks the element's centre after checking it is on screen and
  unobstructed; `invoke`/`set_value` use UI Automation patterns, which work without moving the mouse.
- **Elevated apps** (UIPI blocks input from a non-elevated daemon) are detected up front and
  refused with a clear message instead of failing silently.
- **Speed**: all in process, on one long-lived worker thread that owns COM/UIA and GDI objects (no
  PowerShell, no helper process); PNG encoding with the fast filter; one tool call per step.

## 4. Permissions

The tool is `Mutating`, so:

- **read-only mode refuses it**, every action, screenshots included (the screen is private data);
- **agents** inherit their parent's mode and are never looser (existing rule); `explore` agents do
  not get the tool at all (they lose every mutating tool);
- **ask modes** (`ask_writes`, `accept_edits`) ask before acting on an app the session has not been
  granted. The prompt names the app: *"Control Notepad (notepad.exe)"*. "Allow always" remembers
  the app for the session (`desktop` + `notepad.exe`), so one approval covers the many calls of a
  task. A call without `app` needs the **screen grant** (*"See and control your whole screen"*),
  asked separately;
- **auto mode**: see the open questions (§7).

Enforced by the tool itself in every mode, `auto` included, and not configurable away:

- **Never codado itself**: its desktop app, the daemon, the CLI/TUI's terminal (the TUI titles its
  terminal `codado` while it runs). A model clicking "Allow" on its own permission prompt is the
  one thing this must never do. The desktop app also ignores its approval keys while a `desktop`
  call runs in any session.
- **Never codado's own browser** (the `browser` tool's windows, by process): the agent works there
  through the browser tool, and a page it hands to the user, a check above all, is the user's to
  finish with their own mouse. The user's own copy of the same browser is an app like any other.
- **Never credential UIs**: Windows credential and UAC prompts (`CredentialUIBroker.exe`,
  `consent.exe`, `LogonUI.exe`), Windows Security, and known password managers (1Password,
  Bitwarden, KeePass/KeePassXC, Dashlane, LastPass...). `[desktop] deny_apps` adds more.
- **Never types passwords**: `type`, `set_value` and text keys are refused when the focused element
  is a password field (UI Automation `IsPassword`), whatever the text is.
- **System chords are refused in every mode**, whole screen included: `Win+…`, `Alt+Tab`,
  `Alt+Esc`, `Alt+F4` (the next window in line would get the keys), `Ctrl+Esc`, `Ctrl+Shift+Esc`,
  `Ctrl+Alt+Del`.
- **Terminals, the Run dialog and Task Manager** are blocked by default (typing there runs
  commands outside the `shell` tool's rules); `[desktop] allow_apps` lifts it per app (`run` for
  the Run dialog).
- **The prompt shows what will be typed**: the whole text up to 400 characters, every Enter as ⏎
  and Tab as ⇥ (invisible formatting characters as �), so a hidden command is visible before the
  user approves.
- **Known limits**: other places where typed text runs commands are not recognized: the address bar
  of File Explorer (it runs `cmd` and URLs), an IDE's built-in terminal (it is the IDE's window),
  a browser's address bar with `javascript:`, and an app's own script consoles. Grant such apps
  with care; "Allow always" for one of them is close to a shell grant.

## 5. Visibility and stopping

- **Indicator**: a thin coloured frame around the controlled window and a small pill at the top of
  the screen. It is a click-through, topmost, non-activating window excluded from captures
  (`WDA_EXCLUDEFROMCAPTURE`; on X11, where that does not exist, captures grey out the indicator's
  rectangles), so it never appears in the model's screenshots. `[desktop] signal` decides how long
  it shows:
  - `"turn"` (the default): from a turn's first `desktop` call until the turn ends (finished,
    stopped, failed or handed over). Bright while a call acts: *"codado is controlling Notepad ·
    Ctrl+Alt+Esc to stop"*; dimmed (grey, more transparent) while the model thinks: *"codado may
    act on Notepad · Ctrl+Alt+Esc to stop"*. For the whole screen the pill names the screen. While
    dimmed, the frame follows the window (its place is read every 250 ms) and leaves it while it
    is minimized or once it closed; the pill stays.
  - `"call"`: only while a call acts, hidden at its end.
- **Who owns it** (`desktop/signal.rs`, one state for the machine): the session whose call last
  showed it. The daemon tells the tool when a turn ends (`desktop::turn_ended(session)`, from
  `Actor::on_turn_end`, and from wherever the actor drops a turn without it: a deleted session,
  an actor whose channel closed), and only the owner's turn ending takes it down; an agent's turns
  are its own. The daemon stopping takes it down too (`desktop::shutdown`). A call that ends while
  bright (a failure inside the worker) never leaves it up. A turn stopped while its call still
  acts hides it when that call stops. A call whose turn ended before it ran (queued behind another
  call) looks at the stop before it dims, and hides instead; a call whose turn is over never takes
  down another session's indicator that it did not show itself.
- **Stop hotkey** (`Ctrl+Alt+Esc`, `Ctrl+Alt+Pause` if another app holds it): registered the whole
  time the indicator shows. During a call it cancels the call and stops the session's turn, like
  the Stop button (`stop_turn`, also when the press came just as the call ended). While the model
  thinks it stops the owner's turn: the daemon registers a handler once (`desktop::on_stop_turn`),
  which sends that session's actor `ActorCmd::DesktopStop` and says whether a turn of it was
  running (`TurnStop`). Either way, until the user writes again every `desktop` call is refused, so
  neither this session nor an agent picks the mouse back up on its own. A press that stops no turn
  (an indicator left over from a session that runs none) only takes the indicator down: nothing
  is paused.
- **User takes over**: only while a call acts (moving the mouse while the model thinks is not
  taking over). If the user's own mouse moves the cursor more than 24 px, clicks, scrolls,
  or a key other than a modifier is pressed during a call, the batch stops at once and reports
  *"the user took over"*; the model is told not to fight for the mouse. While the indicator shows,
  low-level mouse and keyboard hooks count only events not flagged as injected, so codado's own
  input never looks like the user's (however late a busy machine delivers it), and a hand resting
  on the mouse (a pixel of drift at a time) does not stop the call. Where hooks are unavailable,
  the cursor position and the system's last-input time decide.

## 6. Platforms

**Windows (first)**: Win32 via `windows-sys` (GDI, `SendInput`, windows, DPI, overlay) and the
`windows` crate for UI Automation (COM). Works on Windows 10 2004+ (capture exclusion) and 11.

**Linux, X11** (`desktop/x11/`, on `x11rb`): the window list from the root's stacking order
(`QueryTree`), the window manager's clients (`_NET_CLIENT_LIST_STACKING`) at their frames' place
and size (less `_GTK_FRAME_EXTENTS` shadows), unmanaged windows (menus, or everything when no
window manager runs) as they are, a compositor's click-through overlay as transparent; process ids
from the X-Resource extension (also right for sandboxed apps), else `_NET_WM_PID`; the app is the
executable (`/proc/<pid>/exe`), and a `WM_CLASS` name resolves to it too. Foreground and
activation through `_NET_ACTIVE_WINDOW` (raise and focus directly without a window manager);
`GetImage` for capture (MIT-SHM later); XTEST for input, with characters the layout lacks typed
through spare keys mapped for the moment. A takeover is told by XInput2 raw events, which name the
device each event came from: XTEST input (codado's, or any program's) is injected, like Windows'
injected flag, and input from the server's other devices is a person's (modifier keys alone and a
mouse bumped less than 24 px aside; an app warping the cursor is no one's input). Where the server
has no input devices of its own (Xvfb, whose mouse and keyboard never send anything, also when
x11vnc shares it), the server's idle time (MIT-SCREEN-SAVER) plus the cursor decide, as before.
The indicator is five override-redirect windows with an empty input region; X11 cannot keep them
out of captures, so the pill avoids the controlled window. The hotkey is a `GrabKey` on the root
(with Caps Lock and Num Lock variants).

The accessibility tree comes from **AT-SPI 2** (`x11/atspi.rs`, on `zbus`): the accessibility bus
of the session (`AT_SPI_BUS_ADDRESS`, the `AT_SPI_BUS` property on the root window, or the
session bus's `org.a11y.Bus`), the registry's apps matched to the window by process id, the
window among the app's frames by title and place, and its showing subtree walked (bounded in
time and size; tables give their first cells). Roles read as on Windows (`button`, `edit`,
`check box`...), states give enabled, focused, checked, expanded, selected; `invoke` does the
element's action (`click`, `press`, `activate`...) and says what a toggle did; `set_value` sets a
field's text (`EditableText`) or a slider's number (`Value`); the focused element is the one with
the focused state in the front window. A password field has a role of its own (`password text`),
so typing into it, keys that type, and `set_value` on it are refused, as on Windows. GTK, Qt (with
accessibility on), LibreOffice, Firefox and Chromium (when asked) publish their trees; apps that
publish nothing get "No accessible elements found" and the model uses pixels. Without an
accessibility bus, `elements` lists none and says so, and only the blocked apps (lock screens,
polkit and askpass agents, password managers) protect passwords. codado never turns
accessibility on for the session (`org.a11y.Status`) itself: that is a setting of the user's.
**Wayland** has no
general capture/input API: without `DISPLAY` the tool says so and suggests an X11 session, and it
refuses XWayland too (black screenshots of native windows); xdg-desktop-portal RemoteDesktop is a
later phase. Tested on the VM under Xvfb, bare and under openbox (frames, activation and
minimizing through the window manager), with a GTK 3 window on an accessibility bus of the test's
own, and under Xephyr for input from devices that are not XTEST.

**macOS**: not planned.

The backend is a trait (`capture`, `windows`, `input`, `elements`, `overlay`) with a Windows, an X11
and a **fake** implementation; all action logic (parsing, batching, coordinate mapping, settle,
change reports, safety checks) sits above it and is unit-tested on the fake with no real input.

## 7. Decisions (the user's, 2026-12-11)

1. **Opt-in**: off by default; a Settings toggle (`[desktop] enabled = true`) adds the tool to the
   tool list, so sessions that do not use it pay nothing for it.
2. **Ask modes: per app.** The first action on an app asks; "Allow always" remembers that app for
   the session. Whole-screen access (no `app`) is its own grant.
3. **Auto mode runs without asking**, like every other tool there. The always-blocked apps, the
   password refusal, the indicator, the stop hotkey and the take-over stop still apply.
4. **Terminals are off-limits by default** (Windows Terminal, conhost, cmd, PowerShell, Git Bash's
   mintty, WezTerm, Alacritty...): typing there would run commands outside the shell tool's rules.
   `[desktop] allow_apps` lifts a default block; it cannot lift the always-blocked ones. Browsers and
   editors are allowed.

### Decisions (the user's, 2026-12-14)

1. **The signal stays on for the whole turn** (`[desktop] signal = "turn"`, the default; `"call"`
   keeps the indicator to the calls): dimmed while the model thinks, bright while a call acts, the
   stop hotkey registered throughout and stopping the turn when pressed between calls (§5).
2. **Capture only what is needed**: `[desktop] whole_screen = false` refuses every call without
   `app` except listing the apps, and after actions only the part that changed is sent (§2).
3. **Recent activity**: every `desktop` call is recorded in memory (the latest 100, newest first;
   the `desktop_activity` command): session, app (none for the whole screen), start, duration,
   actions run, and the outcome: `done`, `refused` (a permission or a block), `stopped` (the hotkey
   or Stop), `taken_over` or `error`. Calls the daemon refused or stopped before they ran are
   recorded by `turn.rs` (`desktop::record_unrun`), the later calls of an answer that a stop or
   "deny and stop" abandons included.
4. Messages that point at settings say "Settings › Desktop control"; `signal` and `whole_screen`
   are read live, like `deny_apps` and `allow_apps`.

## 8. Where it plugs in

- `crates/codado-tools/src/desktop/`: `mod.rs` (tool, schema, batching, output), `actions.rs`
  (parsing, keys), `geometry.rs` (scale and mapping), `settle.rs` (thumbnails, diff, change
  report), `safety.rs` (deny lists, chords), `backend.rs` (trait + fake), `signal.rs` (the
  indicator's owner and look, the hotkey between calls), `activity.rs` (recent calls), `win/`
  (capture, input, uia, overlay), `x11/` (sys, overlay with the XInput2 input count, atspi).
- `crates/codado-core/src/config.rs`: `[desktop]` (`enabled`, `signal`, `whole_screen`,
  `deny_apps`, `allow_apps`).
- `crates/codado-daemon/src/permissions.rs`: per-app patterns and the screen grant (a call that
  only lists apps needs none; a whole-screen call while `whole_screen` is off is refused);
  `turn.rs`: the hotkey's `stop_turn` ends the turn, and calls that never ran are recorded;
  `actor.rs`: `turn_ended` at every turn's end, `ActorCmd::DesktopStop` for the hotkey between
  calls; `hub.rs`: registers the hotkey's handler, takes the indicator down at shutdown.
- `crates/codado-daemon/src/prompt.rs`: one line in the system prompt (pinned hash updated).
- `apps/desktop/src/lib/tools.ts` + a `DesktopPreview` under `components/transcript/tools/`
  (action list, change summary, screenshot thumbnail); Settings toggle if opt-in.
- `crates/codado-view` / `codado-tui`: title and summary lines.
- `AGENTS.md`, `CLAUDE.md`, `README.md`: 24 tools.

## 9. Tests

- **Unit, no real input** (always run): argument parsing and aliases, key-chord parsing, coordinate
  mapping across scales and DPI, settle and diff on synthetic frames, change reports, safety
  refusals (codado's windows, password fields, system chords, covered points), batch stop on first
  failure, the indicator dimmed between calls and hidden by a stop (`"call"` mode as before), the
  whole-screen refusal, the changed-part crop (a change of a few samples, a crop at the edge of an
  image scaled below a half) and when the full image comes back (the image budget, a cut
  conversation, `forget_images` while a call holds the state), all on the fake backend; the
  indicator's state machine and the hotkey between calls (`signal.rs`: a call of an ended turn
  leaves another session's indicator alone, a press that stops no turn pauses nothing), activity
  records.
- **Daemon**: permission verdicts per mode (read-only refuses, ask modes ask per app, "allow
  always" remembers the app, whole-screen calls refused while `whole_screen` is off, agents never
  looser, explore agents lack the tool); the hotkey between calls stopping the owner's turn, and a
  turn's end, a deleted session or the daemon's taking only its own indicator down, a press for a
  session with no running turn pausing nothing, the pictures forgotten on a compaction or a
  removal, desktop calls a deny-and-stop or Stop leaves unrun recorded (`desktop_signal`, on the
  tool's test hooks: nothing is drawn, no desktop call runs); the image tally
  (`converter::image_tally`).
- **End-to-end, real input** (opt-in with `CODADO_DESKTOP_E2E=1`, so a normal
  `cargo nextest run --workspace` never touches the mouse): the test opens **its own** small Win32
  window (an edit box and a button), then drives it through the tool: screenshot, `elements`,
  click by ref, type, key chord, `set_value`, `invoke`, settle, change report, a password-field
  refusal, and an attempt to click outside its window (refused). The window closes at the end.
  On Linux, `desktop_x11_e2e` starts an Xvfb of its own and opens its own X window there (a
  window with a "button" child window that retitles it), then: screenshot, `apps`, `elements`
  (none without an accessibility bus, said so), clicks (single, double, right), typing with Shift
  and with spare keys, named keys and chords, the wheel, the refusals, a takeover by another
  client's pointer motion or key press (Xvfb: the cursor and idle-time path), the indicator's
  placement and the stop hotkey. It runs twice: on the bare server, and under a window manager
  (`CODADO_DESKTOP_E2E_WM`, else openbox when installed; skipped without one), where it also
  checks the frame, the active window, and a window minimized by the user that `activate` brings
  back. A third scenario starts a session bus of its own (`dbus-daemon`, which starts the AT-SPI
  bus on demand) and a GTK 3 window (Python, `GSETTINGS_BACKEND=memory`): `wait_for` an element,
  `elements` (roles, names, places, states, the password flag; a hidden label left out), click by
  ref, `set_value`, `invoke` (a button, a check box that says "toggled on"), `wait_for` an element
  to come and to go, stale refs refused, typing with the focused field in the change report, and
  typing, a typing key and `set_value` refused in the password field (nothing reaches it). A
  fourth runs under Xephyr, whose input comes from its own mouse and keyboard: codado's clicks,
  typing and waits run to the end, an app warping the cursor does not stop a call, and the
  parent display's pointer moving over Xephyr's window, or a key pressed there, does. Each scenario
  is skipped, saying why, when what it needs is not installed (Xvfb, openbox, dbus-daemon, Python's
  GTK bindings, Xephyr).
- `npm --prefix apps/desktop run typecheck`, `npm --prefix apps/desktop test`,
  `cargo nextest run --workspace`.
