//! The Windows backend: Win32 for windows, capture and input, UI Automation for elements. Every
//! call runs on one long-lived worker thread that owns the COM objects (per-monitor DPI aware, so
//! all coordinates are physical pixels).

mod overlay;
mod sys;
mod uia;

use super::backend::{self, Backend, Button, ElementInfo, Overlay, WindowInfo};
use super::geom::{Point, Rect};
use super::keys::Key;
use super::pixels::Pixels;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};

type Job = Box<dyn FnOnce(&mut WinBackend) + Send>;

static WORKER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();

pub struct WinBackend {
    names: sys::ProcessNames,
    uia: Option<Result<uia::Uia, String>>,
}

impl WinBackend {
    fn uia(&mut self) -> Result<&mut uia::Uia, String> {
        if self.uia.is_none() {
            self.uia = Some(uia::Uia::new());
        }
        match self.uia.as_mut() {
            Some(Ok(u)) => Ok(u),
            Some(Err(e)) => Err(e.clone()),
            None => Err("UI Automation is not available".to_owned()),
        }
    }
}

fn worker() -> Sender<Job> {
    WORKER
        .get_or_init(|| {
            let (tx, rx) = channel::<Job>();
            std::thread::Builder::new()
                .name("codado-desktop".into())
                .spawn(move || {
                    sys::enable_dpi_awareness();
                    uia::init_com();
                    let mut b = WinBackend { names: sys::ProcessNames::default(), uia: None };
                    while let Ok(job) = rx.recv() {
                        b.names.clear();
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
    let job: Job = Box::new(move |b: &mut WinBackend| {
        let _ = tx.send(f(b));
    });
    worker().send(job).map_err(|_| "the desktop worker stopped".to_owned())?;
    rx.await.map_err(|_| "the desktop call failed inside the worker (it panicked)".to_owned())
}

pub fn unavailable() -> Option<String> {
    None
}

pub fn hotkey_label() -> Option<String> {
    overlay::hotkey_label()
}

/// The windows on the screen, top first.
pub fn list_windows() -> Option<Vec<WindowInfo>> {
    Some(sys::list_windows(&mut sys::ProcessNames::default()))
}

/// Hides the indicator (without waiting for it).
pub fn hide_indicator() {
    overlay::hide();
}

/// A friendly app name ("calculator", "word") that is no running executable but the title (or
/// the title's last part) of exactly one app's windows: that app's executable name.
pub fn resolve_app_name(name: &str) -> Option<String> {
    let mut names = sys::ProcessNames::default();
    let windows = sys::list_windows(&mut names);
    if windows.iter().any(|w| w.app == name) {
        return None;
    }
    backend::app_named_by_title(&windows, name)
}

impl Backend for WinBackend {
    fn screens(&mut self) -> Result<Vec<Rect>, String> {
        let m = sys::monitors();
        if m.is_empty() { Err("no display found (is the session locked or headless?)".to_owned()) } else { Ok(m) }
    }

    fn windows(&mut self) -> Result<Vec<WindowInfo>, String> {
        Ok(sys::list_windows(&mut self.names))
    }

    fn foreground(&mut self) -> Option<u64> {
        sys::foreground()
    }

    fn activate(&mut self, id: u64) -> Result<(), String> {
        sys::activate(id)
    }

    fn window_at(&mut self, p: Point) -> Option<u64> {
        sys::window_at(p)
    }

    fn elevated(&mut self, pid: u32) -> bool {
        sys::more_privileged(pid)
    }

    fn capture(&mut self, area: Rect) -> Result<Pixels, String> {
        sys::capture(area)
    }

    fn cursor(&mut self) -> Point {
        sys::cursor()
    }

    fn last_input_ms(&mut self) -> u64 {
        sys::last_input_ms()
    }

    fn user_inputs(&mut self) -> Option<u64> {
        overlay::user_inputs()
    }

    fn mouse_move(&mut self, p: Point) -> Result<(), String> {
        sys::mouse_move(p)
    }

    fn mouse_button(&mut self, b: Button, down: bool) -> Result<(), String> {
        sys::mouse_button(b, down)
    }

    fn wheel(&mut self, dy: i32, dx: i32) -> Result<(), String> {
        sys::wheel(dy, dx)
    }

    fn key(&mut self, k: Key, down: bool) -> Result<(), String> {
        sys::key(k, down)
    }

    fn text(&mut self, s: &str) -> Result<(), String> {
        sys::text(s)
    }

    fn elements(&mut self, windows: &[u64], max: usize) -> Result<Vec<ElementInfo>, String> {
        self.uia()?.elements(windows, max)
    }

    fn element(&mut self, handle: u64) -> Result<Option<ElementInfo>, String> {
        self.uia()?.element(handle)
    }

    fn release(&mut self, handles: &[u64]) {
        if let Ok(u) = self.uia() {
            u.release(handles);
        }
    }

    fn invoke(&mut self, handle: u64) -> Result<String, String> {
        self.uia()?.invoke(handle)
    }

    fn set_value(&mut self, handle: u64, value: &str) -> Result<(), String> {
        self.uia()?.set_value(handle, value)
    }

    fn focused(&mut self) -> Option<ElementInfo> {
        self.uia().ok()?.focused()
    }

    fn overlay(&mut self, o: Option<Overlay>) {
        let acting = o.as_ref().is_some_and(|o| o.acting);
        let n = super::signal::set(o, overlay::post);
        overlay::wait(n, acting);
    }

    fn now_ms(&mut self) -> u64 {
        sys::now_ms()
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}
