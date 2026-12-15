//! The browser's windows at the system level: which ones belong to codado's browser, their place
//! in the taskbar, moving one onto a monitor, bringing one to the front. Windows only for now;
//! elsewhere the DevTools protocol places windows (`view.rs`) and these do nothing.
//!
//! Coordinates are physical pixels: the functions make their thread per-monitor DPI aware for
//! the call.

use codado_core::protocol::ScreenPoint;

/// The browser's own top-level windows (its frames, not menus or bubbles), as system handles.
pub(crate) fn top_windows(pid: u32) -> Vec<u64> {
    imp::top_windows(pid)
}

/// Shows or hides a window's taskbar button (and its Alt+Tab entry): a window parked off screen
/// for the app's pane has none.
pub(crate) fn set_in_taskbar(handle: u64, shown: bool) {
    imp::set_in_taskbar(handle, shown);
}

/// Moves a window onto the monitor that holds `home`, centred in its work area, at most that
/// big, and made a usable size if it was small (`fresh`: whatever its size, as for a window coming
/// back from the pane, whose size was the pane's). False when this platform cannot.
pub(crate) fn place(handle: u64, home: ScreenPoint, fresh: bool) -> bool {
    imp::place(handle, home, fresh)
}

/// Brings a window to the front (restored if minimized).
pub(crate) fn activate(handle: u64) {
    imp::activate(handle);
}

/// The window the user is in now.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn foreground() -> Option<u64> {
    imp::foreground()
}

/// The size a window gets on a monitor's work area `(w, h)` when it is placed there: its own
/// `(w0, h0)` if that is a usable size (1000 × 700, or half the area on a small monitor), else
/// three quarters by nine tenths of the area; never more than the area less a margin.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn placed_size(own: (i32, i32), area: (i32, i32), margin: i32) -> (i32, i32) {
    let (w0, h0) = own;
    let (aw, ah) = area;
    let small = w0 < 1000.min(aw / 2) || h0 < 700.min(ah / 2);
    let (mut w, mut h) = if small { (aw * 3 / 4, ah * 9 / 10) } else { (w0, h0) };
    w = w.min(aw - 2 * margin).max(200);
    h = h.min(ah - 2 * margin).max(200);
    (w, h)
}

#[cfg(windows)]
mod imp {
    use super::ScreenPoint;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::System::Threading::AttachThreadInput;
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_HIDE, SW_RESTORE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow,
        SetWindowLongPtrW, SetWindowPos, ShowWindow, WS_CAPTION, WS_EX_TOOLWINDOW, WS_THICKFRAME,
    };

    /// Per-monitor DPI awareness for the life of the value (physical pixels everywhere).
    struct Aware(DPI_AWARENESS_CONTEXT);

    impl Aware {
        fn new() -> Self {
            // SAFETY: sets this thread's awareness; the previous one is put back on drop.
            Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
        }
    }

    impl Drop for Aware {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: restores the context this thread had.
                unsafe { SetThreadDpiAwarenessContext(self.0) };
            }
        }
    }

    fn hwnd(id: u64) -> HWND {
        id as usize as HWND
    }

    unsafe extern "system" fn collect(h: HWND, data: LPARAM) -> i32 {
        // SAFETY: `data` is the Vec passed by `top_windows`.
        unsafe { (*(data as *mut Vec<HWND>)).push(h) };
        1
    }

    fn class_of(h: HWND) -> String {
        let mut buf = [0u16; 64];
        // SAFETY: the buffer is valid for its length.
        let n = unsafe { GetClassNameW(h, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    pub fn top_windows(pid: u32) -> Vec<u64> {
        let mut all: Vec<HWND> = Vec::new();
        // SAFETY: the callback only pushes into `all`, which outlives the call.
        unsafe { EnumWindows(Some(collect), &mut all as *mut Vec<HWND> as LPARAM) };
        all.into_iter()
            .filter(|&h| {
                let mut owner_pid = 0u32;
                // SAFETY: plain queries on a window handle (a stale one just fails).
                unsafe {
                    GetWindowThreadProcessId(h, &mut owner_pid);
                    if owner_pid != pid || IsWindowVisible(h) == 0 || !GetWindow(h, GW_OWNER).is_null() {
                        return false;
                    }
                    let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
                    style & WS_THICKFRAME != 0 && style & WS_CAPTION != 0
                }
            })
            .filter(|&h| class_of(h) == "Chrome_WidgetWin_1")
            .map(|h| h as usize as u64)
            .collect()
    }

    pub fn set_in_taskbar(handle: u64, shown: bool) {
        let h = hwnd(handle);
        // SAFETY: style changes on a window handle; a stale handle just fails.
        unsafe {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            let tool = WS_EX_TOOLWINDOW as isize;
            let next = if shown { ex & !tool } else { ex | tool };
            if next == ex {
                return;
            }
            // The taskbar notices a changed style only when the window is shown again.
            let visible = IsWindowVisible(h) != 0;
            if visible {
                ShowWindow(h, SW_HIDE);
            }
            SetWindowLongPtrW(h, GWL_EXSTYLE, next);
            if visible {
                ShowWindow(h, SW_SHOWNOACTIVATE);
            }
        }
    }

    pub fn place(handle: u64, home: ScreenPoint, fresh: bool) -> bool {
        let _aware = Aware::new();
        let h = hwnd(handle);
        // SAFETY: plain queries on a monitor and a window handle.
        let (target, dpi) = unsafe {
            let monitor = MonitorFromPoint(POINT { x: home.x.round() as i32, y: home.y.round() as i32 }, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return false;
            }
            let work = info.rcWork;
            let mut r: RECT = std::mem::zeroed();
            if GetWindowRect(h, &mut r) == 0 {
                return false;
            }
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            let area = (work.right - work.left, work.bottom - work.top);
            let own = if fresh { (0, 0) } else { (r.right - r.left, r.bottom - r.top) };
            let (w, hgt) = super::placed_size(own, area, 32);
            let (mut dx, mut dy) = (0u32, 0u32);
            let dpi = (GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) == 0).then_some(dx);
            ((work.left + (area.0 - w) / 2, work.top + (area.1 - hgt) / 2, w, hgt), dpi)
        };
        // A window arriving on a monitor of another scale is rescaled by the browser: move it
        // there first, let that settle, then give it the size meant for this monitor.
        // SAFETY: a move of a window handle and queries of its scale.
        unsafe {
            SetWindowPos(h, null_mut(), target.0, target.1, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            for _ in 0..12 {
                if dpi.is_none_or(|d| GetDpiForWindow(h) == d) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        for _ in 0..3 {
            let (x, y, w, hgt) = target;
            // SAFETY: a move of a window handle, then a query.
            let placed = unsafe {
                SetWindowPos(h, null_mut(), x, y, w, hgt, SWP_NOZORDER | SWP_NOACTIVATE);
                std::thread::sleep(std::time::Duration::from_millis(120));
                let mut r: RECT = std::mem::zeroed();
                GetWindowRect(h, &mut r) != 0 && (r.left, r.top, r.right - r.left, r.bottom - r.top) == target
            };
            if placed {
                break;
            }
        }
        true
    }

    pub fn activate(handle: u64) {
        let h = hwnd(handle);
        // SAFETY: activation calls on a window handle; the input attachment is undone at once.
        unsafe {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            if SetForegroundWindow(h) != 0 && GetForegroundWindow() == h {
                return;
            }
            // Windows gives the foreground only to the process with the last input: borrow the
            // input queue of the window in front for the switch.
            let fg = GetForegroundWindow();
            let fg_thread = GetWindowThreadProcessId(fg, null_mut());
            let me = GetCurrentThreadId();
            if fg_thread != 0 && fg_thread != me {
                AttachThreadInput(me, fg_thread, 1);
                BringWindowToTop(h);
                SetForegroundWindow(h);
                AttachThreadInput(me, fg_thread, 0);
            }
        }
    }

    pub fn foreground() -> Option<u64> {
        // SAFETY: no arguments.
        let h = unsafe { GetForegroundWindow() };
        (!h.is_null()).then_some(h as usize as u64)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::ScreenPoint;

    pub fn top_windows(_pid: u32) -> Vec<u64> {
        Vec::new()
    }

    pub fn set_in_taskbar(_handle: u64, _shown: bool) {}

    pub fn place(_handle: u64, _home: ScreenPoint, _fresh: bool) -> bool {
        false
    }

    pub fn activate(_handle: u64) {}

    pub fn foreground() -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placed_window_fits_its_monitor() {
        // Its own size when usable.
        assert_eq!(placed_size((1200, 900), (2560, 1400), 32), (1200, 900));
        // Too small (a docked window sized to a narrow pane): most of the monitor.
        assert_eq!(placed_size((500, 700), (2560, 1400), 32), (1920, 1260));
        // Too big: the work area less the margin.
        assert_eq!(placed_size((3000, 2000), (1920, 1040), 32), (1856, 976));
        // A small monitor: half of it is usable.
        assert_eq!(placed_size((700, 500), (1280, 720), 32), (700, 500));
        // A window back from the pane (`fresh`): the standard size.
        assert_eq!(placed_size((0, 0), (2560, 1400), 32), (1920, 1260));
    }
}
