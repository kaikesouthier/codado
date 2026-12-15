//! A simulated desktop for the engine's tests: windows drawn as coloured rectangles, elements,
//! a virtual clock, and a log of every input event. No real input ever happens.

use super::backend::{Backend, Button, ElementInfo, Overlay, WindowInfo};
use super::geom::{Point, Rect};
use super::keys::Key;
use super::pixels::Pixels;

#[derive(Clone, Debug)]
pub struct FakeWindow {
    pub info: WindowInfo,
    pub color: [u8; 3],
}

#[derive(Clone, Debug)]
pub struct FakeElement {
    pub window: u64,
    pub info: ElementInfo,
    /// Clicking inside it (or invoking it) opens this window.
    pub opens: Option<FakeWindow>,
}

/// Something that happens at a virtual time.
#[derive(Clone, Debug)]
pub enum Later {
    /// The user moves the mouse.
    UserMoves(Point),
    /// An app moves the cursor itself (no input event).
    AppWarps(Point),
    /// codado's own input is recorded late (a busy machine): the last input time jumps.
    LateOwnInput,
    /// An element appears.
    Element(FakeElement),
    /// Another window takes the foreground (the app closed, another app's window opened).
    Focus(u64),
}

pub struct FakeDesktop {
    pub screens: Vec<Rect>,
    /// Top first.
    pub windows: Vec<FakeWindow>,
    pub elements: Vec<FakeElement>,
    pub foreground: Option<u64>,
    pub focused: Option<u64>,
    pub cursor: Point,
    pub last_input: u64,
    pub now: u64,
    pub events: Vec<String>,
    pub elevated: Vec<u32>,
    pub overlays: Vec<Option<Overlay>>,
    pub later: Vec<(u64, Later)>,
    /// Happens as soon as codado sends this input event (as logged in `events`).
    pub on_input: Vec<(String, Later)>,
    pub released: Vec<u64>,
    /// `activate` fails to bring windows forward (focus stealing prevention).
    pub refuse_activate: bool,
    /// The user's own input events, when the fake tells them from codado's (`Backend::user_inputs`).
    pub user_inputs: Option<u64>,
    /// No accessibility tree on this desktop (`Backend::has_elements`).
    pub no_elements: bool,
    buttons_down: Vec<Button>,
}

pub const DESKTOP_COLOR: [u8; 3] = [40, 40, 40];

impl FakeDesktop {
    pub fn new(screen: Rect) -> Self {
        Self {
            screens: vec![screen],
            windows: Vec::new(),
            elements: Vec::new(),
            foreground: None,
            focused: None,
            cursor: Point::new(1, 1),
            last_input: 0,
            now: 1_000,
            events: Vec::new(),
            elevated: Vec::new(),
            overlays: Vec::new(),
            later: Vec::new(),
            on_input: Vec::new(),
            released: Vec::new(),
            refuse_activate: false,
            user_inputs: None,
            no_elements: false,
            buttons_down: Vec::new(),
        }
    }

    pub fn window(id: u64, pid: u32, app: &str, title: &str, rect: Rect, color: [u8; 3]) -> FakeWindow {
        FakeWindow { info: WindowInfo { id, pid, app: app.into(), title: title.into(), rect, minimized: false, transparent: false }, color }
    }

    /// Adds a window on top and gives it the foreground.
    pub fn open(&mut self, w: FakeWindow) {
        self.foreground = Some(w.info.id);
        self.windows.insert(0, w);
    }

    pub fn element(&mut self, window: u64, handle: u64, role: &str, name: &str, rect: Rect) -> &mut FakeElement {
        self.elements.push(FakeElement {
            window,
            info: ElementInfo {
                handle,
                role: role.into(),
                name: name.into(),
                rect,
                enabled: true,
                invokable: role == "button",
                editable: role == "edit",
                focusable: true,
                ..ElementInfo::default()
            },
            opens: None,
        });
        self.elements.last_mut().unwrap()
    }

    fn tick(&mut self) {
        let now = self.now;
        let (due, rest): (Vec<_>, Vec<_>) = self.later.drain(..).partition(|(t, _)| *t <= now);
        self.later = rest;
        for (t, l) in due {
            self.happen(t, l);
        }
    }

    fn happen(&mut self, t: u64, l: Later) {
        match l {
            Later::UserMoves(p) => {
                self.cursor = p;
                self.last_input = t;
                if let Some(n) = self.user_inputs.as_mut() {
                    *n += 1;
                }
            }
            Later::AppWarps(p) => self.cursor = p,
            Later::LateOwnInput => self.last_input = t + 1,
            Later::Element(e) => self.elements.push(e),
            Later::Focus(id) => {
                if let Some(i) = self.windows.iter().position(|w| w.info.id == id) {
                    let w = self.windows.remove(i);
                    self.windows.insert(0, w);
                }
                self.foreground = Some(id);
            }
        }
    }

    fn input(&mut self, what: String) {
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.on_input).into_iter().partition(|(e, _)| *e == what);
        self.on_input = rest;
        self.events.push(what);
        self.last_input = self.now;
        for (_, l) in due {
            self.happen(self.now, l);
        }
    }

    fn top_at(&self, p: Point) -> Option<&FakeWindow> {
        self.windows.iter().find(|w| !w.info.minimized && w.info.rect.contains(p))
    }

    fn click_at(&mut self, p: Point) {
        let Some(win) = self.top_at(p).map(|w| w.info.id) else { return };
        if let Some(e) = self.elements.iter().find(|e| e.window == win && e.info.rect.contains(p)).cloned() {
            if e.info.focusable {
                self.focused = Some(e.info.handle);
            }
            if let Some(w) = e.opens {
                self.open(w);
            }
        }
    }
}

impl Backend for FakeDesktop {
    fn screens(&mut self) -> Result<Vec<Rect>, String> {
        Ok(self.screens.clone())
    }

    fn windows(&mut self) -> Result<Vec<WindowInfo>, String> {
        self.tick();
        Ok(self.windows.iter().map(|w| w.info.clone()).collect())
    }

    fn foreground(&mut self) -> Option<u64> {
        self.foreground
    }

    fn activate(&mut self, id: u64) -> Result<(), String> {
        self.events.push(format!("activate {id}"));
        if self.refuse_activate {
            return Ok(());
        }
        let Some(i) = self.windows.iter().position(|w| w.info.id == id) else { return Err("no such window".into()) };
        let w = self.windows.remove(i);
        self.foreground = Some(id);
        self.windows.insert(0, w);
        Ok(())
    }

    fn window_at(&mut self, p: Point) -> Option<u64> {
        self.top_at(p).map(|w| w.info.id)
    }

    fn elevated(&mut self, pid: u32) -> bool {
        self.elevated.contains(&pid)
    }

    fn capture(&mut self, area: Rect) -> Result<Pixels, String> {
        self.tick();
        let mut px = Pixels::solid(area, DESKTOP_COLOR);
        for w in self.windows.iter().rev().filter(|w| !w.info.minimized) {
            px.fill(&w.info.rect, w.color);
            for e in self.elements.iter().filter(|e| e.window == w.info.id) {
                // Text in a field shows as a dark bar as long as the text.
                if let Some(v) = &e.info.value {
                    let len = (v.chars().count() as i32 * 8).min(e.info.rect.w);
                    px.fill(&Rect::new(e.info.rect.x, e.info.rect.y, len, e.info.rect.h), [0, 0, 0]);
                }
            }
        }
        Ok(px)
    }

    fn cursor(&mut self) -> Point {
        self.tick();
        self.cursor
    }

    fn last_input_ms(&mut self) -> u64 {
        self.tick();
        self.last_input
    }

    fn user_inputs(&mut self) -> Option<u64> {
        self.tick();
        self.user_inputs
    }

    fn mouse_move(&mut self, p: Point) -> Result<(), String> {
        self.cursor = p;
        self.input(format!("move {},{}", p.x, p.y));
        Ok(())
    }

    fn mouse_button(&mut self, b: Button, down: bool) -> Result<(), String> {
        self.input(format!("{} {}", b.label(), if down { "down" } else { "up" }));
        if down {
            self.buttons_down.push(b);
        } else {
            self.buttons_down.retain(|x| *x != b);
            if b == Button::Left {
                let p = self.cursor;
                self.click_at(p);
            }
        }
        Ok(())
    }

    fn wheel(&mut self, dy: i32, dx: i32) -> Result<(), String> {
        self.input(format!("wheel {dy},{dx}"));
        Ok(())
    }

    fn key(&mut self, k: Key, down: bool) -> Result<(), String> {
        self.input(format!("key {} {}", k.label(), if down { "down" } else { "up" }));
        Ok(())
    }

    fn text(&mut self, s: &str) -> Result<(), String> {
        self.input(format!("text {s}"));
        if let Some(f) = self.focused
            && let Some(e) = self.elements.iter_mut().find(|e| e.info.handle == f)
        {
            e.info.value.get_or_insert_with(String::new).push_str(s);
        }
        Ok(())
    }

    fn elements(&mut self, windows: &[u64], max: usize) -> Result<Vec<ElementInfo>, String> {
        self.tick();
        let focused = self.focused;
        Ok(self
            .elements
            .iter()
            .filter(|e| windows.contains(&e.window))
            .take(max)
            .map(|e| ElementInfo { focused: Some(e.info.handle) == focused, ..e.info.clone() })
            .collect())
    }

    fn element(&mut self, handle: u64) -> Result<Option<ElementInfo>, String> {
        let focused = self.focused;
        Ok(self.elements.iter().find(|e| e.info.handle == handle).map(|e| ElementInfo { focused: Some(handle) == focused, ..e.info.clone() }))
    }

    fn release(&mut self, handles: &[u64]) {
        self.released.extend_from_slice(handles);
    }

    fn invoke(&mut self, handle: u64) -> Result<String, String> {
        self.events.push(format!("invoke {handle}"));
        let opens = self.elements.iter().find(|e| e.info.handle == handle).and_then(|e| e.opens.clone());
        if let Some(w) = opens {
            self.open(w);
        }
        Ok("invoked".into())
    }

    fn set_value(&mut self, handle: u64, value: &str) -> Result<(), String> {
        self.events.push(format!("set {handle} {value}"));
        if let Some(e) = self.elements.iter_mut().find(|e| e.info.handle == handle) {
            e.info.value = Some(value.into());
        }
        Ok(())
    }

    fn focused(&mut self) -> Option<ElementInfo> {
        let f = self.focused?;
        self.elements.iter().find(|e| e.info.handle == f).map(|e| ElementInfo { focused: true, ..e.info.clone() })
    }

    fn overlay(&mut self, overlay: Option<Overlay>) {
        self.overlays.push(overlay);
    }

    fn now_ms(&mut self) -> u64 {
        self.now
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.now += ms.max(1);
        self.tick();
    }

    fn has_elements(&self) -> bool {
        !self.no_elements
    }
}
