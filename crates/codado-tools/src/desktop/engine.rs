//! Runs one `desktop` call against a [`Backend`]: resolves the target app, maps coordinates,
//! checks every action lands where it may, waits for the screen to settle, and reports what
//! changed. Platform-independent and synchronous (it runs on the desktop worker thread).

use super::args::{Action, Batch, Coords, Direction, Target, WaitFor, short};
use super::backend::{Backend, Button, ElementInfo, Overlay, WindowInfo};
use super::geom::{Frame, Point, Rect, fit};
use super::keys::{Chord, Key, Named, parse_keys};
use super::pixels::{Pixels, Thumb};
use super::safety;
use codado_core::config::DesktopConfig;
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
    /// Element references: number → (backend handle, target key).
    pub refs: HashMap<u32, (u64, String)>,
    pub next_ref: u32,
}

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
}

/// Runs a call. `stop` is polled between steps and while waiting.
pub fn run<B: Backend + ?Sized>(b: &mut B, batch: &Batch, st: &mut SessionState, policy: &Policy, stop: &dyn Fn() -> Option<Stop>) -> Outcome {
    if batch.only_lists_apps() {
        return list_apps(b, policy);
    }
    let t = match resolve(b, batch, policy) {
        Ok(t) => t,
        Err(e) => return error_outcome(format!("Error: {e}")),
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
    };
    run.go()
}

fn error_outcome(text: String) -> Outcome {
    Outcome { metadata: json!({ "error": true }), text, shots: Vec::new(), is_error: true, stopped: None }
}

fn list_apps<B: Backend + ?Sized>(b: &mut B, policy: &Policy) -> Outcome {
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
    Outcome { text, shots: Vec::new(), is_error: false, stopped: None, metadata: json!({ "apps": apps.iter().map(|a| &a.0).collect::<Vec<_>>() }) }
}

fn windows_of<'w>(all: &'w [WindowInfo], app: &str, window: Option<&str>) -> Vec<&'w WindowInfo> {
    let mine: Vec<&WindowInfo> = all.iter().filter(|w| w.app == app && !w.transparent).collect();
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

fn resolve<B: Backend + ?Sized>(b: &mut B, batch: &Batch, policy: &Policy) -> Result<Resolved, String> {
    let screens = b.screens()?;
    if screens.is_empty() {
        return Err("no display found".to_owned());
    }
    let Some(app) = &batch.app else {
        let Some(area) = screens.get(batch.monitor).copied() else {
            return Err(format!("there is no monitor {} (this desktop has {}; 0 is the primary one)", batch.monitor, screens.len()));
        };
        let label = if screens.len() == 1 { "your screen".to_owned() } else { format!("monitor {}", batch.monitor) };
        return Ok(Resolved { key: format!("screen:{}", batch.monitor), label, windows: Vec::new(), main: None, area });
    };
    let all = b.windows()?;
    if let Some(why) = safety::blocked(app, None, &policy.config) {
        return Err(format!("codado does not operate `{app}`: {why}."));
    }
    let mine = windows_of(&all, app, batch.window.as_deref());
    if mine.is_empty() {
        let any = windows_of(&all, app, None);
        if let (Some(f), false) = (&batch.window, any.is_empty()) {
            let titles: Vec<String> = any.iter().filter(|w| !w.title.is_empty()).map(|w| format!("\"{}\"", short(&w.title, 60))).collect();
            return Err(format!("no window of `{app}` has a title containing \"{f}\". Its windows: {}.", titles.join(", ")));
        }
        let mut apps: Vec<&str> = all.iter().filter(|w| !w.transparent && !w.app.is_empty()).map(|w| w.app.as_str()).collect();
        apps.sort_unstable();
        apps.dedup();
        return Err(format!(
            "no window of `{app}` is open. Apps with windows: {}. Start the app with the shell tool if needed, and pass its executable name without .exe.",
            apps.join(", ")
        ));
    }
    for w in &mine {
        if let Some(why) = safety::blocked(&w.app, Some(&w.title), &policy.config) {
            return Err(format!("codado does not operate `{app}`: {why}."));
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
        return Err(format!(
            "`{app}` runs with administrator rights, so Windows does not let codado send it input. Run it without elevation, or do this step yourself."
        ));
    }
    let area = union_area(&mine, &screens);
    let label = if main.title.is_empty() { app.clone() } else { format!("{app} \u{201c}{}\u{201d}", short(&main.title, 50)) };
    Ok(Resolved { key: format!("app:{app}"), label, windows: mine.into_iter().cloned().collect(), main: Some(main), area })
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
        if self.shown_overlay {
            self.b.overlay(None);
        }
        if let Some(s) = stopped {
            return self.stopped(s);
        }
        if acts && let Some(before) = before {
            self.report_changes(before);
        }
        if self.batch.screenshot {
            match self.screenshot("screenshot") {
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
        });
        Outcome { text, shots: std::mem::take(&mut self.shots), is_error: failed, stopped: None, metadata }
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
                if safety::blocked(&w.app, Some(&w.title), &self.policy.config).is_some() {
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
        }
        Ok(px)
    }

    fn screenshot(&mut self, name: &str) -> Result<String, String> {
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
        let png = px.png(frame.img_w, frame.img_h)?;
        let scale = if frame.scale() < 0.999 { format!(", scaled {:.2}× from {}x{} screen pixels", frame.scale(), area.w, area.h) } else { String::new() };
        let what = if self.batch.app.is_some() { format!("{} (other apps greyed out)", self.t.label) } else { self.t.label.clone() };
        self.shots.push(Shot { png, width: frame.img_w, height: frame.img_h, name: format!("desktop-{name}-{}.png", self.shots.len() + 1) });
        Ok(format!(
            "Screenshot attached: {what}, {}x{}{scale}. Coordinates in later calls are pixels of this image.",
            frame.img_w, frame.img_h
        ))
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
                if let Some(why) = safety::blocked(&w.app, Some(&w.title), &self.policy.config) {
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
                && let Some(why) = safety::blocked(&w.app, Some(&w.title), &self.policy.config)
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
                Some(w) => match safety::blocked(&w.app, Some(&w.title), &self.policy.config) {
                    Some(why) => Err(Fail::Error(format!("that point is on {}, which codado does not operate: {why}", w.app))),
                    None => Ok(()),
                },
                None => Ok(()),
            },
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
        if self.batch.app.is_some() && c.is_system() {
            return Err(format!("{} acts outside {} (system shortcut), so codado does not send it while operating one app", c.label(), self.t.label));
        }
        Ok(())
    }

    fn show_overlay(&mut self) {
        let rect = self.t.main.as_ref().map(|w| w.rect);
        let label = match &self.t.main {
            Some(w) if !w.title.is_empty() => short(&w.title, 50),
            _ => self.t.label.clone(),
        };
        self.b.overlay(Some(Overlay { label, rect }));
        self.shown_overlay = true;
        if self.user_baseline.is_none() {
            self.user_baseline = self.b.user_inputs();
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
            Action::Screenshot => self.screenshot("step")?,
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
                self.b.text(text)?;
                self.mark_input();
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
                for _ in 0..*repeat {
                    for c in chords {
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
                if let Some(why) = safety::blocked(&w.app, Some(&w.title), &self.policy.config) {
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
            let blocked = safety::blocked(&w.app, Some(&w.title), &self.policy.config).is_some();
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
