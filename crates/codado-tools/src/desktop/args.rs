//! The `desktop` call: parsed tolerantly (models trained on other computer-use tools write
//! `left_click` with `coordinate: [x, y]`, `key` with `text`, `scroll_direction`...), then written
//! back in one canonical form that the permission prompt describes and `run` executes.

use super::backend::Button;
use super::keys::{Chord, Named, parse_keys};
use super::safety::app_key;
use serde_json::{Map, Value, json};

/// Most actions in one call.
pub const MAX_ACTIONS: usize = 50;
/// Longest text one `type` action sends.
pub const MAX_TYPE_CHARS: usize = 10_000;
/// Longest fixed `wait`.
pub const MAX_WAIT_MS: u64 = 10_000;
/// Longest `wait_for`.
pub const MAX_WAIT_FOR_MS: u64 = 30_000;
const DEFAULT_WAIT_FOR_MS: u64 = 5_000;
/// Elements listed by default, and at most.
pub const DEFAULT_ELEMENTS: usize = 150;
pub const MAX_ELEMENTS: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// Image coordinates (or 0–1000 when the call says `coords: "norm1000"`).
    Point(f64, f64),
    /// An element reference from `elements` (`e12`).
    Ref(String),
}

impl Target {
    fn to_json(&self) -> Value {
        match self {
            Target::Point(x, y) => json!([num(*x), num(*y)]),
            Target::Ref(r) => json!(r),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Target::Point(x, y) => format!("({}, {})", fmt_num(*x), fmt_num(*y)),
            Target::Ref(r) => r.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "up" => Direction::Up,
            "down" => Direction::Down,
            "left" => Direction::Left,
            "right" => Direction::Right,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Direction::Up => "up",
            Direction::Down => "down",
            Direction::Left => "left",
            Direction::Right => "right",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WaitFor {
    /// Until the screen stops changing.
    Settle,
    /// Until an element whose name contains the text appears.
    Element(String),
    /// Until no element's name contains the text.
    Gone(String),
    /// Until a window of the app has a title containing the text.
    Title(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Screenshot,
    Zoom { region: [f64; 4] },
    Elements { query: Option<String>, max: usize },
    Windows,
    Apps,
    Activate,
    Click { at: Target, button: Button, count: u8, mods: Vec<Named> },
    Move { at: Target },
    Drag { from: Target, to: Target },
    Scroll { at: Option<Target>, direction: Direction, amount: u32 },
    Type { text: String },
    Key { chords: Vec<Chord>, repeat: u32 },
    SetValue { r: String, value: String },
    Invoke { r: String },
    Wait { ms: u64 },
    WaitFor { until: WaitFor, timeout_ms: u64 },
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Action::Screenshot => "screenshot",
            Action::Zoom { .. } => "zoom",
            Action::Elements { .. } => "elements",
            Action::Windows => "windows",
            Action::Apps => "apps",
            Action::Activate => "activate",
            Action::Click { .. } => "click",
            Action::Move { .. } => "move",
            Action::Drag { .. } => "drag",
            Action::Scroll { .. } => "scroll",
            Action::Type { .. } => "type",
            Action::Key { .. } => "key",
            Action::SetValue { .. } => "set_value",
            Action::Invoke { .. } => "invoke",
            Action::Wait { .. } => "wait",
            Action::WaitFor { .. } => "wait_for",
        }
    }

    /// Whether the action sends input or changes the app (the rest only look).
    pub fn acts(&self) -> bool {
        matches!(
            self,
            Action::Activate
                | Action::Click { .. }
                | Action::Move { .. }
                | Action::Drag { .. }
                | Action::Scroll { .. }
                | Action::Type { .. }
                | Action::Key { .. }
                | Action::SetValue { .. }
                | Action::Invoke { .. }
        )
    }

    /// One line for the permission prompt, the title and the result.
    pub fn label(&self) -> String {
        match self {
            Action::Screenshot => "screenshot".into(),
            Action::Zoom { region } => format!("zoom ({}, {})–({}, {})", fmt_num(region[0]), fmt_num(region[1]), fmt_num(region[2]), fmt_num(region[3])),
            Action::Elements { query: Some(q), .. } => format!("elements \"{}\"", short(q, 40)),
            Action::Elements { .. } => "elements".into(),
            Action::Windows => "windows".into(),
            Action::Apps => "apps".into(),
            Action::Activate => "activate".into(),
            Action::Click { at, button, count, mods } => {
                let what = match (count, button) {
                    (2, Button::Left) => "double-click".to_owned(),
                    (3, Button::Left) => "triple-click".to_owned(),
                    (1, Button::Left) => "click".to_owned(),
                    (1, b) => format!("{}-click", b.label()),
                    (n, b) => format!("{}-click ×{n}", b.label()),
                };
                let held: Vec<String> = mods.iter().map(|m| m.label()).collect();
                if held.is_empty() { format!("{what} {}", at.label()) } else { format!("{}+{what} {}", held.join("+"), at.label()) }
            }
            Action::Move { at } => format!("move to {}", at.label()),
            Action::Drag { from, to } => format!("drag {} → {}", from.label(), to.label()),
            Action::Scroll { at, direction, amount } => match at {
                Some(at) => format!("scroll {} {amount} at {}", direction.label(), at.label()),
                None => format!("scroll {} {amount}", direction.label()),
            },
            Action::Type { text } => format!("type \"{}\"", short(text, 60)),
            Action::Key { chords, repeat } => {
                let keys: Vec<String> = chords.iter().map(Chord::label).collect();
                if *repeat > 1 { format!("key {} ×{repeat}", keys.join(" ")) } else { format!("key {}", keys.join(" ")) }
            }
            Action::SetValue { r, value } => format!("set {r} to \"{}\"", short(value, 60)),
            Action::Invoke { r } => format!("invoke {r}"),
            Action::Wait { ms } => format!("wait {ms} ms"),
            Action::WaitFor { until, timeout_ms } => match until {
                WaitFor::Settle => format!("wait for the screen to settle (≤ {timeout_ms} ms)"),
                WaitFor::Element(t) => format!("wait for \"{}\" (≤ {timeout_ms} ms)", short(t, 40)),
                WaitFor::Gone(t) => format!("wait until \"{}\" is gone (≤ {timeout_ms} ms)", short(t, 40)),
                WaitFor::Title(t) => format!("wait for a window titled \"{}\" (≤ {timeout_ms} ms)", short(t, 40)),
            },
        }
    }

    /// The line for the permission prompt: like `label`, but typed text and set values are shown
    /// whole (up to `PROMPT_TEXT` characters), with every Enter and Tab visible.
    pub fn prompt_label(&self) -> String {
        let (what, text) = match self {
            Action::Type { text } => ("type".to_owned(), text),
            Action::SetValue { r, value } => (format!("set {r} to"), value),
            _ => return self.label(),
        };
        let count = text.chars().count();
        let more = if count > PROMPT_TEXT { format!(" ({count} characters)") } else { String::new() };
        format!("{what} \"{}\"{more}", visible(text, PROMPT_TEXT))
    }
}

/// Characters of typed text the permission prompt shows.
pub const PROMPT_TEXT: usize = 400;

/// Text as the permission prompt shows it: a line break (it presses Enter) as ⏎, a Tab as ⇥,
/// other control and invisible formatting characters as �; cut after `max` characters with "…".
pub fn visible(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    let mut n = 0;
    while let Some(c) = chars.next() {
        if n == max {
            out.push('…');
            break;
        }
        n += 1;
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('⏎');
            }
            '\n' => out.push('⏎'),
            '\t' => out.push('⇥'),
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' => out.push('\u{fffd}'),
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coords {
    /// Pixels of the latest image.
    Image,
    /// 0–1000 on each axis of the latest image (models trained on normalized coordinates).
    Norm1000,
}

/// One `desktop` call.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    /// The app to act on (see `safety::app_key`); `None` = the whole screen.
    pub app: Option<String>,
    /// A title substring choosing among the app's windows.
    pub window: Option<String>,
    /// Monitor index for whole-screen calls (0 = primary).
    pub monitor: usize,
    pub coords: Coords,
    pub actions: Vec<(Action, bool)>,
    /// Attach a screenshot of the end state.
    pub screenshot: bool,
    /// The call asked for that screenshot itself (its last action is `screenshot`): the whole
    /// target, even after actions (which otherwise attach only the part that changed).
    pub full_screenshot: bool,
}

impl Batch {
    /// Whether any action sends input or changes the app.
    pub fn acts(&self) -> bool {
        self.actions.iter().any(|(a, _)| a.acts())
    }

    /// A call that only lists the apps with open windows (names only): needs no grant.
    pub fn only_lists_apps(&self) -> bool {
        self.app.is_none() && !self.screenshot && !self.actions.is_empty() && self.actions.iter().all(|(a, _)| *a == Action::Apps)
    }

    pub fn to_json(&self) -> Value {
        let mut o = Map::new();
        if let Some(app) = &self.app {
            o.insert("app".into(), json!(app));
        }
        if let Some(w) = &self.window {
            o.insert("window".into(), json!(w));
        }
        if self.monitor != 0 {
            o.insert("monitor".into(), json!(self.monitor));
        }
        if self.coords == Coords::Norm1000 {
            o.insert("coords".into(), json!("norm1000"));
        }
        o.insert("actions".into(), Value::Array(self.actions.iter().map(|(a, s)| action_json(a, *s)).collect()));
        o.insert("screenshot".into(), json!(self.screenshot));
        if self.full_screenshot {
            o.insert("full_screenshot".into(), json!(true));
        }
        Value::Object(o)
    }
}

fn num(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 1e15 { json!(f as i64) } else { json!(f) }
}

fn fmt_num(f: f64) -> String {
    if f.fract() == 0.0 { format!("{}", f as i64) } else { format!("{f:.1}") }
}

pub fn short(s: &str, max: usize) -> String {
    let flat: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn action_json(a: &Action, settle: bool) -> Value {
    let mut o = Map::new();
    o.insert("action".into(), json!(a.name()));
    match a {
        Action::Screenshot | Action::Windows | Action::Apps | Action::Activate => {}
        Action::Zoom { region } => {
            o.insert("region".into(), json!(region.iter().map(|v| num(*v)).collect::<Vec<_>>()));
        }
        Action::Elements { query, max } => {
            if let Some(q) = query {
                o.insert("query".into(), json!(q));
            }
            o.insert("max".into(), json!(max));
        }
        Action::Click { at, button, count, mods } => {
            o.insert("at".into(), at.to_json());
            o.insert("button".into(), json!(button.label()));
            o.insert("count".into(), json!(count));
            if !mods.is_empty() {
                o.insert("modifiers".into(), json!(mods.iter().map(|m| m.label()).collect::<Vec<_>>()));
            }
        }
        Action::Move { at } => {
            o.insert("at".into(), at.to_json());
        }
        Action::Drag { from, to } => {
            o.insert("from".into(), from.to_json());
            o.insert("to".into(), to.to_json());
        }
        Action::Scroll { at, direction, amount } => {
            if let Some(at) = at {
                o.insert("at".into(), at.to_json());
            }
            o.insert("direction".into(), json!(direction.label()));
            o.insert("amount".into(), json!(amount));
        }
        Action::Type { text } => {
            o.insert("text".into(), json!(text));
        }
        Action::Key { chords, repeat } => {
            o.insert("keys".into(), json!(chords.iter().map(Chord::label).collect::<Vec<_>>().join(" ")));
            if *repeat > 1 {
                o.insert("repeat".into(), json!(repeat));
            }
        }
        Action::SetValue { r, value } => {
            o.insert("ref".into(), json!(r));
            o.insert("value".into(), json!(value));
        }
        Action::Invoke { r } => {
            o.insert("ref".into(), json!(r));
        }
        Action::Wait { ms } => {
            o.insert("ms".into(), json!(ms));
        }
        Action::WaitFor { until, timeout_ms } => {
            match until {
                WaitFor::Settle => o.insert("settle".into(), json!(true)),
                WaitFor::Element(t) => o.insert("element".into(), json!(t)),
                WaitFor::Gone(t) => o.insert("gone".into(), json!(t)),
                WaitFor::Title(t) => o.insert("title".into(), json!(t)),
            };
            o.insert("timeout_ms".into(), json!(timeout_ms));
        }
    }
    if a.acts() && !settle {
        o.insert("settle".into(), json!(false));
    }
    Value::Object(o)
}

/// The first of several keys that is present (and not null).
fn get<'a>(o: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| o.get(*k).filter(|v| !v.is_null()))
}

fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn as_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Some(true),
            "false" | "no" | "0" => Some(false),
            _ => None,
        },
        Value::Number(n) => n.as_i64().map(|n| n != 0),
        _ => None,
    }
}

/// An element reference: `e12`, `[e12]`, `12`.
fn as_ref(v: &Value) -> Option<String> {
    let s = as_text(v)?;
    let t = s.trim().trim_matches(['[', ']']).trim().to_ascii_lowercase();
    let digits = t.strip_prefix('e').unwrap_or(&t);
    (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then(|| format!("e{digits}"))
}

/// `[x, y]`, `"x,y"`, `{x, y}`, or an element reference.
fn as_target(v: &Value) -> Option<Target> {
    match v {
        Value::Array(a) if a.len() == 2 => Some(Target::Point(as_f64(&a[0])?, as_f64(&a[1])?)),
        Value::Object(o) => {
            if let Some(r) = get(o, &["ref", "element"]).and_then(as_ref) {
                return Some(Target::Ref(r));
            }
            Some(Target::Point(as_f64(get(o, &["x"])?)?, as_f64(get(o, &["y"])?)?))
        }
        Value::String(s) if s.contains(',') => {
            let mut it = s.trim().trim_matches(['(', ')', '[', ']']).split(',');
            let x = it.next()?.trim().parse().ok()?;
            let y = it.next()?.trim().parse().ok()?;
            it.next().is_none().then_some(Target::Point(x, y))
        }
        other => as_ref(other).map(Target::Ref),
    }
}

/// The target of a pointer action: `ref`, or `at`/`coordinate`/`[x, y]`, or `x` and `y`.
fn target(o: &Map<String, Value>) -> Option<Target> {
    if let Some(r) = get(o, &["ref", "element", "element_ref", "id"]).and_then(as_ref) {
        return Some(Target::Ref(r));
    }
    if let Some(t) = get(o, &["at", "coordinate", "coordinates", "point", "position", "pos", "location"]).and_then(as_target) {
        return Some(t);
    }
    match (get(o, &["x"]).and_then(as_f64), get(o, &["y"]).and_then(as_f64)) {
        (Some(x), Some(y)) => Some(Target::Point(x, y)),
        _ => None,
    }
}

fn modifiers(v: &Value) -> Result<Vec<Named>, String> {
    let text = match v {
        Value::Array(a) => a.iter().filter_map(as_text).collect::<Vec<_>>().join("+"),
        other => as_text(other).unwrap_or_default(),
    };
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let not_mods = || format!("`{text}` is not a set of modifier keys (ctrl, shift, alt)");
    let mut mods = Vec::new();
    for c in parse_keys(&text.replace(' ', "+")).map_err(|_| not_mods())? {
        let last = match c.key {
            Some(super::keys::Key::Named(n)) if n.is_modifier() => n,
            _ => return Err(not_mods()),
        };
        for m in c.mods.into_iter().chain([last]) {
            if !mods.contains(&m) {
                mods.push(m);
            }
        }
    }
    Ok(mods)
}

fn need<T>(v: Option<T>, what: &str) -> Result<T, String> {
    v.ok_or_else(|| what.to_owned())
}

fn ms_value(o: &Map<String, Value>, ms_keys: &[&str], sec_keys: &[&str]) -> Option<f64> {
    if let Some(v) = get(o, ms_keys).and_then(as_f64) {
        return Some(v);
    }
    get(o, sec_keys).and_then(as_f64).map(|s| s * 1000.0)
}

fn parse_action(v: &Value, index: usize) -> Result<(Action, bool), String> {
    let o = match v {
        Value::Object(o) => o.clone(),
        Value::String(s) => {
            // A bare action name ("screenshot"), or the object as a string.
            match serde_json::from_str::<Value>(s) {
                Ok(Value::Object(o)) => o,
                _ => {
                    let mut o = Map::new();
                    o.insert("action".into(), json!(s));
                    o
                }
            }
        }
        _ => return Err(format!("action {} must be an object like {{\"action\": \"click\", \"ref\": \"e3\"}}", index + 1)),
    };
    let raw_name = get(&o, &["action", "kind", "op", "name", "type"]).and_then(as_text).unwrap_or_default();
    let name = raw_name.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    let err = |what: &str| format!("action {} ({name}): {what}", index + 1);
    let settle = get(&o, &["settle", "wait_settle"]).and_then(as_bool).unwrap_or(true);
    let pointer = |o: &Map<String, Value>| need(target(o), &err("give `ref` (an element from `elements`) or `at`: [x, y]"));
    let action = match name.as_str() {
        "screenshot" | "capture" | "look" | "screen" | "observe" => Action::Screenshot,
        "zoom" | "zoom_in" | "magnify" => {
            let region = if let Some(Value::Array(a)) = get(&o, &["region", "rect", "area", "box", "bbox"]) {
                let vals: Vec<f64> = a.iter().filter_map(as_f64).collect();
                if vals.len() != 4 {
                    return Err(err("`region` is [x0, y0, x1, y1], the corners of the area in image pixels"));
                }
                [vals[0], vals[1], vals[2], vals[3]]
            } else if let (Some(x0), Some(y0), Some(x1), Some(y1)) =
                (get(&o, &["x0"]).and_then(as_f64), get(&o, &["y0"]).and_then(as_f64), get(&o, &["x1"]).and_then(as_f64), get(&o, &["y1"]).and_then(as_f64))
            {
                [x0, y0, x1, y1]
            } else {
                return Err(err("give `region`: [x0, y0, x1, y1], the corners of the area in image pixels"));
            };
            if (region[2] - region[0]).abs() < 2.0 || (region[3] - region[1]).abs() < 2.0 {
                return Err(err("the zoom region is empty; give two opposite corners"));
            }
            Action::Zoom { region }
        }
        "elements" | "element" | "tree" | "ui" | "inspect" | "accessibility" | "list_elements" | "find" => {
            let query = get(&o, &["query", "filter", "search", "text", "contains"]).and_then(as_text).map(|q| q.trim().to_owned()).filter(|q| !q.is_empty());
            let max = get(&o, &["max", "limit", "count"]).and_then(as_f64).map(|m| (m.max(1.0) as usize).min(MAX_ELEMENTS)).unwrap_or(DEFAULT_ELEMENTS);
            Action::Elements { query, max }
        }
        "windows" | "list_windows" => Action::Windows,
        "apps" | "list_apps" | "applications" => Action::Apps,
        "activate" | "focus" | "focus_window" | "bring_to_front" | "raise" => Action::Activate,
        "click" | "left_click" | "right_click" | "middle_click" | "double_click" | "triple_click" | "tap" => {
            let at = pointer(&o)?;
            let mut button = match name.as_str() {
                "right_click" => Button::Right,
                "middle_click" => Button::Middle,
                _ => Button::Left,
            };
            if let Some(b) = get(&o, &["button"]).and_then(as_text) {
                button = match b.trim().to_ascii_lowercase().as_str() {
                    "left" | "primary" => Button::Left,
                    "right" | "secondary" | "context" => Button::Right,
                    "middle" | "wheel" => Button::Middle,
                    other => return Err(err(&format!("unknown button `{other}` (left, right or middle)"))),
                };
            }
            let mut count = match name.as_str() {
                "double_click" => 2,
                "triple_click" => 3,
                _ => 1,
            };
            if let Some(c) = get(&o, &["count", "clicks", "times", "num_clicks"]).and_then(as_f64) {
                count = c.clamp(1.0, 3.0) as u8;
            }
            let mods = match get(&o, &["modifiers", "mods", "hold", "hold_keys", "with", "text"]) {
                Some(v) => modifiers(v).map_err(|e| err(&e))?,
                None => Vec::new(),
            };
            Action::Click { at, button, count, mods }
        }
        "move" | "mouse_move" | "hover" | "move_mouse" => Action::Move { at: pointer(&o)? },
        "drag" | "left_click_drag" | "drag_and_drop" | "mouse_drag" => {
            let from = get(&o, &["from", "start", "start_coordinate", "source", "from_ref"]).and_then(as_target);
            let to = get(&o, &["to", "end", "coordinate", "target", "destination", "to_ref"]).and_then(as_target);
            let from = need(from, &err("give `from` and `to` ([x, y] or element refs)"))?;
            let to = need(to, &err("give `to` ([x, y] or an element ref)"))?;
            Action::Drag { from, to }
        }
        "scroll" | "wheel" | "mouse_wheel" => {
            let at = target(&o);
            let (direction, amount) = if let Some(d) = get(&o, &["direction", "scroll_direction", "dir"]).and_then(as_text) {
                let d = need(Direction::parse(&d), &err(&format!("unknown direction `{d}` (up, down, left or right)")))?;
                let amount = get(&o, &["amount", "scroll_amount", "clicks", "notches", "lines", "steps"]).and_then(as_f64).unwrap_or(3.0);
                (d, amount)
            } else if let Some(dy) = get(&o, &["dy", "delta_y", "scroll_y"]).and_then(as_f64).filter(|v| *v != 0.0) {
                (if dy > 0.0 { Direction::Down } else { Direction::Up }, dy.abs())
            } else if let Some(dx) = get(&o, &["dx", "delta_x", "scroll_x"]).and_then(as_f64).filter(|v| *v != 0.0) {
                (if dx > 0.0 { Direction::Right } else { Direction::Left }, dx.abs())
            } else {
                return Err(err("give `direction` (up, down, left, right) and `amount` (wheel notches, default 3)"));
            };
            Action::Scroll { at, direction, amount: (amount.round().max(1.0) as u32).min(50) }
        }
        "type" | "type_text" | "write" | "input" | "text" | "enter_text" | "typewrite" => {
            let text = need(get(&o, &["text", "value", "content", "string", "chars", "input"]).and_then(as_text), &err("give `text`"))?;
            if text.is_empty() {
                return Err(err("`text` is empty"));
            }
            if text.chars().count() > MAX_TYPE_CHARS {
                return Err(err(&format!("`text` is longer than {MAX_TYPE_CHARS} characters; split it, or use set_value on the field")));
            }
            Action::Type { text }
        }
        "key" | "keys" | "press" | "hotkey" | "keypress" | "key_press" | "shortcut" | "key_combo" | "send_keys" => {
            let raw = match get(&o, &["keys", "key", "combo", "text", "shortcut", "value"]) {
                Some(Value::Array(a)) => a.iter().filter_map(as_text).collect::<Vec<_>>().join(" "),
                Some(v) => as_text(v).unwrap_or_default(),
                None => String::new(),
            };
            let chords = parse_keys(&raw).map_err(|e| err(&e))?;
            let repeat = get(&o, &["repeat", "times", "count"]).and_then(as_f64).map(|r| r.clamp(1.0, 100.0) as u32).unwrap_or(1);
            Action::Key { chords, repeat }
        }
        "set_value" | "fill" | "set_text" | "setvalue" | "set" => {
            let r = need(get(&o, &["ref", "element", "id", "target"]).and_then(as_ref), &err("give `ref`: the element from `elements`"))?;
            let value = need(get(&o, &["value", "text", "content"]).and_then(as_text), &err("give `value`"))?;
            if value.chars().count() > MAX_TYPE_CHARS {
                return Err(err(&format!("`value` is longer than {MAX_TYPE_CHARS} characters")));
            }
            Action::SetValue { r, value }
        }
        "invoke" | "press_element" | "activate_element" | "toggle" | "select" | "expand" => {
            let r = need(get(&o, &["ref", "element", "id", "target"]).and_then(as_ref), &err("give `ref`: the element from `elements`"))?;
            Action::Invoke { r }
        }
        "wait" | "sleep" | "pause" | "delay" => {
            let ms = need(ms_value(&o, &["ms", "milliseconds", "duration_ms", "time_ms"], &["duration", "seconds", "secs", "s", "time"]), &err("give `ms`"))?;
            Action::Wait { ms: (ms.max(0.0) as u64).min(MAX_WAIT_MS) }
        }
        "wait_for" | "wait_until" | "waitfor" | "wait_for_element" => {
            let until = if let Some(t) = get(&o, &["element", "appears", "text", "name", "query"]).and_then(as_text) {
                WaitFor::Element(t)
            } else if let Some(t) = get(&o, &["gone", "disappears", "vanishes"]).and_then(as_text) {
                WaitFor::Gone(t)
            } else if let Some(t) = get(&o, &["title", "window"]).and_then(as_text) {
                WaitFor::Title(t)
            } else if get(&o, &["settle", "idle", "stable"]).and_then(as_bool).unwrap_or(false) {
                WaitFor::Settle
            } else {
                return Err(err("give `element` (a name that appears), `gone` (a name that disappears), `title` (a window title) or `settle`: true"));
            };
            if matches!(&until, WaitFor::Element(t) | WaitFor::Gone(t) | WaitFor::Title(t) if t.trim().is_empty()) {
                return Err(err("the text to wait for is empty"));
            }
            let timeout = ms_value(&o, &["timeout_ms", "ms"], &["timeout", "seconds", "timeout_secs"]).unwrap_or(DEFAULT_WAIT_FOR_MS as f64);
            Action::WaitFor { until, timeout_ms: (timeout.max(100.0) as u64).min(MAX_WAIT_FOR_MS) }
        }
        "" => return Err(format!("action {} has no `action` (screenshot, elements, click, type, key, scroll, drag, set_value, invoke, wait_for...)", index + 1)),
        other => {
            return Err(format!(
                "action {}: unknown action `{other}`. Actions: screenshot, zoom, elements, windows, apps, activate, click, move, drag, scroll, type, key, set_value, invoke, wait, wait_for (each explained by `guide: true`).",
                index + 1
            ));
        }
    };
    Ok((action, settle))
}

/// Parses a call. Accepts a single action at the top level (`{"action": "screenshot"}`) too.
/// `guide: true`: the call only asks how the tool works; nothing else in it is done.
pub(crate) fn asks_guide(input: &Value) -> bool {
    input.as_object().and_then(|o| get(o, &["guide"])).and_then(as_bool).unwrap_or(false)
}

pub fn parse(input: &Value) -> Result<Batch, String> {
    let o = match input {
        Value::Object(o) => o.clone(),
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Object(o)) => o,
            _ => return Err("Error: the desktop input must be a JSON object with `actions`.".to_owned()),
        },
        Value::Null => Map::new(),
        _ => return Err("Error: the desktop input must be a JSON object with `actions`.".to_owned()),
    };
    let app = get(&o, &["app", "application", "process", "program", "exe"])
        .and_then(as_text)
        .map(|a| app_key(&a))
        .filter(|a| !a.is_empty() && a != "screen" && a != "desktop" && a != "*");
    let window = get(&o, &["window", "window_title", "title"]).and_then(as_text).map(|w| w.trim().to_owned()).filter(|w| !w.is_empty());
    let monitor = get(&o, &["monitor", "display", "screen_index"]).and_then(as_f64).map(|m| m.max(0.0) as usize).unwrap_or(0);
    let coords = match get(&o, &["coords", "coordinates_mode", "units"]).and_then(as_text).map(|c| c.trim().to_ascii_lowercase()) {
        None => Coords::Image,
        Some(c) if matches!(c.as_str(), "image" | "px" | "pixels" | "pixel") => Coords::Image,
        Some(c) if matches!(c.as_str(), "norm1000" | "normalized" | "norm" | "relative" | "1000" | "per_mille") => Coords::Norm1000,
        Some(c) => return Err(format!("Error: unknown `coords` value `{c}` (\"image\" or \"norm1000\").")),
    };
    let raw_actions: Vec<Value> = match get(&o, &["actions", "steps", "batch"]) {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Array(a)) => a,
            Ok(v @ Value::Object(_)) => vec![v],
            _ => return Err("Error: `actions` must be a list of action objects.".to_owned()),
        },
        Some(v @ Value::Object(_)) => vec![v.clone()],
        Some(_) => return Err("Error: `actions` must be a list of action objects.".to_owned()),
        None if get(&o, &["action"]).is_some() => vec![Value::Object(o.clone())],
        None => Vec::new(),
    };
    if raw_actions.len() > MAX_ACTIONS {
        return Err(format!("Error: at most {MAX_ACTIONS} actions per call; split the work into several calls."));
    }
    let mut actions = Vec::with_capacity(raw_actions.len());
    for (i, a) in raw_actions.iter().enumerate() {
        actions.push(parse_action(a, i).map_err(|e| format!("Error: {e}"))?);
    }
    // Default: a screenshot of the end state, unless the call only lists apps or windows, or the
    // last action already is a screenshot.
    let only_lists = !actions.is_empty() && actions.iter().all(|(a, _)| matches!(a, Action::Apps | Action::Windows | Action::Elements { .. }));
    let ends_with_shot = matches!(actions.last(), Some((Action::Screenshot, _)));
    let mut screenshot = get(&o, &["screenshot", "return_screenshot", "capture"]).and_then(as_bool).unwrap_or(!only_lists);
    let mut full_screenshot = get(&o, &["full_screenshot"]).and_then(as_bool).unwrap_or(false);
    if ends_with_shot {
        actions.pop();
        screenshot = true;
        full_screenshot = true;
    }
    let full_screenshot = full_screenshot && screenshot;
    if actions.iter().any(|(a, _)| *a == Action::Apps) && app.is_some() {
        return Err("Error: `apps` lists every app with an open window; call it without `app`.".to_owned());
    }
    Ok(Batch { app, window, monitor, coords, actions, screenshot, full_screenshot })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_form_round_trips() {
        let b = parse(&json!({
            "app": "Notepad.exe",
            "actions": [
                {"action": "left_click", "coordinate": [10, 20]},
                {"action": "type", "text": "hi"},
                {"action": "key", "text": "ctrl+s"},
                {"action": "double_click", "ref": "e7", "settle": false},
                {"action": "scroll", "scroll_direction": "down", "scroll_amount": 5},
                {"action": "wait_for", "element": "Save As", "timeout": 3},
                {"action": "left_click_drag", "start_coordinate": [1, 2], "coordinate": [3, 4]},
                {"action": "zoom", "region": [0, 0, 100, 50]},
                {"action": "click", "x": 5, "y": 6, "button": "right", "modifiers": ["ctrl", "shift"]}
            ]
        }))
        .unwrap();
        assert_eq!(b.app.as_deref(), Some("notepad"));
        assert!(b.screenshot);
        assert_eq!(b.actions[0].0, Action::Click { at: Target::Point(10.0, 20.0), button: Button::Left, count: 1, mods: vec![] });
        assert_eq!(b.actions[3], (Action::Click { at: Target::Ref("e7".into()), button: Button::Left, count: 2, mods: vec![] }, false));
        assert_eq!(b.actions[4].0, Action::Scroll { at: None, direction: Direction::Down, amount: 5 });
        assert_eq!(b.actions[5].0, Action::WaitFor { until: WaitFor::Element("Save As".into()), timeout_ms: 3000 });
        assert_eq!(b.actions[6].0, Action::Drag { from: Target::Point(1.0, 2.0), to: Target::Point(3.0, 4.0) });
        assert_eq!(b.actions[8].0, Action::Click { at: Target::Point(5.0, 6.0), button: Button::Right, count: 1, mods: vec![Named::Ctrl, Named::Shift] });
        let again = parse(&b.to_json()).unwrap();
        assert_eq!(again, b, "the canonical form parses to the same call");
    }

    #[test]
    fn single_action_and_defaults() {
        let b = parse(&json!({"action": "screenshot"})).unwrap();
        assert!(b.app.is_none() && b.actions.is_empty() && b.screenshot);
        let b = parse(&json!({"app": "x", "actions": [{"action": "elements"}]})).unwrap();
        assert!(!b.screenshot, "listing elements returns no screenshot by default");
        let b = parse(&json!({"actions": [{"action": "apps"}]})).unwrap();
        assert!(b.only_lists_apps());
        let b = parse(&json!({"app": "x", "actions": ["screenshot"]})).unwrap();
        assert!(b.actions.is_empty() && b.screenshot);
        // A trailing screenshot action asks for the whole target, after actions too.
        let b = parse(&json!({"app": "x", "actions": [{"action": "key", "keys": "a"}, "screenshot"]})).unwrap();
        assert!(b.screenshot && b.full_screenshot && b.actions.len() == 1);
        assert_eq!(parse(&b.to_json()).unwrap(), b, "kept by the canonical form");
        let b = parse(&json!({"app": "x", "actions": [{"action": "key", "keys": "a"}]})).unwrap();
        assert!(b.screenshot && !b.full_screenshot);
        let b = parse(&json!({"app": "x", "actions": [{"action": "click", "ref": "[e3]"}], "screenshot": false})).unwrap();
        assert!(!b.screenshot && b.acts());
        assert_eq!(parse(&json!({"app": "x", "coords": "norm1000"})).unwrap().coords, Coords::Norm1000);
        let b = parse(&json!({"app": "x", "actions": "[{\"action\":\"key\",\"keys\":[\"ctrl+a\",\"delete\"]}]"})).unwrap();
        assert_eq!(b.actions[0].0.label(), "key ctrl+a delete");
    }

    #[test]
    fn errors_are_actionable() {
        let e = parse(&json!({"actions": [{"action": "click"}]})).unwrap_err();
        assert!(e.contains("ref") && e.contains("at"), "{e}");
        let e = parse(&json!({"actions": [{"action": "fly"}]})).unwrap_err();
        assert!(e.contains("unknown action `fly`"), "{e}");
        assert!(parse(&json!({"actions": [{"action": "key", "keys": "ctrl+nope"}]})).is_err());
        assert!(parse(&json!({"actions": [{"action": "type", "text": ""}]})).is_err());
        assert!(parse(&json!({"actions": [{"action": "click", "at": [1, 2], "modifiers": "ctrl+s"}]})).is_err());
        assert!(parse(&json!({"app": "x", "actions": [{"action": "apps"}]})).is_err());
        let many: Vec<Value> = (0..51).map(|_| json!({"action": "wait", "ms": 1})).collect();
        assert!(parse(&json!({"actions": many})).is_err());
        assert_eq!(parse(&json!({"actions": [{"action": "wait", "duration": 60}]})).unwrap().actions[0].0, Action::Wait { ms: MAX_WAIT_MS });
    }
}
