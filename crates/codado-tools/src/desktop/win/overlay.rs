//! The "codado is controlling" indicator and the stop hotkey.
//!
//! A thread of its own with a message loop owns five windows: a pill at the top of the screen
//! naming what is controlled and the hotkey, and four thin bars framing the controlled window.
//! They are topmost, never take focus, let every click through, and are excluded from screen
//! captures (`WDA_EXCLUDEFROMCAPTURE`), so they never show up in the model's screenshots. The
//! hotkey is registered only while the indicator shows.
//!
//! While it shows, low-level mouse and keyboard hooks on the same thread count the user's own
//! input (events not flagged as injected, modifier keys alone aside): how the engine tells the
//! user taking the mouse back from codado's own input, whatever the timing. Mouse motion counts
//! once the physical mouse has moved the cursor [`MOVE_TOLERANCE`] pixels from where its burst
//! of motion began, so a hand resting on the mouse (a pixel of drift at a time) or a jiggler
//! going back and forth does not stop every call.

use super::super::HOTKEY_PRESSES;
use super::super::geom::Rect;
use super::sys;
use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HC_ACTION, HHOOK, HTTRANSPARENT, HWND_TOPMOST, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    LLMHF_INJECTED, LWA_ALPHA, MSG, MSLLHOOKSTRUCT, PostThreadMessageW, RegisterClassExW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes,
    SetWindowDisplayAffinity, SetWindowPos, SetWindowsHookExW, ShowWindow, TranslateMessage, UnhookWindowsHookEx, WDA_EXCLUDEFROMCAPTURE, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WM_APP, WM_HOTKEY, WM_KEYDOWN, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_SYSKEYDOWN, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

enum Cmd {
    Show { label: String, rect: Option<Rect> },
    Hide,
}

struct Handle {
    thread: u32,
    tx: Mutex<Sender<Cmd>>,
}

static OVERLAY: OnceLock<Option<Handle>> = OnceLock::new();
/// The hotkey's label once registered (`None` when every candidate was taken by another app).
static HOTKEY_LABEL: Mutex<Option<String>> = Mutex::new(None);

/// The user's own input events seen by the hooks (monotonic), and whether the hooks are in place.
static USER_INPUTS: AtomicU64 = AtomicU64::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
/// Where the current burst of physical mouse motion began (physical pixels), if one is going on:
/// codado's own (injected) moves and a second without motion end a burst.
static ANCHOR_X: AtomicI64 = AtomicI64::new(0);
static ANCHOR_Y: AtomicI64 = AtomicI64::new(0);
static ANCHORED: AtomicBool = AtomicBool::new(false);
/// When the physical mouse last moved (`GetTickCount64`).
static LAST_MOVE: AtomicU64 = AtomicU64::new(0);
/// Physical mouse motion counts as the user's input past this many pixels from the burst's start:
/// a hand resting on the mouse drifts a pixel at a time, a hand taking it back moves it further.
const MOVE_TOLERANCE: i64 = 24;
/// A burst of motion ends after this long without any.
const BURST_GAP_MS: u64 = 1000;

const HOTKEY_ID: i32 = 0xC0DA;
/// Candidates, in order: (modifiers, virtual key, label).
const HOTKEYS: &[(u32, u32, &str)] = &[(MOD_CONTROL | MOD_ALT, 0x1B, "Ctrl+Alt+Esc"), (MOD_CONTROL | MOD_ALT, 0x13, "Ctrl+Alt+Pause")];
const PILL_H: i32 = 30;
const BAR: i32 = 3;

thread_local! {
    static PILL_TEXT: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Shows the indicator (starting its thread the first time), and waits briefly for its input
/// hooks, so the call's first step already tells the user's input from codado's.
pub fn show(label: &str, rect: Option<Rect>) {
    send(Cmd::Show { label: label.to_owned(), rect });
    let until = std::time::Instant::now() + std::time::Duration::from_millis(250);
    while !HOOKED.load(Ordering::SeqCst) && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// The user's own input events so far, while the hooks are in place (see the module doc).
pub fn user_inputs() -> Option<u64> {
    HOOKED.load(Ordering::SeqCst).then(|| USER_INPUTS.load(Ordering::SeqCst))
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam != 0 {
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        let moved = wparam as u32 == WM_MOUSEMOVE;
        if info.flags & LLMHF_INJECTED != 0 {
            // codado moved the cursor (its point is in every later event): measure afresh.
            if moved {
                ANCHORED.store(false, Ordering::SeqCst);
            }
        } else {
            if moved {
                // The event's point is where the cursor goes, in physical pixels.
                let (x, y) = (i64::from(info.pt.x), i64::from(info.pt.y));
                let now = sys::now_ms();
                let quiet = now.saturating_sub(LAST_MOVE.swap(now, Ordering::SeqCst)) > BURST_GAP_MS;
                if quiet || !ANCHORED.load(Ordering::SeqCst) {
                    ANCHOR_X.store(x, Ordering::SeqCst);
                    ANCHOR_Y.store(y, Ordering::SeqCst);
                    ANCHORED.store(true, Ordering::SeqCst);
                } else if (x - ANCHOR_X.load(Ordering::SeqCst)).abs() + (y - ANCHOR_Y.load(Ordering::SeqCst)).abs() > MOVE_TOLERANCE {
                    ANCHOR_X.store(x, Ordering::SeqCst);
                    ANCHOR_Y.store(y, Ordering::SeqCst);
                    USER_INPUTS.fetch_add(1, Ordering::SeqCst);
                }
            } else {
                // Buttons and the wheel.
                USER_INPUTS.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam != 0 && matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        // Shift, Ctrl, Alt and Win alone change nothing (and start the stop hotkey).
        let modifier = matches!(info.vkCode, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5);
        if info.flags & LLKHF_INJECTED == 0 && !modifier {
            USER_INPUTS.fetch_add(1, Ordering::SeqCst);
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

fn install_hooks() -> Vec<HHOOK> {
    let module = unsafe { GetModuleHandleW(null()) };
    let hooks: Vec<HHOOK> = [
        unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), module, 0) },
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module, 0) },
    ]
    .into_iter()
    .filter(|h| !h.is_null())
    .collect();
    // Both or neither: with only one, the engine falls back to timestamps for everything.
    ANCHORED.store(false, Ordering::SeqCst);
    if hooks.len() == 2 {
        HOOKED.store(true, Ordering::SeqCst);
        hooks
    } else {
        remove_hooks(hooks);
        Vec::new()
    }
}

fn remove_hooks(hooks: Vec<HHOOK>) {
    HOOKED.store(false, Ordering::SeqCst);
    for h in hooks {
        unsafe { UnhookWindowsHookEx(h) };
    }
}

pub fn hide() {
    if OVERLAY.get().is_some() {
        send(Cmd::Hide);
    }
}

/// The stop hotkey as the indicator names it.
pub fn hotkey_label() -> Option<String> {
    HOTKEY_LABEL.lock().unwrap_or_else(|e| e.into_inner()).clone().or_else(|| Some(HOTKEYS[0].2.to_owned()))
}

fn send(cmd: Cmd) {
    let handle = OVERLAY.get_or_init(start);
    if let Some(h) = handle {
        let _ = h.tx.lock().unwrap_or_else(|e| e.into_inner()).send(cmd);
        unsafe { PostThreadMessageW(h.thread, WM_APP, 0, 0) };
    }
}

fn start() -> Option<Handle> {
    let (tx, rx) = channel::<Cmd>();
    let (ready_tx, ready_rx) = channel::<u32>();
    std::thread::Builder::new()
        .name("codado-desktop-overlay".into())
        .spawn(move || run(rx, ready_tx))
        .ok()?;
    let thread = ready_rx.recv().ok()?;
    Some(Handle { thread, tx: Mutex::new(tx) })
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_PAINT => unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut r = ps.rcPaint;
            let mut full = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut full);
            let bg = CreateSolidBrush(0x0020_2020);
            FillRect(dc, &full, bg);
            DeleteObject(bg);
            let accent = CreateSolidBrush(0x0000_8CFF);
            let stripe = RECT { left: 0, top: 0, right: 4, bottom: full.bottom };
            FillRect(dc, &stripe, accent);
            DeleteObject(accent);
            let face = wide("Segoe UI");
            let font = CreateFontW(-14, 0, 0, 0, 600, 0, 0, 0, 0, 0, 0, 5, 0, face.as_ptr());
            let old = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);
            PILL_TEXT.with(|t| {
                let t = t.borrow();
                let len = t.len().saturating_sub(1) as i32;
                r = full;
                DrawTextW(dc, t.as_ptr(), len, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            });
            SelectObject(dc, old);
            DeleteObject(font);
            EndPaint(hwnd, &ps);
            0
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn make_window(class: &[u16], alpha: u8) -> HWND {
    unsafe {
        let h = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
            class.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if !h.is_null() {
            SetLayeredWindowAttributes(h, 0, alpha, LWA_ALPHA);
            SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
        }
        h
    }
}

fn place(h: HWND, r: Rect) {
    if h.is_null() || r.is_empty() {
        return;
    }
    unsafe { SetWindowPos(h, HWND_TOPMOST, r.x, r.y, r.w, r.h, SWP_NOACTIVATE | SWP_SHOWWINDOW) };
}

fn run(rx: Receiver<Cmd>, ready: Sender<u32>) {
    sys::enable_dpi_awareness();
    let class = wide("codado-desktop-indicator");
    let bar_class = wide("codado-desktop-frame");
    unsafe {
        let module = GetModuleHandleW(null());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: module,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
        let bar = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(bar_proc),
            hInstance: module,
            lpszClassName: bar_class.as_ptr(),
            hbrBackground: CreateSolidBrush(0x0000_8CFF),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&bar);
    }
    let pill = make_window(&class, 235);
    let bars: Vec<HWND> = (0..4).map(|_| make_window(&bar_class, 220)).collect();
    let _ = ready.send(unsafe { GetCurrentThreadId() });
    let mut hotkey = false;
    let mut hooks: Vec<HHOOK> = Vec::new();
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let r = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if r == 0 || r == -1 {
            break;
        }
        match msg.message {
            WM_HOTKEY if msg.wParam == HOTKEY_ID as usize => {
                HOTKEY_PRESSES.fetch_add(1, Ordering::SeqCst);
            }
            WM_APP => {
                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        Cmd::Show { label, rect } => {
                            if !hotkey {
                                hotkey = register_hotkey();
                            }
                            if hooks.is_empty() {
                                hooks = install_hooks();
                            }
                            let key = HOTKEY_LABEL.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            let text = match key {
                                Some(k) => format!("codado is controlling {label}  ·  {k} stops it"),
                                None => format!("codado is controlling {label}  ·  move the mouse to stop it"),
                            };
                            PILL_TEXT.with(|t| *t.borrow_mut() = wide(&text));
                            let screens = sys::monitors();
                            let screen = rect
                                .and_then(|r| screens.iter().find(|s| s.contains(r.center())).copied())
                                .or_else(|| screens.first().copied())
                                .unwrap_or(Rect::new(0, 0, 1280, 720));
                            let w = (text.chars().count() as i32 * 8 + 48).clamp(260, screen.w - 40);
                            place(pill, Rect::new(screen.x + (screen.w - w) / 2, screen.y + 6, w, PILL_H));
                            unsafe { InvalidateRect(pill, null(), 1) };
                            match rect {
                                Some(r) if !r.is_empty() => {
                                    place(bars[0], Rect::new(r.x - BAR, r.y - BAR, r.w + 2 * BAR, BAR));
                                    place(bars[1], Rect::new(r.x - BAR, r.bottom(), r.w + 2 * BAR, BAR));
                                    place(bars[2], Rect::new(r.x - BAR, r.y, BAR, r.h));
                                    place(bars[3], Rect::new(r.right(), r.y, BAR, r.h));
                                }
                                _ => {
                                    for b in &bars {
                                        unsafe { ShowWindow(*b, SW_HIDE) };
                                    }
                                }
                            }
                        }
                        Cmd::Hide => {
                            unsafe { ShowWindow(pill, SW_HIDE) };
                            for b in &bars {
                                unsafe { ShowWindow(*b, SW_HIDE) };
                            }
                            if hotkey {
                                unsafe { UnregisterHotKey(null_mut(), HOTKEY_ID) };
                                hotkey = false;
                            }
                            remove_hooks(std::mem::take(&mut hooks));
                        }
                    }
                }
            }
            _ => unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }
}

unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        return HTTRANSPARENT as LRESULT;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn register_hotkey() -> bool {
    for (mods, vk, label) in HOTKEYS {
        if unsafe { RegisterHotKey(null_mut(), HOTKEY_ID, mods | MOD_NOREPEAT, *vk) } != 0 {
            *HOTKEY_LABEL.lock().unwrap_or_else(|e| e.into_inner()) = Some((*label).to_owned());
            return true;
        }
    }
    *HOTKEY_LABEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
    false
}
