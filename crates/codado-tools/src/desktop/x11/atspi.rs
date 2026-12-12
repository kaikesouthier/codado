//! Accessibility elements on Linux through AT-SPI 2: the accessibility bus (a D-Bus bus of its
//! own) on which GTK, LibreOffice, Firefox, and Qt and Chromium apps when accessibility is on,
//! publish their controls.
//!
//! A window's controls are found from its process: the registry lists the apps on the bus, the
//! bus tells each app's process id, the window is the app's top-level frame with its title and
//! place, and its visible subtree is walked. Elements are kept by handle (bus name, object path)
//! until released. Password fields have a role of their own (`password text`), which is what keeps
//! codado from typing into them.

use super::super::backend::ElementInfo;
use super::super::geom::Rect;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use zbus::Connection;
use zbus::wire::{DynamicType, OwnedObjectPath, OwnedVariant, Type, Variant};

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const ACTION: &str = "org.a11y.atspi.Action";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
const VALUE: &str = "org.a11y.atspi.Value";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// How long one call may take: a hung app must not hang the tool.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);
/// After the bus could not be reached, how long until the next try.
const RETRY: Duration = Duration::from_secs(5);
/// How long listing one window's elements may take.
const WALK_BUDGET: Duration = Duration::from_secs(4);
/// How long looking for the focused element may take.
const FOCUS_BUDGET: Duration = Duration::from_millis(1500);
/// Children read of one element (tables manage thousands).
const MAX_CHILDREN: usize = 400;
/// How much of a field's text is read.
const TEXT_CHARS: i32 = 512;

/// `AtspiStateType` bits.
mod state {
    pub const ACTIVE: u32 = 1;
    pub const CHECKED: u32 = 4;
    pub const DEFUNCT: u32 = 6;
    pub const EDITABLE: u32 = 7;
    pub const ENABLED: u32 = 8;
    pub const EXPANDABLE: u32 = 9;
    pub const EXPANDED: u32 = 10;
    pub const FOCUSABLE: u32 = 11;
    pub const FOCUSED: u32 = 12;
    pub const PRESSED: u32 = 20;
    pub const SELECTABLE: u32 = 22;
    pub const SELECTED: u32 = 23;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
    pub const MANAGES_DESCENDANTS: u32 = 31;
    pub const CHECKABLE: u32 = 41;
    pub const READ_ONLY: u32 = 43;
}

/// `AtspiRole` values the listing tells apart.
mod role {
    pub const ALERT: u32 = 2;
    pub const CALENDAR: u32 = 5;
    pub const CHECK_BOX: u32 = 7;
    pub const CHECK_MENU_ITEM: u32 = 8;
    pub const COLUMN_HEADER: u32 = 10;
    pub const COMBO_BOX: u32 = 11;
    pub const DATE_EDITOR: u32 = 12;
    pub const DESKTOP_ICON: u32 = 13;
    pub const DIAL: u32 = 15;
    pub const DIALOG: u32 = 16;
    pub const FILE_CHOOSER: u32 = 19;
    pub const FILLER: u32 = 20;
    pub const FRAME: u32 = 23;
    pub const ICON: u32 = 26;
    pub const IMAGE: u32 = 27;
    pub const LABEL: u32 = 29;
    pub const LIST: u32 = 31;
    pub const LIST_ITEM: u32 = 32;
    pub const MENU: u32 = 33;
    pub const MENU_BAR: u32 = 34;
    pub const MENU_ITEM: u32 = 35;
    pub const PAGE_TAB: u32 = 37;
    pub const PAGE_TAB_LIST: u32 = 38;
    pub const PANEL: u32 = 39;
    pub const PASSWORD_TEXT: u32 = 40;
    pub const POPUP_MENU: u32 = 41;
    pub const PROGRESS_BAR: u32 = 42;
    pub const PUSH_BUTTON: u32 = 43;
    pub const RADIO_BUTTON: u32 = 44;
    pub const RADIO_MENU_ITEM: u32 = 45;
    pub const ROW_HEADER: u32 = 47;
    pub const SCROLL_BAR: u32 = 48;
    pub const SCROLL_PANE: u32 = 49;
    pub const SEPARATOR: u32 = 50;
    pub const SLIDER: u32 = 51;
    pub const SPIN_BUTTON: u32 = 52;
    pub const SPLIT_PANE: u32 = 53;
    pub const STATUS_BAR: u32 = 54;
    pub const TABLE: u32 = 55;
    pub const TABLE_CELL: u32 = 56;
    pub const TABLE_COLUMN_HEADER: u32 = 57;
    pub const TABLE_ROW_HEADER: u32 = 58;
    pub const TEAROFF_MENU_ITEM: u32 = 59;
    pub const TERMINAL: u32 = 60;
    pub const TEXT: u32 = 61;
    pub const TOGGLE_BUTTON: u32 = 62;
    pub const TOOL_BAR: u32 = 63;
    pub const TOOL_TIP: u32 = 64;
    pub const TREE: u32 = 65;
    pub const TREE_TABLE: u32 = 66;
    pub const VIEWPORT: u32 = 68;
    pub const WINDOW: u32 = 69;
    pub const HEADER: u32 = 71;
    pub const PARAGRAPH: u32 = 73;
    pub const AUTOCOMPLETE: u32 = 76;
    pub const EDITBAR: u32 = 77;
    pub const ENTRY: u32 = 79;
    pub const CAPTION: u32 = 81;
    pub const DOCUMENT_FRAME: u32 = 82;
    pub const HEADING: u32 = 83;
    pub const SECTION: u32 = 85;
    pub const FORM: u32 = 87;
    pub const LINK: u32 = 88;
    pub const TREE_ITEM: u32 = 91;
    pub const DOCUMENT_SPREADSHEET: u32 = 92;
    pub const DOCUMENT_PRESENTATION: u32 = 93;
    pub const DOCUMENT_TEXT: u32 = 94;
    pub const DOCUMENT_WEB: u32 = 95;
    pub const DOCUMENT_EMAIL: u32 = 96;
    pub const LIST_BOX: u32 = 98;
    pub const GROUPING: u32 = 99;
    pub const LEVEL_BAR: u32 = 103;
    pub const TITLE_BAR: u32 = 104;
    pub const STATIC: u32 = 116;
    pub const PUSH_BUTTON_MENU: u32 = 129;
    pub const SWITCH: u32 = 130;
}

/// The role in the words the listing uses on every platform (those of UI Automation).
fn role_name(r: u32, editable: bool) -> &'static str {
    use role::*;
    match r {
        PUSH_BUTTON | TOGGLE_BUTTON | PUSH_BUTTON_MENU | SWITCH => "button",
        CHECK_BOX => "check box",
        RADIO_BUTTON => "radio button",
        COMBO_BOX => "combo box",
        PASSWORD_TEXT => "edit",
        TEXT | ENTRY | EDITBAR | AUTOCOMPLETE | DATE_EDITOR if editable => "edit",
        TEXT | ENTRY | LABEL | STATIC | CAPTION | HEADING | PARAGRAPH => "text",
        LINK => "hyperlink",
        MENU_ITEM | CHECK_MENU_ITEM | RADIO_MENU_ITEM | TEAROFF_MENU_ITEM => "menu item",
        MENU | POPUP_MENU => "menu",
        MENU_BAR => "menu bar",
        LIST_ITEM => "list item",
        LIST | LIST_BOX => "list",
        TREE_ITEM => "tree item",
        TREE | TREE_TABLE => "tree",
        TABLE => "table",
        TABLE_CELL => "data item",
        COLUMN_HEADER | ROW_HEADER | TABLE_COLUMN_HEADER | TABLE_ROW_HEADER => "header item",
        HEADER => "header",
        PAGE_TAB => "tab item",
        PAGE_TAB_LIST => "tab",
        SLIDER | DIAL => "slider",
        SPIN_BUTTON => "spinner",
        SCROLL_BAR => "scroll bar",
        PROGRESS_BAR | LEVEL_BAR => "progress bar",
        TOOL_BAR => "tool bar",
        STATUS_BAR => "status bar",
        TOOL_TIP => "tool tip",
        TITLE_BAR => "title bar",
        SEPARATOR => "separator",
        CALENDAR => "calendar",
        IMAGE | ICON | DESKTOP_ICON => "image",
        FRAME | WINDOW | DIALOG | ALERT | FILE_CHOOSER => "window",
        DOCUMENT_FRAME | DOCUMENT_TEXT | DOCUMENT_WEB | DOCUMENT_SPREADSHEET | DOCUMENT_PRESENTATION | DOCUMENT_EMAIL | TERMINAL => "document",
        GROUPING | SECTION | FORM => "group",
        PANEL | FILLER | SCROLL_PANE | VIEWPORT | SPLIT_PANE => "pane",
        _ => "custom",
    }
}

/// A role whose text is the field's value (read up to [`TEXT_CHARS`]).
fn text_field(r: u32) -> bool {
    matches!(r, role::TEXT | role::ENTRY | role::EDITBAR | role::AUTOCOMPLETE | role::DATE_EDITOR | role::SPIN_BUTTON | role::COMBO_BOX)
}

/// Whether an element is checked or not (GTK 3 says so by role only, without `checkable`).
fn checkable(r: u32, s: States) -> bool {
    s.has(state::CHECKABLE) || matches!(r, role::CHECK_BOX | role::TOGGLE_BUTTON | role::RADIO_BUTTON | role::CHECK_MENU_ITEM | role::RADIO_MENU_ITEM | role::SWITCH)
}

/// A role whose number can be set (`Value`); progress bars only show one.
fn settable_number(r: u32) -> bool {
    matches!(r, role::SLIDER | role::DIAL | role::SPIN_BUTTON | role::SCROLL_BAR)
}

#[derive(Clone, Copy, Default)]
struct States([u32; 2]);

impl States {
    fn from(words: &[u32]) -> Self {
        States([words.first().copied().unwrap_or(0), words.get(1).copied().unwrap_or(0)])
    }

    fn has(self, s: u32) -> bool {
        self.0.get((s / 32) as usize).is_some_and(|w| w & (1 << (s % 32)) != 0)
    }
}

/// One accessible object.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Node {
    bus: String,
    path: String,
}

/// An element kept by handle: the object, its app's process, and the scale its toolkit reports
/// coordinates in (2 for a GTK app run with `GDK_SCALE=2`).
#[derive(Clone)]
struct Kept {
    node: Node,
    pid: u32,
    scale: i32,
}

/// A window to find on the bus: its process, title and place on the screen.
pub struct Target {
    pub pid: u32,
    pub title: String,
    pub rect: Rect,
}

pub struct Atspi {
    /// zbus is asynchronous: its calls run on this runtime, on the desktop worker's thread.
    rt: Option<tokio::runtime::Runtime>,
    conn: Option<Connection>,
    /// When the bus last could not be reached, and why.
    failed: Option<(Instant, String)>,
    /// Process id of each app on the bus, by bus name.
    pids: HashMap<String, u32>,
    kept: HashMap<u64, Kept>,
    next: u64,
}

type Res<T> = Result<T, zbus::Error>;

/// The call failed because the object or its app is gone (rather than the bus).
fn vanished(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::MethodError(name, _, _) => {
            let n = name.as_str();
            n.ends_with(".UnknownObject") || n.ends_with(".ServiceUnknown") || n.ends_with(".UnknownMethod") || n.ends_with(".NoReply") || n.ends_with(".Failed")
        }
        zbus::Error::FDO(_) => true,
        _ => false,
    }
}

impl Default for Atspi {
    fn default() -> Self {
        Self::new()
    }
}

impl Atspi {
    pub fn new() -> Self {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok();
        Atspi { rt, conn: None, failed: None, pids: HashMap::new(), kept: HashMap::new(), next: 1 }
    }

    /// Whether the accessibility bus answers (connecting the first time, again after it went
    /// away, and at most every few seconds while it cannot be reached). `x_address` reads the
    /// address the bus launcher published on the X root window (`AT_SPI_BUS`).
    pub fn ready(&mut self, x_address: impl FnOnce() -> Option<String>) -> bool {
        let Some(rt) = &self.rt else { return false };
        if let Some(c) = &self.conn {
            let alive = rt.block_on(c.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetId", &())).is_ok();
            if alive {
                return true;
            }
            self.drop_connection();
        }
        if self.failed.as_ref().is_some_and(|(at, _)| at.elapsed() < RETRY) {
            return false;
        }
        let Some(rt) = &self.rt else { return false };
        match connect(rt, x_address) {
            Ok(c) => {
                self.conn = Some(c);
                self.failed = None;
                true
            }
            Err(e) => {
                self.failed = Some((Instant::now(), e));
                false
            }
        }
    }

    fn drop_connection(&mut self) {
        self.conn = None;
        self.pids.clear();
        self.kept.clear();
    }

    fn call<B, R>(&mut self, n: &Node, iface: &str, method: &str, body: &B) -> Res<R>
    where
        B: serde::Serialize + DynamicType,
        R: Type + serde::de::DeserializeOwned,
    {
        let (Some(rt), Some(c)) = (&self.rt, &self.conn) else { return Err(zbus::Error::Failure("no accessibility bus".to_owned())) };
        let r = rt.block_on(c.call_method(Some(n.bus.as_str()), n.path.as_str(), Some(iface), method, body)).and_then(|m| m.body().deserialize::<R>());
        if let Err(e) = &r
            && matches!(e, zbus::Error::InputOutput(_))
        {
            // The bus itself went away.
            self.drop_connection();
        }
        r
    }

    fn property(&mut self, n: &Node, iface: &str, name: &str) -> Res<OwnedVariant> {
        self.call(n, PROPERTIES, "Get", &(iface, name))
    }

    fn states(&mut self, n: &Node) -> Res<States> {
        let words: Vec<u32> = self.call(n, ACCESSIBLE, "GetState", &())?;
        Ok(States::from(&words))
    }

    fn role(&mut self, n: &Node) -> Res<u32> {
        self.call(n, ACCESSIBLE, "GetRole", &())
    }

    fn name(&mut self, n: &Node) -> Res<String> {
        let v = self.property(n, ACCESSIBLE, "Name")?;
        Ok(String::try_from(v).unwrap_or_default())
    }

    fn interfaces(&mut self, n: &Node) -> Res<Vec<String>> {
        self.call(n, ACCESSIBLE, "GetInterfaces", &())
    }

    fn children(&mut self, n: &Node) -> Res<Vec<Node>> {
        let list: Vec<(String, OwnedObjectPath)> = self.call(n, ACCESSIBLE, "GetChildren", &())?;
        Ok(list.into_iter().take(MAX_CHILDREN).map(|(bus, path)| Node { bus, path: path.as_str().to_owned() }).filter(|c| !c.bus.is_empty() && c.path != "/org/a11y/atspi/null").collect())
    }

    /// Where an object is on the screen, in its toolkit's coordinates.
    fn extents(&mut self, n: &Node) -> Res<Rect> {
        // 0: ATSPI_COORD_TYPE_SCREEN.
        let (x, y, w, h): (i32, i32, i32, i32) = self.call(n, COMPONENT, "GetExtents", &(0u32,))?;
        Ok(if w > 0 && h > 0 { Rect::new(x, y, w, h) } else { Rect::default() })
    }

    /// The process id of the app owning `bus`.
    fn pid_of(&mut self, bus: &str) -> Option<u32> {
        if let Some(p) = self.pids.get(bus) {
            return Some(*p);
        }
        let (rt, c) = (self.rt.as_ref()?, self.conn.as_ref()?);
        let pid: u32 = rt
            .block_on(c.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetConnectionUnixProcessID", &(bus,)))
            .and_then(|m| m.body().deserialize())
            .ok()?;
        self.pids.insert(bus.to_owned(), pid);
        Some(pid)
    }

    /// The apps on the bus that `pid` runs.
    fn apps_of(&mut self, pid: u32) -> Res<Vec<Node>> {
        let registry = Node { bus: REGISTRY.to_owned(), path: ROOT.to_owned() };
        let apps = self.children(&registry)?;
        Ok(apps.into_iter().filter(|a| self.pid_of(&a.bus) == Some(pid)).collect())
    }

    /// The top-level frame showing `t` (its app's frame with its title and place), and the scale
    /// its toolkit's coordinates are in.
    fn frame_of(&mut self, t: &Target) -> Option<(Node, i32)> {
        let mut showing: Vec<(Node, String, Rect, States)> = Vec::new();
        for app in self.apps_of(t.pid).ok()? {
            for top in self.children(&app).unwrap_or_default() {
                let Ok(s) = self.states(&top) else { continue };
                if !s.has(state::SHOWING) {
                    continue;
                }
                let name = self.name(&top).unwrap_or_default();
                let rect = self.extents(&top).unwrap_or_default();
                showing.push((top, name, rect, s));
            }
        }
        let scale_of = |r: &Rect| -> i32 {
            if r.w <= 0 || t.rect.w <= 0 {
                return 1;
            }
            let ratio = f64::from(t.rect.w) / f64::from(r.w);
            let s = ratio.round();
            if (2.0..=3.0).contains(&s) && (ratio - s).abs() < 0.15 { s as i32 } else { 1 }
        };
        let score = |(_, name, rect, s): &(Node, String, Rect, States)| -> i64 {
            let scale = scale_of(rect);
            let on_screen = Rect::new(rect.x * scale, rect.y * scale, rect.w * scale, rect.h * scale);
            let mut n = 0;
            if !t.title.is_empty() && *name == t.title {
                n += 8;
            } else if !name.is_empty() && t.title.contains(name.as_str()) {
                n += 2;
            }
            if !on_screen.intersect(&t.rect).is_empty() {
                n += 4;
            }
            if s.has(state::ACTIVE) {
                n += 1;
            }
            n
        };
        let best = showing.iter().max_by_key(|f| score(f))?;
        if score(best) < 4 && showing.len() > 1 {
            return None;
        }
        Some((best.0.clone(), scale_of(&best.2)))
    }

    /// Everything the listing says about one object.
    fn info(&mut self, n: &Node, pid: u32, scale: i32, s: States) -> Res<ElementInfo> {
        let r = self.role(n)?;
        let name = self.name(n).unwrap_or_default();
        let ifaces = self.interfaces(n).unwrap_or_default();
        let has = |i: &str| ifaces.iter().any(|x| x == i);
        let showing = s.has(state::SHOWING);
        let rect = if showing && has(COMPONENT) {
            let e = self.extents(n).unwrap_or_default();
            Rect::new(e.x * scale, e.y * scale, e.w * scale, e.h * scale)
        } else {
            Rect::default()
        };
        let password = r == role::PASSWORD_TEXT;
        let writable = s.has(state::EDITABLE) && !s.has(state::READ_ONLY);
        let editable_text = has(EDITABLE_TEXT) && writable;
        let value = if password {
            None
        } else if has(TEXT) && text_field(r) {
            self.call::<_, String>(n, TEXT, "GetText", &(0i32, TEXT_CHARS)).ok()
        } else if has(VALUE) {
            self.property(n, VALUE, "CurrentValue").ok().and_then(|v| f64::try_from(v).ok()).map(number)
        } else {
            None
        };
        let actions = if has(ACTION) { self.property(n, ACTION, "NActions").ok().and_then(|v| i32::try_from(v).ok()).unwrap_or(0) } else { 0 };
        let checkable = checkable(r, s);
        Ok(ElementInfo {
            handle: 0,
            role: role_name(r, writable || password).to_owned(),
            name,
            rect,
            pid,
            enabled: s.has(state::ENABLED) || s.has(state::SENSITIVE),
            focused: s.has(state::FOCUSED),
            password,
            value,
            toggled: checkable.then(|| s.has(state::CHECKED) || (r == role::TOGGLE_BUTTON && s.has(state::PRESSED))),
            expanded: s.has(state::EXPANDABLE).then(|| s.has(state::EXPANDED)),
            selected: s.has(state::SELECTABLE).then(|| s.has(state::SELECTED)),
            invokable: actions > 0,
            editable: editable_text || (has(VALUE) && settable_number(r) && !s.has(state::READ_ONLY)),
            focusable: s.has(state::FOCUSABLE),
        })
    }

    fn keep(&mut self, k: Kept) -> u64 {
        let h = self.next;
        self.next += 1;
        self.kept.insert(h, k);
        h
    }

    /// The visible elements of these windows, in reading order, at most `max`.
    pub fn elements(&mut self, targets: &[Target], max: usize) -> Result<Vec<ElementInfo>, String> {
        let deadline = Instant::now() + WALK_BUDGET;
        let mut out: Vec<ElementInfo> = Vec::new();
        let mut frames: Vec<Node> = Vec::new();
        for t in targets {
            if out.len() >= max || Instant::now() > deadline {
                break;
            }
            let Some((frame, scale)) = self.frame_of(t) else { continue };
            if frames.contains(&frame) {
                continue;
            }
            frames.push(frame.clone());
            let mut stack: Vec<Node> = self.children(&frame).unwrap_or_default().into_iter().rev().collect();
            while let Some(n) = stack.pop() {
                if out.len() >= max || Instant::now() > deadline {
                    break;
                }
                let Ok(s) = self.states(&n) else { continue };
                // What is not showing hides its children too.
                if !s.has(state::SHOWING) || s.has(state::DEFUNCT) {
                    continue;
                }
                match self.info(&n, t.pid, scale, s) {
                    Ok(mut e) => {
                        e.handle = self.keep(Kept { node: n.clone(), pid: t.pid, scale });
                        out.push(e);
                    }
                    Err(e) if vanished(&e) => continue,
                    Err(e) => return Err(format!("AT-SPI: {e}")),
                }
                // A table's cells come and go as it scrolls: its first ones are enough.
                let mut kids = self.children(&n).unwrap_or_default();
                if s.has(state::MANAGES_DESCENDANTS) {
                    kids.truncate(60);
                }
                stack.extend(kids.into_iter().rev());
            }
        }
        Ok(out)
    }

    pub fn element(&mut self, handle: u64) -> Result<Option<ElementInfo>, String> {
        let Some(k) = self.kept.get(&handle).cloned() else { return Ok(None) };
        let s = match self.states(&k.node) {
            Ok(s) if !s.has(state::DEFUNCT) => s,
            Ok(_) => return Ok(None),
            Err(e) if vanished(&e) => return Ok(None),
            Err(e) => return Err(format!("AT-SPI: {e}")),
        };
        match self.info(&k.node, k.pid, k.scale, s) {
            Ok(mut e) => {
                e.handle = handle;
                Ok(Some(e))
            }
            Err(e) if vanished(&e) => Ok(None),
            Err(e) => Err(format!("AT-SPI: {e}")),
        }
    }

    pub fn release(&mut self, handles: &[u64]) {
        for h in handles {
            self.kept.remove(h);
        }
    }

    fn kept(&self, handle: u64) -> Result<Kept, String> {
        self.kept.get(&handle).cloned().ok_or_else(|| "the element is gone; call elements again".to_owned())
    }

    /// Does the element's action (a click, a press, a toggle); says what it did.
    pub fn invoke(&mut self, handle: u64) -> Result<String, String> {
        let k = self.kept(handle)?;
        let n = &k.node;
        let before = self.states(n).map_err(|e| format!("AT-SPI: {e}"))?;
        let r = self.role(n).unwrap_or(0);
        let actions: Vec<(String, String, String)> = self.call(n, ACTION, "GetActions", &()).unwrap_or_default();
        if actions.is_empty() {
            return Err("the element has no action to invoke; click it instead".to_owned());
        }
        let preferred = ["click", "press", "activate", "toggle", "jump", "open", "select", "expand or contract"];
        let i = preferred.iter().find_map(|p| actions.iter().position(|(name, _, _)| name.eq_ignore_ascii_case(p))).unwrap_or(0);
        let done: bool = self.call(n, ACTION, "DoAction", &(i as i32,)).map_err(|e| format!("AT-SPI: {e}"))?;
        if !done {
            return Err(format!("the app refused the element's action (\"{}\"); click it instead", actions[i].0));
        }
        // Toggles and expanders say where they went (once the app got to it).
        let watch = if checkable(r, before) {
            Some(state::CHECKED)
        } else if before.has(state::EXPANDABLE) {
            Some(state::EXPANDED)
        } else {
            None
        };
        if let Some(bit) = watch {
            let until = Instant::now() + Duration::from_millis(300);
            while Instant::now() < until {
                std::thread::sleep(Duration::from_millis(15));
                let Ok(now) = self.states(n) else { break };
                if now.has(bit) != before.has(bit) {
                    return Ok(match (bit, now.has(bit)) {
                        (state::CHECKED, true) => "toggled on",
                        (state::CHECKED, false) => "toggled off",
                        (_, true) => "expanded",
                        (_, false) => "collapsed",
                    }
                    .to_owned());
                }
            }
        }
        Ok("invoked".to_owned())
    }

    /// Replaces a field's text, or sets a slider's or spinner's number.
    pub fn set_value(&mut self, handle: u64, value: &str) -> Result<(), String> {
        let k = self.kept(handle)?;
        let n = &k.node;
        let ifaces = self.interfaces(n).map_err(|e| format!("AT-SPI: {e}"))?;
        let s = self.states(n).map_err(|e| format!("AT-SPI: {e}"))?;
        if ifaces.iter().any(|i| i == EDITABLE_TEXT) {
            if !s.has(state::EDITABLE) || s.has(state::READ_ONLY) {
                return Err("the field is read-only".to_owned());
            }
            let done: bool = self.call(n, EDITABLE_TEXT, "SetTextContents", &(value,)).map_err(|e| format!("AT-SPI: {e}"))?;
            return if done { Ok(()) } else { Err("the app refused the text; click the field and type instead".to_owned()) };
        }
        if ifaces.iter().any(|i| i == VALUE) {
            let x: f64 = value.trim().parse().map_err(|_| format!("the element takes a number, not \"{value}\""))?;
            return self.call::<_, ()>(n, PROPERTIES, "Set", &(VALUE, "CurrentValue", Variant::F64(x))).map_err(|e| format!("AT-SPI: {e}"));
        }
        Err("the element has no settable value; click it and type instead".to_owned())
    }

    /// The element with keyboard focus in the window `t` (the front one).
    pub fn focused(&mut self, t: &Target) -> Option<ElementInfo> {
        let deadline = Instant::now() + FOCUS_BUDGET;
        let (frame, scale) = self.frame_of(t)?;
        let mut stack: Vec<Node> = self.children(&frame).ok()?.into_iter().rev().collect();
        let mut seen = 0;
        while let Some(n) = stack.pop() {
            seen += 1;
            if seen > 3_000 || Instant::now() > deadline {
                return None;
            }
            let Ok(s) = self.states(&n) else { continue };
            if !s.has(state::SHOWING) {
                continue;
            }
            if s.has(state::FOCUSED) {
                return self.info(&n, t.pid, scale, s).ok();
            }
            // Inside a table or a document, the focused cell or paragraph is not worth the walk:
            // the table or document itself holds focus for typing.
            if !s.has(state::MANAGES_DESCENDANTS) {
                stack.extend(self.children(&n).unwrap_or_default().into_iter().rev());
            }
        }
        None
    }
}

/// A number as a person writes it: 3, 2.5.
fn number(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 { format!("{}", x as i64) } else { format!("{x}") }
}

/// Connects to the accessibility bus: the address in `AT_SPI_BUS_ADDRESS`, the one on the X
/// root window, or the one the session bus hands out (`org.a11y.Bus`, which starts the bus
/// launcher when it is not running yet).
fn connect(rt: &tokio::runtime::Runtime, x_address: impl FnOnce() -> Option<String>) -> Result<Connection, String> {
    let open = |addr: &str| -> Result<Connection, String> {
        let c = rt
            .block_on(zbus::connection::Builder::address(addr).method_timeout(CALL_TIMEOUT).build())
            .map_err(|e| format!("cannot connect to the accessibility bus ({addr}): {e}"))?;
        // The registry answers on a working bus.
        rt.block_on(c.call_method(Some(REGISTRY), ROOT, Some(ACCESSIBLE), "GetChildren", &())).map_err(|e| format!("the accessibility registry does not answer: {e}"))?;
        Ok(c)
    };
    let mut why = String::from("no accessibility bus (AT-SPI) on this display");
    let from_env = std::env::var("AT_SPI_BUS_ADDRESS").ok().filter(|a| !a.trim().is_empty());
    for addr in from_env.into_iter().chain(x_address()) {
        match open(&addr) {
            Ok(c) => return Ok(c),
            Err(e) => why = e,
        }
    }
    let session = rt.block_on(zbus::connection::Builder::session().method_timeout(CALL_TIMEOUT).build());
    if let Ok(s) = session {
        let addr: Result<String, _> = rt.block_on(s.call_method(Some("org.a11y.Bus"), "/org/a11y/bus", Some("org.a11y.Bus"), "GetAddress", &())).and_then(|m| m.body().deserialize());
        match addr {
            Ok(addr) if !addr.is_empty() => return open(&addr),
            Ok(_) => {}
            Err(e) => why = format!("the session bus has no accessibility bus: {e}"),
        }
    }
    Err(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_are_bits_of_two_words() {
        let s = States::from(&[(1 << state::FOCUSED) | (1 << state::SHOWING), 1 << (state::READ_ONLY - 32)]);
        assert!(s.has(state::FOCUSED) && s.has(state::SHOWING) && s.has(state::READ_ONLY));
        assert!(!s.has(state::EDITABLE) && !s.has(state::CHECKABLE));
        assert!(!States::from(&[]).has(state::SHOWING));
    }

    #[test]
    fn roles_read_as_on_other_platforms() {
        assert_eq!(role_name(role::PUSH_BUTTON, false), "button");
        assert_eq!(role_name(role::PASSWORD_TEXT, false), "edit", "a password field is an edit field (flagged password)");
        assert_eq!(role_name(role::TEXT, true), "edit");
        assert_eq!(role_name(role::TEXT, false), "text", "read-only text");
        assert_eq!(role_name(role::LABEL, false), "text");
        assert_eq!(role_name(role::CHECK_BOX, false), "check box");
        assert_eq!(role_name(role::FRAME, false), "window");
        assert_eq!(role_name(role::PAGE_TAB, false), "tab item");
        assert_eq!(role_name(9_999, false), "custom");
    }

    #[test]
    fn numbers_read_plainly() {
        assert_eq!(number(3.0), "3");
        assert_eq!(number(2.5), "2.5");
        assert_eq!(number(-1.0), "-1");
    }
}
