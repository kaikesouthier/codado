//! The Linux backend, on X11 through `x11rb`: EWMH for windows and apps, `GetImage` for capture,
//! XTEST for input, an override-redirect indicator and a `GrabKey` stop hotkey. Every call runs
//! on one long-lived worker thread that owns the X connection (reconnecting when the server went
//! away).
//!
//! Accessibility elements come from AT-SPI 2 (`atspi`), on the accessibility bus of the session;
//! without one, `elements` lists none and says so, and the model works from screenshots. The
//! user's own input is told from injected input (XTEST, codado's or another program's) by the
//! XInput2 raw events of the indicator's thread (`overlay`), where the server has input devices
//! of its own (not on a bare Xvfb: there the engine goes by the cursor and the idle time).
//! Wayland has no general capture or input API: the tool says so and stays off.

mod atspi;
mod overlay;
mod sys;

use super::backend::{self, Backend, Button, ElementInfo, Overlay, WindowInfo};
use super::geom::{Point, Rect};
use super::keys::Key;
use super::pixels::Pixels;
use super::safety;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

type Job = Box<dyn FnOnce(&mut X11Backend) + Send>;

static WORKER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();

const NO_ELEMENTS: &str = "accessibility elements are not available: no accessibility bus (AT-SPI) answers on this display; use the screenshot and coordinates";

pub struct X11Backend {
    x: Option<sys::X>,
    error: Option<String>,
    names: sys::ProcessNames,
    keymap: Option<sys::Keymap>,
    a11y: atspi::Atspi,
    /// Whether the accessibility bus answered when this call began.
    a11y_ready: bool,
}

impl X11Backend {
    /// Readies the backend for a call: a working connection (reconnecting after the X server
    /// went away), fresh caches.
    fn begin(&mut self) {
        self.names.clear();
        self.keymap = None;
        if self.x.as_ref().is_some_and(|x| x.alive()) {
            if let Some(x) = &self.x {
                x.drain();
            }
        } else {
            match sys::X::connect() {
                Ok(x) => {
                    self.x = Some(x);
                    self.error = None;
                }
                Err(e) => {
                    self.x = None;
                    self.error = Some(e);
                }
            }
        }
        let x = self.x.as_ref();
        self.a11y_ready = x.is_some() && self.a11y.ready(|| x.and_then(|x| x.atspi_bus()));
    }

    /// Where a window is and whose it is, for finding it on the accessibility bus.
    fn targets(&mut self, ids: &[u64]) -> Result<Vec<atspi::Target>, String> {
        let all = self.windows()?;
        Ok(ids
            .iter()
            .filter_map(|id| all.iter().find(|w| w.id == *id))
            .map(|w| atspi::Target { pid: w.pid, title: w.title.clone(), rect: w.rect })
            .collect())
    }

    fn x(&self) -> Result<&sys::X, String> {
        self.x.as_ref().ok_or_else(|| missing(&self.error))
    }

    fn keymap(&mut self) -> Result<(&sys::X, &mut sys::Keymap), String> {
        let x = self.x.as_ref().ok_or_else(|| missing(&self.error))?;
        if self.keymap.is_none() {
            self.keymap = Some(sys::Keymap::fetch(x)?);
        }
        Ok((x, self.keymap.as_mut().expect("just set")))
    }
}

/// Why there is no connection.
fn missing(error: &Option<String>) -> String {
    error.clone().unwrap_or_else(|| "there is no X display".to_owned())
}

fn worker() -> Sender<Job> {
    WORKER
        .get_or_init(|| {
            let (tx, rx) = channel::<Job>();
            std::thread::Builder::new()
                .name("codado-desktop".into())
                .spawn(move || {
                    let mut b = X11Backend { x: None, error: None, names: sys::ProcessNames::default(), keymap: None, a11y: atspi::Atspi::new(), a11y_ready: false };
                    while let Ok(job) = rx.recv() {
                        b.begin();
                        // A panic in one call must not take the worker (and every later call)
                        // down with it. The indicator stays when a call leaves it dimmed (until
                        // its turn ends); a call that ends while it acts hides it (`signal.rs`).
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut b)));
                    }
                })
                .expect("the desktop worker thread starts");
            Mutex::new(tx)
        })
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Runs `f` on the worker thread.
pub async fn run<R: Send + 'static>(f: impl FnOnce(&mut dyn Backend) -> R + Send + 'static) -> Result<R, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let job: Job = Box::new(move |b: &mut X11Backend| {
        let _ = tx.send(f(b));
    });
    worker().send(job).map_err(|_| "the desktop worker stopped".to_owned())?;
    rx.await.map_err(|_| "the desktop call failed inside the worker (it panicked)".to_owned())
}

/// Why the environment alone rules desktop control out: no `DISPLAY`, a Wayland session.
fn env_reason(display: Option<&str>, wayland_display: Option<&str>, session_type: Option<&str>) -> Option<String> {
    let set = |v: Option<&str>| v.is_some_and(|v| !v.trim().is_empty());
    if set(display) {
        return None;
    }
    let wayland = set(wayland_display) || session_type.is_some_and(|t| t.eq_ignore_ascii_case("wayland"));
    Some(if wayland {
        "this is a Wayland session without XWayland (DISPLAY is not set). Wayland gives apps no general way to see the screen or send input; \
         codado controls the desktop through X11: log in to an X11 session (for example \"Ubuntu on Xorg\" or \"GNOME on Xorg\" on the login screen)"
            .to_owned()
    } else {
        "there is no X11 display (DISPLAY is not set): desktop control needs a graphical X11 session. On a machine without one, \
         start a virtual display (for example `Xvfb :99 &`) and run codado with DISPLAY=:99"
            .to_owned()
    })
}

/// What a connection to the display found wrong, if anything.
fn probe() -> Option<String> {
    let x = match sys::X::connect() {
        Ok(x) => x,
        Err(e) => return Some(e),
    };
    if x.is_xwayland() {
        return Some(format!(
            "DISPLAY {} is XWayland, inside a Wayland session: there codado would see only X11 apps and get black screenshots of everything else, \
             so desktop control stays off. Log in to an X11 session (for example \"Ubuntu on Xorg\" on the login screen)",
            sys::display_name()
        ));
    }
    None
}

/// The last probe of the display: (DISPLAY, when, verdict).
static PROBED: Mutex<Option<(String, Instant, Option<String>)>> = Mutex::new(None);
/// How long a probe's verdict stands (the display can come and go: a login, an Xvfb started).
const PROBE_TTL: Duration = Duration::from_secs(5);

pub fn unavailable() -> Option<String> {
    let var = |k: &str| std::env::var(k).ok();
    if let Some(why) = env_reason(var("DISPLAY").as_deref(), var("WAYLAND_DISPLAY").as_deref(), var("XDG_SESSION_TYPE").as_deref()) {
        return Some(why);
    }
    let display = sys::display_name();
    let mut probed = PROBED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((d, at, verdict)) = probed.as_ref()
        && *d == display
        && at.elapsed() < PROBE_TTL
    {
        return verdict.clone();
    }
    let verdict = probe();
    *probed = Some((display, Instant::now(), verdict.clone()));
    verdict
}

pub fn hotkey_label() -> Option<String> {
    overlay::hotkey_label()
}

/// The windows on the screen, top first (`None`: no display to ask).
pub fn list_windows() -> Option<Vec<WindowInfo>> {
    if env_reason(std::env::var("DISPLAY").ok().as_deref(), None, None).is_some() {
        return None;
    }
    let x = sys::X::connect().ok()?;
    let windows = x.list(&mut sys::ProcessNames::default(), &overlay::windows()).ok()?;
    Some(windows.into_iter().map(|w| w.info).collect())
}

/// Hides the indicator (without waiting for it).
pub fn hide_indicator() {
    overlay::hide();
}

/// A friendly app name that is no running executable but the title of exactly one app's windows
/// ("calculator"), or a window class (`WM_CLASS`, e.g. "libreoffice-writer"): that app's
/// executable name.
pub fn resolve_app_name(name: &str) -> Option<String> {
    if env_reason(std::env::var("DISPLAY").ok().as_deref(), None, None).is_some() {
        return None;
    }
    let x = sys::X::connect().ok()?;
    let mut names = sys::ProcessNames::default();
    let windows = x.list(&mut names, &overlay::windows()).ok()?;
    let infos: Vec<WindowInfo> = windows.iter().map(|w| w.info.clone()).collect();
    if infos.iter().any(|w| w.app == name) {
        return None;
    }
    if let Some(app) = backend::app_named_by_title(&infos, name) {
        return Some(app);
    }
    let needle = name.to_lowercase();
    let mut apps: Vec<&str> = windows.iter().filter(|w| !w.info.app.is_empty() && w.class.contains(&needle)).map(|w| w.info.app.as_str()).collect();
    apps.sort_unstable();
    apps.dedup();
    match apps.as_slice() {
        [one] if safety::always_blocked(one, None).is_none() => Some((*one).to_owned()),
        _ => None,
    }
}

impl Backend for X11Backend {
    fn screens(&mut self) -> Result<Vec<Rect>, String> {
        let s = self.x()?.screens();
        if s.is_empty() { Err("no display found".to_owned()) } else { Ok(s) }
    }

    fn windows(&mut self) -> Result<Vec<WindowInfo>, String> {
        let x = self.x.as_ref().ok_or_else(|| missing(&self.error))?;
        Ok(x.list(&mut self.names, &overlay::windows())?.into_iter().map(|w| w.info).collect())
    }

    fn foreground(&mut self) -> Option<u64> {
        self.x.as_ref()?.foreground(&mut self.names, &overlay::windows())
    }

    fn activate(&mut self, id: u64) -> Result<(), String> {
        let x = self.x.as_ref().ok_or_else(|| missing(&self.error))?;
        x.activate(id, &mut self.names, &overlay::windows())
    }

    fn window_at(&mut self, p: Point) -> Option<u64> {
        self.x.as_ref()?.window_at(p, &mut self.names, &overlay::windows())
    }

    fn elevated(&mut self, _pid: u32) -> bool {
        // Any X client may send input to any window on its display.
        false
    }

    fn capture(&mut self, area: Rect) -> Result<Pixels, String> {
        let mut px = self.x()?.capture(area)?;
        // X11 cannot keep a window out of a capture: what of the indicator shows is greyed out.
        for r in overlay::shown_rects() {
            px.fill(&r, super::pixels::MASK);
        }
        Ok(px)
    }

    fn cursor(&mut self) -> Point {
        self.x().map(|x| x.cursor()).unwrap_or_default()
    }

    fn last_input_ms(&mut self) -> u64 {
        self.x().map(|x| x.last_input_ms()).unwrap_or(0)
    }

    fn user_inputs(&mut self) -> Option<u64> {
        overlay::user_inputs()
    }

    fn mouse_move(&mut self, p: Point) -> Result<(), String> {
        self.x()?.mouse_move(p)
    }

    fn mouse_button(&mut self, b: Button, down: bool) -> Result<(), String> {
        self.x()?.mouse_button(b, down)
    }

    fn wheel(&mut self, dy: i32, dx: i32) -> Result<(), String> {
        self.x()?.wheel(dy, dx)
    }

    fn key(&mut self, k: Key, down: bool) -> Result<(), String> {
        let (x, map) = self.keymap()?;
        x.key(map, k, down)
    }

    fn text(&mut self, s: &str) -> Result<(), String> {
        let (x, map) = self.keymap()?;
        x.text(map, s)
    }

    fn elements(&mut self, windows: &[u64], max: usize) -> Result<Vec<ElementInfo>, String> {
        if !self.a11y_ready {
            return Ok(Vec::new());
        }
        let targets = self.targets(windows)?;
        self.a11y.elements(&targets, max)
    }

    fn element(&mut self, handle: u64) -> Result<Option<ElementInfo>, String> {
        if !self.a11y_ready {
            return Ok(None);
        }
        self.a11y.element(handle)
    }

    fn release(&mut self, handles: &[u64]) {
        self.a11y.release(handles);
    }

    fn invoke(&mut self, handle: u64) -> Result<String, String> {
        if !self.a11y_ready {
            return Err(NO_ELEMENTS.to_owned());
        }
        self.a11y.invoke(handle)
    }

    fn set_value(&mut self, handle: u64, value: &str) -> Result<(), String> {
        if !self.a11y_ready {
            return Err(NO_ELEMENTS.to_owned());
        }
        self.a11y.set_value(handle, value)
    }

    fn focused(&mut self) -> Option<ElementInfo> {
        if !self.a11y_ready {
            return None;
        }
        let fg = self.foreground()?;
        let target = self.targets(&[fg]).ok()?.pop()?;
        self.a11y.focused(&target)
    }

    fn overlay(&mut self, o: Option<Overlay>) {
        let screens = if o.is_some() { self.x().map(|x| x.screens()).unwrap_or_default() } else { Vec::new() };
        let n = super::signal::set(o, |o| overlay::post(o, screens));
        overlay::wait(n);
    }

    fn now_ms(&mut self) -> u64 {
        sys::now_ms()
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn has_elements(&self) -> bool {
        self.a11y_ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_why_without_an_x_display() {
        assert_eq!(env_reason(Some(":0"), Some("wayland-0"), Some("wayland")), None, "an X display (XWayland is probed separately)");
        assert_eq!(env_reason(Some(":99"), None, None), None);
        let wayland = env_reason(None, Some("wayland-0"), None).unwrap();
        assert!(wayland.contains("Wayland session without XWayland") && wayland.contains("X11 session"), "{wayland}");
        let typed = env_reason(Some(" "), None, Some("wayland")).unwrap();
        assert!(typed.contains("Wayland"), "{typed}");
        let none = env_reason(None, None, Some("tty")).unwrap();
        assert!(none.contains("DISPLAY is not set") && none.contains("Xvfb"), "{none}");
    }
}
