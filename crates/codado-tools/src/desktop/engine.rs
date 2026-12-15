//! Runs one `desktop` call against a [`Backend`]: resolves the target app, maps coordinates,
//! checks every action lands where it may, waits for the screen to settle, and reports what
//! changed. Platform-independent and synchronous (it runs on the desktop worker thread).

use super::args::{Action, Batch, Coords, Direction, Target, WaitFor, short};
use super::backend::{Backend, Button, ElementInfo, Overlay, WindowInfo};
use super::geom::{Frame, Point, Rect, fit};
use super::keys::{Chord, Key, Named, parse_keys};
use super::pixels::{Pixels, Thumb};
use super::safety;
use crate::ctx::ImageTally;
use codado_core::config::{DesktopConfig, DesktopSignal};
use serde_json::{Value, json};
use std::collections::HashMap;

/// What the engine needs to know about the session and the user's settings.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    pub config: DesktopConfig,
    /// The model can see images (screenshots are attached only then).
    pub vision: bool,
    /// The stop hotkey as the indicator shows it ("Ctrl+Alt+Esc"), if one is registered.
    pub hotkey: Option<String>,
    /// The images of the conversation the model is sent, as the call started (the daemon counts
    /// them): what decides whether a full image is still there for a crop to refer to.
    pub images: ImageTally,
}

/// Why a call stopped before its end on someone else's initiative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The turn was cancelled (the Stop button).
    Cancelled,
    /// The user pressed the stop hotkey.
    Hotkey,
    /// The user moved the mouse or typed while the call ran.
    Takeover,
}

impl Stop {
    pub fn as_str(self) -> &'static str {
        match self {
            Stop::Cancelled => "cancelled",
            Stop::Hotkey => "hotkey",
            Stop::Takeover => "takeover",
        }
    }
}

/// What a session remembers between calls.
#[derive(Debug, Default)]
pub struct SessionState {
    /// The frame of the latest image of each target (`app:notepad`, `screen:0`): coordinates in
    /// the next call are pixels of that image.
    pub frames: HashMap<String, Frame>,
    /// The picture of each target the model has: its latest full image, with the changed parts
    /// sent since (see [`Seen`]).
    pub seen: HashMap<String, Seen>,
    /// Element references: number → (backend handle, target key).
    pub refs: HashMap<u32, (u64, String)>,
    pub next_ref: u32,
}

/// The model's picture of a target: what the end of an acting call compares the screen with, to
/// send only the part that changed (docs/DESKTOP_CONTROL_PLAN.md §2).
#[derive(Clone, Debug)]
pub struct Seen {
    /// The frame of the latest full image (a crop never replaces it).
    pub frame: Frame,
    /// A thumbnail of the picture (the full image, with the crops sent since patched in).
    pub thumb: Thumb,
    /// The windows over the target's area then, top first: a window not among them that shows
    /// now is new in front.
    pub stack: Vec<u64>,
    /// The conversation's images as the call that took the full image started.
    pub at: ImageTally,
}

/// A crop refers to the full image, so it is sent only while the full image is surely among the
/// images the model's requests carry: the daemon's converter sends the latest 20 images within
/// 20 MiB of base64 (`MAX_REQUEST_IMAGES`, `REQUEST_IMAGE_BUDGET`). Every image since the call
/// that took the full image counts, whatever tool attached it (the full image, zooms, crops,
/// other tools' images), the crop included: at most half of each limit, so the full image also
/// outlasts the next several images.
pub const CROP_IMAGES: u64 = 10;
/// See [`CROP_IMAGES`].
pub const CROP_IMAGE_BYTES: u64 = 10 << 20;
/// Image pixels around the changed area in a crop.
pub const CROP_MARGIN: i32 = 48;

impl SessionState {
    /// Every element handle the session holds (released when the session forgets them).
    pub fn handles(&self) -> Vec<u64> {
        self.refs.values().map(|(h, _)| *h).collect()
    }
}

/// An image for the model.
#[derive(Clone, Debug)]
pub struct Shot {
    pub png: Vec<u8>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub width: u32,
    #[cfg_attr(not(test), allow(dead_code))]
    pub height: u32,
    pub name: String,
}

#[derive(Debug)]
pub struct Outcome {
    pub text: String,
    pub shots: Vec<Shot>,
    pub is_error: bool,
    pub stopped: Option<Stop>,
    pub metadata: Value,
    /// A rule refused the call before it did anything (an off-limits app, whole-screen control
    /// off, desktop control paused).
    pub refused: bool,
    /// Actions that ran (or were attempted).
    pub actions_run: u32,
}

/// Poll interval of the settle wait.
const SETTLE_POLL_MS: u64 = 40;
/// The screen counts as settled after this long without a change.
const SETTLE_QUIET_MS: u64 = 120;
/// When nothing changed at all, how long to wait for a late reaction before moving on.
const SETTLE_NO_CHANGE_MS: u64 = 250;
/// Longest automatic settle wait after an action.
const SETTLE_MAX_MS: u64 = 2_000;
/// Input that arrives this long after codado's own still counts as codado's.
const OWN_INPUT_GRACE_MS: u64 = 150;
/// What `elements` says on a desktop without an accessibility tree.
const NO_ELEMENTS: &str = "0 elements: accessibility elements are not available on this desktop (no accessibility service answers); use the screenshot and coordinates";
/// The cursor moved by more than this many pixels from where codado left it: the user moved it.
const CURSOR_TOLERANCE: i32 = 3;
/// Elements fetched from the accessibility tree before filtering.
const ELEMENT_FETCH: usize = 4_000;
const WAIT_FOR_POLL_MS: u64 = 150;
/// Typed text goes out in chunks of at most this many characters (and a chunk ends after each
/// Enter and Tab), with the window in front checked before each one.
const TYPE_CHUNK: usize = 32;
/// After an Enter or Tab, how long the app gets to move the focus before the next chunk's check.
const CHUNK_SETTLE_MS: u64 = 60;

enum Line {
    Text(String),
    /// Index into `Run::element_lists`, formatted at the end with the final frame.
    Elements(usize),
    /// A changed region list, formatted at the end with the final frame.
    Changes(Vec<String>, Vec<Rect>, i64),
}

struct ElementList {
    items: Vec<(u32, ElementInfo)>,
    more: usize,
    query: Option<String>,
}

struct Resolved {
    /// `app:notepad` or `screen:0`.
    key: String,
    /// What the user and the model call it.
    label: String,
    /// The app's windows (z-order, top first); empty for the whole screen.
    windows: Vec<WindowInfo>,
    /// The window actions go to.
    main: Option<WindowInfo>,
    /// The screen area the target occupies.
    area: Rect,
}

struct Run<'a, B: Backend + ?Sized> {
    b: &'a mut B,
    batch: &'a Batch,
    st: &'a mut SessionState,
    policy: &'a Policy,
    stop: &'a dyn Fn() -> Option<Stop>,
    t: Resolved,
    /// The frame the model's coordinates in this call refer to.
    frame: Frame,
    /// The frame the next call's coordinates will refer to.
    next_frame: Frame,
    lines: Vec<Line>,
    element_lists: Vec<ElementList>,
    shots: Vec<Shot>,
    actions_meta: Vec<Value>,
    /// Where codado left the cursor, and when it last sent input.
    cursor: Point,
    injected_at: Option<u64>,
    input_baseline: u64,
    /// [`Backend::user_inputs`] when the indicator appeared (the platform tells the user's input
    /// from codado's).
    user_baseline: Option<u64>,
    shown_overlay: bool,
    /// The end-of-call image is this part of the full image: [x, y, width, height].
    crop: Option<[u32; 4]>,
}

/// Runs a call. `stop` is polled between steps and while waiting.
pub fn run<B: Backend + ?Sized>(b: &mut B, batch: &Batch, st: &mut SessionState, policy: &Policy, stop: &dyn Fn() -> Option<Stop>) -> Outcome {
    if batch.only_lists_apps() {
        return list_apps(b, batch, policy);
    }
    if batch.app.is_none() && !policy.config.whole_screen {
        let apps = b.windows().ok().map(|w| usable_apps(&w, &policy.config));
        return refused(whole_screen_off(apps.as_deref()));
    }
    let t = match resolve(b, batch, policy) {
        Ok(t) => t,
        Err(Refusal::Blocked(e)) => return refused(format!("Error: {e}")),
        Err(Refusal::Error(e)) => return error_outcome(format!("Error: {e}")),
    };
    let frame = st.frames.get(&t.key).copied().unwrap_or_else(|| Frame::for_area(t.area));
    let cursor = b.cursor();
    let input_baseline = b.last_input_ms();
    let mut run = Run {
        b,
        batch,
        st,
        policy,
        stop,
        next_frame: frame,
        frame,
        t,
        lines: Vec::new(),
        element_lists: Vec::new(),
        shots: Vec::new(),
        actions_meta: Vec::new(),
        cursor,
        injected_at: None,
        input_baseline,
        user_baseline: None,
        shown_overlay: false,
        crop: None,
    };
    run.go()
}

fn error_outcome(text: String) -> Outcome {
    Outcome { metadata: json!({ "error": true }), text, shots: Vec::new(), is_error: true, stopped: None, refused: false, actions_run: 0 }
}

/// A call a rule refused before it did anything.
pub fn refused(text: String) -> Outcome {
    Outcome { metadata: json!({ "error": true, "refused": true }), refused: true, ..error_outcome(text) }
}

/// The apps with open windows the tool may operate, sorted.
pub fn usable_apps(windows: &[WindowInfo], config: &DesktopConfig) -> Vec<String> {
    let mut apps: Vec<String> = windows
        .iter()
        .filter(|w| !w.transparent && !w.app.is_empty() && safety::window_blocked(w, config).is_none())
        .map(|w| w.app.clone())
        .collect();
    apps.sort_unstable();
    apps.dedup();
    apps
}

/// The refusal of a call without `app` while whole-screen control is off (`apps`: the apps it may
/// name instead, when they could be listed).
pub fn whole_screen_off(apps: Option<&[String]>) -> String {
    let which = match apps {
        Some([]) => "No app has a visible window now.".to_owned(),
        Some(apps) => format!("Apps with open windows: {}.", apps.join(", ")),
        None => "List them with {\"actions\": [{\"action\": \"apps\"}]}.".to_owned(),
    };
    format!(
        "Error: whole-screen control is off in Settings › Desktop control, so every call names the app it works in with `app` (its executable name without .exe). {which} Do not retry without `app`; if no single app will do, ask the user."
    )
}

fn list_apps<B: Backend + ?Sized>(b: &mut B, batch: &Batch, policy: &Policy) -> Outcome {
    let windows = match b.windows() {
        Ok(w) => w,
        Err(e) => return error_outcome(format!("Error: {e}")),
    };
    let mut apps: Vec<(String, usize, bool)> = Vec::new();
    for w in windows.iter().filter(|w| !w.transparent && !w.app.is_empty()) {
        let blocked = safety::blocked(&w.app, Some(&w.title), &policy.config).is_some();
        match apps.iter_mut().find(|(a, ..)| *a == w.app) {
            Some(entry) => {
                entry.1 += 1;
                entry.2 |= blocked;
            }
            None => apps.push((w.app.clone(), 1, blocked)),
        }
    }
    apps.sort_by(|a, b| a.0.cmp(&b.0));
    let list: Vec<String> = apps
        .iter()
        .map(|(a, n, blocked)| {
            let windows = if *n == 1 { String::new() } else { format!(" ({n} windows)") };
            let note = if *blocked { " — off-limits" } else { "" };
            format!("- {a}{windows}{note}")
        })
        .collect();
    let text = if list.is_empty() {
        "No app has a visible window.".to_owned()
    } else {
        format!("Apps with open windows (pass one as `app`):\n{}", list.join("\n"))
    };
    let metadata = json!({ "apps": apps.iter().map(|a| &a.0).collect::<Vec<_>>() });
    Outcome { text, shots: Vec::new(), is_error: false, stopped: None, metadata, refused: false, actions_run: batch.actions.len() as u32 }
}

/// Why a call cannot start.
enum Refusal {
    /// A rule: the app is off-limits, or cannot be given input.
    Blocked(String),
    Error(String),
}

impl From<String> for Refusal {
    fn from(e: String) -> Self {
        Refusal::Error(e)
    }
}

fn windows_of<'w>(all: &'w [WindowInfo], app: &str, window: Option<&str>) -> Vec<&'w WindowInfo> {
    // codado's own browser is not one of the app's windows (the user's own copy of it is).
    let mine: Vec<&WindowInfo> = all.iter().filter(|w| w.app == app && !w.transparent && !safety::codado_browser(w)).collect();
    match window.map(str::to_lowercase) {
        // Titled windows must match; untitled ones (menus, tooltips, popups) belong to whichever
        // window is in use.
        Some(f) => mine.into_iter().filter(|w| w.title.is_empty() || w.title.to_lowercase().contains(&f)).collect(),
        None => mine,
    }
}

fn union_area(windows: &[&WindowInfo], screens: &[Rect]) -> Rect {
    let desk = screens.iter().fold(Rect::default(), |a, s| a.union(s));
    windows.iter().filter(|w| !w.minimized).fold(Rect::default(), |a, w| a.union(&w.rect)).intersect(&desk)
}

fn resolve<B: Backend + ?Sized>(b: &mut B, batch: &Batch, policy: &Policy) -> Result<Resolved, Refusal> {
    let screens = b.screens()?;
    if screens.is_empty() {
        return Err(Refusal::Error("no display found".to_owned()));
    }
    let Some(app) = &batch.app else {
        let Some(area) = screens.get(batch.monitor).copied() else {
            return Err(Refusal::Error(format!("there is no monitor {} (this desktop has {}; 0 is the primary one)", batch.monitor, screens.len())));
        };
        let label = if screens.len() == 1 { "your screen".to_owned() } else { format!("monitor {}", batch.monitor) };
        return Ok(Resolved { key: format!("screen:{}", batch.monitor), label, windows: Vec::new(), main: None, area });
    };
    let all = b.windows()?;
    if let Some(why) = safety::blocked(app, None, &policy.config) {
        return Err(Refusal::Blocked(format!("codado does not operate `{app}`: {why}.")));
    }
    let mine = windows_of(&all, app, batch.window.as_deref());
    if mine.is_empty() && all.iter().any(|w| w.app == *app && safety::codado_browser(w)) {
        return Err(Refusal::Blocked(format!("codado does not operate `{app}` here: its open windows are codado's own browser. The agent uses that through the browser tool, and a page handed to the user is theirs to finish.")));
    }
    if mine.is_empty() {
        let any = windows_of(&all, app, None);
        if let (Some(f), false) = (&batch.window, any.is_empty()) {
            let titles: Vec<String> = any.iter().filter(|w| !w.title.is_empty()).map(|w| format!("\"{}\"", short(&w.title, 60))).collect();
            return Err(Refusal::Error(format!("no window of `{app}` has a title containing \"{f}\". Its windows: {}.", titles.join(", "))));
        }
        let mut apps: Vec<&str> = all.iter().filter(|w| !w.transparent && !w.app.is_empty()).map(|w| w.app.as_str()).collect();
        apps.sort_unstable();
        apps.dedup();
        return Err(Refusal::Error(format!(
            "no window of `{app}` is open. Apps with windows: {}. Start the app with the shell tool if needed, and pass its executable name without .exe.",
            apps.join(", ")
        )));
    }
    for w in &mine {
        if let Some(why) = safety::window_blocked(w, &policy.config) {
            return Err(Refusal::Blocked(format!("codado does not operate `{app}`: {why}.")));
        }
    }
    let fg = b.foreground();
    let titled: Vec<&&WindowInfo> = mine.iter().filter(|w| !w.title.is_empty()).collect();
    let main = titled
        .iter()
        .find(|w| Some(w.id) == fg)
        .or_else(|| titled.iter().find(|w| !w.minimized))
        .or_else(|| titled.first())
        .map(|w| (**w).clone())
        .unwrap_or_else(|| mine[0].clone());
    if b.elevated(main.pid) {
        return Err(Refusal::Blocked(format!(
            "`{app}` runs with administrator rights, so Windows does not let codado send it input. Run it without elevation, or do this step yourself."
        )));
    }
    let area = union_area(&mine, &screens);
    let label = if main.title.is_empty() { app.clone() } else { format!("{app} \u{201c}{}\u{201d}", short(&main.title, 50)) };
    Ok(Resolved { key: format!("app:{app}"), label, windows: mine.into_iter().cloned().collect(), main: Some(main), area })
}

/// What the end of an acting call sends of the target, the model having `seen` it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// Nothing changed: no image.
    Nothing,
    /// Only this part of the full image: [x, y, width, height] in its pixels.
    Crop([u32; 4]),
}

/// The part of the target worth sending (see [`Part`]), or `None` for the full image: the target
/// moved or was resized (another frame), a window came in front, the change is large or
/// scattered, or the full image may no longer reach the model ([`full_image_kept`]). `images`:
/// the conversation's images as the call started; `this_call`: the images the call attached so
/// far.
fn changed_part(seen: &Seen, frame: Frame, now: &Thumb, stack: &[u64], images: ImageTally, this_call: ImageTally) -> Option<Part> {
    if seen.frame != frame || stack.iter().any(|id| !seen.stack.contains(id)) || !full_image_kept(seen.at, images, this_call) {
        return None;
    }
    // Every changed sample counts, however few: a ticked box, a picked radio button or one typed
    // character changes only a few, and a model told "nothing changed" would act again.
    let Some(changed) = seen.thumb.changed_bounds(now) else {
        return Some(Part::Nothing);
    };
    let (x, y, w, h) = frame.rect_to_image(&changed);
    let (iw, ih) = (frame.img_w as i32, frame.img_h as i32);
    let (x0, y0) = ((x - CROP_MARGIN).clamp(0, iw), (y - CROP_MARGIN).clamp(0, ih));
    let (x1, y1) = ((x + w + CROP_MARGIN).clamp(0, iw), (y + h + CROP_MARGIN).clamp(0, ih));
    let (cw, ch) = (x1 - x0, y1 - y0);
    if cw <= 0 || ch <= 0 || i64::from(cw) * i64::from(ch) * 2 > i64::from(iw) * i64::from(ih) {
        return None;
    }
    Some(Part::Crop([x0 as u32, y0 as u32, cw as u32, ch as u32]))
}

/// Whether a full image taken by a call that started when the conversation had `at` images is
/// surely still sent to the model with one more image (the crop), the conversation having `now`
/// images and this call having attached `this_call` (see [`CROP_IMAGES`]). Fewer images than then:
/// the conversation was cut (the daemon also forgets the picture then, see `forget_images`).
fn full_image_kept(at: ImageTally, now: ImageTally, this_call: ImageTally) -> bool {
    if now.count < at.count || now.bytes < at.bytes {
        return false;
    }
    let count = now.count - at.count + this_call.count + 1;
    let bytes = now.bytes - at.bytes + this_call.bytes;
    count <= CROP_IMAGES && bytes <= CROP_IMAGE_BYTES
}

/// Splits typed text into the chunks sent one at a time: a chunk ends after a line break or a
/// Tab (they press Enter and Tab), or after `TYPE_CHUNK` characters; `\r\n` stays together.
fn typing_chunks(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut count = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        count += 1;
        let next = chars.peek().map(|(_, n)| *n);
        let breaks = c == '\n' || c == '\t' || (c == '\r' && next != Some('\n'));
        if breaks || (count >= TYPE_CHUNK && !(c == '\r' && next == Some('\n'))) {
            let end = i + c.len_utf8();
            out.push(&text[start..end]);
            start = end;
            count = 0;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// Whether an element is worth listing.
fn interesting(e: &ElementInfo) -> bool {
    if e.rect.is_empty() {
        return false;
    }
    match e.role.as_str() {
        "button" | "edit" | "hyperlink" | "menu item" | "list item" | "tree item" | "tab item" | "check box" | "radio button" | "combo box" | "slider"
        | "spinner" | "split button" | "document" | "data item" | "header item" | "menu" | "tab" => true,
        "text" | "image" | "group" | "pane" | "custom" | "list" | "tree" | "table" | "data grid" | "tool bar" | "status bar" | "title bar" => {
            let named = !e.name.trim().is_empty();
            (named && matches!(e.role.as_str(), "text" | "status bar")) || (named && (e.invokable || e.editable)) || (e.focusable && named && e.role != "pane")
        }
        _ => !e.name.trim().is_empty() && (e.invokable || e.editable),
    }
}

impl<B: Backend + ?Sized> Run<'_, B> {
    fn go(&mut self) -> Outcome {
        let acts = self.batch.acts();
        let before = if acts { self.snapshot() } else { None };
        if acts {
            self.show_overlay();
        }
        let mut failed = false;
        let mut stopped: Option<Stop> = None;
        let batch = self.batch;
        let total = batch.actions.len();
        for (i, (action, settle)) in batch.actions.iter().enumerate() {
            if let Some(s) = (self.stop)() {
                stopped = Some(s);
                break;
            }
            if i > 0 && self.took_over() {
                stopped = Some(Stop::Takeover);
                break;
            }
            let label = action.label();
            match self.action(action, *settle) {
                Ok(note) => {
                    let line = if note.is_empty() { format!("{}. {label}: done", i + 1) } else { format!("{}. {label}: {note}", i + 1) };
                    self.lines.push(Line::Text(line));
                    self.actions_meta.push(json!({ "label": label, "ok": true, "note": note }));
                }
                Err(Fail::Stop(s)) => {
                    self.actions_meta.push(json!({ "label": label, "ok": false, "note": s.as_str() }));
                    stopped = Some(s);
                    break;
                }
                Err(Fail::Error(e)) => {
                    self.lines.push(Line::Text(format!("{}. {label}: failed: {e}", i + 1)));
                    self.actions_meta.push(json!({ "label": label, "ok": false, "note": e }));
                    if i + 1 < total {
                        self.lines.push(Line::Text(format!("Actions {}–{total} did not run.", i + 2)));
                    }
                    failed = true;
                    break;
                }
            }
        }
        self.end_overlay(stopped);
        if let Some(s) = stopped {
            return self.stopped(s);
        }
        if acts && let Some(before) = before {
            self.report_changes(before);
        }
        if self.batch.screenshot {
            // After actions, the part that changed is enough (unless the call asked for a
            // screenshot itself).
            match self.screenshot("screenshot", acts && !self.batch.full_screenshot) {
                Ok(note) => self.lines.push(Line::Text(note)),
                Err(e) => {
                    self.lines.push(Line::Text(format!("Screenshot failed: {e}")));
                    failed = true;
                }
            }
        }
        self.st.frames.insert(self.t.key.clone(), self.next_frame);
        let text = self.render();
        let metadata = json!({
            "app": self.batch.app,
            "target": self.t.label,
            "actions": self.actions_meta,
            "image": { "width": self.next_frame.img_w, "height": self.next_frame.img_h, "scale": (self.next_frame.scale() * 1000.0).round() / 1000.0 },
            "screenshots": self.shots.len(),
            "crop": self.crop.map(|[x, y, w, h]| json!({ "x": x, "y": y, "width": w, "height": h })),
        });
        let actions_run = self.actions_meta.len() as u32;
        Outcome { text, shots: std::mem::take(&mut self.shots), is_error: failed, stopped: None, metadata, refused: false, actions_run }
    }

    fn stopped(&mut self, s: Stop) -> Outcome {
        let done = self.actions_meta.iter().filter(|a| a["ok"] == true).count();
        let text = match s {
            Stop::Hotkey => format!(
                "The user pressed the stop hotkey, so desktop control stopped after {done} of {} actions and the turn is ending. Do not continue controlling the desktop; wait for the user.",
                self.batch.actions.len()
            ),
            Stop::Takeover => format!(
                "The user moved the mouse or typed while codado was acting, so the call stopped after {done} of {} actions. Do not take the mouse back: tell the user what is left to do, or ask whether to continue.",
                self.batch.actions.len()
            ),
            Stop::Cancelled => format!("Stopped after {done} of {} actions.", self.batch.actions.len()),
        };
        let mut lines: Vec<String> = Vec::new();
        for l in &self.lines {
            if let Line::Text(t) = l {
                lines.push(t.clone());
            }
        }
        lines.push(text);
        Outcome {
            text: lines.join("\n"),
            shots: Vec::new(),
            is_error: true,
            stopped: Some(s),
            metadata: json!({ "app": self.batch.app, "target": self.t.label, "actions": self.actions_meta, "stopped": s.as_str() }),
            refused: false,
            actions_run: self.actions_meta.len() as u32,
        }
    }

    fn render(&mut self) -> String {
        let mut out: Vec<String> = Vec::new();
        let lines = std::mem::take(&mut self.lines);
        for line in &lines {
            match line {
                Line::Text(t) => out.push(t.clone()),
                Line::Elements(i) => out.push(self.format_elements(*i)),
                Line::Changes(parts, regions, area) => {
                    let mut parts = parts.clone();
                    if !regions.is_empty() {
                        let boxes: Vec<String> = regions
                            .iter()
                            .map(|r| {
                                let (x, y, w, h) = self.next_frame.rect_to_image(r);
                                format!("{x},{y} {w}x{h}")
                            })
                            .collect();
                        let changed: i64 = regions.iter().map(Rect::area).sum();
                        let pct = if *area > 0 { (changed * 100 / area).clamp(1, 100) } else { 0 };
                        parts.push(format!("pixels changed in {} ({pct}% of the image)", boxes.join(", ")));
                    }
                    if parts.is_empty() {
                        out.push("Changes: nothing visible changed.".to_owned());
                    } else {
                        out.push(format!("Changes: {}.", parts.join("; ")));
                    }
                }
            }
        }
        out.join("\n")
    }

    fn format_elements(&self, i: usize) -> String {
        let list = &self.element_lists[i];
        if list.items.is_empty() {
            return match &list.query {
                Some(q) => format!("No element matches \"{q}\"."),
                None => "No accessible elements found (the app may draw its own controls: use the screenshot and coordinates).".to_owned(),
            };
        }
        let mut out = String::new();
        for (n, e) in &list.items {
            let (cx, cy) = self.next_frame.to_image(e.rect.center());
            let (_, _, w, h) = self.next_frame.rect_to_image(&e.rect);
            let mut line = format!("[e{n}] {}", e.role);
            if !e.name.trim().is_empty() {
                line.push_str(&format!(" \"{}\"", short(e.name.trim(), 80)));
            }
            line.push_str(&format!(" at {cx},{cy} ({w}x{h})"));
            let mut flags: Vec<String> = Vec::new();
            if !e.enabled {
                flags.push("disabled".into());
            }
            if e.focused {
                flags.push("focused".into());
            }
            match e.toggled {
                Some(true) => flags.push("checked".into()),
                Some(false) => flags.push("unchecked".into()),
                None => {}
            }
            match e.expanded {
                Some(true) => flags.push("expanded".into()),
                Some(false) => flags.push("collapsed".into()),
                None => {}
            }
            if e.selected == Some(true) {
                flags.push("selected".into());
            }
            if e.password {
                flags.push("password".into());
            } else if let Some(v) = e.value.as_deref().filter(|v| !v.is_empty() && *v != e.name) {
                flags.push(format!("value \"{}\"", short(v, 80)));
            }
            if !flags.is_empty() {
                line.push_str(&format!(" {}", flags.join(", ")));
            }
            out.push_str(&line);
            out.push('\n');
        }
        if list.more > 0 {
            out.push_str(&format!("… {} more; narrow with `query` or raise `max`.\n", list.more));
        }
        out.pop();
        out
    }

    // ---- snapshots and change reports ------------------------------------------------------

    /// What the change report compares against: the target's pixels, windows and focus.
    fn snapshot(&mut self) -> Option<(Thumb, Vec<WindowInfo>, Option<u64>)> {
        let thumb = self.b.capture(self.t.area).ok()?.thumb();
        let windows = self.b.windows().ok()?;
        Some((thumb, windows, self.b.foreground()))
    }

    fn report_changes(&mut self, (before, windows_before, fg_before): (Thumb, Vec<WindowInfo>, Option<u64>)) {
        let Ok(after) = self.b.capture(before.area).map(|p| p.thumb()) else { return };
        let regions = before.changed_regions(&after, 3);
        let regions = if before.differs(&after) { regions } else { Vec::new() };
        let mut parts: Vec<String> = Vec::new();
        if let Ok(now) = self.b.windows() {
            let fg = self.b.foreground();
            let relevant = |w: &WindowInfo| match &self.batch.app {
                Some(app) => w.app == *app,
                None => true,
            };
            for w in now.iter().filter(|w| relevant(w) && !w.transparent && !w.title.is_empty()) {
                match windows_before.iter().find(|b| b.id == w.id) {
                    None => parts.push(format!("new window \u{201c}{}\u{201d}{}", short(&w.title, 60), self.app_suffix(w))),
                    Some(b) if b.title != w.title => parts.push(format!("window title is now \u{201c}{}\u{201d}", short(&w.title, 60))),
                    _ => {}
                }
            }
            for b in windows_before.iter().filter(|w| relevant(w) && !w.transparent && !w.title.is_empty()) {
                if !now.iter().any(|w| w.id == b.id) {
                    parts.push(format!("window \u{201c}{}\u{201d} closed", short(&b.title, 60)));
                }
            }
            if fg != fg_before
                && let Some(w) = now.iter().find(|w| Some(w.id) == fg)
            {
                if safety::window_blocked(w, &self.policy.config).is_some() {
                    parts.push(format!("{} is now in front (codado does not operate it)", w.app));
                } else if !w.title.is_empty() {
                    parts.push(format!("in front: \u{201c}{}\u{201d}{}", short(&w.title, 60), self.app_suffix(w)));
                }
            }
        }
        if let Some(f) = self.b.focused() {
            let mut focus = format!("focus: {}", f.role);
            if !f.name.trim().is_empty() {
                focus.push_str(&format!(" \"{}\"", short(f.name.trim(), 60)));
            }
            if !f.password
                && let Some(v) = f.value.as_deref().filter(|v| !v.is_empty())
            {
                focus.push_str(&format!(" = \"{}\"", short(v, 80)));
            }
            parts.push(focus);
        }
        self.lines.push(Line::Changes(parts, regions, before.area.area()));
    }

    fn app_suffix(&self, w: &WindowInfo) -> String {
        match &self.batch.app {
            Some(_) => String::new(),
            None => format!(" ({})", w.app),
        }
    }

    // ---- images ---------------------------------------------------------------------------

    /// The current area of the target (windows move and dialogs open during a call).
    fn current_area(&mut self) -> Result<(Rect, Vec<WindowInfo>), String> {
        if self.batch.app.is_none() {
            return Ok((self.t.area, Vec::new()));
        }
        let all = self.b.windows()?;
        let screens = self.b.screens()?;
        let app = self.batch.app.clone().unwrap_or_default();
        let mine = windows_of(&all, &app, self.batch.window.as_deref());
        if mine.is_empty() {
            return Err(format!("no window of `{app}` is open any more"));
        }
        let area = union_area(&mine, &screens);
        if area.is_empty() {
            return Err(format!("every window of `{app}` is minimized; use activate first"));
        }
        Ok((area, all))
    }

    /// Captures an area; for an app, everything that is not one of its windows is painted grey.
    /// On the whole screen, the windows codado does not operate (codado itself, credential
    /// prompts, password managers, terminals...) are painted grey.
    fn capture_masked(&mut self, area: Rect, order: &[WindowInfo]) -> Result<Pixels, String> {
        let mut px = self.b.capture(area)?;
        if let Some(app) = &self.batch.app {
            let filter = self.batch.window.as_deref().map(str::to_lowercase);
            let z: Vec<(Rect, bool)> = order
                .iter()
                .filter(|w| !w.transparent && !w.minimized)
                .map(|w| {
                    let mine = w.app == *app && filter.as_ref().is_none_or(|f| w.title.is_empty() || w.title.to_lowercase().contains(f));
                    (w.rect, mine)
                })
                .collect();
            px.mask_to(&z);
        } else {
            let all = self.b.windows()?;
            let visible = all.iter().filter(|w| !w.transparent && !w.minimized);
            let mut z: Vec<(Rect, bool)> = visible.map(|w| (w.rect, safety::window_blocked(w, &self.policy.config).is_none())).collect();
            if z.iter().any(|(_, ok)| !ok) {
                // The desktop itself (no window) stays visible.
                z.push((area, true));
                px.mask_to(&z);
            }
        }
        Ok(px)
    }

    /// An image of the target. `changed_only`: when the model already has a full image of it in
    /// the same frame and no window came in front since, only the part that changed since that
    /// image is attached (nothing when nothing changed); a full image otherwise.
    fn screenshot(&mut self, name: &str, changed_only: bool) -> Result<String, String> {
        let (area, order) = self.current_area()?;
        let frame = Frame::for_area(area);
        self.next_frame = frame;
        if !self.policy.vision {
            return Ok(format!(
                "No screenshot: the current model cannot view images. Coordinates in later calls are pixels of a {}x{} image of {} (use elements and refs).",
                frame.img_w, frame.img_h, self.t.label
            ));
        }
        let px = self.capture_masked(area, &order)?;
        let thumb = px.thumb();
        let stack = self.stack(area, &order);
        let what = if self.batch.app.is_some() { "other apps greyed out" } else { "windows codado does not operate greyed out" };
        let key = self.t.key.clone();
        let mut this_call = ImageTally::default();
        for s in &self.shots {
            this_call.add(s.png.len() as u64);
        }
        let part = if changed_only {
            self.st.seen.get(&key).and_then(|seen| changed_part(seen, frame, &thumb, &stack, self.policy.images, this_call))
        } else {
            None
        };
        match part {
            Some(Part::Nothing) => {
                return Ok(format!(
                    "No screenshot: nothing visible changed since the latest {}x{} image of {}. Coordinates in later calls stay pixels of that image.",
                    frame.img_w, frame.img_h, self.t.label
                ));
            }
            Some(Part::Crop([x, y, w, h])) => {
                let png = px.png_part(frame.img_w, frame.img_h, [x, y, w, h])?;
                self.shots.push(Shot { png, width: w, height: h, name: format!("desktop-{name}-{}.png", self.shots.len() + 1) });
                self.crop = Some([x, y, w, h]);
                if let Some(seen) = self.st.seen.get_mut(&key) {
                    // The model's picture now has the crop in it: every sample the crop shows,
                    // up to its very edges (a crop at the image's edge included).
                    seen.thumb.patch(&thumb, &frame.image_span_to_screen([x, y, w, h]));
                    seen.stack = stack;
                }
                return Ok(format!(
                    "Screenshot attached: only the part of {} that changed since the latest full image ({what}): {w}x{h} pixels, from ({x}, {y}) to ({}, {}) of the {}x{} image. Coordinates in later calls stay pixels of the full {}x{} image: a point (a, b) of this part is ({x} + a, {y} + b) there.",
                    self.t.label,
                    x + w,
                    y + h,
                    frame.img_w,
                    frame.img_h,
                    frame.img_w,
                    frame.img_h
                ));
            }
            None => {}
        }
        let png = px.png(frame.img_w, frame.img_h)?;
        let scale = if frame.scale() < 0.999 { format!(", scaled {:.2}× from {}x{} screen pixels", frame.scale(), area.w, area.h) } else { String::new() };
        self.shots.push(Shot { png, width: frame.img_w, height: frame.img_h, name: format!("desktop-{name}-{}.png", self.shots.len() + 1) });
        self.crop = None;
        self.st.seen.insert(key, Seen { frame, thumb, stack, at: self.policy.images });
        Ok(format!(
            "Screenshot attached: {} ({what}), {}x{}{scale}. Coordinates in later calls are pixels of this image.",
            self.t.label, frame.img_w, frame.img_h
        ))
    }

    /// The windows over the target's area, top first: for an app, down to its lowest window (what
    /// is below never shows); on the whole screen, all.
    fn stack(&mut self, area: Rect, order: &[WindowInfo]) -> Vec<u64> {
        let all = if order.is_empty() { self.b.windows().unwrap_or_default() } else { order.to_vec() };
        let over: Vec<&WindowInfo> = all.iter().filter(|w| !w.transparent && !w.minimized && !w.rect.intersect(&area).is_empty()).collect();
        let end = match &self.batch.app {
            Some(app) => {
                let filter = self.batch.window.as_deref().map(str::to_lowercase);
                let mine = |w: &WindowInfo| w.app == *app && filter.as_ref().is_none_or(|f| w.title.is_empty() || w.title.to_lowercase().contains(f));
                over.iter().rposition(|w| mine(w)).map_or(0, |i| i + 1)
            }
            None => over.len(),
        };
        over[..end].iter().map(|w| w.id).collect()
    }

    fn zoom(&mut self, region: [f64; 4]) -> Result<String, String> {
        let (ix0, iy0, ix1, iy1) = self.image_coords(region[0], region[1], region[2], region[3]);
        let screen = self.frame.image_rect_to_screen(ix0, iy0, ix1, iy1);
        let (_, order) = self.current_area()?;
        let area = screen.intersect(&self.b.screens()?.iter().fold(Rect::default(), |a, s| a.union(s)));
        if area.is_empty() {
            return Err("the zoom region is outside the screen".to_owned());
        }
        if !self.policy.vision {
            return Err("the current model cannot view images; use elements instead".to_owned());
        }
        let px = self.capture_masked(area, &order)?;
        // Small regions are enlarged (up to 4×, whole factors stay crisp) so small text is legible.
        let (fw, fh) = fit(area.w as u32, area.h as u32);
        let factor = if fw < area.w as u32 { 1.0 } else { (800.0 / area.w.max(1) as f64).min(600.0 / area.h.max(1) as f64).clamp(1.0, 4.0).floor() };
        let (w, h) = if factor > 1.0 { ((area.w as f64 * factor) as u32, (area.h as f64 * factor) as u32) } else { (fw, fh) };
        let (w, h) = fit(w, h);
        let png = px.png(w, h)?;
        self.shots.push(Shot { png, width: w, height: h, name: format!("desktop-zoom-{}.png", self.shots.len() + 1) });
        Ok(format!("zoom attached ({w}x{h}); it is for reading only: coordinates stay those of the main screenshot"))
    }

    // ---- coordinates ----------------------------------------------------------------------

    fn image_coords(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> (f64, f64, f64, f64) {
        match self.batch.coords {
            Coords::Image => (x0, y0, x1, y1),
            Coords::Norm1000 => {
                let (w, h) = (self.frame.img_w as f64, self.frame.img_h as f64);
                (x0 / 1000.0 * w, y0 / 1000.0 * h, x1 / 1000.0 * w, y1 / 1000.0 * h)
            }
        }
    }

    /// The screen point a target names.
    fn point(&mut self, t: &Target) -> Result<Point, String> {
        match t {
            Target::Point(x, y) => {
                let (ix, iy, ..) = self.image_coords(*x, *y, 0.0, 0.0);
                let (w, h) = (self.frame.img_w as f64, self.frame.img_h as f64);
                if ix < -0.5 || iy < -0.5 || ix > w + 0.5 || iy > h + 0.5 {
                    let unit = if self.batch.coords == Coords::Norm1000 { " (0–1000 scale)" } else { "" };
                    return Err(format!(
                        "({x}, {y}){unit} is outside the latest image of {} ({}x{}); take a screenshot to get current coordinates",
                        self.t.label, self.frame.img_w, self.frame.img_h
                    ));
                }
                Ok(self.frame.to_screen(ix.clamp(0.0, w - 1.0), iy.clamp(0.0, h - 1.0)))
            }
            Target::Ref(r) => {
                let e = self.element_of(r)?;
                if !e.enabled {
                    return Err(format!("{r} ({} \"{}\") is disabled", e.role, short(&e.name, 40)));
                }
                Ok(e.rect.center())
            }
        }
    }

    fn element_of(&mut self, r: &str) -> Result<ElementInfo, String> {
        let n: u32 = r.trim_start_matches('e').parse().map_err(|_| format!("`{r}` is not an element reference"))?;
        let Some((handle, key)) = self.st.refs.get(&n).cloned() else {
            return Err(format!("{r} is not in the latest element list; call elements again"));
        };
        if key != self.t.key {
            return Err(format!("{r} belongs to another app; call elements for this one"));
        }
        match self.b.element(handle)? {
            Some(e) if !e.rect.is_empty() => Ok(e),
            Some(_) => Err(format!("{r} is not on screen now (scrolled away or hidden)")),
            None => Err(format!("{r} is gone (the window changed); call elements again")),
        }
    }

    // ---- safety ----------------------------------------------------------------------------

    fn target_ids(&self) -> Vec<u64> {
        self.t.windows.iter().map(|w| w.id).collect()
    }

    /// Refreshes the app's windows (dialogs come and go during a call).
    fn refresh_windows(&mut self) -> Result<Vec<WindowInfo>, String> {
        let all = self.b.windows()?;
        if let Some(app) = self.batch.app.clone() {
            let mine: Vec<WindowInfo> = windows_of(&all, &app, self.batch.window.as_deref()).into_iter().cloned().collect();
            if mine.is_empty() {
                return Err(format!("no window of `{app}` is open any more"));
            }
            for w in &mine {
                if let Some(why) = safety::window_blocked(w, &self.policy.config) {
                    return Err(format!("codado does not operate this window: {why}"));
                }
            }
            self.t.windows = mine;
        }
        Ok(all)
    }

    /// Brings the app to the front when another window is there.
    fn ensure_front(&mut self) -> Result<(), Fail> {
        let all = self.refresh_windows()?;
        let fg = self.b.foreground();
        if self.batch.app.is_none() {
            if let Some(w) = all.iter().find(|w| Some(w.id) == fg)
                && let Some(why) = safety::window_blocked(w, &self.policy.config)
            {
                return Err(Fail::Error(format!("the window in front is {} and codado does not operate it: {why}", w.app)));
            }
            return Ok(());
        }
        if fg.is_some_and(|f| self.target_ids().contains(&f)) {
            return Ok(());
        }
        let main = self.t.windows.iter().find(|w| !w.title.is_empty()).cloned().unwrap_or_else(|| self.t.windows[0].clone());
        self.b.activate(main.id)?;
        // Activating may send a key press of codado's own.
        self.mark_input();
        self.sleep(60)?;
        self.refresh_windows()?;
        if !self.b.foreground().is_some_and(|f| self.target_ids().contains(&f)) {
            return Err(Fail::Error(format!("could not bring {} to the front (another window keeps focus); use activate, or ask the user", self.t.label)));
        }
        self.t.main = Some(main);
        self.show_overlay();
        Ok(())
    }

    /// Between the chords and typed chunks of one action: the window in front must still be one
    /// the call may type into (a window of the app; on the whole screen, one codado operates).
    /// Nothing is brought forward here: a window that took the focus during the action (the app
    /// closed, another app's dialog, codado itself) stops it.
    fn guard_front(&mut self) -> Result<(), Fail> {
        let all = self.refresh_windows()?;
        let fg = self.b.foreground();
        let front = all.iter().find(|w| Some(w.id) == fg);
        if let Some(w) = front
            && let Some(why) = safety::window_blocked(w, &self.policy.config)
        {
            return Err(Fail::Error(format!("stopped: the window in front is now {} and codado does not operate it: {why}", w.app)));
        }
        if let Some(app) = &self.batch.app
            && !front.is_some_and(|w| w.app == *app)
        {
            return Err(Fail::Error(format!(
                "stopped: {} is no longer in front (another window took the focus during the action); take a screenshot to see what happened",
                self.t.label
            )));
        }
        Ok(())
    }

    /// Checks that a pointer action at `p` lands on the app (or, for the whole screen, on an app
    /// codado may operate).
    fn guard_point(&mut self, p: Point) -> Result<(), Fail> {
        let screens = self.b.screens()?;
        if !screens.iter().any(|s| s.contains(p)) {
            return Err(Fail::Error("that point is outside every screen".to_owned()));
        }
        if self.batch.app.is_some() {
            self.ensure_front()?;
        }
        let all = self.refresh_windows()?;
        let hit = self.b.window_at(p);
        let info = hit.and_then(|id| all.iter().find(|w| w.id == id));
        match &self.batch.app {
            Some(app) => {
                if hit.is_some_and(|id| self.target_ids().contains(&id)) {
                    return Ok(());
                }
                let (ix, iy) = self.frame.to_image(p);
                Err(Fail::Error(match info {
                    Some(w) if w.app != *app => format!(
                        "({ix}, {iy}) is covered by {} \u{201c}{}\u{201d}, not {app}; take a screenshot to see the current layout",
                        w.app,
                        short(&w.title, 40)
                    ),
                    _ => format!("({ix}, {iy}) is not on a window of {app}; take a screenshot to see the current layout"),
                }))
            }
            None => match info {
                Some(w) => match safety::window_blocked(w, &self.policy.config) {
                    Some(why) => Err(Fail::Error(format!("that point is on {}, which codado does not operate: {why}", w.app))),
                    None => Ok(()),
                },
                None => Ok(()),
            },
        }
    }

    /// Checks where a drag ends: on the app or bare desktop space (for an app), or anywhere but a
    /// window codado does not operate (on the whole screen).
    fn guard_drop(&mut self, p: Point) -> Result<(), Fail> {
        let screens = self.b.screens()?;
        if !screens.iter().any(|s| s.contains(p)) {
            return Err(Fail::Error("the drag ends outside every screen".to_owned()));
        }
        let all = self.refresh_windows()?;
        let Some(w) = self.b.window_at(p).and_then(|id| all.iter().find(|w| w.id == id)) else { return Ok(()) };
        if let Some(why) = safety::window_blocked(w, &self.policy.config) {
            return Err(Fail::Error(format!("the drag would end on {}, which codado does not operate: {why}", w.app)));
        }
        match &self.batch.app {
            Some(app) if w.app != *app => {
                let (ix, iy) = self.frame.to_image(p);
                Err(Fail::Error(format!("the drag would end at ({ix}, {iy}) on {} \u{201c}{}\u{201d}, not {app}", w.app, short(&w.title, 40))))
            }
            _ => Ok(()),
        }
    }

    /// Refuses text input into a password field.
    fn guard_text(&mut self) -> Result<(), String> {
        if let Some(f) = self.b.focused()
            && (f.password || (f.role == "edit" && safety::secret_field_name(&f.name)))
        {
            return Err(format!(
                "the focused field ({} \"{}\") is a password or secret field: codado never types passwords. Ask the user to fill it in.",
                f.role,
                short(&f.name, 40)
            ));
        }
        Ok(())
    }

    fn guard_chord(&self, c: &Chord) -> Result<(), String> {
        let registered = self.policy.hotkey.as_deref().and_then(|h| parse_keys(&h.to_lowercase()).ok()).is_some_and(|k| k.len() == 1 && k[0].label() == c.label());
        if registered || (c.has(Named::Ctrl) && c.has(Named::Alt) && c.key == Some(Key::Named(Named::Escape))) {
            return Err(format!("{} is codado's stop hotkey", c.label()));
        }
        if c.is_system() {
            return Err(format!(
                "{} is a system shortcut (it switches, closes or opens windows beyond {}), so codado does not send it; use the app's own menus and buttons, or click the window you want",
                c.label(),
                self.t.label
            ));
        }
        Ok(())
    }

    /// What the indicator shows of the target: the main window's title and frame (as it is now,
    /// when `fresh`), or the screen.
    fn indicator(&mut self, acting: bool, fresh: bool) -> Overlay {
        let main = match (&self.t.main, fresh) {
            (Some(w), true) => self.b.windows().ok().and_then(|all| all.into_iter().find(|x| x.id == w.id)),
            (main, _) => main.clone(),
        };
        let label = match &main {
            Some(w) if !w.title.is_empty() => short(&w.title, 50),
            _ => self.t.label.clone(),
        };
        let rect = main.as_ref().filter(|w| !w.minimized && !w.rect.is_empty()).map(|w| w.rect);
        Overlay { label, rect, window: main.map(|w| w.id), acting }
    }

    fn show_overlay(&mut self) {
        let o = self.indicator(true, false);
        self.b.overlay(Some(o));
        self.shown_overlay = true;
        if self.user_baseline.is_none() {
            self.user_baseline = self.b.user_inputs();
        }
    }

    /// The indicator once the actions are over. `signal = "turn"`: dimmed until the turn ends
    /// (the model may act again), whether or not this call acted; `"call"`: hidden. A stop (the
    /// hotkey, the Stop button) hides it at once: the turn is ending.
    fn end_overlay(&mut self, stopped: Option<Stop>) {
        // A call that never looked at the stop (it had no actions) asks now: its turn may have
        // ended while it waited for the worker, and a dimmed indicator would outlive it.
        let stopping = matches!(stopped.or_else(|| (self.stop)()), Some(Stop::Hotkey | Stop::Cancelled));
        if self.policy.config.signal == DesktopSignal::Turn && !stopping {
            let o = self.indicator(false, true);
            self.b.overlay(Some(o));
        } else if self.shown_overlay || stopping {
            self.b.overlay(None);
        }
    }

    // ---- input tracking ---------------------------------------------------------------------

    fn mark_input(&mut self) {
        self.injected_at = Some(self.b.now_ms());
        self.cursor = self.b.cursor();
    }

    /// Whether someone else moved the mouse or typed since codado's last input.
    fn took_over(&mut self) -> bool {
        // Exact where the platform tells the user's own input from codado's (an app moving the
        // cursor, or codado's input landing late on a busy machine, is not a takeover).
        if let (Some(base), Some(now)) = (self.user_baseline, self.b.user_inputs()) {
            return now > base;
        }
        if self.b.cursor().distance(self.cursor) > CURSOR_TOLERANCE {
            return true;
        }
        let last = self.b.last_input_ms();
        let ours = self.injected_at.map_or(self.input_baseline, |t| t + OWN_INPUT_GRACE_MS);
        last > ours.max(self.input_baseline)
    }

    fn check(&mut self) -> Result<(), Fail> {
        if let Some(s) = (self.stop)() {
            return Err(Fail::Stop(s));
        }
        if self.took_over() {
            // The stop hotkey's last key is the user's input too: give its message a moment, so
            // a press of the hotkey stops as one.
            self.b.sleep_ms(80);
            return Err(Fail::Stop((self.stop)().unwrap_or(Stop::Takeover)));
        }
        Ok(())
    }

    fn sleep(&mut self, ms: u64) -> Result<(), Fail> {
        let end = self.b.now_ms() + ms;
        loop {
            self.check()?;
            let now = self.b.now_ms();
            if now >= end {
                return Ok(());
            }
            self.b.sleep_ms((end - now).min(25));
        }
    }

    /// Waits until the target stops changing (see the constants). Returns a note for the result.
    fn settle(&mut self, max_ms: u64) -> Result<String, Fail> {
        let area = match self.current_area() {
            Ok((a, _)) => a,
            Err(_) => return Ok(String::new()),
        };
        let start = self.b.now_ms();
        let Ok(mut prev) = self.b.capture(area).map(|p| p.thumb()) else { return Ok(String::new()) };
        let mut changed = false;
        let mut last_change = start;
        loop {
            self.sleep(SETTLE_POLL_MS)?;
            let now = self.b.now_ms();
            let Ok(cur) = self.b.capture(area).map(|p| p.thumb()) else { return Ok(String::new()) };
            if prev.differs(&cur) {
                changed = true;
                last_change = now;
            }
            prev = cur;
            if changed && now - last_change >= SETTLE_QUIET_MS {
                return Ok(String::new());
            }
            if !changed && now - start >= SETTLE_NO_CHANGE_MS {
                return Ok(String::new());
            }
            if now - start >= max_ms {
                return Ok(format!("still changing after {} ms (an animation or loading)", now - start));
            }
        }
    }

    // ---- actions -----------------------------------------------------------------------------

    fn action(&mut self, a: &Action, settle: bool) -> Result<String, Fail> {
        let note = match a {
            Action::Screenshot => self.screenshot("step", false)?,
            Action::Zoom { region } => self.zoom(*region)?,
            Action::Elements { query, max } => self.elements(query.clone(), *max)?,
            Action::Windows => self.windows()?,
            Action::Apps => return Err(Fail::Error("`apps` lists every app; call it on its own, without `app`".to_owned())),
            Action::Activate => {
                let Some(main) = self.t.main.clone() else {
                    return Err(Fail::Error("activate needs an `app`".to_owned()));
                };
                self.b.activate(main.id)?;
                self.mark_input();
                self.sleep(60)?;
                self.refresh_windows()?;
                if !self.b.foreground().is_some_and(|f| self.target_ids().contains(&f)) {
                    return Err(Fail::Error(format!("could not bring {} to the front", self.t.label)));
                }
                self.show_overlay();
                String::new()
            }
            Action::Click { at, button, count, mods } => {
                let p = self.point(at)?;
                self.guard_point(p)?;
                for m in mods {
                    self.b.key(Key::Named(*m), true)?;
                }
                let r = self.click(p, *button, *count);
                for m in mods.iter().rev() {
                    let _ = self.b.key(Key::Named(*m), false);
                }
                r?;
                self.mark_input();
                String::new()
            }
            Action::Move { at } => {
                let p = self.point(at)?;
                self.guard_point(p)?;
                self.b.mouse_move(p)?;
                self.mark_input();
                String::new()
            }
            Action::Drag { from, to } => {
                let p0 = self.point(from)?;
                let p1 = self.point(to)?;
                self.guard_point(p0)?;
                self.guard_drop(p1)?;
                self.drag(p0, p1)?;
                self.mark_input();
                String::new()
            }
            Action::Scroll { at, direction, amount } => {
                let p = match at {
                    Some(t) => self.point(t)?,
                    None => match &self.t.main {
                        Some(w) => w.rect.center(),
                        None => self.b.cursor(),
                    },
                };
                self.guard_point(p)?;
                self.b.mouse_move(p)?;
                self.b.sleep_ms(15);
                let n = *amount as i32;
                let (dy, dx) = match direction {
                    Direction::Down => (n, 0),
                    Direction::Up => (-n, 0),
                    Direction::Right => (0, n),
                    Direction::Left => (0, -n),
                };
                self.b.wheel(dy, dx)?;
                self.mark_input();
                String::new()
            }
            Action::Type { text } => {
                self.ensure_front()?;
                self.guard_text()?;
                let mut after_break = false;
                for (i, chunk) in typing_chunks(text).into_iter().enumerate() {
                    if i > 0 {
                        // Enter or Tab may have moved the focus (another window, a password field).
                        self.b.sleep_ms(if after_break { CHUNK_SETTLE_MS } else { 12 });
                        self.guard_front()?;
                        self.guard_text()?;
                    }
                    self.b.text(chunk)?;
                    self.mark_input();
                    after_break = chunk.ends_with(['\n', '\r', '\t']);
                }
                String::new()
            }
            Action::Key { chords, repeat } => {
                for c in chords {
                    self.guard_chord(c)?;
                }
                self.ensure_front()?;
                if chords.iter().any(Chord::enters_text) {
                    self.guard_text()?;
                }
                let mut first = true;
                for _ in 0..*repeat {
                    for c in chords {
                        if !first {
                            // The last chord may have closed or switched the window.
                            self.guard_front()?;
                            if c.enters_text() {
                                self.guard_text()?;
                            }
                        }
                        first = false;
                        self.chord(c)?;
                        self.b.sleep_ms(12);
                    }
                }
                self.mark_input();
                String::new()
            }
            Action::SetValue { r, value } => {
                let e = self.element_of(r)?;
                if e.password || (e.role == "edit" && safety::secret_field_name(&e.name)) {
                    return Err(Fail::Error(format!("{r} is a password or secret field: codado never types passwords. Ask the user to fill it in.")));
                }
                if !e.editable {
                    return Err(Fail::Error(format!("{r} ({} \"{}\") has no settable value; click it and type instead", e.role, short(&e.name, 40))));
                }
                self.b.set_value(e.handle, value)?;
                self.mark_input();
                String::new()
            }
            Action::Invoke { r } => {
                let e = self.element_of(r)?;
                if !e.enabled {
                    return Err(Fail::Error(format!("{r} ({} \"{}\") is disabled", e.role, short(&e.name, 40))));
                }
                let did = self.b.invoke(e.handle)?;
                self.mark_input();
                did
            }
            Action::Wait { ms } => {
                self.sleep(*ms)?;
                String::new()
            }
            Action::WaitFor { until, timeout_ms } => self.wait_for(until, *timeout_ms)?,
        };
        if a.acts() && settle {
            let s = self.settle(SETTLE_MAX_MS)?;
            if !s.is_empty() {
                return Ok(if note.is_empty() { s } else { format!("{note}; {s}") });
            }
        }
        Ok(note)
    }

    fn click(&mut self, p: Point, button: Button, count: u8) -> Result<(), String> {
        self.b.mouse_move(p)?;
        self.b.sleep_ms(15);
        for i in 0..count.max(1) {
            if i > 0 {
                self.b.sleep_ms(40);
            }
            self.b.mouse_button(button, true)?;
            self.b.sleep_ms(25);
            self.b.mouse_button(button, false)?;
        }
        Ok(())
    }

    fn drag(&mut self, from: Point, to: Point) -> Result<(), String> {
        self.b.mouse_move(from)?;
        self.b.sleep_ms(30);
        self.b.mouse_button(Button::Left, true)?;
        self.b.sleep_ms(60);
        let steps = 12;
        for i in 1..=steps {
            let x = from.x + (to.x - from.x) * i / steps;
            let y = from.y + (to.y - from.y) * i / steps;
            if let Err(e) = self.b.mouse_move(Point::new(x, y)) {
                let _ = self.b.mouse_button(Button::Left, false);
                return Err(e);
            }
            self.b.sleep_ms(15);
        }
        self.b.sleep_ms(60);
        self.b.mouse_button(Button::Left, false)
    }

    fn chord(&mut self, c: &Chord) -> Result<(), String> {
        for m in &c.mods {
            self.b.key(Key::Named(*m), true)?;
        }
        let r = match c.key {
            Some(k) => self.b.key(k, true).and_then(|_| self.b.key(k, false)),
            None => Ok(()),
        };
        for m in c.mods.iter().rev() {
            let _ = self.b.key(Key::Named(*m), false);
        }
        r
    }

    fn elements(&mut self, query: Option<String>, max: usize) -> Result<String, Fail> {
        if !self.b.has_elements() {
            // Not a failure: the batch goes on, and the model works from the screenshot.
            return Ok(NO_ELEMENTS.to_owned());
        }
        let windows: Vec<u64> = match &self.batch.app {
            Some(_) => {
                self.refresh_windows()?;
                self.target_ids()
            }
            None => {
                let all = self.b.windows()?;
                let fg = self.b.foreground();
                let Some(w) = all.iter().find(|w| Some(w.id) == fg) else {
                    return Err(Fail::Error("no window is in front".to_owned()));
                };
                if let Some(why) = safety::window_blocked(w, &self.policy.config) {
                    return Err(Fail::Error(format!("the window in front is {}, which codado does not operate: {why}", w.app)));
                }
                vec![w.id]
            }
        };
        let raw = self.b.elements(&windows, ELEMENT_FETCH)?;
        let screens = self.b.screens()?;
        let desk = screens.iter().fold(Rect::default(), |a, s| a.union(s));
        let q = query.as_ref().map(|q| q.to_lowercase());
        let mut keep: Vec<ElementInfo> = Vec::new();
        let mut drop: Vec<u64> = Vec::new();
        for e in raw {
            let visible = !e.rect.intersect(&desk).is_empty();
            let matches = match &q {
                Some(q) => {
                    let hay = format!("{} {} {}", e.role, e.name, e.value.as_deref().unwrap_or("")).to_lowercase();
                    hay.contains(q.as_str())
                }
                None => interesting(&e),
            };
            if visible && matches && !(e.rect.is_empty()) {
                keep.push(e);
            } else {
                drop.push(e.handle);
            }
        }
        let more = keep.len().saturating_sub(max);
        for e in keep.drain(max.min(keep.len())..) {
            drop.push(e.handle);
        }
        self.b.release(&drop);
        // The previous refs of this target are replaced.
        let old: Vec<u32> = self.st.refs.iter().filter(|(_, (_, k))| *k == self.t.key).map(|(n, _)| *n).collect();
        let old_handles: Vec<u64> = old.iter().filter_map(|n| self.st.refs.remove(n)).map(|(h, _)| h).collect();
        self.b.release(&old_handles);
        let mut items = Vec::with_capacity(keep.len());
        for e in keep {
            self.st.next_ref += 1;
            let n = self.st.next_ref;
            self.st.refs.insert(n, (e.handle, self.t.key.clone()));
            items.push((n, e));
        }
        let count = items.len();
        self.element_lists.push(ElementList { items, more, query });
        self.lines.push(Line::Elements(self.element_lists.len() - 1));
        Ok(format!("{count} elements listed below (refs replace earlier ones; positions are image coordinates)"))
    }

    fn windows(&mut self) -> Result<String, Fail> {
        let all = self.b.windows()?;
        let fg = self.b.foreground();
        let mut out: Vec<String> = Vec::new();
        let list: Vec<&WindowInfo> = match &self.batch.app {
            Some(app) => windows_of(&all, app, None),
            None => all.iter().filter(|w| !w.transparent && !w.title.is_empty()).collect(),
        };
        for w in list {
            let front = if Some(w.id) == fg { ", in front" } else { "" };
            let min = if w.minimized { ", minimized" } else { "" };
            let blocked = safety::window_blocked(w, &self.policy.config).is_some();
            let (x, y, ww, hh) = self.frame.rect_to_image(&w.rect);
            let title = if blocked { "(off-limits)".to_owned() } else if w.title.is_empty() { "(untitled popup)".to_owned() } else { format!("\u{201c}{}\u{201d}", short(&w.title, 70)) };
            let app = if self.batch.app.is_none() { format!(" [{}]", w.app) } else { String::new() };
            out.push(format!("- {title}{app} at {x},{y} {ww}x{hh}{front}{min}"));
        }
        if out.is_empty() {
            return Ok("no windows".to_owned());
        }
        Ok(format!("\n{}", out.join("\n")))
    }

    fn wait_for(&mut self, until: &WaitFor, timeout_ms: u64) -> Result<String, Fail> {
        let start = self.b.now_ms();
        if *until == WaitFor::Settle {
            return self.settle(timeout_ms);
        }
        loop {
            let met = match until {
                WaitFor::Title(t) => {
                    let all = self.b.windows()?;
                    let t = t.to_lowercase();
                    match &self.batch.app {
                        Some(app) => windows_of(&all, app, None).iter().any(|w| w.title.to_lowercase().contains(&t)),
                        None => all.iter().any(|w| w.title.to_lowercase().contains(&t)),
                    }
                }
                WaitFor::Element(_) | WaitFor::Gone(_) if !self.b.has_elements() => {
                    return Err(Fail::Error(format!("{NO_ELEMENTS}; wait for a window title (`title`) or for the screen to settle (`settle`) instead")));
                }
                WaitFor::Element(t) | WaitFor::Gone(t) => {
                    let windows = match &self.batch.app {
                        Some(_) => {
                            self.refresh_windows()?;
                            self.target_ids()
                        }
                        None => self.b.foreground().into_iter().collect(),
                    };
                    let els = self.b.elements(&windows, ELEMENT_FETCH)?;
                    let t = t.to_lowercase();
                    let found = els.iter().any(|e| !e.rect.is_empty() && e.name.to_lowercase().contains(&t));
                    let handles: Vec<u64> = els.iter().map(|e| e.handle).collect();
                    self.b.release(&handles);
                    if matches!(until, WaitFor::Gone(_)) { !found } else { found }
                }
                WaitFor::Settle => unreachable!(),
            };
            let waited = self.b.now_ms() - start;
            if met {
                return Ok(format!("met after {waited} ms"));
            }
            if waited >= timeout_ms {
                return Err(Fail::Error(format!("not met within {timeout_ms} ms; take a screenshot to see why")));
            }
            self.sleep(WAIT_FOR_POLL_MS)?;
        }
    }
}

enum Fail {
    Error(String),
    Stop(Stop),
}

impl From<String> for Fail {
    fn from(e: String) -> Self {
        Fail::Error(e)
    }
}
