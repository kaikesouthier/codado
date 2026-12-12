//! X11 plumbing over `x11rb`: the window list (EWMH, process ids from the X-Resource extension),
//! the foreground window and activation, capture (`GetImage`), input (XTEST), the cursor, the
//! idle time (MIT-SCREEN-SAVER) and the keyboard mapping.
//!
//! Coordinates are root-window pixels: X11 has no per-monitor scaling, so they are physical.

use super::super::backend::{Button, WindowInfo};
use super::super::geom::{Point, Rect};
use super::super::keys::{Key, Named};
use super::super::pixels::Pixels;
use super::super::safety::app_key;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::res::{self, ConnectionExt as _};
use x11rb::protocol::screensaver::{self, ConnectionExt as _};
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask, ImageFormat, ImageOrder, InputFocus, MapState, StackMode,
    WindowClass,
};
use x11rb::protocol::xtest::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        _NET_CLIENT_LIST,
        _NET_CLIENT_LIST_STACKING,
        _NET_ACTIVE_WINDOW,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_PID,
        _NET_WM_NAME,
        _NET_WM_STATE,
        _NET_WM_STATE_HIDDEN,
        _GTK_FRAME_EXTENTS,
        WM_STATE,
        UTF8_STRING,
        AT_SPI_BUS,
    }
}

/// Milliseconds on a monotonic clock (the same clock as [`X::last_input_ms`]).
pub fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    // Starts at 1 s so that "no input yet" (0) is always in the past.
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1_000
}

/// The `DISPLAY` codado connects to, for messages.
pub fn display_name() -> String {
    std::env::var("DISPLAY").unwrap_or_default()
}

trait Ctx<T> {
    fn ctx(self, what: &str) -> Result<T, String>;
}

impl<T, E: std::fmt::Display> Ctx<T> for Result<T, E> {
    fn ctx(self, what: &str) -> Result<T, String> {
        self.map_err(|e| format!("{what} failed: {e}"))
    }
}

/// App names by process id (reading `/proc` for each window is the slow part of listing them).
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

/// The app of a process: its executable's name (`/proc/<pid>/exe`), or its command name when
/// the executable cannot be read (another user's process).
fn process_app(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
        let s = exe.to_string_lossy();
        return Some(app_key(s.strip_suffix(" (deleted)").unwrap_or(&s)));
    }
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(app_key(comm.trim())).filter(|s| !s.is_empty())
}

/// How the root window's pixels are laid out.
#[derive(Clone, Copy, Debug)]
struct PixelFormat {
    bpp: u8,
    pad: u8,
    red: u32,
    green: u32,
    blue: u32,
    msb_first: bool,
}

/// A window as listed, with what app-name resolution needs besides [`WindowInfo`].
#[derive(Clone, Debug)]
pub struct Win {
    pub info: WindowInfo,
    /// `WM_CLASS`: instance and class names, lower case.
    pub class: Vec<String>,
}

pub struct X {
    pub conn: RustConnection,
    pub root: u32,
    atoms: Atoms,
    own_pid: u32,
    resource_mask: u32,
    has_res: bool,
    has_saver: bool,
    has_randr: bool,
    has_shape: bool,
    format: PixelFormat,
    pub min_keycode: u8,
    pub max_keycode: u8,
}

impl X {
    pub fn connect() -> Result<X, String> {
        let (conn, screen) = RustConnection::connect(None).map_err(|e| format!("cannot connect to the X display `{}`: {e}", display_name()))?;
        let setup = conn.setup();
        let s = setup.roots.get(screen).ok_or("the X server reported no screen")?;
        let root = s.root;
        let visual = s.allowed_depths.iter().flat_map(|d| d.visuals.iter()).find(|v| v.visual_id == s.root_visual);
        let pixmap = setup.pixmap_formats.iter().find(|f| f.depth == s.root_depth);
        let (Some(visual), Some(pixmap)) = (visual, pixmap) else {
            return Err("the X server's root window has an unknown pixel format".to_owned());
        };
        let format = PixelFormat {
            bpp: pixmap.bits_per_pixel,
            pad: pixmap.scanline_pad,
            red: visual.red_mask,
            green: visual.green_mask,
            blue: visual.blue_mask,
            msb_first: setup.image_byte_order == ImageOrder::MSB_FIRST,
        };
        let (resource_mask, min_keycode, max_keycode) = (setup.resource_id_mask, setup.min_keycode, setup.max_keycode);
        let present = |name: &'static str| conn.extension_information(name).ok().flatten().is_some();
        if !present(xtest::X11_EXTENSION_NAME) {
            return Err("the X server has no XTEST extension, so codado cannot send it input".to_owned());
        }
        let has_res = present(res::X11_EXTENSION_NAME)
            && conn.res_query_version(1, 2).ok().and_then(|c| c.reply().ok()).is_some_and(|v| (v.server_major, v.server_minor) >= (1, 2));
        let has_randr = present(x11rb::protocol::randr::X11_EXTENSION_NAME)
            && conn.randr_query_version(1, 5).ok().and_then(|c| c.reply().ok()).is_some_and(|v| (v.major_version, v.minor_version) >= (1, 5));
        let has_saver = present(screensaver::X11_EXTENSION_NAME);
        let has_shape = present(shape::X11_EXTENSION_NAME);
        let atoms = Atoms::new(&conn).ctx("interning X11 atoms")?.reply().ctx("interning X11 atoms")?;
        Ok(X {
            conn,
            root,
            atoms,
            own_pid: std::process::id(),
            resource_mask,
            has_res,
            has_saver,
            has_randr,
            has_shape,
            format,
            min_keycode,
            max_keycode,
        })
    }

    /// Whether the connection still works.
    pub fn alive(&self) -> bool {
        self.conn.get_input_focus().ok().and_then(|c| c.reply().ok()).is_some()
    }

    /// Waits until the server has handled every request sent so far, and returns the first error
    /// one of them caused (errors of requests nobody waited for arrive as events).
    pub fn sync(&self) -> Result<(), String> {
        self.conn.get_input_focus().ctx("talking to the X server")?.reply().ctx("talking to the X server")?;
        let mut first = None;
        while let Ok(Some(ev)) = self.conn.poll_for_event() {
            if let Event::Error(e) = ev {
                first.get_or_insert(e);
            }
        }
        match first {
            Some(e) => Err(format!("the X server refused a request ({:?})", e.error_kind)),
            None => Ok(()),
        }
    }

    /// Drops queued events (this connection asks for none; errors of earlier requests).
    pub fn drain(&self) {
        while let Ok(Some(_)) = self.conn.poll_for_event() {}
    }

    /// Whether this X server is XWayland (a Wayland session's X11 compatibility server).
    pub fn is_xwayland(&self) -> bool {
        if self.conn.query_extension(b"XWAYLAND").ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.present) {
            return true;
        }
        // Older XWayland servers lack the extension; their monitors are named XWAYLAND0, ...
        if !self.has_randr {
            return false;
        }
        let Some(monitors) = self.conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok()) else {
            return false;
        };
        monitors.monitors.iter().any(|m| {
            self.conn.get_atom_name(m.name).ok().and_then(|c| c.reply().ok()).is_some_and(|n| n.name.starts_with(b"XWAYLAND"))
        })
    }

    fn prop32(&self, w: u32, prop: u32, ty: impl Into<u32>) -> Option<Vec<u32>> {
        let r = self.conn.get_property(false, w, prop, ty.into(), 0, 4096).ok()?.reply().ok()?;
        Some(r.value32()?.collect())
    }

    /// The accessibility bus address the AT-SPI bus launcher put on the root window.
    pub fn atspi_bus(&self) -> Option<String> {
        let r = self.conn.get_property(false, self.root, self.atoms.AT_SPI_BUS, AtomEnum::STRING, 0, 1024).ok()?.reply().ok()?;
        let s = String::from_utf8_lossy(&r.value).trim_end_matches('\0').trim().to_owned();
        (!s.is_empty()).then_some(s)
    }

    /// The window manager, if one runs (EWMH: `_NET_SUPPORTING_WM_CHECK` names a window that
    /// names itself).
    fn wm_running(&self) -> bool {
        let Some(check) = self.prop32(self.root, self.atoms._NET_SUPPORTING_WM_CHECK, AtomEnum::WINDOW).and_then(|v| v.first().copied()) else {
            return false;
        };
        self.prop32(check, self.atoms._NET_SUPPORTING_WM_CHECK, AtomEnum::WINDOW).and_then(|v| v.first().copied()) == Some(check)
    }

    /// Monitor rectangles, primary first (RandR 1.5 monitors, else the whole root window).
    pub fn screens(&self) -> Vec<Rect> {
        if self.has_randr
            && let Some(r) = self.conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok())
        {
            let mut v: Vec<(Rect, bool)> = r
                .monitors
                .iter()
                .map(|m| (Rect::new(m.x.into(), m.y.into(), m.width.into(), m.height.into()), m.primary))
                .filter(|(r, _)| !r.is_empty())
                .collect();
            v.sort_by_key(|(_, primary)| !*primary);
            if !v.is_empty() {
                return v.into_iter().map(|(r, _)| r).collect();
            }
        }
        self.root_rect().into_iter().collect()
    }

    fn root_rect(&self) -> Option<Rect> {
        let g = self.conn.get_geometry(self.root).ok()?.reply().ok()?;
        Some(Rect::new(0, 0, g.width.into(), g.height.into()))
    }

    /// The process of each window's client, from the X-Resource extension (the server knows the
    /// process behind each local connection, also for sandboxed apps).
    fn res_pids(&self, windows: &[u32]) -> HashMap<u32, u32> {
        let mut out = HashMap::new();
        if !self.has_res || windows.is_empty() {
            return out;
        }
        let client = |w: u32| w & !self.resource_mask;
        let mut bases: Vec<u32> = windows.iter().map(|&w| client(w)).collect();
        bases.sort_unstable();
        bases.dedup();
        let specs: Vec<res::ClientIdSpec> = bases.iter().map(|&b| res::ClientIdSpec { client: b, mask: res::ClientIdMask::LOCAL_CLIENT_PID }).collect();
        let Some(reply) = self.conn.res_query_client_ids(&specs).ok().and_then(|c| c.reply().ok()) else {
            return out;
        };
        let by_client: HashMap<u32, u32> = reply
            .ids
            .iter()
            .filter(|id| u32::from(id.spec.mask) & u32::from(res::ClientIdMask::LOCAL_CLIENT_PID) != 0)
            .filter_map(|id| Some((client(id.spec.client), *id.value.first()?)))
            .collect();
        for &w in windows {
            if let Some(&pid) = by_client.get(&client(w)) {
                out.insert(w, pid);
            }
        }
        out
    }

    /// The top-level windows in stacking order, top first: the window manager's clients (their
    /// frames' positions) and unmanaged windows (menus, tooltips, or everything when no window
    /// manager runs). Not this process's own, nor `skip`.
    pub fn list(&self, names: &mut ProcessNames, skip: &HashSet<u32>) -> Result<Vec<Win>, String> {
        let a = &self.atoms;
        let tree = self.conn.query_tree(self.root).ctx("listing windows")?.reply().ctx("listing windows")?;
        let mut managed = self.prop32(self.root, a._NET_CLIENT_LIST_STACKING, AtomEnum::WINDOW).unwrap_or_default();
        if managed.is_empty() {
            managed = self.prop32(self.root, a._NET_CLIENT_LIST, AtomEnum::WINDOW).unwrap_or_default();
        }
        // Each client's child of the root (its frame), walking up a level at a time.
        let tops: HashSet<u32> = tree.children.iter().copied().collect();
        let mut client_of: HashMap<u32, u32> = HashMap::new();
        let mut pending: Vec<(u32, u32)> = managed.iter().map(|&c| (c, c)).collect();
        for _ in 0..8 {
            let (done, rest): (Vec<_>, Vec<_>) = pending.into_iter().partition(|(_, cur)| tops.contains(cur));
            for (c, cur) in done {
                client_of.entry(cur).or_insert(c);
            }
            if rest.is_empty() {
                break;
            }
            let cookies: Vec<_> = rest.iter().map(|&(c, cur)| (c, self.conn.query_tree(cur))).collect();
            pending = cookies
                .into_iter()
                .filter_map(|(c, ck)| {
                    let r = ck.ok()?.reply().ok()?;
                    (r.parent != x11rb::NONE).then_some((c, r.parent))
                })
                .collect();
        }

        struct Cand {
            id: u32,
            top: u32,
            viewable: bool,
            managed: bool,
        }
        let attr_cookies: Vec<_> = tree.children.iter().rev().filter(|w| !skip.contains(w)).map(|&w| (w, self.conn.get_window_attributes(w))).collect();
        let mut cands: Vec<Cand> = Vec::new();
        for (w, ck) in attr_cookies {
            let Some(at) = ck.ok().and_then(|c| c.reply().ok()) else { continue };
            if at.class != WindowClass::INPUT_OUTPUT {
                continue;
            }
            let viewable = at.map_state == MapState::VIEWABLE;
            match client_of.get(&w) {
                Some(&client) if !skip.contains(&client) => cands.push(Cand { id: client, top: w, viewable, managed: true }),
                Some(_) => {}
                None if viewable => cands.push(Cand { id: w, top: w, viewable, managed: false }),
                None => {}
            }
        }

        // Everything about every candidate, pipelined.
        let get = |w: u32, prop: u32, ty: u32, len: u32| self.conn.get_property(false, w, prop, ty, 0, len).ok();
        let any = u32::from(AtomEnum::ANY);
        type PropCookie<'c> = Option<x11rb::cookie::Cookie<'c, RustConnection, xproto::GetPropertyReply>>;
        struct Cookies<'c> {
            geometry: Option<x11rb::cookie::Cookie<'c, RustConnection, xproto::GetGeometryReply>>,
            net_name: PropCookie<'c>,
            name: PropCookie<'c>,
            pid: PropCookie<'c>,
            class: PropCookie<'c>,
            net_state: PropCookie<'c>,
            wm_state: PropCookie<'c>,
            gtk: PropCookie<'c>,
            client_geometry: Option<x11rb::cookie::Cookie<'c, RustConnection, xproto::GetGeometryReply>>,
            client_origin: Option<x11rb::cookie::Cookie<'c, RustConnection, xproto::TranslateCoordinatesReply>>,
            client_attrs: Option<x11rb::cookie::Cookie<'c, RustConnection, xproto::GetWindowAttributesReply>>,
            input_shape: Option<x11rb::cookie::Cookie<'c, RustConnection, shape::GetRectanglesReply>>,
        }
        let cookies: Vec<Cookies> = cands
            .iter()
            .map(|c| Cookies {
                geometry: self.conn.get_geometry(c.top).ok(),
                net_name: get(c.id, a._NET_WM_NAME, a.UTF8_STRING, 256),
                name: get(c.id, AtomEnum::WM_NAME.into(), any, 256),
                pid: get(c.id, a._NET_WM_PID, AtomEnum::CARDINAL.into(), 1),
                class: get(c.id, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into(), 64),
                net_state: if c.managed { get(c.id, a._NET_WM_STATE, AtomEnum::ATOM.into(), 32) } else { None },
                wm_state: if c.managed { get(c.id, a.WM_STATE, a.WM_STATE, 2) } else { None },
                gtk: get(c.id, a._GTK_FRAME_EXTENTS, AtomEnum::CARDINAL.into(), 4),
                client_geometry: if c.managed && c.id != c.top { self.conn.get_geometry(c.id).ok() } else { None },
                client_origin: if c.managed && c.id != c.top { self.conn.translate_coordinates(c.id, self.root, 0, 0).ok() } else { None },
                client_attrs: if c.managed && c.id != c.top { self.conn.get_window_attributes(c.id).ok() } else { None },
                input_shape: if !c.managed && self.has_shape { self.conn.shape_get_rectangles(c.id, shape::SK::INPUT).ok() } else { None },
            })
            .collect();
        let pids = self.res_pids(&cands.iter().map(|c| c.id).collect::<Vec<_>>());
        let desk = self.root_rect().unwrap_or_default();

        fn reply(ck: PropCookie<'_>) -> Option<xproto::GetPropertyReply> {
            ck.and_then(|c| c.reply().ok())
        }
        let mut out = Vec::new();
        for (c, k) in cands.iter().zip(cookies) {
            let Some(g) = k.geometry.and_then(|c| c.reply().ok()) else { continue };
            let bw = i32::from(g.border_width);
            let mut rect = Rect::new(g.x.into(), g.y.into(), i32::from(g.width) + 2 * bw, i32::from(g.height) + 2 * bw);
            // Client-side decorations draw their shadow inside the window: the visible part is
            // smaller (`_GTK_FRAME_EXTENTS`: left, right, top, bottom).
            if let Some(ext) = reply(k.gtk).and_then(|r| r.value32().map(|v| v.collect::<Vec<u32>>())).filter(|v| v.len() == 4) {
                let inner = match (k.client_geometry.and_then(|c| c.reply().ok()), k.client_origin.and_then(|c| c.reply().ok())) {
                    (Some(cg), Some(o)) => Rect::new(o.dst_x.into(), o.dst_y.into(), cg.width.into(), cg.height.into()),
                    _ => rect,
                };
                let [l, r, t, b] = [ext[0], ext[1], ext[2], ext[3]].map(|v| v.min(4096) as i32);
                rect = Rect::new(inner.x + l, inner.y + t, inner.w - l - r, inner.h - t - b);
            } else {
                drop((k.client_geometry, k.client_origin));
            }
            let hidden = reply(k.net_state).and_then(|r| r.value32().map(|mut v| v.any(|s| s == a._NET_WM_STATE_HIDDEN))).unwrap_or(false);
            let iconic = reply(k.wm_state).and_then(|r| r.value32().and_then(|mut v| v.next())) == Some(3);
            // The window manager's word, once the window itself is off the screen: its frame may
            // stay up a moment longer (openbox shrinks it to the title bar, animating).
            let client_viewable = k.client_attrs.and_then(|c| c.reply().ok()).map_or(c.viewable, |a| a.map_state == MapState::VIEWABLE);
            let minimized = c.managed && (hidden || iconic) && !(c.viewable && client_viewable);
            if !c.viewable && !minimized {
                // On another virtual desktop, or withdrawn.
                continue;
            }
            if !minimized && (rect.w <= 2 || rect.h <= 2 || rect.intersect(&desk).is_empty()) {
                continue;
            }
            let title = reply(k.net_name)
                .filter(|r| !r.value.is_empty())
                .map(|r| String::from_utf8_lossy(&r.value).into_owned())
                .or_else(|| {
                    reply(k.name).map(|r| {
                        if r.type_ == u32::from(AtomEnum::STRING) {
                            r.value.iter().map(|&b| char::from(b)).collect()
                        } else {
                            String::from_utf8_lossy(&r.value).into_owned()
                        }
                    })
                })
                .unwrap_or_default();
            let net_pid = reply(k.pid).and_then(|r| r.value32().and_then(|mut v| v.next()));
            let pid = pids.get(&c.id).copied().or(net_pid).unwrap_or(0);
            if pid == self.own_pid {
                continue;
            }
            let class: Vec<String> = reply(k.class)
                .map(|r| r.value.split(|&b| b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).to_lowercase()).collect())
                .unwrap_or_default();
            let mut app = names.get(pid);
            if app.is_empty() {
                // A remote client's window: known by its class, if anything.
                app = class.first().map(|c| app_key(c)).unwrap_or_default();
            }
            // Click-through layers (a compositor's overlay window) hide nothing.
            let transparent = k.input_shape.and_then(|c| c.reply().ok()).is_some_and(|s| s.rectangles.is_empty());
            out.push(Win {
                info: WindowInfo { id: u64::from(c.id), pid, app, title, rect, minimized, transparent },
                class,
            });
        }
        Ok(out)
    }

    /// The child of the root window that holds `w` (`None` if `w` is gone).
    fn top_of(&self, w: u32) -> Option<u32> {
        let mut cur = w;
        for _ in 0..16 {
            let r = self.conn.query_tree(cur).ok()?.reply().ok()?;
            if r.parent == self.root || r.parent == x11rb::NONE {
                return Some(cur);
            }
            cur = r.parent;
        }
        None
    }

    /// The window with keyboard focus: the window manager's active window, else the client
    /// around the focused window (the one with `WM_STATE`), else the window under the pointer
    /// when focus follows it.
    pub fn foreground(&self, names: &mut ProcessNames, skip: &HashSet<u32>) -> Option<u64> {
        if self.wm_running()
            && let Some(active) = self.prop32(self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW).and_then(|v| v.first().copied())
            && active != x11rb::NONE
        {
            return Some(u64::from(active));
        }
        let focus = self.conn.get_input_focus().ok()?.reply().ok()?.focus;
        // None (0) or PointerRoot (1): keys go to the window under the pointer.
        if focus <= 1 || focus == self.root {
            let p = self.cursor();
            return self.window_at(p, names, skip);
        }
        let mut cur = focus;
        for _ in 0..16 {
            let has_state = self.conn.get_property(false, cur, self.atoms.WM_STATE, self.atoms.WM_STATE, 0, 1).ok()?.reply().ok().is_some_and(|r| r.format != 0);
            if has_state {
                return Some(u64::from(cur));
            }
            let r = self.conn.query_tree(cur).ok()?.reply().ok()?;
            if r.parent == self.root || r.parent == x11rb::NONE {
                return Some(u64::from(cur));
            }
            cur = r.parent;
        }
        None
    }

    /// The top-level window under a point (click-through layers aside).
    pub fn window_at(&self, p: Point, names: &mut ProcessNames, skip: &HashSet<u32>) -> Option<u64> {
        let windows = self.list(names, skip).ok()?;
        windows.iter().find(|w| !w.info.minimized && !w.info.transparent && w.info.rect.contains(p)).map(|w| w.info.id)
    }

    /// Brings a window to the front: through the window manager (`_NET_ACTIVE_WINDOW`, which
    /// also restores a minimized window), else by raising and focusing it directly.
    pub fn activate(&self, id: u64, names: &mut ProcessNames, skip: &HashSet<u32>) -> Result<(), String> {
        let w = u32::try_from(id).map_err(|_| "no such window".to_owned())?;
        if self.wm_running() {
            let current = self.prop32(self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW).and_then(|v| v.first().copied()).unwrap_or(0);
            // Source 2: a pager acting for the user, which window managers do not refuse.
            let ev = ClientMessageEvent::new(32, w, self.atoms._NET_ACTIVE_WINDOW, [2, x11rb::CURRENT_TIME, current, 0, 0]);
            self.conn
                .send_event(false, self.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev)
                .ctx("activating the window")?;
            let _ = self.sync();
            let until = Instant::now() + Duration::from_millis(400);
            while Instant::now() < until {
                if self.foreground(names, skip) == Some(id) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        let viewable = self.conn.get_window_attributes(w).ok().and_then(|c| c.reply().ok()).map(|a| a.map_state == MapState::VIEWABLE);
        if viewable == Some(false) {
            self.conn.map_window(w).ctx("showing the window")?;
        }
        if let Some(top) = self.top_of(w) {
            self.conn.configure_window(top, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).ctx("raising the window")?;
        }
        let _ = self.sync();
        self.conn.set_input_focus(InputFocus::PARENT, w, x11rb::CURRENT_TIME).ctx("focusing the window")?;
        // A window that cannot take focus yet (still mapping) refuses it: that is not an error
        // here; the caller checks the foreground.
        let _ = self.sync();
        Ok(())
    }

    pub fn cursor(&self) -> Point {
        match self.conn.query_pointer(self.root).ok().and_then(|c| c.reply().ok()) {
            Some(r) => Point::new(r.root_x.into(), r.root_y.into()),
            None => Point::default(),
        }
    }

    /// Whether Caps Lock is on.
    fn caps_lock(&self) -> bool {
        self.conn.query_pointer(self.root).ok().and_then(|c| c.reply().ok()).is_some_and(|r| u16::from(r.mask) & u16::from(xproto::KeyButMask::LOCK) != 0)
    }

    /// When the last input event (from anyone, codado's included) happened, on the [`now_ms`]
    /// clock: the server's idle time. 0 when the server cannot tell.
    pub fn last_input_ms(&self) -> u64 {
        if !self.has_saver {
            return 0;
        }
        match self.conn.screensaver_query_info(self.root).ok().and_then(|c| c.reply().ok()) {
            Some(info) => now_ms().saturating_sub(u64::from(info.ms_since_user_input)),
            None => 0,
        }
    }

    /// Copies a screen area from the root window (what is on the screen, composited).
    pub fn capture(&self, area: Rect) -> Result<Pixels, String> {
        if area.is_empty() {
            return Err("nothing to capture (empty area)".to_owned());
        }
        let desk = self.root_rect().ok_or("cannot read the screen size")?;
        let clip = area.intersect(&desk);
        let mut out = Pixels::solid(area, [0, 0, 0]);
        if clip.is_empty() {
            return Ok(out);
        }
        let reply = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, self.root, clip.x as i16, clip.y as i16, clip.w as u16, clip.h as u16, !0)
            .ctx("reading the screen")?
            .reply()
            .ctx("reading the screen")?;
        let bgra = convert(&reply.data, clip.w as usize, clip.h as usize, self.format)?;
        let (w, ow) = (clip.w as usize, area.w as usize);
        let (dx, dy) = ((clip.x - area.x) as usize, (clip.y - area.y) as usize);
        for row in 0..clip.h as usize {
            let src = &bgra[row * w * 4..(row + 1) * w * 4];
            let start = ((dy + row) * ow + dx) * 4;
            out.bgra[start..start + w * 4].copy_from_slice(src);
        }
        Ok(out)
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        self.conn.xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, self.root, x, y, 0).ctx("sending input (XTEST)")?;
        Ok(())
    }

    /// Moves the pointer (an absolute XTEST motion), then corrects any clamping.
    pub fn mouse_move(&self, p: Point) -> Result<(), String> {
        let (x, y) = (p.x.clamp(i16::MIN.into(), i16::MAX.into()) as i16, p.y.clamp(i16::MIN.into(), i16::MAX.into()) as i16);
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, x, y)?;
        self.sync()?;
        if self.cursor() != p {
            self.conn.warp_pointer(x11rb::NONE, self.root, 0, 0, 0, 0, x, y).ctx("moving the pointer")?;
            self.sync()?;
        }
        Ok(())
    }

    pub fn mouse_button(&self, b: Button, down: bool) -> Result<(), String> {
        let detail = match b {
            Button::Left => 1,
            Button::Middle => 2,
            Button::Right => 3,
        };
        self.fake(if down { xproto::BUTTON_PRESS_EVENT } else { xproto::BUTTON_RELEASE_EVENT }, detail, 0, 0)?;
        self.sync()
    }

    /// Wheel notches (buttons 4-7): positive `dy` scrolls down, positive `dx` right.
    pub fn wheel(&self, dy: i32, dx: i32) -> Result<(), String> {
        let v = if dy > 0 { 5 } else { 4 };
        let h = if dx > 0 { 7 } else { 6 };
        let notches = std::iter::repeat_n(v, dy.unsigned_abs() as usize).chain(std::iter::repeat_n(h, dx.unsigned_abs() as usize));
        for button in notches {
            self.fake(xproto::BUTTON_PRESS_EVENT, button, 0, 0)?;
            self.fake(xproto::BUTTON_RELEASE_EVENT, button, 0, 0)?;
            self.sync()?;
            std::thread::sleep(Duration::from_millis(8));
        }
        Ok(())
    }

    fn key_event(&self, keycode: u8, down: bool) -> Result<(), String> {
        self.fake(if down { xproto::KEY_PRESS_EVENT } else { xproto::KEY_RELEASE_EVENT }, keycode, 0, 0)
    }

    pub fn key(&self, map: &Keymap, k: Key, down: bool) -> Result<(), String> {
        let keysym = keysym_of(k);
        let Some((code, _)) = map.find(keysym) else {
            return Err(format!("no key for `{}` on this keyboard layout; use the type action for characters", k.label()));
        };
        self.key_event(code, down)?;
        self.sync()
    }

    /// Types text: each character through a key that produces it (with Shift when needed), or
    /// through a spare key mapped to it for the moment (characters the layout lacks). Line breaks
    /// press Enter, tabs press Tab.
    pub fn text(&self, map: &mut Keymap, s: &str) -> Result<(), String> {
        let shift = map.find(ks::SHIFT_L).map(|(c, _)| c);
        let caps = self.caps_lock();
        let chars: Vec<char> = s.chars().filter(|&c| c != '\r' || !s.contains("\r\n")).collect();
        let mut spare = Spare::new(map);
        let mut sent = 0usize;
        let mut i = 0;
        while i < chars.len() {
            // The next run of characters whose missing ones the spare keys can hold at once.
            let mut missing: Vec<char> = Vec::new();
            let mut end = i;
            while end < chars.len() {
                let c = chars[end];
                if char_key(map, c).is_none() && !missing.contains(&c) {
                    if spare.capacity() == 0 {
                        return Err(format!("this keyboard layout has no key for `{c}` and no spare key to map it to"));
                    }
                    if missing.len() == spare.capacity() {
                        break;
                    }
                    missing.push(c);
                }
                end += 1;
            }
            let needed: Vec<char> = missing.iter().copied().filter(|&c| !spare.has(c)).collect();
            if !needed.is_empty() {
                spare.map(self, &needed, &missing)?;
            }
            for &c in &chars[i..end] {
                let (code, level1) = match char_key(map, c) {
                    Some(k) => k,
                    None => (spare.code(c).ok_or_else(|| format!("no key for `{c}`"))?, false),
                };
                let mut with_shift = level1;
                if caps && c.is_alphabetic() && c.to_lowercase().ne(c.to_uppercase()) && spare.code(c).is_none() {
                    with_shift = !with_shift;
                }
                let shift_code = if with_shift { Some(shift.ok_or("this keyboard has no Shift key")?) } else { None };
                if let Some(s) = shift_code {
                    self.key_event(s, true)?;
                }
                self.key_event(code, true)?;
                self.key_event(code, false)?;
                if let Some(s) = shift_code {
                    self.key_event(s, false)?;
                }
                sent += 1;
                // In bursts, so slow apps keep up.
                if sent.is_multiple_of(24) {
                    self.sync()?;
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
            i = end;
        }
        self.sync()?;
        spare.restore(self)
    }
}

/// How long apps get to read a keyboard mapping change (they fetch the new mapping when told).
const SPARE_SETTLE_MS: u64 = 60;

/// Keys with no symbol, borrowed for characters the layout lacks.
struct Spare {
    free: Vec<u8>,
    /// (character, key) currently mapped.
    held: Vec<(char, u8)>,
    per: u8,
}

impl Spare {
    fn new(map: &Keymap) -> Self {
        Spare { free: map.free_keys(), held: Vec::new(), per: map.per as u8 }
    }

    fn capacity(&self) -> usize {
        self.free.len() + self.held.len()
    }

    fn has(&self, c: char) -> bool {
        self.held.iter().any(|(h, _)| *h == c)
    }

    fn code(&self, c: char) -> Option<u8> {
        self.held.iter().find(|(h, _)| *h == c).map(|(_, k)| *k)
    }

    /// Maps spare keys to these characters, taking keys back from the oldest characters not in
    /// `keep` when none is free (`keep` fits in [`Spare::capacity`]), then waits for apps to read
    /// the new mapping.
    fn map(&mut self, x: &X, chars: &[char], keep: &[char]) -> Result<(), String> {
        let mut settled = false;
        for &c in chars {
            let code = match self.free.pop() {
                Some(k) => k,
                None => {
                    let i = self.held.iter().position(|(h, _)| !keep.contains(h)).ok_or("no spare key left")?;
                    if !settled {
                        // The key typed something a moment ago: let apps read that first.
                        x.sync()?;
                        std::thread::sleep(Duration::from_millis(SPARE_SETTLE_MS));
                        settled = true;
                    }
                    self.held.remove(i).1
                }
            };
            let sym = keysym_of_char(c);
            let mut syms = vec![0u32; usize::from(self.per.max(2))];
            syms[0] = sym;
            syms[1] = sym;
            x.conn.change_keyboard_mapping(1, code, self.per.max(2), &syms).ctx("mapping a key")?;
            self.held.push((c, code));
        }
        x.sync()?;
        std::thread::sleep(Duration::from_millis(SPARE_SETTLE_MS));
        Ok(())
    }

    /// Gives the borrowed keys their (empty) symbols back.
    fn restore(&mut self, x: &X) -> Result<(), String> {
        if self.held.is_empty() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(SPARE_SETTLE_MS));
        let syms = vec![0u32; usize::from(self.per.max(2))];
        for (_, code) in self.held.drain(..) {
            x.conn.change_keyboard_mapping(1, code, self.per.max(2), &syms).ctx("restoring the keyboard mapping")?;
        }
        x.sync()
    }
}

/// The keyboard mapping (core protocol: keysyms per keycode, levels 0 and 1 = without and with
/// Shift).
pub struct Keymap {
    min: u8,
    per: usize,
    syms: Vec<u32>,
}

impl Keymap {
    pub fn fetch(x: &X) -> Result<Keymap, String> {
        let count = x.max_keycode - x.min_keycode + 1;
        let r = x.conn.get_keyboard_mapping(x.min_keycode, count).ctx("reading the keyboard mapping")?.reply().ctx("reading the keyboard mapping")?;
        Ok(Keymap { min: x.min_keycode, per: usize::from(r.keysyms_per_keycode).max(1), syms: r.keysyms })
    }

    fn codes(&self) -> impl Iterator<Item = (u8, &[u32])> {
        self.syms.chunks(self.per).enumerate().map(|(i, s)| (self.min.wrapping_add(i as u8), s))
    }

    /// The key that produces a keysym, and whether it takes Shift (level 0 preferred).
    pub fn find(&self, keysym: u32) -> Option<(u8, bool)> {
        for level in 0..self.per.min(2) {
            if let Some((code, _)) = self.codes().find(|(_, s)| s[level] == keysym) {
                return Some((code, level == 1));
            }
        }
        None
    }

    fn free_keys(&self) -> Vec<u8> {
        // Highest first, away from the keys a layout uses.
        let mut v: Vec<u8> = self.codes().filter(|(_, s)| s.iter().all(|&k| k == 0)).map(|(c, _)| c).collect();
        v.reverse();
        v.truncate(16);
        v.reverse();
        v
    }
}

/// The key that types a character in this layout, and whether it takes Shift.
fn char_key(map: &Keymap, c: char) -> Option<(u8, bool)> {
    match c {
        '\n' | '\r' => return map.find(ks::RETURN),
        '\t' => return map.find(ks::TAB),
        _ => {}
    }
    for level in 0..map.per.min(2) {
        if let Some((code, _)) = map.codes().find(|(_, s)| keysym_char(s[level]) == Some(c)) {
            return Some((code, level == 1));
        }
    }
    // A letter whose key lists only the lower case: Shift gives the upper case.
    if c.is_uppercase() {
        let lower: Vec<char> = c.to_lowercase().collect();
        if let [l] = lower.as_slice()
            && let Some((code, _)) = map.codes().find(|(_, s)| keysym_char(s[0]) == Some(*l) && s.get(1).is_none_or(|&k| k == 0))
        {
            return Some((code, true));
        }
    }
    None
}

/// The character a keysym types, if it is one.
fn keysym_char(ks: u32) -> Option<char> {
    match ks {
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(ks),
        0x0100_0100..=0x0110_ffff => char::from_u32(ks - 0x0100_0000),
        0x20ac => Some('\u{20ac}'),
        _ => None,
    }
}

/// The keysym for a character (Latin-1 keysyms are the code points; the rest are Unicode
/// keysyms).
fn keysym_of_char(c: char) -> u32 {
    let u = c as u32;
    if (0x20..=0x7e).contains(&u) || (0xa0..=0xff).contains(&u) { u } else { 0x0100_0000 + u }
}

mod ks {
    pub const RETURN: u32 = 0xff0d;
    pub const TAB: u32 = 0xff09;
    pub const SHIFT_L: u32 = 0xffe1;
}

/// The keysym of a key.
fn keysym_of(k: Key) -> u32 {
    match k {
        Key::Named(n) => match n {
            Named::Ctrl => 0xffe3,
            Named::Shift => ks::SHIFT_L,
            Named::Alt => 0xffe9,
            Named::Win => 0xffeb,
            Named::Enter => ks::RETURN,
            Named::Tab => ks::TAB,
            Named::Escape => 0xff1b,
            Named::Backspace => 0xff08,
            Named::Delete => 0xffff,
            Named::Insert => 0xff63,
            Named::Home => 0xff50,
            Named::End => 0xff57,
            Named::PageUp => 0xff55,
            Named::PageDown => 0xff56,
            Named::Up => 0xff52,
            Named::Down => 0xff54,
            Named::Left => 0xff51,
            Named::Right => 0xff53,
            Named::Space => 0x20,
            Named::F(n) => 0xffbe + u32::from(n.max(1)) - 1,
            Named::CapsLock => 0xffe5,
            Named::NumLock => 0xff7f,
            Named::ScrollLock => 0xff14,
            Named::PrintScreen => 0xff61,
            Named::Pause => 0xff13,
            Named::Menu => 0xff67,
        },
        Key::Char(c) => keysym_of_char(c),
    }
}

/// Converts a Z-format image of the root window's depth to BGRA.
fn convert(data: &[u8], w: usize, h: usize, f: PixelFormat) -> Result<Vec<u8>, String> {
    let bpp = usize::from(f.bpp);
    let pad = usize::from(f.pad.max(8));
    let stride = (w * bpp).div_ceil(pad) * pad / 8;
    if data.len() < stride * h {
        return Err(format!("the screen image is shorter than expected ({} < {} bytes)", data.len(), stride * h));
    }
    let mut out = vec![255u8; w * h * 4];
    // The usual layout: 32 bits per pixel, blue in the low byte, least significant byte first.
    if bpp == 32 && !f.msb_first && (f.red, f.green, f.blue) == (0xff_0000, 0xff00, 0xff) {
        for y in 0..h {
            let src = &data[y * stride..y * stride + w * 4];
            let dst = &mut out[y * w * 4..(y + 1) * w * 4];
            for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                d[..3].copy_from_slice(&s[..3]);
            }
        }
        return Ok(out);
    }
    if !matches!(bpp, 16 | 24 | 32) {
        return Err(format!("unsupported screen pixel format ({bpp} bits per pixel)"));
    }
    let channel = |px: u32, mask: u32| -> u8 {
        if mask == 0 {
            return 0;
        }
        let shift = mask.trailing_zeros();
        let bits = (mask >> shift).count_ones();
        let v = (px & mask) >> shift;
        if bits >= 8 { (v >> (bits - 8)) as u8 } else { (v * 255 / ((1 << bits) - 1)) as u8 }
    };
    let bytes = bpp / 8;
    for y in 0..h {
        for x in 0..w {
            let s = &data[y * stride + x * bytes..y * stride + (x + 1) * bytes];
            let px = if f.msb_first { s.iter().fold(0u32, |a, &b| (a << 8) | u32::from(b)) } else { s.iter().rev().fold(0u32, |a, &b| (a << 8) | u32::from(b)) };
            let d = &mut out[(y * w + x) * 4..(y * w + x) * 4 + 4];
            d[0] = channel(px, f.blue);
            d[1] = channel(px, f.green);
            d[2] = channel(px, f.red);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keysyms_and_characters() {
        assert_eq!(keysym_of_char('a'), 0x61);
        assert_eq!(keysym_of_char('é'), 0xe9);
        assert_eq!(keysym_of_char('€'), 0x0100_20ac);
        assert_eq!(keysym_char(0x0100_20ac), Some('€'));
        assert_eq!(keysym_char(0x20ac), Some('€'));
        assert_eq!(keysym_char(0xff0d), None);
        assert_eq!(keysym_of(Key::Named(Named::F(1))), 0xffbe);
        assert_eq!(keysym_of(Key::Named(Named::F(12))), 0xffc9);
    }

    #[test]
    fn finds_keys_by_level() {
        // Keycodes 10..: [a A], [1 !], [Shift_L], [] (spare), [e NoSymbol].
        let map = Keymap { min: 10, per: 2, syms: vec![0x61, 0x41, 0x31, 0x21, ks::SHIFT_L, 0, 0, 0, 0x65, 0] };
        assert_eq!(char_key(&map, 'a'), Some((10, false)));
        assert_eq!(char_key(&map, 'A'), Some((10, true)));
        assert_eq!(char_key(&map, '!'), Some((11, true)));
        assert_eq!(char_key(&map, 'E'), Some((14, true)), "Shift gives the upper case of a lower-case-only key");
        assert_eq!(char_key(&map, 'é'), None);
        assert_eq!(map.find(ks::SHIFT_L), Some((12, false)));
        assert_eq!(map.free_keys(), vec![13]);
    }

    #[test]
    fn converts_pixel_formats() {
        let usual = PixelFormat { bpp: 32, pad: 32, red: 0xff_0000, green: 0xff00, blue: 0xff, msb_first: false };
        assert_eq!(convert(&[1, 2, 3, 0], 1, 1, usual).unwrap(), vec![1, 2, 3, 255]);
        let msb = PixelFormat { msb_first: true, ..usual };
        assert_eq!(convert(&[0, 3, 2, 1], 1, 1, msb).unwrap(), vec![1, 2, 3, 255]);
        // 16-bit 565, rows padded to 32 bits: white and pure red.
        let rgb565 = PixelFormat { bpp: 16, pad: 32, red: 0xf800, green: 0x07e0, blue: 0x001f, msb_first: false };
        assert_eq!(convert(&[0xff, 0xff, 0x00, 0xf8], 2, 1, rgb565).unwrap(), vec![255, 255, 255, 255, 0, 0, 255, 255]);
        assert!(convert(&[0; 3], 1, 1, usual).is_err());
    }
}
