//! The browser process every session shares, what its events say about each page, and the page
//! operations the actions are made of.
//!
//! One browser runs per daemon, started on first use and closed after `[browser] idle_minutes`
//! without a call. Each session has its own tabs (`t1`, `t2`…; the first one in a window of its
//! own when the browser is visible). The event handler runs on the pipe's reader thread, so it
//! only records (load state, requests in flight, dialogs, downloads, frames) and answers the
//! requests the URL rules hold back; the actions read those records.

use super::cdp::{CLOSED_EVENT, CdpError, Connection, Event};
use super::devtools;
use super::launch;
use super::secrets::Secrets;
use super::site::{self, UrlPolicy};
use super::snapshot;
use super::view;
use codado_core::SessionId;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Longest a page load is waited for.
pub(crate) const LOAD_CAP: Duration = Duration::from_secs(30);
/// Longest the settle wait after an action runs.
const SETTLE_CAP: Duration = Duration::from_secs(5);
/// How long the network must be quiet to count as settled.
const QUIET: Duration = Duration::from_millis(500);
/// How long a navigation the page asked for may take to start before it is no longer waited for.
const NAV_START_WAIT: Duration = Duration::from_secs(2);
/// Requests running longer than this (long polls, streams) do not hold the settle wait.
const LONG_REQUEST: Duration = Duration::from_secs(2);

/// Longest download kept: a bigger one is cancelled (and a finished one deleted).
pub(crate) const MAX_DOWNLOAD: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct Dialog {
    pub kind: String,
    pub message: String,
}

/// A document the URL rules refused (its address, or the address its name resolved to).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Blocked {
    pub url: String,
    pub why: String,
    /// It was the page's own document (not a frame's).
    pub main: bool,
}

#[derive(Debug)]
pub(crate) struct PageState {
    pub target_id: String,
    /// The main frame's address as its last navigation reported it (the target's address can lag
    /// behind, or run ahead).
    pub url: String,
    pub loading: bool,
    pub lifecycle: Vec<String>,
    pub inflight: HashMap<String, Instant>,
    pub last_net: Instant,
    pub dialog: Option<Dialog>,
    /// Documents the URL rules refused since the last look.
    pub blocked: Vec<Blocked>,
    /// Main-frame navigations so far.
    pub navs: u64,
    /// The page asked to navigate (a form sent, a script set the address) and the load has not
    /// started yet.
    pub nav_requested: Option<Instant>,
    /// A person has the page (a hand-off, or the window popped out): codado lets go of it (see
    /// [`let_go`]).
    pub let_go: bool,
    pub crashed: bool,
    /// Frame ids seen in this page (for telling whose a download is).
    pub frames: Vec<String>,
    /// Console messages and uncaught errors (when recorded).
    pub console: devtools::Console,
    /// Requests.
    pub network: devtools::Network,
}

impl PageState {
    fn new(target_id: &str) -> Self {
        Self {
            target_id: target_id.to_owned(),
            url: String::new(),
            loading: false,
            lifecycle: Vec::new(),
            inflight: HashMap::new(),
            last_net: Instant::now(),
            dialog: None,
            blocked: Vec::new(),
            navs: 0,
            nav_requested: None,
            let_go: false,
            crashed: false,
            frames: vec![target_id.to_owned()],
            console: devtools::Console::default(),
            network: devtools::Network::default(),
        }
    }
}

/// A CDP session attached to an out-of-process iframe (or a worker) of a page.
#[derive(Clone, Debug)]
pub(crate) struct ChildSession {
    pub page: String,
    pub parent: String,
    pub frame_id: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TargetInfo {
    pub kind: String,
    pub url: String,
    pub title: String,
    pub opener: Option<String>,
    pub context: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Download {
    pub guid: String,
    pub frame_id: String,
    pub name: String,
    pub state: String,
    pub received: u64,
    pub total: u64,
    /// Cancelled for being bigger than [`MAX_DOWNLOAD`].
    pub too_big: bool,
}

#[derive(Default)]
pub(crate) struct HubState {
    pub pages: HashMap<String, PageState>,
    pub children: HashMap<String, ChildSession>,
    pub targets: HashMap<String, TargetInfo>,
    pub downloads: Vec<Download>,
    /// Sessions the browser attached to new pages by itself (see [`start`]), by target: they
    /// hold a page's first requests to the URL rules, before codado adopts it.
    pub guards: HashMap<String, Vec<String>>,
}

/// What the event handler records; shared by the handler thread and the actions.
#[derive(Default)]
pub(crate) struct Hub {
    pub state: Mutex<HubState>,
    pub notify: Notify,
    conn: OnceLock<Weak<Connection>>,
    pub policy: Mutex<UrlPolicy>,
    pub closed: AtomicBool,
    /// DevTools sessions of clients' live views: their events go there, nowhere else.
    pub taps: Mutex<HashMap<String, tokio::sync::mpsc::UnboundedSender<Event>>>,
}

impl Hub {
    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn reply(&self, method: &str, params: Value, session: Option<&str>) {
        if let Some(c) = self.conn.get().and_then(Weak::upgrade) {
            c.notify(method, params, session);
        }
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_owned()
}

/// The page a CDP session belongs to (itself, the page of an iframe session, or the page a guard
/// session watches).
fn page_of(st: &HubState, session: &str) -> Option<String> {
    if st.pages.contains_key(session) {
        return Some(session.to_owned());
    }
    if let Some(c) = st.children.get(session) {
        return Some(c.page.clone());
    }
    let target = st.guards.iter().find(|(_, g)| g.iter().any(|s| s == session)).map(|(t, _)| t)?;
    st.pages.iter().find(|(_, ps)| ps.target_id == *target).map(|(s, _)| s.clone())
}

/// A request the URL rules hold: let through, or failed (a refused document is recorded on its
/// page). Pages are judged by the rules as they are; parts of a page (images, scripts, requests)
/// only when they are `http` or `https`. A document that is not `http` or `https` at all (a
/// `blob:` or `data:` frame, `about:blank`: the page's own content, no address to judge) is let
/// through: failing it would blank a part of the page codado has no rule about.
fn on_request_paused(hub: &Hub, ev: &Event) {
    let p = &ev.params;
    let id = s(p, "requestId");
    let url = p.get("request").map(|r| s(r, "url")).unwrap_or_default();
    let document = s(p, "resourceType") == "Document";
    let policy = hub.policy.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // A document with no scheme to judge (a `blob:` or `data:` frame, `about:blank`: the page's own
    // content) is let through: failing it would blank a part of the page codado has no rule about.
    let judged = !document || url::Url::parse(url.trim()).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
    let verdict = if !judged {
        Ok(())
    } else if document {
        site::checked(&url, &policy).map(|_| ())
    } else {
        site::subresource_checked(&url, &policy)
    };
    let sess = ev.session.as_deref();
    match verdict {
        Ok(()) => hub.reply("Fetch.continueRequest", json!({"requestId": id}), sess),
        Err(why) => {
            hub.reply("Fetch.failRequest", json!({"requestId": id, "errorReason": "BlockedByClient"}), sess);
            if !document {
                return;
            }
            let frame = s(p, "frameId");
            let mut st = hub.lock();
            if let Some(page) = page_of(&st, sess.unwrap_or(""))
                && let Some(ps) = st.pages.get_mut(&page)
            {
                let main = frame.is_empty() || frame == ps.target_id;
                ps.blocked.push(Blocked { url, why, main });
            }
        }
    }
}

/// A document arrived from the address `response` names: one the URL rules refuse there (a name
/// that resolved to a link-local, cloud-metadata or unlisted private address, or to codado's own
/// port) is stopped and its frame left blank, and the reason recorded on its page.
fn on_document_response(hub: &Hub, sess: &str, p: &Value) {
    let Some(resp) = p.get("response") else { return };
    let url = s(resp, "url");
    let ip = s(resp, "remoteIPAddress");
    let port = resp.get("remotePort").and_then(Value::as_u64).and_then(|n| u16::try_from(n).ok());
    let policy = hub.policy.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Err(why) = site::remote_checked(&url, &ip, port, &policy) else { return };
    let frame = s(p, "frameId");
    let main = {
        let mut st = hub.lock();
        let Some(page) = page_of(&st, sess) else { return };
        let Some(ps) = st.pages.get_mut(&page) else { return };
        if ps.let_go {
            return;
        }
        let main = frame.is_empty() || (frame == ps.target_id && page == sess);
        ps.blocked.push(Blocked { url, why, main });
        main
    };
    // Queued before the page's next messages are handled: the document never shows.
    if main {
        hub.reply("Page.stopLoading", json!({}), Some(sess));
    }
    let mut params = json!({"url": "about:blank"});
    if !frame.is_empty() {
        params["frameId"] = json!(frame);
    }
    hub.reply("Page.navigate", params, Some(sess));
}

pub(crate) fn on_event(hub: &Hub, ev: Event) {
    // Held requests are answered whichever session they came on (a live view's too): one left
    // unanswered would never load.
    if ev.method == "Fetch.requestPaused" {
        on_request_paused(hub, &ev);
        hub.notify.notify_waiters();
        return;
    }
    if let Some(sess) = ev.session.clone() {
        let mut taps = hub.taps.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = taps.get(&sess) {
            if tx.send(ev).is_err() {
                taps.remove(&sess);
            }
            return;
        }
    }
    let p = &ev.params;
    let sess = ev.session.as_deref().unwrap_or("");
    match ev.method.as_str() {
        CLOSED_EVENT => hub.closed.store(true, Ordering::SeqCst),
        "Target.attachedToTarget" => {
            let child = p.get("sessionId").and_then(Value::as_str).unwrap_or("").to_owned();
            let info = p.get("targetInfo").cloned().unwrap_or(Value::Null);
            let kind = s(&info, "type");
            let waiting = p.get("waitingForDebugger").and_then(Value::as_bool).unwrap_or(false);
            let mut left_alone = false;
            if sess.is_empty() && kind == "page" && waiting {
                // A new page the browser attached to by itself (see `start`): a tab, or a popup a
                // page opened. Its requests are held to the URL rules before it runs, its first
                // navigation included; codado adopts it later. A popup of a page the user has
                // (see `let_go`) is theirs too.
                let target = s(&info, "targetId");
                let opener = s(&info, "openerId");
                let let_go = {
                    let mut st = hub.lock();
                    st.guards.entry(target.clone()).or_default().push(child.clone());
                    st.pages.values().any(|ps| (ps.target_id == target || (!opener.is_empty() && ps.target_id == opener)) && ps.let_go)
                };
                if !let_go {
                    // The same guards the adopted session gets: a page before `adopt` runs its
                    // requests through Fetch and holds its own cross-site frames too.
                    hub.reply("Network.enable", json!({}), Some(&child));
                    hub.reply("Fetch.enable", fetch_patterns(), Some(&child));
                    hub.reply("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}), Some(&child));
                }
            }
            if kind == "iframe" && !sess.is_empty() {
                let (page, let_go) = {
                    let st = hub.lock();
                    let page = page_of(&st, sess);
                    let let_go = page.as_ref().is_some_and(|page| st.pages.get(page).is_some_and(|ps| ps.let_go));
                    (page, let_go)
                };
                if let_go {
                    // A person has this page: its frames run unwatched (see `let_go`). The frame
                    // starts, then the session leaves it.
                    hub.reply("Runtime.runIfWaitingForDebugger", json!({}), Some(&child));
                    hub.reply("Target.detachFromTarget", json!({"sessionId": child}), Some(sess));
                    left_alone = true;
                } else if let Some(page) = page {
                    let frame_id = s(&info, "targetId");
                    let mut st = hub.lock();
                    st.children.insert(child.clone(), ChildSession { page: page.clone(), parent: sess.to_owned(), frame_id: frame_id.clone() });
                    if let Some(ps) = st.pages.get_mut(&page) {
                        ps.frames.push(frame_id);
                    }
                    drop(st);
                    // Queued in order on the pipe, so the frame runs only once its requests are
                    // held to the URL rules.
                    hub.reply("Network.enable", json!({}), Some(&child));
                    hub.reply("Fetch.enable", fetch_patterns(), Some(&child));
                    hub.reply("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}), Some(&child));
                }
            }
            if !left_alone && waiting {
                hub.reply("Runtime.runIfWaitingForDebugger", json!({}), Some(&child));
            }
        }
        "Target.detachedFromTarget" => {
            let child = s(p, "sessionId");
            let mut st = hub.lock();
            st.children.remove(&child);
            for g in st.guards.values_mut() {
                g.retain(|s| *s != child);
            }
            st.guards.retain(|_, g| !g.is_empty());
            if let Some(ps) = st.pages.get_mut(&child) {
                ps.crashed = true;
            }
        }
        "Target.targetCreated" | "Target.targetInfoChanged" => {
            if let Some(info) = p.get("targetInfo") {
                let id = s(info, "targetId");
                let t = TargetInfo {
                    kind: s(info, "type"),
                    url: s(info, "url"),
                    title: s(info, "title"),
                    opener: info.get("openerId").and_then(Value::as_str).map(str::to_owned),
                    context: info.get("browserContextId").and_then(Value::as_str).map(str::to_owned),
                };
                hub.lock().targets.insert(id, t);
            }
        }
        "Target.targetDestroyed" => {
            let id = s(p, "targetId");
            let mut st = hub.lock();
            st.targets.remove(&id);
            st.guards.remove(&id);
            for ps in st.pages.values_mut().filter(|ps| ps.target_id == id) {
                ps.crashed = true;
            }
        }
        "Target.targetCrashed" | "Inspector.targetCrashed" => {
            let id = s(p, "targetId");
            let mut st = hub.lock();
            for (k, ps) in st.pages.iter_mut() {
                if ps.target_id == id || k == sess {
                    ps.crashed = true;
                }
            }
        }
        "Page.frameStartedLoading" | "Page.frameStoppedLoading" => {
            let frame = s(p, "frameId");
            let mut st = hub.lock();
            if let Some(ps) = st.pages.get_mut(sess)
                && ps.target_id == frame
            {
                ps.loading = ev.method == "Page.frameStartedLoading";
                ps.nav_requested = None;
                ps.last_net = Instant::now();
            }
        }
        "Page.frameRequestedNavigation" => {
            let mut st = hub.lock();
            if let Some(ps) = st.pages.get_mut(sess)
                && ps.target_id == s(p, "frameId")
                && s(p, "disposition") == "currentTab"
            {
                ps.nav_requested = Some(Instant::now());
            }
        }
        "Page.frameNavigated" => {
            if let Some(frame) = p.get("frame") {
                let policy = hub.policy.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let mut st = hub.lock();
                let mut console = None;
                if let Some(ps) = st.pages.get_mut(sess) {
                    let id = s(frame, "id");
                    if frame.get("parentId").is_none() {
                        ps.navs += 1;
                        ps.url = s(frame, "url");
                        console = devtools::on_navigation(&mut ps.console, &s(frame, "url"), &policy);
                    } else if !ps.frames.contains(&id) {
                        ps.frames.push(id);
                    }
                }
                drop(st);
                // Queued on the pipe before the page's next messages are handled.
                match console {
                    Some(true) => {
                        hub.reply("Runtime.enable", json!({}), Some(sess));
                        hub.reply("Log.enable", json!({}), Some(sess));
                    }
                    Some(false) => {
                        hub.reply("Runtime.disable", json!({}), Some(sess));
                        hub.reply("Log.disable", json!({}), Some(sess));
                    }
                    None => {}
                }
            }
        }
        "Runtime.consoleAPICalled"
        | "Runtime.exceptionThrown"
        | "Log.entryAdded"
        | "Runtime.executionContextCreated"
        | "Runtime.executionContextDestroyed"
        | "Runtime.executionContextsCleared" => {
            let mut st = hub.lock();
            if let Some(page) = page_of(&st, sess)
                && let Some(ps) = st.pages.get_mut(&page)
            {
                let main_frame = ps.target_id.clone();
                devtools::console_event(&mut ps.console, &main_frame, page == sess, &ev.method, p);
            }
        }
        "Network.responseReceived" | "Network.requestServedFromCache" => {
            {
                let mut st = hub.lock();
                if let Some(page) = page_of(&st, sess)
                    && let Some(ps) = st.pages.get_mut(&page)
                {
                    devtools::network_event(&mut ps.network, sess, &ev.method, p);
                }
            }
            if ev.method == "Network.responseReceived" && s(p, "type") == "Document" {
                on_document_response(hub, sess, p);
            }
        }
        "Page.navigatedWithinDocument" => {
            let mut st = hub.lock();
            if let Some(ps) = st.pages.get_mut(sess)
                && ps.target_id == s(p, "frameId")
            {
                ps.url = s(p, "url");
            }
        }
        "Page.lifecycleEvent" => {
            let frame = s(p, "frameId");
            let name = s(p, "name");
            let mut st = hub.lock();
            if let Some(ps) = st.pages.get_mut(sess)
                && ps.target_id == frame
            {
                if name == "init" {
                    ps.lifecycle.clear();
                }
                ps.lifecycle.push(name);
            }
        }
        "Page.javascriptDialogOpening" => {
            let mut st = hub.lock();
            if let Some(page) = page_of(&st, sess)
                && let Some(ps) = st.pages.get_mut(&page)
            {
                ps.dialog = Some(Dialog { kind: s(p, "type"), message: s(p, "message") });
            }
        }
        "Page.javascriptDialogClosed" => {
            let mut st = hub.lock();
            if let Some(page) = page_of(&st, sess)
                && let Some(ps) = st.pages.get_mut(&page)
            {
                ps.dialog = None;
            }
        }
        "Network.requestWillBeSent" | "Network.loadingFinished" | "Network.loadingFailed" => {
            let id = s(p, "requestId");
            let kind = s(p, "type");
            let mut st = hub.lock();
            if let Some(page) = page_of(&st, sess)
                && let Some(ps) = st.pages.get_mut(&page)
            {
                devtools::network_event(&mut ps.network, sess, &ev.method, p);
                if ev.method == "Network.requestWillBeSent" {
                    if !matches!(kind.as_str(), "WebSocket" | "EventSource" | "Ping") {
                        ps.inflight.insert(id, Instant::now());
                    }
                } else {
                    ps.inflight.remove(&id);
                }
                ps.last_net = Instant::now();
            }
        }
        "Browser.downloadWillBegin" => {
            hub.lock().downloads.push(Download {
                guid: s(p, "guid"),
                frame_id: s(p, "frameId"),
                name: s(p, "suggestedFilename"),
                state: "inProgress".into(),
                received: 0,
                total: 0,
                too_big: false,
            });
        }
        "Browser.downloadProgress" => {
            let guid = s(p, "guid");
            let mut st = hub.lock();
            let mut cancel = None;
            if let Some(d) = st.downloads.iter_mut().find(|d| d.guid == guid) {
                d.state = s(p, "state");
                d.received = p.get("receivedBytes").and_then(Value::as_f64).unwrap_or(0.0) as u64;
                d.total = p.get("totalBytes").and_then(Value::as_f64).unwrap_or(0.0) as u64;
                if d.state == "inProgress" && !d.too_big && d.received.max(d.total) > MAX_DOWNLOAD {
                    d.too_big = true;
                    cancel = Some(d.frame_id.clone());
                }
            }
            if let Some(frame) = cancel {
                // In the browser context of the page that started it: the default one, or a private
                // window's (asked in both; the wrong one only answers with an error).
                let context = st
                    .pages
                    .values()
                    .find(|ps| ps.target_id == frame || ps.frames.contains(&frame))
                    .and_then(|ps| st.targets.get(&ps.target_id))
                    .and_then(|t| t.context.clone());
                drop(st);
                hub.reply("Browser.cancelDownload", json!({"guid": guid}), None);
                if let Some(c) = context {
                    hub.reply("Browser.cancelDownload", json!({"guid": guid, "browserContextId": c}), None);
                }
            }
        }
        _ => {}
    }
    hub.notify.notify_waiters();
}

/// A person takes the page over (a hand-off they agreed to, or the window they popped out):
/// codado lets go of it, so it runs as in any browser in their hands. Its requests are no longer
/// held to the URL rules (they are the person's), its frames (a sign-in provider's, a security
/// check's) are no longer watched, and no new frame is. codado keeps only what tells it where
/// the page is and whether it is done (page events, a script world of its own the page cannot
/// see). [`take_back`] undoes it before the agent acts again.
pub(crate) async fn let_go(b: &Browser, page: &str) {
    let mut children: Vec<(String, String)> = {
        let mut st = b.hub.lock();
        let Some(ps) = st.pages.get_mut(page) else { return };
        if ps.let_go {
            return;
        }
        ps.let_go = true;
        ps.nav_requested = None;
        ps.inflight.clear();
        st.children.iter().filter(|(_, c)| c.page == page).map(|(cs, c)| (cs.clone(), c.parent.clone())).collect()
    };
    // No frame that starts from now on is attached to (one that starts meanwhile is let go as it
    // attaches: see `Target.attachedToTarget`).
    let _ = b.call("Target.setAutoAttach", json!({"autoAttach": false, "waitForDebuggerOnStart": false, "flatten": true}), Some(page)).await;
    // Frames inside frames first, each through the session that attached it.
    while !children.is_empty() {
        let leaves: Vec<(String, String)> = children.iter().filter(|(cs, _)| !children.iter().any(|(_, parent)| parent == cs)).cloned().collect();
        let leaves = if leaves.is_empty() { std::mem::take(&mut children) } else { leaves };
        for (child, parent) in &leaves {
            let _ = b.call("Fetch.disable", json!({}), Some(child)).await;
            let _ = b.call("Target.detachFromTarget", json!({"sessionId": child}), Some(parent)).await;
            b.hub.lock().children.remove(child);
        }
        children.retain(|c| !leaves.contains(c));
    }
    let _ = b.call("Fetch.disable", json!({}), Some(page)).await;
    let _ = b.call("Network.disable", json!({}), Some(page)).await;
}

/// The agent acts on the page again (see [`let_go`]): its requests are held to the URL rules and
/// its frames watched as before. An address the page moved to meanwhile that the rules refuse is
/// left for a blank page; the reason comes back.
pub(crate) async fn take_back(b: &Browser, page: &str, target_id: &str) -> Option<String> {
    {
        let mut st = b.hub.lock();
        let ps = st.pages.get_mut(page)?;
        if !ps.let_go {
            return None;
        }
        ps.let_go = false;
        ps.last_net = Instant::now();
    }
    let _ = b.call("Network.enable", json!({}), Some(page)).await;
    let _ = b.call("Fetch.enable", fetch_patterns(), Some(page)).await;
    // Frames there now are attached (and their requests held) as they would have been.
    let _ = b.call("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}), Some(page)).await;
    refresh_targets(b).await;
    let url = b.hub.lock().targets.get(target_id).map(|t| t.url.clone()).unwrap_or_default();
    let policy = b.hub.policy.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if url.is_empty() || url == "about:blank" {
        return None;
    }
    match site::checked(&url, &policy) {
        Ok(_) => None,
        Err(why) => {
            let _ = b.call("Page.navigate", json!({"url": "about:blank"}), Some(page)).await;
            refresh_targets(b).await;
            let why = why.trim_start_matches("Error: ").trim_end_matches('.');
            Some(format!("While the user had the page it moved to {}, which codado does not visit ({why}): the tab was cleared.", devtools::mask_url(&url)))
        }
    }
}

/// Whether a person has this page (see [`let_go`]).
pub(crate) fn is_let_go(b: &Browser, page: &str) -> bool {
    b.hub.lock().pages.get(page).is_some_and(|ps| ps.let_go)
}

/// Reads the pages' titles and addresses afresh (the browser reports a changed title only now
/// and then).
pub(crate) async fn refresh_targets(b: &Browser) {
    let Ok(r) = b.call("Target.getTargets", json!({}), None).await else { return };
    let mut st = b.hub.lock();
    for info in r.get("targetInfos").and_then(Value::as_array).into_iter().flatten() {
        if let Some(t) = st.targets.get_mut(&s(info, "targetId")) {
            t.title = s(info, "title");
            t.url = s(info, "url");
        }
    }
}

/// The requests held to the URL rules: every document, and every part of a page whose address
/// could be one the rules refuse as written (an IP address, `localhost`, a metadata name, a user
/// name in it). Other parts go straight through, so ordinary pages load as fast as ever.
fn fetch_patterns() -> Value {
    let mut patterns = vec![json!({"urlPattern": "*", "resourceType": "Document", "requestStage": "Request"})];
    for scheme in ["http", "https"] {
        let hosts = ["[*", "localhost*", "*.localhost*", "metadata*", "instance-data*", "*@*"].into_iter().map(str::to_owned).chain((0..10).map(|d| format!("{d}*")));
        for host in hosts {
            patterns.push(json!({"urlPattern": format!("{scheme}://{host}"), "requestStage": "Request"}));
        }
    }
    json!({ "patterns": patterns })
}

/// How the browser is to be started.
#[derive(Clone, Debug)]
pub(crate) struct LaunchSpec {
    pub exe: PathBuf,
    pub name: String,
    pub profile: PathBuf,
    pub headless: bool,
    /// `[browser] insecure`.
    pub insecure: bool,
    pub log: PathBuf,
    pub downloads: PathBuf,
    pub idle: Duration,
    pub policy: UrlPolicy,
    /// Tests: nothing but loopback addresses resolve.
    pub offline: bool,
}

pub(crate) struct Browser {
    pub conn: Arc<Connection>,
    pub hub: Arc<Hub>,
    process: Mutex<launch::Process>,
    pub user_agent: String,
    pub headless: bool,
    pub insecure: bool,
    pub exe: PathBuf,
    profile: PathBuf,
    /// Which start of the browser this is: tabs of an earlier one are gone.
    pub generation: u64,
    pub downloads: PathBuf,
    /// Calls using it right now (it is not closed for idleness meanwhile).
    pub busy: AtomicUsize,
    last_used: Mutex<Instant>,
    /// The browser's process id (its windows are found by it).
    pub pid: u32,
    /// Held while a session opens a window, so the new system window is told apart.
    pub creating: tokio::sync::Mutex<()>,
    /// DevTools window ids → system window handles (`None`: not found; it is not looked for again).
    pub windows: Mutex<HashMap<i64, Option<u64>>>,
    /// Windows parked off screen for a client's pane (DevTools window ids).
    pub parked: Mutex<HashSet<i64>>,
}

impl Browser {
    pub(crate) async fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value, String> {
        self.conn.call(method, params, session).await.map_err(|e| cdp_message(method, &e))
    }

    pub(crate) fn touch(&self) {
        *self.last_used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn idle_for(&self) -> Duration {
        self.last_used.lock().unwrap_or_else(|e| e.into_inner()).elapsed()
    }

    pub(crate) fn alive(&self) -> bool {
        !self.conn.is_closed() && !self.hub.closed.load(Ordering::SeqCst)
    }

    async fn close(&self) {
        let _ = self.conn.call_with_timeout("Browser.close", json!({}), None, Duration::from_secs(5)).await;
        self.conn.shut();
        let mut p = self.process.lock().unwrap_or_else(|e| e.into_inner());
        if !p.wait_exit(5000) {
            p.kill();
            // Until it is gone it holds the profile, and a browser started on it ends at once.
            p.wait_exit(10_000);
        }
    }
}

pub(crate) fn cdp_message(method: &str, e: &CdpError) -> String {
    match e {
        CdpError::Closed => "Error: the browser closed (or crashed). The next call starts it again; its tabs are gone.".to_owned(),
        CdpError::Timeout(_) => format!("Error: the browser did not answer ({method}) in time; the page may be frozen."),
        CdpError::Protocol { message, .. } => format!("Error: {message} ({method})"),
    }
}

static BROWSER: tokio::sync::Mutex<Option<Arc<Browser>>> = tokio::sync::Mutex::const_new(None);
/// The running browser for those that only look (live views), never starting one.
static CURRENT: Mutex<Weak<Browser>> = Mutex::new(Weak::new());

/// The running browser, if any (it is not started).
pub(crate) fn current() -> Option<Arc<Browser>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).upgrade().filter(|b| b.alive())
}

/// The addresses a tab may be at (see [`Page::urls`]).
pub(crate) fn tab_urls(st: &HubState, target_id: &str, session: &str) -> Vec<String> {
    let mut v = vec![st.targets.get(target_id).map(|t| t.url.clone()).unwrap_or_default()];
    if let Some(ps) = st.pages.get(session)
        && !ps.url.is_empty()
        && ps.url != v[0]
    {
        v.push(ps.url.clone());
    }
    v
}

/// The addresses a tab of the running browser may be at now, if the browser is the start
/// `generation` names (a permission prompt reads them without waiting for the browser).
pub(crate) fn live_urls(generation: u64, target_id: &str, session: &str) -> Option<Vec<String>> {
    let b = current()?;
    if b.generation != generation {
        return None;
    }
    let st = b.hub.lock();
    st.targets.contains_key(target_id).then(|| tab_urls(&st, target_id, session))
}
static GENERATION: AtomicU64 = AtomicU64::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);

/// The running browser's process id (its windows are codado's own: the desktop tool leaves them
/// alone).
pub fn running_pid() -> Option<u32> {
    current().map(|b| b.pid)
}

/// Whether codado's browser is running.
pub fn running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// The running browser, started if needed. A browser whose window mode (or `insecure`) no longer
/// matches the settings is restarted when no call is using it.
pub(crate) async fn get(spec: &LaunchSpec) -> Result<Arc<Browser>, String> {
    let mut slot = BROWSER.lock().await;
    let mut replaces = false;
    if let Some(b) = slot.as_ref() {
        *b.hub.policy.lock().unwrap_or_else(|e| e.into_inner()) = spec.policy.clone();
        let stale = b.headless != spec.headless || b.insecure != spec.insecure || b.exe != spec.exe || b.profile != spec.profile;
        if b.alive() && !(stale && b.busy.load(Ordering::SeqCst) == 0) {
            b.touch();
            return Ok(b.clone());
        }
        let old = slot.take();
        RUNNING.store(false, Ordering::SeqCst);
        if let Some(old) = old {
            old.close().await;
            replaces = true;
        }
    }
    let b = match start(spec).await {
        // On a busy computer something of the old one may still hold the profile for a moment.
        Err(e) if replaces => {
            tracing::info!("the browser did not start right after the last one closed, trying once more: {e}");
            tokio::time::sleep(Duration::from_secs(1)).await;
            start(spec).await?
        }
        r => r?,
    };
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&b);
    *slot = Some(b.clone());
    RUNNING.store(true, Ordering::SeqCst);
    tokio::spawn(idle_closer(Arc::downgrade(&b), spec.idle));
    Ok(b)
}

/// Closes codado's browser if it runs (Settings: clearing the profile, turning the tool off).
pub async fn shutdown() {
    let old = BROWSER.lock().await.take();
    RUNNING.store(false, Ordering::SeqCst);
    if let Some(b) = old {
        b.close().await;
    }
}

async fn idle_closer(b: Weak<Browser>, idle: Duration) {
    loop {
        tokio::time::sleep(Duration::from_secs(15).min(idle)).await;
        let Some(strong) = b.upgrade() else { return };
        if !strong.alive() {
            return;
        }
        if strong.busy.load(Ordering::SeqCst) > 0 || strong.idle_for() < idle {
            continue;
        }
        drop(strong);
        let mut slot = BROWSER.lock().await;
        let same = slot.as_ref().zip(b.upgrade()).is_some_and(|(a, c)| Arc::ptr_eq(a, &c));
        if same && slot.as_ref().is_some_and(|s| s.busy.load(Ordering::SeqCst) == 0 && s.idle_for() >= idle) {
            let old = slot.take();
            RUNNING.store(false, Ordering::SeqCst);
            drop(slot);
            if let Some(old) = old {
                tracing::info!("closing the idle browser");
                old.close().await;
            }
            return;
        }
    }
}

async fn start(spec: &LaunchSpec) -> Result<Arc<Browser>, String> {
    let hub = Arc::new(Hub::default());
    *hub.policy.lock().unwrap_or_else(|e| e.into_inner()) = spec.policy.clone();
    let h = hub.clone();
    let exe = spec.exe.clone();
    let profile = spec.profile.clone();
    let log = spec.log.clone();
    let (headless, offline, insecure) = (spec.headless, spec.offline, spec.insecure);
    let launched = tokio::task::spawn_blocking(move || launch::launch(&exe, &profile, headless, offline, insecure, &log, None, Arc::new(move |e| on_event(&h, e))))
        .await
        .map_err(|e| format!("Error: could not start the browser: {e}"))??;
    let _ = hub.conn.set(Arc::downgrade(&launched.conn));
    let conn = launched.conn.clone();
    let pid = launched.process.pid();
    let version = match conn.call_with_timeout("Browser.getVersion", json!({}), None, Duration::from_secs(30)).await {
        Ok(v) => v,
        Err(e) => {
            let mut p = launched.process;
            p.kill();
            return Err(match e {
                CdpError::Closed => format!(
                    "Error: {} started and closed at once. Another window may be using codado's browser profile ({}): close it and retry. The browser's own log: {}",
                    spec.name,
                    spec.profile.display(),
                    spec.log.display()
                ),
                other => format!("Error: {} did not answer on its DevTools pipe ({other}). Is it a Chromium-based browser? Its log: {}", spec.name, spec.log.display()),
            });
        }
    };
    let _ = std::fs::remove_dir_all(&spec.downloads);
    let _ = std::fs::create_dir_all(&spec.downloads);
    let setup = async {
        conn.call("Target.setDiscoverTargets", json!({"discover": true}), None).await?;
        // Every new page (a tab, or a popup a page opens) waits until its requests are held to the
        // URL rules, its first navigation included (see `Target.attachedToTarget`); one is never
        // left waiting.
        conn.call("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": [{"type": "page"}]}), None).await?;
        conn.call("Browser.setDownloadBehavior", json!({"behavior": "allowAndName", "downloadPath": spec.downloads.to_string_lossy(), "eventsEnabled": true}), None).await
    };
    if let Err(e) = setup.await {
        let mut p = launched.process;
        p.kill();
        return Err(cdp_message("setup", &e));
    }
    Ok(Arc::new(Browser {
        conn,
        hub,
        process: Mutex::new(launched.process),
        user_agent: s(&version, "userAgent"),
        headless: spec.headless,
        insecure: spec.insecure,
        exe: spec.exe.clone(),
        profile: spec.profile.clone(),
        generation: GENERATION.fetch_add(1, Ordering::SeqCst) + 1,
        downloads: spec.downloads.clone(),
        busy: AtomicUsize::new(0),
        last_used: Mutex::new(Instant::now()),
        pid,
        creating: tokio::sync::Mutex::new(()),
        windows: Mutex::new(HashMap::new()),
        parked: Mutex::new(HashSet::new()),
    }))
}

/// A use of the browser: counted busy while alive.
pub(crate) struct Lease(pub Arc<Browser>);

impl Lease {
    pub(crate) fn new(b: Arc<Browser>) -> Self {
        b.busy.fetch_add(1, Ordering::SeqCst);
        b.touch();
        Self(b)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.touch();
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

/// An element a ref names.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RefNode {
    pub session: String,
    pub frame_id: String,
    pub backend: i64,
}

/// How the latest screenshot maps back to the page: page CSS pixels = origin + image pixels × f.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shot {
    pub fx: f64,
    pub fy: f64,
    pub ox: f64,
    pub oy: f64,
}

#[derive(Debug)]
pub(crate) struct Tab {
    pub name: String,
    pub target_id: String,
    pub session: String,
    pub private: bool,
    pub refs: HashMap<String, RefNode>,
    pub by_node: HashMap<(String, i64), String>,
    pub next_ref: u32,
    pub ref_navs: u64,
    pub shot: Option<Shot>,
    pub worlds: HashMap<(String, String), i64>,
    /// Passwords typed into the session's tabs (the session's list): never shown.
    pub secrets: Secrets,
    /// Fields codado typed a password into, with the navigation count of the page then.
    pub filled: Vec<(RefNode, u64)>,
    /// Its viewport, touch and color scheme, as `viewport` last set them.
    pub emulation: devtools::Emulation,
}

/// What one session keeps between calls.
#[derive(Debug, Default)]
pub(crate) struct SessionState {
    /// The codado session these tabs belong to.
    pub owner: Option<SessionId>,
    pub generation: u64,
    pub tabs: Vec<Tab>,
    pub current: Option<String>,
    pub next_tab: u32,
    pub private_ctx: Option<String>,
    pub window_open: bool,
    /// Downloads already reported (guids).
    pub downloads_seen: Vec<String>,
    /// Downloads saved for this session: (name, path, bytes).
    pub saved: Vec<(String, PathBuf, u64)>,
    /// Passwords codado typed into any of the session's tabs (each tab holds the same list).
    pub secrets: Secrets,
}

impl SessionState {
    pub(crate) fn tab_index(&self, name: &str) -> Option<usize> {
        self.tabs.iter().position(|t| t.name == name)
    }
}

/// Ends a session's private window: its context (cookies, storage, cache) is thrown away.
pub(crate) async fn dispose_private(b: &Browser, state: &mut SessionState) {
    let Some(ctx) = state.private_ctx.take() else { return };
    let gone: Vec<String> = state.tabs.iter().filter(|t| t.private).map(|t| t.session.clone()).collect();
    state.tabs.retain(|t| !t.private);
    {
        let mut st = b.hub.lock();
        for s in &gone {
            st.pages.remove(s);
        }
    }
    if state.current.as_deref().is_some_and(|c| state.tab_index(c).is_none()) {
        state.current = state.tabs.last().map(|t| t.name.clone());
    }
    let _ = b.call("Target.disposeBrowserContext", json!({"browserContextId": ctx}), None).await;
}

/// Disposes the private window of a session whose state was dropped (`generation`: the browser
/// start it was made in), without waiting.
pub(crate) fn dispose_private_later(mut state: SessionState) {
    if state.private_ctx.is_none() {
        return;
    }
    let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
    rt.spawn(async move {
        if let Some(b) = current()
            && b.generation == state.generation
        {
            dispose_private(&b, &mut state).await;
        }
    });
}

/// Opens a tab (a page target) and attaches to it. A private tab's downloads are refused when
/// `deny_downloads` (read-only agents).
pub(crate) async fn open_tab(b: &Browser, state: &mut SessionState, private: bool, deny_downloads: bool) -> Result<usize, String> {
    let mut params = json!({"url": "about:blank"});
    if private {
        if state.private_ctx.is_none() {
            let c = b.call("Target.createBrowserContext", json!({"disposeOnDetach": false}), None).await?;
            let ctx = s(&c, "browserContextId");
            // Downloads of a private window land where the others do, named by codado (or nowhere).
            let behavior = if deny_downloads {
                json!({"behavior": "deny", "browserContextId": ctx})
            } else {
                json!({"behavior": "allowAndName", "browserContextId": ctx, "downloadPath": b.downloads.to_string_lossy(), "eventsEnabled": true})
            };
            if let Err(e) = b.call("Browser.setDownloadBehavior", behavior, None).await {
                let _ = b.call("Target.disposeBrowserContext", json!({"browserContextId": ctx}), None).await;
                return Err(e);
            }
            state.private_ctx = Some(ctx);
        }
        params["browserContextId"] = json!(state.private_ctx);
        params["newWindow"] = json!(!state.tabs.iter().any(|t| t.private));
    } else {
        // A session's first tab opens its own window (a browser started without a window, or
        // headless, has none to put it in).
        params["newWindow"] = json!(!state.window_open);
    }
    // One session at a time opens a window, so the new system window is told apart.
    let _creating = b.creating.lock().await;
    let before = if b.headless {
        Vec::new()
    } else {
        let pid = b.pid;
        tokio::task::spawn_blocking(move || super::window::top_windows(pid)).await.unwrap_or_default()
    };
    let created = match b.call("Target.createTarget", params.clone(), None).await {
        Err(e) if e.contains("no browser is open") && params["newWindow"] != json!(true) => {
            params["newWindow"] = json!(true);
            b.call("Target.createTarget", params, None).await?
        }
        r => r?,
    };
    let target_id = s(&created, "targetId");
    let i = adopt(b, state, &target_id, private).await?;
    view::window_opened(b, state.owner.as_ref(), &target_id, Some(&before)).await;
    Ok(i)
}

/// Attaches to a page target and records it as the session's newest tab.
pub(crate) async fn adopt(b: &Browser, state: &mut SessionState, target_id: &str, private: bool) -> Result<usize, String> {
    let attached = b.call("Target.attachToTarget", json!({"targetId": target_id, "flatten": true}), None).await?;
    let session = s(&attached, "sessionId");
    b.hub.lock().pages.insert(session.clone(), PageState::new(target_id));
    // The session that held the page's first requests (see `start`) is no longer needed, and is
    // detached before this one enables Fetch, so two sessions never hold the same requests.
    let guards = b.hub.lock().guards.remove(target_id).unwrap_or_default();
    for g in guards {
        let _ = b.call("Target.detachFromTarget", json!({"sessionId": g}), None).await;
    }
    let setup = async {
        b.call("Page.enable", json!({}), Some(&session)).await?;
        b.call("Page.setLifecycleEventsEnabled", json!({"enabled": true}), Some(&session)).await?;
        b.call("Network.enable", json!({}), Some(&session)).await?;
        b.call("Fetch.enable", fetch_patterns(), Some(&session)).await?;
        b.call("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}), Some(&session)).await
    };
    setup.await?;
    // Where the page is (a popup navigated before codado attached to it).
    if let Ok(tree) = b.call("Page.getFrameTree", json!({}), Some(&session)).await {
        let url = tree.get("frameTree").and_then(|t| t.get("frame")).map(|f| s(f, "url")).unwrap_or_default();
        if let Some(ps) = b.hub.lock().pages.get_mut(&session)
            && ps.url.is_empty()
        {
            ps.url = url;
        }
    }
    // A popup may already show a local development page: record its console from the start (the
    // browser replays what it logged so far).
    let url = b.hub.lock().targets.get(target_id).map(|t| t.url.clone()).unwrap_or_default();
    let policy = b.hub.policy.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let console = b.hub.lock().pages.get_mut(&session).and_then(|ps| devtools::on_navigation(&mut ps.console, &url, &policy));
    if console == Some(true) {
        let _ = b.call("Runtime.enable", json!({}), Some(&session)).await;
        let _ = b.call("Log.enable", json!({}), Some(&session)).await;
    }
    if !private {
        state.window_open = true;
    }
    state.next_tab += 1;
    let name = format!("t{}", state.next_tab);
    state.tabs.push(Tab {
        name: name.clone(),
        target_id: target_id.to_owned(),
        session,
        private,
        refs: HashMap::new(),
        by_node: HashMap::new(),
        next_ref: 0,
        ref_navs: 0,
        shot: None,
        worlds: HashMap::new(),
        secrets: state.secrets.clone(),
        filled: Vec::new(),
        emulation: devtools::Emulation::default(),
    });
    state.current = Some(name);
    Ok(state.tabs.len() - 1)
}

/// Popups the session's pages opened since the last look (`target_id`, private).
pub(crate) fn new_popups(b: &Browser, state: &SessionState) -> Vec<(String, bool)> {
    let st = b.hub.lock();
    let ours: Vec<&str> = state.tabs.iter().map(|t| t.target_id.as_str()).collect();
    st.targets
        .iter()
        .filter(|(id, t)| t.kind == "page" && !ours.contains(&id.as_str()) && t.opener.as_deref().is_some_and(|o| ours.contains(&o)))
        .map(|(id, t)| (id.clone(), state.private_ctx.is_some() && t.context == state.private_ctx))
        .collect()
}

/// One call's view of one tab.
pub(crate) struct Page<'a> {
    pub b: &'a Browser,
    pub tab: &'a mut Tab,
    pub cancel: &'a CancellationToken,
}

impl Page<'_> {
    pub(crate) async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.b.call(method, params, Some(&self.tab.session)).await
    }

    pub(crate) async fn call_on(&self, session: &str, method: &str, params: Value) -> Result<Value, String> {
        self.b.call(method, params, Some(session)).await
    }

    pub(crate) fn state<T>(&self, f: impl FnOnce(&PageState) -> T) -> Option<T> {
        let st = self.b.hub.lock();
        st.pages.get(&self.tab.session).map(f)
    }

    pub(crate) fn state_mut<T>(&self, f: impl FnOnce(&mut PageState) -> T) -> Option<T> {
        let mut st = self.b.hub.lock();
        st.pages.get_mut(&self.tab.session).map(f)
    }

    pub(crate) fn gone(&self) -> bool {
        self.state(|p| p.crashed).unwrap_or(true) || !self.b.alive()
    }

    pub(crate) fn url(&self) -> String {
        self.b.hub.lock().targets.get(&self.tab.target_id).map(|t| t.url.clone()).unwrap_or_default()
    }

    /// Every address the page may be at: the browser's record of the tab, and the one its last
    /// navigation reported (one can run ahead of the other).
    pub(crate) fn urls(&self) -> Vec<String> {
        tab_urls(&self.b.hub.lock(), &self.tab.target_id, &self.tab.session)
    }

    /// The address of the frame an element is in (`None`: the frame is gone).
    pub(crate) async fn frame_url(&self, node: &RefNode) -> Option<String> {
        let tree = self.call_on(&node.session, "Page.getFrameTree", json!({})).await.ok()?;
        let mut stack: Vec<&Value> = tree.get("frameTree").into_iter().collect();
        while let Some(n) = stack.pop() {
            let frame = n.get("frame")?;
            if s(frame, "id") == node.frame_id {
                return Some(s(frame, "url"));
            }
            if let Some(c) = n.get("childFrames").and_then(Value::as_array) {
                stack.extend(c.iter());
            }
        }
        None
    }

    pub(crate) fn title(&self) -> String {
        self.b.hub.lock().targets.get(&self.tab.target_id).map(|t| t.title.clone()).unwrap_or_default()
    }

    pub(crate) fn navs(&self) -> u64 {
        self.state(|p| p.navs).unwrap_or(0)
    }

    pub(crate) fn dialog(&self) -> Option<Dialog> {
        self.state(|p| p.dialog.clone()).flatten()
    }

    pub(crate) fn take_blocked(&self) -> Vec<Blocked> {
        self.state_mut(|p| std::mem::take(&mut p.blocked)).unwrap_or_default()
    }

    /// Sleeps `d` or until the call is cancelled (`false`).
    pub(crate) async fn sleep(&self, d: Duration) -> bool {
        tokio::select! {
            _ = tokio::time::sleep(d) => true,
            _ = self.cancel.cancelled() => false,
        }
    }

    async fn wait_event(&self, max: Duration) {
        let notified = self.b.hub.notify.notified();
        tokio::select! {
            _ = notified => {}
            _ = tokio::time::sleep(max) => {}
            _ = self.cancel.cancelled() => {}
        }
    }

    /// Waits for the page to settle after an input: a load it started finishes, and the network
    /// goes quiet. A page that is still loading gets [`LOAD_CAP`]; one that has loaded gets
    /// [`SETTLE_CAP`].
    pub(crate) async fn settle(&self) {
        if !self.sleep(Duration::from_millis(120)).await {
            return;
        }
        let start = Instant::now();
        loop {
            let Some((loading, quiet, dialog)) = self.state(|p| {
                let busy = p.inflight.values().filter(|t| t.elapsed() < LONG_REQUEST).count();
                // A navigation the input asked for counts as loading until it starts (a busy
                // machine can take a while to start it), for at most two seconds.
                let requested = p.nav_requested.is_some_and(|t| t.elapsed() < NAV_START_WAIT);
                (p.loading || requested, busy == 0 && p.last_net.elapsed() >= QUIET, p.dialog.is_some())
            }) else {
                return;
            };
            if dialog || self.cancel.is_cancelled() || self.gone() {
                return;
            }
            // Only a page that is still loading gets the long cap: once it has loaded, a page that
            // goes on talking (a check polling, a page's own updates) is not held for 30 s.
            let cap = if loading { LOAD_CAP } else { SETTLE_CAP };
            if (!loading && quiet) || start.elapsed() >= cap {
                return;
            }
            self.wait_event(Duration::from_millis(100)).await;
        }
    }

    /// Waits for the current load to reach `load` (or, after 15 s, `DOMContentLoaded`).
    pub(crate) async fn wait_load(&self) -> Result<(), String> {
        let start = Instant::now();
        loop {
            let Some((loading, life, dialog)) = self.state(|p| (p.loading, p.lifecycle.clone(), p.dialog.is_some())) else {
                return Err("Error: the tab closed.".into());
            };
            if dialog || self.cancel.is_cancelled() {
                return Ok(());
            }
            let loaded = life.iter().any(|l| l == "load") && !loading;
            let dom = life.iter().any(|l| l == "DOMContentLoaded");
            if loaded || (dom && start.elapsed() > Duration::from_secs(15)) {
                return Ok(());
            }
            if self.gone() {
                return Err("Error: the page crashed or the tab closed while loading.".into());
            }
            if start.elapsed() >= LOAD_CAP {
                return Err(format!("Error: the page did not finish loading within {} s (it may still be usable: take a snapshot).", LOAD_CAP.as_secs()));
            }
            self.wait_event(Duration::from_millis(200)).await;
        }
    }

    /// The execution context of codado's isolated world in `frame` of `session` (the page cannot
    /// see or change what runs there).
    pub(crate) async fn world(&mut self, session: &str, frame: &str) -> Result<i64, String> {
        let key = (session.to_owned(), frame.to_owned());
        if let Some(id) = self.tab.worlds.get(&key) {
            return Ok(*id);
        }
        let r = self.call_on(session, "Page.createIsolatedWorld", json!({"frameId": frame, "worldName": "codado", "grantUniveralAccess": false})).await?;
        let id = r.get("executionContextId").and_then(Value::as_i64).ok_or("Error: no isolated world")?;
        self.tab.worlds.insert(key, id);
        Ok(id)
    }

    fn exception(r: &Value) -> Option<String> {
        let ex = r.get("exceptionDetails")?;
        let text = ex.get("exception").and_then(|e| e.get("description")).and_then(Value::as_str).or_else(|| ex.get("text").and_then(Value::as_str)).unwrap_or("script error");
        Some(super::args::short(text, 300))
    }

    /// Evaluates `expr` in codado's world of the page's main frame; the value comes back as JSON.
    pub(crate) async fn eval(&mut self, expr: &str) -> Result<Value, String> {
        let session = self.tab.session.clone();
        let frame = self.tab.target_id.clone();
        for attempt in 0..2 {
            let ctx = self.world(&session, &frame).await?;
            let r = self.call("Runtime.evaluate", json!({"expression": expr, "contextId": ctx, "returnByValue": true, "awaitPromise": true})).await;
            match r {
                Ok(r) => {
                    if let Some(e) = Self::exception(&r) {
                        return Err(format!("Error: {e}"));
                    }
                    return Ok(r.get("result").and_then(|v| v.get("value")).cloned().unwrap_or(Value::Null));
                }
                // A navigation destroyed the world: make a new one once.
                Err(e) if attempt == 0 && (e.contains("context") || e.contains("Context")) => {
                    self.tab.worlds.remove(&(session.clone(), frame.clone()));
                }
                Err(e) => return Err(e),
            }
        }
        Err("Error: could not run codado's script on the page".into())
    }

    /// Evaluates `expr` in the page's own JavaScript world (only to hand a captcha token to the
    /// page's callback, which lives there).
    pub(crate) async fn eval_page_world(&self, expr: &str) -> Result<Value, String> {
        let r = self.call("Runtime.evaluate", json!({"expression": expr, "returnByValue": true, "awaitPromise": true})).await?;
        if let Some(e) = Self::exception(&r) {
            return Err(format!("Error: {e}"));
        }
        Ok(r.get("result").and_then(|v| v.get("value")).cloned().unwrap_or(Value::Null))
    }

    /// The element a ref names, if it is still valid.
    pub(crate) fn node(&self, r: &str) -> Result<RefNode, String> {
        let node = self.tab.refs.get(r).cloned().ok_or_else(|| format!("Error: {r} is not in the latest snapshot of this tab: take a snapshot and use its refs."))?;
        if self.navs() != self.tab.ref_navs {
            return Err(format!("Error: the page changed (it navigated) since the snapshot {r} came from: take a new snapshot."));
        }
        Ok(node)
    }

    /// Calls `function` with the element as `this` (in codado's world of its frame).
    pub(crate) async fn call_fn(&mut self, node: &RefNode, function: &str, args: Value) -> Result<Value, String> {
        for attempt in 0..2 {
            let ctx = self.world(&node.session, &node.frame_id).await?;
            let resolved = self.call_on(&node.session, "DOM.resolveNode", json!({"backendNodeId": node.backend, "executionContextId": ctx})).await;
            let object = match resolved {
                Ok(o) => o,
                Err(e) if attempt == 0 && e.contains("context") => {
                    self.tab.worlds.remove(&(node.session.clone(), node.frame_id.clone()));
                    continue;
                }
                Err(e) => return Err(gone_message(&e)),
            };
            let id = object.get("object").and_then(|o| o.get("objectId")).cloned().unwrap_or(Value::Null);
            let arguments: Vec<Value> = match args {
                Value::Array(ref a) => a.iter().map(|v| json!({"value": v})).collect(),
                Value::Null => Vec::new(),
                ref other => vec![json!({"value": other})],
            };
            let r = self.call_on(&node.session, "Runtime.callFunctionOn", json!({"functionDeclaration": function, "objectId": id, "arguments": arguments, "returnByValue": true, "awaitPromise": true})).await?;
            let _ = self.call_on(&node.session, "Runtime.releaseObject", json!({"objectId": id})).await;
            if let Some(e) = Self::exception(&r) {
                return Err(format!("Error: {e}"));
            }
            return Ok(r.get("result").and_then(|v| v.get("value")).cloned().unwrap_or(Value::Null));
        }
        Err("Error: could not reach the element".into())
    }

    /// Where an iframe session's viewport sits in the page's viewport.
    async fn frame_offset(&self, session: &str) -> Result<(f64, f64), String> {
        let mut dx = 0.0;
        let mut dy = 0.0;
        let mut cur = session.to_owned();
        for _ in 0..8 {
            if cur == self.tab.session {
                return Ok((dx, dy));
            }
            let child = self.b.hub.lock().children.get(&cur).cloned().ok_or("Error: the frame is gone")?;
            let owner = self.call_on(&child.parent, "DOM.getFrameOwner", json!({"frameId": child.frame_id})).await?;
            let backend = owner.get("backendNodeId").and_then(Value::as_i64).ok_or("Error: no frame owner")?;
            let bm = self.call_on(&child.parent, "DOM.getBoxModel", json!({"backendNodeId": backend})).await?;
            let content = bm.get("model").and_then(|m| m.get("content")).and_then(Value::as_array).cloned().unwrap_or_default();
            dx += content.first().and_then(Value::as_f64).unwrap_or(0.0);
            dy += content.get(1).and_then(Value::as_f64).unwrap_or(0.0);
            cur = child.parent;
        }
        Ok((dx, dy))
    }

    /// The element's box in the page's viewport (x, y, w, h), after scrolling it into view.
    pub(crate) async fn element_box(&self, node: &RefNode, scroll: bool) -> Result<(f64, f64, f64, f64), String> {
        if scroll {
            let _ = self.call_on(&node.session, "DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": node.backend})).await;
        }
        let quads = self.call_on(&node.session, "DOM.getContentQuads", json!({"backendNodeId": node.backend})).await.map_err(|e| gone_message(&e))?;
        let list = quads.get("quads").and_then(Value::as_array).cloned().unwrap_or_default();
        let best = list
            .iter()
            .filter_map(|q| {
                let v: Vec<f64> = q.as_array()?.iter().filter_map(Value::as_f64).collect();
                (v.len() == 8).then_some(v)
            })
            .map(|v| {
                let xs = [v[0], v[2], v[4], v[6]];
                let ys = [v[1], v[3], v[5], v[7]];
                let (x0, x1) = (xs.iter().cloned().fold(f64::MAX, f64::min), xs.iter().cloned().fold(f64::MIN, f64::max));
                let (y0, y1) = (ys.iter().cloned().fold(f64::MAX, f64::min), ys.iter().cloned().fold(f64::MIN, f64::max));
                (x0, y0, x1 - x0, y1 - y0)
            })
            .filter(|b| b.2 >= 1.0 && b.3 >= 1.0)
            .max_by(|a, b| (a.2 * a.3).total_cmp(&(b.2 * b.3)));
        let Some((x, y, w, h)) = best else {
            return Err("Error: the element is not visible (it has no size on the page): it may be hidden, or inside a closed menu.".into());
        };
        let (dx, dy) = self.frame_offset(&node.session).await?;
        Ok((x + dx, y + dy, w, h))
    }

    /// Viewport size and scroll position in CSS pixels: (scroll x, scroll y, width, height).
    pub(crate) async fn viewport(&self) -> Result<(f64, f64, f64, f64), String> {
        let m = self.call("Page.getLayoutMetrics", json!({})).await?;
        let v = m.get("cssVisualViewport").or_else(|| m.get("visualViewport")).cloned().unwrap_or(Value::Null);
        let f = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        Ok((f("pageX"), f("pageY"), f("clientWidth").max(1.0), f("clientHeight").max(1.0)))
    }

    /// Checks that a click at (x, y) reaches the element and not something covering it.
    pub(crate) async fn check_hit(&mut self, node: &RefNode, x: f64, y: f64) -> Result<(), String> {
        if node.session != self.tab.session {
            return Ok(());
        }
        let Ok(hit) = self.call("DOM.getNodeForLocation", json!({"x": x.round() as i64, "y": y.round() as i64, "includeUserAgentShadowDOM": false, "ignorePointerEventsNone": true})).await else {
            return Ok(());
        };
        let Some(hit_backend) = hit.get("backendNodeId").and_then(Value::as_i64) else { return Ok(()) };
        if hit_backend == node.backend {
            return Ok(());
        }
        // Inside the element (its text, an icon), or the element inside what was hit (a label
        // around an input): fine. A node in another frame cannot be compared: let it be.
        let ctx = self.world(&node.session, &node.frame_id).await?;
        let mut ids = Vec::new();
        for b in [hit_backend, node.backend] {
            let r = self.call("DOM.resolveNode", json!({"backendNodeId": b, "executionContextId": ctx})).await;
            match r.ok().and_then(|o| o.get("object").and_then(|o| o.get("objectId")).and_then(Value::as_str).map(str::to_owned)) {
                Some(id) => ids.push(id),
                None => return Ok(()),
            }
        }
        let r = self
            .call(
                "Runtime.callFunctionOn",
                json!({
                    "functionDeclaration": "function(t){const up=(a,b)=>{let n=a;while(n){if(n===b)return true;n=n.parentNode||n.host;}return false;};return up(this,t)||up(t,this)||(this.tagName==='LABEL'&&this.control===t);}",
                    "objectId": ids[0],
                    "arguments": [{"objectId": ids[1]}],
                    "returnByValue": true,
                }),
            )
            .await;
        for id in &ids {
            let _ = self.call("Runtime.releaseObject", json!({"objectId": id})).await;
        }
        let related = r.ok().and_then(|r| r.get("result").and_then(|v| v.get("value")).and_then(Value::as_bool)).unwrap_or(true);
        if related {
            return Ok(());
        }
        let d = self.call("DOM.describeNode", json!({"backendNodeId": hit_backend})).await.unwrap_or(Value::Null);
        let n = d.get("node").cloned().unwrap_or(Value::Null);
        let tag = n.get("localName").and_then(Value::as_str).unwrap_or("element");
        let mut what = format!("<{tag}");
        if let Some(a) = n.get("attributes").and_then(Value::as_array) {
            for pair in a.chunks(2) {
                if let [Value::String(k), Value::String(v)] = pair
                    && matches!(k.as_str(), "id" | "class" | "aria-label" | "role")
                {
                    what.push_str(&format!(" {k}=\"{}\"", super::args::short(v, 40)));
                }
            }
        }
        what.push('>');
        Err(format!(
            "Error: something covers the element at that point: {what} (a dialog, banner or overlay). Close or answer it first (take a snapshot to find it), or click it directly."
        ))
    }

    /// Sends an input event. Returns early, without the browser's acknowledgement, once a dialog
    /// is open: the page's script waits inside `alert()` and the input is only acknowledged after
    /// the dialog is answered.
    pub(crate) async fn input(&self, method: &str, params: Value) -> Result<(), String> {
        if self.dialog().is_some() {
            return Err("Error: a dialog is open: answer it first with the dialog action.".into());
        }
        let call = self.call(method, params);
        tokio::pin!(call);
        loop {
            tokio::select! {
                r = &mut call => return r.map(|_| ()),
                _ = self.wait_event(Duration::from_millis(250)) => {
                    if self.dialog().is_some() {
                        return Ok(());
                    }
                    if self.cancel.is_cancelled() {
                        return Err("Tool call was aborted.".into());
                    }
                }
            }
        }
    }

    /// A real mouse click at viewport point (x, y).
    pub(crate) async fn click_at(&self, x: f64, y: f64, button: &str, count: u32, modifiers: i64) -> Result<(), String> {
        // On screen, the move is made in a few steps first, as a hand would: a widget that scores
        // the pointer's path (a "verify you are human" box) sees an approach, not a teleport.
        self.move_to(x, y).await?;
        for n in 1..=count.max(1) {
            self.input("Input.dispatchMouseEvent", json!({"type": "mousePressed", "x": x, "y": y, "button": button, "clickCount": n, "modifiers": modifiers})).await?;
            self.input("Input.dispatchMouseEvent", json!({"type": "mouseReleased", "x": x, "y": y, "button": button, "clickCount": n, "modifiers": modifiers})).await?;
            if self.dialog().is_some() {
                break;
            }
        }
        Ok(())
    }

    /// Moves the pointer to viewport point (x, y) — the page's own input (DevTools); it never moves
    /// the user's cursor.
    pub(crate) async fn move_to(&self, x: f64, y: f64) -> Result<(), String> {
        self.input("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x, "y": y})).await
    }

    /// A screenshot of the viewport (or the whole page, or one element), PNG, scaled to at most
    /// 1280 CSS pixels wide; records how its pixels map back to the page.
    pub(crate) async fn screenshot(&mut self, full_page: bool, element: Option<&RefNode>) -> Result<(Vec<u8>, u32, u32, bool), String> {
        let m = self.call("Page.getLayoutMetrics", json!({})).await?;
        let vv = m.get("cssVisualViewport").cloned().unwrap_or(Value::Null);
        let cs = m.get("cssContentSize").cloned().unwrap_or(Value::Null);
        let f = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let (px, py, vw, vh) = (f(&vv, "pageX"), f(&vv, "pageY"), f(&vv, "clientWidth").max(1.0), f(&vv, "clientHeight").max(1.0));
        let dpr = self.eval("window.devicePixelRatio || 1").await.ok().and_then(|v| v.as_f64()).unwrap_or(1.0).max(0.25);
        let mut cut = false;
        let (x, y, w, h) = match element {
            Some(node) => {
                let (x, y, w, h) = self.element_box(node, true).await?;
                let (sx, sy, _, _) = self.viewport().await?;
                (x + sx, y + sy, w, h)
            }
            None if full_page => {
                let (cw, ch) = (f(&cs, "width").max(vw), f(&cs, "height").max(vh));
                let max_h = 8000.0;
                cut = ch > max_h;
                (0.0, 0.0, cw, ch.min(max_h))
            }
            None => (px, py, vw, vh),
        };
        let fit = (1280.0 / w).min(1.0);
        let params = |surface: bool| {
            json!({"format": "png", "clip": {"x": x, "y": y, "width": w, "height": h, "scale": fit / dpr}, "captureBeyondViewport": full_page || element.is_some(), "fromSurface": surface})
        };
        // The window's surface first (what is drawn). A window that is not drawing (minimized,
        // headless on a machine without a GPU, a renderer that just restarted) refuses it: the
        // page's own view is captured instead, rather than the call failing.
        let r = match self.call("Page.captureScreenshot", params(true)).await {
            Ok(r) => r,
            Err(e) => self.call("Page.captureScreenshot", params(false)).await.map_err(|_| e)?,
        };
        let data = r.get("data").and_then(Value::as_str).unwrap_or("");
        use base64::Engine as _;
        let png = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| format!("Error: the screenshot was not readable: {e}"))?;
        let size = imagesize::blob_size(&png).map_err(|e| format!("Error: the screenshot was not readable: {e}"))?;
        let (iw, ih) = (size.width.max(1) as u32, size.height.max(1) as u32);
        self.tab.shot = Some(Shot { fx: w / f64::from(iw), fy: h / f64::from(ih), ox: x, oy: y });
        Ok((png, iw, ih, cut))
    }

    /// A point in the latest screenshot as a viewport point.
    pub(crate) async fn screen_point(&self, x: f64, y: f64) -> Result<(f64, f64), String> {
        let shot = self.tab.shot.ok_or("Error: `at` is in pixels of the latest screenshot of this tab, and there is none: take one, or use a ref.")?;
        let (sx, sy, vw, vh) = self.viewport().await?;
        let (vx, vy) = (shot.ox + x * shot.fx - sx, shot.oy + y * shot.fy - sy);
        if vx < 0.0 || vy < 0.0 || vx > vw || vy > vh {
            return Err("Error: that point is outside the visible part of the page now (it scrolled): take a new screenshot.".into());
        }
        Ok((vx, vy))
    }

    /// The accessibility tree of the page and its frames, with refs. Names and values pass
    /// through the session's secrets before anything is matched or shown.
    pub(crate) async fn snapshot(&mut self, query: Option<&str>, max: usize) -> Result<(String, usize), String> {
        let navs = self.navs();
        if navs != self.tab.ref_navs {
            self.tab.refs.clear();
            self.tab.by_node.clear();
            self.tab.next_ref = 0;
            self.tab.ref_navs = navs;
        }
        let (frames, dom) = self.read_frames().await?;
        let tab = &mut *self.tab;
        let secrets = tab.secrets.clone();
        let redact = |t: &str| if secrets.is_empty() { t.to_owned() } else { secrets.redact(t) };
        let mut assign = |session: &str, frame: &str, backend: i64| -> String {
            let key = (session.to_owned(), backend);
            if let Some(r) = tab.by_node.get(&key) {
                return r.clone();
            }
            tab.next_ref += 1;
            let r = format!("e{}", tab.next_ref);
            tab.by_node.insert(key, r.clone());
            tab.refs.insert(r.clone(), RefNode { session: session.to_owned(), frame_id: frame.to_owned(), backend });
            r
        };
        let out = snapshot::format(&frames, &dom, &snapshot::Opts { query, max, redact: &redact }, &mut assign);
        Ok((out.text, out.omitted))
    }

    /// Whether the page shows one of the session's secrets as text: a field codado typed it into
    /// that is no longer a password field, or any text or field of the page or its frames that
    /// holds it. A page that cannot be read counts as showing it.
    pub(crate) async fn shows_secret(&mut self) -> bool {
        if self.tab.secrets.is_empty() {
            return false;
        }
        for (node, _) in self.tab.filled.clone() {
            if let Ok(v) = self.call_fn(&node, "function(){return (this.type||'').toLowerCase()}", Value::Null).await
                && v.as_str() != Some("password")
            {
                return true;
            }
        }
        let Ok((frames, _)) = self.read_frames().await else { return true };
        frames.iter().flat_map(|f| f.nodes.iter()).any(|n| {
            ["name", "value", "description"].iter().any(|k| n.get(*k).and_then(|v| v.get("value")).and_then(Value::as_str).is_some_and(|t| self.tab.secrets.found_in(t)))
        })
    }

    /// Whether codado typed a password into this page (since its last navigation).
    pub(crate) fn holds_typed_secret(&self) -> bool {
        let navs = self.navs();
        self.tab.filled.iter().any(|(_, n)| *n == navs)
    }

    /// The accessibility trees and DOM facts of the page and its frames.
    async fn read_frames(&self) -> Result<(Vec<snapshot::AxFrame>, snapshot::DomMap), String> {
        let mut sessions = vec![self.tab.session.clone()];
        {
            let st = self.b.hub.lock();
            let mut added = true;
            while added {
                added = false;
                for (cs, c) in &st.children {
                    if sessions.contains(&c.parent) && !sessions.contains(cs) {
                        sessions.push(cs.clone());
                        added = true;
                    }
                }
            }
        }
        let mut frames: Vec<snapshot::AxFrame> = Vec::new();
        let mut dom = snapshot::DomMap::new();
        for (i, sess) in sessions.iter().enumerate() {
            // Frames this session renders: its main frame and same-process child frames.
            let tree = self.call_on(sess, "Page.getFrameTree", json!({})).await.unwrap_or(Value::Null);
            let mut ids = Vec::new();
            let mut stack: Vec<&Value> = tree.get("frameTree").into_iter().collect();
            while let Some(n) = stack.pop() {
                if let Some(id) = n.get("frame").and_then(|f| f.get("id")).and_then(Value::as_str) {
                    ids.push(id.to_owned());
                }
                if let Some(c) = n.get("childFrames").and_then(Value::as_array) {
                    stack.extend(c.iter());
                }
            }
            if ids.is_empty() {
                let fid = if i == 0 { self.tab.target_id.clone() } else { self.b.hub.lock().children.get(sess).map(|c| c.frame_id.clone()).unwrap_or_default() };
                ids.push(fid);
            }
            for (j, fid) in ids.iter().enumerate() {
                let params = if j == 0 { json!({}) } else { json!({"frameId": fid}) };
                if let Ok(ax) = self.call_on(sess, "Accessibility.getFullAXTree", params).await {
                    let nodes = ax.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
                    frames.push(snapshot::AxFrame { session: sess.clone(), frame_id: fid.clone(), nodes });
                }
            }
            if let Ok(doc) = self.call_on(sess, "DOM.getDocument", json!({"depth": -1, "pierce": true})).await
                && let Some(root) = doc.get("root")
            {
                snapshot::dom_facts(sess, root, &mut dom);
            }
        }
        if frames.is_empty() {
            return Err("Error: could not read the page's elements.".into());
        }
        Ok((frames, dom))
    }

    /// The main document, shadow roots pierced (captcha detection).
    pub(crate) async fn document(&self) -> Result<Value, String> {
        let d = self.call("DOM.getDocument", json!({"depth": -1, "pierce": true})).await?;
        Ok(d.get("root").cloned().unwrap_or(Value::Null))
    }

}

fn gone_message(e: &str) -> String {
    if e.contains("No node") || e.contains("Could not find node") || e.contains("not found") {
        "Error: that element is no longer on the page: take a new snapshot.".to_owned()
    } else {
        e.to_owned()
    }
}
