//! The `browser` tool's arguments: a batch of actions, read leniently (the spellings models use)
//! into one canonical form, which `normalize` hands back so the prompt, the permission decision and
//! the run all see the same call.

use serde_json::{Map, Value, json};

/// Longest `wait`.
pub(crate) const MAX_WAIT_MS: u64 = 10_000;
/// Default and longest `wait_for` timeout.
pub(crate) const DEFAULT_WAIT_FOR_MS: u64 = 10_000;
pub(crate) const MAX_WAIT_FOR_MS: u64 = 60_000;
/// Most actions in one call.
const MAX_ACTIONS: usize = 40;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// An element ref from the latest snapshot (`e12`).
    Ref(String),
    /// A point in pixels of the latest screenshot.
    At(f64, f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

impl Button {
    pub(crate) fn cdp(self) -> &'static str {
        match self {
            Button::Left => "left",
            Button::Right => "right",
            Button::Middle => "middle",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptchaMethod {
    /// Free: wait for it to pass, click its checkbox once.
    Auto,
    /// A paid solving service.
    Solve,
    /// The user solves it in the window.
    Handoff,
}

impl CaptchaMethod {
    fn as_str(self) -> &'static str {
        match self {
            CaptchaMethod::Auto => "auto",
            CaptchaMethod::Solve => "solve",
            CaptchaMethod::Handoff => "handoff",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Navigate { url: String },
    Back,
    Forward,
    Reload,
    Snapshot { query: Option<String>, max: Option<usize> },
    Text { offset: usize },
    /// `save`: also a new .png file in the working directory.
    Screenshot { full_page: bool, target: Option<String>, save: Option<String> },
    Click { target: Target, button: Button, count: u32, modifiers: Vec<String> },
    Hover { target: Target },
    Type { text: String, target: Option<String> },
    Fill { target: String, value: String },
    Select { target: String, options: Vec<String> },
    Check { target: String, on: bool },
    Key { keys: String, repeat: u32 },
    Scroll { target: Option<String>, dir: Dir, amount: u32 },
    Upload { target: String, paths: Vec<String> },
    Tabs,
    NewTab { url: Option<String> },
    SwitchTab { tab: String },
    CloseTab { tab: Option<String> },
    Dialog { accept: bool, text: Option<String> },
    Downloads,
    Wait { ms: u64 },
    WaitFor { text: Option<String>, gone: Option<String>, url: Option<String>, timeout_ms: u64 },
    Captcha { method: CaptchaMethod, page_action: Option<String> },
    Handoff { message: String },
    Login { login: String, username: Option<String>, password: String },
    NewLogin { username: String, username_ref: Option<String>, password: String, confirm: Option<String>, name: Option<String> },
    /// The page's console messages and uncaught errors since the last read (`level`: the least
    /// shown, `debug`, `info`, `warning` or `error`; `all`: every one kept).
    Console { level: Option<String>, all: bool },
    /// The tab's requests since the last read, or (`id`) one request with its response body.
    Network(NetworkArgs),
    /// JavaScript in the page's own world; local development pages only.
    Evaluate { expression: String },
    /// The tab's viewport, touch and color scheme, until reset.
    Viewport(ViewportArgs),
}

/// `network`: a list (filtered by `url`, `status`, `resource`) or one request (`id`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkArgs {
    /// `r12`: that request, with its response body.
    pub id: Option<String>,
    /// Only requests whose address contains this (case ignored).
    pub url: Option<String>,
    /// `404`, `4xx`, `failed`, `errors` (400 and up, or failed), `pending`, `ok` (below 400).
    pub status: Option<String>,
    /// `document`, `script`, `stylesheet`, `image`, `font`, `fetch` (with `xhr`), `xhr`, `media`,
    /// `websocket`, `other`.
    pub resource: Option<String>,
    /// Every request kept for the tab, not only those since the last read.
    pub all: bool,
}

/// `viewport`: what to change (fields left out keep their value).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewportArgs {
    /// `mobile`, `tablet` or `desktop`.
    pub preset: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Device pixels per CSS pixel.
    pub scale: Option<f64>,
    pub mobile: Option<bool>,
    pub touch: Option<bool>,
    /// `light`, `dark`, or `none` (the system's).
    pub color_scheme: Option<String>,
    /// Back to the window's own size, no touch, the system's color scheme.
    pub reset: bool,
}

impl Action {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Action::Navigate { .. } => "navigate",
            Action::Back => "back",
            Action::Forward => "forward",
            Action::Reload => "reload",
            Action::Snapshot { .. } => "snapshot",
            Action::Text { .. } => "text",
            Action::Screenshot { .. } => "screenshot",
            Action::Click { .. } => "click",
            Action::Hover { .. } => "hover",
            Action::Type { .. } => "type",
            Action::Fill { .. } => "fill",
            Action::Select { .. } => "select",
            Action::Check { .. } => "check",
            Action::Key { .. } => "key",
            Action::Scroll { .. } => "scroll",
            Action::Upload { .. } => "upload",
            Action::Tabs => "tabs",
            Action::NewTab { .. } => "new_tab",
            Action::SwitchTab { .. } => "switch_tab",
            Action::CloseTab { .. } => "close_tab",
            Action::Dialog { .. } => "dialog",
            Action::Downloads => "downloads",
            Action::Wait { .. } => "wait",
            Action::WaitFor { .. } => "wait_for",
            Action::Captcha { .. } => "captcha",
            Action::Handoff { .. } => "handoff",
            Action::Login { .. } => "login",
            Action::NewLogin { .. } => "new_login",
            Action::Console { .. } => "console",
            Action::Network(_) => "network",
            Action::Evaluate { .. } => "evaluate",
            Action::Viewport(_) => "viewport",
        }
    }

    /// Whether the action only looks (allowed to `explore` agents, who browse read-only).
    pub(crate) fn reads_only(&self) -> bool {
        matches!(
            self,
            Action::Navigate { .. }
                | Action::Back
                | Action::Forward
                | Action::Reload
                | Action::Snapshot { .. }
                | Action::Text { .. }
                | Action::Screenshot { .. }
                | Action::Scroll { .. }
                | Action::Tabs
                | Action::NewTab { .. }
                | Action::SwitchTab { .. }
                | Action::CloseTab { .. }
                | Action::Downloads
                | Action::Wait { .. }
                | Action::WaitFor { .. }
                | Action::Console { .. }
                | Action::Network(_)
        )
    }

    /// Whether the page may change because of it (a settle wait follows).
    pub(crate) fn acts(&self) -> bool {
        !matches!(
            self,
            Action::Snapshot { .. }
                | Action::Text { .. }
                | Action::Screenshot { .. }
                | Action::Tabs
                | Action::Downloads
                | Action::Wait { .. }
                | Action::WaitFor { .. }
                | Action::Console { .. }
                | Action::Network(_)
        )
    }

    /// The URL it opens, for the permission's list of sites.
    pub(crate) fn opens(&self) -> Option<&str> {
        match self {
            Action::Navigate { url } => Some(url),
            Action::NewTab { url: Some(url) } => Some(url),
            _ => None,
        }
    }

    /// One short line for titles, prompts and results. Never contains a password.
    pub fn label(&self) -> String {
        let target = |t: &Target| match t {
            Target::Ref(r) => r.clone(),
            Target::At(x, y) => format!("({x:.0}, {y:.0})"),
        };
        match self {
            Action::Navigate { url } => format!("navigate {}", short(url, 80)),
            Action::Snapshot { query: Some(q), .. } => format!("snapshot \"{}\"", short(q, 30)),
            Action::Text { offset } if *offset > 0 => format!("text from {offset}"),
            Action::Screenshot { save: Some(p), .. } => format!("screenshot to {p}"),
            Action::Screenshot { full_page: true, .. } => "screenshot (full page)".to_owned(),
            Action::Screenshot { target: Some(r), .. } => format!("screenshot {r}"),
            Action::Click { target: t, button, count, .. } => {
                let what = match (button, count) {
                    (Button::Right, _) => "right-click",
                    (_, 2) => "double-click",
                    (Button::Middle, _) => "middle-click",
                    _ => "click",
                };
                format!("{what} {}", target(t))
            }
            Action::Hover { target: t } => format!("hover {}", target(t)),
            Action::Type { text, target: Some(r) } => format!("type \"{}\" into {r}", short(text, 40)),
            Action::Type { text, target: None } => format!("type \"{}\"", short(text, 40)),
            Action::Fill { target, value } => format!("fill {target} \"{}\"", short(value, 40)),
            Action::Select { target, options } => format!("select \"{}\" in {target}", short(&options.join("\", \""), 40)),
            Action::Check { target, on: true } => format!("check {target}"),
            Action::Check { target, on: false } => format!("uncheck {target}"),
            Action::Key { keys, repeat } if *repeat > 1 => format!("key {keys} ×{repeat}"),
            Action::Key { keys, .. } => format!("key {keys}"),
            Action::Scroll { target: Some(r), .. } => format!("scroll to {r}"),
            Action::Scroll { dir, amount, .. } => format!("scroll {} {amount}", format!("{dir:?}").to_lowercase()),
            Action::Upload { target, paths } => format!("upload {} to {target}", paths.join(", ")),
            Action::NewTab { url: Some(u) } => format!("new tab {}", short(u, 80)),
            Action::NewTab { url: None } => "new tab".to_owned(),
            Action::SwitchTab { tab } => format!("switch to {tab}"),
            Action::CloseTab { tab: Some(t) } => format!("close {t}"),
            Action::Dialog { accept: true, .. } => "accept the dialog".to_owned(),
            Action::Dialog { accept: false, .. } => "dismiss the dialog".to_owned(),
            Action::Wait { ms } => format!("wait {ms} ms"),
            Action::WaitFor { text: Some(t), .. } => format!("wait for \"{}\"", short(t, 40)),
            Action::WaitFor { gone: Some(t), .. } => format!("wait until \"{}\" is gone", short(t, 40)),
            Action::WaitFor { url: Some(u), .. } => format!("wait for the address {}", short(u, 60)),
            Action::Captcha { method: CaptchaMethod::Auto, .. } => "captcha (free)".to_owned(),
            Action::Captcha { method: CaptchaMethod::Solve, .. } => "captcha (paid solving service)".to_owned(),
            Action::Captcha { method: CaptchaMethod::Handoff, .. } => "captcha (you solve it)".to_owned(),
            Action::Handoff { message } => format!("hand-off: {}", short(message, 60)),
            Action::Login { login, .. } => format!("fill saved login \"{login}\""),
            Action::NewLogin { username, .. } => format!("new password for {}", short(username, 40)),
            Action::Console { level: Some(l), .. } => format!("console ({l} and up)"),
            Action::Console { all: true, .. } => "console (all kept)".to_owned(),
            Action::Network(n) => n.label(),
            Action::Evaluate { expression } => format!("evaluate {}", short(expression.trim(), 60)),
            Action::Viewport(v) => v.label(),
            other => other.name().to_owned(),
        }
    }

    fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("action".into(), json!(self.name()));
        let mut put = |k: &str, v: Value| {
            m.insert(k.into(), v);
        };
        let target = |t: &Target| match t {
            Target::Ref(r) => ("ref", json!(r)),
            Target::At(x, y) => ("at", json!([x, y])),
        };
        match self {
            Action::Navigate { url } => put("url", json!(url)),
            Action::Snapshot { query, max } => {
                if let Some(q) = query {
                    put("query", json!(q));
                }
                if let Some(n) = max {
                    put("max", json!(n));
                }
            }
            Action::Text { offset } => put("offset", json!(offset)),
            Action::Screenshot { full_page, target, save } => {
                put("full_page", json!(full_page));
                if let Some(p) = save {
                    put("save", json!(p));
                }
                if let Some(r) = target {
                    put("ref", json!(r));
                }
            }
            Action::Click { target: t, button, count, modifiers } => {
                let (k, v) = target(t);
                put(k, v);
                put("button", json!(button.cdp()));
                put("count", json!(count));
                if !modifiers.is_empty() {
                    put("modifiers", json!(modifiers));
                }
            }
            Action::Hover { target: t } => {
                let (k, v) = target(t);
                put(k, v);
            }
            Action::Type { text, target } => {
                put("text", json!(text));
                if let Some(r) = target {
                    put("ref", json!(r));
                }
            }
            Action::Fill { target, value } => {
                put("ref", json!(target));
                put("value", json!(value));
            }
            Action::Select { target, options } => {
                put("ref", json!(target));
                put("options", json!(options));
            }
            Action::Check { target, on } => {
                put("ref", json!(target));
                put("on", json!(on));
            }
            Action::Key { keys, repeat } => {
                put("keys", json!(keys));
                put("repeat", json!(repeat));
            }
            Action::Scroll { target, dir, amount } => {
                if let Some(r) = target {
                    put("ref", json!(r));
                }
                put("direction", json!(format!("{dir:?}").to_lowercase()));
                put("amount", json!(amount));
            }
            Action::Upload { target, paths } => {
                put("ref", json!(target));
                put("paths", json!(paths));
            }
            Action::NewTab { url } => {
                if let Some(u) = url {
                    put("url", json!(u));
                }
            }
            Action::SwitchTab { tab } => put("tab", json!(tab)),
            Action::CloseTab { tab } => {
                if let Some(t) = tab {
                    put("tab", json!(t));
                }
            }
            Action::Dialog { accept, text } => {
                put("accept", json!(accept));
                if let Some(t) = text {
                    put("text", json!(t));
                }
            }
            Action::Wait { ms } => put("ms", json!(ms)),
            Action::WaitFor { text, gone, url, timeout_ms } => {
                if let Some(t) = text {
                    put("text", json!(t));
                }
                if let Some(t) = gone {
                    put("gone", json!(t));
                }
                if let Some(u) = url {
                    put("url", json!(u));
                }
                put("timeout_ms", json!(timeout_ms));
            }
            Action::Captcha { method, page_action } => {
                put("method", json!(method.as_str()));
                if let Some(a) = page_action {
                    put("page_action", json!(a));
                }
            }
            Action::Handoff { message } => put("message", json!(message)),
            Action::Login { login, username, password } => {
                put("login", json!(login));
                if let Some(u) = username {
                    put("username", json!(u));
                }
                put("password", json!(password));
            }
            Action::NewLogin { username, username_ref, password, confirm, name } => {
                put("username", json!(username));
                if let Some(r) = username_ref {
                    put("username_ref", json!(r));
                }
                put("password", json!(password));
                if let Some(r) = confirm {
                    put("confirm", json!(r));
                }
                if let Some(n) = name {
                    put("name", json!(n));
                }
            }
            Action::Console { level, all } => {
                if let Some(l) = level {
                    put("level", json!(l));
                }
                if *all {
                    put("all", json!(true));
                }
            }
            Action::Network(n) => {
                for (k, v) in [("id", &n.id), ("url", &n.url), ("status", &n.status), ("resource", &n.resource)] {
                    if let Some(v) = v {
                        put(k, json!(v));
                    }
                }
                if n.all {
                    put("all", json!(true));
                }
            }
            Action::Evaluate { expression } => put("expression", json!(expression)),
            Action::Viewport(v) => {
                if let Some(p) = &v.preset {
                    put("preset", json!(p));
                }
                if let Some(w) = v.width {
                    put("width", json!(w));
                }
                if let Some(h) = v.height {
                    put("height", json!(h));
                }
                if let Some(x) = v.scale {
                    put("scale", json!(x));
                }
                if let Some(b) = v.mobile {
                    put("mobile", json!(b));
                }
                if let Some(b) = v.touch {
                    put("touch", json!(b));
                }
                if let Some(c) = &v.color_scheme {
                    put("color_scheme", json!(c));
                }
                if v.reset {
                    put("reset", json!(true));
                }
            }
            Action::Back | Action::Forward | Action::Reload | Action::Tabs | Action::Downloads => {}
        }
        Value::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    /// One of the session's tabs (`t2`); the current one when absent.
    pub tab: Option<String>,
    /// A throwaway context without the shared profile's logins.
    pub private: bool,
    pub actions: Vec<Action>,
    /// End with the page's element tree.
    pub snapshot: bool,
    /// End with a screenshot.
    pub screenshot: bool,
}

impl Batch {
    pub(crate) fn to_json(&self) -> Value {
        let mut v = json!({
            "actions": self.actions.iter().map(Action::to_json).collect::<Vec<_>>(),
            "snapshot": self.snapshot,
            "screenshot": self.screenshot,
        });
        if let Some(t) = &self.tab {
            v["tab"] = json!(t);
        }
        if self.private {
            v["private"] = json!(true);
        }
        v
    }

    /// Whether every action only looks.
    pub(crate) fn reads_only(&self) -> bool {
        self.actions.iter().all(Action::reads_only)
    }

    pub(crate) fn has(&self, f: impl Fn(&Action) -> bool) -> bool {
        self.actions.iter().any(f)
    }

    /// Whether the user must take part (a hand-off).
    pub fn needs_user(&self) -> bool {
        self.has(|a| matches!(a, Action::Handoff { .. } | Action::Captcha { method: CaptchaMethod::Handoff, .. }))
    }

    /// Whether the call spends money (a paid captcha solve).
    pub fn pays(&self) -> bool {
        self.has(|a| matches!(a, Action::Captcha { method: CaptchaMethod::Solve, .. }))
    }

    /// Whether the call types a saved or new password.
    pub fn uses_login(&self) -> bool {
        self.has(|a| matches!(a, Action::Login { .. } | Action::NewLogin { .. }))
    }

    /// Files its screenshots are saved to.
    pub fn saves(&self) -> Vec<&str> {
        self.actions.iter().filter_map(|a| if let Action::Screenshot { save: Some(p), .. } = a { Some(p.as_str()) } else { None }).collect()
    }

    pub fn uploads(&self) -> Vec<&str> {
        self.actions
            .iter()
            .flat_map(|a| match a {
                Action::Upload { paths, .. } => paths.iter().map(String::as_str).collect(),
                _ => Vec::new(),
            })
            .collect()
    }
}

impl NetworkArgs {
    fn label(&self) -> String {
        if let Some(id) = &self.id {
            return format!("network {id}");
        }
        let mut parts = vec!["network".to_owned()];
        if let Some(u) = &self.url {
            parts.push(format!("\"{}\"", short(u, 40)));
        }
        parts.extend(self.status.iter().cloned());
        parts.extend(self.resource.iter().cloned());
        if self.all {
            parts.push("(all kept)".to_owned());
        }
        parts.join(" ")
    }
}

impl ViewportArgs {
    fn label(&self) -> String {
        if self.reset {
            return "reset the viewport".to_owned();
        }
        let mut parts: Vec<String> = Vec::new();
        if let Some(p) = &self.preset {
            parts.push(p.clone());
        }
        match (self.width, self.height) {
            (Some(w), Some(h)) => parts.push(format!("{w}×{h}")),
            (Some(w), None) => parts.push(format!("{w} wide")),
            (None, Some(h)) => parts.push(format!("{h} high")),
            (None, None) => {}
        }
        if let Some(x) = self.scale {
            parts.push(format!("@{x}x"));
        }
        if let Some(m) = self.mobile {
            parts.push(if m { "mobile" } else { "not mobile" }.to_owned());
        }
        if let Some(t) = self.touch {
            parts.push(if t { "touch" } else { "no touch" }.to_owned());
        }
        if let Some(c) = &self.color_scheme {
            parts.push(if c == "none" { "system colors".to_owned() } else { c.clone() });
        }
        parts.dedup();
        format!("viewport {}", parts.join(", "))
    }
}

pub(crate) fn short(s: &str, max: usize) -> String {
    let one_line = s.replace(['\n', '\r'], " ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    let cut: String = one_line.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// Like [`short`], keeping line breaks.
pub(crate) fn short_keep_lines(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}

fn str_of(m: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match m.get(*k) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    })
}

fn num_of(m: &Map<String, Value>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| match m.get(*k) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    })
}

fn bool_of(m: &Map<String, Value>, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|k| match m.get(*k) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Some(true),
            "false" | "no" | "off" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

/// `e12`, `E12`, `[e12]`, `12` → `e12`.
fn normalize_ref(r: &str) -> Result<String, String> {
    let t = r.trim().trim_matches(['[', ']']).trim();
    let digits = t.strip_prefix(['e', 'E']).unwrap_or(t);
    if let Ok(n) = digits.parse::<u64>()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        return Ok(format!("e{n}"));
    }
    Err(format!("Error: `{r}` is not an element ref: use one from the latest snapshot, like e12."))
}

fn ref_of(m: &Map<String, Value>, keys: &[&str]) -> Result<Option<String>, String> {
    match str_of(m, keys) {
        Some(r) => normalize_ref(&r).map(Some),
        None => Ok(None),
    }
}

fn need_ref(m: &Map<String, Value>, keys: &[&str], action: &str) -> Result<String, String> {
    ref_of(m, keys)?.ok_or_else(|| format!("Error: `{action}` needs `ref`, an element from the latest snapshot (e12)."))
}

fn point_of(m: &Map<String, Value>) -> Option<(f64, f64)> {
    for k in ["at", "coordinate", "coordinates", "point", "position"] {
        if let Some(Value::Array(a)) = m.get(k)
            && a.len() == 2
            && let (Some(x), Some(y)) = (a[0].as_f64(), a[1].as_f64())
        {
            return Some((x, y));
        }
    }
    match (num_of(m, &["x"]), num_of(m, &["y"])) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    }
}

fn target_of(m: &Map<String, Value>, action: &str) -> Result<Target, String> {
    if let Some(r) = ref_of(m, &["ref", "element", "target"])? {
        return Ok(Target::Ref(r));
    }
    point_of(m)
        .map(|(x, y)| Target::At(x, y))
        .ok_or_else(|| format!("Error: `{action}` needs `ref` (an element from the latest snapshot) or `at` ([x, y] in pixels of the latest screenshot)."))
}

/// `example.com/x` → `https://example.com/x`; `about:blank` stays. Other schemes are kept, to be
/// refused with a clear message by the URL rules.
pub(crate) fn normalize_url(raw: &str) -> String {
    let u = raw.trim();
    if u.contains("://") || u.starts_with("about:") || u.starts_with("data:") || u.starts_with("javascript:") || u.starts_with("file:") {
        return u.to_owned();
    }
    if u.starts_with("localhost") || u.starts_with("127.") || u.starts_with("[::1]") {
        return format!("http://{u}");
    }
    format!("https://{u}")
}

fn parse_action(v: &Value) -> Result<Action, String> {
    let m = match v {
        Value::Object(m) => m,
        Value::String(s) => {
            let mut m = Map::new();
            m.insert("action".into(), json!(s));
            return parse_action(&Value::Object(m));
        }
        _ => return Err("Error: each action is an object like {\"action\": \"click\", \"ref\": \"e3\"}.".into()),
    };
    let name = str_of(m, &["action", "type", "kind", "name"]).unwrap_or_default().trim().to_ascii_lowercase().replace(['-', ' '], "_");
    let a = match name.as_str() {
        "navigate" | "goto" | "go_to" | "open" | "visit" | "go" | "url" | "load" => {
            let url = str_of(m, &["url", "href", "address", "to"]).ok_or("Error: `navigate` needs `url`.")?;
            Action::Navigate { url: normalize_url(&url) }
        }
        "back" | "go_back" => Action::Back,
        "forward" | "go_forward" => Action::Forward,
        "reload" | "refresh" => Action::Reload,
        "snapshot" | "elements" | "tree" | "accessibility" | "dom" | "look" => Action::Snapshot {
            query: str_of(m, &["query", "filter", "search"]).filter(|q| !q.trim().is_empty()),
            max: num_of(m, &["max", "limit"]).map(|n| n.clamp(1.0, 2000.0) as usize),
        },
        "text" | "read" | "get_text" | "page_text" | "content" | "markdown" => {
            Action::Text { offset: num_of(m, &["offset", "start", "from"]).map_or(0, |n| n.max(0.0) as usize) }
        }
        "screenshot" | "capture" | "see" => Action::Screenshot {
            full_page: bool_of(m, &["full_page", "fullpage", "full"]).unwrap_or(false),
            target: ref_of(m, &["ref", "element"])?,
            save: str_of(m, &["save", "path", "save_to", "save_as", "file", "filename", "output"]).filter(|p| !p.trim().is_empty()),
        },
        "click" | "left_click" | "tap" | "press_button" | "double_click" | "right_click" | "middle_click" => {
            let target = target_of(m, "click")?;
            let button = match (name.as_str(), str_of(m, &["button"]).map(|b| b.to_ascii_lowercase()).as_deref()) {
                ("right_click", _) | (_, Some("right")) => Button::Right,
                ("middle_click", _) | (_, Some("middle")) => Button::Middle,
                _ => Button::Left,
            };
            let count = if name == "double_click" { 2 } else { num_of(m, &["count", "clicks", "click_count"]).map_or(1, |n| n.clamp(1.0, 3.0) as u32) };
            let modifiers = match m.get("modifiers") {
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(|s| s.to_ascii_lowercase()).collect(),
                Some(Value::String(s)) => s.split(['+', ',', ' ']).filter(|p| !p.is_empty()).map(|s| s.to_ascii_lowercase()).collect(),
                _ => Vec::new(),
            };
            Action::Click { target, button, count, modifiers }
        }
        "hover" | "move" | "mouse_move" => Action::Hover { target: target_of(m, "hover")? },
        "type" | "type_text" | "input" | "write" | "enter_text" => Action::Type {
            text: str_of(m, &["text", "value", "content"]).ok_or("Error: `type` needs `text`.")?,
            target: ref_of(m, &["ref", "element", "target"])?,
        },
        "fill" | "set_value" | "set" | "fill_field" | "clear" => Action::Fill {
            target: need_ref(m, &["ref", "element", "target"], "fill")?,
            value: if name == "clear" { String::new() } else { str_of(m, &["value", "text"]).ok_or("Error: `fill` needs `value`.")? },
        },
        "select" | "select_option" | "choose" => {
            let options = match m.get("options").or_else(|| m.get("values")) {
                Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_owned).or_else(|| v.as_f64().map(|n| n.to_string()))).collect(),
                _ => str_of(m, &["option", "value", "label", "text"]).into_iter().collect::<Vec<_>>(),
            };
            if options.is_empty() {
                return Err("Error: `select` needs `option` (its label or value) or `options`.".into());
            }
            Action::Select { target: need_ref(m, &["ref", "element", "target"], "select")?, options }
        }
        "check" | "uncheck" | "toggle" | "set_checked" => Action::Check {
            target: need_ref(m, &["ref", "element", "target"], "check")?,
            on: if name == "uncheck" { false } else { bool_of(m, &["on", "checked", "value", "state"]).unwrap_or(true) },
        },
        "key" | "keys" | "press" | "press_key" | "keypress" | "hotkey" | "shortcut" => Action::Key {
            keys: str_of(m, &["keys", "key", "text", "combo"]).ok_or("Error: `key` needs `keys`, e.g. \"enter\" or \"ctrl+a\".")?,
            repeat: num_of(m, &["repeat", "times", "count"]).map_or(1, |n| n.clamp(1.0, 50.0) as u32),
        },
        "scroll" | "scroll_down" | "scroll_up" | "scroll_to" | "scroll_into_view" => {
            let dir = match str_of(m, &["direction", "dir"]).map(|d| d.to_ascii_lowercase()).as_deref() {
                Some("up") => Dir::Up,
                Some("left") => Dir::Left,
                Some("right") => Dir::Right,
                Some("down") => Dir::Down,
                _ if name == "scroll_up" => Dir::Up,
                _ => Dir::Down,
            };
            Action::Scroll { target: ref_of(m, &["ref", "element", "target"])?, dir, amount: num_of(m, &["amount", "notches", "pages"]).map_or(5, |n| n.clamp(1.0, 50.0) as u32) }
        }
        "upload" | "upload_file" | "set_files" => {
            let paths = match m.get("paths").or_else(|| m.get("files")) {
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
                _ => str_of(m, &["path", "file"]).into_iter().collect::<Vec<_>>(),
            };
            if paths.is_empty() {
                return Err("Error: `upload` needs `paths`, the files to give the file field.".into());
            }
            Action::Upload { target: need_ref(m, &["ref", "element", "target"], "upload")?, paths }
        }
        "tabs" | "list_tabs" => Action::Tabs,
        "new_tab" | "open_tab" | "tab_new" => Action::NewTab { url: str_of(m, &["url", "href"]).map(|u| normalize_url(&u)) },
        "switch_tab" | "select_tab" | "tab" | "focus_tab" => Action::SwitchTab {
            tab: str_of(m, &["tab", "id", "tab_id"]).map(|t| normalize_tab(&t)).ok_or("Error: `switch_tab` needs `tab` (t1, t2… from `tabs`).")?,
        },
        "close_tab" | "close" | "tab_close" => Action::CloseTab { tab: str_of(m, &["tab", "id", "tab_id"]).map(|t| normalize_tab(&t)) },
        "dialog" | "handle_dialog" | "accept" | "dismiss" | "alert" => Action::Dialog {
            accept: if name == "dismiss" { false } else { bool_of(m, &["accept", "ok"]).unwrap_or(true) },
            text: str_of(m, &["text", "prompt", "value"]),
        },
        "downloads" | "list_downloads" => Action::Downloads,
        "wait" | "sleep" | "pause" => {
            let ms = num_of(m, &["ms", "milliseconds"]).or_else(|| num_of(m, &["seconds", "s", "secs"]).map(|s| s * 1000.0)).unwrap_or(1000.0);
            Action::Wait { ms: (ms.max(0.0) as u64).min(MAX_WAIT_MS) }
        }
        "wait_for" | "wait_until" | "wait_for_text" | "wait_for_url" => {
            let text = str_of(m, &["text", "element", "appears"]).filter(|s| !s.is_empty());
            let gone = str_of(m, &["gone", "disappears", "text_gone"]).filter(|s| !s.is_empty());
            let url = str_of(m, &["url", "address"]).filter(|s| !s.is_empty());
            if text.is_none() && gone.is_none() && url.is_none() {
                return Err("Error: `wait_for` needs `text` (until it appears), `gone` (until it disappears) or `url` (until the address contains it).".into());
            }
            let timeout_ms = num_of(m, &["timeout_ms", "timeout"]).map_or(DEFAULT_WAIT_FOR_MS, |n| (n.max(0.0) as u64).min(MAX_WAIT_FOR_MS));
            Action::WaitFor { text, gone, url, timeout_ms }
        }
        "captcha" | "solve_captcha" | "challenge" => {
            let method = match str_of(m, &["method", "how", "mode"]).map(|s| s.to_ascii_lowercase()).as_deref() {
                None | Some("auto" | "free" | "click" | "wait" | "pass") => CaptchaMethod::Auto,
                Some("solve" | "service" | "paid" | "solver" | "2captcha" | "capmonster") => CaptchaMethod::Solve,
                Some("handoff" | "hand_off" | "hand-off" | "user" | "manual" | "human") => CaptchaMethod::Handoff,
                Some(other) => return Err(format!("Error: captcha `method` is auto (free), solve (paid service) or handoff (the user), not `{other}`.")),
            };
            Action::Captcha { method, page_action: str_of(m, &["page_action", "recaptcha_action"]) }
        }
        "handoff" | "hand_off" | "ask_user" | "user" | "takeover" => Action::Handoff {
            message: str_of(m, &["message", "text", "reason", "what"]).unwrap_or_else(|| "Do what the page needs, then press Done.".to_owned()),
        },
        "login" | "fill_login" | "sign_in" | "use_login" => Action::Login {
            login: str_of(m, &["login", "name", "saved"]).ok_or(LOGIN_NEEDS)?,
            username: ref_of(m, &["username", "username_ref", "user"])?,
            password: ref_of(m, &["password", "password_ref", "ref"])?.ok_or(LOGIN_NEEDS)?,
        },
        "new_login" | "create_login" | "new_password" | "signup" | "sign_up" => Action::NewLogin {
            username: str_of(m, &["username", "email", "user"])
                .filter(|u| !u.trim().strip_prefix('e').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())))
                .ok_or("Error: `new_login` needs `username`, the account's name or email itself (it is saved with the password); the ref of its field goes in `username_ref`.")?,
            username_ref: ref_of(m, &["username_ref", "username_field"])?,
            password: need_ref(m, &["password", "password_ref", "ref"], "new_login")?,
            confirm: ref_of(m, &["confirm", "confirm_ref", "repeat"])?,
            name: str_of(m, &["name", "login"]),
        },
        "console" | "console_logs" | "logs" | "console_messages" | "errors" | "read_console" => {
            let given = str_of(m, &["level", "min_level", "severity"]).map(|l| l.trim().to_ascii_lowercase()).filter(|l| !l.is_empty());
            let level = match given.as_deref().or((name == "errors").then_some("error")) {
                None | Some("debug" | "verbose" | "all" | "any") => None,
                Some("log" | "info" | "information") => Some("info".to_owned()),
                Some("warn" | "warning" | "warnings") => Some("warning".to_owned()),
                Some("error" | "errors" | "err") => Some("error".to_owned()),
                Some(other) => return Err(format!("Error: console `level` is debug, info, warning or error, not `{other}`.")),
            };
            Action::Console { level, all: bool_of(m, &["all", "history", "everything"]).unwrap_or(false) }
        }
        "network" | "requests" | "network_requests" | "net" | "request" | "response" => {
            let id = match str_of(m, &["id", "request", "request_id", "ref"]) {
                Some(raw) => Some(normalize_request_id(&raw)?),
                None => None,
            };
            let status = match str_of(m, &["status", "status_code", "code"]) {
                Some(raw) => Some(normalize_status(&raw)?),
                None => None,
            };
            // `type` names the action when `action` is absent.
            let resource_keys: &[&str] = if m.contains_key("action") { &["resource", "resource_type", "type"] } else { &["resource", "resource_type"] };
            let resource = match str_of(m, resource_keys) {
                Some(raw) => Some(normalize_resource(&raw)?),
                None => None,
            };
            Action::Network(NetworkArgs {
                id,
                url: str_of(m, &["url", "filter", "match", "contains"]).map(|u| u.trim().to_owned()).filter(|u| !u.is_empty()),
                status,
                resource,
                all: bool_of(m, &["all", "history", "everything"]).unwrap_or(false),
            })
        }
        "evaluate" | "eval" | "js" | "javascript" | "run_js" | "execute" | "exec" | "script" | "run_script" => {
            let expression = str_of(m, &["expression", "script", "code", "js", "javascript", "expr", "function", "source"]).unwrap_or_default();
            if expression.trim().is_empty() {
                return Err("Error: `evaluate` needs `expression`, the JavaScript to run (its value comes back as JSON; top-level await works).".into());
            }
            if expression.chars().count() > MAX_EXPRESSION {
                return Err(format!("Error: `expression` is longer than {MAX_EXPRESSION} characters."));
            }
            Action::Evaluate { expression }
        }
        "viewport" | "set_viewport" | "resize" | "emulate" | "emulation" | "device" | "set_device" | "color_scheme" | "dark_mode" => Action::Viewport(viewport_of(m, &name)?),
        "" => return Err("Error: each action needs `action`.".into()),
        other => {
            return Err(format!(
                "Error: unknown browser action `{other}`. Actions: navigate, back, forward, reload, snapshot, text, screenshot, click, hover, type, fill, select, check, key, scroll, upload, tabs, new_tab, switch_tab, close_tab, dialog, downloads, wait, wait_for, captcha, handoff, login, new_login, console, network, evaluate, viewport. guide: true explains each."
            ));
        }
    };
    Ok(a)
}

/// Longest `evaluate` expression.
const MAX_EXPRESSION: usize = 20_000;

/// `12`, `R12`, `[r12]` → `r12`.
fn normalize_request_id(raw: &str) -> Result<String, String> {
    let t = raw.trim().trim_matches(['[', ']']).trim().to_ascii_lowercase();
    let digits = t.strip_prefix('r').unwrap_or(&t);
    match digits.parse::<u64>() {
        Ok(n) if digits.chars().all(|c| c.is_ascii_digit()) => Ok(format!("r{n}")),
        _ => Err(format!("Error: `{raw}` is not a request id: use one from `network`, like r12.")),
    }
}

/// `404`, `4xx`, `failed`, `errors`, `pending`, `ok`.
fn normalize_status(raw: &str) -> Result<String, String> {
    let t = raw.trim().to_ascii_lowercase();
    let ok = match t.as_str() {
        "failed" | "fail" | "failure" | "failures" => return Ok("failed".into()),
        "error" | "errors" | "bad" => return Ok("errors".into()),
        "pending" | "waiting" | "unfinished" => return Ok("pending".into()),
        "ok" | "success" | "succeeded" | "good" => return Ok("ok".into()),
        s if s.len() == 3 && s.chars().all(|c| c.is_ascii_digit()) => true,
        s if s.len() == 3 && s.as_bytes()[0].is_ascii_digit() && &s[1..] == "xx" => true,
        _ => false,
    };
    if ok { Ok(t) } else { Err(format!("Error: network `status` is a code (404), a class (4xx), failed, errors, pending or ok, not `{raw}`.")) }
}

fn normalize_resource(raw: &str) -> Result<String, String> {
    let t = raw.trim().to_ascii_lowercase();
    let r = match t.as_str() {
        "document" | "doc" | "page" | "html" => "document",
        "script" | "js" | "scripts" => "script",
        "stylesheet" | "css" | "style" | "styles" => "stylesheet",
        "image" | "img" | "images" => "image",
        "font" | "fonts" => "font",
        "fetch" | "api" | "ajax" => "fetch",
        "xhr" => "xhr",
        "media" | "video" | "audio" => "media",
        "websocket" | "ws" | "socket" => "websocket",
        "other" => "other",
        _ => return Err(format!("Error: network `resource` is document, script, stylesheet, image, font, fetch, xhr, media, websocket or other, not `{raw}`.")),
    };
    Ok(r.to_owned())
}

fn viewport_of(m: &Map<String, Value>, name: &str) -> Result<ViewportArgs, String> {
    let mut v = ViewportArgs::default();
    match str_of(m, &["preset", "device", "size"]).map(|p| p.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") => {}
        Some("mobile" | "phone" | "iphone" | "android" | "smartphone") => v.preset = Some("mobile".into()),
        Some("tablet" | "ipad") => v.preset = Some("tablet".into()),
        Some("desktop" | "laptop" | "pc") => v.preset = Some("desktop".into()),
        Some("reset" | "default" | "none" | "off" | "clear" | "window") => v.reset = true,
        Some(other) => match other.split_once(['x', '×', '*']) {
            // "390x844"
            Some((w, h)) if w.trim().parse::<u32>().is_ok() && h.trim().parse::<u32>().is_ok() => {
                v.width = w.trim().parse().ok();
                v.height = h.trim().parse().ok();
            }
            _ => return Err(format!("Error: viewport `preset` is mobile, tablet or desktop (or give width and height), not `{other}`.")),
        },
    }
    if let Some(w) = num_of(m, &["width", "w"]) {
        v.width = Some(w.clamp(200.0, 4000.0) as u32);
    }
    if let Some(h) = num_of(m, &["height", "h"]) {
        v.height = Some(h.clamp(200.0, 4000.0) as u32);
    }
    v.width = v.width.map(|w| w.clamp(200, 4000));
    v.height = v.height.map(|h| h.clamp(200, 4000));
    v.scale = num_of(m, &["scale", "device_scale", "device_scale_factor", "dpr", "pixel_ratio", "device_pixel_ratio"]).map(|x| (x.clamp(0.5, 4.0) * 100.0).round() / 100.0);
    v.mobile = bool_of(m, &["mobile", "is_mobile"]);
    v.touch = bool_of(m, &["touch", "has_touch"]);
    let scheme = str_of(m, &["color_scheme", "colour_scheme", "scheme", "theme", "prefers_color_scheme", "mode"]).or_else(|| (name == "dark_mode").then(|| if bool_of(m, &["on", "enabled", "value"]).unwrap_or(true) { "dark".to_owned() } else { "light".to_owned() }));
    v.color_scheme = match scheme.map(|c| c.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") => None,
        Some("dark") => Some("dark".into()),
        Some("light") => Some("light".into()),
        Some("none" | "system" | "default" | "auto" | "reset" | "no-preference" | "no_preference") => Some("none".into()),
        Some(other) => return Err(format!("Error: `color_scheme` is light, dark or none (the system's), not `{other}`.")),
    };
    if bool_of(m, &["reset", "clear"]).unwrap_or(false) {
        v.reset = true;
    }
    if v == ViewportArgs::default() {
        return Err("Error: `viewport` needs a preset (mobile, tablet, desktop), width and height, scale, touch, color_scheme (light, dark, none) or reset.".into());
    }
    if v.reset && (v.preset.is_some() || v.width.is_some() || v.height.is_some() || v.scale.is_some() || v.mobile.is_some() || v.touch.is_some() || v.color_scheme.is_some()) {
        return Err("Error: `reset` goes alone: reset first, then set what you need in a second viewport action.".into());
    }
    Ok(v)
}

/// `2`, `T2`, `tab2` → `t2`.
fn normalize_tab(t: &str) -> String {
    let s = t.trim().to_ascii_lowercase();
    let digits = s.trim_start_matches("tab").trim_start_matches('t').trim();
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) { format!("t{digits}") } else { s }
}

/// `guide: true`: the call only asks how the tool works; nothing else in it is done.
pub(crate) fn asks_guide(input: &Value) -> bool {
    input.as_object().and_then(|m| bool_of(m, &["guide"])).unwrap_or(false)
}

pub fn parse(input: &Value) -> Result<Batch, String> {
    let Value::Object(m) = input else {
        return Err("Error: the browser input must be a JSON object with `actions`.".into());
    };
    let actions: Vec<Action> = match m.get("actions").or_else(|| m.get("steps")) {
        Some(Value::Array(list)) => list.iter().map(parse_action).collect::<Result<_, _>>()?,
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Array(list)) => list.iter().map(parse_action).collect::<Result<_, _>>()?,
            _ => return Err("Error: `actions` is a list of objects.".into()),
        },
        Some(Value::Object(_)) => vec![parse_action(&m["actions"])?],
        Some(_) => return Err("Error: `actions` is a list of objects.".into()),
        // One action at the top level: {"action": "navigate", "url": "..."}.
        None if m.contains_key("action") => vec![parse_action(input)?],
        None if m.contains_key("url") => vec![Action::Navigate { url: normalize_url(&str_of(m, &["url"]).unwrap_or_default()) }],
        None => Vec::new(),
    };
    if actions.len() > MAX_ACTIONS {
        return Err(format!("Error: at most {MAX_ACTIONS} actions per call."));
    }
    let tab = str_of(m, &["tab", "tab_id"]).map(|t| normalize_tab(&t));
    let private = bool_of(m, &["private", "incognito"]).unwrap_or(false);
    let screenshot = bool_of(m, &["screenshot"]).unwrap_or(false);
    // A call whose last step already shows the page needs no snapshot after it.
    let shows = matches!(
        actions.last(),
        Some(Action::Snapshot { .. } | Action::Text { .. } | Action::Tabs | Action::Downloads | Action::Console { .. } | Action::Network(_) | Action::Evaluate { .. })
    );
    let snapshot = bool_of(m, &["snapshot", "elements"]).unwrap_or(!shows && !screenshot_only(&actions, screenshot));
    Ok(Batch { tab, private, actions, snapshot, screenshot })
}

/// A call that only asks for a screenshot (of the page as it is) needs no element tree.
const LOGIN_NEEDS: &str = "Error: `login` needs `login` (the name of a saved login) and `password` (the ref of the password field in the latest snapshot), plus `username` (that field's ref) when the page asks for it. An unknown name is answered with the ones saved for this site.";

fn screenshot_only(actions: &[Action], screenshot: bool) -> bool {
    (actions.is_empty() && screenshot) || matches!(actions, [Action::Screenshot { .. }])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_spellings_into_one_form() {
        let b = parse(&json!({"actions": [
            {"action": "goto", "url": "example.com/signup"},
            {"action": "fill", "ref": "[E04]", "value": "me@example.com"},
            {"type": "left_click", "element": "9"},
            {"action": "press", "key": "Enter"},
            {"action": "wait", "seconds": 30},
            {"action": "captcha"},
            {"action": "captcha", "method": "paid"},
        ]}))
        .unwrap();
        assert_eq!(b.actions[0], Action::Navigate { url: "https://example.com/signup".into() });
        assert_eq!(b.actions[1], Action::Fill { target: "e4".into(), value: "me@example.com".into() });
        assert_eq!(b.actions[2], Action::Click { target: Target::Ref("e9".into()), button: Button::Left, count: 1, modifiers: vec![] });
        assert_eq!(b.actions[3], Action::Key { keys: "Enter".into(), repeat: 1 });
        assert_eq!(b.actions[4], Action::Wait { ms: MAX_WAIT_MS });
        assert_eq!(b.actions[5], Action::Captcha { method: CaptchaMethod::Auto, page_action: None });
        assert!(b.pays() && !b.needs_user() && b.snapshot && !b.screenshot);
        // The canonical form reads back to itself.
        let again = parse(&b.to_json()).unwrap();
        assert_eq!(again, b);
        assert_eq!(parse(&again.to_json()).unwrap().to_json(), b.to_json());
    }

    #[test]
    fn single_actions_tabs_and_defaults() {
        let b = parse(&json!({"action": "navigate", "url": "localhost:5173"})).unwrap();
        assert_eq!(b.actions, vec![Action::Navigate { url: "http://localhost:5173".into() }]);
        let b = parse(&json!({"url": "https://a.test/"})).unwrap();
        assert_eq!(b.actions.len(), 1);
        let b = parse(&json!({"tab": "2", "actions": [{"action": "snapshot", "query": "Save"}]})).unwrap();
        assert_eq!(b.tab.as_deref(), Some("t2"));
        assert!(!b.snapshot, "a call ending in a snapshot needs no second one");
        let b = parse(&json!({"actions": [{"action": "screenshot"}]})).unwrap();
        assert!(!b.snapshot);
        let b = parse(&json!({"actions": [{"action": "screenshot", "path": "shots/a.png"}]})).unwrap();
        assert_eq!((b.saves(), b.to_json()["actions"][0]["save"].as_str()), (vec!["shots/a.png"], Some("shots/a.png")));
        for a in [json!({"action": "login"}), json!({"action": "login", "login": "x.com"})] {
            assert!(parse(&json!({"actions": [a]})).unwrap_err().contains("the ref of the password field"));
        }
        let b = parse(&json!({"screenshot": true})).unwrap();
        assert!(b.actions.is_empty() && !b.snapshot && b.screenshot);
        let b = parse(&json!({"actions": [{"action": "handoff", "message": "type the code from your phone"}]})).unwrap();
        assert!(b.needs_user());
        let b = parse(&json!({"actions": [{"action": "login", "login": "github", "username": "e3", "password": "e4"}]})).unwrap();
        assert!(b.uses_login());
        assert_eq!(b.actions[0].label(), "fill saved login \"github\"");
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        assert!(parse(&json!({"actions": [{"action": "fly"}]})).unwrap_err().contains("unknown browser action"));
        assert!(parse(&json!({"actions": [{"action": "click"}]})).unwrap_err().contains("needs `ref`"));
        assert!(parse(&json!({"actions": [{"action": "fill", "ref": "e1"}]})).unwrap_err().contains("needs `value`"));
        assert!(parse(&json!({"actions": [{"action": "click", "ref": "save"}]})).unwrap_err().contains("not an element ref"));
        assert!(parse(&json!({"actions": [{"action": "captcha", "method": "magic"}]})).is_err());
        assert!(parse(&json!({"actions": [{"action": "wait_for"}]})).is_err());
        assert!(parse(&json!("x")).is_err());
    }

    #[test]
    fn web_development_actions() {
        let b = parse(&json!({"actions": [
            {"action": "console"},
            {"action": "errors"},
            {"action": "console", "level": "warn", "all": "yes"},
            {"action": "network", "url": " /api/ ", "status": "4XX", "type": "XHR"},
            {"action": "network", "id": "12"},
            {"action": "eval", "code": "await fetch('/api').then(r => r.status)"},
            {"action": "viewport", "preset": "iPhone", "color_scheme": "Dark"},
            {"action": "resize", "size": "1024x768", "scale": 9},
            {"action": "viewport", "reset": true},
            {"action": "dark_mode"},
        ]}))
        .unwrap();
        assert_eq!(b.actions[0], Action::Console { level: None, all: false });
        assert_eq!(b.actions[1], Action::Console { level: Some("error".into()), all: false });
        assert_eq!(b.actions[2], Action::Console { level: Some("warning".into()), all: true });
        assert_eq!(b.actions[3], Action::Network(NetworkArgs { url: Some("/api/".into()), status: Some("4xx".into()), resource: Some("xhr".into()), ..Default::default() }));
        assert_eq!(b.actions[4], Action::Network(NetworkArgs { id: Some("r12".into()), ..Default::default() }));
        assert!(matches!(&b.actions[5], Action::Evaluate { expression } if expression.starts_with("await fetch")));
        assert_eq!(b.actions[6], Action::Viewport(ViewportArgs { preset: Some("mobile".into()), color_scheme: Some("dark".into()), ..Default::default() }));
        assert_eq!(b.actions[7], Action::Viewport(ViewportArgs { width: Some(1024), height: Some(768), scale: Some(4.0), ..Default::default() }));
        assert_eq!(b.actions[8], Action::Viewport(ViewportArgs { reset: true, ..Default::default() }));
        assert_eq!(b.actions[9], Action::Viewport(ViewportArgs { color_scheme: Some("dark".into()), ..Default::default() }));
        let labels: Vec<String> = b.actions.iter().map(Action::label).collect();
        assert_eq!(labels[0], "console");
        assert_eq!(labels[1], "console (error and up)");
        assert_eq!(labels[3], "network \"/api/\" 4xx xhr");
        assert_eq!(labels[4], "network r12");
        assert_eq!(labels[6], "viewport mobile, dark");
        assert_eq!(labels[7], "viewport 1024×768, @4x");
        assert_eq!(labels[8], "reset the viewport");
        // Reading actions; the evaluate and viewport ones change the page.
        assert!(b.actions[..5].iter().all(|a| a.reads_only() && !a.acts()));
        assert!(b.actions[5..].iter().all(|a| !a.reads_only() && a.acts()));
        assert!(b.snapshot, "a call ending in a viewport change ends with a snapshot");
        assert_eq!(parse(&b.to_json()).unwrap(), b, "the canonical form reads back to itself");
        // Ending by reading the console, the network or a script's value: no snapshot after it.
        for last in [json!({"action": "console"}), json!({"action": "network"}), json!({"action": "evaluate", "expression": "1"})] {
            assert!(!parse(&json!({"actions": [{"action": "click", "ref": "e1"}, last]})).unwrap().snapshot);
        }
        assert!(parse(&json!({"actions": [{"action": "viewport", "preset": "mobile"}]})).unwrap().snapshot);
        // What it refuses.
        for (bad, why) in [
            (json!({"action": "evaluate"}), "needs `expression`"),
            (json!({"action": "network", "id": "abc"}), "not a request id"),
            (json!({"action": "network", "status": "teapot"}), "network `status`"),
            (json!({"action": "network", "resource": "gif"}), "network `resource`"),
            (json!({"action": "console", "level": "loud"}), "console `level`"),
            (json!({"action": "viewport"}), "needs a preset"),
            (json!({"action": "viewport", "preset": "watch"}), "viewport `preset`"),
            (json!({"action": "viewport", "color_scheme": "sepia"}), "`color_scheme`"),
            (json!({"action": "viewport", "reset": true, "width": 400}), "`reset` goes alone"),
        ] {
            let e = parse(&json!({"actions": [bad]})).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn read_only_actions() {
        assert!(parse(&json!({"actions": [{"action": "navigate", "url": "a.com"}, {"action": "scroll"}, {"action": "text"}]})).unwrap().reads_only());
        assert!(!parse(&json!({"actions": [{"action": "click", "ref": "e1"}]})).unwrap().reads_only());
    }
}
