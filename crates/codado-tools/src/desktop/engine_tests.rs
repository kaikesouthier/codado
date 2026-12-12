//! The engine on the fake desktop: every safety rule and the coordinate mapping, with no real
//! input.

use super::args::parse;
use super::engine::{Outcome, Policy, SessionState, Stop, run};
use super::fake::{FakeDesktop, Later};
use super::geom::{Point, Rect};
use codado_core::config::DesktopConfig;
use serde_json::{Value, json};
use std::cell::Cell;

const NOTEPAD: u64 = 10;
const OTHER: u64 = 20;
const TERM: u64 = 30;

fn policy() -> Policy {
    Policy { config: DesktopConfig { enabled: true, ..DesktopConfig::default() }, vision: true, hotkey: Some("Ctrl+Alt+Esc".into()) }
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
    // The indicator was shown and hidden.
    assert!(d.overlays.first().is_some_and(Option::is_some) && d.overlays.last().is_some_and(Option::is_none));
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
    assert_eq!(out.shots.len(), 1, "a failed call still shows the screen");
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
    for keys in ["win+r", "alt+tab", "ctrl+esc", "ctrl+alt+esc"] {
        let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": keys}]}));
        assert!(out.is_error, "{keys}: {}", out.text);
    }
    assert!(sent(&d).is_empty(), "{:?}", d.events);
    let out = call(&mut d, &mut st, json!({"app": "notepad", "actions": [{"action": "key", "keys": "ctrl+s"}], "screenshot": false}));
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(sent(&d), ["key ctrl down", "key s down", "key s up", "key ctrl up"]);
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
