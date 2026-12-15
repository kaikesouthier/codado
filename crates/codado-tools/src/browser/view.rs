//! What clients see of a session's browser, and where its windows are.
//!
//! - **Live view**: a client (the desktop app's pane) watches one tab through the DevTools
//!   screencast, on a DevTools session of its own, one frame in flight at a time (the client
//!   acknowledges each), and sends the user's mouse, wheel and keys back to the tab.
//! - **Docking**: while a client that shows pages itself is connected (`claim_dock`), each
//!   session's windows are parked off screen, out of the taskbar; the launch flags keep a parked
//!   window rendering. A window the user pops out comes back on screen, on the client's monitor
//!   (`set_home`), in front. Without such a client, windows open on the last client's monitor.
//! - **Registry**: the tool reports each session's tabs after every action (`sync`), so a view
//!   follows the tab the agent works in, even while a call runs.

use super::cdp::Event;
use super::engine::{self, Browser, SessionState};
use super::site;
use super::window;
use codado_core::SessionId;
use codado_core::protocol::{BrowserInputEvent, BrowserViewDialog, BrowserViewState, BrowserViewTab, ScreenPoint};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc};

/// Where a parked window goes (device-independent pixels): beyond any desktop, still inside the
/// 16-bit range X11 uses.
const PARK: i64 = 30000;
/// A frame the client has not acknowledged by then is acknowledged anyway (a client that went
/// away must not stall the picture for the next one).
const ACK_WAIT: Duration = Duration::from_secs(3);
/// The largest picture sent, each way.
const MAX_IMAGE: u32 = 2560;
/// How often a view reads its tabs' titles and addresses afresh.
const TITLES_EVERY: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq)]
struct LiveTab {
    name: String,
    target_id: String,
    /// The tool's DevTools session for the tab (input goes there).
    session: String,
    private: bool,
    /// The agent set a viewport (`viewport`): the window's size is not the page's.
    emulated: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Live {
    generation: u64,
    tabs: Vec<LiveTab>,
    current: Option<String>,
    busy: bool,
    handoff: bool,
}

#[derive(Default)]
struct Registry {
    sessions: HashMap<SessionId, Live>,
    popped: HashSet<SessionId>,
    /// Connected clients that show pages in a pane of their own.
    claims: usize,
    home: Option<ScreenPoint>,
}

static REG: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);
static CHANGED: LazyLock<Notify> = LazyLock::new(Notify::new);

fn reg() -> MutexGuard<'static, Registry> {
    REG.lock().unwrap_or_else(|e| e.into_inner())
}

fn changed() {
    CHANGED.notify_waiters();
}

fn docked_in(r: &Registry, session: &SessionId) -> bool {
    r.claims > 0 && !r.popped.contains(session)
}

/// Whether a client shows this session's pages in a pane (its windows are parked).
pub(crate) fn is_docked(session: &SessionId) -> bool {
    docked_in(&reg(), session)
}

/// Whether the user popped the session's window out of the app's pane.
pub(crate) fn is_popped(session: &SessionId) -> bool {
    reg().popped.contains(session)
}

/// Whether a client that shows pages itself is connected (a hand-off can happen there even
/// without a window).
pub(crate) fn has_pane() -> bool {
    reg().claims > 0
}

// ---- the tool's side ------------------------------------------------------------------------

/// Records a session's tabs as the tool left them (after each action, and at the start and end of
/// a call).
pub(crate) fn sync(session: &SessionId, b: &Browser, state: &SessionState, busy: bool) {
    let tabs = state
        .tabs
        .iter()
        .map(|t| LiveTab { name: t.name.clone(), target_id: t.target_id.clone(), session: t.session.clone(), private: t.private, emulated: t.emulation.sized })
        .collect();
    let mut r = reg();
    let live = r.sessions.entry(session.clone()).or_default();
    let next = Live { generation: b.generation, tabs, current: state.current.clone(), busy, handoff: live.handoff };
    if *live != next {
        *live = next;
        drop(r);
        changed();
    }
}

/// The agent handed the page to the user (`on`), or got it back.
pub(crate) fn set_handoff(session: &SessionId, on: bool) {
    let mut r = reg();
    let live = r.sessions.entry(session.clone()).or_default();
    if live.handoff != on {
        live.handoff = on;
        drop(r);
        changed();
    }
}

/// Clears the hand-off flag when dropped, however the hand-off ends.
pub(crate) struct HandoffFlag(Option<SessionId>);

impl HandoffFlag {
    pub(crate) fn raise(session: Option<&SessionId>) -> Self {
        if let Some(s) = session {
            set_handoff(s, true);
        }
        Self(session.cloned())
    }
}

impl Drop for HandoffFlag {
    fn drop(&mut self) {
        if let Some(s) = &self.0 {
            set_handoff(s, false);
        }
    }
}

/// A window the browser just opened for a session (its first tab, a private window, a popup):
/// notes its system handle (the browser's one window that is new since `before`, or not known
/// yet), then parks it for a client's pane or puts it on the client's monitor.
pub(crate) async fn window_opened(b: &Browser, owner: Option<&SessionId>, target_id: &str, before: Option<&[u64]>) {
    if b.headless {
        return;
    }
    let Some(w) = window_of(b, target_id).await else { return };
    if b.windows.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&w) {
        // A tab in a window the session already has.
        return;
    }
    let mut known: HashSet<u64> = b.windows.lock().unwrap_or_else(|e| e.into_inner()).values().flatten().copied().collect();
    known.extend(before.unwrap_or_default());
    let pid = b.pid;
    b.windows.lock().unwrap_or_else(|e| e.into_inner()).insert(w, None);
    for _ in 0..20 {
        let now = tokio::task::spawn_blocking(move || window::top_windows(pid)).await.unwrap_or_default();
        let new: Vec<u64> = now.into_iter().filter(|h| !known.contains(h)).collect();
        if let [h] = new[..] {
            b.windows.lock().unwrap_or_else(|e| e.into_inner()).insert(w, Some(h));
            break;
        }
        if new.len() > 1 || !cfg!(windows) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let Some(session) = owner else { return };
    let (park, home) = {
        let r = reg();
        (docked_in(&r, session), r.home)
    };
    if park {
        park_window(b, w).await;
    } else if let Some(home) = home {
        place_window(b, w, home, false).await;
    }
}

/// Makes a tab the one its window shows (a window draws only that one). A parked window this
/// brings forward gives the keyboard back to the window the user was in.
pub(crate) async fn activate_tab(b: &Browser, target_id: &str) {
    let before = if b.headless { None } else { window::foreground() };
    let _ = b.call("Target.activateTarget", json!({"targetId": target_id}), None).await;
    let Some(prev) = before else { return };
    let Some(w) = window_of(b, target_id).await else { return };
    let parked = b.parked.lock().unwrap_or_else(|e| e.into_inner()).contains(&w);
    if parked && let Some(h) = handle_of(b, w) {
        let _ = tokio::task::spawn_blocking(move || {
            if window::foreground() == Some(h) && prev != h {
                window::activate(prev);
            }
        })
        .await;
    }
}

async fn window_of(b: &Browser, target_id: &str) -> Option<i64> {
    let r = b.call("Browser.getWindowForTarget", json!({"targetId": target_id}), None).await.ok()?;
    r.get("windowId").and_then(Value::as_i64)
}

fn handle_of(b: &Browser, w: i64) -> Option<u64> {
    b.windows.lock().unwrap_or_else(|e| e.into_inner()).get(&w).copied().flatten()
}

async fn park_window(b: &Browser, w: i64) {
    if b.parked.lock().unwrap_or_else(|e| e.into_inner()).contains(&w) {
        return;
    }
    let _ = b.call("Browser.setWindowBounds", json!({"windowId": w, "bounds": {"windowState": "normal"}}), None).await;
    let _ = b.call("Browser.setWindowBounds", json!({"windowId": w, "bounds": {"left": PARK, "top": PARK}}), None).await;
    if let Some(h) = handle_of(b, w) {
        let _ = tokio::task::spawn_blocking(move || window::set_in_taskbar(h, false)).await;
    }
    b.parked.lock().unwrap_or_else(|e| e.into_inner()).insert(w);
}

/// Puts a window on the monitor that holds `home` (`fresh`: at the standard size there).
async fn place_window(b: &Browser, w: i64, home: ScreenPoint, fresh: bool) {
    let placed = match handle_of(b, w) {
        Some(h) => tokio::task::spawn_blocking(move || window::place(h, home, fresh)).await.unwrap_or(false),
        None => false,
    };
    if placed {
        return;
    }
    // Elsewhere: the protocol's own coordinates, centred on `home`.
    let Ok(r) = b.call("Browser.getWindowBounds", json!({"windowId": w}), None).await else { return };
    let bounds = r.get("bounds").cloned().unwrap_or(Value::Null);
    let num = |k: &str| bounds.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let (mut width, mut height) = (num("width"), num("height"));
    if fresh || width < 800.0 || height < 600.0 {
        (width, height) = (1200.0, 860.0);
    }
    let left = (home.x - width / 2.0).max(0.0).round() as i64;
    let top = (home.y - height / 2.0).max(0.0).round() as i64;
    let _ = b.call("Browser.setWindowBounds", json!({"windowId": w, "bounds": {"left": left, "top": top, "width": width.round() as i64, "height": height.round() as i64}}), None).await;
}

async fn unpark_window(b: &Browser, w: i64, home: Option<ScreenPoint>, bring_forward: bool) {
    let was = b.parked.lock().unwrap_or_else(|e| e.into_inner()).remove(&w);
    let handle = handle_of(b, w);
    if was && let Some(h) = handle {
        let _ = tokio::task::spawn_blocking(move || window::set_in_taskbar(h, true)).await;
    }
    if was || bring_forward {
        // Back on screen: the client's monitor, else the primary one's corner.
        place_window(b, w, home.unwrap_or(ScreenPoint { x: 700.0, y: 500.0 }), was).await;
    }
    if bring_forward {
        match handle {
            Some(h) => {
                let _ = tokio::task::spawn_blocking(move || window::activate(h)).await;
            }
            None => {
                let _ = b.call("Browser.setWindowBounds", json!({"windowId": w, "bounds": {"windowState": "normal"}}), None).await;
            }
        }
    }
}

/// Parks or shows a session's windows as the clients want them now.
async fn apply(b: &Browser, session: &SessionId, bring_forward: bool) {
    if b.headless {
        return;
    }
    let (targets, park, home) = {
        let r = reg();
        let targets: Vec<String> = r.sessions.get(session).filter(|l| l.generation == b.generation).map(|l| l.tabs.iter().map(|t| t.target_id.clone()).collect()).unwrap_or_default();
        (targets, docked_in(&r, session), r.home)
    };
    let mut windows: Vec<i64> = Vec::new();
    for t in &targets {
        if let Some(w) = window_of(b, t).await
            && !windows.contains(&w)
        {
            windows.push(w);
        }
    }
    for w in windows {
        if park {
            park_window(b, w).await;
        } else {
            unpark_window(b, w, home, bring_forward).await;
        }
    }
    if bring_forward && let Some(t) = targets.first() {
        // The tab the agent works in, in front in its window.
        let current = reg().sessions.get(session).and_then(|l| l.current.clone());
        let target = reg().sessions.get(session).and_then(|l| l.tabs.iter().find(|t| Some(&t.name) == current.as_ref()).map(|t| t.target_id.clone())).unwrap_or_else(|| t.clone());
        let _ = b.call("Target.activateTarget", json!({"targetId": target}), None).await;
    }
}

async fn apply_all() {
    let Some(b) = engine::current() else { return };
    let sessions: Vec<SessionId> = reg().sessions.iter().filter(|(_, l)| l.generation == b.generation && !l.tabs.is_empty()).map(|(s, _)| s.clone()).collect();
    for s in sessions {
        apply(&b, &s, false).await;
    }
}

fn spawn_apply_all() {
    if let Ok(h) = tokio::runtime::Handle::try_current() {
        h.spawn(apply_all());
    }
}

// ---- the clients' side ----------------------------------------------------------------------

/// A client that shows pages in a pane of its own, for as long as it lives: while one is
/// connected, sessions' windows are parked off screen.
pub struct DockClaim(());

/// Claims docking for a client (see [`DockClaim`]).
pub fn claim_dock() -> DockClaim {
    let first = {
        let mut r = reg();
        r.claims += 1;
        r.claims == 1
    };
    changed();
    if first {
        spawn_apply_all();
    }
    DockClaim(())
}

impl Drop for DockClaim {
    fn drop(&mut self) {
        let last = {
            let mut r = reg();
            r.claims = r.claims.saturating_sub(1);
            r.claims == 0
        };
        changed();
        if last {
            spawn_apply_all();
        }
    }
}

/// Where the latest client is: new windows (and windows coming back on screen) go to its monitor.
pub fn set_home(p: ScreenPoint) {
    reg().home = Some(p);
}

/// Pops a session's windows out (on screen, on the client's monitor, in front) or docks them back.
pub async fn set_popped(session: &SessionId, popped: bool) -> BrowserViewState {
    {
        let mut r = reg();
        if popped {
            r.popped.insert(session.clone());
        } else {
            r.popped.remove(session);
        }
    }
    changed();
    if let Some(b) = engine::current() {
        apply(&b, session, popped).await;
    }
    state_of(Some(session), None)
}

/// What a client showing `session` sees now (`viewing`: the tab it shows).
pub fn state_of(session: Option<&SessionId>, viewing: Option<String>) -> BrowserViewState {
    let b = engine::current();
    let r = reg();
    let Some(session) = session else { return BrowserViewState::default() };
    let live = r.sessions.get(session).filter(|l| b.as_ref().is_some_and(|b| b.generation == l.generation)).cloned().unwrap_or_default();
    let headless = b.as_ref().is_some_and(|b| b.headless);
    let (tabs, dialog) = match &b {
        Some(b) => {
            let st = b.hub.lock();
            let tabs = live
                .tabs
                .iter()
                .map(|t| {
                    let info = st.targets.get(&t.target_id);
                    BrowserViewTab {
                        name: t.name.clone(),
                        title: info.map(|i| i.title.clone()).unwrap_or_default(),
                        url: info.map(|i| i.url.clone()).unwrap_or_default(),
                        private: t.private,
                    }
                })
                .collect();
            let shown = viewing.as_ref().and_then(|v| live.tabs.iter().find(|t| &t.name == v));
            let dialog = shown.and_then(|t| st.pages.get(&t.session)).and_then(|p| p.dialog.clone()).map(|d| BrowserViewDialog { kind: d.kind, message: d.message });
            (tabs, dialog)
        }
        None => (Vec::new(), None),
    };
    BrowserViewState {
        session_id: Some(session.clone()),
        running: b.as_ref().is_some_and(|b| b.alive()),
        tabs,
        current: live.current.clone(),
        viewing,
        headless,
        docked: docked_in(&r, session) && !headless,
        popped: r.popped.contains(session),
        busy: live.busy,
        handoff: live.handoff,
        dialog,
    }
}

/// Where a session's windows are (`Browser.getWindowBounds` results, and whether each is parked
/// and in the taskbar), for tests and diagnostics.
#[doc(hidden)]
pub async fn window_report(session: &SessionId) -> Vec<Value> {
    let Some(b) = engine::current() else { return Vec::new() };
    let targets: Vec<String> = reg().sessions.get(session).map(|l| l.tabs.iter().map(|t| t.target_id.clone()).collect()).unwrap_or_default();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for t in targets {
        let Some(w) = window_of(&b, &t).await else { continue };
        if !seen.insert(w) {
            continue;
        }
        let bounds = b.call("Browser.getWindowBounds", json!({"windowId": w}), None).await.ok().and_then(|r| r.get("bounds").cloned()).unwrap_or(Value::Null);
        let parked = b.parked.lock().unwrap_or_else(|e| e.into_inner()).contains(&w);
        out.push(json!({"window": w, "bounds": bounds, "parked": parked, "handle": handle_of(&b, w).is_some()}));
    }
    out
}

/// What codado watches in each of a session's tabs: whether the user took it over (codado let go
/// of it) and how many of its frames codado is attached to. For tests and diagnostics.
#[doc(hidden)]
pub fn watch_report(session: &SessionId) -> Vec<Value> {
    let Some(b) = engine::current() else { return Vec::new() };
    let tabs = reg().sessions.get(session).filter(|l| l.generation == b.generation).map(|l| l.tabs.clone()).unwrap_or_default();
    let st = b.hub.lock();
    tabs.iter()
        .map(|t| {
            let frames = st.children.values().filter(|c| c.page == t.session).count();
            let let_go = st.pages.get(&t.session).is_some_and(|p| p.let_go);
            json!({"tab": t.name, "let_go": let_go, "frames_watched": frames})
        })
        .collect()
}

/// The elements matching `selector` in the session's current tab: their text and box in CSS
/// pixels of the page (`[text, x, y, width, height]`). For tests.
#[doc(hidden)]
pub async fn locate(session: &SessionId, selector: &str) -> Vec<(String, f64, f64, f64, f64)> {
    let Some(b) = engine::current() else { return Vec::new() };
    let Some(tab) = pick(session, None, &b) else { return Vec::new() };
    let sel = serde_json::to_string(selector).unwrap_or_default();
    let expr = format!("[...document.querySelectorAll({sel})].map((e) => {{ const r = e.getBoundingClientRect(); return [e.textContent.trim(), r.x, r.y, r.width, r.height]; }})");
    let Ok(r) = b.call("Runtime.evaluate", json!({"expression": expr, "returnByValue": true}), Some(&tab.session)).await else { return Vec::new() };
    let list = r.get("result").and_then(|v| v.get("value")).and_then(Value::as_array).cloned().unwrap_or_default();
    list.iter()
        .filter_map(|e| {
            let n = |i: usize| e.get(i).and_then(Value::as_f64);
            Some((e.get(0)?.as_str()?.to_owned(), n(1)?, n(2)?, n(3)?, n(4)?))
        })
        .collect()
}

/// The hand-off bar's buttons in the session's current tab (in its closed shadow root, where page
/// scripts and selectors do not reach): their labels and boxes in CSS pixels of the viewport.
/// For tests.
#[doc(hidden)]
pub async fn handoff_buttons(session: &SessionId) -> Vec<(String, f64, f64, f64, f64)> {
    fn text_of(n: &Value) -> String {
        let own = n.get("nodeValue").and_then(Value::as_str).filter(|_| n.get("nodeType").and_then(Value::as_i64) == Some(3)).unwrap_or("").to_owned();
        own + &n.get("children").and_then(Value::as_array).map(|c| c.iter().map(text_of).collect::<String>()).unwrap_or_default()
    }
    fn walk(n: &Value, in_bar: bool, out: &mut Vec<(i64, String)>) {
        let attrs: Vec<&str> = n.get("attributes").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let host = attrs.chunks(2).any(|kv| kv == ["id", "__codado_handoff"]);
        if in_bar
            && n.get("nodeName").and_then(Value::as_str) == Some("BUTTON")
            && let Some(b) = n.get("backendNodeId").and_then(Value::as_i64)
        {
            out.push((b, text_of(n).trim().to_owned()));
        }
        for key in ["children", "shadowRoots"] {
            for c in n.get(key).and_then(Value::as_array).into_iter().flatten() {
                walk(c, in_bar || host, out);
            }
        }
    }
    let Some(b) = engine::current() else { return Vec::new() };
    let Some(tab) = pick(session, None, &b) else { return Vec::new() };
    let Ok(doc) = b.call("DOM.getDocument", json!({"depth": -1, "pierce": true}), Some(&tab.session)).await else { return Vec::new() };
    let mut buttons = Vec::new();
    walk(doc.get("root").unwrap_or(&Value::Null), false, &mut buttons);
    let mut out = Vec::new();
    for (backend, label) in buttons {
        let Ok(bm) = b.call("DOM.getBoxModel", json!({"backendNodeId": backend}), Some(&tab.session)).await else { continue };
        let q: Vec<f64> = bm.get("model").and_then(|m| m.get("border")).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
        if q.len() == 8 {
            let (x0, y0) = (q[0].min(q[6]), q[1].min(q[3]));
            out.push((label, x0, y0, q[2].max(q[4]) - x0, q[5].max(q[7]) - y0));
        }
    }
    out
}

/// The tab a client shows: the one it asked for, else the agent's current one, else the newest.
fn pick(session: &SessionId, asked: Option<&str>, b: &Browser) -> Option<LiveTab> {
    let r = reg();
    let live = r.sessions.get(session).filter(|l| l.generation == b.generation)?;
    asked
        .and_then(|a| live.tabs.iter().find(|t| t.name == a))
        .or_else(|| live.current.as_ref().and_then(|c| live.tabs.iter().find(|t| &t.name == c)))
        .or_else(|| live.tabs.last())
        .cloned()
}

/// The user's input from a client's pane, to the tab it shows.
pub async fn input(session: &SessionId, tab: Option<&str>, ev: BrowserInputEvent) -> Result<(), String> {
    let b = engine::current().ok_or("the browser is not running")?;
    let t = pick(session, tab, &b).ok_or("the session has no tab open")?;
    b.touch();
    let call = |method: &'static str, params: Value| {
        let b = b.clone();
        let session = t.session.clone();
        async move {
            match b.conn.call_with_timeout(method, params, Some(&session), Duration::from_secs(3)).await {
                Ok(v) => Ok(v),
                // A dialog the input opened holds the answer back: the input went through.
                Err(super::cdp::CdpError::Timeout(_)) => Ok(Value::Null),
                Err(e) => Err(engine::cdp_message(method, &e)),
            }
        }
    };
    match ev {
        BrowserInputEvent::Mouse { action, x, y, button, buttons, click_count, modifiers } => {
            let kind = match action.as_str() {
                "down" => "mousePressed",
                "up" => "mouseReleased",
                _ => "mouseMoved",
            };
            let button = button.filter(|b| matches!(b.as_str(), "left" | "middle" | "right" | "back" | "forward")).unwrap_or_else(|| "none".into());
            call("Input.dispatchMouseEvent", json!({"type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": click_count, "modifiers": modifiers})).await?;
        }
        BrowserInputEvent::Wheel { x, y, delta_x, delta_y, modifiers } => {
            call("Input.dispatchMouseEvent", json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": delta_x, "deltaY": delta_y, "modifiers": modifiers})).await?;
        }
        BrowserInputEvent::Key { action, key, code, key_code, text, modifiers, location, repeat } => {
            call("Input.dispatchKeyEvent", key_params(&action, &key, &code, key_code, text.as_deref(), modifiers, location, repeat)).await?;
        }
        BrowserInputEvent::Text { text } => {
            call("Input.insertText", json!({"text": text})).await?;
        }
        BrowserInputEvent::Navigate { url } => {
            let policy = b.hub.policy.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let checked = site::checked(&url, &policy)?;
            call("Page.navigate", json!({"url": checked.as_str()})).await?;
        }
        BrowserInputEvent::Back | BrowserInputEvent::Forward => {
            let step = if matches!(ev, BrowserInputEvent::Back) { -1 } else { 1 };
            let h = call("Page.getNavigationHistory", json!({})).await?;
            let index = h.get("currentIndex").and_then(Value::as_i64).unwrap_or(0) + step;
            if let Some(entry) = h.get("entries").and_then(Value::as_array).and_then(|e| usize::try_from(index).ok().and_then(|i| e.get(i))) {
                call("Page.navigateToHistoryEntry", json!({"entryId": entry.get("id")})).await?;
            }
        }
        BrowserInputEvent::Reload => {
            call("Page.reload", json!({})).await?;
        }
        BrowserInputEvent::Stop => {
            call("Page.stopLoading", json!({})).await?;
        }
        BrowserInputEvent::Dialog { accept, text } => {
            let mut p = json!({"accept": accept});
            if let Some(t) = text {
                p["promptText"] = json!(t);
            }
            call("Page.handleJavaScriptDialog", p).await?;
        }
        BrowserInputEvent::Unknown => return Err("unknown input".into()),
    }
    Ok(())
}

/// `Input.dispatchKeyEvent` parameters for a key from a pane: a key that types sends its text
/// (Enter types a carriage return, as a real keyboard does), others are raw key-downs.
#[allow(clippy::too_many_arguments)]
fn key_params(action: &str, key: &str, code: &str, key_code: u32, text: Option<&str>, modifiers: u32, location: u32, repeat: bool) -> Value {
    let commanding = modifiers & (1 | 2 | 4) != 0;
    let text = match text.filter(|t| !t.is_empty() && !commanding) {
        Some(t) => Some(t.to_owned()),
        None if key == "Enter" && !commanding => Some("\r".to_owned()),
        None => None,
    };
    let kind = match (action, &text) {
        ("up", _) => "keyUp",
        (_, Some(_)) => "keyDown",
        _ => "rawKeyDown",
    };
    let mut p = json!({
        "type": kind,
        "key": key,
        "code": code,
        "windowsVirtualKeyCode": key_code,
        "nativeVirtualKeyCode": key_code,
        "modifiers": modifiers,
        "location": location,
        "autoRepeat": repeat,
    });
    if kind == "keyDown"
        && let Some(t) = text
    {
        p["text"] = json!(t);
        p["unmodifiedText"] = json!(t);
    }
    p
}

// ---- the live view --------------------------------------------------------------------------

/// What a client asks to see (`browser_view`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewRequest {
    pub session: Option<SessionId>,
    pub tab: Option<String>,
    /// The pane in CSS pixels.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The pane's device pixel ratio.
    pub scale: Option<f64>,
}

impl ViewRequest {
    fn image_size(&self) -> (u32, u32) {
        let scale = self.scale.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(1.0).clamp(1.0, 3.0);
        let px = |v: Option<u32>, d: u32| ((f64::from(v.unwrap_or(d).max(100)) * scale).round() as u32).min(MAX_IMAGE);
        (px(self.width, 1280), px(self.height, 900))
    }
}

/// What a view sends its client.
#[derive(Clone, Debug, PartialEq)]
pub enum ViewOut {
    Frame { session: SessionId, tab: String, frame: u64, data: String, width: f64, height: f64 },
    State(BrowserViewState),
}

enum Ctrl {
    Ack(u64),
    Update(ViewRequest),
}

/// A client's view of a session's browser; it stops when dropped.
pub struct Viewer {
    ctrl: mpsc::UnboundedSender<Ctrl>,
}

impl Viewer {
    /// Starts showing `req` to `out`.
    pub fn start(req: ViewRequest, out: mpsc::UnboundedSender<ViewOut>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(run_view(req, rx, out));
        Self { ctrl: tx }
    }

    /// The client drew frame `n`.
    pub fn ack(&self, n: u64) {
        let _ = self.ctrl.send(Ctrl::Ack(n));
    }

    /// Another tab, pane size or session.
    pub fn update(&self, req: ViewRequest) {
        let _ = self.ctrl.send(Ctrl::Update(req));
    }
}

/// A screencast of one tab, on a DevTools session of its own.
struct Cast {
    b: Arc<Browser>,
    tab: String,
    target_id: String,
    session: String,
    image: (u32, u32),
    events: mpsc::UnboundedReceiver<Event>,
    /// The pane size (and whether the window was docked) it last fitted its window to.
    fitted: Option<((u32, u32), bool)>,
}

impl Cast {
    async fn start(b: Arc<Browser>, t: &LiveTab, image: (u32, u32)) -> Result<Self, String> {
        activate_tab(&b, &t.target_id).await;
        let attached = b.call("Target.attachToTarget", json!({"targetId": t.target_id, "flatten": true}), None).await?;
        let session = attached.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_owned();
        let (tx, rx) = mpsc::unbounded_channel();
        b.hub.taps.lock().unwrap_or_else(|e| e.into_inner()).insert(session.clone(), tx);
        let cast = Self { b: b.clone(), tab: t.name.clone(), target_id: t.target_id.clone(), session, image, events: rx, fitted: None };
        let started = async {
            cast.b.call("Page.enable", json!({}), Some(&cast.session)).await?;
            // A parked window is never the one the system has in front: the page still acts
            // focused (a caret, focus events), as the user is typing into it.
            let _ = cast.b.call("Emulation.setFocusEmulationEnabled", json!({"enabled": true}), Some(&cast.session)).await;
            cast.b
                .call(
                    "Page.startScreencast",
                    json!({"format": "jpeg", "quality": 75, "maxWidth": image.0, "maxHeight": image.1, "everyNthFrame": 1}),
                    Some(&cast.session),
                )
                .await
        };
        match started.await {
            Ok(_) => Ok(cast),
            Err(e) => {
                cast.stop().await;
                Err(e)
            }
        }
    }

    async fn ack(&self, cdp_frame: i64) {
        let _ = self.b.call("Page.screencastFrameAck", json!({"sessionId": cdp_frame}), Some(&self.session)).await;
    }

    async fn stop(self) {
        let _ = self.b.call("Page.stopScreencast", json!({}), Some(&self.session)).await;
        let _ = self.b.call("Target.detachFromTarget", json!({"sessionId": self.session}), None).await;
        self.b.hub.taps.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.session);
    }

    /// Sizes the window so the page lays out at the pane's size: a parked one, or headless (the
    /// pane is all there is to see); not a window on screen, nor when the agent set a viewport of
    /// its own.
    async fn fit(&mut self, session: &SessionId, pane: (u32, u32), emulated: bool) {
        let docked = is_docked(session);
        if emulated || self.fitted == Some((pane, docked)) {
            return;
        }
        self.fitted = Some((pane, docked));
        if !docked && !self.b.headless {
            return;
        }
        let Some(w) = window_of(&self.b, &self.target_id).await else { return };
        if !self.b.headless && !self.b.parked.lock().unwrap_or_else(|e| e.into_inner()).contains(&w) {
            return;
        }
        // The window's frame and toolbars are not known up front (nor how the system scales a
        // window parked beyond every monitor): measure the page, correct, measure again.
        let num = |v: &Value, path: &[&str]| path.iter().try_fold(v, |v, k| v.get(k)).and_then(Value::as_f64);
        for _ in 0..4 {
            let (Ok(bounds), Ok(metrics)) =
                (self.b.call("Browser.getWindowBounds", json!({"windowId": w}), None).await, self.b.call("Page.getLayoutMetrics", json!({}), Some(&self.session)).await)
            else {
                return;
            };
            let (Some(ww), Some(wh), Some(pw), Some(ph)) = (
                num(&bounds, &["bounds", "width"]),
                num(&bounds, &["bounds", "height"]),
                num(&metrics, &["cssVisualViewport", "clientWidth"]).or_else(|| num(&metrics, &["cssLayoutViewport", "clientWidth"])),
                num(&metrics, &["cssVisualViewport", "clientHeight"]).or_else(|| num(&metrics, &["cssLayoutViewport", "clientHeight"])),
            ) else {
                return;
            };
            let (dw, dh) = (f64::from(pane.0) - pw, f64::from(pane.1) - ph);
            if dw.abs() < 1.5 && dh.abs() < 1.5 {
                return;
            }
            let width = (ww + dw).round().max(200.0) as i64;
            let height = (wh + dh).round().max(150.0) as i64;
            if self.b.call("Browser.setWindowBounds", json!({"windowId": w, "bounds": {"width": width, "height": height}}), None).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }
}

enum Step {
    Ctrl(Option<Ctrl>),
    Cast(Option<Event>),
    Wake,
}

async fn next_event(cast: &mut Option<Cast>) -> Option<Event> {
    match cast {
        Some(c) => c.events.recv().await,
        None => std::future::pending().await,
    }
}

async fn run_view(mut req: ViewRequest, mut ctrl: mpsc::UnboundedReceiver<Ctrl>, out: mpsc::UnboundedSender<ViewOut>) {
    let mut cast: Option<Cast> = None;
    let mut sent: Option<BrowserViewState> = None;
    let mut frames = 0u64;
    // The frame the client has, and the screencast's id for it.
    let mut in_flight: Option<(u64, i64, Instant)> = None;
    // A frame the browser sent while the client still draws the last one (the browser allows
    // two unacknowledged frames): sent when the client is ready, unacknowledged till then, so
    // the browser makes no more meanwhile.
    let mut pending: Option<(i64, ViewOut)> = None;
    let mut refreshed = Instant::now() - TITLES_EVERY;
    loop {
        let notified = CHANGED.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let b = engine::current();
        if let Some(b) = &b
            && req.session.is_some()
            && refreshed.elapsed() >= TITLES_EVERY
        {
            engine::refresh_targets(b).await;
            refreshed = Instant::now();
        }
        let target = match (&req.session, &b) {
            (Some(s), Some(b)) => pick(s, req.tab.as_deref(), b),
            _ => None,
        };
        let state = state_of(req.session.as_ref(), target.as_ref().map(|t| t.name.clone()));
        if sent.as_ref() != Some(&state) {
            if out.send(ViewOut::State(state.clone())).is_err() {
                break;
            }
            sent = Some(state);
        }
        // Follow the tab (and a restarted browser). A window popped out is on screen: nothing to
        // draw in the pane.
        let shown_in_window = sent.as_ref().is_some_and(|s| s.popped && !s.headless);
        let want = b.as_ref().zip(target.as_ref()).filter(|_| !shown_in_window).map(|(b, t)| (b.generation, t.target_id.clone()));
        let image = req.image_size();
        let have = cast.as_ref().map(|c| (c.b.generation, c.target_id.clone()));
        if have != want || cast.as_ref().is_some_and(|c| c.image != image) {
            if let Some(c) = cast.take() {
                c.stop().await;
            }
            in_flight = None;
            pending = None;
            if let (Some(b), Some(t)) = (&b, &target) {
                cast = Cast::start(b.clone(), t, image).await.ok();
            }
        }
        if let (Some(c), Some(s), Some(t)) = (cast.as_mut(), req.session.as_ref(), target.as_ref())
            && let (Some(w), Some(h)) = (req.width, req.height)
        {
            c.fit(s, (w, h), t.emulated).await;
        }
        let step = tokio::select! {
            c = ctrl.recv() => Step::Ctrl(c),
            e = next_event(&mut cast) => Step::Cast(e),
            _ = &mut notified => Step::Wake,
            _ = tokio::time::sleep(Duration::from_millis(400)) => Step::Wake,
        };
        match step {
            Step::Ctrl(None) => break,
            Step::Ctrl(Some(Ctrl::Ack(n))) => {
                if let Some((f, id, _)) = in_flight
                    && f == n
                {
                    in_flight = None;
                    if let Some(c) = &cast {
                        c.ack(id).await;
                    }
                    if !send_pending(&mut pending, &mut in_flight, &out) {
                        break;
                    }
                }
            }
            Step::Ctrl(Some(Ctrl::Update(r))) => req = r,
            Step::Cast(None) => {
                // The tab went away.
                if let Some(c) = cast.take() {
                    c.stop().await;
                }
                in_flight = None;
                pending = None;
            }
            Step::Cast(Some(ev)) => {
                if ev.method == "Page.screencastFrame"
                    && let (Some(c), Some(session)) = (&cast, &req.session)
                {
                    let p = &ev.params;
                    let id = p.get("sessionId").and_then(Value::as_i64).unwrap_or(0);
                    let meta = p.get("metadata").cloned().unwrap_or(Value::Null);
                    let dim = |k: &str| meta.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                    frames += 1;
                    let frame = ViewOut::Frame {
                        session: session.clone(),
                        tab: c.tab.clone(),
                        frame: frames,
                        data: p.get("data").and_then(Value::as_str).unwrap_or_default().to_owned(),
                        width: dim("deviceWidth"),
                        height: dim("deviceHeight"),
                    };
                    if in_flight.is_some() {
                        if let Some((older, _)) = pending.replace((id, frame)) {
                            c.ack(older).await;
                        }
                    } else {
                        if out.send(frame).is_err() {
                            break;
                        }
                        in_flight = Some((frames, id, Instant::now()));
                    }
                }
            }
            Step::Wake => {}
        }
        if let Some((_, id, at)) = in_flight
            && at.elapsed() >= ACK_WAIT
        {
            in_flight = None;
            if let Some(c) = &cast {
                c.ack(id).await;
            }
            if !send_pending(&mut pending, &mut in_flight, &out) {
                break;
            }
        }
    }
    if let Some(c) = cast.take() {
        c.stop().await;
    }
}

/// Sends the frame held back, if any, as the one in flight. False when the client is gone.
fn send_pending(pending: &mut Option<(i64, ViewOut)>, in_flight: &mut Option<(u64, i64, Instant)>, out: &mpsc::UnboundedSender<ViewOut>) -> bool {
    let Some((id, frame)) = pending.take() else { return true };
    let n = match &frame {
        ViewOut::Frame { frame, .. } => *frame,
        ViewOut::State(_) => 0,
    };
    *in_flight = Some((n, id, Instant::now()));
    out.send(frame).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_that_type_send_their_text() {
        let p = key_params("down", "a", "KeyA", 65, Some("a"), 0, 0, false);
        assert_eq!((p["type"].as_str(), p["text"].as_str()), (Some("keyDown"), Some("a")));
        // Enter types a carriage return (forms submit on it).
        let p = key_params("down", "Enter", "Enter", 13, None, 0, 0, false);
        assert_eq!((p["type"].as_str(), p["text"].as_str()), (Some("keyDown"), Some("\r")));
        // With Ctrl, nothing is typed: the shortcut runs.
        let p = key_params("down", "a", "KeyA", 65, Some("a"), 2, 0, false);
        assert_eq!((p["type"].as_str(), p.get("text")), (Some("rawKeyDown"), None));
        let p = key_params("down", "ArrowLeft", "ArrowLeft", 37, None, 0, 0, true);
        assert_eq!((p["type"].as_str(), p["autoRepeat"].as_bool()), (Some("rawKeyDown"), Some(true)));
        let p = key_params("up", "a", "KeyA", 65, Some("a"), 0, 0, false);
        assert_eq!((p["type"].as_str(), p.get("text")), (Some("keyUp"), None));
    }

    #[test]
    fn pictures_follow_the_pane_and_its_pixel_ratio() {
        let r = |w, h, s| ViewRequest { width: Some(w), height: Some(h), scale: Some(s), ..ViewRequest::default() }.image_size();
        assert_eq!(r(700, 900, 1.5), (1050, 1350));
        assert_eq!(r(2000, 1400, 2.0), (2560, 2560), "capped");
        assert_eq!(ViewRequest::default().image_size(), (1280, 900));
    }

    #[test]
    fn docking_follows_the_clients_and_popping_out() {
        let s = SessionId::from("ses_dock_test");
        assert!(!is_docked(&s));
        let claim = claim_dock();
        assert!(is_docked(&s) && has_pane());
        reg().popped.insert(s.clone());
        assert!(!is_docked(&s), "a popped-out window stays on screen");
        reg().popped.remove(&s);
        drop(claim);
        assert!(!is_docked(&s));
    }
}
