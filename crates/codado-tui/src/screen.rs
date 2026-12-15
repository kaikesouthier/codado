//! Where the terminal is on screen, so the browser the agent drives opens its windows on the
//! same monitor (`browser_client`). Windows only: elsewhere a terminal's window is not known.

use codado_client::Client;
use codado_core::protocol::{Command, ScreenPoint};

/// The centre of the terminal's window, in physical screen pixels.
pub(crate) fn terminal_point() -> Option<ScreenPoint> {
    imp::terminal_point()
}

/// Tells the daemon where this terminal is (it shows no browser pane: `dock` false). Older daemons
/// do not know the command; that is fine.
pub(crate) fn announce(client: &Client, home: Option<ScreenPoint>) {
    let Some(home) = home else { return };
    let client = client.clone();
    tokio::spawn(async move {
        let _ = client.request(Command::BrowserClient { dock: false, home: Some(home) }).await;
    });
}

#[cfg(windows)]
mod imp {
    use super::ScreenPoint;
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::System::Console::GetConsoleWindow;
    use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOTOWNER, GetAncestor, GetForegroundWindow, GetWindowRect, IsWindowVisible};

    pub fn terminal_point() -> Option<ScreenPoint> {
        // SAFETY: plain queries; the thread's DPI awareness is put back before returning.
        unsafe {
            let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let point = window().and_then(|h| centre(h));
            if !previous.is_null() {
                SetThreadDpiAwarenessContext(previous);
            }
            point
        }
    }

    /// The console's own window (conhost), or for a pseudo console (Windows Terminal, an IDE's
    /// terminal) the terminal window that owns it; else the window in front as the TUI starts.
    unsafe fn window() -> Option<HWND> {
        // SAFETY: no arguments, or a window handle from the system.
        unsafe {
            let console = GetConsoleWindow();
            if !console.is_null() {
                if IsWindowVisible(console) != 0 {
                    return Some(console);
                }
                let owner = GetAncestor(console, GA_ROOTOWNER);
                if !owner.is_null() && owner != console && IsWindowVisible(owner) != 0 {
                    return Some(owner);
                }
            }
            let front = GetForegroundWindow();
            (!front.is_null()).then_some(front)
        }
    }

    unsafe fn centre(h: HWND) -> Option<ScreenPoint> {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: a valid out pointer; a stale handle just fails.
        if unsafe { GetWindowRect(h, &mut r) } == 0 || r.right <= r.left || r.bottom <= r.top {
            return None;
        }
        Some(ScreenPoint { x: f64::from(r.left + r.right) / 2.0, y: f64::from(r.top + r.bottom) / 2.0 })
    }
}

#[cfg(not(windows))]
mod imp {
    use super::ScreenPoint;

    pub fn terminal_point() -> Option<ScreenPoint> {
        None
    }
}
