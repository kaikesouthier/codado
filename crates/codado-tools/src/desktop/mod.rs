//! `desktop` tool: lets a model operate apps on the user's desktop. Screenshots (only the target
//! app's windows, scaled, with a stable mapping back to the screen), the accessibility tree with
//! element references, mouse and keyboard input, several actions per call, settle waits instead
//! of sleeps, and a report of what changed. Design: `docs/DESKTOP_CONTROL_PLAN.md`.
//!
//! The tool is opt-in (`[desktop] enabled`) and `Mutating`: refused in read-only mode, asked
//! about per app in the ask modes. Whatever the mode, it never acts on codado itself, credential
//! prompts or password managers (nor, by default, terminals), never types into password fields,
//! stops when the user takes the mouse or presses the stop hotkey, and shows an indicator while it
//! acts.

pub mod args;
mod backend;
mod engine;
mod geom;
mod keys;
mod pixels;
pub mod safety;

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
use codado_core::config::DesktopConfig;
use codado_core::{SessionId, ToolOutput};
use engine::{Policy, SessionState, Stop};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub use backend::Backend;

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

/// Times the stop hotkey was pressed (the indicator's thread counts them).
pub(crate) static HOTKEY_PRESSES: AtomicU64 = AtomicU64::new(0);

/// Set when the user stops a call with the hotkey: every later call is refused until the user
/// writes again ([`resume`]), so neither this session nor another (an agent, its lead) picks the
/// mouse back up on its own.
static PAUSED: AtomicBool = AtomicBool::new(false);

/// The user sent a message: desktop calls may run again after a stop by hotkey.
pub fn resume() {
    PAUSED.store(false, Ordering::SeqCst);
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
}

static STATES: Mutex<States> = Mutex::new(States { sessions: Vec::new(), released: Vec::new() });
/// Sessions whose state is kept.
const MAX_SESSIONS: usize = 32;

fn take_state(id: &SessionId) -> (SessionState, Vec<u64>) {
    let mut s = STATES.lock().unwrap_or_else(|e| e.into_inner());
    let state = match s.sessions.iter().position(|(sid, _)| sid == id) {
        Some(i) => s.sessions.remove(i).1,
        None => SessionState::default(),
    };
    (state, std::mem::take(&mut s.released))
}

fn put_state(id: SessionId, state: SessionState) {
    let mut s = STATES.lock().unwrap_or_else(|e| e.into_inner());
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

fn schema() -> Value {
    let point = json!({"type": "array", "items": {"type": "number"}, "description": "[x, y] in pixels of the latest image of the app"});
    json!({
        "type": "object",
        "properties": {
            "app": {"type": "string", "description": "The app to operate: its executable name without .exe (notepad, chrome, CalculatorApp, WINWORD). Omit to act on the whole screen."},
            "window": {"type": "string", "description": "Part of a window title, when the app has several windows"},
            "actions": {
                "type": "array",
                "description": "Done in order; the call stops at the first failure",
                "items": {
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ACTIONS},
                        "ref": {"type": "string", "description": "An element from the latest `elements` list, e.g. e12 (click, move, scroll, set_value, invoke)"},
                        "at": point,
                        "from": {"description": "drag: start, [x, y] or a ref"},
                        "to": {"description": "drag: end, [x, y] or a ref"},
                        "button": {"type": "string", "enum": ["left", "right", "middle"]},
                        "count": {"type": "integer", "description": "click: 2 = double-click, 3 = triple-click"},
                        "modifiers": {"type": "array", "items": {"type": "string"}, "description": "click: keys held, e.g. [\"ctrl\"]"},
                        "text": {"type": "string", "description": "type: the text (newlines press Enter)"},
                        "keys": {"type": "string", "description": "key: chords separated by spaces, e.g. \"ctrl+s\", \"enter\", \"alt+f4\", \"ctrl+a delete\""},
                        "repeat": {"type": "integer", "description": "key: how many times"},
                        "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                        "amount": {"type": "integer", "description": "scroll: wheel notches (default 3)"},
                        "value": {"type": "string", "description": "set_value: the field's new text"},
                        "query": {"type": "string", "description": "elements: only those whose name, role or value contains this"},
                        "max": {"type": "integer", "description": "elements: how many to list (default 150)"},
                        "region": {"type": "array", "items": {"type": "number"}, "description": "zoom: [x0, y0, x1, y1] corners in image pixels"},
                        "ms": {"type": "integer", "description": "wait: milliseconds (at most 10000)"},
                        "element": {"type": "string", "description": "wait_for: until an element with this name appears"},
                        "gone": {"type": "string", "description": "wait_for: until no element has this name"},
                        "title": {"type": "string", "description": "wait_for: until a window title contains this"},
                        "settle": {"type": "boolean", "description": "wait_for: until the screen stops changing. On an input action, false skips the automatic settle wait"},
                        "timeout_ms": {"type": "integer", "description": "wait_for: give up after this long (default 5000)"}
                    },
                    "required": ["action"]
                }
            },
            "screenshot": {"type": "boolean", "description": "Attach a screenshot of the end state (default true, false for calls that only list)"},
            "coords": {"type": "string", "enum": ["image", "norm1000"], "description": "norm1000: your coordinates are on a 0-1000 scale of the image instead of pixels"},
            "monitor": {"type": "integer", "description": "Whole-screen calls: the monitor (0 = primary)"}
        }
    })
}

const DESCRIPTION: &str = "Operate apps on the user's desktop: look at an app, then click, type, press keys and scroll, \
several actions per call. Name the app with `app`, its executable without .exe (notepad, chrome, CalculatorApp, WINWORD); \
{\"actions\": [{\"action\": \"apps\"}]} lists the apps with open windows. Without `app` a call works on the whole screen. \
Screenshots show only that app's windows (other apps greyed out), scaled; coordinates you give are pixels of the latest image \
of that app. Prefer element refs over pixels: `elements` lists the app's controls (`[e12] button \"Save\" at 452,232`), and \
click, scroll and drag take `ref`, `set_value` fills a field directly and `invoke` presses, toggles or selects without the mouse. \
Every input action waits for the screen to settle, and the result says what changed (new windows, focus, changed regions), so \
ask for screenshots only when you need to see: `screenshot: false` skips the final one, and `zoom` reads small text. Use \
wait_for instead of fixed waits. Password fields are refused: ask the user to type passwords. If the user takes the mouse or \
presses the stop hotkey, control stops: do not take it back.";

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

/// Whether a call (after `normalize`) only lists the apps that have windows: names only, no
/// grant needed outside read-only mode.
pub fn only_lists_apps(input: &Value) -> bool {
    args::parse(input).is_ok_and(|b| b.only_lists_apps())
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
        let mut lines: Vec<String> = b.actions.iter().enumerate().map(|(i, (a, _))| format!("{}. {}", i + 1, a.label())).collect();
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
        let batch = match args::parse(&input) {
            Ok(b) => b,
            Err(e) => return ToolOutput::error(e),
        };
        let config = ctx.policy.desktop.get();
        if !config.enabled {
            return ToolOutput::error("Error: desktop control is turned off (Settings › Desktop control, or [desktop] enabled = true).");
        }
        if let Some(why) = platform::unavailable() {
            return ToolOutput::error(format!("Error: desktop control is not available here: {why}"));
        }
        if PAUSED.load(Ordering::SeqCst) {
            return ToolOutput::error(
                "Error: the user stopped desktop control with the stop hotkey. Do not use the desktop tool again until the user says to go on.",
            );
        }
        let _turn = tokio::select! {
            g = DESKTOP_LOCK.lock() => g,
            _ = ctx.cancel.cancelled() => return ToolOutput::error("Tool call was aborted."),
            _ = tokio::time::sleep(LOCK_WAIT) => return ToolOutput::error("Error: another session has been controlling the desktop for a minute; try again when it is done."),
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let watcher = {
            let (flag, token) = (cancelled.clone(), ctx.cancel.clone());
            tokio::spawn(async move {
                token.cancelled().await;
                flag.store(true, Ordering::SeqCst);
            })
        };
        let policy = Policy { config, vision: ctx.supports_images, hotkey: platform::hotkey_label() };
        let (mut state, released) = take_state(&ctx.session_id);
        let presses = HOTKEY_PRESSES.load(Ordering::SeqCst);
        let flag = cancelled.clone();
        let result = platform::run(move |b: &mut dyn Backend| {
            b.release(&released);
            let stop = || {
                if flag.load(Ordering::SeqCst) {
                    Some(Stop::Cancelled)
                } else if HOTKEY_PRESSES.load(Ordering::SeqCst) != presses {
                    Some(Stop::Hotkey)
                } else {
                    None
                }
            };
            let out = engine::run(b, &batch, &mut state, &policy, &stop);
            (out, state)
        })
        .await;
        watcher.abort();
        let (out, state) = match result {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(format!("Error: desktop control failed: {e}")),
        };
        put_state(ctx.session_id.clone(), state);
        let mut metadata = out.metadata;
        if out.stopped == Some(Stop::Hotkey) {
            // The turn ends like the Stop button (see the daemon's `run_call`), and no call runs
            // until the user writes again.
            PAUSED.store(true, Ordering::SeqCst);
            metadata["stop_turn"] = json!(true);
        }
        let mut output = ToolOutput { content: out.text, is_error: out.is_error, metadata, ..ToolOutput::default() };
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
