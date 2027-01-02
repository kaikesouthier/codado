//! `browser` tool: a real Chromium-family browser the model drives over the DevTools protocol.
//! Pages as an accessibility tree with element refs, real mouse and keyboard input, several
//! actions per call with settle waits, tabs, downloads, dialogs, screenshots, saved logins the
//! model never sees, and captchas: free first, then the user (hand-off), then a paid service the
//! user set up. For web development: the page's console and uncaught errors, its requests and
//! response bodies, JavaScript on local development pages only, and viewport emulation. Design:
//! `docs/BROWSER_PLAN.md`.
//!
//! Opt-in (`[browser] enabled`) and `Mutating`: refused in read-only mode, asked about per site in
//! the ask modes (`site:<registrable domain>`), allowed in auto mode. A hand-off asks in every
//! mode; paid solves, saved logins and uploads ask every time in the ask modes. `explore` agents
//! get a read-only variant on throwaway private tabs.

mod actions;
mod args;
mod captcha;
pub(crate) mod cdp;
mod devtools;
mod engine;
pub(crate) mod keys;
pub mod launch;
pub mod logins;
mod secrets;
pub mod site;
mod snapshot;
pub mod solver;
mod install;
pub mod view;
mod window;

use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::chat::ToolSpec;
use codado_core::config::BrowserConfig;
use codado_core::{PermissionMode, SessionId, ToolOutput};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub use args::{Action, Batch, CaptchaMethod};
pub use engine::{running, running_pid, shutdown};
pub use install::{InstallProgress, can_install, install_chrome_for_testing};

/// The tool's name.
pub const NAME: &str = "browser";

/// Where the browser keeps what it needs, besides `[browser]`.
#[derive(Clone, Debug, Default)]
struct Inner {
    config: BrowserConfig,
    /// codado's data directory (profile, downloads, spend, Chrome for Testing).
    data_dir: Option<PathBuf>,
    /// The saved logins file.
    logins: Option<PathBuf>,
    /// The daemon's own port, never opened.
    daemon_port: Option<u16>,
    /// Tests: the browser resolves no host name but `localhost`.
    offline: bool,
}

/// The `[browser]` settings and solving keys as tools see them; the daemon updates them. Cheap
/// to clone.
#[derive(Clone, Debug, Default)]
pub struct BrowserSettings {
    inner: Arc<RwLock<Inner>>,
    pub solver: solver::SolverRuntime,
}

impl BrowserSettings {
    pub fn new(config: BrowserConfig, data_dir: PathBuf, logins: PathBuf) -> Self {
        Self { inner: Arc::new(RwLock::new(Inner { config, data_dir: Some(data_dir), logins: Some(logins), daemon_port: None, offline: false })), solver: solver::SolverRuntime::default() }
    }

    /// Tests: the browser resolves no host name but `localhost` and keeps its own background
    /// traffic off, so a test reaches nothing beyond the servers it starts.
    #[doc(hidden)]
    pub fn offline_for_tests(self) -> Self {
        self.inner.write().unwrap_or_else(|e| e.into_inner()).offline = true;
        self
    }

    pub fn get(&self) -> BrowserConfig {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).config.clone()
    }

    pub fn set(&self, config: BrowserConfig) {
        self.inner.write().unwrap_or_else(|e| e.into_inner()).config = config;
    }

    pub fn set_daemon_port(&self, port: u16) {
        self.inner.write().unwrap_or_else(|e| e.into_inner()).daemon_port = Some(port);
    }

    /// See [`Self::offline_for_tests`].
    pub(crate) fn offline(&self) -> bool {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).offline
    }

    pub fn data_dir(&self) -> Option<PathBuf> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).data_dir.clone()
    }

    /// The saved logins store, when the daemon set one.
    pub fn logins(&self) -> Option<logins::Logins> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).logins.clone().map(logins::Logins::new)
    }

    /// The browser profile directory.
    pub fn profile_dir(&self) -> Option<PathBuf> {
        self.data_dir().map(|d| d.join("browser").join("profile"))
    }

    /// The browser codado would use now.
    pub fn find_browser(&self) -> Option<launch::Found> {
        let i = self.inner.read().unwrap_or_else(|e| e.into_inner());
        launch::find(&i.config.path, i.data_dir.as_deref()?)
    }

    /// Today's spending on captcha solving (USD).
    pub fn spent_today(&self) -> f64 {
        self.data_dir().map_or(0.0, |d| solver::Spend::new(&d).today())
    }

    pub(crate) fn daemon_port(&self) -> Option<u16> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).daemon_port
    }
}

/// A session's tabs as the last call left them, for permission prompts (which cannot wait for the
/// browser): where each was then, and how to read where it is now.
#[derive(Clone, Debug, Default)]
struct SiteView {
    /// The browser start the tabs belong to.
    generation: u64,
    current: Option<String>,
    tabs: Vec<ViewTab>,
}

#[derive(Clone, Debug, Default)]
struct ViewTab {
    name: String,
    url: String,
    target_id: String,
    session: String,
    private: bool,
}

impl SiteView {
    /// The addresses the tab may be at now (the browser's live record when it still runs).
    fn urls(&self, t: &ViewTab) -> Vec<String> {
        engine::live_urls(self.generation, &t.target_id, &t.session).unwrap_or_else(|| vec![t.url.clone()])
    }
}

static SITES: Mutex<Vec<(SessionId, SiteView)>> = Mutex::new(Vec::new());
static STATES: Mutex<Vec<(SessionId, engine::SessionState)>> = Mutex::new(Vec::new());
/// The sites each call was judged for (its prompt, or the rules that let it through), by session
/// and input, until it runs: it is held to exactly those.
static APPROVED: Mutex<Vec<(SessionId, String, Vec<String>)>> = Mutex::new(Vec::new());
const MAX_SESSIONS: usize = 64;

fn record_approved(id: &SessionId, input: &Value, sites: &[String]) {
    let mut a = APPROVED.lock().unwrap_or_else(|e| e.into_inner());
    let key = input.to_string();
    a.retain(|(sid, k, _)| !(sid == id && *k == key));
    a.push((id.clone(), key, sites.to_vec()));
    while a.len() > MAX_SESSIONS {
        a.remove(0);
    }
}

fn take_approved(id: &SessionId, input: &Value) -> Option<Vec<String>> {
    let mut a = APPROVED.lock().unwrap_or_else(|e| e.into_inner());
    let key = input.to_string();
    let i = a.iter().rposition(|(sid, k, _)| sid == id && *k == key)?;
    Some(a.remove(i).2)
}

fn take_state(id: &SessionId) -> engine::SessionState {
    let mut s = STATES.lock().unwrap_or_else(|e| e.into_inner());
    match s.iter().position(|(sid, _)| sid == id) {
        Some(i) => s.remove(i).1,
        None => engine::SessionState::default(),
    }
}

fn put_state(id: SessionId, state: engine::SessionState, view: SiteView) {
    {
        let mut s = STATES.lock().unwrap_or_else(|e| e.into_inner());
        s.push((id.clone(), state));
        while s.len() > MAX_SESSIONS {
            // A session dropped from memory takes its private window with it.
            engine::dispose_private_later(s.remove(0).1);
        }
    }
    let mut v = SITES.lock().unwrap_or_else(|e| e.into_inner());
    v.retain(|(sid, _)| *sid != id);
    v.push((id, view));
    while v.len() > MAX_SESSIONS {
        v.remove(0);
    }
}

fn site_view(id: &SessionId) -> SiteView {
    SITES.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(sid, _)| sid == id).map(|(_, v)| v.clone()).unwrap_or_default()
}

pub struct BrowserTool {
    /// `explore` agents: reading actions only, on private tabs.
    pub read_only: bool,
}

impl BrowserTool {
    pub fn full() -> Self {
        Self { read_only: false }
    }

    pub fn read_only() -> Self {
        Self { read_only: true }
    }
}

const ACTIONS: &[&str] = &[
    "navigate", "back", "forward", "reload", "snapshot", "text", "screenshot", "click", "hover", "type", "fill", "select", "check", "key", "scroll", "upload", "tabs", "new_tab",
    "switch_tab", "close_tab", "dialog", "downloads", "wait", "wait_for", "captcha", "handoff", "login", "new_login", "console", "network", "evaluate", "viewport",
];
const READ_ACTIONS: &[&str] = &[
    "navigate", "back", "forward", "reload", "snapshot", "text", "screenshot", "scroll", "tabs", "new_tab", "switch_tab", "close_tab", "downloads", "wait", "wait_for", "console", "network",
];

/// What each action takes, in the order of [`ACTIONS`]: the schema's only words on the many
/// arguments below (the details are in `guide.md`, which `guide: true` returns).
const TAKES: &str = "navigate url; back; forward; reload; snapshot query, max; text (the page as text) offset; \
screenshot full_page, ref, save (a new .png); click ref or at [x, y] in screenshot pixels, button, count, modifiers; hover ref or at; \
type text, ref; fill ref, value (replaces the field's text); select ref, option; check ref, on; key keys (\"ctrl+a backspace\"); \
scroll direction, amount, ref; upload ref, paths; tabs; new_tab url; switch_tab tab; close_tab tab; dialog accept, text; downloads; \
wait ms; wait_for text, gone or url, timeout_ms; captcha method; handoff message; login login (its name), username and password \
(refs); new_login username (the account's name or email itself), password, username_ref, confirm (refs), name; console level, all; network url, status, resource, all, or \
id for one with its body; evaluate expression; viewport preset, or width, height, scale, touch, color_scheme, or reset";

const READ_TAKES: &str = "navigate url; back; forward; reload; snapshot query, max; text (the page as text) offset; screenshot \
full_page, ref; scroll direction, amount, ref; tabs; new_tab url; switch_tab tab; close_tab tab; downloads; wait ms; wait_for text, \
gone or url, timeout_ms; console level, all; network url, status, resource, all, or id for one with its body";

fn schema(read_only: bool) -> Value {
    let (s, i, b) = (json!({"type": "string"}), json!({"type": "integer"}), json!({"type": "boolean"}));
    let mut props = json!({
        "action": {"type": "string", "enum": if read_only { READ_ACTIONS } else { ACTIONS }, "description": if read_only { READ_TAKES } else { TAKES }},
        "url": s, "ref": {"type": "string", "description": "From the latest snapshot, e.g. e12"}, "query": s, "max": i, "offset": i, "full_page": b,
        "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
        "amount": i, "tab": s, "ms": i, "text": s, "gone": s, "timeout_ms": i,
        "level": {"type": "string", "enum": ["debug", "info", "warning", "error"]},
        "all": b, "id": s, "status": s, "resource": s,
    });
    if !read_only {
        let more = json!({
            "save": s, "at": {"type": "array", "items": {"type": "number"}},
            "button": {"type": "string", "enum": ["left", "right", "middle"]},
            "count": i, "modifiers": {"type": "array", "items": {"type": "string"}},
            "value": s, "option": s, "on": b, "keys": s, "paths": {"type": "array", "items": {"type": "string"}}, "accept": b,
            "method": {"type": "string", "enum": ["auto", "solve", "handoff"]},
            "message": s, "login": s, "username": s, "password": {"type": "string", "description": "The field's ref, never a password"},
            "username_ref": s, "confirm": s, "name": s, "expression": s,
            "preset": {"type": "string", "enum": ["mobile", "tablet", "desktop", "reset"]},
            "width": i, "height": i, "scale": {"type": "number"}, "touch": b,
            "color_scheme": {"type": "string", "enum": ["light", "dark", "none"]},
            "reset": b,
        });
        if let (Value::Object(p), Value::Object(m)) = (&mut props, more) {
            p.extend(m);
        }
    }
    json!({
        "type": "object",
        "properties": {
            "actions": {"type": "array", "description": "Done in order, until one fails", "items": {"type": "object", "properties": props, "required": ["action"]}},
            "tab": {"type": "string", "description": "t1, t2…; default: the current one"},
            "private": {"type": "boolean", "description": "A throwaway window without saved sign-ins"},
            "snapshot": {"type": "boolean", "description": "End with the page's elements (default true)"},
            "screenshot": {"type": "boolean", "description": "End with a screenshot"},
            "guide": {"type": "boolean", "description": "Only return what every action and argument does"}
        }
    })
}

const DESCRIPTION: &str = "A real web browser you operate, several actions per call: for sites that need signing in, forms or scripts \
(to read a public page use webfetch). A call ends with a snapshot of the page: its elements with refs (`[e12] button \"Sign in\"`) to \
act on. Input waits until the page settles and says if the page moved, so you need no waits after it. Never type a password: `login` \
fills a saved one, `new_login` makes and saves one for a new account, `handoff` gives the window to the user (a code from their phone, \
anything they must do). Captchas: `captcha` with method auto (free) first, then handoff; solve only if the user set up a paid service. \
`evaluate` runs JavaScript on local development pages only. Unsure about an action? `guide: true` explains them all.";

const READ_DESCRIPTION: &str = "A real web browser in a throwaway private window, for reading only: open pages, read them, and see their \
console messages and requests. A call ends with a snapshot of the page's elements. It cannot click, type or sign in: report what you \
found instead.";

const GUIDE: &str = include_str!("guide.md");

/// The pattern "allow always" remembers for these sites.
pub fn grant_pattern(sites: &[String]) -> Option<String> {
    if sites.is_empty() {
        return None;
    }
    let mut v: Vec<String> = sites.iter().map(|s| format!("site:{s}")).collect();
    v.sort();
    v.dedup();
    Some(v.join(" "))
}

/// What a call does that the permission layer treats specially (after `normalize`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Special {
    /// It hands the window to the user (asked in every mode).
    pub handoff: bool,
    /// It pays a solving service (asked every time in the ask modes).
    pub pays: bool,
    /// It types a saved or new password.
    pub login: bool,
    /// Files it uploads.
    pub uploads: Vec<String>,
    /// Files its screenshots are saved to, as given.
    pub saves: Vec<String>,
    /// It reads or acts on a page (anything but listing, switching or closing tabs, opening a
    /// blank one, waiting and downloads): when it names no site, it is asked about all the same.
    pub reads_page: bool,
}

/// Reads what a call does, for the permission layer.
pub fn special(input: &Value) -> Special {
    if args::asks_guide(input) {
        return Special::default();
    }
    let Ok(b) = args::parse(input) else { return Special { reads_page: true, ..Special::default() } };
    let quiet = |a: &Action| matches!(a, Action::Tabs | Action::Downloads | Action::Wait { .. } | Action::SwitchTab { .. } | Action::CloseTab { .. } | Action::NewTab { url: None });
    let ends_blank = matches!(b.actions.last(), Some(Action::NewTab { url: None }));
    Special {
        handoff: b.needs_user(),
        pays: b.pays(),
        login: b.uses_login(),
        uploads: b.uploads().into_iter().map(str::to_owned).collect(),
        saves: b.saves().into_iter().map(str::to_owned).collect(),
        reads_page: !(b.actions.iter().all(quiet) && ((!b.snapshot && !b.screenshot) || ends_blank)),
    }
}

impl BrowserTool {
    /// The sites a call touches, from where the session's tabs are now: the tab it works in
    /// (picked as the call will pick it), and every address it opens or tab it reads.
    fn sites(&self, b: &Batch, session: &SessionId) -> Vec<String> {
        let view = site_view(session);
        let private = b.private || self.read_only;
        let tab = match &b.tab {
            Some(name) => view.tabs.iter().find(|t| t.name == *name),
            None => view.current.as_ref().and_then(|c| view.tabs.iter().find(|t| t.name == *c && t.private == private)).or_else(|| view.tabs.iter().rev().find(|t| t.private == private)),
        };
        let current = tab.map(|t| view.urls(t)).unwrap_or_default();
        let tabs: Vec<(String, Vec<String>)> = view.tabs.iter().map(|t| (t.name.clone(), view.urls(t))).collect();
        actions::sites_of(b, &current, &tabs)
    }
}

#[async_trait]
impl Tool for BrowserTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: NAME.to_owned(), description: (if self.read_only { READ_DESCRIPTION } else { DESCRIPTION }).to_owned(), parameters: schema(self.read_only) }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Mutating
    }

    fn title(&self, input: &Value) -> Option<String> {
        if args::asks_guide(input) {
            return Some("guide".to_owned());
        }
        let b = args::parse(input).ok()?;
        let target = b.actions.iter().find_map(|a| a.opens().and_then(site::site_of)).or_else(|| b.tab.clone()).unwrap_or_else(|| "browser".to_owned());
        let labels: Vec<String> = b.actions.iter().map(Action::label).collect();
        let what = match labels.len() {
            0 if b.screenshot => "screenshot".to_owned(),
            0 => "look".to_owned(),
            1..=3 => labels.join(", "),
            n => format!("{}, … ({n} actions)", labels[..2].join(", ")),
        };
        Some(format!("{target}: {}", args::short(&what, 140)))
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        if args::asks_guide(input) {
            return PermissionInfo { title: "Read how the browser tool works".to_owned(), detail: String::new(), pattern: None };
        }
        let Ok(b) = args::parse(input) else {
            return PermissionInfo { title: "Use the browser".to_owned(), detail: input.to_string(), pattern: None };
        };
        let sites = self.sites(&b, &ctx.session_id);
        // The call is held to exactly the sites shown here (see `run`).
        record_approved(&ctx.session_id, input, &sites);
        let where_ = match sites.len() {
            0 => String::new(),
            1 => sites[0].clone(),
            _ => format!("{} and {}", sites[..sites.len() - 1].join(", "), sites[sites.len() - 1]),
        };
        let settings = &ctx.policy.browser;
        let title = if b.needs_user() {
            let what = b.actions.iter().find_map(|a| match a {
                Action::Handoff { message } => Some(message.clone()),
                Action::Captcha { method: CaptchaMethod::Handoff, .. } => Some("solve the captcha".to_owned()),
                _ => None,
            });
            format!("Your turn in the browser{}: {}", if where_.is_empty() { String::new() } else { format!(" on {where_}") }, what.unwrap_or_default())
        } else if b.pays() {
            let service = solver::Service::parse(&settings.get().solver);
            match service {
                Some(s) => format!("Pay {} to solve a captcha{}", s.label(), if where_.is_empty() { String::new() } else { format!(" on {where_}") }),
                None => "Solve a captcha with a paid service".to_owned(),
            }
        } else if where_.is_empty() {
            "Use the browser".to_owned()
        } else {
            format!("Browse {where_}")
        };
        let mut lines: Vec<String> = b.actions.iter().enumerate().map(|(i, a)| format!("{}. {}", i + 1, a.label())).collect();
        if b.needs_user() {
            lines.push("Allow: the browser window comes to the front with a bar in the page; press Done there when you have finished. Deny: skip.".to_owned());
        }
        if b.pays() {
            let config = settings.get();
            let service = solver::Service::parse(&config.solver);
            let price = service.map(|s| {
                let max = [
                    solver::Kind::RecaptchaV2 { invisible: false, enterprise: false },
                    solver::Kind::RecaptchaV3 { enterprise: false },
                    solver::Kind::Turnstile,
                ]
                .iter()
                .filter_map(|k| solver::max_price(s, *k))
                .fold(0.0f64, f64::max);
                format!("at most {}", actions::usd(max))
            });
            lines.push(format!(
                "Cost: {} (today: {} of the {} daily cap). Sent to the service: the page address, the captcha's site key and the browser's user agent; never your cookies or IP.",
                price.unwrap_or_else(|| "no service is set up".to_owned()),
                actions::usd(settings.spent_today()),
                actions::usd(config.daily_cap_usd)
            ));
        }
        if b.uses_login() {
            lines.push("A password is typed into the page (from your saved logins, or a new one saved there); the model never sees it.".to_owned());
        }
        for a in &b.actions {
            if let Action::Evaluate { expression } = a {
                lines.push(format!("Runs this JavaScript in the page (only on a local development page):\n{}", args::short_keep_lines(expression, 1500)));
            }
        }
        for p in b.uploads() {
            lines.push(format!("Uploads {} to the page.", ctx.resolve(p).display()));
        }
        for p in b.saves() {
            lines.push(format!("Saves a screenshot to {}.", ctx.resolve(p).display()));
        }
        if b.private || self.read_only {
            lines.push("In a private window: no saved sign-ins.".to_owned());
        }
        if b.screenshot {
            lines.push("Then a screenshot.".to_owned());
        }
        PermissionInfo { title, detail: lines.join("\n"), pattern: grant_pattern(&sites) }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        if args::asks_guide(&input) {
            return Ok(json!({"guide": true}));
        }
        let b = args::parse(&input)?;
        Ok(b.to_json())
    }

    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        let b = args::parse(input).ok()?;
        Some(b.uploads().into_iter().map(|p| ctx.resolve(p)).collect())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        if args::asks_guide(&input) {
            return ToolOutput::ok(if self.read_only { format!("You browse read-only: what clicks, types, signs in, uploads or saves below is not available to you.\n\n{GUIDE}") } else { GUIDE.to_owned() });
        }
        let batch = match args::parse(&input) {
            Ok(b) => b,
            Err(e) => return ToolOutput::error(e),
        };
        let settings = ctx.policy.browser.clone();
        let config = settings.get();
        if !config.enabled {
            return ToolOutput::error("Error: the browser is turned off (Settings › Browser, or [browser] enabled = true).");
        }
        let Some(data_dir) = settings.data_dir() else {
            return ToolOutput::error("Error: the browser is not available here (no data directory).");
        };
        let Some(found) = settings.find_browser() else {
            return ToolOutput::error(if config.path.trim().is_empty() {
                "Error: no Chrome, Edge, Brave or Chromium is installed. The user can install one, or download Chrome for Testing in Settings › Browser."
            } else {
                "Error: the browser set in [browser] path does not exist. The user can fix it in Settings › Browser."
            });
        };
        let policy = site::UrlPolicy { allow: crate::netguard::HostAllow::from_config(&ctx.policy.webfetch.allow_private_hosts), daemon_port: settings.daemon_port() };
        let spec = engine::LaunchSpec {
            exe: found.path.clone(),
            name: found.name.clone(),
            profile: data_dir.join("browser").join("profile"),
            headless: config.headless,
            insecure: config.insecure,
            log: data_dir.join("browser").join("browser.log"),
            downloads: data_dir.join("browser").join("downloading"),
            idle: Duration::from_secs(u64::from(config.idle_minutes.clamp(1, 1440)) * 60),
            policy: policy.clone(),
            offline: settings.inner.read().unwrap_or_else(|e| e.into_inner()).offline,
        };
        let browser = tokio::select! {
            b = engine::get(&spec) => match b {
                Ok(b) => b,
                Err(e) => return ToolOutput::error(e),
            },
            _ = ctx.cancel.cancelled() => return ToolOutput::error("Tool call was aborted."),
        };
        let lease = engine::Lease::new(browser);
        let b = &lease.0;
        let mut state = take_state(&ctx.session_id);
        let mut restarted = false;
        if state.generation != b.generation {
            restarted = !state.tabs.is_empty();
            state = engine::SessionState { generation: b.generation, ..Default::default() };
        }
        state.owner = Some(ctx.session_id.clone());
        view::sync(&ctx.session_id, b, &state, true);
        // The sites the call was judged for, not where the tabs are now (a page may have moved while
        // the user read the prompt).
        let approved = take_approved(&ctx.session_id, &input);
        let sites = approved.unwrap_or_else(|| self.sites(&batch, &ctx.session_id));
        let outputs_dir = ctx.policy.saved_outputs.as_ref().and_then(|root| crate::privdir::ensure_session_outputs_dir(root, ctx.session_id.as_str()).ok());
        let downloads_dir = outputs_dir.as_ref().map(|d| d.join("downloads")).or_else(|| Some(data_dir.join("browser").join("downloads").join(ctx.session_id.as_str())));
        let resolve_ctx = ctx.clone();
        let env = actions::Env {
            policy,
            covered: (ctx.mode != PermissionMode::Auto).then_some(sites),
            read_only: self.read_only,
            vision: ctx.supports_images,
            solver: settings.solver.clone(),
            service: solver::Service::parse(&config.solver),
            cap_usd: config.daily_cap_usd.max(0.0),
            spend: Some(solver::Spend::new(&data_dir)),
            logins: settings.logins(),
            downloads_dir,
            outputs_dir,
            resolve: Arc::new(move |p| resolve_ctx.resolve(p)),
            session: Some(ctx.session_id.clone()),
            cwd: ctx.cwd.clone(),
            protects: { let policy = ctx.policy.clone(); Arc::new(move |p| policy.read_sensitivity(p)) },
        };
        let out = actions::run(b, &mut state, &batch, &env, &ctx.cancel).await;
        view::sync(&ctx.session_id, b, &state, false);
        let view = SiteView {
            generation: b.generation,
            current: state.current.clone(),
            tabs: {
                let st = b.hub.lock();
                state
                    .tabs
                    .iter()
                    .map(|t| ViewTab {
                        name: t.name.clone(),
                        url: st.targets.get(&t.target_id).map(|i| i.url.clone()).unwrap_or_default(),
                        target_id: t.target_id.clone(),
                        session: t.session.clone(),
                        private: t.private,
                    })
                    .collect()
            },
        };
        put_state(ctx.session_id.clone(), state, view);
        drop(lease);

        let mut text = String::new();
        if restarted {
            text.push_str("(The browser had closed since the last call, so this session's earlier tabs are gone.)\n");
        }
        text.push_str(&out.lines.join("\n"));
        if let Some(tab) = &out.tab {
            let private = if out.private { " (private)" } else { "" };
            match &out.off_site {
                Some(site) => text.push_str(&format!("\n\nTab {tab}{private}: on {site} (not approved for this call: its title and address are not shown)")),
                None => text.push_str(&format!(
                    "\n\nTab {tab}{private}: \"{}\" — {}",
                    args::short(&out.title, 100),
                    if out.url.is_empty() { "about:blank".to_owned() } else { args::short(&out.url, 200) }
                )),
            }
        }
        if let Some(snap) = &out.snapshot {
            text.push_str("\n\n");
            text.push_str(snap);
        }
        let mut metadata = json!({
            "actions": batch.actions.iter().map(Action::label).collect::<Vec<_>>(),
            "screenshots": out.shots.len(),
            "url": out.url,
            "title": out.title,
            "site": out.off_site.clone().or_else(|| site::site_of(&out.url)),
            "tab": out.tab,
            "private": out.private,
            "browser": found.name,
        });
        if let Some(s) = out.stopped {
            metadata["stopped"] = json!(s);
        }
        if let Some(c) = &out.captcha {
            metadata["captcha"] = c.clone();
        }
        if let Some(h) = out.handoff {
            metadata["handoff"] = json!(h);
        }
        if !out.downloads.is_empty() {
            metadata["downloads"] = json!(out.downloads);
        }
        if out.errors > 0 {
            metadata["errors"] = json!(out.errors);
        }
        let mut output = ToolOutput { content: text.trim_start().to_owned(), is_error: out.is_error, metadata, ..ToolOutput::default() };
        for (name, png) in out.shots {
            match ctx.blobs.create_attachment(Some(&ctx.session_id), &name, "image/png", &png, None).await {
                Ok(meta) => output.attachments.push(meta),
                Err(e) => output.content.push_str(&format!("\n(The screenshot could not be stored: {e})")),
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::test_ctx;

    #[test]
    fn spec_title_and_permission() {
        let spec = BrowserTool::full().spec();
        assert_eq!(spec.name, "browser");
        assert!(spec.description.len() < 2000, "keep the description tight: {}", spec.description.len());
        let ro = BrowserTool::read_only().spec();
        assert!(!ro.parameters.to_string().contains("\"login\""), "the read-only variant offers no input actions");
        let ctx = test_ctx(std::path::Path::new("."));
        let n = |v: Value| BrowserTool::full().normalize(v).unwrap();
        let call = n(json!({"actions": [{"action": "navigate", "url": "https://gist.github.com/x"}, {"action": "click", "ref": "e3"}]}));
        assert_eq!(BrowserTool::full().title(&call).as_deref(), Some("github.com: navigate https://gist.github.com/x, click e3"));
        let p = BrowserTool::full().permission(&call, &ctx);
        assert_eq!(p.title, "Browse github.com");
        assert_eq!(p.pattern.as_deref(), Some("site:github.com"));
        assert!(p.detail.contains("1. navigate https://gist.github.com/x") && p.detail.contains("2. click e3"), "{}", p.detail);
        let call = n(json!({"actions": [{"action": "navigate", "url": "a.com"}, {"action": "navigate", "url": "http://localhost:3000"}]}));
        assert_eq!(BrowserTool::full().permission(&call, &ctx).pattern.as_deref(), Some("site:a.com site:localhost:3000"));
        let call = n(json!({"actions": [{"action": "captcha", "method": "handoff"}]}));
        assert!(BrowserTool::full().permission(&call, &ctx).title.starts_with("Your turn in the browser"));
        assert!(special(&call).handoff);
        let call = n(json!({"actions": [{"action": "captcha", "method": "solve"}]}));
        let p = BrowserTool::full().permission(&call, &ctx);
        assert!(p.detail.contains("never your cookies"), "{}", p.detail);
        assert!(special(&call).pays);
        let call = n(json!({"actions": [{"action": "upload", "ref": "e2", "paths": ["a.txt"]}]}));
        assert_eq!(BrowserTool::full().target_paths(&call, &ctx).unwrap().len(), 1);
        assert_eq!(special(&call).uploads, vec!["a.txt".to_owned()]);
        assert_eq!(grant_pattern(&[]), None);
        // A script is shown whole in the prompt, and asked about per site like the rest.
        let call = n(json!({"actions": [{"action": "evaluate", "expression": "localStorage.clear();\nlocation.reload()"}]}));
        let p = BrowserTool::full().permission(&call, &ctx);
        assert!(p.detail.contains("Runs this JavaScript in the page (only on a local development page):\nlocalStorage.clear();\nlocation.reload()"), "{}", p.detail);
        assert!(ro.parameters.to_string().contains("\"console\"") && !ro.parameters.to_string().contains("\"evaluate\""), "explore agents read the console and the network, and run no scripts");
    }

    /// The short schema leaves nothing out: every action and argument it offers is in the one line that
    /// says what each action takes, and explained in the guide.
    #[test]
    fn every_action_and_argument_is_named_and_in_the_guide() {
        for (read_only, takes, actions) in [(false, TAKES, ACTIONS), (true, READ_TAKES, READ_ACTIONS)] {
            let first: Vec<&str> = takes.split("; ").map(|p| p.split_whitespace().next().unwrap()).collect();
            assert_eq!(first, actions, "one part per action, in order");
            let words: Vec<&str> = takes.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').collect();
            let schema = schema(read_only);
            for name in schema["properties"]["actions"]["items"]["properties"].as_object().unwrap().keys().filter(|n| *n != "action") {
                assert!(words.contains(&name.as_str()), "`{name}` is not in the line of actions");
                assert!(GUIDE.contains(&format!("`{name}`")) || GUIDE.contains(&format!("`{name}:")) || GUIDE.contains(&format!(" {name}")), "`{name}` is not in the guide");
            }
            for action in actions {
                assert!(GUIDE.contains(&format!("`{action}`")), "`{action}` is not in the guide");
            }
        }
    }

    #[tokio::test]
    async fn the_guide_touches_no_page_and_needs_no_permission() {
        let ctx = test_ctx(std::path::Path::new("."));
        let tool = BrowserTool::full();
        // Actions beside it are not run, and the normalized call does not claim them.
        let call = tool.normalize(json!({"guide": "true", "actions": [{"action": "navigate", "url": "https://example.com"}]})).unwrap();
        assert_eq!(call, json!({"guide": true}));
        assert_eq!(special(&call), Special::default());
        assert_eq!(tool.permission(&call, &ctx).pattern, None);
        let out = tool.run(call, ctx).await;
        assert!(!out.is_error && out.content.contains("Nothing was done") && out.content.contains("`new_login`"), "{}", out.content);
        let call = tool.normalize(json!({"guide": false, "actions": [{"action": "tabs"}]})).unwrap();
        assert!(call.get("guide").is_none() && call["actions"].as_array().is_some_and(|a| a.len() == 1), "{call}");
    }

    #[tokio::test]
    async fn turned_off_unless_enabled() {
        let ctx = test_ctx(std::path::Path::new("."));
        let out = BrowserTool::full().run(json!({"actions": [{"action": "navigate", "url": "https://example.com"}]}), ctx).await;
        assert!(out.is_error && out.content.contains("turned off"), "{}", out.content);
    }
}
