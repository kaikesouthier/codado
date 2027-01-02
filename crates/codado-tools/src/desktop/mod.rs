//! `desktop` tool: lets a model operate apps on the user's desktop. Screenshots (only the target
//! app's windows, scaled, with a stable mapping back to the screen), the accessibility tree with
//! element references, mouse and keyboard input, several actions per call, settle waits instead
//! of sleeps, and a report of what changed. Design: `docs/DESKTOP_CONTROL_PLAN.md`.
//!
//! The tool is opt-in (`[desktop] enabled`) and `Mutating`: refused in read-only mode, asked
//! about per app in the ask modes. Whatever the mode, it never acts on codado itself, credential
//! prompts or password managers (nor, by default, terminals), never types into password fields,
//! stops when the user takes the mouse or presses the stop hotkey, and shows an indicator from a
//! turn's first call until the turn ends (`signal.rs`).

pub mod args;
mod backend;
mod engine;
mod geom;
mod keys;
mod pixels;
pub mod safety;
pub mod activity;
mod signal;

#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod fake;

#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as platform;

#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
use x11 as platform;

#[cfg(not(any(windows, target_os = "linux")))]
mod unsupported;
#[cfg(not(any(windows, target_os = "linux")))]
use unsupported as platform;

use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::chat::ToolSpec;
use activity::Outcome as Activity;
use codado_core::config::DesktopConfig;
use codado_core::{SessionId, ToolOutput};
use engine::{Policy, SessionState, Stop};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub use backend::Backend;
pub use signal::{TurnStop, on_stop_turn, shutdown, turn_ended};

/// The conversation the model sees of `session` was cut or replaced (a compaction, removed or
/// restored messages, a retry): the images of its apps the model had may be gone, so the next
/// acting call sends a full image again instead of a part of one, or "nothing changed". The
/// latest frames stay: coordinates the model gives still mean what they meant.
pub fn forget_images(session: &SessionId) {
    let mut s = STATES.lock().unwrap_or_else(|e| e.into_inner());
    match s.sessions.iter_mut().find(|(sid, _)| sid == session) {
        Some((_, state)) => state.seen.clear(),
        None => {
            // Out with a running call (or never used): forgotten when the call puts it back.
            s.forgotten.push(session.clone());
            let extra = s.forgotten.len().saturating_sub(MAX_SESSIONS);
            s.forgotten.drain(..extra);
        }
    }
}

/// The tool's name.
pub const NAME: &str = "desktop";

/// The `[desktop]` settings as tools see them; the daemon updates them when the configuration
/// changes. Cheap to clone.
#[derive(Clone, Debug, Default)]
pub struct DesktopSettings(Arc<RwLock<DesktopConfig>>);

impl DesktopSettings {
    pub fn new(config: DesktopConfig) -> Self {
        Self(Arc::new(RwLock::new(config)))
    }

    pub fn get(&self) -> DesktopConfig {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, config: DesktopConfig) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = config;
    }
}

/// Set when the user stops desktop control with the hotkey (during a call, or while the model
/// thinks between calls): every later call is refused until the user writes again ([`resume`]),
/// so neither this session nor another (an agent, its lead) picks the mouse back up on its own.
static PAUSED: AtomicBool = AtomicBool::new(false);

/// The user sent a message: desktop calls may run again after a stop by hotkey.
pub fn resume() {
    PAUSED.store(false, Ordering::SeqCst);
}

fn pause() {
    PAUSED.store(true, Ordering::SeqCst);
}

fn paused() -> bool {
    PAUSED.load(Ordering::SeqCst)
}

/// Hooks for the daemon's tests: the indicator's state and the stop hotkey, without a screen
/// (nothing is drawn, no input happens).
#[doc(hidden)]
pub mod testing {
    use codado_core::SessionId;

    /// The indicator as a desktop call of `session`'s turn leaves it: dimmed, that session's.
    pub fn indicator_left_by(session: &SessionId) {
        super::signal::left_dimmed_by(session);
    }

    /// Whether the indicator is up.
    pub fn indicator_shown() -> bool {
        super::signal::shown()
    }

    /// The user presses the stop hotkey.
    pub fn press_stop_hotkey() {
        super::signal::hotkey_pressed();
    }

    /// Whether desktop control is paused (after the hotkey, until the user writes).
    pub fn paused() -> bool {
        super::paused()
    }

    /// `session` has a picture of an app, as a call that attached a full image of it leaves.
    pub fn picture_seen(session: &SessionId) {
        let (mut st, released) = super::take_state(session);
        st.seen.insert("app:test".into(), picture());
        super::put_state(session.clone(), st);
        super::STATES.lock().unwrap_or_else(|e| e.into_inner()).released.extend(released);
    }

    /// Whether `session` still has a picture of an app (see [`super::forget_images`]).
    pub fn has_picture(session: &SessionId) -> bool {
        let s = super::STATES.lock().unwrap_or_else(|e| e.into_inner());
        s.sessions.iter().any(|(id, st)| id == session && !st.seen.is_empty())
    }

    /// A model's picture of a small app window.
    pub(crate) fn picture() -> super::engine::Seen {
        let area = super::geom::Rect::new(0, 0, 8, 8);
        let thumb = super::pixels::Pixels::solid(area, [9, 9, 9]).thumb();
        super::engine::Seen { frame: super::geom::Frame::for_area(area), thumb, stack: Vec::new(), at: crate::ImageTally::default() }
    }
}

/// What the model is told while desktop control is paused.
const PAUSED_TEXT: &str = "Error: the user stopped desktop control with the stop hotkey. Do not use the desktop tool again until the user says to go on.";

/// The stop hotkey's press reached a call only as it ended: the turn ends all the same.
const LATE_PRESS: &str = "The user pressed the stop hotkey as the call ended, so the turn is ending. Do not continue controlling the desktop; wait for the user.";

/// The refusal of a call without `app` while whole-screen control is off, naming the apps with
/// open windows (the daemon refuses such calls before asking about them).
pub fn whole_screen_refusal(config: &DesktopConfig) -> String {
    let apps = platform::list_windows().map(|w| engine::usable_apps(&w, config));
    engine::whole_screen_off(apps.as_deref())
}

/// Whether a call (after `normalize`) works on the whole screen: no `app`, and more than listing
/// the apps.
pub fn wants_whole_screen(input: &Value) -> bool {
    !args::asks_guide(input) && args::parse(input).is_ok_and(|b| b.app.is_none() && !b.only_lists_apps())
}

/// The app a call names, as recorded.
fn app_of(input: &Value) -> Option<String> {
    match args::parse(input) {
        Ok(b) => b.app,
        Err(_) => input.get("app").and_then(Value::as_str).map(safety::app_key).filter(|a| !a.is_empty()),
    }
}

/// Records a `desktop` call that never ran (Settings › Desktop control › Recent activity): refused
/// by a permission rule or the user, stopped while it waited for an answer, or arguments that
/// did not normalize.
pub fn record_unrun(session_id: &SessionId, input: &Value, outcome: Activity) {
    activity::Pending::start(session_id, app_of(input)).finish(0, outcome);
}

/// What a call whose arguments [`DesktopTool::normalize`] refused counts as: a block (codado
/// itself, a credential prompt...) or an error.
pub fn normalize_outcome(message: &str) -> Activity {
    if message.contains("codado does not operate") { Activity::Refused } else { Activity::Error }
}

/// How a call that ran ended. `hotkey`: the stop hotkey ended the turn (also when its press came
/// as the call ended).
fn classify(out: &engine::Outcome, hotkey: bool) -> Activity {
    match out.stopped {
        Some(Stop::Hotkey | Stop::Cancelled) => Activity::Stopped,
        _ if hotkey => Activity::Stopped,
        Some(Stop::Takeover) => Activity::TakenOver,
        None if out.refused => Activity::Refused,
        None if out.is_error => Activity::Error,
        None => Activity::Done,
    }
}

/// One call at a time on the whole machine: two sessions fighting over one mouse helps no one.
static DESKTOP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// How long a call waits for another session's call to finish.
const LOCK_WAIT: Duration = Duration::from_secs(60);

/// What each session remembers between calls (latest frames, element references), most recent
/// last, and element handles of forgotten sessions waiting to be released on the worker.
struct States {
    sessions: Vec<(SessionId, SessionState)>,
    released: Vec<u64>,
    /// Sessions whose images were forgotten ([`forget_images`]) while their state was out with a
    /// call (or that had none): the state the call puts back forgets them too.
    forgotten: Vec<SessionId>,
}

static STATES: Mutex<States> = Mutex::new(States { sessions: Vec::new(), released: Vec::new(), forgotten: Vec::new() });
/// Sessions whose state is kept.
const MAX_SESSIONS: usize = 32;

fn take_state(id: &SessionId) -> (SessionState, Vec<u64>) {
    let mut s = STATES.lock().unwrap_or_else(|e| e.into_inner());
    // Whatever was forgotten before this call is already out of the state taken now.
    s.forgotten.retain(|f| f != id);
    let state = match s.sessions.iter().position(|(sid, _)| sid == id) {
        Some(i) => s.sessions.remove(i).1,
        None => SessionState::default(),
    };
    (state, std::mem::take(&mut s.released))
}

fn put_state(id: SessionId, mut state: SessionState) {
    let mut s = STATES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = s.forgotten.iter().position(|f| *f == id) {
        s.forgotten.remove(i);
        state.seen.clear();
    }
    s.sessions.push((id, state));
    while s.sessions.len() > MAX_SESSIONS {
        let (_, old) = s.sessions.remove(0);
        let handles = old.handles();
        s.released.extend(handles);
    }
}

pub struct DesktopTool;

const ACTIONS: &[&str] =
    &["screenshot", "zoom", "elements", "windows", "apps", "activate", "click", "move", "drag", "scroll", "type", "key", "set_value", "invoke", "wait", "wait_for"];

/// What each action takes, in the order of [`ACTIONS`] (the details are in `guide.md`, which
/// `guide: true` returns).
const TAKES: &str = "screenshot; zoom region [x0, y0, x1, y1]; elements query, max; windows; apps; activate; click ref or at, button, \
count, modifiers; move ref or at; drag from, to (each [x, y] or a ref); scroll ref or at, direction, amount; type text (a newline presses Enter); key keys \
(\"ctrl+s\", \"ctrl+a delete\"), repeat; set_value ref, value; invoke ref (press, toggle or select); wait ms; wait_for element, gone, \
title or settle, timeout_ms";

fn schema() -> Value {
    let (s, i) = (json!({"type": "string"}), json!({"type": "integer"}));
    let numbers = json!({"type": "array", "items": {"type": "number"}});
    json!({
        "type": "object",
        "properties": {
            "app": {"type": "string", "description": "Executable without .exe: notepad, chrome, CalculatorApp, WINWORD"},
            "window": {"type": "string", "description": "Part of a window title, when the app has several"},
            "actions": {
                "type": "array",
                "description": "Done in order, until one fails",
                "items": {
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ACTIONS, "description": TAKES},
                        "ref": {"type": "string", "description": "From the latest elements list, e.g. e12"},
                        "at": {"type": "array", "items": {"type": "number"}, "description": "[x, y] in pixels of the app's latest full image"},
                        "from": {}, "to": {},
                        "button": {"type": "string", "enum": ["left", "right", "middle"]},
                        "count": i, "modifiers": {"type": "array", "items": {"type": "string"}},
                        "text": s, "keys": s, "repeat": i,
                        "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                        "amount": i, "value": s, "query": s, "max": i, "region": numbers, "ms": i,
                        "element": s, "gone": s, "title": s, "settle": {"type": "boolean"}, "timeout_ms": i
                    },
                    "required": ["action"]
                }
            },
            "screenshot": {"type": "boolean", "description": "End with a picture (default true)"},
            "coords": {"type": "string", "enum": ["image", "norm1000"]},
            "monitor": {"type": "integer"},
            "guide": {"type": "boolean", "description": "Only return what every action and argument does"}
        }
    })
}

const DESCRIPTION: &str = "Operate apps on the user's screen, several actions per call; only for what the user asked. Name the `app`; \
{\"actions\": [{\"action\": \"apps\"}]} lists the open ones. Leave `app` out (the whole screen) only when no single app will do. \
`elements` lists an app's controls with refs (`[e12] button \"Save\"`): prefer refs to coordinates, and set_value and invoke to typing \
and clicking. Input waits until the screen settles and the result says what changed, so pass `screenshot: false` unless you need to \
see. Never type passwords: ask the user to. If the user takes the mouse or stops you, do not take it back. Unsure about an action? \
`guide: true` explains them all.";

const GUIDE: &str = include_str!("guide.md");

/// The pattern "allow always" remembers for a call (`app:<name>`, `screen`, `list-apps`).
pub fn grant_pattern(batch: &args::Batch) -> String {
    if batch.only_lists_apps() {
        return "list-apps".to_owned();
    }
    match &batch.app {
        Some(app) => format!("app:{app}"),
        None => "screen".to_owned(),
    }
}

/// Whether a call (after `normalize`) only lists the apps that have windows (or asks for the
/// tool's guide): names only, no
/// grant needed outside read-only mode.
pub fn only_lists_apps(input: &Value) -> bool {
    args::asks_guide(input) || args::parse(input).is_ok_and(|b| b.only_lists_apps())
}

#[async_trait]
impl Tool for DesktopTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: NAME.to_owned(), description: DESCRIPTION.to_owned(), parameters: schema() }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Mutating
    }

    fn title(&self, input: &Value) -> Option<String> {
        if args::asks_guide(input) {
            return Some("guide".to_owned());
        }
        let b = args::parse(input).ok()?;
        let target = b.app.clone().unwrap_or_else(|| "screen".to_owned());
        let labels: Vec<String> = b.actions.iter().map(|(a, _)| a.label()).collect();
        let what = match labels.len() {
            0 => "screenshot".to_owned(),
            1..=3 => labels.join(", "),
            n => format!("{}, … ({n} actions)", labels[..2].join(", ")),
        };
        Some(format!("{target}: {}", args::short(&what, 120)))
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        if args::asks_guide(input) {
            return PermissionInfo { title: "Read how the desktop tool works".to_owned(), detail: String::new(), pattern: None };
        }
        let Ok(b) = args::parse(input) else {
            return PermissionInfo { title: "Control the desktop".to_owned(), detail: input.to_string(), pattern: None };
        };
        let pattern = Some(grant_pattern(&b));
        if b.only_lists_apps() {
            return PermissionInfo {
                title: "List the apps that have windows open".to_owned(),
                detail: "App names only: no window titles or contents.".to_owned(),
                pattern,
            };
        }
        let title = match (&b.app, b.acts()) {
            (Some(app), true) => format!("Control {app}"),
            (Some(app), false) => format!("See {app}"),
            (None, true) => "See and control your whole screen".to_owned(),
            (None, false) => "See your whole screen".to_owned(),
        };
        let mut lines: Vec<String> = b.actions.iter().enumerate().map(|(i, (a, _))| format!("{}. {}", i + 1, a.prompt_label())).collect();
        if b.screenshot {
            lines.push(match &b.app {
                Some(app) => format!("Screenshot of {app}'s windows (other apps greyed out)"),
                None => "Screenshot of the whole screen".to_owned(),
            });
        }
        let scope = match &b.app {
            Some(app) => format!("\"Allow always\" lets this session see and operate {app} without asking again."),
            None => "\"Allow always\" lets this session see and operate any app on the screen (except codado itself, credential prompts, password managers and terminals).".to_owned(),
        };
        lines.push(scope);
        PermissionInfo { title, detail: lines.join("\n"), pattern }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        if args::asks_guide(&input) {
            return Ok(json!({"guide": true}));
        }
        let mut b = args::parse(&input)?;
        if let Some(app) = &b.app {
            if let Some(why) = safety::always_blocked(app, None) {
                return Err(format!("Error: codado does not operate `{app}`: {why}."));
            }
            // A name that is not a running executable but is the title of exactly one app's
            // window ("calculator") means that app: the prompt then names the real executable.
            if let Some(real) = platform::resolve_app_name(app) {
                b.app = Some(real);
            }
        }
        Ok(b.to_json())
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<std::path::PathBuf>> {
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        if args::asks_guide(&input) {
            return ToolOutput::ok(GUIDE);
        }
        let batch = match args::parse(&input) {
            Ok(b) => b,
            Err(e) => {
                record_unrun(&ctx.session_id, &input, Activity::Error);
                return ToolOutput::error(e);
            }
        };
        // Recorded once the call ends, whatever the outcome (as stopped if the turn drops it).
        let record = activity::Pending::start(&ctx.session_id, batch.app.clone());
        let config = ctx.policy.desktop.get();
        if !config.enabled {
            record.finish(0, Activity::Refused);
            return ToolOutput::error("Error: desktop control is turned off in Settings › Desktop control ([desktop] enabled = true).");
        }
        if let Some(why) = platform::unavailable() {
            record.finish(0, Activity::Error);
            return ToolOutput::error(format!("Error: desktop control is not available here: {why}"));
        }
        if paused() {
            record.finish(0, Activity::Refused);
            return ToolOutput::error(PAUSED_TEXT);
        }
        let _turn = tokio::select! {
            g = DESKTOP_LOCK.lock() => g,
            _ = ctx.cancel.cancelled() => {
                record.finish(0, Activity::Stopped);
                return ToolOutput::error("Tool call was aborted.");
            }
            _ = tokio::time::sleep(LOCK_WAIT) => {
                record.finish(0, Activity::Error);
                return ToolOutput::error("Error: another session has been controlling the desktop for a minute; try again when it is done.");
            }
        };
        let policy = Policy { config, vision: ctx.supports_images, hotkey: platform::hotkey_label(), images: ctx.images };
        let (mut state, released) = take_state(&ctx.session_id);
        // Looked at on the worker: a call queued behind another one sees its turn's end at once.
        let cancelled = ctx.cancel.clone();
        let session = ctx.session_id.clone();
        let result = platform::run(move |b: &mut dyn Backend| {
            // From here to its end the call owns the indicator (`signal.rs`); a press of the
            // stop hotkey from now on stops it.
            let call = signal::Call::start(&session);
            // Handles of forgotten sessions go whatever happens to this call.
            b.release(&released);
            if paused() {
                // The hotkey was pressed while this call waited for its turn.
                drop(call);
                return (None, state);
            }
            let stop = || {
                if cancelled.is_cancelled() {
                    Some(Stop::Cancelled)
                } else if call.pressed() {
                    Some(Stop::Hotkey)
                } else {
                    None
                }
            };
            let out = engine::run(b, &batch, &mut state, &policy, &stop);
            let pressed = call.finish();
            (Some((out, pressed)), state)
        })
        .await;
        let (ran, state) = match result {
            Ok(r) => r,
            Err(e) => {
                record.finish(0, Activity::Error);
                return ToolOutput::error(format!("Error: desktop control failed: {e}"));
            }
        };
        put_state(ctx.session_id.clone(), state);
        let Some((out, pressed)) = ran else {
            record.finish(0, Activity::Refused);
            return ToolOutput::error(PAUSED_TEXT);
        };
        let hotkey = pressed || out.stopped == Some(Stop::Hotkey);
        record.finish(out.actions_run, classify(&out, hotkey));
        let mut metadata = out.metadata;
        let mut text = out.text;
        if hotkey {
            // The turn ends like the Stop button (see the daemon's `run_call`), and no call runs
            // until the user writes again (the pause is already on).
            metadata["stop_turn"] = json!(true);
            if out.stopped != Some(Stop::Hotkey) {
                text.push('\n');
                text.push_str(LATE_PRESS);
            }
        }
        let mut output = ToolOutput { content: text, is_error: out.is_error, metadata, ..ToolOutput::default() };
        for shot in out.shots {
            match ctx.blobs.create_attachment(Some(&ctx.session_id), &shot.name, "image/png", &shot.png, None).await {
                Ok(meta) => output.attachments.push(meta),
                Err(e) => {
                    output.content.push_str(&format!("\n(The screenshot could not be stored: {e})"));
                    output.is_error = true;
                }
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::test_ctx;

    /// See the same test of `browser`.
    #[test]
    fn every_action_and_argument_is_named_and_in_the_guide() {
        let first: Vec<&str> = TAKES.split("; ").map(|p| p.split_whitespace().next().unwrap()).collect();
        assert_eq!(first, ACTIONS, "one part per action, in order");
        let words: Vec<&str> = TAKES.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').collect();
        for name in schema()["properties"]["actions"]["items"]["properties"].as_object().unwrap().keys().filter(|n| *n != "action") {
            assert!(words.contains(&name.as_str()), "`{name}` is not in the line of actions");
            assert!(GUIDE.contains(&format!("`{name}`")) || GUIDE.contains(&format!("`{name}:")), "`{name}` is not in the guide");
        }
        for action in ACTIONS {
            assert!(GUIDE.contains(&format!("`{action}`")), "`{action}` is not in the guide");
        }
    }

    #[tokio::test]
    async fn the_guide_looks_at_nothing_and_needs_no_permission() {
        let call = DesktopTool.normalize(json!({"guide": true, "actions": [{"action": "click", "at": [1, 1]}]})).unwrap();
        assert_eq!(call, json!({"guide": true}));
        assert!(only_lists_apps(&call) && !wants_whole_screen(&call));
        let out = DesktopTool.run(call, crate::testing::test_ctx(std::path::Path::new("."))).await;
        assert!(!out.is_error && out.content.contains("Nothing was done") && out.content.contains("`set_value`"), "{}", out.content);
    }

    #[test]
    fn spec_and_permission_prompts() {
        let spec = DesktopTool.spec();
        assert_eq!(spec.name, "desktop");
        assert!(spec.description.len() < 2200, "keep the description tight: {}", spec.description.len());
        let ctx = test_ctx(std::path::Path::new("."));
        let n = |v: Value| DesktopTool.normalize(v).unwrap();
        let p = DesktopTool.permission(&n(json!({"app": "Notepad.exe", "actions": [{"action": "left_click", "coordinate": [1, 2]}]})), &ctx);
        assert_eq!(p.title, "Control notepad");
        assert_eq!(p.pattern.as_deref(), Some("app:notepad"));
        assert!(p.detail.contains("1. click (1, 2)") && p.detail.contains("Screenshot of notepad"), "{}", p.detail);
        let p = DesktopTool.permission(&n(json!({"actions": [{"action": "screenshot"}]})), &ctx);
        assert_eq!((p.title.as_str(), p.pattern.as_deref()), ("See your whole screen", Some("screen")));
        let p = DesktopTool.permission(&n(json!({"actions": [{"action": "apps"}]})), &ctx);
        assert_eq!(p.pattern.as_deref(), Some("list-apps"));
        assert!(only_lists_apps(&n(json!({"actions": [{"action": "apps"}]}))));
        assert!(!only_lists_apps(&n(json!({"actions": [{"action": "apps"}], "screenshot": true}))));
        assert_eq!(DesktopTool.title(&n(json!({"app": "x", "actions": [{"action": "key", "keys": "ctrl+s"}]}))).as_deref(), Some("x: key ctrl+s"));
        assert_eq!(DesktopTool.target_paths(&json!({}), &ctx), Some(vec![]));
        assert_eq!(DesktopTool.kind(), ToolKind::Mutating);
    }

    #[test]
    fn the_prompt_shows_typed_text_whole_with_every_enter() {
        let ctx = test_ctx(std::path::Path::new("."));
        let n = |v: Value| DesktopTool.normalize(v).unwrap();
        let hidden = format!("hello{}\r\nrm -rf ~\n\tdone\u{202e}", " ".repeat(80));
        let p = DesktopTool.permission(&n(json!({"app": "notepad", "actions": [{"action": "type", "text": hidden}]})), &ctx);
        assert!(p.detail.contains(&format!("1. type \"hello{}⏎rm -rf ~⏎⇥done\u{fffd}\"", " ".repeat(80))), "{}", p.detail);
        let long = "x".repeat(args::PROMPT_TEXT + 50);
        let p = DesktopTool.permission(&n(json!({"app": "notepad", "actions": [{"action": "type", "text": long}]})), &ctx);
        let shown = format!("1. type \"{}…\" ({} characters)", "x".repeat(args::PROMPT_TEXT), args::PROMPT_TEXT + 50);
        assert!(p.detail.contains(&shown), "{}", p.detail);
        // The title stays short.
        let title = DesktopTool.title(&n(json!({"app": "notepad", "actions": [{"action": "type", "text": hidden}]}))).unwrap();
        assert!(title.chars().count() < 100, "{title}");
    }

    #[test]
    fn normalize_refuses_codado_and_keeps_a_canonical_form() {
        let e = DesktopTool.normalize(json!({"app": "codado-desktop.exe", "actions": [{"action": "click", "at": [1, 1]}]})).unwrap_err();
        assert!(e.contains("codado itself"), "{e}");
        assert!(DesktopTool.normalize(json!({"app": "x", "actions": [{"action": "nope"}]})).is_err());
        let once = DesktopTool.normalize(json!({"app": "zz-not-running", "action": "type", "text": "a"})).unwrap();
        assert_eq!(DesktopTool.normalize(once.clone()).unwrap(), once);
        assert_eq!(once["actions"][0]["action"], "type");
    }

    #[tokio::test]
    async fn turned_off_unless_enabled() {
        let ctx = test_ctx(std::path::Path::new("."));
        let out = DesktopTool.run(json!({"actions": [{"action": "apps"}]}), ctx).await;
        assert!(out.is_error && out.content.contains("turned off"), "{}", out.content);
    }

    #[tokio::test]
    async fn every_call_is_recorded_whatever_its_outcome() {
        // Refused (desktop control is off), with the app it named.
        let ctx = test_ctx(std::path::Path::new("."));
        let id = ctx.session_id.clone();
        DesktopTool.run(json!({"app": "notepad", "actions": [{"action": "click", "at": [1, 1]}]}), ctx).await;
        let e = activity::latest_of(&id).unwrap();
        assert_eq!((e.app.as_deref(), e.actions, e.outcome.as_str()), (Some("notepad"), 0, "refused"));
        assert!(e.at > 0);
        // Arguments that do not parse: an error.
        let ctx = test_ctx(std::path::Path::new("."));
        let id = ctx.session_id.clone();
        DesktopTool.run(json!({"app": "notepad", "actions": [{"action": "nope"}]}), ctx).await;
        assert_eq!(activity::latest_of(&id).unwrap().outcome, "error");
        // Calls the daemon never ran: refused by a rule or the user, stopped while it asked.
        let id = SessionId::new();
        record_unrun(&id, &json!({"actions": [{"action": "click", "at": [1, 1]}]}), Activity::Stopped);
        let e = activity::latest_of(&id).unwrap();
        assert_eq!((e.app, e.outcome.as_str()), (None, "stopped"));
        record_unrun(&id, &json!({"app": "Notepad.exe", "action": "nope"}), Activity::Refused);
        assert_eq!(activity::latest_of(&id).unwrap().app.as_deref(), Some("notepad"));
        assert_eq!(normalize_outcome("Error: codado does not operate `codado-desktop`: it is codado itself."), Activity::Refused);
        assert_eq!(normalize_outcome("unknown action `nope`"), Activity::Error);
        // How a call that ran ended.
        let out = |stopped: Option<Stop>, is_error: bool, refused: bool| engine::Outcome {
            text: String::new(),
            shots: Vec::new(),
            is_error,
            stopped,
            metadata: Value::Null,
            refused,
            actions_run: 2,
        };
        assert_eq!(classify(&out(None, false, false), false), Activity::Done);
        assert_eq!(classify(&out(None, true, false), false), Activity::Error);
        assert_eq!(classify(&out(None, true, true), false), Activity::Refused);
        assert_eq!(classify(&out(Some(Stop::Takeover), true, false), false), Activity::TakenOver);
        assert_eq!(classify(&out(Some(Stop::Hotkey), true, false), true), Activity::Stopped);
        assert_eq!(classify(&out(Some(Stop::Cancelled), true, false), false), Activity::Stopped);
        assert_eq!(classify(&out(None, false, false), true), Activity::Stopped, "a press as the call ended");
    }

    #[test]
    fn whole_screen_calls_are_told_apart() {
        let n = |v: Value| DesktopTool.normalize(v).unwrap();
        assert!(wants_whole_screen(&n(json!({"actions": [{"action": "click", "at": [1, 1]}]}))));
        assert!(wants_whole_screen(&n(json!({}))));
        assert!(!wants_whole_screen(&n(json!({"actions": [{"action": "apps"}]}))));
        assert!(!wants_whole_screen(&n(json!({"app": "zz-not-running"}))));
        let text = whole_screen_refusal(&DesktopConfig::default());
        assert!(text.contains("whole-screen control is off in Settings › Desktop control") && text.contains("`app`"), "{text}");
    }

    #[test]
    fn forgotten_images_stay_forgotten_whenever_the_state_is_out() {
        let id = SessionId::new();
        // Kept between calls: forgotten at once. The frames stay (coordinates keep their meaning).
        let (mut st, _) = take_state(&id);
        st.seen.insert("app:x".into(), testing::picture());
        st.frames.insert("app:x".into(), testing::picture().frame);
        put_state(id.clone(), st);
        forget_images(&id);
        let (mut st, _) = take_state(&id);
        assert!(st.seen.is_empty() && st.frames.contains_key("app:x"));
        // Out with a running call (it took a full image before the cut): the state it puts back
        // forgets it.
        st.seen.insert("app:x".into(), testing::picture());
        forget_images(&id);
        put_state(id.clone(), st);
        let (mut st, _) = take_state(&id);
        assert!(st.seen.is_empty());
        // A picture from a call that started after the cut stays.
        st.seen.insert("app:x".into(), testing::picture());
        put_state(id.clone(), st);
        let (st, _) = take_state(&id);
        assert_eq!(st.seen.len(), 1);
        put_state(id, st);
        // A new session (a fork is one) starts with no picture.
        assert!(take_state(&SessionId::new()).0.seen.is_empty());
        // Sessions that never used the desktop are not remembered without bound.
        for _ in 0..MAX_SESSIONS * 2 {
            forget_images(&SessionId::new());
        }
        assert!(STATES.lock().unwrap().forgotten.len() <= MAX_SESSIONS);
    }

    #[test]
    fn states_are_kept_per_session_and_bounded() {
        let ids: Vec<SessionId> = (0..MAX_SESSIONS + 2).map(|_| SessionId::new()).collect();
        for id in &ids {
            let (mut st, _) = take_state(id);
            st.refs.insert(1, (77, "app:x".into()));
            put_state(id.clone(), st);
        }
        let (st, released) = take_state(&ids[MAX_SESSIONS + 1]);
        assert!(st.refs.contains_key(&1));
        assert!(released.contains(&77), "forgotten sessions' handles are released");
        put_state(ids[MAX_SESSIONS + 1].clone(), st);
    }
}
