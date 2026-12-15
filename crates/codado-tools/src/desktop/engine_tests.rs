//! The engine on the fake desktop: every safety rule and the coordinate mapping, with no real
//! input.

use super::args::parse;
use super::backend::{ElementInfo, Overlay};
use super::engine::{CROP_IMAGE_BYTES, CROP_IMAGES, Outcome, Policy, SessionState, Stop, run};
use super::fake::{FakeDesktop, FakeElement, Later};
use super::geom::{Point, Rect};
use crate::ImageTally;
use codado_core::config::{DesktopConfig, DesktopSignal};
use serde_json::{Value, json};
use std::cell::Cell;

const NOTEPAD: u64 = 10;
const OTHER: u64 = 20;
const TERM: u64 = 30;

fn policy() -> Policy {
    Policy {
        config: DesktopConfig { enabled: true, ..DesktopConfig::default() },
        vision: true,
        hotkey: Some("Ctrl+Alt+Esc".into()),
        images: ImageTally::default(),
    }
}

/// A 1920x1080 desktop: Notepad (with an edit box, a Save button that opens "Save As", and a
/// password box) behind a small window of another app that covers part of it.
fn desktop() -> FakeDesktop {
    let mut d = FakeDesktop::new(Rect::new(0, 0, 1920, 1080));
    d.open(FakeDesktop::window(TERM, 3, "windowsterminal", "pwsh", Rect::new(1400, 600, 400, 300), [0, 0, 200]));
    d.open(FakeDesktop::window(NOTEPAD, 1, "notepad", "Untitled - Notepad", Rect::new(100, 100, 800, 600), [250, 250, 250]));
    d.open(FakeDesktop::window(OTHER, 2, "spotify", "Spotify", Rect::new(700, 500, 400, 300), [0, 200, 0]));
    // Notepad's own window is the foreground, below the other app's window in z-order.
    d.foreground = Some(NOTEPAD);
    d.element(NOTEPAD, 1, "edit", "Text editor", Rect::new(110, 150, 500, 300));
    let save_as = FakeDesktop::window(40, 1, "notepad", "Save As", Rect::new(200, 200, 400, 250), [220, 220, 255]);
    d.element(NOTEPAD, 2, "button", "Save", Rect::new(120, 110, 60, 24)).opens = Some(save_as);
    let pw = d.element(NOTEPAD, 3, "edit", "Password", Rect::new(110, 470, 200, 24));
    pw.info.password = true;
    d.element(NOTEPAD, 4, "text", "Status: ready", Rect::new(110, 660, 200, 20));
    d
}

fn call(d: &mut FakeDesktop, st: &mut SessionState, input: Value) -> Outcome {
    call_with(d, st, input, &policy(), &|| None)
}

fn call_with(d: &mut FakeDesktop, st: &mut SessionState, input: Value, policy: &Policy, stop: &dyn Fn() -> Option<Stop>) -> Outcome {
    let batch = parse(&input).unwrap_or_else(|e| panic!("{e}"));
    run(d, &batch, st, policy, stop)
}

fn sent(d: &FakeDesktop) -> Vec<&String> {
    d.events.iter().filter(|e| !e.starts_with("activate")).collect()
}

#[test]
fn elements_then_click_by_ref_and_type() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "elements"}]}));
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("[e1] edit \"Text editor\""), "{}", out.text);
    assert!(out.text.contains("[e2] button \"Save\""), "{}", out.text);
    assert!(out.text.contains("password"), "{}", out.text);
    assert!(out.text.contains("[e4] text \"Status: ready\""), "{}", out.text);
    assert!(out.shots.is_empty(), "listing elements takes no screenshot by default");
    assert!(d.events.is_empty(), "looking sends no input");

    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "ref": "e1"}, {"action": "type", "text": "hello"}]}));
    assert!(!out.is_error, "{}", out.text);
    let ev = sent(&d);
    assert_eq!(ev[0], "move 360,300", "the centre of the edit box");
    assert_eq!(ev[1..3], ["left down", "left up"]);
    assert_eq!(ev[3], "text hello");
    assert!(out.text.contains("focus: edit \"Text editor\" = \"hello\""), "{}", out.text);
    assert_eq!(out.shots.len(), 1);
    assert!(out.text.contains("other apps greyed out"), "{}", out.text);
    // The indicator was shown bright, then dimmed for the rest of the turn.
    assert!(d.overlays.iter().any(|o| o.as_ref().is_some_and(|o| o.acting)), "{:?}", d.overlays);
    assert!(d.overlays.last().is_some_and(|o| o.as_ref().is_some_and(|o| !o.acting)));
}

#[test]
fn screenshots_show_only_the_app_and_set_the_coordinates() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let out = call(&mut d, &mut st, json!({"app": "notepad"}));
    assert_eq!(out.shots.len(), 1, "{}", out.text);
    let img = image::load_from_memory(&out.shots[0].png).unwrap().to_rgb8();
    // The image is Notepad's window area (800x600, unscaled).
    assert_eq!((img.width(), img.height()), (800, 600));
    // Inside Notepad: its own colour. Where the other app covers it: grey.
    assert_eq!(img.get_pixel(50, 300).0, [250, 250, 250]);
    assert_eq!(img.get_pixel(700, 500).0, [0x80, 0x80, 0x80]);
    // Coordinates are now pixels of that image: (20, 20) is screen (120, 120).
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "move", "at": [20, 20]}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(sent(&d)[0], "move 120,120");
}

#[test]
fn scaled_screens_map_back_to_physical_pixels() {
    let mut d = FakeDesktop::new(Rect::new(0, 0, 3840, 2160));
    d.open(FakeDesktop::window(1, 1, "paint", "Paint", Rect::new(0, 0, 3840, 2160), [255, 255, 255]));
    let mut st = SessionState::default();
    let out = call(&mut d, &mut st, json!({"app": "paint"}));
    let (w, h) = (out.shots[0].width, out.shots[0].height);
    assert!(w < 3840 && u64::from(w) * u64::from(h) <= 1_150_000, "{w}x{h}");
    assert!(out.text.contains("scaled"), "{}", out.text);
    let out = call(&mut d, &mut st, json!({"app": "paint", "actions": [{"action": "click", "at": [w / 2, h / 2]}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    let mv = sent(&d)[0].clone();
    let xy: Vec<i32> = mv.trim_start_matches("move ").split(',').map(|v| v.parse().unwrap()).collect();
    assert!((xy[0] - 1920).abs() <= 3 && (xy[1] - 1080).abs() <= 3, "{mv}");
    // The same point on the 0-1000 scale.
    let out = call(&mut d, &mut st, json!({"app": "paint", "coords": "norm1000", "actions": [{"action": "move", "at": [500, 500]}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    let mv = d.events.last().unwrap().clone();
    let xy: Vec<i32> = mv.trim_start_matches("move ").split(',').map(|v| v.parse().unwrap()).collect();
    assert!((xy[0] - 1920).abs() <= 3 && (xy[1] - 1080).abs() <= 3, "{mv}");
    let out = call(&mut d, &mut st, json!({"app": "paint", "actions": [{"action": "click", "at": [w + 50, 10]}]}));
    assert!(out.is_error && out.text.contains("outside the latest image"), "{}", out.text);
}

#[test]
fn a_point_covered_by_another_app_is_refused_without_input() {
    let mut d = desktop();
    let mut st = SessionState::default();
    call(&mut d, &mut st, json!({"app": "notepad"}));
    // (700, 500) in the image is screen (800, 600): under the other app's window.
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [700, 500]}, {"action": "type", "text": "x"}]}));
    assert!(out.is_error, "{}", out.text);
    assert!(out.text.contains("covered by spotify"), "{}", out.text);
    assert!(out.text.contains("Actions 2–2 did not run"), "{}", out.text);
    assert!(sent(&d).is_empty(), "nothing was sent: {:?}", d.events);
    // A failed call still reports the screen: here unchanged since the image the model has.
    assert!(out.shots.is_empty() && out.text.contains("nothing visible changed"), "{}", out.text);
}

#[test]
fn passwords_are_never_typed() {
    let mut d = desktop();
    let mut st = SessionState::default();
    call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "elements"}]}));
    d.focused = Some(3);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "type", "text": "hunter2"}]}));
    assert!(out.is_error && out.text.contains("never types passwords"), "{}", out.text);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": "ctrl+v"}]}));
    assert!(out.is_error && out.text.contains("never types passwords"), "{}", out.text);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "set_value", "ref": "e3", "value": "hunter2"}]}));
    assert!(out.is_error && out.text.contains("never types passwords"), "{}", out.text);
    assert!(!d.events.iter().any(|e| e.contains("hunter2") || e.contains("key v")), "{:?}", d.events);
    // Moving on from the field is fine.
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": "tab"}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    // A field merely named like one counts too.
    d.elements.iter_mut().find(|e| e.info.handle == 3).unwrap().info.password = false;
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "type", "text": "x"}]}));
    assert!(out.is_error, "{}", out.text);
}

#[test]
fn system_chords_and_the_stop_hotkey_are_refused() {
    let mut d = desktop();
    let mut st = SessionState::default();
    for keys in ["win+r", "alt+tab", "alt+f4", "ctrl+esc", "ctrl+alt+esc"] {
        let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": keys}]}));
        assert!(out.is_error, "{keys}: {}", out.text);
        // On the whole screen too: they switch, close or open windows codado may not see.
        let out = call(&mut d, &mut st, json!({"actions": [{"action": "key", "keys": keys}]}));
        assert!(out.is_error, "{keys}: {}", out.text);
    }
    assert!(sent(&d).is_empty(), "{:?}", d.events);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": "ctrl+s"}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(sent(&d), ["key ctrl down", "key s down", "key s up", "key ctrl up"]);
}

#[test]
fn codados_own_browser_is_left_alone() {
    // codado's browser runs as process 4242; the user's own copy of the same browser as 4243.
    super::safety::TEST_BROWSER_PID.store(4242, std::sync::atomic::Ordering::SeqCst);
    let mut d = desktop();
    let mut st = SessionState::default();
    d.open(FakeDesktop::window(60, 4242, "brave", "Just a moment...", Rect::new(1000, 50, 600, 400), [200, 120, 0]));
    let out = call(&mut d, &mut st, json!({"app": "brave", "actions": [{"action": "click", "at": [10, 10]}]}));
    assert!(out.is_error && out.text.contains("codado's own browser"), "{}", out.text);
    // On the whole screen, a point on its window is refused too.
    let out = call(&mut d, &mut st, json!({"actions": [{"action": "click", "at": [1100, 200]}]}));
    assert!(out.is_error && out.text.contains("codado's own browser"), "{}", out.text);
    assert!(d.events.is_empty(), "{:?}", d.events);
    // The user's own browser is an app like any other.
    d.open(FakeDesktop::window(61, 4243, "brave", "My mail", Rect::new(100, 600, 500, 300), [10, 10, 10]));
    let out = call(&mut d, &mut st, json!({"app": "brave", "actions": [{"action": "click", "at": [10, 10]}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    super::safety::TEST_BROWSER_PID.store(0, std::sync::atomic::Ordering::SeqCst);
}

#[test]
fn off_limits_apps_and_elevated_apps_are_refused() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let out = call(&mut d, &mut st, json!({"app": "WindowsTerminal.exe", "actions": [{"action": "type", "text": "rm -rf /"}]}));
    assert!(out.is_error && out.text.contains("terminal"), "{}", out.text);
    let out = call(&mut d, &mut st, json!({"app": "codado", "actions": [{"action": "click", "at": [1, 1]}]}));
    assert!(out.is_error && out.text.contains("codado itself"), "{}", out.text);
    d.elevated.push(1);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": "enter"}]}));
    assert!(out.is_error && out.text.contains("administrator"), "{}", out.text);
    assert!(d.events.is_empty());
    // Whole-screen calls may not land on an off-limits app either. With no screenshot yet, the
    // coordinates are those of the image this call returns (1920x1080 fits to 1429x804).
    d.elevated.clear();
    let out = call(&mut d, &mut st, json!({"actions": [{"action": "click", "at": [1116, 595]}]}));
    assert!(out.is_error && out.text.contains("windowsterminal"), "{}", out.text);
    assert!(d.events.is_empty());
    let out = call(&mut d, &mut st, json!({"app": "nothing-here", "actions": [{"action": "click", "at": [1, 1]}]}));
    assert!(out.is_error && out.text.contains("Apps with windows: notepad, spotify, windowsterminal"), "{}", out.text);
}

#[test]
fn the_user_taking_over_stops_the_call() {
    let mut d = desktop();
    let mut st = SessionState::default();
    // The user grabs the mouse 100 ms into the call.
    let at = d.now + 100;
    d.later.push((at, Later::UserMoves(Point::new(5, 5))));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}, {"action": "type", "text": "never"}]}));
    assert_eq!(out.stopped, Some(Stop::Takeover), "{}", out.text);
    assert!(out.text.contains("Do not take the mouse back"), "{}", out.text);
    assert!(!d.events.iter().any(|e| e.contains("never")), "{:?}", d.events);
    assert!(out.shots.is_empty());
}

#[test]
fn with_input_hooks_only_the_users_own_input_stops_the_call() {
    // Without hooks, an app warping the cursor or late timestamps look like the user.
    let mut d = desktop();
    let mut st = SessionState::default();
    let at = d.now + 100;
    d.later.push((at, Later::AppWarps(Point::new(600, 400))));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}, {"action": "type", "text": "x"}]}));
    assert_eq!(out.stopped, Some(Stop::Takeover), "{}", out.text);
    // With them, neither stops the call; the user's own mouse does.
    for later in [Later::AppWarps(Point::new(600, 400)), Later::LateOwnInput] {
        let mut d = desktop();
        d.user_inputs = Some(7);
        let at = d.now + 100;
        d.later.push((at, later));
        let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}, {"action": "type", "text": "x"}], "screenshot": false}));
        assert!(out.stopped.is_none() && !out.is_error, "{}", out.text);
        assert!(d.events.iter().any(|e| e == "text x"), "{:?}", d.events);
    }
    let mut d = desktop();
    d.user_inputs = Some(7);
    let at = d.now + 100;
    d.later.push((at, Later::UserMoves(Point::new(5, 5))));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}, {"action": "type", "text": "never"}]}));
    assert_eq!(out.stopped, Some(Stop::Takeover), "{}", out.text);
    assert!(!d.events.iter().any(|e| e.contains("never")));
}

#[test]
fn the_stop_hotkey_ends_the_call() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let polls = Cell::new(0);
    let stop = || {
        polls.set(polls.get() + 1);
        (polls.get() > 3).then_some(Stop::Hotkey)
    };
    let out = call_with(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}, {"action": "type", "text": "never"}]}), &policy(), &stop);
    assert_eq!(out.stopped, Some(Stop::Hotkey), "{}", out.text);
    assert!(!d.events.iter().any(|e| e.contains("never")));
    assert!(d.overlays.last().is_some_and(Option::is_none), "the indicator is hidden");
}

#[test]
fn an_app_behind_another_is_brought_forward_first() {
    let mut d = desktop();
    d.foreground = Some(OTHER);
    let mut st = SessionState::default();
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": "ctrl+a"}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(d.events[0], format!("activate {NOTEPAD}"));
    d.foreground = Some(OTHER);
    d.refuse_activate = true;
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": "ctrl+a"}]}));
    assert!(out.is_error && out.text.contains("could not bring"), "{}", out.text);
}

#[test]
fn changes_report_new_windows_and_refs_expire() {
    let mut d = desktop();
    let mut st = SessionState::default();
    call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "elements"}]}));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "invoke", "ref": "e2"}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("new window \u{201c}Save As\u{201d}"), "{}", out.text);
    assert!(out.text.contains("pixels changed in"), "{}", out.text);
    // A new list replaces the refs: the old ones are refused, the new numbers continue.
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "elements"}]}));
    assert!(out.text.contains("[e5]"), "{}", out.text);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "ref": "e2"}]}));
    assert!(out.is_error && out.text.contains("not in the latest element list"), "{}", out.text);
    assert!(d.released.contains(&2), "old handles are released");
}

#[test]
fn wait_for_an_element_and_set_values() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let mut late = d.elements[1].clone();
    late.info.handle = 9;
    late.info.name = "Done".into();
    late.opens = None;
    let at = d.now + 400;
    d.later.push((at, Later::Element(late)));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "wait_for", "element": "done", "timeout_ms": 2000}, {"action": "elements", "query": "edit"}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("met after"), "{}", out.text);
    let r = out.text.lines().find(|l| l.contains("\"Text editor\"")).and_then(|l| l.split(']').next()).map(|s| s.trim_start_matches('[').to_owned()).unwrap();
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "set_value", "ref": r, "value": "abc"}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    assert!(d.events.iter().any(|e| e == "set 1 abc"), "{:?}", d.events);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "wait_for", "element": "never", "timeout_ms": 300}]}));
    assert!(out.is_error && out.text.contains("not met within 300 ms"), "{}", out.text);
}

#[test]
fn listing_apps_and_text_only_models() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let out = call(&mut d, &mut st, json!({"actions": [{"action": "apps"}]}));
    assert!(out.text.contains("- notepad") && out.text.contains("- windowsterminal — off-limits"), "{}", out.text);
    assert!(!out.text.contains("Untitled"), "window titles are not listed: {}", out.text);
    let blind = Policy { vision: false, ..policy() };
    let out = call_with(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}]}), &blind, &|| None);
    assert!(!out.is_error, "{}", out.text);
    assert!(out.shots.is_empty() && out.text.contains("cannot view images"), "{}", out.text);
}

#[test]
fn without_an_accessibility_tree_elements_lists_none_and_says_why() {
    let mut d = desktop();
    d.no_elements = true;
    let mut st = SessionState::default();
    // The batch goes on past `elements`: the click and typing still happen.
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "elements"}, {"action": "click", "at": [100, 100]}, {"action": "type", "text": "hi"}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("0 elements: accessibility elements are not available on this desktop"), "{}", out.text);
    assert!(sent(&d).iter().any(|e| *e == "text hi"), "{:?}", d.events);
    assert!(st.refs.is_empty());
    // Waiting for an element could never be decided: it says what to wait for instead.
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "wait_for", "gone": "Save", "timeout_ms": 300}]}));
    assert!(out.is_error && out.text.contains("wait for a window title"), "{}", out.text);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "ref": "e1"}]}));
    assert!(out.is_error, "{}", out.text);
}

/// A codado window (its approval prompt) behind Notepad.
fn with_codado(d: &mut FakeDesktop) -> u64 {
    const CODADO: u64 = 70;
    d.open(FakeDesktop::window(CODADO, 7, "codado-desktop", "codado", Rect::new(950, 50, 900, 500), [30, 30, 90]));
    let w = d.windows.remove(0);
    d.windows.insert(1, w);
    d.foreground = Some(NOTEPAD);
    CODADO
}

#[test]
fn a_window_that_takes_the_focus_stops_the_next_chord() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let codado = with_codado(&mut d);
    // Ctrl+Q closes the app and codado comes to the front: Enter must not reach its prompt.
    d.on_input.push(("key q up".into(), Later::Focus(codado)));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": "ctrl+q enter"}], "screenshot": false}));
    assert!(out.is_error && out.text.contains("codado does not operate"), "{}", out.text);
    assert_eq!(sent(&d), ["key ctrl down", "key q down", "key q up", "key ctrl up"]);
    // Another app's window in front stops it too, and nothing brings Notepad back mid-action.
    d.events.clear();
    d.foreground = Some(NOTEPAD);
    d.on_input.push(("key q up".into(), Later::Focus(OTHER)));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": "ctrl+q enter"}], "screenshot": false}));
    assert!(out.is_error && out.text.contains("no longer in front"), "{}", out.text);
    assert!(!d.events.iter().any(|e| e.contains("enter") || e.starts_with("activate")), "{:?}", d.events);
    // On the whole screen, the same.
    d.events.clear();
    d.foreground = Some(NOTEPAD);
    d.on_input.push(("key q up".into(), Later::Focus(codado)));
    let out = call(&mut d, &mut st, json!({"actions": [{"action": "key", "keys": "ctrl+q enter"}], "screenshot": false}));
    assert!(out.is_error && out.text.contains("codado does not operate"), "{}", out.text);
    assert!(!d.events.iter().any(|e| e.contains("enter")), "{:?}", d.events);
}

#[test]
fn typed_text_goes_in_chunks_and_stops_when_the_focus_moves() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let long = "a".repeat(70);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "type", "text": long}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    let typed: Vec<usize> = sent(&d).iter().map(|e| e.trim_start_matches("text ").len()).collect();
    assert_eq!(typed, [32, 32, 6]);
    // Enter moves the focus to codado: the rest of the text is not typed there.
    let codado = with_codado(&mut d);
    d.events.clear();
    d.on_input.push(("text first\r\n".into(), Later::Focus(codado)));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "type", "text": "first\r\nsecond"}], "screenshot": false}));
    assert!(out.is_error && out.text.contains("codado does not operate"), "{}", out.text);
    assert_eq!(sent(&d), ["text first\r\n"]);
    d.events.clear();
    d.foreground = Some(NOTEPAD);
    d.on_input.push(("text first\n".into(), Later::Focus(codado)));
    let out = call(&mut d, &mut st, json!({"actions": [{"action": "type", "text": "first\nsecond"}], "screenshot": false}));
    assert!(out.is_error && out.text.contains("codado does not operate"), "{}", out.text);
    assert_eq!(sent(&d), ["text first\n"]);
}

#[test]
fn a_drag_must_end_on_the_app_or_a_window_codado_operates() {
    let mut d = desktop();
    let mut st = SessionState::default();
    call(&mut d, &mut st, json!({"app": "notepad"}));
    // (700, 500) in Notepad's image is under the other app's window.
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "drag", "from": [10, 10], "to": [700, 500]}], "screenshot": false}));
    assert!(out.is_error && out.text.contains("drag would end") && out.text.contains("spotify"), "{}", out.text);
    assert!(sent(&d).is_empty(), "{:?}", d.events);
    // On the whole screen (1920x1080 fits to 1429x804): onto the terminal is refused.
    let out = call(&mut d, &mut st, json!({"actions": [{"action": "drag", "from": [223, 223], "to": [1191, 558]}], "screenshot": false}));
    assert!(out.is_error && out.text.contains("drag would end on windowsterminal"), "{}", out.text);
    assert!(sent(&d).is_empty(), "{:?}", d.events);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "drag", "from": [10, 10], "to": [300, 200]}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
}

#[test]
fn whole_screen_shots_grey_out_windows_codado_does_not_operate() {
    let mut d = desktop();
    let mut st = SessionState::default();
    with_codado(&mut d);
    let out = call(&mut d, &mut st, json!({}));
    assert!(!out.is_error && out.text.contains("greyed out"), "{}", out.text);
    let img = image::load_from_memory(&out.shots[0].png).unwrap().to_rgb8();
    assert_eq!((img.width(), img.height()), (1429, 804));
    let at = |x: f64, y: f64| img.get_pixel((x * 1429.0 / 1920.0) as u32, (y * 804.0 / 1080.0) as u32).0;
    assert_eq!(at(300.0, 300.0), [250, 250, 250], "Notepad");
    assert_eq!(at(1600.0, 750.0), [0x80, 0x80, 0x80], "the terminal");
    assert_eq!(at(1500.0, 300.0), [0x80, 0x80, 0x80], "codado");
    assert_eq!(at(1700.0, 1000.0), super::fake::DESKTOP_COLOR, "the bare desktop");
}

fn with_signal(signal: DesktopSignal) -> Policy {
    Policy { config: DesktopConfig { enabled: true, signal, ..DesktopConfig::default() }, ..policy() }
}

fn notepad_indicator(acting: bool) -> Option<Overlay> {
    Some(Overlay { label: "Untitled - Notepad".into(), rect: Some(Rect::new(100, 100, 800, 600)), window: Some(NOTEPAD), acting })
}

#[test]
fn the_indicator_dims_between_calls_until_the_turn_ends() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let click = json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}], "screenshot": false});
    // signal = "turn": bright while the call acts, dimmed after it (the model may act again).
    call(&mut d, &mut st, click.clone());
    assert_eq!(d.overlays, [notepad_indicator(true), notepad_indicator(false)]);
    // A call that only looks shows it dimmed too: the turn is using the desktop.
    d.overlays.clear();
    call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "elements"}]}));
    assert_eq!(d.overlays, [notepad_indicator(false)]);
    // The dimmed frame is where the window is at the end of the call.
    d.overlays.clear();
    d.windows.iter_mut().find(|w| w.info.id == NOTEPAD).unwrap().info.rect = Rect::new(150, 120, 800, 600);
    call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "move", "at": [10, 10]}], "screenshot": false}));
    let last = d.overlays.last().cloned().flatten().unwrap();
    assert_eq!((last.rect, last.acting), (Some(Rect::new(150, 120, 800, 600)), false));
    d.windows.iter_mut().find(|w| w.info.id == NOTEPAD).unwrap().info.rect = Rect::new(100, 100, 800, 600);
    // The whole screen: the pill names it, no frame.
    d.overlays.clear();
    call(&mut d, &mut st, json!({"actions": [{"action": "move", "at": [10, 10]}], "screenshot": false}));
    let screen = Overlay { label: "your screen".into(), rect: None, window: None, acting: false };
    assert_eq!(d.overlays.last(), Some(&Some(screen)));
    // The user taking over ends the call, not the turn: still dimmed.
    d.overlays.clear();
    let at = d.now + 100;
    d.later.push((at, Later::UserMoves(Point::new(5, 5))));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}, {"action": "type", "text": "x"}]}));
    assert_eq!(out.stopped, Some(Stop::Takeover));
    assert!(d.overlays.last().is_some_and(|o| o.as_ref().is_some_and(|o| !o.acting)), "{:?}", d.overlays);
    // Stop (the button, the hotkey) ends the turn: hidden at once.
    for stop in [Stop::Cancelled, Stop::Hotkey] {
        d.overlays.clear();
        let polls = Cell::new(0);
        let stopper = || {
            polls.set(polls.get() + 1);
            (polls.get() > 1).then_some(stop)
        };
        let input = json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}, {"action": "type", "text": "x"}]});
        let out = call_with(&mut d, &mut st, input, &policy(), &stopper);
        assert_eq!(out.stopped, Some(stop));
        assert_eq!(d.overlays.last(), Some(&None), "{stop:?}");
    }
    // A call that cannot start changes nothing.
    d.overlays.clear();
    call(&mut d, &mut st, json!({"app": "nothing-here", "actions": [{"action": "click", "at": [1, 1]}]}));
    call(&mut d, &mut st, json!({"actions": [{"action": "apps"}]}));
    assert!(d.overlays.is_empty(), "{:?}", d.overlays);
}

#[test]
fn with_signal_call_the_indicator_shows_only_while_a_call_acts() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let per_call = with_signal(DesktopSignal::Call);
    let out = call_with(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}], "screenshot": false}), &per_call, &|| None);
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(d.overlays, [notepad_indicator(true), None]);
    d.overlays.clear();
    call_with(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "elements"}]}), &per_call, &|| None);
    assert!(d.overlays.is_empty(), "looking shows nothing: {:?}", d.overlays);
}

#[test]
fn whole_screen_off_refuses_calls_without_an_app() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let off = Policy { config: DesktopConfig { enabled: true, whole_screen: false, ..DesktopConfig::default() }, ..policy() };
    for input in [json!({"actions": [{"action": "click", "at": [10, 10]}]}), json!({}), json!({"actions": [{"action": "elements"}]})] {
        let out = call_with(&mut d, &mut st, input, &off, &|| None);
        assert!(out.is_error && out.refused, "{}", out.text);
        assert!(out.text.contains("whole-screen control is off in Settings › Desktop control"), "{}", out.text);
        // It names the apps the call may name instead (not the off-limits terminal).
        assert!(out.text.contains("Apps with open windows: notepad, spotify."), "{}", out.text);
        assert!(out.shots.is_empty());
    }
    assert!(d.events.is_empty() && d.overlays.is_empty(), "{:?} {:?}", d.events, d.overlays);
    // Listing the apps, and naming one, still work.
    let out = call_with(&mut d, &mut st, json!({"actions": [{"action": "apps"}]}), &off, &|| None);
    assert!(!out.is_error && out.text.contains("- notepad"), "{}", out.text);
    let out = call_with(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [10, 10]}]}), &off, &|| None);
    assert!(!out.is_error && !out.refused, "{}", out.text);
    // With it on (the default), the whole screen works.
    let out = call(&mut d, &mut st, json!({}));
    assert!(!out.is_error && out.shots.len() == 1, "{}", out.text);
}

/// Types into Notepad's edit box (a dark bar as long as the text appears in the fake's capture).
fn type_hello(d: &mut FakeDesktop, st: &mut SessionState, extra: Value) -> Outcome {
    let mut input = json!({"app": "notepad", "actions": [{"action": "click", "at": [20, 60]}, {"action": "type", "text": "hello"}]});
    if let (Some(o), Some(extra)) = (input.as_object_mut(), extra.as_object()) {
        o.extend(extra.clone());
    }
    call(d, st, input)
}

#[test]
fn after_actions_only_the_part_that_changed_is_sent() {
    let mut d = desktop();
    let mut st = SessionState::default();
    let out = call(&mut d, &mut st, json!({"app": "notepad"}));
    assert_eq!((out.shots[0].width, out.shots[0].height), (800, 600));
    // Typing changes a small part of the window: only that part comes back, with its place.
    let out = type_hello(&mut d, &mut st, json!({}));
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(out.shots.len(), 1, "{}", out.text);
    let (w, h) = (out.shots[0].width, out.shots[0].height);
    assert!(w < 800 && h < 600 && u64::from(w) * u64::from(h) * 2 <= 800 * 600, "{w}x{h}");
    let img = image::load_from_memory(&out.shots[0].png).unwrap().to_rgb8();
    assert_eq!((img.width(), img.height()), (w, h));
    let crop = &out.metadata["crop"];
    let (cx, cy) = (crop["x"].as_u64().unwrap() as u32, crop["y"].as_u64().unwrap() as u32);
    assert_eq!((crop["width"].as_u64(), crop["height"].as_u64()), (Some(u64::from(w)), Some(u64::from(h))));
    // The typed text (screen 110,150 = image 10,50) is inside it, with a margin around.
    assert!(cx <= 10 && cy <= 50 && cx + w >= 10 + 40 && cy + h >= 50 + 300, "{crop}");
    assert_eq!(img.get_pixel(10 - cx + 2, 50 - cy + 2).0, [0, 0, 0], "the text's dark bar");
    assert!(out.text.contains(&format!("from ({cx}, {cy})")) && out.text.contains("stay pixels of the full 800x600 image"), "{}", out.text);
    // The coordinates stay those of the full image.
    assert_eq!(out.metadata["image"]["width"], 800);
    let frame = st.frames["app:notepad"];
    assert_eq!((frame.img_w, frame.img_h), (800, 600));
    d.events.clear();
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "move", "at": [20, 20]}]}));
    assert_eq!(sent(&d)[0], "move 120,120");
    // Nothing changed: no image, and it says so.
    assert!(out.shots.is_empty() && out.text.contains("nothing visible changed"), "{}", out.text);
    // A call that asks for a screenshot gets the whole app.
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "move", "at": [30, 30]}, {"action": "screenshot"}]}));
    assert_eq!((out.shots.len(), out.shots[0].width, out.shots[0].height), (1, 800, 600), "{}", out.text);
    // A call that only looks gets the whole app too.
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "elements"}], "screenshot": true}));
    assert_eq!((out.shots.len(), out.shots[0].width), (1, 800), "{}", out.text);
}

#[test]
fn the_whole_image_comes_back_when_the_part_would_not_do() {
    let full = |out: &Outcome| out.shots.len() == 1 && (out.shots[0].width, out.shots[0].height) == (800, 600) && out.metadata["crop"].is_null();
    // No earlier image of the app.
    let mut d = desktop();
    let mut st = SessionState::default();
    let out = type_hello(&mut d, &mut st, json!({}));
    assert!(full(&out), "{}", out.text);
    // The window moved (or was resized): another frame.
    let mut st = SessionState::default();
    let mut d = desktop();
    call(&mut d, &mut st, json!({"app": "notepad"}));
    d.windows.iter_mut().find(|w| w.info.id == NOTEPAD).unwrap().info.rect = Rect::new(120, 100, 800, 600);
    let out = type_hello(&mut d, &mut st, json!({}));
    assert!(full(&out), "{}", out.text);
    // A new window came in front of the app.
    let mut d = desktop();
    let mut st = SessionState::default();
    call(&mut d, &mut st, json!({"app": "notepad"}));
    d.windows.insert(0, FakeDesktop::window(50, 5, "notifier", "Toast", Rect::new(150, 600, 60, 40), [9, 9, 9]));
    let out = type_hello(&mut d, &mut st, json!({}));
    assert!(full(&out), "{}", out.text);
    // Most of the window changed.
    let mut d = desktop();
    let mut st = SessionState::default();
    call(&mut d, &mut st, json!({"app": "notepad"}));
    d.windows.iter_mut().find(|w| w.info.id == NOTEPAD).unwrap().color = [200, 100, 100];
    let out = type_hello(&mut d, &mut st, json!({}));
    assert!(full(&out), "{}", out.text);
}

/// A call as the daemon makes it: with the conversation's images (`images`), which then has the
/// call's own.
fn call_counted(d: &mut FakeDesktop, st: &mut SessionState, images: &mut ImageTally, input: Value) -> Outcome {
    let out = call_with(d, st, input, &Policy { images: *images, ..policy() }, &|| None);
    for shot in &out.shots {
        images.add(shot.png.len() as u64);
    }
    out
}

#[test]
fn a_part_is_sent_only_while_the_full_image_surely_reaches_the_model() {
    let is_crop = |out: &Outcome| !out.metadata["crop"].is_null();
    let mut d = desktop();
    let mut st = SessionState::default();
    let mut images = ImageTally::default();
    // An acting call after a small change: the text in the box switches between two lengths.
    let mut n = 0;
    let mut acted = |d: &mut FakeDesktop, st: &mut SessionState, images: &mut ImageTally, actions: Value| {
        n += 1;
        d.elements.iter_mut().find(|e| e.info.handle == 1).unwrap().info.value = Some("x".repeat(1 + n % 2));
        call_counted(d, st, images, json!({"app": "notepad", "actions": actions}))
    };
    let moved = || json!([{"action": "move", "at": [20, 60]}]);
    // Every image since the full image counts, the parts included: parts while the full image,
    // the parts and the next one stay within the budget, then the full image again.
    assert!(!is_crop(&call_counted(&mut d, &mut st, &mut images, json!({"app": "notepad"}))));
    for i in 1..CROP_IMAGES {
        let out = acted(&mut d, &mut st, &mut images, moved());
        assert!(is_crop(&out), "part {i}: {}", out.text);
    }
    let out = acted(&mut d, &mut st, &mut images, moved());
    assert!(!is_crop(&out) && out.shots[0].width == 800, "{}", out.text);
    assert!(is_crop(&acted(&mut d, &mut st, &mut images, moved())), "parts again after it");
    // Other tools' images count as much: a full image once they fill the budget.
    call_counted(&mut d, &mut st, &mut images, json!({"app": "notepad", "actions": [{"action": "screenshot"}]}));
    for _ in 0..CROP_IMAGES - 2 {
        images.add(50_000);
    }
    assert!(is_crop(&acted(&mut d, &mut st, &mut images, moved())), "the last part that fits");
    images.add(50_000);
    assert!(!is_crop(&acted(&mut d, &mut st, &mut images, moved())), "after other tools' images");
    // So do zooms earlier in the same call.
    for _ in 0..CROP_IMAGES - 2 {
        images.add(50_000);
    }
    let out = acted(&mut d, &mut st, &mut images, json!([{"action": "zoom", "region": [0, 0, 100, 100]}, {"action": "move", "at": [20, 60]}]));
    assert!(!is_crop(&out) && out.shots.len() == 2, "{}", out.text);
    // And their size: one large image is enough.
    assert!(is_crop(&acted(&mut d, &mut st, &mut images, moved())));
    images.add(CROP_IMAGE_BYTES);
    assert!(!is_crop(&acted(&mut d, &mut st, &mut images, moved())), "after a large image");
    // A conversation cut short (fewer images than when the full image came): a full image.
    assert!(is_crop(&acted(&mut d, &mut st, &mut images, moved())));
    let mut cut = ImageTally::default();
    cut.add(1);
    assert!(!is_crop(&acted(&mut d, &mut st, &mut cut, moved())), "after a cut");
}

#[test]
fn a_call_whose_turn_ended_before_it_ran_leaves_no_indicator() {
    // Queued behind another call, it runs after its turn was stopped. With no actions it never
    // looked at the stop, yet it must not dim the indicator for a turn that is gone.
    let mut d = desktop();
    let mut st = SessionState::default();
    let out = call_with(&mut d, &mut st, json!({"app": "notepad"}), &policy(), &|| Some(Stop::Cancelled));
    assert_eq!(d.overlays, [None], "{}", out.text);
    // Its turn going on, the same call dims it (signal = "turn").
    call(&mut d, &mut st, json!({"app": "notepad"}));
    assert_eq!(d.overlays.last(), Some(&notepad_indicator(false)));
}

#[test]
fn a_change_of_a_few_samples_comes_back_as_a_part() {
    let mut d = desktop();
    let mut st = SessionState::default();
    call(&mut d, &mut st, json!({"app": "notepad"}));
    // A click ticks a box (8x8 pixels: four thumbnail samples, as little as a blinking caret),
    // then a single sample changes: each comes back as a small part with it inside, never as
    // "nothing changed".
    d.on_input.push(("left up".into(), Later::Element(tick(5, Rect::new(500, 500, 8, 8)))));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "click", "at": [400, 400]}]}));
    let inside = |out: &Outcome, x: u32, y: u32| {
        let c = &out.metadata["crop"];
        let (cx, cy, cw, ch) = (c["x"].as_u64().unwrap() as u32, c["y"].as_u64().unwrap() as u32, c["width"].as_u64().unwrap() as u32, c["height"].as_u64().unwrap() as u32);
        assert!(cw * ch * 4 < 800 * 600, "a small part: {c}");
        cx <= x && x < cx + cw && cy <= y && y < cy + ch
    };
    assert_eq!(out.shots.len(), 1, "{}", out.text);
    assert!(inside(&out, 400, 400) && inside(&out, 407, 407), "{}", out.metadata["crop"]);
    d.elements.push(tick(6, Rect::new(300, 200, 4, 4)));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "move", "at": [10, 10]}]}));
    assert_eq!(out.shots.len(), 1, "{}", out.text);
    assert!(inside(&out, 200, 100), "{}", out.metadata["crop"]);
    // Nothing at all changed since: no image.
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "move", "at": [20, 20]}]}));
    assert!(out.shots.is_empty() && out.text.contains("nothing visible changed"), "{}", out.text);
}

/// A mark in Notepad drawn dark (an element with a value, see `FakeDesktop::capture`).
fn tick(handle: u64, rect: Rect) -> FakeElement {
    FakeElement {
        window: NOTEPAD,
        info: ElementInfo { handle, role: "checkbox".into(), name: format!("Box {handle}"), rect, value: Some("x".into()), ..ElementInfo::default() },
        opens: None,
    }
}

#[test]
fn a_part_at_the_edge_of_a_scaled_image_is_remembered_to_its_edge() {
    // A window larger than an image may be: scaled by less than a half.
    let mut d = FakeDesktop::new(Rect::new(0, 0, 3200, 1800));
    d.open(FakeDesktop::window(NOTEPAD, 1, "notepad", "Untitled - Notepad", Rect::new(0, 0, 3200, 1800), [250, 250, 250]));
    let mut st = SessionState::default();
    call(&mut d, &mut st, json!({"app": "notepad"}));
    assert!(st.frames["app:notepad"].scale() < 0.5, "{:?}", st.frames["app:notepad"]);
    // A change in the top-left corner: the part starts at row and column 0.
    d.elements.push(tick(7, Rect::new(0, 0, 24, 24)));
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "move", "at": [600, 400]}]}));
    assert_eq!((out.metadata["crop"]["x"].as_u64(), out.metadata["crop"]["y"].as_u64()), (Some(0), Some(0)), "{}", out.text);
    // The model's picture has all of it now, its first row and column of samples included.
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "move", "at": [610, 400]}]}));
    assert!(out.shots.is_empty() && out.text.contains("nothing visible changed"), "{}", out.text);
}
