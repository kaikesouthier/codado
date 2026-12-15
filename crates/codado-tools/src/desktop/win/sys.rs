//! Win32 plumbing: windows, processes, monitors, GDI capture, `SendInput`.
//!
//! Every coordinate is in physical pixels: the threads that call these functions are
//! per-monitor DPI aware (see `enable_dpi_awareness`).

use super::super::backend::{Button, WindowInfo};
use super::super::geom::{Point, Rect};
use super::super::keys::{Key, Named};
use super::super::pixels::Pixels;
use super::super::safety::app_key;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors,
    GetDC, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::Security::{GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, LASTINPUTINFO, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MapVirtualKeyW, SendInput, VkKeyScanW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, FindWindowExW, GA_ROOT, GWL_EXSTYLE, GetAncestor, GetCursorPos, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SW_RESTORE, SetCursorPos, SetForegroundWindow, ShowWindow, WS_EX_LAYERED,
    WS_EX_TRANSPARENT, WindowFromPoint,
};

/// Makes the calling thread per-monitor DPI aware, so window rectangles, the cursor and captures
/// are all in physical pixels.
pub fn enable_dpi_awareness() {
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn hwnd(id: u64) -> HWND {
    id as usize as HWND
}

pub fn own_pid() -> u32 {
    unsafe { GetCurrentProcessId() }
}

/// App names by process id (opening a process is the slow part of listing windows).
#[derive(Default)]
pub struct ProcessNames(HashMap<u32, String>);

impl ProcessNames {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn get(&mut self, pid: u32) -> String {
        self.0.entry(pid).or_insert_with(|| process_app(pid).unwrap_or_default()).clone()
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn open_process(pid: u32) -> Option<OwnedHandle> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    (!h.is_null()).then_some(OwnedHandle(h))
}

fn process_app(pid: u32) -> Option<String> {
    let h = open_process(pid)?;
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) };
    if ok == 0 {
        return None;
    }
    Some(app_key(&String::from_utf16_lossy(&buf[..len as usize])))
}

/// The mandatory integrity level of a process (`None` when its token cannot be read).
fn integrity(pid: u32) -> Option<u32> {
    let h = open_process(pid)?;
    let mut token: HANDLE = null_mut();
    if unsafe { OpenProcessToken(h.0, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = OwnedHandle(token);
    let mut need = 0u32;
    unsafe { GetTokenInformation(token.0, TokenIntegrityLevel, null_mut(), 0, &mut need) };
    if need == 0 {
        return None;
    }
    let mut buf = vec![0u8; need as usize];
    if unsafe { GetTokenInformation(token.0, TokenIntegrityLevel, buf.as_mut_ptr().cast(), need, &mut need) } == 0 {
        return None;
    }
    unsafe {
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(sid, u32::from(count) - 1))
    }
}

/// Whether input from this process cannot reach `pid` (it runs at a higher integrity level, or
/// its level cannot be read, which is what higher-level processes look like).
pub fn more_privileged(pid: u32) -> bool {
    match (integrity(pid), integrity(own_pid())) {
        (Some(theirs), Some(ours)) => theirs > ours,
        (None, _) => true,
        (Some(_), None) => false,
    }
}

unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> i32 {
    unsafe { (*(lparam as *mut Vec<HWND>)).push(hwnd) };
    1
}

fn window_text(hwnd: HWND) -> String {
    let mut buf = vec![0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn rect_of(hwnd: HWND) -> Rect {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let hr = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS as u32, (&mut r as *mut RECT).cast(), size_of::<RECT>() as u32) };
    if hr != 0 {
        unsafe { GetWindowRect(hwnd, &mut r) };
    }
    Rect::from_corners(r.left, r.top, r.right, r.bottom)
}

fn cloaked(hwnd: HWND) -> bool {
    let mut v = 0u32;
    let hr = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&mut v as *mut u32).cast(), 4) };
    hr == 0 && v != 0
}

/// Where a window is now, and whether it shows (`None`: it closed).
pub fn window_state(id: u64) -> Option<super::super::signal::WindowNow> {
    let h = hwnd(id);
    if unsafe { IsWindow(h) } == 0 {
        return None;
    }
    let visible = unsafe { IsWindowVisible(h) } != 0 && unsafe { IsIconic(h) } == 0 && !cloaked(h);
    Some(super::super::signal::WindowNow { rect: rect_of(h), visible })
}

pub fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid
}

/// Visible, uncloaked top-level windows in z-order (top first), without this process's own.
pub fn list_windows(names: &mut ProcessNames) -> Vec<WindowInfo> {
    let mut handles: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(collect_window), &mut handles as *mut Vec<HWND> as LPARAM) };
    let own = own_pid();
    let core_window = wide("Windows.UI.Core.CoreWindow");
    let mut out = Vec::new();
    for h in handles {
        if unsafe { IsWindowVisible(h) } == 0 || cloaked(h) {
            continue;
        }
        let pid = pid_of(h);
        if pid == own || pid == 0 {
            continue;
        }
        let minimized = unsafe { IsIconic(h) } != 0;
        let rect = rect_of(h);
        if rect.is_empty() && !minimized {
            continue;
        }
        let ex = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
        let transparent = ex & WS_EX_TRANSPARENT != 0 && ex & WS_EX_LAYERED != 0;
        let mut app = names.get(pid);
        let mut app_pid = pid;
        // A Windows Store app's window belongs to the frame host; the app is the process of the
        // core window inside it.
        if app == "applicationframehost" {
            let child = unsafe { FindWindowExW(h, null_mut(), core_window.as_ptr(), null()) };
            if !child.is_null() {
                let cpid = pid_of(child);
                if cpid != 0 && cpid != pid {
                    app = names.get(cpid);
                    app_pid = cpid;
                }
            }
        }
        out.push(WindowInfo { id: h as usize as u64, pid: app_pid, app, title: window_text(h), rect, minimized, transparent });
    }
    out
}

pub fn foreground() -> Option<u64> {
    let h = unsafe { GetForegroundWindow() };
    (!h.is_null()).then_some(h as usize as u64)
}

/// The top-level window under a point.
pub fn window_at(p: Point) -> Option<u64> {
    let h = unsafe { WindowFromPoint(POINT { x: p.x, y: p.y }) };
    if h.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(h, GA_ROOT) };
    Some(if root.is_null() { h } else { root } as usize as u64)
}

pub fn cursor() -> Point {
    let mut p = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut p) };
    Point::new(p.x, p.y)
}

/// When the last input event happened, on the [`now_ms`] clock.
pub fn last_input_ms() -> u64 {
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return 0;
    }
    // `dwTime` is the low 32 bits of the tick count: rebuild the full value near now.
    let now = now_ms();
    let low = now as u32;
    let elapsed = low.wrapping_sub(info.dwTime);
    now.saturating_sub(u64::from(elapsed))
}

unsafe extern "system" fn collect_monitor(m: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> i32 {
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(m, &mut info) } != 0 {
        let r = info.rcMonitor;
        let primary = info.dwFlags & 1 != 0;
        unsafe { (*(data as *mut Vec<(Rect, bool)>)).push((Rect::from_corners(r.left, r.top, r.right, r.bottom), primary)) };
    }
    1
}

/// Monitor rectangles, primary first.
pub fn monitors() -> Vec<Rect> {
    let mut v: Vec<(Rect, bool)> = Vec::new();
    unsafe { EnumDisplayMonitors(null_mut(), null(), Some(collect_monitor), &mut v as *mut _ as LPARAM) };
    v.sort_by_key(|(_, primary)| !*primary);
    v.into_iter().map(|(r, _)| r).collect()
}

/// Copies a screen area (what DWM composed, layered windows such as menus included).
pub fn capture(area: Rect) -> Result<Pixels, String> {
    if area.is_empty() {
        return Err("nothing to capture (empty area)".to_owned());
    }
    unsafe {
        let screen = GetDC(null_mut());
        if screen.is_null() {
            return Err("cannot read the screen (no desktop device context)".to_owned());
        }
        let mem = CreateCompatibleDC(screen);
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: area.w,
            biHeight: -area.h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits: *mut c_void = null_mut();
        let bmp = CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            DeleteDC(mem);
            ReleaseDC(null_mut(), screen);
            return Err("cannot allocate the capture bitmap".to_owned());
        }
        let old = SelectObject(mem, bmp);
        let ok = BitBlt(mem, 0, 0, area.w, area.h, screen, area.x, area.y, SRCCOPY | CAPTUREBLT);
        let n = area.w as usize * area.h as usize * 4;
        let mut data = std::slice::from_raw_parts(bits as *const u8, n).to_vec();
        SelectObject(mem, old);
        DeleteObject(bmp);
        DeleteDC(mem);
        ReleaseDC(null_mut(), screen);
        if ok == 0 {
            return Err("the screen could not be read (is the desktop locked?)".to_owned());
        }
        for px in data.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Ok(Pixels::new(area, data))
    }
}

fn send(inputs: &[INPUT]) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    let n = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if n as usize != inputs.len() {
        return Err("Windows blocked the input (the desktop may be locked, or a window of a higher privilege level is in front)".to_owned());
    }
    Ok(())
}

fn mouse(dx: i32, dy: i32, data: u32, flags: u32) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn keyboard(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

/// Moves the pointer with a real (absolute) mouse event, then corrects any rounding.
pub fn mouse_move(p: Point) -> Result<(), String> {
    let desk = monitors().iter().fold(Rect::default(), |a, m| a.union(m));
    if desk.is_empty() {
        return Err("no display found".to_owned());
    }
    let nx = (((p.x - desk.x) as i64 * 65536 + desk.w as i64 - 1) / desk.w as i64).clamp(0, 65535) as i32;
    let ny = (((p.y - desk.y) as i64 * 65536 + desk.h as i64 - 1) / desk.h as i64).clamp(0, 65535) as i32;
    send(&[mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)])?;
    if cursor() != p {
        unsafe { SetCursorPos(p.x, p.y) };
    }
    Ok(())
}

pub fn mouse_button(b: Button, down: bool) -> Result<(), String> {
    let flags = match (b, down) {
        (Button::Left, true) => MOUSEEVENTF_LEFTDOWN,
        (Button::Left, false) => MOUSEEVENTF_LEFTUP,
        (Button::Right, true) => MOUSEEVENTF_RIGHTDOWN,
        (Button::Right, false) => MOUSEEVENTF_RIGHTUP,
        (Button::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
        (Button::Middle, false) => MOUSEEVENTF_MIDDLEUP,
    };
    send(&[mouse(0, 0, 0, flags)])
}

/// Wheel notches: positive `dy` scrolls down (towards the user), positive `dx` right.
pub fn wheel(dy: i32, dx: i32) -> Result<(), String> {
    let mut inputs = Vec::new();
    for _ in 0..dy.unsigned_abs() {
        inputs.push(mouse(0, 0, (if dy > 0 { -120i32 } else { 120 }) as u32, MOUSEEVENTF_WHEEL));
    }
    for _ in 0..dx.unsigned_abs() {
        inputs.push(mouse(0, 0, (if dx > 0 { 120i32 } else { -120 }) as u32, MOUSEEVENTF_HWHEEL));
    }
    for chunk in inputs.chunks(1) {
        send(chunk)?;
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    Ok(())
}

/// The virtual-key code of a key, and whether it is an extended key.
fn vk_of(k: Key) -> Result<(u16, bool), String> {
    Ok(match k {
        Key::Named(n) => match n {
            Named::Ctrl => (0x11, false),
            Named::Shift => (0x10, false),
            Named::Alt => (0x12, false),
            Named::Win => (0x5B, true),
            Named::Enter => (0x0D, false),
            Named::Tab => (0x09, false),
            Named::Escape => (0x1B, false),
            Named::Backspace => (0x08, false),
            Named::Delete => (0x2E, true),
            Named::Insert => (0x2D, true),
            Named::Home => (0x24, true),
            Named::End => (0x23, true),
            Named::PageUp => (0x21, true),
            Named::PageDown => (0x22, true),
            Named::Up => (0x26, true),
            Named::Down => (0x28, true),
            Named::Left => (0x25, true),
            Named::Right => (0x27, true),
            Named::Space => (0x20, false),
            Named::F(n) => (0x6F + u16::from(n), false),
            Named::CapsLock => (0x14, false),
            Named::NumLock => (0x90, true),
            Named::ScrollLock => (0x91, false),
            Named::PrintScreen => (0x2C, true),
            Named::Pause => (0x13, false),
            Named::Menu => (0x5D, true),
        },
        Key::Char(c) if c.is_ascii_lowercase() => (c.to_ascii_uppercase() as u16, false),
        Key::Char(c) if c.is_ascii_digit() => (c as u16, false),
        Key::Char(c) => {
            let mut units = [0u16; 2];
            let encoded = c.encode_utf16(&mut units);
            if encoded.len() != 1 {
                return Err(format!("no key for `{c}`; use the type action for such characters"));
            }
            let r = unsafe { VkKeyScanW(units[0]) };
            if r == -1 {
                return Err(format!("no key for `{c}` on this keyboard layout; use the type action"));
            }
            ((r as u16) & 0xFF, false)
        }
    })
}

pub fn key(k: Key, down: bool) -> Result<(), String> {
    let (vk, extended) = vk_of(k)?;
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16;
    let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    send(&[keyboard(vk, scan, flags)])
}

/// Types text as Unicode key events (independent of the keyboard layout). Line breaks press
/// Enter, tabs press Tab.
pub fn text(s: &str) -> Result<(), String> {
    let mut inputs: Vec<INPUT> = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    inputs.push(keyboard(0x0D, 0x1C, 0));
                    inputs.push(keyboard(0x0D, 0x1C, KEYEVENTF_KEYUP));
                }
            }
            '\n' => {
                inputs.push(keyboard(0x0D, 0x1C, 0));
                inputs.push(keyboard(0x0D, 0x1C, KEYEVENTF_KEYUP));
            }
            '\t' => {
                inputs.push(keyboard(0x09, 0x0F, 0));
                inputs.push(keyboard(0x09, 0x0F, KEYEVENTF_KEYUP));
            }
            c => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units).iter() {
                    inputs.push(keyboard(0, *u, KEYEVENTF_UNICODE));
                    inputs.push(keyboard(0, *u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                }
            }
        }
    }
    // In chunks, so slow apps keep up.
    for chunk in inputs.chunks(64) {
        send(chunk)?;
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    Ok(())
}

/// Brings a window to the front. Windows lets only the process with the last input event take
/// the foreground, so after the plain attempt this attaches to the foreground thread, and as a
/// last resort sends a key press of its own (Alt) first.
pub fn activate(id: u64) -> Result<(), String> {
    let h = hwnd(id);
    unsafe {
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        if SetForegroundWindow(h) != 0 && GetForegroundWindow() == h {
            return Ok(());
        }
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, null_mut());
        let me = GetCurrentThreadId();
        if fg_thread != 0 && fg_thread != me {
            AttachThreadInput(me, fg_thread, 1);
            BringWindowToTop(h);
            SetForegroundWindow(h);
            AttachThreadInput(me, fg_thread, 0);
        }
        if GetForegroundWindow() == h {
            return Ok(());
        }
        send(&[keyboard(0x12, 0x38, 0), keyboard(0x12, 0x38, KEYEVENTF_KEYUP)])?;
        SetForegroundWindow(h);
    }
    Ok(())
}
