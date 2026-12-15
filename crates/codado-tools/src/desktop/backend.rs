//! What a platform must provide. Everything above it (parsing, batching, coordinate mapping,
//! settle waits, change reports, safety checks) is platform-independent and tested on a fake.
//!
//! All methods block; they run on the desktop worker thread, one call at a time.

use super::geom::{Point, Rect};
use super::keys::Key;
use super::pixels::Pixels;
use super::safety;

/// A visible top-level window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    /// Platform handle (an `HWND` on Windows, an X11 window id on Linux).
    pub id: u64,
    pub pid: u32,
    /// The app it belongs to (see `safety::app_key`). For a Windows Store app's frame window this
    /// is the app inside it, not the frame host.
    pub app: String,
    pub title: String,
    /// Visible bounds in physical screen pixels.
    pub rect: Rect,
    pub minimized: bool,
    /// Click-through overlays (other apps' transparent layers): they never hide anything.
    pub transparent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

impl Button {
    pub fn label(self) -> &'static str {
        match self {
            Button::Left => "left",
            Button::Right => "right",
            Button::Middle => "middle",
        }
    }
}

/// An accessibility element (UI Automation on Windows).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ElementInfo {
    /// Backend handle, valid until released.
    pub handle: u64,
    /// Control type in lower case: `button`, `edit`, `menu item`...
    pub role: String,
    pub name: String,
    pub rect: Rect,
    pub pid: u32,
    pub enabled: bool,
    pub focused: bool,
    pub password: bool,
    pub value: Option<String>,
    pub toggled: Option<bool>,
    pub expanded: Option<bool>,
    pub selected: Option<bool>,
    /// Patterns the element supports: it can be invoked/toggled/selected/expanded (`invoke`), or
    /// its value set (`set_value`).
    pub invokable: bool,
    pub editable: bool,
    /// Accepts keyboard focus.
    pub focusable: bool,
}

/// What the indicator shows: bright while a call acts, dimmed while the model thinks between the
/// calls of a turn (`[desktop] signal`, see `signal.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overlay {
    /// What is being controlled: "Notepad", "your screen".
    pub label: String,
    /// The frame drawn around it, if any.
    pub rect: Option<Rect>,
    /// The window the frame is around: while dimmed, the frame follows it (moved, resized) and
    /// leaves it while it is minimized or once it closed.
    pub window: Option<u64>,
    /// A call acts now (bright; the stop hotkey and the take-over watch are on). Otherwise the
    /// model is thinking and may act again (dimmed; the stop hotkey stays on, the take-over watch
    /// is off).
    pub acting: bool,
}

pub trait Backend {
    /// Monitor rectangles, primary first.
    fn screens(&mut self) -> Result<Vec<Rect>, String>;
    /// Visible top-level windows in z-order, top first, without this process's own.
    fn windows(&mut self) -> Result<Vec<WindowInfo>, String>;
    fn foreground(&mut self) -> Option<u64>;
    /// Brings a window to the front (restoring it when minimized).
    fn activate(&mut self, id: u64) -> Result<(), String>;
    /// The top-level window under a screen point.
    fn window_at(&mut self, p: Point) -> Option<u64>;
    /// Whether the app runs at a higher privilege level than codado (so input cannot reach it).
    fn elevated(&mut self, pid: u32) -> bool;
    fn capture(&mut self, area: Rect) -> Result<Pixels, String>;
    fn cursor(&mut self) -> Point;
    /// When the last input event (from anyone) happened, in [`Backend::now_ms`] time.
    fn last_input_ms(&mut self) -> u64;
    /// How many input events came from the user's own mouse and keyboard (not injected, modifier
    /// keys alone not counted) since some fixed point, while the indicator shows: `None` when the
    /// platform cannot tell (then [`Backend::last_input_ms`] and the cursor position decide).
    fn user_inputs(&mut self) -> Option<u64> {
        None
    }
    fn mouse_move(&mut self, p: Point) -> Result<(), String>;
    fn mouse_button(&mut self, b: Button, down: bool) -> Result<(), String>;
    /// Wheel notches: positive `dy` scrolls down, positive `dx` right.
    fn wheel(&mut self, dy: i32, dx: i32) -> Result<(), String>;
    fn key(&mut self, k: Key, down: bool) -> Result<(), String>;
    fn text(&mut self, s: &str) -> Result<(), String>;
    /// The accessibility elements of these windows (visible ones), at most `max`.
    fn elements(&mut self, windows: &[u64], max: usize) -> Result<Vec<ElementInfo>, String>;
    /// An element's current state (`None` once it is gone).
    fn element(&mut self, handle: u64) -> Result<Option<ElementInfo>, String>;
    fn release(&mut self, handles: &[u64]);
    /// Invokes, toggles, selects or expands/collapses; returns what it did.
    fn invoke(&mut self, handle: u64) -> Result<String, String>;
    fn set_value(&mut self, handle: u64, value: &str) -> Result<(), String>;
    /// The element with keyboard focus.
    fn focused(&mut self) -> Option<ElementInfo>;
    fn overlay(&mut self, overlay: Option<Overlay>);
    /// Milliseconds on a monotonic clock.
    fn now_ms(&mut self) -> u64;
    fn sleep_ms(&mut self, ms: u64);
    /// Whether accessibility elements are available on this desktop.
    fn has_elements(&self) -> bool {
        true
    }
}

/// The app a friendly name ("calculator", "word") means when it is no running executable but the
/// title (or the title's last part) of exactly one app's windows: that app's executable name.
pub fn app_named_by_title(windows: &[WindowInfo], name: &str) -> Option<String> {
    let needle = name.to_lowercase();
    let mut apps: Vec<&str> = windows
        .iter()
        .filter(|w| !w.app.is_empty() && !w.title.is_empty())
        .filter(|w| {
            // The whole title ("Calculator") or its last part ("Document1 - Word"): where apps
            // put their own name. Not any word: a browser tab titled "notepad - Search" is not
            // Notepad.
            let t = w.title.to_lowercase();
            let last = [" - ", " \u{2014} ", " \u{2013} "]
                .iter()
                .filter_map(|sep| t.rfind(sep).map(|i| &t[i + sep.len()..]))
                .min_by_key(|rest| rest.len())
                .unwrap_or(&t)
                .trim();
            t.trim() == needle || last == needle
        })
        .map(|w| w.app.as_str())
        .collect();
    apps.sort_unstable();
    apps.dedup();
    match apps.as_slice() {
        [one] if safety::always_blocked(one, None).is_none() => Some((*one).to_owned()),
        _ => None,
    }
}
