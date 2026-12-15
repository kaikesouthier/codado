//! The indicator's life (docs/DESKTOP_CONTROL_PLAN.md §5): whose it is, whether it is bright (a
//! call acts) or dimmed (the model thinks between the calls of a turn), and when it goes.
//!
//! With `[desktop] signal = "turn"` (the default) a turn's first `desktop` call puts it up and it
//! stays until that turn ends (the daemon calls [`turn_ended`]): dimmed between calls ("codado
//! may act on Notepad"), bright while a call acts. The stop hotkey is registered the whole time;
//! pressed while no call runs, it stops the turn of the session the indicator belongs to (the one
//! whose call last showed it) through the handler the daemon registers ([`on_stop_turn`]), and
//! every later call is refused until the user writes again. A press that stops no turn (none of
//! that session runs any more) only takes the indicator down. With `"call"` it shows only while
//! a call acts, as before.
//!
//! [`Signal`] decides; the platform's indicator thread only draws what it is told. Everything that
//! changes what shows goes through one lock, and the platform is told while it is held (without
//! waiting for it), so the indicator never shows an older state than the latest decided one.

// Without a desktop backend (not Windows, not Linux) nothing draws the indicator.
#![cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]

use super::backend::Overlay;
use super::geom::Rect;
use codado_core::SessionId;
use std::sync::{Arc, Mutex};

/// How often a dimmed indicator looks where its window went.
pub const FOLLOW_MS: u64 = 250;

/// What a press of the stop hotkey does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Press {
    /// A call runs: it stops itself (it watches the presses) and ends its turn.
    Call,
    /// No call runs and the indicator shows: it goes, desktop control pauses, and the turn of
    /// the session it belonged to stops.
    Thinking(Option<SessionId>),
    /// Nothing shows (the hotkey is not even registered then).
    Nothing,
}

/// The indicator's state (one per machine: one call at a time acts on the one desktop).
#[derive(Debug, Default)]
pub struct Signal {
    /// The session whose call last showed the indicator.
    owner: Option<SessionId>,
    /// The session whose call runs now.
    calling: Option<SessionId>,
    /// The running call's turn ended while it still ran (its tool task was dropped): at its end
    /// the indicator goes instead of dimming.
    turn_over: bool,
    shown: Option<Overlay>,
    /// Presses of the stop hotkey so far.
    presses: u64,
}

impl Signal {
    pub const fn new() -> Self {
        Self { owner: None, calling: None, turn_over: false, shown: None, presses: 0 }
    }

    /// What shows now.
    #[cfg(test)]
    pub fn shown(&self) -> Option<&Overlay> {
        self.shown.as_ref()
    }

    /// Whose the indicator is.
    #[cfg(test)]
    pub fn owner(&self) -> Option<&SessionId> {
        self.owner.as_ref()
    }

    pub fn presses(&self) -> u64 {
        self.presses
    }

    /// A call of `session` starts (on the desktop worker). Returns the presses so far: a later
    /// press stops this call.
    pub fn call_started(&mut self, session: &SessionId) -> u64 {
        self.calling = Some(session.clone());
        self.turn_over = false;
        self.presses
    }

    /// The running call shows (bright or dimmed) or hides the indicator. Returns what is to show.
    pub fn set(&mut self, o: Option<Overlay>) -> Option<Overlay> {
        let o = o.filter(|o| o.acting || !self.turn_over);
        if o.is_none() && self.owner.is_some() && self.owner != self.calling {
            // Another session's indicator shows (its turn goes on): a call that hides without
            // having shown it (its own turn is over) leaves it as it is.
            return self.shown.clone();
        }
        match &o {
            Some(_) => {
                if let Some(s) = &self.calling {
                    self.owner = Some(s.clone());
                }
            }
            None => self.owner = None,
        }
        self.shown = o.clone();
        o
    }

    /// The running call is over (`start`: the presses when it started). Returns whether the stop
    /// hotkey was pressed during it (its turn ends, even if the press came too late for the call
    /// to see), and whether the indicator must go: still bright (the call ended before it could dim
    /// or hide it), or the hotkey was pressed.
    pub fn call_finished(&mut self, start: u64) -> (bool, bool) {
        self.calling = None;
        self.turn_over = false;
        let pressed = self.presses != start;
        let hide = self.shown.as_ref().is_some_and(|o| o.acting || pressed);
        if hide || pressed {
            self.shown = None;
            self.owner = None;
        }
        (pressed, hide)
    }

    /// A turn of `session` ended (finished, stopped, failed or handed over). Returns whether the
    /// indicator must go: only when it is that session's, and no call of its still acts (that one
    /// hides it when it stops, which it does as soon as it sees the turn's cancellation).
    pub fn turn_ended(&mut self, session: &SessionId) -> bool {
        let calling = self.calling.as_ref() == Some(session);
        if calling {
            self.turn_over = true;
        }
        if self.owner.as_ref() != Some(session) || self.shown.is_none() || (calling && self.shown.as_ref().is_some_and(|o| o.acting)) {
            return false;
        }
        self.shown = None;
        self.owner = None;
        true
    }

    /// The stop hotkey was pressed.
    pub fn press(&mut self) -> Press {
        self.presses += 1;
        if self.calling.is_some() {
            return Press::Call;
        }
        if self.shown.take().is_none() {
            return Press::Nothing;
        }
        Press::Thinking(self.owner.take())
    }

    /// The daemon stops: the indicator goes. Returns whether it showed.
    pub fn shutdown(&mut self) -> bool {
        self.owner = None;
        self.shown.take().is_some()
    }
}

/// The pill's text.
pub fn pill_text(o: &Overlay, hotkey: Option<&str>) -> String {
    match (o.acting, hotkey) {
        (true, Some(k)) => format!("codado is controlling {}  \u{b7}  {k} to stop", o.label),
        (true, None) => format!("codado is controlling {}  \u{b7}  move the mouse to stop it", o.label),
        (false, Some(k)) => format!("codado may act on {}  \u{b7}  {k} to stop", o.label),
        (false, None) => format!("codado may act on {}  \u{b7}  Stop in codado ends it", o.label),
    }
}

/// A window as a dimmed indicator sees it on its timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowNow {
    pub rect: Rect,
    /// Shown (not minimized, not hidden).
    pub visible: bool,
}

/// What a dimmed indicator's frame does on its timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    Stay,
    /// Around this rectangle (the window moved or was resized, or showed again).
    Move(Rect),
    /// Gone (the window was minimized or closed); the pill stays.
    Hide,
}

/// Where the frame goes, drawn now around `framed` (`None`: not drawn), when the window is `now`
/// (`None`: closed).
pub fn follow(framed: Option<Rect>, now: Option<WindowNow>) -> Follow {
    match now {
        Some(w) if w.visible && !w.rect.is_empty() => {
            if framed == Some(w.rect) {
                Follow::Stay
            } else {
                Follow::Move(w.rect)
            }
        }
        _ if framed.is_some() => Follow::Hide,
        _ => Follow::Stay,
    }
}

// ---- the machine's indicator ------------------------------------------------------------------

static SIGNAL: Mutex<Signal> = Mutex::new(Signal::new());

/// What a daemon's stop handler ([`on_stop_turn`]) did about a press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStop {
    /// It stopped the session's running turn.
    Stopped,
    /// That session runs no turn there (it was deleted, or its turn ended unseen).
    NoTurn,
    /// The daemon is gone: the handler is dropped.
    Gone,
}

/// A daemon's way to stop a session's turn.
type StopTurn = Arc<dyn Fn(&SessionId) -> TurnStop + Send + Sync>;
static STOP_TURN: Mutex<Vec<StopTurn>> = Mutex::new(Vec::new());

fn signal() -> std::sync::MutexGuard<'static, Signal> {
    SIGNAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells the platform's indicator to hide (without waiting for it; nothing when it never showed,
/// as in unit tests).
fn hide_indicator() {
    #[cfg(test)]
    tests::HIDES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    super::platform::hide_indicator();
}

/// Registers how the stop hotkey stops a session's turn when no call runs (the daemon does, once:
/// the handler returns [`TurnStop::Gone`] once it is gone, and is dropped then). Called on the
/// indicator's thread: it must not block.
pub fn on_stop_turn(handler: impl Fn(&SessionId) -> TurnStop + Send + Sync + 'static) {
    STOP_TURN.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::new(handler));
}

/// A turn of `session` ended: its indicator goes (see [`Signal::turn_ended`]).
pub fn turn_ended(session: &SessionId) {
    let mut s = signal();
    if s.turn_ended(session) {
        hide_indicator();
    }
}

/// The daemon stops: the indicator goes.
pub fn shutdown() {
    let mut s = signal();
    if s.shutdown() {
        hide_indicator();
    }
}

/// The platform's indicator saw the stop hotkey.
pub(crate) fn hotkey_pressed() {
    let press = {
        let mut s = signal();
        let p = s.press();
        if matches!(p, Press::Thinking(_)) {
            // Under the lock: a call that starts next sees the pause.
            hide_indicator();
            super::pause();
        }
        p
    };
    let Press::Thinking(owner) = press else {
        return;
    };
    // Outside the lock: a handler only hands the stop on (it must not block).
    let handlers: Vec<StopTurn> = STOP_TURN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let done: Vec<TurnStop> = match &owner {
        Some(owner) => handlers.iter().map(|h| h(owner)).collect(),
        None => Vec::new(),
    };
    if done.contains(&TurnStop::Gone) {
        let mut all = STOP_TURN.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|h| !handlers.iter().zip(&done).any(|(x, d)| *d == TurnStop::Gone && Arc::ptr_eq(x, h)));
    }
    if !done.contains(&TurnStop::Stopped) {
        // The indicator was left over from a turn no daemon runs (its session was deleted, say):
        // it went, and that is all. No call ran since the pause above (a press during a call
        // is not this kind), and every call since was refused, so lifting it undoes only it.
        super::resume();
    }
}

/// A `desktop` call on the desktop worker, from its start to its end (or its panic: dropped, it
/// ends too, so the indicator never stays bright).
pub(crate) struct Call {
    start: u64,
    done: bool,
}

impl Call {
    /// See [`Signal::call_started`].
    pub fn start(session: &SessionId) -> Self {
        Self { start: signal().call_started(session), done: false }
    }

    /// Whether the stop hotkey was pressed since the call started.
    pub fn pressed(&self) -> bool {
        signal().presses() != self.start
    }

    /// See [`Signal::call_finished`]: hides the indicator if it must go, and pauses desktop
    /// control after a press. Returns whether the hotkey was pressed during the call.
    pub fn finish(mut self) -> bool {
        self.end()
    }

    fn end(&mut self) -> bool {
        if std::mem::replace(&mut self.done, true) {
            return false;
        }
        let mut s = signal();
        let (pressed, hide) = s.call_finished(self.start);
        if hide {
            hide_indicator();
        }
        if pressed {
            super::pause();
        }
        pressed
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        self.end();
    }
}

/// The running call's indicator change: `post` tells the platform what is to show (without
/// waiting), under the lock. Returns what `post` returned.
pub(crate) fn set<T>(o: Option<Overlay>, post: impl FnOnce(Option<&Overlay>) -> T) -> T {
    let mut s = signal();
    let o = s.set(o);
    post(o.as_ref())
}

/// The daemon's tests: the indicator's state as a call of `session`'s turn leaves it (dimmed,
/// that session's), without drawing anything.
pub(crate) fn left_dimmed_by(session: &SessionId) {
    let mut s = signal();
    let start = s.call_started(session);
    s.set(Some(Overlay { label: "a test window".into(), rect: None, window: None, acting: false }));
    s.call_finished(start);
}

/// Whether the indicator is up (in the state).
pub(crate) fn shown() -> bool {
    signal().shown.is_some()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Hides the machine's indicator was told (tests: no platform).
    pub(crate) static HIDES: AtomicU64 = AtomicU64::new(0);

    fn overlay(acting: bool) -> Overlay {
        Overlay { label: "Untitled - Notepad".into(), rect: Some(Rect::new(10, 10, 300, 200)), window: Some(7), acting }
    }

    #[test]
    fn dim_between_calls_bright_during_them_and_gone_when_the_turn_ends() {
        let (lead, other) = (SessionId::new(), SessionId::new());
        let mut s = Signal::new();
        // A call acts: bright, and the indicator is the lead's.
        let start = s.call_started(&lead);
        assert_eq!(s.set(Some(overlay(true))), Some(overlay(true)));
        // It ends dimmed (signal = "turn"): the model thinks.
        assert_eq!(s.set(Some(overlay(false))), Some(overlay(false)));
        assert_eq!(s.call_finished(start), (false, false), "a dimmed indicator stays");
        assert_eq!(s.shown(), Some(&overlay(false)));
        assert_eq!(s.owner(), Some(&lead));
        // Another session's turn ending does not take it down; the lead's does.
        assert!(!s.turn_ended(&other));
        assert!(s.shown().is_some());
        assert!(s.turn_ended(&lead));
        assert!(s.shown().is_none() && s.owner().is_none());
        assert!(!s.turn_ended(&lead), "once");
    }

    #[test]
    fn the_indicator_is_the_last_callers() {
        let (lead, agent) = (SessionId::new(), SessionId::new());
        let mut s = Signal::new();
        let start = s.call_started(&lead);
        s.set(Some(overlay(false)));
        s.call_finished(start);
        // An agent's call shows it next: now it is the agent's.
        let start = s.call_started(&agent);
        s.set(Some(overlay(true)));
        s.set(Some(overlay(false)));
        s.call_finished(start);
        assert_eq!(s.owner(), Some(&agent));
        assert!(!s.turn_ended(&lead), "the lead's turn ending leaves the agent's indicator");
        assert!(s.turn_ended(&agent));
    }

    #[test]
    fn call_mode_hides_at_the_end_and_a_crashed_call_never_leaves_it_bright() {
        let id = SessionId::new();
        let mut s = Signal::new();
        // signal = "call": the call hides it at its end.
        let start = s.call_started(&id);
        s.set(Some(overlay(true)));
        assert_eq!(s.set(None), None);
        assert_eq!(s.call_finished(start), (false, false));
        assert!(s.shown().is_none() && s.owner().is_none());
        // A call that ended while bright (it failed inside the worker): it goes.
        let start = s.call_started(&id);
        s.set(Some(overlay(true)));
        assert_eq!(s.call_finished(start), (false, true));
        assert!(s.shown().is_none());
    }

    #[test]
    fn a_turn_that_ends_under_a_running_call_hides_when_the_call_stops() {
        let id = SessionId::new();
        let mut s = Signal::new();
        let start = s.call_started(&id);
        s.set(Some(overlay(true)));
        // The turn was stopped and its tool task dropped; the call still acts on the worker
        // until it sees the cancellation: the indicator stays bright meanwhile.
        assert!(!s.turn_ended(&id));
        assert_eq!(s.shown(), Some(&overlay(true)));
        // Its last word would dim it: it hides instead.
        assert_eq!(s.set(Some(overlay(false))), None);
        assert!(s.shown().is_none());
        s.call_finished(start);
        // The next call of the session (a new turn) dims as usual.
        s.call_started(&id);
        assert_eq!(s.set(Some(overlay(false))), Some(overlay(false)));
    }

    #[test]
    fn a_call_whose_turn_is_over_leaves_another_sessions_indicator_alone() {
        let (a, b) = (SessionId::new(), SessionId::new());
        let mut s = Signal::new();
        // B's turn has the indicator dimmed while its model thinks.
        let start = s.call_started(&b);
        s.set(Some(overlay(false)));
        s.call_finished(start);
        // A call of A, whose turn already ended (its task was dropped), runs on the worker
        // without acting: neither its last dim nor a hide takes B's indicator down.
        let start = s.call_started(&a);
        assert!(!s.turn_ended(&a));
        assert_eq!(s.set(Some(overlay(false))), Some(overlay(false)), "B's stays as it is");
        assert_eq!(s.set(None), Some(overlay(false)));
        assert_eq!(s.call_finished(start), (false, false));
        assert_eq!((s.shown(), s.owner()), (Some(&overlay(false)), Some(&b)));
        assert!(s.turn_ended(&b), "B's turn ending takes it down");
        // A call of A that did show it (bright) hides it at its end as before.
        let start = s.call_started(&a);
        s.set(Some(overlay(true)));
        assert_eq!(s.set(None), None);
        assert_eq!(s.call_finished(start), (false, false));
        assert!(s.shown().is_none());
    }

    #[test]
    fn the_hotkey_stops_the_owners_turn_while_the_model_thinks() {
        let id = SessionId::new();
        let mut s = Signal::new();
        assert_eq!(s.press(), Press::Nothing, "nothing shows: nothing to stop");
        let start = s.call_started(&id);
        s.set(Some(overlay(true)));
        // During a call, the call stops itself: it sees the count move.
        assert_eq!(s.press(), Press::Call);
        assert!(s.presses() > start);
        s.set(None);
        assert_eq!(s.call_finished(start), (true, false));
        // A press the call came too late to see still ends the turn, and the indicator goes.
        let start = s.call_started(&id);
        s.set(Some(overlay(true)));
        s.set(Some(overlay(false)));
        assert_eq!(s.press(), Press::Call);
        assert_eq!(s.call_finished(start), (true, true));
        assert!(s.shown().is_none() && s.owner().is_none());
        // Between calls: the owner's turn stops, and the indicator goes.
        let start = s.call_started(&id);
        s.set(Some(overlay(false)));
        assert_eq!(s.call_finished(start), (false, false));
        assert_eq!(s.press(), Press::Thinking(Some(id.clone())));
        assert!(s.shown().is_none() && s.owner().is_none());
        assert!(!s.turn_ended(&id), "already gone");
    }

    #[test]
    fn texts_and_following_the_window() {
        assert_eq!(pill_text(&overlay(true), Some("Ctrl+Alt+Esc")), "codado is controlling Untitled - Notepad  \u{b7}  Ctrl+Alt+Esc to stop");
        assert_eq!(pill_text(&overlay(false), Some("Ctrl+Alt+Esc")), "codado may act on Untitled - Notepad  \u{b7}  Ctrl+Alt+Esc to stop");
        let screen = Overlay { label: "your screen".into(), rect: None, window: None, acting: false };
        assert!(pill_text(&screen, None).starts_with("codado may act on your screen"));
        let r = Rect::new(10, 10, 300, 200);
        let moved = Rect::new(50, 10, 300, 200);
        assert_eq!(follow(Some(r), Some(WindowNow { rect: r, visible: true })), Follow::Stay);
        assert_eq!(follow(Some(r), Some(WindowNow { rect: moved, visible: true })), Follow::Move(moved));
        assert_eq!(follow(Some(r), Some(WindowNow { rect: r, visible: false })), Follow::Hide, "minimized");
        assert_eq!(follow(Some(r), None), Follow::Hide, "closed");
        assert_eq!(follow(None, None), Follow::Stay);
        assert_eq!(follow(None, Some(WindowNow { rect: r, visible: true })), Follow::Move(r), "restored");
    }

    /// The machine's indicator (the one global state; the only test that touches it).
    #[test]
    fn the_machines_indicator_reaches_the_daemons_stop_handler() {
        let (id, other) = (SessionId::new(), SessionId::new());
        let stopped: Arc<Mutex<Vec<SessionId>>> = Arc::default();
        let seen = stopped.clone();
        let running = id.clone();
        on_stop_turn(move |s| {
            seen.lock().unwrap().push(s.clone());
            if *s == running { TurnStop::Stopped } else { TurnStop::NoTurn }
        });
        // A daemon that is gone is dropped at the first press.
        on_stop_turn(|_| TurnStop::Gone);
        // A call of `id` leaves the indicator dimmed.
        let call = Call::start(&id);
        set(Some(overlay(true)), |_| ());
        set(Some(overlay(false)), |_| ());
        assert!(!call.finish());
        // Another session's turn ending leaves it; a press while the model thinks stops `id`'s
        // turn, hides the indicator and pauses desktop control.
        turn_ended(&other);
        let hides = HIDES.load(Ordering::SeqCst);
        hotkey_pressed();
        assert!(HIDES.load(Ordering::SeqCst) > hides, "the indicator was told to hide");
        assert_eq!(*stopped.lock().unwrap(), vec![id.clone()]);
        assert!(super::super::paused());
        assert_eq!(STOP_TURN.lock().unwrap().len(), 1, "the gone daemon's handler was dropped");
        // A press with nothing shown stops nothing.
        hotkey_pressed();
        assert_eq!(stopped.lock().unwrap().len(), 1);
        super::super::resume();
        // An indicator left by a session that runs no turn (deleted, its turn ended unseen): a
        // press takes it down and pauses nothing.
        let call = Call::start(&other);
        set(Some(overlay(false)), |_| ());
        call.finish();
        let hides = HIDES.load(Ordering::SeqCst);
        hotkey_pressed();
        assert!(HIDES.load(Ordering::SeqCst) > hides && signal().shown().is_none());
        assert_eq!(stopped.lock().unwrap().last(), Some(&other), "the daemon was asked");
        assert!(!super::super::paused(), "no turn stopped: desktop control goes on");
        STOP_TURN.lock().unwrap().clear();
        // A turn ending, and the daemon stopping, take the indicator down.
        let call = Call::start(&id);
        set(Some(overlay(false)), |_| ());
        call.finish();
        let hides = HIDES.load(Ordering::SeqCst);
        turn_ended(&id);
        assert!(HIDES.load(Ordering::SeqCst) > hides);
        let call = Call::start(&id);
        set(Some(overlay(false)), |_| ());
        drop(call);
        let hides = HIDES.load(Ordering::SeqCst);
        shutdown();
        assert!(HIDES.load(Ordering::SeqCst) > hides);
        assert!(signal().shown().is_none());
        // A call that panics on the worker (dropped unfinished) never leaves it bright.
        let call = Call::start(&id);
        set(Some(overlay(true)), |_| ());
        let hides = HIDES.load(Ordering::SeqCst);
        drop(call);
        assert!(HIDES.load(Ordering::SeqCst) > hides);
        // A press during a call pauses desktop control as the call ends.
        let call = Call::start(&id);
        set(Some(overlay(true)), |_| ());
        hotkey_pressed();
        assert!(call.pressed() && !super::super::paused(), "the call sees it; the pause comes at its end");
        assert!(call.finish());
        assert!(super::super::paused());
        super::super::resume();
    }
}
