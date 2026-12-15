//! The "codado is controlling" indicator and the stop hotkey on X11.
//!
//! A thread of its own, with its own X connection, owns five override-redirect windows (the
//! window manager never sees them): a pill naming what is controlled and the hotkey, and four
//! thin bars framing the controlled window. Their input region is empty (SHAPE), so clicks go
//! through to whatever is below. X11 cannot keep a window out of screen captures, so the pill
//! keeps clear of the controlled window (the top of its screen, else the bottom) and the bars sit
//! just outside it; captures grey out what of the indicator shows ([`shown_rects`]). The hotkey is
//! grabbed on the root window (`GrabKey`, also with Caps Lock and Num Lock on) only while the
//! indicator shows. It shows bright while a call acts and dimmed (grey) while the model thinks
//! between the calls of a turn (`signal.rs` decides which); dimmed, the frame follows its window,
//! and leaves it while it is minimized or once it closed.
//!
//! While a call acts, the thread also counts the user's own input: XInput2 raw events, which name
//! the device each event came from. Injected input (XTEST, codado's or any other program's)
//! comes from the server's XTEST devices; everything else is a person at a mouse or keyboard.
//! Modifier keys alone do not count (they start the stop hotkey), nor does a mouse moving less
//! than [`MOVE_TOLERANCE`] pixels from where its burst began (a desk bump). A server with no
//! input devices of its own (Xvfb, whose mouse and keyboard never send anything) gives no count,
//! and the engine goes by the cursor and the idle time.

use super::super::backend::Overlay;
use super::super::geom::Rect;
use super::super::signal::{self, Follow, WindowNow};
use super::sys;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeGCAux, ChangeWindowAttributesAux, Char2b, ClipOrdering, ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask,
    GrabMode, ModMask, PropMode, Rectangle, StackMode, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

enum Cmd {
    Show { o: Overlay, screens: Vec<Rect> },
    Hide,
}

static TX: OnceLock<Mutex<Sender<(u64, Cmd)>>> = OnceLock::new();
/// Commands sent, and the last one the thread finished.
static SENT: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
/// The hotkey's label once grabbed (`None` when every candidate was taken by another client).
static HOTKEY_LABEL: Mutex<Option<String>> = Mutex::new(None);
/// The indicator's windows, which the window list leaves out.
static WINDOWS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// Where they show now (screen rectangles), which captures grey out.
static SHOWN: Mutex<Vec<Rect>> = Mutex::new(Vec::new());
/// The user's own input events counted so far, and whether they are being counted (raw events
/// selected while the indicator shows, on a server with input devices of its own).
static USER_INPUTS: AtomicU64 = AtomicU64::new(0);
static COUNTING: AtomicBool = AtomicBool::new(false);

const ESCAPE: u32 = 0xff1b;
const PAUSE: u32 = 0xff13;
/// Candidates, in order: (keysym, label), each with Ctrl+Alt.
const HOTKEYS: &[(u32, &str)] = &[(ESCAPE, "Ctrl+Alt+Esc"), (PAUSE, "Ctrl+Alt+Pause")];
const PILL_H: i32 = 30;
const BAR: i32 = 3;
const BG: u32 = 0x20_2020;
const ACCENT: u32 = 0xFF_8C00;
/// The accent while dimmed (the model thinks).
const DIM: u32 = 0x80_8080;
const TEXT: u32 = 0xFF_FFFF;
/// How long [`wait`] waits for the thread (the hotkey grabbed or released).
const ACK_WAIT: Duration = Duration::from_millis(300);
/// How often the thread looks for the hotkey and repaints while the indicator shows.
const POLL: Duration = Duration::from_millis(15);
/// How far (in pixels, across and down added) the mouse moves from where its burst began before
/// it counts as the user's.
const MOVE_TOLERANCE: i32 = 24;
/// A pause this long in the mouse's motion starts a new burst.
const BURST_GAP: Duration = Duration::from_millis(1000);
/// Shift, Control, Meta, Alt, Super, Hyper (left and right) and AltGr: modifiers alone.
const MODIFIER_KEYSYMS: &[u32] = &[0xffe1, 0xffe2, 0xffe3, 0xffe4, 0xffe7, 0xffe8, 0xffe9, 0xffea, 0xffeb, 0xffec, 0xffed, 0xffee, 0xfe03];

/// Tells the indicator what to show (starting its thread the first time), without waiting:
/// returns the command's number for [`wait`].
pub fn post(o: Option<&Overlay>, screens: Vec<Rect>) -> u64 {
    match o {
        Some(o) => send(Cmd::Show { o: o.clone(), screens }),
        None if TX.get().is_some() => send(Cmd::Hide),
        None => 0,
    }
}

/// Waits briefly until the indicator carried out command `n`, so the hotkey works from the
/// call's first step.
pub fn wait(n: u64) {
    let until = Instant::now() + ACK_WAIT;
    while DONE.load(Ordering::SeqCst) < n && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Hides the indicator (without waiting).
pub fn hide() {
    post(None, Vec::new());
}

/// Where the indicator shows now (screen rectangles).
pub fn shown_rects() -> Vec<Rect> {
    SHOWN.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The stop hotkey as the indicator names it.
pub fn hotkey_label() -> Option<String> {
    HOTKEY_LABEL.lock().unwrap_or_else(|e| e.into_inner()).clone().or_else(|| Some(HOTKEYS[0].1.to_owned()))
}

/// The user's own input events so far, while they are counted (see the module doc).
pub fn user_inputs() -> Option<u64> {
    COUNTING.load(Ordering::SeqCst).then(|| USER_INPUTS.load(Ordering::SeqCst))
}

/// The indicator's window ids.
pub fn windows() -> HashSet<u32> {
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect()
}

fn send(cmd: Cmd) -> u64 {
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<(u64, Cmd)>();
        let _ = std::thread::Builder::new().name("codado-desktop-overlay".into()).spawn(move || run(rx));
        Mutex::new(tx)
    });
    let tx = tx.lock().unwrap_or_else(|e| e.into_inner());
    let n = SENT.fetch_add(1, Ordering::SeqCst) + 1;
    if tx.send((n, cmd)).is_err() { 0 } else { n }
}

fn publish(rects: Vec<Rect>) {
    *SHOWN.lock().unwrap_or_else(|e| e.into_inner()) = rects;
}

fn run(rx: Receiver<(u64, Cmd)>) {
    let mut ind: Option<Indicator> = None;
    let mut showing = false;
    loop {
        let msg = if showing {
            match rx.recv_timeout(POLL) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => return,
            }
        };
        if let Some((n, cmd)) = msg {
            match cmd {
                Cmd::Show { o, screens } => {
                    // Connect the first time, and again after the X server went away.
                    for _ in 0..2 {
                        if ind.is_none() {
                            ind = Indicator::new().ok();
                        }
                        match ind.as_mut().map(|i| i.show(&o, &screens)) {
                            Some(Ok(())) => break,
                            Some(Err(_)) => ind = None,
                            None => break,
                        }
                    }
                    showing = ind.is_some();
                }
                Cmd::Hide => {
                    if let Some(i) = ind.as_mut()
                        && i.hide().is_err()
                    {
                        ind = None;
                    }
                    showing = false;
                }
            }
            if ind.is_none() {
                publish(Vec::new());
            }
            DONE.fetch_max(n, Ordering::SeqCst);
        }
        if let Some(i) = ind.as_mut()
            && i.pump().is_err()
        {
            ind = None;
            showing = false;
            publish(Vec::new());
        }
    }
}

struct Font {
    id: u32,
    ascent: i32,
    descent: i32,
    /// Two-byte glyph indices (an ISO 10646 font); else Latin-1 only.
    wide: bool,
}

struct Indicator {
    conn: RustConnection,
    root: u32,
    pill: u32,
    bars: [u32; 4],
    gc_bg: u32,
    gc_text: u32,
    gc_accent: u32,
    /// The accent's pixel value bright and dimmed, and which shows (`None`: not set yet).
    accent: (u32, u32),
    acting: Option<bool>,
    font: Option<Font>,
    text: Vec<Char2b>,
    pill_w: i32,
    /// Where the pill is, the screens it goes on, and the rectangle the frame is around.
    pill_at: Rect,
    screens: Vec<Rect>,
    framed: Option<Rect>,
    /// Dimmed: the window the frame follows, when it last looked, and a connection of its own
    /// to look with (opened on first use).
    follow: Option<u64>,
    last_follow: Instant,
    looker: Option<(sys::X, sys::ProcessNames)>,
    /// The grabbed hotkey: (keycode, Ctrl+Alt mask), and every modifier combination grabbed.
    hotkey: Option<(u8, u16)>,
    grabbed: Vec<u16>,
    alt_mask: u16,
    num_mask: u16,
    last_raise: Instant,
    shown: bool,
    input: Option<Input>,
}

/// Counting the user's input through XInput2 raw events.
#[derive(Default)]
struct Input {
    /// Whether raw events are selected (while the indicator shows).
    selected: bool,
    /// The server's XTEST devices (injected input) and its other input devices.
    xtest: HashSet<u16>,
    devices: HashSet<u16>,
    /// Keycodes of modifier keys.
    modifiers: HashSet<u8>,
    mouse: Burst,
}

/// What an input device's events are.
#[derive(Debug, PartialEq, Eq)]
enum DeviceKind {
    /// XTEST: input injected by a program (codado or another).
    Injected,
    /// A virtual display's own mouse and keyboard, which never send anything.
    Placeholder,
    /// A person's mouse, keyboard, touchpad... (or a remote desktop server's devices).
    Person,
}

fn device_kind(name: &str) -> DeviceKind {
    if name.contains("XTEST") {
        DeviceKind::Injected
    } else if name.starts_with("Xvfb ") {
        DeviceKind::Placeholder
    } else {
        DeviceKind::Person
    }
}

/// The mouse's motion, in bursts: a burst begins after a pause (or after codado moved the
/// cursor), and counts as the user's once it took the cursor [`MOVE_TOLERANCE`] pixels away
/// from where it began, and again each time it goes as far from there.
#[derive(Default)]
struct Burst {
    anchor: Option<(i32, i32)>,
    last: Option<Instant>,
}

impl Burst {
    /// The user's mouse moved the cursor to `p` at `now`: whether that counts.
    fn moved(&mut self, p: (i32, i32), now: Instant) -> bool {
        let quiet = self.last.is_none_or(|t| now.duration_since(t) > BURST_GAP);
        self.last = Some(now);
        match self.anchor {
            Some((ax, ay)) if !quiet => {
                let far = (p.0 - ax).abs() + (p.1 - ay).abs() > MOVE_TOLERANCE;
                if far {
                    self.anchor = Some(p);
                }
                far
            }
            _ => {
                self.anchor = Some(p);
                false
            }
        }
    }

    /// Someone else moved the cursor: the next burst measures from where it is then.
    fn reset(&mut self) {
        self.anchor = None;
    }
}

type Res<T> = Result<T, Box<dyn std::error::Error>>;

impl Indicator {
    fn new() -> Res<Indicator> {
        let (conn, screen) = RustConnection::connect(None)?;
        let s = conn.setup().roots.get(screen).ok_or("no screen")?.clone();
        let root = s.root;
        let visual = s.allowed_depths.iter().flat_map(|d| d.visuals.iter()).find(|v| v.visual_id == s.root_visual).cloned();
        // A true-color pixel for an RGB value, from the root visual's masks.
        let pixel = |rgb: u32| -> u32 {
            let Some(v) = &visual else { return if rgb == BG { s.black_pixel } else { s.white_pixel } };
            if v.red_mask == 0 {
                return if rgb == BG { s.black_pixel } else { s.white_pixel };
            }
            let put = |c: u32, mask: u32| {
                let shift = mask.trailing_zeros();
                let bits = (mask >> shift).count_ones();
                ((c >> (8u32.saturating_sub(bits))) << shift) & mask
            };
            put((rgb >> 16) & 0xff, v.red_mask) | put((rgb >> 8) & 0xff, v.green_mask) | put(rgb & 0xff, v.blue_mask)
        };
        let has_shape = conn.extension_information(shape::X11_EXTENSION_NAME)?.is_some();
        let pid_atom = conn.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
        let make = |bg: u32, events: EventMask| -> Res<u32> {
            let id = conn.generate_id()?;
            let aux = CreateWindowAux::new().background_pixel(pixel(bg)).border_pixel(0u32).override_redirect(1u32).event_mask(events);
            conn.create_window(x11rb::COPY_DEPTH_FROM_PARENT, id, root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, x11rb::COPY_FROM_PARENT, &aux)?;
            conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_NAME, AtomEnum::STRING, b"codado indicator")?;
            conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, b"codado-indicator\0codado\0")?;
            conn.change_property32(PropMode::REPLACE, id, pid_atom, AtomEnum::CARDINAL, &[std::process::id()])?;
            if has_shape {
                // An empty input region: every click goes to the window below.
                conn.shape_rectangles(shape::SO::SET, shape::SK::INPUT, ClipOrdering::UNSORTED, id, 0, 0, &[])?;
            }
            Ok(id)
        };
        let pill = make(BG, EventMask::EXPOSURE)?;
        let bars = [make(ACCENT, EventMask::NO_EVENT)?, make(ACCENT, EventMask::NO_EVENT)?, make(ACCENT, EventMask::NO_EVENT)?, make(ACCENT, EventMask::NO_EVENT)?];
        *WINDOWS.lock().unwrap_or_else(|e| e.into_inner()) = std::iter::once(pill).chain(bars).collect();

        let mut font = None;
        for name in [
            "-misc-fixed-bold-r-normal--13-*-*-*-*-*-iso10646-1",
            "-misc-fixed-medium-r-semicondensed--13-*-*-*-*-*-iso10646-1",
            "-*-dejavu sans-bold-r-normal--13-*-*-*-*-*-iso10646-1",
            "7x13bold",
            "fixed",
        ] {
            let id = conn.generate_id()?;
            if conn.open_font(id, name.as_bytes())?.check().is_err() {
                continue;
            }
            let q = conn.query_font(id)?.reply()?;
            font = Some(Font { id, ascent: q.font_ascent.into(), descent: q.font_descent.into(), wide: q.max_byte1 > 0 });
            break;
        }
        let gc = |fg: u32| -> Res<u32> {
            let id = conn.generate_id()?;
            let mut aux = CreateGCAux::new().foreground(pixel(fg)).background(pixel(BG)).graphics_exposures(0u32);
            if let Some(f) = &font {
                aux = aux.font(f.id);
            }
            conn.create_gc(id, pill, &aux)?;
            Ok(id)
        };
        let (gc_bg, gc_text, gc_accent) = (gc(BG)?, gc(TEXT)?, gc(ACCENT)?);
        let accent = (pixel(ACCENT), pixel(DIM));

        // Which modifier bits Alt and Num Lock are on (usually Mod1 and Mod2).
        let (mut alt_mask, mut num_mask) = (u16::from(ModMask::M1), u16::from(ModMask::M2));
        let setup = conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let per = usize::from(map.keysyms_per_keycode).max(1);
        let syms_of = |code: u8| -> &[u32] {
            let i = usize::from(code.wrapping_sub(min)) * per;
            map.keysyms.get(i..i + per).unwrap_or(&[])
        };
        let mods = conn.get_modifier_mapping()?.reply()?;
        let per_mod = mods.keycodes.len() / 8;
        if per_mod > 0 {
            for (bit, codes) in mods.keycodes.chunks(per_mod).enumerate().skip(3) {
                let has = |wanted: &[u32]| codes.iter().any(|&c| c != 0 && syms_of(c).iter().any(|s| wanted.contains(s)));
                if has(&[0xffe9, 0xffea, 0xffe7, 0xffe8]) {
                    alt_mask = 1 << bit;
                }
                if has(&[0xff7f]) {
                    num_mask = 1 << bit;
                }
            }
        }
        let xi2 = conn.extension_information(xinput::X11_EXTENSION_NAME)?.is_some()
            && conn.xinput_xi_query_version(2, 2)?.reply().is_ok_and(|v| v.major_version >= 2);
        conn.flush()?;
        Ok(Indicator {
            conn,
            root,
            pill,
            bars,
            gc_bg,
            gc_text,
            gc_accent,
            accent,
            acting: None,
            font,
            text: Vec::new(),
            pill_w: 260,
            pill_at: Rect::default(),
            screens: Vec::new(),
            framed: None,
            follow: None,
            last_follow: Instant::now(),
            looker: None,
            hotkey: None,
            grabbed: Vec::new(),
            alt_mask,
            num_mask,
            last_raise: Instant::now(),
            shown: false,
            input: xi2.then(Input::default),
        })
    }

    /// Which devices are XTEST's and which are real, and which keys are modifiers.
    fn read_devices(&mut self) -> Res<()> {
        let Some(input) = self.input.as_mut() else { return Ok(()) };
        let infos = self.conn.xinput_xi_query_device(0u16)?.reply()?.infos;
        input.xtest.clear();
        input.devices.clear();
        for d in infos {
            if !matches!(d.type_, xinput::DeviceType::SLAVE_POINTER | xinput::DeviceType::SLAVE_KEYBOARD) {
                continue;
            }
            // (Where a virtual display's own devices are all there is, as with x11vnc sharing
            // an Xvfb, everyone's input is injected: the engine goes by the cursor then.)
            match device_kind(&String::from_utf8_lossy(&d.name)) {
                DeviceKind::Injected => {
                    input.xtest.insert(d.deviceid);
                }
                DeviceKind::Person => {
                    input.devices.insert(d.deviceid);
                }
                DeviceKind::Placeholder => {}
            }
        }
        COUNTING.store(input.selected && !input.devices.is_empty(), Ordering::SeqCst);
        Ok(())
    }

    fn read_modifiers(&mut self) -> Res<()> {
        let Some(input) = self.input.as_mut() else { return Ok(()) };
        let setup = self.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = self.conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let per = usize::from(map.keysyms_per_keycode).max(1);
        input.modifiers = map.keysyms.chunks(per).enumerate().filter(|(_, syms)| syms.first().is_some_and(|s| MODIFIER_KEYSYMS.contains(s))).map(|(i, _)| min + i as u8).collect();
        Ok(())
    }

    /// Starts (or stops) receiving raw input events: from every master device, and the device
    /// list's changes (a mouse plugged in).
    fn watch_input(&mut self, on: bool) -> Res<()> {
        let Some(input) = self.input.as_mut() else { return Ok(()) };
        if input.selected == on {
            return Ok(());
        }
        let raw = if on { xinput::XIEventMask::RAW_KEY_PRESS | xinput::XIEventMask::RAW_BUTTON_PRESS | xinput::XIEventMask::RAW_MOTION } else { xinput::XIEventMask::from(0u32) };
        let hierarchy = if on { xinput::XIEventMask::HIERARCHY } else { xinput::XIEventMask::from(0u32) };
        let masks = [xinput::EventMask { deviceid: 1, mask: vec![raw] }, xinput::EventMask { deviceid: 0, mask: vec![hierarchy] }];
        self.conn.xinput_xi_select_events(self.root, &masks)?;
        input.selected = on;
        input.mouse.reset();
        if on {
            self.read_devices()?;
            self.read_modifiers()?;
        } else {
            COUNTING.store(false, Ordering::SeqCst);
        }
        Ok(())
    }

    fn keycode(&self, keysym: u32) -> Res<Option<u8>> {
        let setup = self.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = self.conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let per = usize::from(map.keysyms_per_keycode).max(1);
        Ok(map.keysyms.chunks(per).position(|s| s.first() == Some(&keysym)).map(|i| min + i as u8))
    }

    /// Grabs the first hotkey candidate no other client holds.
    fn grab(&mut self) -> Res<()> {
        let base = u16::from(ModMask::CONTROL) | self.alt_mask;
        let lock = u16::from(ModMask::LOCK);
        let mut extras = vec![0, lock, self.num_mask, lock | self.num_mask];
        extras.dedup();
        for (keysym, label) in HOTKEYS {
            let Some(code) = self.keycode(*keysym)? else { continue };
            let mut got = Vec::new();
            for extra in &extras {
                let mods = base | extra;
                let ok = self.conn.grab_key(false, self.root, ModMask::from(mods), code, GrabMode::ASYNC, GrabMode::ASYNC)?.check().is_ok();
                if ok {
                    got.push(mods);
                } else if *extra == 0 {
                    break;
                }
            }
            if got.first() == Some(&base) {
                self.hotkey = Some((code, base));
                self.grabbed = got;
                *HOTKEY_LABEL.lock().unwrap_or_else(|e| e.into_inner()) = Some((*label).to_owned());
                return Ok(());
            }
            for mods in got {
                self.conn.ungrab_key(code, self.root, ModMask::from(mods))?;
            }
        }
        *HOTKEY_LABEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }

    fn ungrab(&mut self) -> Res<()> {
        if let Some((code, _)) = self.hotkey.take() {
            for mods in self.grabbed.drain(..) {
                self.conn.ungrab_key(code, self.root, ModMask::from(mods))?;
            }
        }
        Ok(())
    }

    fn place(&self, w: u32, r: Rect) -> Res<()> {
        if r.is_empty() {
            self.conn.unmap_window(w)?;
            return Ok(());
        }
        let aux = ConfigureWindowAux::new().x(r.x).y(r.y).width(r.w as u32).height(r.h as u32).stack_mode(StackMode::ABOVE);
        self.conn.configure_window(w, &aux)?;
        self.conn.map_window(w)?;
        Ok(())
    }

    /// Where the pill goes: centred at the top of the screen the frame is on, or at the bottom
    /// when the top would cover the framed window (screenshots of it then do not show the pill).
    fn pill_rect(&self, rect: Option<Rect>) -> Rect {
        let screen = rect
            .and_then(|r| self.screens.iter().find(|s| s.contains(r.center())).copied())
            .or_else(|| self.screens.first().copied())
            .unwrap_or(Rect::new(0, 0, 1280, 720));
        let w = self.pill_w.min((screen.w - 40).max(260));
        let x = screen.x + (screen.w - w) / 2;
        let top = Rect::new(x, screen.y + 6, w, PILL_H);
        let bottom = Rect::new(x, screen.bottom() - 6 - PILL_H, w, PILL_H);
        match rect {
            Some(r) => {
                let around = Rect::new(r.x - BAR - 2, r.y - BAR - 2, r.w + 2 * BAR + 4, r.h + 2 * BAR + 4);
                if !top.intersect(&around).is_empty() && bottom.intersect(&around).is_empty() { bottom } else { top }
            }
            None => top,
        }
    }

    /// The bars around `r` (none: unmapped).
    fn bar_rects(r: Option<Rect>) -> Vec<Rect> {
        match r {
            Some(r) if !r.is_empty() => vec![
                Rect::new(r.x - BAR, r.y - BAR, r.w + 2 * BAR, BAR),
                Rect::new(r.x - BAR, r.bottom(), r.w + 2 * BAR, BAR),
                Rect::new(r.x - BAR, r.y, BAR, r.h),
                Rect::new(r.right(), r.y, BAR, r.h),
            ],
            _ => Vec::new(),
        }
    }

    /// Puts the pill and the frame where they go for `rect`, and tells captures where they are.
    fn arrange(&mut self, rect: Option<Rect>) -> Res<()> {
        let pill = self.pill_rect(rect);
        self.place(self.pill, pill)?;
        self.pill_at = pill;
        let bars = Self::bar_rects(rect);
        if bars.is_empty() {
            for b in self.bars {
                self.conn.unmap_window(b)?;
            }
        } else {
            for (w, r) in self.bars.into_iter().zip(&bars) {
                self.place(w, *r)?;
            }
        }
        self.framed = rect.filter(|r| !r.is_empty());
        publish(std::iter::once(pill).chain(bars).collect());
        Ok(())
    }

    /// Bright (a call acts) or dimmed (the model thinks).
    fn set_look(&mut self, acting: bool) -> Res<()> {
        if self.acting == Some(acting) {
            return Ok(());
        }
        let px = if acting { self.accent.0 } else { self.accent.1 };
        self.conn.change_gc(self.gc_accent, &ChangeGCAux::new().foreground(px))?;
        for b in self.bars {
            self.conn.change_window_attributes(b, &ChangeWindowAttributesAux::new().background_pixel(px))?;
            self.conn.clear_area(false, b, 0, 0, 0, 0)?;
        }
        self.acting = Some(acting);
        Ok(())
    }

    fn show(&mut self, o: &Overlay, screens: &[Rect]) -> Res<()> {
        if self.hotkey.is_none() {
            self.grab()?;
        }
        let key = HOTKEY_LABEL.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let text = signal::pill_text(o, key.as_deref());
        let wide = self.font.as_ref().is_some_and(|f| f.wide);
        self.text = text
            .encode_utf16()
            .take(250)
            .map(|u| if wide || u <= 0xff { u } else { u16::from(b'?') })
            .map(|u| Char2b { byte1: (u >> 8) as u8, byte2: (u & 0xff) as u8 })
            .collect();
        let text_w = match &self.font {
            Some(f) => self.conn.query_text_extents(f.id, &self.text)?.reply()?.overall_width,
            None => 0,
        };
        self.screens = screens.to_vec();
        self.pill_w = (text_w + 48).max(260);
        self.set_look(o.acting)?;
        self.arrange(o.rect)?;
        self.pill_w = self.pill_at.w;
        self.draw()?;
        // The user's input stops a call only while one acts: moving the mouse while the model
        // thinks is not taking over.
        self.watch_input(o.acting)?;
        self.shown = true;
        self.follow = if o.acting { None } else { o.window };
        self.last_raise = Instant::now();
        self.last_follow = Instant::now();
        // Round trip: the grab, the windows and the input watch are in place before the call
        // goes on.
        self.conn.get_input_focus()?.reply()?;
        Ok(())
    }

    /// Dimmed: the frame goes where its window went (and the pill out of its way).
    fn follow_window(&mut self) -> Res<()> {
        let Some(id) = self.follow else { return Ok(()) };
        if self.looker.as_ref().is_none_or(|(x, _)| !x.alive()) {
            self.looker = sys::X::connect().ok().map(|x| (x, sys::ProcessNames::default()));
        }
        let Some((x, names)) = self.looker.as_mut() else { return Ok(()) };
        let now = match x.list(names, &windows()) {
            Ok(list) => list.into_iter().find(|w| w.info.id == id).map(|w| WindowNow { rect: w.info.rect, visible: !w.info.minimized }),
            Err(_) => {
                self.looker = None;
                return Ok(());
            }
        };
        match signal::follow(self.framed, now) {
            Follow::Stay => return Ok(()),
            Follow::Move(r) => self.arrange(Some(r))?,
            Follow::Hide => self.arrange(None)?,
        }
        self.draw()
    }

    fn draw(&self) -> Res<()> {
        let (w, h) = (self.pill_w as u16, PILL_H as u16);
        self.conn.poly_fill_rectangle(self.pill, self.gc_bg, &[Rectangle { x: 0, y: 0, width: w, height: h }])?;
        self.conn.poly_fill_rectangle(self.pill, self.gc_accent, &[Rectangle { x: 0, y: 0, width: 4, height: h }])?;
        if let Some(f) = &self.font {
            let text_w = self.conn.query_text_extents(f.id, &self.text)?.reply()?.overall_width;
            let x = ((self.pill_w - text_w) / 2).max(10);
            let y = (PILL_H + f.ascent - f.descent) / 2;
            self.conn.image_text16(self.pill, self.gc_text, x as i16, y as i16, &self.text)?;
        }
        self.conn.flush()?;
        Ok(())
    }

    fn hide(&mut self) -> Res<()> {
        publish(Vec::new());
        self.conn.unmap_window(self.pill)?;
        for b in self.bars {
            self.conn.unmap_window(b)?;
        }
        self.ungrab()?;
        self.watch_input(false)?;
        self.shown = false;
        self.follow = None;
        self.framed = None;
        self.conn.get_input_focus()?.reply()?;
        Ok(())
    }

    /// Counts hotkey presses and the user's input, repaints, and keeps the indicator above
    /// windows raised since.
    fn pump(&mut self) -> Res<()> {
        let mut redraw = false;
        let (mut user_moved, mut devices_changed, mut keys_changed) = (false, false, false);
        while let Some(ev) = self.conn.poll_for_event()? {
            let real = |source: u16| self.input.as_ref().is_some_and(|i| i.selected && !i.xtest.contains(&source) && i.devices.contains(&source));
            match ev {
                Event::XinputRawKeyPress(e) => {
                    let modifier = self.input.as_ref().is_some_and(|i| u8::try_from(e.detail).is_ok_and(|k| i.modifiers.contains(&k)));
                    if real(e.sourceid) && !modifier {
                        USER_INPUTS.fetch_add(1, Ordering::SeqCst);
                    }
                }
                // Buttons and the wheel.
                Event::XinputRawButtonPress(e) if real(e.sourceid) => {
                    USER_INPUTS.fetch_add(1, Ordering::SeqCst);
                }
                Event::XinputRawMotion(e) => {
                    if real(e.sourceid) {
                        user_moved = true;
                    } else if let Some(i) = self.input.as_mut() {
                        // codado moved the cursor (or another program did): measure afresh.
                        i.mouse.reset();
                    }
                }
                Event::XinputHierarchy(_) => devices_changed = true,
                Event::MappingNotify(_) => keys_changed = true,
                Event::KeyPress(e) => {
                    if let Some((code, mods)) = self.hotkey
                        && e.detail == code
                        && u16::from(e.state) & mods == mods
                    {
                        signal::hotkey_pressed();
                    }
                }
                Event::Expose(e) if e.window == self.pill && e.count == 0 => redraw = true,
                _ => {}
            }
        }
        if devices_changed {
            self.read_devices()?;
        }
        if keys_changed {
            self.read_modifiers()?;
        }
        if user_moved {
            let p = self.conn.query_pointer(self.root)?.reply()?;
            let (x, y) = (i32::from(p.root_x), i32::from(p.root_y));
            if let Some(i) = self.input.as_mut()
                && i.mouse.moved((x, y), Instant::now())
            {
                USER_INPUTS.fetch_add(1, Ordering::SeqCst);
            }
        }
        if self.shown {
            if redraw {
                self.draw()?;
            }
            if self.follow.is_some() && self.last_follow.elapsed() >= Duration::from_millis(signal::FOLLOW_MS) {
                self.last_follow = Instant::now();
                self.follow_window()?;
            }
            if self.last_raise.elapsed() > Duration::from_millis(500) {
                for w in std::iter::once(self.pill).chain(self.bars) {
                    self.conn.configure_window(w, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?;
                }
                self.conn.flush()?;
                self.last_raise = Instant::now();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_are_injected_placeholders_or_a_persons() {
        assert_eq!(device_kind("Virtual core XTEST pointer"), DeviceKind::Injected);
        assert_eq!(device_kind("second XTEST keyboard"), DeviceKind::Injected);
        assert_eq!(device_kind("Xvfb mouse"), DeviceKind::Placeholder);
        assert_eq!(device_kind("Xvfb keyboard"), DeviceKind::Placeholder);
        assert_eq!(device_kind("Logitech USB Optical Mouse"), DeviceKind::Person);
        assert_eq!(device_kind("AT Translated Set 2 keyboard"), DeviceKind::Person);
        assert_eq!(device_kind("Xephyr virtual mouse"), DeviceKind::Person);
        assert_eq!(device_kind("TigerVNC pointer"), DeviceKind::Person, "a remote user's input");
    }

    #[test]
    fn a_mouse_counts_once_it_goes_somewhere() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut m = Burst::default();
        // The first motion of a burst only marks where it began; a bump of a few pixels is not
        // the user's.
        assert!(!m.moved((100, 100), ms(0)));
        assert!(!m.moved((110, 105), ms(20)));
        assert!(m.moved((120, 110), ms(40)), "30 px from where it began");
        assert!(!m.moved((130, 110), ms(60)), "measured afresh from there");
        // After a pause, a new burst.
        assert!(!m.moved((300, 300), ms(2_000)));
        assert!(m.moved((330, 300), ms(2_020)));
        // codado moved the cursor in between: measured from where the user's mouse then is.
        m.reset();
        assert!(!m.moved((600, 600), ms(2_040)));
        assert!(!m.moved((610, 600), ms(2_060)));
    }
}
