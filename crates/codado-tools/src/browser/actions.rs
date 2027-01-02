//! Running one call's batch of actions against the session's tabs.

use super::args::{Action, Batch, CaptchaMethod, Dir, Target, short};
use super::captcha::{self, Detected};
use super::devtools::mask_url;
use super::engine::{self, Browser, Page, RefNode, SessionState};
use super::keys;
use super::logins::{self, Login, Logins};
use super::site::{self, UrlPolicy};
use super::solver::{self, Kind, Service, SolverRuntime, Spend};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Longest a hand-off waits for the user.
const HANDOFF_WAIT: Duration = Duration::from_secs(600);
/// Characters of page text per `text` action.
const TEXT_PAGE: usize = 20_000;
/// How long the site guard waits for a page whose address is not known yet (a tab or popup that
/// is starting) before it counts as not approved.
const UNKNOWN_WAIT: Duration = Duration::from_millis(1500);
/// Snapshot lines by default.
pub(crate) const SNAPSHOT_MAX: usize = 400;

/// Why a place is closed to every tool.
type Protects = std::sync::Arc<dyn Fn(&std::path::Path) -> Option<String> + Send + Sync>;

/// What the actions need besides the browser and the session's tabs.
#[derive(Clone)]
pub(crate) struct Env {
    pub policy: UrlPolicy,
    /// The sites this call was approved for; `None`: any (auto mode, or nothing to guard).
    pub covered: Option<Vec<String>>,
    /// `explore` agents: reading actions only, private tabs only.
    pub read_only: bool,
    /// Where screenshots may be saved.
    pub cwd: PathBuf,
    /// Why a place is closed to every tool (codado's own data, credential stores).
    pub protects: Protects,
    pub vision: bool,
    pub solver: SolverRuntime,
    pub service: Option<Service>,
    pub cap_usd: f64,
    pub spend: Option<Spend>,
    pub logins: Option<Logins>,
    pub downloads_dir: Option<PathBuf>,
    /// The session's saved-output folder: long response bodies and script values go there.
    pub outputs_dir: Option<PathBuf>,
    pub resolve: std::sync::Arc<dyn Fn(&str) -> PathBuf + Send + Sync>,
    /// The codado session browsing (clients' live views follow it).
    pub session: Option<codado_core::SessionId>,
}

#[derive(Default)]
pub(crate) struct Outcome {
    pub lines: Vec<String>,
    pub is_error: bool,
    /// Why the batch stopped early: `error`, `site`, `dialog`, `cancelled`, `closed`.
    pub stopped: Option<&'static str>,
    pub shots: Vec<(String, Vec<u8>)>,
    pub captcha: Option<Value>,
    pub handoff: Option<&'static str>,
    pub downloads: Vec<Value>,
    pub snapshot: Option<String>,
    pub tab: Option<String>,
    pub url: String,
    pub title: String,
    pub private: bool,
    /// Uncaught errors the page threw during the call.
    pub errors: usize,
    /// The tab ends on a site this call was not approved for (its title and address are not
    /// reported).
    pub off_site: Option<String>,
}

const READ_FIELD_TYPE: &str = "function(){return (this.type||'').toLowerCase()}";

const SHOWS_SECRET: &str = "Error: the page shows a password codado typed as plain text (a field that reveals it, or text that repeats it), so no screenshot is taken and nothing is selected or copied there. Use snapshot or text (the password is masked there), or go on once the page no longer shows it.";

/// The element has its document's focus (through shadow roots): typing goes to it.
const HAS_FOCUS: &str = "function(){ let a = document.activeElement; while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement; return a === this; }";

/// The field holds exactly what was typed (compared in the page: the value never comes back).
const HOLDS: &str = "function(v){ return this.value === v; }";

const FOCUSED_IS_PASSWORD: &str = "(() => { let a = document.activeElement; while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement; return !!a && (a.type || '').toLowerCase() === 'password'; })()";

const PREPARE_FILL: &str = r#"function(v){
  const t = (this.type || '').toLowerCase(), tag = this.tagName;
  if (tag === 'SELECT') return 'select';
  const direct = ['date', 'time', 'datetime-local', 'month', 'week', 'color', 'range'];
  if (tag === 'INPUT' && direct.includes(t)) {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(this, v);
    this.dispatchEvent(new Event('input', {bubbles: true}));
    this.dispatchEvent(new Event('change', {bubbles: true}));
    return 'set';
  }
  if (tag === 'INPUT' && ['checkbox', 'radio', 'file', 'button', 'submit', 'reset', 'image'].includes(t)) return 'wrong:' + t;
  this.focus();
  if (typeof this.select === 'function' && (tag === 'INPUT' || tag === 'TEXTAREA')) { this.select(); return 'text'; }
  if (this.isContentEditable) { const r = document.createRange(); r.selectNodeContents(this); const s = getSelection(); s.removeAllRanges(); s.addRange(r); return 'text'; }
  return 'wrong:' + tag.toLowerCase();
}"#;

const READ_VALUE: &str = "function(){return this.isContentEditable ? this.innerText : (this.value ?? '')}";

const SELECT_JS: &str = r#"function(wanted){
  if (this.tagName !== 'SELECT') return {error: 'it is not a list box (<select>); click its options instead'};
  const opts = [...this.options];
  const norm = (s) => (s || '').trim().toLowerCase();
  const picked = [];
  for (const w of wanted) {
    const o = opts.find((o) => o.value === w) || opts.find((o) => o.label.trim() === w.trim()) || opts.find((o) => norm(o.label) === norm(w)) || opts.find((o) => norm(o.label).includes(norm(w)));
    if (!o) return {error: 'no option ' + JSON.stringify(w) + '; its options: ' + opts.slice(0, 40).map((o) => o.label.trim()).join(' | ')};
    picked.push(o);
  }
  if (!this.multiple && picked.length > 1) return {error: 'this list takes one option'};
  for (const o of opts) o.selected = picked.includes(o);
  this.dispatchEvent(new Event('input', {bubbles: true}));
  this.dispatchEvent(new Event('change', {bubbles: true}));
  return {ok: picked.map((o) => o.label.trim())};
}"#;

const READ_CHECKED: &str = "function(){ if (this.type === 'checkbox' || this.type === 'radio') return this.checked; const a = this.getAttribute('aria-checked') ?? this.getAttribute('aria-pressed') ?? this.getAttribute('aria-selected'); return a === null ? null : a === 'true'; }";

fn status_of(d: &Detected) -> &'static str {
    if d.passed {
        "passed"
    } else if d.challenge.is_some() {
        "challenge"
    } else {
        "waiting"
    }
}

/// Where a page is, for the site guard.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Place {
    /// A blank page, or the browser's own error page: nothing of any site's.
    Blank,
    Site(String),
    /// Not known yet (a tab that is starting), or an address of no site.
    Unknown,
}

pub(crate) fn place_of(url: &str) -> Place {
    let u = url.trim();
    if u.is_empty() {
        return Place::Unknown;
    }
    if u.starts_with("about:blank") || u.starts_with("chrome-error:") {
        return Place::Blank;
    }
    site::site_of(u.strip_prefix("blob:").unwrap_or(u)).map_or(Place::Unknown, Place::Site)
}

/// The first of `urls` that `covered` does not cover: its site, or how it is unknown. `None`:
/// they are all covered (or blank).
pub(crate) fn uncovered(urls: &[String], covered: &[String]) -> Option<Place> {
    let mut unknown = None;
    for u in urls {
        match place_of(u) {
            Place::Blank => {}
            Place::Site(s) if covered.contains(&s) => {}
            Place::Site(s) => return Some(Place::Site(s)),
            Place::Unknown => unknown = Some(Place::Unknown),
        }
    }
    unknown
}

/// How a page off the approved sites is named: its site.
fn place_name(p: &Place) -> String {
    match p {
        Place::Site(s) => s.clone(),
        _ => "an address whose site codado cannot tell".to_owned(),
    }
}

/// The site of the page the tab shows, when every address it may be at is on it (`None`: a
/// blank tab, one that is loading, or one between two sites).
fn site_now(page: &Page<'_>) -> Option<String> {
    let places: Vec<Place> = page.urls().iter().map(|u| place_of(u)).collect();
    match places.first() {
        Some(Place::Site(s)) if places.iter().all(|p| *p == Place::Site(s.clone())) => Some(s.clone()),
        _ => None,
    }
}

/// The site guard: the site (or unknown address) the tab shows that this call was not approved
/// for. A tab that is starting gets a moment to show where it is. Nothing is guarded in auto mode
/// or on a tab that is gone.
async fn off_site(page: &Page<'_>, env: &Env) -> Option<String> {
    let covered = env.covered.as_ref()?;
    let start = Instant::now();
    loop {
        if page.gone() {
            return None;
        }
        match uncovered(&page.urls(), covered) {
            None => return None,
            Some(Place::Unknown) if start.elapsed() < UNKNOWN_WAIT && page.sleep(Duration::from_millis(100)).await => {}
            Some(p) => return Some(place_name(&p)),
        }
    }
}

/// The line for a call that stopped because the page is on a site it was not approved for.
fn off_site_line(step: Option<(usize, &Action)>, site: &str, moved: bool) -> String {
    let why = format!("{site}, which this call was not approved for, so the call stopped here (nothing of that page is reported). Call the browser again to go on there (the user may be asked first).");
    match step {
        Some((n, a)) if moved => format!("{n}. {}: the page is now on {why}", a.label()),
        Some((n, a)) => format!("{n}. {}: not done: the tab shows {why}", a.label()),
        None => format!("   The page is now on {why}"),
    }
}

/// Runs the batch. `state` is the session's.
pub(crate) async fn run(b: &Browser, state: &mut SessionState, batch: &Batch, env: &Env, cancel: &CancellationToken) -> Outcome {
    let mut out = Outcome::default();
    let private = batch.private || env.read_only;
    out.private = private;
    if env.read_only && !batch.reads_only() {
        let bad: Vec<&str> = batch.actions.iter().filter(|a| !a.reads_only()).map(Action::name).collect();
        out.lines.push(format!(
            "Error: this agent browses read-only (navigate, back, forward, reload, snapshot, text, screenshot, scroll, tabs, wait, console, network): `{}` is not available. Report what you found instead.",
            bad.join("`, `")
        ));
        out.is_error = true;
        out.stopped = Some("error");
        return out;
    }
    // The tab the call works in.
    let mut cur: Option<usize> = match &batch.tab {
        Some(name) => match state.tab_index(name) {
            Some(i) if state.tabs[i].private != private => {
                out.lines.push(format!("Error: {name} is {} tab; this call is {}.", if state.tabs[i].private { "a private" } else { "not a private" }, if private { "private" } else { "not private" }));
                out.is_error = true;
                return out;
            }
            Some(i) => Some(i),
            None => {
                out.lines.push(format!("Error: there is no tab {name} in this session. {}", tab_names(state)));
                out.is_error = true;
                return out;
            }
        },
        None => {
            let current = state.current.as_deref().and_then(|n| state.tab_index(n)).filter(|i| state.tabs[*i].private == private);
            current.or_else(|| state.tabs.iter().rposition(|t| t.private == private))
        }
    };
    let starts_somewhere = matches!(batch.actions.first(), Some(Action::Navigate { .. } | Action::NewTab { .. }));
    let page_free = batch.actions.iter().all(|a| matches!(a, Action::Tabs | Action::Downloads | Action::Wait { .. }));
    if cur.is_none() && starts_somewhere && !matches!(batch.actions.first(), Some(Action::NewTab { .. })) {
        match engine::open_tab(b, state, private, env.read_only).await {
            Ok(i) => cur = Some(i),
            Err(e) => {
                out.lines.push(e);
                out.is_error = true;
                return out;
            }
        }
    }
    if cur.is_none() && !starts_somewhere && !page_free {
        out.lines.push("Error: no page is open in this session yet: start with {\"action\": \"navigate\", \"url\": \"…\"}.".into());
        out.is_error = true;
        return out;
    }
    if let Some(i) = cur {
        state.current = Some(state.tabs[i].name.clone());
    }

    // A page the user took over in a hand-off that did not end cleanly (an aborted call) is the
    // agent's again before it acts: watched, its requests held to the URL rules.
    for tab in &state.tabs {
        if engine::is_let_go(b, &tab.session)
            && let Some(note) = engine::take_back(b, &tab.session, &tab.target_id).await
        {
            out.lines.push(note);
        }
    }

    // In the app's pane, the tab the agent works in is the one drawn (the user may have shown
    // another there).
    if let (Some(i), Some(s)) = (cur, &env.session)
        && super::view::is_docked(s)
    {
        super::view::activate_tab(b, &state.tabs[i].target_id).await;
    }
    let mut acted = false;
    // Whether the call arrived at a page (a navigation, a reload, back or forward): a check that
    // greets a newly opened page is tried for free without being asked.
    let mut arrived = false;
    for (n, action) in batch.actions.iter().enumerate() {
        let step = n + 1;
        if let Some(s) = &env.session {
            super::view::sync(s, b, state, true);
        }
        if cancel.is_cancelled() {
            out.stopped = Some("cancelled");
            break;
        }
        if !b.alive() {
            out.lines.push(engine::cdp_message("", &super::cdp::CdpError::Closed));
            out.is_error = true;
            out.stopped = Some("closed");
            break;
        }
        // Tab-level actions first: they change which tab the rest works in.
        let tab_result: Option<Result<String, String>> = match action {
            Action::Tabs => Some(Ok(list_tabs(b, state, env))),
            Action::NewTab { url } => Some(match engine::open_tab(b, state, private, env.read_only).await {
                Ok(i) => {
                    cur = Some(i);
                    match url {
                        Some(u) => {
                            let tab = &mut state.tabs[i];
                            let mut page = Page { b, tab, cancel };
                            navigate(&mut page, u, env).await.map(|r| format!("opened {}: {r}", state_tab_name(state, i)))
                        }
                        None => Ok(format!("opened {}", state_tab_name(state, i))),
                    }
                }
                Err(e) => Err(e),
            }),
            Action::SwitchTab { tab } => Some(match state.tab_index(tab) {
                Some(i) if state.tabs[i].private != private => Err(format!("Error: {tab} is {} tab.", if state.tabs[i].private { "a private" } else { "not a private" })),
                Some(i) => {
                    cur = Some(i);
                    state.current = Some(tab.clone());
                    super::view::activate_tab(b, &state.tabs[i].target_id).await;
                    Ok(format!("now in {tab}"))
                }
                None => Err(format!("Error: there is no tab {tab}. {}", tab_names(state))),
            }),
            Action::CloseTab { tab } => {
                let name = tab.clone().or_else(|| cur.map(|i| state.tabs[i].name.clone()));
                Some(match name.as_deref().and_then(|n| state.tab_index(n)) {
                    Some(i) => {
                        let t = state.tabs.remove(i);
                        let _ = b.call("Target.closeTarget", json!({"targetId": t.target_id}), None).await;
                        b.hub.lock().pages.remove(&t.session);
                        // The last private tab takes the private window's cookies and storage
                        // with it.
                        if t.private && !state.tabs.iter().any(|t| t.private) {
                            engine::dispose_private(b, state).await;
                        }
                        cur = state.tabs.iter().rposition(|t| t.private == private);
                        state.current = cur.map(|i| state.tabs[i].name.clone());
                        Ok(format!("closed {}{}", t.name, cur.map(|i| format!("; now in {}", state.tabs[i].name)).unwrap_or_default()))
                    }
                    None => Err("Error: no such tab to close.".to_owned()),
                })
            }
            Action::Downloads => {
                save_downloads(b, state, env, &mut out);
                Some(Ok(list_downloads(b, state)))
            }
            Action::Wait { ms } => Some(if sleep(cancel, Duration::from_millis(*ms)).await { Ok("waited".into()) } else { Err("Tool call was aborted.".into()) }),
            _ => None,
        };
        if let Some(r) = tab_result {
            // A tab the call moved to or waited on must show an approved site before anything of
            // it is reported (a new tab's page, a tab switched to, a page that moved meanwhile).
            let guarded = matches!(action, Action::NewTab { url: Some(_) } | Action::SwitchTab { .. }) || (matches!(action, Action::Wait { .. }) && !page_free);
            let off = match cur {
                Some(i) if guarded && r.is_ok() => off_site(&Page { b, tab: &mut state.tabs[i], cancel }, env).await,
                _ => None,
            };
            if let Some(site) = off {
                out.lines.push(off_site_line(Some((step, action)), &site, true));
                out.stopped = Some("site");
                break;
            }
            match r {
                Ok(text) => out.lines.push(step_line(step, action, &text)),
                Err(e) => {
                    out.lines.push(format!("{step}. {}: {e}", action.label()));
                    out.is_error = true;
                    out.stopped = Some("error");
                    break;
                }
            }
            if let Some(i) = cur
                && matches!(action, Action::NewTab { url: Some(_) })
                && let Some(stop) = after_action(b, state, i, env, &mut out, cancel).await
            {
                out.stopped = Some(stop);
                break;
            }
            continue;
        }
        let Some(i) = cur else {
            out.lines.push(format!("{step}. {}: Error: no tab is open: navigate first.", action.label()));
            out.is_error = true;
            out.stopped = Some("error");
            break;
        };
        // The site guard, before the action: the page must be on a site the call was approved for
        // (a navigation leaves it, so it needs none).
        if !matches!(action, Action::Navigate { .. })
            && let Some(site) = off_site(&Page { b, tab: &mut state.tabs[i], cancel }, env).await
        {
            out.lines.push(off_site_line(Some((step, action)), &site, false));
            out.stopped = Some("site");
            break;
        }
        // The user may have gone anywhere during a hand-off: that is theirs, not guarded.
        let guard_env;
        let env_for_checks = if matches!(action, Action::Handoff { .. } | Action::Captcha { method: CaptchaMethod::Handoff, .. }) {
            guard_env = Env { covered: None, ..env.clone() };
            &guard_env
        } else {
            env
        };
        let result = {
            let tab = &mut state.tabs[i];
            let mut page = Page { b, tab, cancel };
            if page.gone() {
                Err(format!("Error: tab {} was closed (or crashed). {}", page.tab.name, "Open a new one with new_tab or navigate."))
            } else if let Some(d) = page.dialog().filter(|_| !matches!(action, Action::Dialog { .. })) {
                Err(format!("Error: {} {} dialog is open and blocks the page: \"{}\". Answer it first: {{\"action\": \"dialog\", \"accept\": true}} (or false).", article(&d.kind).to_lowercase(), d.kind, short(&d.message, 200)))
            } else {
                let navs = page.navs();
                let logged = page.console_seq();
                let r = run_action(&mut page, action, env, &mut out).await;
                if r.is_ok() && action.acts() && !matches!(action, Action::Handoff { .. }) {
                    // A page that arrived on a browser check is not waited on to finish loading:
                    // the check is what is on screen, and it is clicked next.
                    let on_a_check = matches!(action, Action::Navigate { .. } | Action::Back | Action::Forward | Action::Reload)
                        && detect_read(&mut page).await.is_some_and(|d| d.found() && !d.passed);
                    if !on_a_check {
                        page.settle().await;
                    }
                }
                // Uncaught errors the action led to (recorded on local development pages, and on
                // tabs whose console was read).
                let thrown = if action.acts() { page.uncaught_since(logged) } else { Vec::new() };
                out.errors += thrown.len();
                let thrown_text = match thrown.len() {
                    0 => String::new(),
                    n => {
                        let mut t = thrown.iter().take(3).map(|e| format!("\n   The page threw: {}", page.tab.secrets.redact(e))).collect::<String>();
                        if n > 3 {
                            t.push_str(&format!("\n   … and {} more uncaught errors: read them with `console`.", n - 3));
                        }
                        t
                    }
                };
                match r {
                    Ok(mut text) => {
                        if page.navs() != navs && !matches!(action, Action::Navigate { .. } | Action::Back | Action::Forward | Action::Reload) {
                            text.push_str(&format!(" → the page moved to {}", short(&page.tab.secrets.redact(&mask_url(&page.url())), 120)));
                        }
                        text.push_str(&thrown_text);
                        Ok(text)
                    }
                    Err(e) => Err(format!("{e}{thrown_text}")),
                }
            }
        };
        acted |= action.acts();
        if matches!(action, Action::Navigate { .. } | Action::Back | Action::Forward | Action::Reload) {
            arrived = true;
        }
        // The site guard, after the action: what it says of a page the call was not approved for
        // (its title, its address, what the page threw) is not reported.
        if let Some(site) = off_site(&Page { b, tab: &mut state.tabs[i], cancel }, env_for_checks).await {
            out.lines.push(off_site_line(Some((step, action)), &site, true));
            out.stopped = Some("site");
            save_downloads(b, state, env, &mut out);
            break;
        }
        match result {
            Ok(text) => out.lines.push(step_line(step, action, &text)),
            Err(e) => {
                out.lines.push(format!("{step}. {}: {e}", action.label()));
                out.is_error = true;
                out.stopped = Some(if cancel.is_cancelled() { "cancelled" } else { "error" });
                break;
            }
        }
        if let Some(stop) = after_action(b, state, i, env_for_checks, &mut out, cancel).await {
            out.stopped = Some(stop);
            break;
        }
        // A popup becomes the current tab.
        if let Some(name) = state.current.clone()
            && let Some(j) = state.tab_index(&name)
        {
            cur = Some(j);
        }
    }

    // What the call ends on.
    let Some(i) = cur.filter(|i| *i < state.tabs.len()) else {
        if out.lines.is_empty() {
            out.lines.push("No tab is open in this session.".into());
        }
        return out;
    };
    let tab_name = state.tabs[i].name.clone();
    let mut page = Page { b, tab: &mut state.tabs[i], cancel };
    out.tab = Some(tab_name.clone());
    // A page the call was not approved for: nothing of it, not even its title or address.
    if out.stopped != Some("closed")
        && let Some(site) = off_site(&page, env).await
    {
        if out.stopped.is_none() {
            out.lines.push(off_site_line(None, &site, true));
            out.stopped = Some("site");
        }
        out.off_site = Some(site);
        return out;
    }
    out.url = page.tab.secrets.redact(&mask_url(&page.url()));
    out.title = page.title();
    if page.dialog().is_none()
        && !page.gone()
        && let Ok(Value::String(t)) = page.eval("document.title").await
    {
        // The browser's own record of the title lags behind the page.
        out.title = t;
    }
    out.title = page.tab.secrets.redact(&out.title);
    if out.stopped == Some("site") || out.stopped == Some("closed") || page.gone() {
        return out;
    }
    if page.dialog().is_none() && !cancel.is_cancelled() && (acted || batch.snapshot) && out.captcha.is_none() {
        let d = detect(&mut page).await;
        if d.found() {
            // A check that greets a page the call just arrived on is tried here, for free, rather
            // than left to the model to ask for: a challenge is something a caller should not have
            // to know to name. A box still standing open on the page is clicked the same way; an
            // image grid (a real challenge) is left alone, since only a person or a service can.
            let greets_the_page = d.kind == Some(Kind::CloudflareChallenge) || (d.challenge.is_none() && (d.checkbox.is_some() || d.widget.is_some()));
            if arrived && !d.passed && greets_the_page && !env.read_only && let Some(kind) = d.kind && !engine::is_let_go(page.b, &page.tab.session) {
                let (passed, clicks) = free_click(&mut page, kind, AUTO_BUDGET).await;
                out.captcha = Some(json!({"kind": kind.id(), "state": if passed { "passed" } else { "waiting" }, "method": "auto"}));
                out.lines.push(format!(
                    "{} check: {}",
                    kind.label(),
                    if !passed {
                        "not passed yet (see `captcha`)".to_owned()
                    } else if clicks == 0 {
                        "passed for free (it cleared on its own)".to_owned()
                    } else {
                        format!("passed for free (after {} on its checkbox)", if clicks == 1 { "one click".to_owned() } else { format!("{clicks} clicks") })
                    }
                ));
                // Whatever the check opened is left to load, and the page is where it is now.
                page.settle().await;
                out.url = page.tab.secrets.redact(&mask_url(&page.url()));
                if let Ok(Value::String(t)) = page.eval("document.title").await {
                    out.title = page.tab.secrets.redact(&t);
                }
                // A pass that lands the page on a site this call was not approved for: the same
                // guard as any other move, reported instead of the page's contents.
                if let Some(site) = off_site(&page, env).await {
                    out.lines.push(off_site_line(None, &site, true));
                    out.stopped = Some("site");
                    out.off_site = Some(site);
                    return out;
                }
            } else {
                out.lines.push(format!("{}{}", d.describe(), if d.passed { "" } else { " Use the `captcha` action." }));
                out.captcha = Some(json!({"kind": d.kind.map(Kind::id), "state": status_of(&d)}));
            }
        }
    }
    if page.dialog().is_some() {
        // The page waits inside the dialog's script and answers nothing until it is closed.
        return out;
    }
    if batch.snapshot && out.stopped != Some("cancelled") {
        match page.snapshot(None, SNAPSHOT_MAX).await {
            Ok((text, omitted)) => {
                let mut text = page.tab.secrets.redact(&text);
                if omitted > 0 {
                    text.push_str(&format!("\n… {omitted} more elements: use {{\"action\": \"snapshot\", \"query\": \"…\"}} to find one."));
                }
                out.snapshot = Some(text);
            }
            Err(e) => out.lines.push(e),
        }
    }
    if batch.screenshot && out.stopped != Some("cancelled") {
        shoot(&mut page, false, None, None, env, &mut out).await.unwrap_or_else(|e| out.lines.push(e));
    }
    out
}

/// Dollars as people write them: cents for whole amounts, up to five places for fractions of a
/// cent ($1.00, $0.0013, $0.00145).
pub(crate) fn usd(x: f64) -> String {
    if x == 0.0 || x >= 0.995 {
        return format!("${x:.2}");
    }
    let s = format!("{x:.5}");
    let s = s.trim_end_matches('0');
    let decimals = s.split('.').nth(1).map_or(0, str::len);
    if decimals < 2 { format!("${x:.2}") } else { format!("${s}") }
}

/// `3. click e4: done`; a result on lines of its own starts on the next line.
fn step_line(step: usize, action: &Action, text: &str) -> String {
    if text.starts_with('\n') { format!("{step}. {}:{text}", action.label()) } else { format!("{step}. {}: {text}", action.label()) }
}

pub(crate) fn article(word: &str) -> &'static str {
    if word.starts_with(['a', 'e', 'i', 'o', 'u']) { "An" } else { "A" }
}

fn state_tab_name(state: &SessionState, i: usize) -> String {
    state.tabs.get(i).map(|t| t.name.clone()).unwrap_or_default()
}

fn tab_names(state: &SessionState) -> String {
    if state.tabs.is_empty() {
        return "This session has no tabs yet.".into();
    }
    format!("Its tabs: {}.", state.tabs.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", "))
}

/// The session's tabs: the title and address of those on sites the call was approved for, only
/// the site of the others.
fn list_tabs(b: &Browser, state: &SessionState, env: &Env) -> String {
    if state.tabs.is_empty() {
        return "no tabs yet".into();
    }
    let st = b.hub.lock();
    let mut lines = vec![String::new()];
    for t in &state.tabs {
        let info = st.targets.get(&t.target_id).cloned().unwrap_or_default();
        let mark = if state.current.as_deref() == Some(t.name.as_str()) { " (current)" } else { "" };
        let private = if t.private { " [private]" } else { "" };
        let hidden = env.covered.as_ref().and_then(|c| uncovered(&engine::tab_urls(&st, &t.target_id, &t.session), c));
        match hidden {
            Some(p) => lines.push(format!("  {}{mark}{private}: on {} (not approved for this call: its title and address are not shown)", t.name, place_name(&p))),
            None => lines.push(format!("  {}{mark}{private}: \"{}\" — {}", t.name, short(&t.secrets.redact(&info.title), 80), short(&t.secrets.redact(&mask_url(&info.url)), 120))),
        }
    }
    lines.join("\n")
}

fn list_downloads(b: &Browser, state: &SessionState) -> String {
    let mut lines = vec![String::new()];
    for (name, path, size) in &state.saved {
        lines.push(format!("  {name} ({}) → {}", human_size(*size), path.display()));
    }
    let frames: Vec<String> = {
        let st = b.hub.lock();
        state.tabs.iter().flat_map(|t| st.pages.get(&t.session).map(|p| p.frames.clone()).unwrap_or_default()).collect()
    };
    for d in b.hub.lock().downloads.iter().filter(|d| frames.contains(&d.frame_id) && d.state == "inProgress") {
        lines.push(format!("  {} (downloading: {} of {})", d.name, human_size(d.received), if d.total > 0 { human_size(d.total) } else { "?".into() }));
    }
    if lines.len() == 1 {
        return "none in this session".into();
    }
    lines.join("\n")
}

pub(crate) fn human_size(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{:.0} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

async fn sleep(cancel: &CancellationToken, d: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(d) => true,
        _ = cancel.cancelled() => false,
    }
}

/// Checks after each action: addresses the URL rules refused, dialogs, popups, downloads, and
/// whether the page left the sites the call was approved for. `Some(reason)` stops the batch.
async fn after_action(b: &Browser, state: &mut SessionState, i: usize, env: &Env, out: &mut Outcome, cancel: &CancellationToken) -> Option<&'static str> {
    // Downloads of the session's pages.
    save_downloads(b, state, env, out);
    // Popups: adopted as tabs, the newest becomes current.
    let popups = engine::new_popups(b, state);
    for (target, popup_private) in popups {
        match engine::adopt(b, state, &target, popup_private).await {
            Ok(j) => {
                super::view::window_opened(b, state.owner.as_ref(), &target, None).await;
                let (url, urls) = {
                    let st = b.hub.lock();
                    (st.targets.get(&target).map(|t| t.url.clone()).unwrap_or_default(), engine::tab_urls(&st, &target, &state.tabs[j].session))
                };
                if let Err(why) = site::checked(&url, &env.policy).map(|_| ())
                    && !url.is_empty()
                    && url != "about:blank"
                {
                    let t = state.tabs.remove(j);
                    let _ = b.call("Target.closeTarget", json!({"targetId": t.target_id}), None).await;
                    out.lines.push(format!("   The page opened a window at {}, which was closed: {}", short(&mask_url(&url), 100), why.trim_start_matches("Error: ")));
                    continue;
                }
                // Where a popup is shows only when the call was approved for it.
                let shown = match env.covered.as_ref().and_then(|c| uncovered(&urls, c)) {
                    Some(Place::Site(site)) => format!("on {site}"),
                    Some(_) => "loading".into(),
                    None if url.is_empty() => "loading".into(),
                    None => short(&state.secrets.redact(&mask_url(&url)), 100),
                };
                out.lines.push(format!("   The page opened a new tab, {} ({shown}); the next actions work there.", state.tabs[j].name));
            }
            Err(e) => out.lines.push(format!("   The page opened a new window codado could not take over: {e}")),
        }
    }
    let cur = state.current.as_deref().and_then(|n| state.tab_index(n)).unwrap_or(i.min(state.tabs.len().saturating_sub(1)));
    let tab = state.tabs.get_mut(cur)?;
    let page = Page { b, tab, cancel };
    // Nothing of a page the call was not approved for (its dialog's message included).
    if let Some(site) = off_site(&page, env).await {
        out.lines.push(off_site_line(None, &site, true));
        return Some("site");
    }
    for blocked in page.take_blocked() {
        out.lines.push(format!("   The browser did not open {}: {}", short(&page.tab.secrets.redact(&mask_url(&blocked.url)), 120), blocked.why.trim_start_matches("Error: ")));
    }
    if let Some(d) = page.dialog() {
        out.lines.push(format!(
            "   {} {} dialog opened: \"{}\". Answer it with {{\"action\": \"dialog\", \"accept\": true}} (or false; a prompt takes `text`). Until then the page shows nothing else.",
            article(&d.kind),
            d.kind,
            short(&page.tab.secrets.redact(&d.message), 300)
        ));
        return Some("dialog");
    }
    None
}

/// Windows device names: a file named so, whatever its extension, is the device.
const DEVICE_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "conin$", "conout$", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "com\u{b9}", "com\u{b2}", "com\u{b3}", "lpt0", "lpt1",
    "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9", "lpt\u{b9}", "lpt\u{b2}", "lpt\u{b3}",
];
/// Files that act when the folder they are in is shown, or that run what they point at when
/// opened: saved with `.download` after their name, so they do neither.
const ACTIVE_EXTENSIONS: &[&str] = &["lnk", "url", "scf", "library-ms", "searchconnector-ms", "website", "settingcontent-ms", "appref-ms", "desktop", "webloc", "inetloc", "fileloc"];
/// Folder settings files: saved with `download-` before their name.
const ACTIVE_NAMES: &[&str] = &["desktop.ini", "autorun.inf", "folder.htt", ".directory"];

/// A download's name as it is saved: no path or control characters, no Windows device name,
/// nothing that acts by being in a folder, at most 150 characters.
pub(crate) fn safe_download_name(name: &str) -> String {
    let safe: String = name.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    // Windows drops trailing dots and spaces (`a.lnk.` is `a.lnk`).
    let safe = safe.trim().trim_end_matches(['.', ' ']).to_owned();
    let mut safe: String = safe.chars().take(150).collect();
    let lower = safe.to_lowercase();
    if ACTIVE_NAMES.contains(&lower.as_str()) {
        safe = format!("download-{safe}");
    }
    let stem = lower.split('.').next().unwrap_or("").trim_end();
    if DEVICE_NAMES.contains(&stem) {
        safe = format!("download-{safe}");
    }
    if safe.is_empty() || safe.starts_with('.') {
        safe = format!("download{safe}");
    }
    if let Some((_, ext)) = safe.rsplit_once('.')
        && ACTIVE_EXTENSIONS.contains(&ext.to_lowercase().as_str())
    {
        safe.push_str(".download");
    }
    safe
}

fn save_downloads(b: &Browser, state: &mut SessionState, env: &Env, out: &mut Outcome) {
    let frames: Vec<String> = {
        let st = b.hub.lock();
        state.tabs.iter().flat_map(|t| st.pages.get(&t.session).map(|p| p.frames.clone()).unwrap_or_default()).collect()
    };
    let finished: Vec<engine::Download> =
        b.hub.lock().downloads.iter().filter(|d| frames.contains(&d.frame_id) && d.state != "inProgress" && !state.downloads_seen.contains(&d.guid)).cloned().collect();
    for d in finished {
        state.downloads_seen.push(d.guid.clone());
        let from = b.downloads.join(&d.guid);
        let size = std::fs::metadata(&from).map_or(d.received, |m| m.len());
        if d.too_big || (d.state == "completed" && size > engine::MAX_DOWNLOAD) {
            let _ = std::fs::remove_file(&from);
            out.lines.push(format!("   The download of {} was stopped: it is bigger than {}, the most the browser keeps.", short(&d.name, 100), human_size(engine::MAX_DOWNLOAD)));
            continue;
        }
        if d.state != "completed" {
            out.lines.push(format!("   The download of {} was cancelled.", short(&d.name, 100)));
            continue;
        }
        let Some(dir) = env.downloads_dir.clone() else { continue };
        let _ = std::fs::create_dir_all(&dir);
        let safe = safe_download_name(&d.name);
        let mut to = dir.join(&safe);
        let mut k = 2;
        while to.exists() {
            let (stem, ext) = safe.rsplit_once('.').map_or((safe.clone(), String::new()), |(s, e)| (s.to_owned(), format!(".{e}")));
            to = dir.join(format!("{stem} ({k}){ext}"));
            k += 1;
        }
        match std::fs::rename(&from, &to).or_else(|_| std::fs::copy(&from, &to).map(|_| ())) {
            Ok(()) => {
                let size = std::fs::metadata(&to).map(|m| m.len()).unwrap_or(d.received);
                out.lines.push(format!("   Downloaded {} ({}) to {}", d.name, human_size(size), to.display()));
                out.downloads.push(json!({"name": d.name, "path": to.to_string_lossy(), "bytes": size}));
                state.saved.push((d.name.clone(), to, size));
            }
            Err(e) => out.lines.push(format!("   The download of {} finished but could not be saved: {e}", d.name)),
        }
    }
}

async fn detect(page: &mut Page<'_>) -> Detected {
    detect_read(page).await.unwrap_or_default()
}

/// `None` when the page could not be read (it is between documents, say).
async fn detect_read(page: &mut Page<'_>) -> Option<Detected> {
    let doc = page.document().await.ok()?;
    let mut d = captcha::detect(&doc);
    if d.found()
        && !d.passed
        && (page.eval(captcha::TOKEN_PRESENT_JS).await.ok().and_then(|v| v.as_bool()) == Some(true) || turnstile_live_token(page, &d).await)
    {
        d.passed = true;
    }
    Some(d)
}

/// Calls `function` on the DOM node a backend id names (a response field may sit in a closed shadow
/// root, where `document.querySelectorAll` cannot see it and a `value` attribute is not the live
/// property). Returns the function's value.
async fn node_call(page: &Page<'_>, backend: i64, function: &str, args: Value) -> Option<Value> {
    let obj = page.call("DOM.resolveNode", json!({"backendNodeId": backend})).await.ok()?;
    let object_id = obj.pointer("/object/objectId")?.as_str()?.to_owned();
    let r = page.call("Runtime.callFunctionOn", json!({"objectId": object_id, "functionDeclaration": function, "arguments": args, "returnByValue": true})).await.ok()?;
    r.pointer("/result/value").cloned()
}

/// Whether a Turnstile response field already holds a token, read from the input's live `value`
/// (the page's script sets the property, never the attribute).
async fn turnstile_live_token(page: &Page<'_>, d: &Detected) -> bool {
    for &backend in &d.turnstile_inputs {
        if matches!(node_call(page, backend, "function() { return typeof this.value === 'string' && this.value.length > 20; }", json!([])).await, Some(Value::Bool(true))) {
            return true;
        }
    }
    false
}

/// Puts a solved token into a Turnstile response field through the node itself (works in a closed
/// shadow root too) and fires the events a page listens for.
async fn set_turnstile_value(page: &Page<'_>, backend: i64, token: &str) -> bool {
    let args = json!([{"value": token, "type": "string"}]);
    matches!(
        node_call(
            page,
            backend,
            "function(t) { this.value = t; this.dispatchEvent(new Event('input', {bubbles: true})); this.dispatchEvent(new Event('change', {bubbles: true})); return this.value.length > 20; }",
            args
        )
        .await,
        Some(Value::Bool(true))
    )
}

/// Text field kinds the agent may not type into.
async fn refuse_password(page: &mut Page<'_>, node: Option<&RefNode>) -> Result<(), String> {
    let is_pw = match node {
        Some(n) => page.call_fn(n, READ_FIELD_TYPE, Value::Null).await?.as_str() == Some("password"),
        None => page.eval(FOCUSED_IS_PASSWORD).await.ok().and_then(|v| v.as_bool()).unwrap_or(false),
    };
    if is_pw {
        return Err("Error: that is a password field. codado does not type passwords the model knows: use a saved login ({\"action\": \"login\", \"login\": \"<name>\", \"password\": \"e…\"}), make one for a new account with new_login, or hand the page to the user (handoff).".into());
    }
    Ok(())
}

async fn focus(page: &Page<'_>, node: &RefNode) -> Result<(), String> {
    let _ = page.call_on(&node.session, "DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": node.backend})).await;
    page.call_on(&node.session, "DOM.focus", json!({"backendNodeId": node.backend})).await.map(|_| ()).map_err(|e| {
        if e.contains("focus") { "Error: that element cannot take typing (it is not a field): click a text field, or take a snapshot.".to_owned() } else { e }
    })
}

/// Fills a text field with `value` as typing would (select what is there, insert the text).
async fn fill_field(page: &mut Page<'_>, node: &RefNode, value: &str) -> Result<String, String> {
    focus(page, node).await?;
    let how = page.call_fn(node, PREPARE_FILL, json!([value])).await?;
    match how.as_str().unwrap_or("") {
        "set" => return Ok("set".into()),
        "select" => return Err("Error: that is a list box: use {\"action\": \"select\", \"ref\": …, \"option\": \"…\"}.".into()),
        w if w.starts_with("wrong:") => return Err(format!("Error: that element ({}) does not take text.", &w[6..])),
        _ => {}
    }
    if value.is_empty() {
        let chord = keys::parse_chords("backspace")?.remove(0);
        for ev in keys::press_events(&chord) {
            page.input("Input.dispatchKeyEvent", ev).await?;
        }
    } else {
        page.input("Input.insertText", json!({"text": value})).await?;
    }
    let now = page.call_fn(node, READ_VALUE, Value::Null).await.ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    if now != value && !now.is_empty() {
        return Ok(format!("done; the field now holds \"{}\" (the page changed what was typed)", short(&now, 80)));
    }
    Ok("done".into())
}

/// Types a secret into a password field: the text never appears in any result. The field must
/// have the focus right before the text goes in (a page that moves the focus elsewhere gets
/// nothing), and must hold the text afterwards.
async fn fill_secret(page: &mut Page<'_>, node: &RefNode, secret: &str, what: &str) -> Result<(), String> {
    if page.call_fn(node, READ_FIELD_TYPE, Value::Null).await?.as_str() != Some("password") {
        return Err(format!("Error: {what} is not a password field (input type=password): take a snapshot and pick the field marked `password`."));
    }
    focus(page, node).await?;
    let how = page.call_fn(node, PREPARE_FILL, json!([""])).await?;
    if how.as_str() != Some("text") {
        return Err(format!("Error: {what} does not take text."));
    }
    page.tab.secrets.add(secret);
    if page.call_fn(node, HAS_FOCUS, Value::Null).await?.as_bool() != Some(true) || page.call_fn(node, READ_FIELD_TYPE, Value::Null).await?.as_str() != Some("password") {
        return Err(format!("Error: the page moved the focus away from {what} (or changed the field), so the password was not typed. Take a snapshot and try again, or hand the page to the user."));
    }
    let navs = page.navs();
    page.tab.filled.push((node.clone(), navs));
    page.input("Input.insertText", json!({"text": secret})).await?;
    if page.call_fn(node, HOLDS, json!([secret])).await.ok().and_then(|v| v.as_bool()) != Some(true) {
        return Err(format!("Error: the password did not end up whole in {what} (the field may cut it short, or the page moved the focus while it was typed). Take a snapshot and check the page before going on."));
    }
    Ok(())
}

/// The frame an element is in must be on `site` (a saved login's): a frame from another site
/// inside the page gets no password.
async fn require_frame_site(page: &Page<'_>, node: &RefNode, site: &str, what: &str) -> Result<(), String> {
    let url = page.frame_url(node).await.unwrap_or_default();
    match site::site_of(&url) {
        Some(s) if s == site => Ok(()),
        other => Err(format!(
            "Error: {what} is in a frame from {}, not {site}: a login is only typed into its own site's page.",
            other.unwrap_or_else(|| "no site".to_owned())
        )),
    }
}

/// Waits for a page to finish loading (its `load` lifecycle, with no load in flight), or — once its
/// content is there — for a browser check's box to appear: a challenge draws its box long before
/// its own load ends, and waiting for the load first is what made the click feel late. A page whose
/// content never even started is an error, as it was before.
async fn wait_loaded(page: &mut Page<'_>) -> Result<(), String> {
    let start = Instant::now();
    let mut next_check = Instant::now();
    loop {
        let Some((loading, life, dialog)) = page.state(|p| (p.loading, p.lifecycle.clone(), p.dialog.is_some())) else {
            return Err("Error: the tab closed.".into());
        };
        if dialog || page.cancel.is_cancelled() || (life.iter().any(|l| l == "load") && !loading) {
            return Ok(());
        }
        let dom = life.iter().any(|l| l == "DOMContentLoaded");
        if dom && Instant::now() >= next_check {
            next_check = Instant::now() + Duration::from_millis(500);
            if detect_read(page).await.is_some_and(|d| d.found() && !d.passed) {
                return Ok(());
            }
        }
        if dom && start.elapsed() > Duration::from_secs(15) {
            return Ok(());
        }
        if start.elapsed() >= engine::LOAD_CAP {
            return if dom {
                Ok(())
            } else {
                Err(format!("Error: the page did not finish loading within {} s (it may still be usable: take a snapshot).", engine::LOAD_CAP.as_secs()))
            };
        }
        if page.gone() {
            return Err("Error: the page crashed or the tab closed while loading.".into());
        }
        let _ = page.sleep(Duration::from_millis(200)).await;
    }
}

async fn navigate(page: &mut Page<'_>, url: &str, env: &Env) -> Result<String, String> {
    let checked = site::checked(url, &env.policy)?;
    // Going to a local development page: its console is recorded from its first script on.
    if site::is_dev(checked.as_str(), &env.policy) {
        page.console_on(super::devtools::Capture::Auto).await?;
    }
    page.state_mut(|p| {
        p.lifecycle.clear();
        p.loading = true;
    });
    let r = page.call("Page.navigate", json!({"url": checked.as_str()})).await;
    let r = match r {
        Ok(r) => r,
        Err(e) => {
            page.state_mut(|p| p.loading = false);
            return Err(e);
        }
    };
    if let Some(err) = r.get("errorText").and_then(Value::as_str).filter(|e| !e.is_empty()) {
        page.state_mut(|p| p.loading = false);
        let blocked = take_main_blocked(page);
        if blocked.is_none() && let Some(why) = insecure_refusal(checked.as_str(), err, page.b.insecure) {
            return Err(why);
        }
        if err.contains("BLOCKED_BY_CLIENT") {
            let why = blocked.as_ref().map_or_else(|| "Error: blocked".to_owned(), |b| b.why.clone());
            let to = blocked.map(|b| short(&page.tab.secrets.redact(&mask_url(&b.url)), 100)).unwrap_or_default();
            return Err(format!("{why} (it redirected to {to})"));
        }
        if err.contains("ERR_ABORTED") {
            // A download, or a page that stopped its own load.
            return Ok("the address started a download or stopped loading (see the downloads line, if any)".into());
        }
        return Err(format!("Error: could not open {}: {err}", short(checked.as_str(), 120)));
    }
    if r.get("loaderId").is_none() {
        page.state_mut(|p| p.loading = false);
        return Ok("moved within the page".into());
    }
    wait_loaded(page).await?;
    // A name that resolved to an address the rules refuse: the page was stopped and left blank.
    if let Some(b) = take_main_blocked(page) {
        return Err(format!("{} The tab was left blank.", b.why));
    }
    let now = page.eval("location.href").await.ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_else(|| page.url());
    let title = page.eval("document.title").await.ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    let mut text = format!("loaded \"{}\"", short(&page.tab.secrets.redact(&title), 80));
    if now.trim_end_matches('/') != checked.as_str().trim_end_matches('/') {
        text.push_str(&format!(" at {}", short(&page.tab.secrets.redact(&mask_url(&now)), 120)));
    }
    Ok(text)
}

/// Why the browser itself refused a site whose connection is not secure, and what the user can do.
fn insecure_refusal(url: &str, err: &str, allowed: bool) -> Option<String> {
    let what = if err.contains("ERR_CERT_") || err.contains("ERR_SSL_") {
        "the site's security certificate is not valid"
    } else if err.contains("BLOCKED_BY_CLIENT") && url.starts_with("http://") {
        "the browser does not open plain http sites by itself"
    } else {
        return None;
    };
    let next = if allowed || err.contains("ERR_SSL_") {
        ""
    } else {
        " Only the user can allow this: Settings › Browser › Allow insecure sites. Tell them, and why the site needs it."
    };
    Some(format!("Error: could not open {}: {what} ({err}).{next}", short(url, 120)))
}

/// The refused document that was the page's own, if any (the frames' are reported after the
/// action).
fn take_main_blocked(page: &Page<'_>) -> Option<engine::Blocked> {
    page.state_mut(|p| p.blocked.iter().position(|b| b.main).map(|i| p.blocked.remove(i))).flatten()
}

async fn history(page: &mut Page<'_>, delta: i64) -> Result<String, String> {
    let h = page.call("Page.getNavigationHistory", json!({})).await?;
    let idx = h.get("currentIndex").and_then(Value::as_i64).unwrap_or(0) + delta;
    let entries = h.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
    let Some(entry) = usize::try_from(idx).ok().and_then(|i| entries.get(i)) else {
        return Err(format!("Error: there is no {} page in this tab's history.", if delta < 0 { "earlier" } else { "later" }));
    };
    page.call("Page.navigateToHistoryEntry", json!({"entryId": entry.get("id")})).await?;
    page.settle().await;
    let url = entry.get("url").and_then(Value::as_str).unwrap_or("");
    Ok(format!("now at {}", short(&page.tab.secrets.redact(&mask_url(url)), 120)))
}

/// Where a screenshot is saved: a .png in the working directory, and never in place of a file.
fn save_place(given: &str, env: &Env) -> Result<std::path::PathBuf, String> {
    if env.read_only {
        return Err("Error: this agent browses read-only, so it cannot save files.".into());
    }
    let mut path = (env.resolve)(given);
    match path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()) {
        Some(e) if e == "png" => {}
        None => {
            path.set_extension("png");
        }
        Some(_) => return Err("Error: screenshots are PNG pictures: give `save` a name that ends in .png.".into()),
    }
    if crate::is_network_path(&path) || !crate::real_path(&path).starts_with(crate::real_path(&env.cwd)) {
        return Err(format!("Error: a screenshot can only be saved in the working directory ({}).", env.cwd.display()));
    }
    if let Some(why) = (env.protects)(&crate::real_path(&path)) {
        return Err(format!("Error: {} {why}: save the screenshot somewhere else.", path.display()));
    }
    Ok(path)
}

/// Writes `png` to `path`, or to `name-2.png`, `name-3.png`… when that name is taken.
fn save_new(path: &std::path::Path, png: &[u8]) -> Result<std::path::PathBuf, String> {
    use std::io::Write;
    crate::write::ensure_parent(path)?;
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    for n in 1..1000 {
        let p = if n == 1 { path.to_owned() } else { path.with_file_name(format!("{stem}-{n}.png")) };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => return f.write_all(png).map(|()| p.clone()).map_err(|e| crate::write::io_write_error(&p, &e)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(crate::write::io_write_error(&p, &e)),
        }
    }
    Err(format!("Error: {} and its numbered names are all taken: choose another name.", path.display()))
}

async fn shoot(page: &mut Page<'_>, full: bool, element: Option<&RefNode>, save: Option<&str>, env: &Env, out: &mut Outcome) -> Result<(), String> {
    let place = save.map(|s| save_place(s, env)).transpose()?;
    if !env.vision && place.is_none() {
        return Err("Error: this model cannot see images: use snapshot or text to read the page.".into());
    }
    // Text is taken out of what the model reads; pixels cannot be.
    if page.shows_secret().await {
        return Err(SHOWS_SECRET.into());
    }
    let (png, w, h, cut) = page.screenshot(full, element).await?;
    if let Some(place) = place {
        let saved = save_new(&place, &png)?;
        out.lines.push(format!("   Saved to {}.", saved.display()));
        if !env.vision {
            return Ok(());
        }
    }
    let name = format!("browser-{}-{}.png", page.tab.name, out.shots.len() + 1);
    out.shots.push((name, png));
    out.lines.push(format!("   Screenshot attached ({w}×{h}{}); `at` points are pixels of it.", if cut { ", cut at 8000 px of the page's length" } else { "" }));
    Ok(())
}

async fn point_for(page: &mut Page<'_>, target: &Target, check: bool) -> Result<(f64, f64), String> {
    match target {
        Target::Ref(r) => {
            let node = page.node(r)?;
            let (x, y, w, h) = page.element_box(&node, true).await?;
            let (cx, cy) = (x + w / 2.0, y + h / 2.0);
            if check {
                page.check_hit(&node, cx, cy).await?;
            }
            Ok((cx, cy))
        }
        Target::At(x, y) => page.screen_point(*x, *y).await,
    }
}

async fn run_action(page: &mut Page<'_>, action: &Action, env: &Env, out: &mut Outcome) -> Result<String, String> {
    match action {
        Action::Navigate { url } => navigate(page, url, env).await,
        Action::Back => history(page, -1).await,
        Action::Forward => history(page, 1).await,
        Action::Reload => {
            page.state_mut(|p| {
                p.lifecycle.clear();
                p.loading = true;
            });
            page.call("Page.reload", json!({})).await?;
            page.wait_load().await?;
            Ok("reloaded".into())
        }
        Action::Snapshot { query, max } => {
            let (text, omitted) = page.snapshot(query.as_deref(), max.unwrap_or(SNAPSHOT_MAX)).await?;
            let text = page.tab.secrets.redact(&text);
            let more = if omitted > 0 { format!("\n… {omitted} more (narrow it with `query`)") } else { String::new() };
            if text.is_empty() {
                return Ok(if query.is_some() { "nothing matches".into() } else { "the page has no elements".into() });
            }
            Ok(format!("\n{text}{more}"))
        }
        Action::Text { offset } => {
            let html = page.eval("document.documentElement ? document.documentElement.outerHTML : ''").await?;
            let text = crate::webfetch::html_to_text(html.as_str().unwrap_or(""));
            let text = page.tab.secrets.redact(&text);
            let total = text.chars().count();
            if *offset >= total && total > 0 {
                return Err(format!("Error: the page text has {total} characters; offset {offset} is past the end."));
            }
            let chunk: String = text.chars().skip(*offset).take(TEXT_PAGE).collect();
            let end = offset + chunk.chars().count();
            let more = if end < total { format!("\n[… {} more characters: {{\"action\": \"text\", \"offset\": {end}}}]", total - end) } else { String::new() };
            Ok(format!("\n{chunk}{more}"))
        }
        Action::Screenshot { full_page, target, save } => {
            let node = match target {
                Some(r) => Some(page.node(r)?),
                None => None,
            };
            shoot(page, *full_page, node.as_ref(), save.as_deref(), env, out).await?;
            Ok("taken".into())
        }
        Action::Click { target, button, count, modifiers } => {
            let (x, y) = point_for(page, target, true).await?;
            page.click_at(x, y, button.cdp(), *count, keys::modifier_bits(modifiers)).await?;
            Ok("done".into())
        }
        Action::Hover { target } => {
            let (x, y) = point_for(page, target, false).await?;
            page.move_to(x, y).await?;
            Ok("done".into())
        }
        Action::Type { text, target } => {
            let node = match target {
                Some(r) => Some(page.node(r)?),
                None => None,
            };
            refuse_password(page, node.as_ref()).await?;
            if let Some(n) = &node {
                focus(page, n).await?;
            }
            type_text(page, text).await?;
            Ok(format!("typed {} characters", text.chars().count()))
        }
        Action::Fill { target, value } => {
            let node = page.node(target)?;
            refuse_password(page, Some(&node)).await?;
            fill_field(page, &node, value).await
        }
        Action::Select { target, options } => {
            let node = page.node(target)?;
            let r = page.call_fn(&node, SELECT_JS, json!([options])).await?;
            if let Some(e) = r.get("error").and_then(Value::as_str) {
                return Err(format!("Error: {e}."));
            }
            let picked: Vec<String> = r.get("ok").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
            Ok(format!("selected \"{}\"", picked.join("\", \"")))
        }
        Action::Check { target, on } => {
            let node = page.node(target)?;
            let state = page.call_fn(&node, READ_CHECKED, Value::Null).await?;
            if state.as_bool() == Some(*on) {
                return Ok(format!("already {}", if *on { "checked" } else { "unchecked" }));
            }
            let (x, y) = point_for(page, &Target::Ref(target.clone()), true).await?;
            page.click_at(x, y, "left", 1, 0).await?;
            page.sleep(Duration::from_millis(150)).await;
            let mut now = page.call_fn(&node, READ_CHECKED, Value::Null).await.unwrap_or(Value::Null);
            if now.as_bool() != Some(*on) && now.is_boolean() {
                page.call_fn(&node, "function(){this.click()}", Value::Null).await?;
                now = page.call_fn(&node, READ_CHECKED, Value::Null).await.unwrap_or(Value::Null);
            }
            match now.as_bool() {
                Some(v) if v == *on => Ok(if *on { "checked".into() } else { "unchecked".into() }),
                Some(_) => Err("Error: clicking it did not change it (the page may not allow it yet).".into()),
                None => Ok("clicked (the element does not say whether it is checked)".into()),
            }
        }
        Action::Key { keys: k, repeat } => {
            let chords = keys::parse_chords(k)?;
            if chords.iter().any(keys::types_text) {
                refuse_password(page, None).await?;
            }
            if chords.iter().any(keys::selects_or_copies) && page.shows_secret().await {
                return Err(SHOWS_SECRET.into());
            }
            for _ in 0..*repeat {
                for chord in &chords {
                    for ev in keys::press_events(chord) {
                        page.input("Input.dispatchKeyEvent", ev).await?;
                    }
                }
            }
            Ok("pressed".into())
        }
        Action::Scroll { target: Some(r), .. } => {
            let node = page.node(r)?;
            page.call_on(&node.session, "DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": node.backend})).await?;
            Ok("scrolled it into view".into())
        }
        Action::Scroll { target: None, dir, amount } => {
            let (_, _, w, h) = page.viewport().await?;
            let px = f64::from(*amount) * 100.0;
            let (dx, dy) = match dir {
                Dir::Up => (0.0, -px),
                Dir::Down => (0.0, px),
                Dir::Left => (-px, 0.0),
                Dir::Right => (px, 0.0),
            };
            let before = page.viewport().await?;
            page.input("Input.dispatchMouseEvent", json!({"type": "mouseWheel", "x": w / 2.0, "y": h / 2.0, "deltaX": dx, "deltaY": dy})).await?;
            page.sleep(Duration::from_millis(200)).await;
            let after = page.viewport().await?;
            if (after.0 - before.0).abs() < 1.0 && (after.1 - before.1).abs() < 1.0 {
                return Ok("the page did not move (at its end, or the scrolling area is elsewhere: scroll to a ref inside it)".into());
            }
            Ok(format!("scrolled to {:.0}, {:.0}", after.0, after.1))
        }
        Action::Upload { target, paths } => {
            let node = page.node(target)?;
            let mut files = Vec::new();
            for p in paths {
                let abs = (env.resolve)(p);
                if !abs.is_file() {
                    return Err(format!("Error: {} is not a file.", abs.display()));
                }
                files.push(abs.to_string_lossy().into_owned());
            }
            page.call_on(&node.session, "DOM.setFileInputFiles", json!({"files": files, "backendNodeId": node.backend})).await.map_err(|e| {
                if e.contains("file") { format!("{e}: the ref must be a file field (input type=file)") } else { e }
            })?;
            Ok(format!("gave the field {} file{}", files.len(), if files.len() == 1 { "" } else { "s" }))
        }
        Action::Dialog { accept, text } => {
            let Some(d) = page.dialog() else { return Err("Error: no dialog is open.".into()) };
            let mut params = json!({"accept": accept});
            if let Some(t) = text {
                params["promptText"] = json!(t);
            }
            page.call("Page.handleJavaScriptDialog", params).await?;
            page.state_mut(|p| p.dialog = None);
            Ok(format!("{} the {} \"{}\"", if *accept { "accepted" } else { "dismissed" }, d.kind, short(&page.tab.secrets.redact(&d.message), 100)))
        }
        Action::WaitFor { text, gone, url, timeout_ms } => wait_for(page, text.as_deref(), gone.as_deref(), url.as_deref(), Duration::from_millis(*timeout_ms)).await,
        Action::Captcha { method, page_action } => captcha_action(page, *method, page_action.as_deref(), env, out).await,
        Action::Handoff { message } => {
            if no_window(page.b) {
                return Err(HEADLESS.into());
            }
            let r = handoff(page, env, message, false).await;
            out.handoff = match &r {
                Ok((HandoffEnd::Done, _)) => Some("done"),
                Ok((HandoffEnd::Solved, _)) => Some("solved"),
                Ok((HandoffEnd::Skipped, _)) => Some("skipped"),
                Err(_) if page.cancel.is_cancelled() => None,
                Err(_) => Some("timeout"),
            };
            let (end, note) = r?;
            let note = note.map(|n| format!(" {n}")).unwrap_or_default();
            match end {
                HandoffEnd::Skipped => Err(format!("Error: the user skipped the hand-off. Do not ask again for the same step; ask the user how to go on.{note}")),
                HandoffEnd::Done | HandoffEnd::Solved => Ok(format!("the user finished and pressed Done{note}")),
            }
        }
        Action::Login { login, username, password } => {
            let store = env.logins.as_ref().ok_or("Error: saved logins are not available here.")?;
            let Some(saved) = store.get(login)? else {
                let here = site_now(page).unwrap_or_default();
                let names: Vec<String> = store.list()?.into_iter().filter(|l| l.site == here).map(|l| l.name).collect();
                return Err(format!(
                    "Error: there is no saved login named \"{login}\". {}",
                    if names.is_empty() { format!("None is saved for {here}: ask the user to add one in Settings › Browser, or hand the page to them.") } else { format!("Saved for {here}: {}.", names.join(", ")) }
                ));
            };
            let here = site_now(page);
            if here.as_deref() != Some(saved.site.as_str()) {
                return Err(format!("Error: the saved login \"{}\" is for {}, and this page is on {}: it is only typed into its own site.", saved.name, saved.site, here.unwrap_or_else(|| "no site".into())));
            }
            // The fields too: a frame from another site inside the page is not the site.
            let user_node = username.as_deref().map(|u| page.node(u)).transpose()?;
            let node = page.node(password)?;
            if let (Some(n), Some(u)) = (&user_node, username) {
                require_frame_site(page, n, &saved.site, u).await?;
            }
            require_frame_site(page, &node, &saved.site, password).await?;
            if let Some(n) = &user_node {
                fill_field(page, n, &saved.username).await?;
            }
            fill_secret(page, &node, &saved.password, password).await?;
            Ok(format!("filled the saved login \"{}\" ({}){}", saved.name, saved.username, if username.is_some() { "" } else { " (the password only)" }))
        }
        Action::NewLogin { username, username_ref, password, confirm, name } => {
            let store = env.logins.as_ref().ok_or("Error: saved logins are not available here.")?;
            let here = site_now(page).ok_or("Error: the page has no site to save a login for.")?;
            // Every field must be in a frame of the page's own site.
            for r in [username_ref.as_deref(), Some(password.as_str()), confirm.as_deref()].into_iter().flatten() {
                let node = page.node(r)?;
                require_frame_site(page, &node, &here, r).await?;
            }
            let secret = logins::generate_password();
            let name = match name {
                Some(n) => n.clone(),
                None => store.free_name(&here)?,
            };
            let created_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
            store.add_new(Login { name: name.clone(), site: here.clone(), username: username.clone(), password: secret.clone(), created_at, generated: true }).map_err(|e| format!("Error: {e}"))?;
            let filled = async {
                if let Some(u) = username_ref {
                    let node = page.node(u)?;
                    fill_field(page, &node, username).await?;
                }
                let node = page.node(password)?;
                fill_secret(page, &node, &secret, password).await?;
                if let Some(c) = confirm {
                    let node = page.node(c)?;
                    fill_secret(page, &node, &secret, c).await?;
                }
                Ok::<(), String>(())
            }
            .await;
            if let Err(e) = filled {
                let _ = store.remove(&name);
                return Err(e);
            }
            Ok(format!(
                "made a new password, typed it into {password}{}, and saved it with {username} as the login \"{name}\" for {here} (the user sees it in Settings › Browser; it is never shown to you)",
                confirm.as_ref().map(|c| format!(" and {c}")).unwrap_or_default()
            ))
        }
        Action::Console { level, all } => page.read_console(level.as_deref(), *all).await,
        Action::Network(n) => match &n.id {
            Some(id) => page.request_detail(id, env.outputs_dir.as_deref(), env.covered.as_deref(), &env.policy).await,
            None => page.list_network(n),
        },
        Action::Evaluate { expression } => {
            if page.holds_typed_secret() {
                return Err("Error: codado typed a password into this page, so no script runs on it until it navigates (a script could read the password).".into());
            }
            page.evaluate(expression, &env.policy, env.outputs_dir.as_deref()).await
        }
        Action::Viewport(v) => page.set_viewport(v).await,
        Action::Tabs | Action::NewTab { .. } | Action::SwitchTab { .. } | Action::CloseTab { .. } | Action::Downloads | Action::Wait { .. } => Ok(String::new()),
    }
}

async fn type_text(page: &mut Page<'_>, text: &str) -> Result<(), String> {
    let mut pending = String::new();
    async fn flush(page: &Page<'_>, pending: &mut String) -> Result<(), String> {
        if !pending.is_empty() {
            page.input("Input.insertText", json!({"text": std::mem::take(pending)})).await?;
        }
        Ok(())
    }
    for c in text.chars() {
        let chord = match c {
            '\n' => Some(keys::parse_chords("enter")?.remove(0)),
            '\t' => Some(keys::parse_chords("tab")?.remove(0)),
            c if c.is_ascii_graphic() || c == ' ' => Some(keys::Chord { modifiers: if c.is_ascii_uppercase() { 8 } else { 0 }, key: keys::char_key(c) }),
            _ => None,
        };
        match chord {
            Some(ch) => {
                flush(page, &mut pending).await?;
                for ev in keys::press_events(&ch) {
                    page.input("Input.dispatchKeyEvent", ev).await?;
                }
            }
            None => pending.push(c),
        }
    }
    flush(page, &mut pending).await
}

async fn wait_for(page: &mut Page<'_>, text: Option<&str>, gone: Option<&str>, url: Option<&str>, timeout: Duration) -> Result<String, String> {
    let start = Instant::now();
    loop {
        let body = if text.is_some() || gone.is_some() {
            page.eval("document.body ? document.body.innerText : ''").await.ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
        } else {
            String::new()
        };
        // Matched as the model would read them (secrets masked): a wait is no way to probe them.
        let body = page.tab.secrets.redact(&body);
        let here = page.tab.secrets.redact(&mask_url(&page.url()));
        let ok = text.is_none_or(|t| body.contains(t)) && gone.is_none_or(|g| !body.contains(g)) && url.is_none_or(|u| here.contains(u));
        if ok {
            return Ok(format!("after {:.1} s", start.elapsed().as_secs_f64()));
        }
        if page.dialog().is_some() {
            return Ok("a dialog opened".into());
        }
        if start.elapsed() >= timeout {
            return Err(format!("Error: still not there after {:.0} s.", timeout.as_secs_f64()));
        }
        if !page.sleep(Duration::from_millis(250)).await {
            return Err("Tool call was aborted.".into());
        }
    }
}

enum HandoffEnd {
    Done,
    Solved,
    Skipped,
}

const HEADLESS: &str = "Error: the browser runs headless (Settings › Browser) and the codado app is not open to show it, so there is no window to hand to the user. Ask the user to open the app or show the browser window, or go another way.";

/// Nowhere to show the page to the user: no window, and no app pane that shows pages.
fn no_window(b: &Browser) -> bool {
    b.headless && !super::view::has_pane()
}

/// Hands the page to the user: the page shows in the app's pane (or its window comes to the
/// front) with a bar in it, and the call waits until they press Done or Skip, the captcha passes
/// (when `captcha`), or ten minutes pass.
///
/// The user may take the page over (the bar's Take over, or popping the window out of the app's
/// pane): codado then lets go of it (`engine::let_go`) until the hand-off ends, and only the
/// user ends it (Done or Skip; a check that clears is not taken as the end). The note that comes
/// back with the end is what taking the page back found.
async fn handoff(page: &mut Page<'_>, env: &Env, message: &str, captcha: bool) -> Result<(HandoffEnd, Option<String>), String> {
    if no_window(page.b) {
        return Err(HEADLESS.into());
    }
    let _flag = super::view::HandoffFlag::raise(env.session.as_ref());
    if env.session.as_ref().is_some_and(super::view::is_docked) || page.b.headless {
        // The pane shows the tab the agent works in: it only needs to be the one drawn.
        super::view::activate_tab(page.b, &page.tab.target_id).await;
    } else {
        let _ = page.call("Page.bringToFront", json!({})).await;
        if let Ok(w) = page.b.call("Browser.getWindowForTarget", json!({"targetId": page.tab.target_id}), None).await {
            let _ = page.b.call("Browser.setWindowBounds", json!({"windowId": w.get("windowId"), "bounds": {"windowState": "normal"}}), None).await;
        }
    }
    let headless = page.b.headless;
    let popped = |env: &Env| !headless && env.session.as_ref().is_some_and(super::view::is_popped);
    let mut was_popped = popped(env);
    let mut taken = false;
    let start = Instant::now();
    let end = loop {
        if let Ok(v) = page.eval(&captcha::handoff_bar_js(message, taken)).await {
            match v.as_str() {
                Some("done") => break Ok(HandoffEnd::Done),
                Some("skip") => break Ok(HandoffEnd::Skipped),
                Some("takeover") => {
                    let _ = page.eval("window.__codadoHandoff = null").await;
                    if !taken {
                        taken = true;
                        take_over(page, env).await;
                        was_popped = popped(env);
                    }
                    continue;
                }
                _ => {}
            }
        }
        // Popping the window out of the pane hands it over too.
        let now_popped = popped(env);
        if now_popped && !was_popped && !taken {
            taken = true;
            engine::let_go(page.b, &page.tab.session).await;
        }
        was_popped = now_popped;
        if captcha && !taken && detect_read(page).await.is_some_and(|d| d.passed || !d.found()) {
            // A page that could not be read (it is between documents) is not a solved check.
            break Ok(HandoffEnd::Solved);
        }
        if start.elapsed() >= HANDOFF_WAIT {
            break Err("Error: the user did not finish within 10 minutes. Ask them in chat before trying again.".to_owned());
        }
        if !page.sleep(Duration::from_millis(700)).await {
            break Err("Tool call was aborted.".to_owned());
        }
    };
    let _ = page.eval(captcha::HANDOFF_CLEANUP_JS).await;
    let _ = page.eval("window.__codadoHandoff = null").await;
    let note = if taken { engine::take_back(page.b, &page.tab.session, &page.tab.target_id).await } else { None };
    match end {
        Ok(end) => Ok((end, note)),
        Err(e) => Err(match note {
            Some(n) => format!("{e} {n}"),
            None => e,
        }),
    }
}

/// The user takes the page over (the bar's Take over): in the app's pane the window comes out on
/// their screen (input from the pane is not their own mouse), and codado lets go of the page.
async fn take_over(page: &mut Page<'_>, env: &Env) {
    if let Some(s) = &env.session
        && super::view::is_docked(s)
        && !page.b.headless
    {
        super::view::set_popped(s, true).await;
    }
    engine::let_go(page.b, &page.tab.session).await;
}

/// How long one free attempt runs. A check either takes the click within a few seconds of its box
/// appearing, or it is not going to pass by itself.
const ATTEMPT_BUDGET: Duration = Duration::from_secs(25);
/// The same for a check that turns up on the way to a page, where the caller did not ask for it.
const AUTO_BUDGET: Duration = Duration::from_secs(10);
/// A click the check has not answered within this long did not take: try again.
const RECLICK: Duration = Duration::from_secs(5);
/// Clicks after which another will not help.
const MAX_CLICKS: u32 = 6;

/// The widget's checkbox as the accessibility tree reports it: its backend node id and whether it
/// is checked. The tree pierces the closed shadow root the widget draws itself in, and the node is
/// *absent* while the check runs its spinner and its proof of work and *appears* exactly when the
/// box can be clicked: that is the click moment, read rather than guessed. `require_name`: the page's
/// own tree has other checkboxes (a sign-in form's "Remember me"), so there only one whose name
/// says it is the check counts; a frame of the check's own holds no other box.
async fn ax_checkbox(page: &Page<'_>, session: &str, require_name: bool) -> Option<(i64, bool)> {
    const CHECK_WORDS: [&str; 7] = ["verify", "human", "robot", "captcha", "turnstile", "recaptcha", "challenge"];
    let _ = page.call_on(session, "Accessibility.enable", json!({})).await;
    let tree = page.call_on(session, "Accessibility.getFullAXTree", json!({})).await.ok()?;
    for n in tree.get("nodes")?.as_array()? {
        if n.get("ignored").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if !n.pointer("/role/value").and_then(Value::as_str).is_some_and(|r| r.eq_ignore_ascii_case("checkbox")) {
            continue;
        }
        if require_name {
            let name = [n.pointer("/name/value").and_then(Value::as_str), n.pointer("/description/value").and_then(Value::as_str)]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            if !CHECK_WORDS.iter().any(|w| name.contains(w)) {
                continue;
            }
        }
        let Some(backend) = n.get("backendDOMNodeId").and_then(Value::as_i64) else { continue };
        let checked = n
            .get("properties")
            .and_then(Value::as_array)
            .and_then(|props| props.iter().find(|p| p.get("name").and_then(Value::as_str) == Some("checked")))
            .and_then(|p| p.pointer("/value/value"))
            .is_some_and(|v| v.as_bool().unwrap_or_else(|| v.as_str() == Some("true")));
        return Some((backend, checked));
    }
    None
}

/// The sessions of this page's own frames: the page itself, then its out-of-process frames (a
/// check's widget, a sign-in provider's), as the hub already tracks them. Only this page's frames:
/// another tab's checkbox is another tab's to click.
fn page_frames(page: &Page<'_>) -> Vec<String> {
    let st = page.b.hub.lock();
    let mut out = vec![page.tab.session.clone()];
    out.extend(st.children.iter().filter(|(_, c)| c.page == page.tab.session).map(|(s, _)| s.clone()));
    out
}

/// The box's place in its own frame: its left edge and vertical middle (where the control is drawn,
/// not its label).
async fn node_box(page: &Page<'_>, session: &str, backend: i64) -> Option<(f64, f64)> {
    let bm = page.call_on(session, "DOM.getBoxModel", json!({"backendNodeId": backend})).await.ok()?;
    let q = bm.pointer("/model/content")?.as_array()?;
    if q.len() < 8 {
        return None;
    }
    let xs: Vec<f64> = [0, 2, 4, 6].iter().filter_map(|i| q.get(*i)?.as_f64()).collect();
    let ys: Vec<f64> = [1, 3, 5, 7].iter().filter_map(|i| q.get(*i)?.as_f64()).collect();
    if xs.len() != 4 || ys.len() != 4 {
        return None;
    }
    Some((xs.iter().cloned().fold(f64::INFINITY, f64::min), ys.iter().sum::<f64>() / 4.0))
}

/// A SPACE keypress into the frame: with the checkbox focused, this activates it wherever it is
/// drawn, which is how a person does it with the keyboard.
async fn press_space(page: &Page<'_>, session: &str) {
    let mut down = json!({"type": "keyDown", "key": " ", "code": "Space", "windowsVirtualKeyCode": 32, "nativeVirtualKeyCode": 32});
    down["text"] = json!(" ");
    down["unmodifiedText"] = json!(" ");
    let _ = page.call_on(session, "Input.dispatchKeyEvent", down).await;
    let _ = page.sleep(Duration::from_millis(40)).await;
    let _ = page.call_on(session, "Input.dispatchKeyEvent", json!({"type": "keyUp", "key": " ", "code": "Space", "windowsVirtualKeyCode": 32, "nativeVirtualKeyCode": 32})).await;
}

/// A mouse click at a point of a frame's own viewport, with a short approach first, through the
/// page's own input (the events are trusted).
async fn click_in_frame(page: &Page<'_>, session: &str, x: f64, y: f64) {
    let ev = |kind: &'static str, x: f64, y: f64, buttons: u32| {
        let mut p = json!({"type": kind, "x": x.round(), "y": y.round(), "clickCount": if buttons > 0 { 1 } else { 0 }});
        if buttons > 0 {
            p["button"] = json!("left");
            p["buttons"] = json!(buttons);
        }
        p
    };
    for i in 0..=3 {
        let f = f64::from(i) / 3.0;
        let _ = page.call_on(session, "Input.dispatchMouseEvent", ev("mouseMoved", x - 24.0 + 24.0 * f, y - 10.0 + 10.0 * f, 0)).await;
        let _ = page.sleep(Duration::from_millis(15)).await;
    }
    let _ = page.call_on(session, "Input.dispatchMouseEvent", ev("mouseMoved", x, y, 0)).await;
    let _ = page.sleep(Duration::from_millis(40)).await;
    let _ = page.call_on(session, "Input.dispatchMouseEvent", ev("mousePressed", x, y, 1)).await;
    let _ = page.sleep(Duration::from_millis(60)).await;
    // On a release the button is no longer down: `buttons` is 0, the click still counts as one.
    let _ = page
        .call_on(session, "Input.dispatchMouseEvent", json!({"type": "mouseReleased", "x": x.round(), "y": y.round(), "button": "left", "buttons": 0, "clickCount": 1}))
        .await;
}

/// The free pass: the widget is driven from its own accessibility tree. The checkbox appearing is
/// the moment to click it (before that the check is still running its spinner and its proof of
/// work, with nothing to click); the checked state, a token in the page's field, or the wall's own
/// page being replaced by the site is the verdict. Nothing heavy happens between the click and the
/// verdict: a busy renderer queues input behind its own work, and a check decides fast.
async fn free_click(page: &mut Page<'_>, kind: Kind, budget: Duration) -> (bool, u32) {
    let started = Instant::now();
    let wall = kind == Kind::CloudflareChallenge;
    let mut clicks = 0;
    let mut last_click: Option<Instant> = None;
    // A page that is replacing itself reads as "no check" for a moment, so a pass is only believed
    // once it is read so several times in a row on a page that finished loading.
    let mut seen_clear = 0u8;
    loop {
        if page.cancel.is_cancelled() || started.elapsed() >= budget {
            return (false, clicks);
        }
        // The verdict is what the page is, read the way detection reads it (shadow roots and frames
        // included): a check's own page is gone, or the widget's field holds its token.
        let clear = match detect_read(page).await {
            Some(d) if wall => !d.found(),
            Some(d) => d.passed || !d.found(),
            None => false,
        } && page_settled(page).await;
        if clear {
            seen_clear += 1;
            if seen_clear >= 3 {
                return (true, clicks);
            }
            let _ = page.sleep(Duration::from_millis(400)).await;
            continue;
        }
        seen_clear = 0;
        // A widget that clears by itself deserves its moment before a click.
        if clicks == 0 && started.elapsed() < Duration::from_millis(1_200) {
            let _ = page.sleep(Duration::from_millis(100)).await;
            continue;
        }
        if clicks >= MAX_CLICKS {
            let _ = page.sleep(Duration::from_millis(700)).await;
            continue;
        }
        if last_click.is_some_and(|t| t.elapsed() < RECLICK) {
            let _ = page.sleep(Duration::from_millis(200)).await;
            continue;
        }
        // The widget's box, read through the accessibility tree of the page and of its frames: the
        // checkbox is absent while the check runs its spinner and proof of work, and appears
        // exactly when the box can be clicked. The check's own frame is read first; in the page's
        // own tree only a box that names itself as the check counts (not "Remember me").
        let frames = page_frames(page);
        let ordered: Vec<(String, bool)> =
            frames.iter().skip(1).map(|s| (s.clone(), false)).chain(frames.first().map(|s| (s.clone(), true))).collect();
        let mut found: Option<(String, i64, bool)> = None;
        for (session, require_name) in ordered {
            if let Some((backend, checked)) = ax_checkbox(page, &session, require_name).await {
                found = Some((session, backend, checked));
                break;
            }
        }
        match found {
            Some((_, _, true)) => {
                // Checked: the check is verifying.
                let _ = page.sleep(Duration::from_millis(400)).await;
            }
            Some((session, backend, false)) => {
                // One activation only: a click on the box where it is drawn, or Space with it
                // focused when its box cannot be read. Doing both clicks a checkbox twice.
                let mut activated = false;
                if let Some((left, cy)) = node_box(page, &session, backend).await {
                    click_in_frame(page, &session, left + 13.0, cy).await;
                    activated = true;
                } else if page.call_on(&session, "DOM.focus", json!({"backendNodeId": backend})).await.is_ok() {
                    press_space(page, &session).await;
                    activated = true;
                }
                if activated {
                    clicks += 1;
                    last_click = Some(Instant::now());
                } else {
                    let _ = page.sleep(Duration::from_millis(400)).await;
                }
            }
            // Nothing to click yet (a check running its proof of work, or an image puzzle).
            None => {
                let _ = page.sleep(Duration::from_millis(400)).await;
            }
        }
    }
}

/// The page is showing a finished document: not blank, not the browser's error page, not still
/// loading. A pass is not believed on a page in between.
async fn page_settled(page: &mut Page<'_>) -> bool {
    matches!(
        page.eval("document.readyState === 'complete' && !!location.href && location.href !== 'about:blank' && !location.href.startsWith('chrome-error:')").await,
        Ok(Value::Bool(true))
    )
}

async fn captcha_action(page: &mut Page<'_>, method: CaptchaMethod, page_action: Option<&str>, env: &Env, out: &mut Outcome) -> Result<String, String> {
    let d = detect(page).await;
    let Some(kind) = d.kind else {
        out.captcha = Some(json!({"kind": null, "state": "none", "method": method_id(method)}));
        return Ok("no captcha found on the page".into());
    };
    if d.passed {
        out.captcha = Some(json!({"kind": kind.id(), "state": "passed", "method": method_id(method)}));
        return Ok(format!("the {} has passed already", kind.label()));
    }
    let record = |out: &mut Outcome, state: &str, extra: Value| {
        let mut v = json!({"kind": kind.id(), "state": state, "method": method_id(method)});
        if let (Value::Object(m), Value::Object(e)) = (&mut v, extra) {
            m.extend(e);
        }
        out.captcha = Some(v);
    };
    let interstitial = (kind == Kind::CloudflareChallenge).then(|| page.url());
    match method {
        CaptchaMethod::Auto => {
            let (passed, clicks) = free_click(page, kind, ATTEMPT_BUDGET).await;
            if passed {
                record(out, "passed", json!({}));
                return Ok(format!(
                    "passed for free ({})",
                    match clicks {
                        0 => "it cleared on its own".to_owned(),
                        1 => "after one click on its checkbox".to_owned(),
                        n => format!("after {n} clicks on its checkbox"),
                    }
                ));
            }
            let d = detect(page).await;
            let challenge = d.challenge.is_some();
            record(out, if challenge { "challenge" } else { "waiting" }, json!({}));
            let next = if kind == Kind::HCaptcha {
                "Next: {\"action\": \"captcha\", \"method\": \"handoff\"} so the user solves it (no service solves hCaptcha)."
            } else {
                "Next: {\"action\": \"captcha\", \"method\": \"solve\"} (a paid service, if the user set one up) or \"handoff\" (the user solves it)."
            };
            Ok(format!("not passed{}. {next}", if challenge { ": it shows a challenge (pictures or a puzzle)" } else if clicks > 0 { " after a click on its checkbox" } else { " yet" }))
        }
        CaptchaMethod::Handoff => {
            if no_window(page.b) {
                record(out, status_of(&d), json!({}));
                return Err(HEADLESS.into());
            }
            let msg = format!("solve the {} on this page, then press Done", kind.label());
            let r = handoff(page, env, &msg, true).await;
            let (end, note) = match r {
                Ok(e) => e,
                Err(e) => {
                    record(out, "waiting", json!({}));
                    out.handoff = (!page.cancel.is_cancelled()).then_some("timeout");
                    return Err(e);
                }
            };
            out.handoff = Some(match end {
                HandoffEnd::Done => "done",
                HandoffEnd::Solved => "solved",
                HandoffEnd::Skipped => "skipped",
            });
            let after = detect_read(page).await;
            let ok = after.as_ref().is_some_and(|a| a.passed || !a.found() || (interstitial.is_some() && a.kind != Some(Kind::CloudflareChallenge)));
            record(out, if ok { "passed" } else { after.as_ref().map_or("waiting", status_of) }, json!({}));
            let note = note.map(|n| format!(" {n}")).unwrap_or_default();
            match end {
                HandoffEnd::Skipped => Err(format!("Error: the user skipped the captcha. Do not ask again; ask the user how to go on.{note}")),
                _ if ok => Ok(format!("the user solved it{note}")),
                _ => Ok(format!("the user pressed Done, but the captcha does not show as passed: take a snapshot to see where things are{note}")),
            }
        }
        CaptchaMethod::Solve => {
            let r = paid_solve(page, kind, &d, page_action, env).await;
            match r {
                Ok((text, cost, service)) => {
                    record(out, "passed", json!({"cost_usd": cost, "service": service.id()}));
                    Ok(text)
                }
                Err(e) => {
                    record(out, "failed", json!({}));
                    Err(e)
                }
            }
        }
    }
}

fn method_id(m: CaptchaMethod) -> &'static str {
    match m {
        CaptchaMethod::Auto => "auto",
        CaptchaMethod::Solve => "solve",
        CaptchaMethod::Handoff => "handoff",
    }
}

async fn paid_solve(page: &mut Page<'_>, kind: Kind, d: &Detected, page_action: Option<&str>, env: &Env) -> Result<(String, f64, Service), String> {
    if kind == Kind::CloudflareChallenge {
        // Whichever service is set up: nothing is sent or paid.
        return Err(format!("Error: {}", solver::unsupported(Service::CapMonster, kind)));
    }
    let service = env.service.ok_or("Error: no captcha solving service is set up (Settings › Browser › Captcha solving). Use method \"handoff\" so the user solves it.")?;
    if env.solver.key(service).is_none() {
        return Err(format!("Error: {} has no API key in Settings › Browser. Use method \"handoff\".", service.label()));
    }
    let Some(price) = solver::max_price(service, kind) else {
        return Err(format!("Error: {}", solver::unsupported(service, kind)));
    };
    let task = solver::Task {
        kind,
        page_url: solver::page_address(&page.url()),
        site_key: d.site_key.clone().unwrap_or_default(),
        user_agent: page.b.user_agent.clone(),
        action: page_action.map(str::to_owned).or_else(|| d.action.clone()),
        enterprise_s: None,
    };
    if task.site_key.is_empty() {
        return Err("Error: the captcha's site key was not found on the page, so it cannot be sent to a service. Use method \"handoff\".".into());
    }
    // The most the solve can cost is set aside first (checked and counted at once, across
    // sessions); what it cost replaces it after.
    if let Some(sp) = &env.spend
        && let Err(spent) = sp.reserve(price, env.cap_usd)
    {
        return Err(format!(
            "Error: today's captcha budget is used up ({} of {}; the user can raise it in Settings › Browser). Use method \"handoff\".",
            usd(spent),
            usd(env.cap_usd)
        ));
    }
    let solved = solver::solve(&env.solver, service, &task, page.cancel).await;
    let solved = match solved {
        Ok(s) => s,
        Err(e) => {
            // A task the service got may be charged for even when it failed or timed out: it
            // stays counted at its list price.
            if let Some(sp) = &env.spend {
                sp.settle(price, if e.created { price } else { 0.0 });
            }
            return Err(format!("Error: {e}. Nothing was handed to the page."));
        }
    };
    if let Some(sp) = &env.spend {
        sp.settle(price, solved.cost_usd);
    }
    if kind == Kind::Turnstile {
        for backend in &d.turnstile_inputs {
            let _ = set_turnstile_value(page, *backend, &solved.token).await;
        }
    }
    let did = page.eval_page_world(&captcha::inject_js(&solved.token, kind, d.callback.as_deref())).await.unwrap_or(Value::Null);
    let callback = did.as_array().is_some_and(|a| a.iter().any(|v| v.as_str() == Some("callback")));
    page.settle().await;
    let cost = if solved.reported { usd(solved.cost_usd) } else { format!("{} (list price)", usd(solved.cost_usd)) };
    let spent = env.spend.as_ref().map_or(solved.cost_usd, Spend::today);
    let text = format!(
        "solved by {} for {cost}; the token is in the page{}. Today's solving spend: {} of {}.",
        service.label(),
        if callback { " and its callback was called" } else { "'s response field (submit the form now)" },
        usd(spent),
        usd(env.cap_usd)
    );
    Ok((text, solved.cost_usd, service))
}

/// The sites a call touches, for the permission prompt and the guard: the page the call starts on
/// (unless it first goes elsewhere), every address it opens, the tabs it switches to and, for
/// `tabs`, every tab (their titles and addresses are listed). `current`: the addresses the tab the
/// call works in may be at; `tabs`: each tab of the session's.
pub fn sites_of(batch: &Batch, current: &[String], tabs: &[(String, Vec<String>)]) -> Vec<String> {
    let mut sites = Vec::new();
    let mut add = |url: &str| {
        if let Place::Site(s) = place_of(url)
            && !sites.contains(&s)
        {
            sites.push(s);
        }
    };
    let leaves_first = matches!(batch.actions.first(), Some(Action::Navigate { .. } | Action::NewTab { .. }));
    let only_tabs = batch.actions.iter().all(|a| matches!(a, Action::Tabs | Action::Downloads | Action::Wait { .. } | Action::SwitchTab { .. } | Action::CloseTab { .. })) && !batch.snapshot && !batch.screenshot;
    if !leaves_first && !only_tabs {
        current.iter().for_each(|u| add(u));
    }
    for a in &batch.actions {
        match a {
            Action::SwitchTab { tab } => tabs.iter().filter(|(n, _)| n == tab).flat_map(|(_, u)| u).for_each(|u| add(u)),
            Action::Tabs => tabs.iter().flat_map(|(_, u)| u).for_each(|u| add(u)),
            other => {
                if let Some(u) = other.opens() {
                    add(u);
                }
            }
        }
    }
    sites
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dollars() {
        assert_eq!(usd(0.0), "$0.00");
        assert_eq!(usd(1.0), "$1.00");
        assert_eq!(usd(0.25), "$0.25");
        assert_eq!(usd(0.003), "$0.003");
        assert_eq!(usd(0.0013), "$0.0013");
        assert_eq!(usd(0.00145), "$0.00145");
        assert_eq!(usd(0.00275), "$0.00275");
        assert_eq!(usd(12.5), "$12.50");
    }

    #[test]
    fn sites_a_call_touches() {
        let b = |v: Value| super::super::args::parse(&v).unwrap();
        let here = vec!["https://www.github.com/login".to_owned()];
        assert_eq!(sites_of(&b(json!({"actions": [{"action": "click", "ref": "e1"}]})), &here, &[]), vec!["github.com"]);
        assert_eq!(sites_of(&b(json!({"actions": [{"action": "navigate", "url": "https://a.example.co.uk/x"}]})), &here, &[]), vec!["example.co.uk"]);
        assert!(sites_of(&b(json!({"actions": [{"action": "wait", "ms": 10}], "snapshot": false})), &here, &[]).is_empty());
        let tabs = vec![("t1".to_owned(), here.clone()), ("t2".to_owned(), vec!["http://localhost:3000/".to_owned()])];
        assert_eq!(sites_of(&b(json!({"actions": [{"action": "switch_tab", "tab": "t2"}, {"action": "text"}]})), &here, &tabs), vec!["github.com", "localhost:3000"]);
        // Listing tabs shows their titles and addresses: every tab's site is asked about.
        assert_eq!(sites_of(&b(json!({"actions": [{"action": "tabs"}], "snapshot": false})), &here, &tabs), vec!["github.com", "localhost:3000"]);
        // A tab whose two records disagree (one ran ahead): both sites.
        let moving = vec!["https://a.test/".to_owned(), "https://b.test/x".to_owned()];
        assert_eq!(sites_of(&b(json!({"actions": [{"action": "text"}]})), &moving, &[]), vec!["a.test", "b.test"]);
    }

    #[test]
    fn where_pages_are_and_what_covers_them() {
        assert_eq!(place_of("about:blank"), Place::Blank);
        assert_eq!(place_of("chrome-error://chromewebdata/"), Place::Blank);
        assert_eq!(place_of(""), Place::Unknown, "a tab that is starting");
        assert_eq!(place_of("data:text/html,x"), Place::Unknown);
        assert_eq!(place_of("blob:https://www.a.test/0f3e"), Place::Site("a.test".into()));
        let covered = vec!["a.test".to_owned()];
        assert_eq!(uncovered(&["https://a.test/x".into(), "about:blank".into()], &covered), None);
        assert_eq!(uncovered(&["https://a.test/x".into(), "https://b.test/".into()], &covered), Some(Place::Site("b.test".into())));
        assert_eq!(uncovered(&["".into()], &covered), Some(Place::Unknown), "not known is not covered");
        assert_eq!(uncovered(&["https://a.test/".into()], &[]), Some(Place::Site("a.test".into())));
    }

    #[test]
    fn download_names_are_inert() {
        assert_eq!(safe_download_name("report.pdf"), "report.pdf");
        assert_eq!(safe_download_name("../../evil\\x:y.txt"), "download.._.._evil_x_y.txt");
        assert_eq!(safe_download_name("CON.txt"), "download-CON.txt");
        assert_eq!(safe_download_name("nul"), "download-nul");
        assert_eq!(safe_download_name("com1 .tar.gz"), "download-com1 .tar.gz");
        assert_eq!(safe_download_name("LPT\u{b9}.log"), "download-LPT\u{b9}.log");
        assert_eq!(safe_download_name("desktop.ini"), "download-desktop.ini");
        assert_eq!(safe_download_name("Desktop.INI."), "download-Desktop.INI");
        assert_eq!(safe_download_name("invoice.lnk"), "invoice.lnk.download");
        assert_eq!(safe_download_name("x.url. . "), "x.url.download", "Windows drops trailing dots and spaces");
        assert_eq!(safe_download_name("share.SCF"), "share.SCF.download");
        assert_eq!(safe_download_name("app.desktop"), "app.desktop.download");
        assert_eq!(safe_download_name(".bashrc"), "download.bashrc");
        assert_eq!(safe_download_name(""), "download");
        assert_eq!(safe_download_name(&"a".repeat(400)).chars().count(), 150);
        assert_eq!(safe_download_name("console.log"), "console.log", "only the whole first part is a device name");
    }
}
