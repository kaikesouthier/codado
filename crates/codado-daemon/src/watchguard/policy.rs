//! The watchguard's rules, as pure functions: whether a check may run at all ([`gate`]) and what
//! a verdict leads to ([`decide`]). The hard limits live here:
//! - a nudge cap per watch (`max_nudges`): a stuck or drifting verdict past it stops the watch;
//! - a cost cap (`budget_usd`): no check runs once the watch's checks cost that much;
//! - no check and no nudge while a permission request waits for the user;
//! - a turn the user stopped is left alone (the user is driving);
//! - the watchguard never approves permissions and never runs tools: it only sends a message.

use super::digest::Facts;
use super::verdict::Decision;
use codado_core::protocol::{WatchState, WatchStatus, WatchTrigger, WatchVerdict};

/// A limit that ended a watch (`WatchStatus.stop_reason`).
pub(crate) const STOP_NUDGE_CAP: &str = "nudge_cap";
pub(crate) const STOP_BUDGET: &str = "budget";

/// Whether a check runs now.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Gate {
    Check,
    /// Not now (the reason is for logs and tests).
    Skip(&'static str),
    /// A limit ends the watch before the check (the budget is spent).
    Stop(&'static str),
}

/// `checked_messages`: the message count the previous check of this watch saw (a turn-end watch
/// does not judge the same messages twice).
pub(crate) fn gate(w: &WatchStatus, facts: &Facts, checked_messages: Option<usize>) -> Gate {
    if !w.settings.enabled || !w.state.is_active() {
        return Gate::Skip("the watch is not active");
    }
    if w.cost_usd >= w.settings.budget_usd {
        return Gate::Stop(STOP_BUDGET);
    }
    if facts.pending_permissions > 0 {
        return Gate::Skip("a permission request is waiting");
    }
    if facts.busy() {
        return Gate::Skip("a turn is running");
    }
    if facts.last_turn_aborted {
        return Gate::Skip("the user stopped the last turn");
    }
    if !facts.has_answer {
        return Gate::Skip("nothing to judge yet");
    }
    if w.settings.trigger != WatchTrigger::Interval && checked_messages == Some(facts.message_count) {
        return Gate::Skip("nothing new since the last check");
    }
    Gate::Check
}

/// What happened in the session while the judging model thought.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Since {
    /// A permission request waits now.
    pub permission_pending: bool,
    /// The user wrote a message after the check began.
    pub user_took_over: bool,
}

/// What a verdict leads to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    /// Record the verdict and keep watching.
    Record,
    /// Record it and send this message to the agent.
    Nudge(String),
    /// End the watch in this state (with a stop reason for limits) and tell the user.
    Finish(WatchState, Option<&'static str>),
}

/// `unseen`: nothing reached the agent since the user set this objective ([`Facts::objective_unseen`]).
/// The objective is the user's current instruction, so an agent that never heard of it is told,
/// even when the judge would hand the session back to the user: whatever the agent was waiting
/// on came before the objective. Once the agent was told, a needs-user verdict ends the watch.
pub(crate) fn decide(w: &WatchStatus, d: &Decision, since: Since, unseen: bool) -> Action {
    let nudge = || {
        if since.permission_pending || since.user_took_over {
            Action::Record
        } else if w.nudges_used >= w.settings.max_nudges {
            Action::Finish(WatchState::Stopped, Some(STOP_NUDGE_CAP))
        } else {
            Action::Nudge(nudge_text(d, &w.objective, unseen))
        }
    };
    match d.verdict {
        WatchVerdict::Done => Action::Finish(WatchState::Done, None),
        WatchVerdict::NeedsUser if unseen => nudge(),
        WatchVerdict::NeedsUser => Action::Finish(WatchState::NeedsUser, None),
        WatchVerdict::OnTrack | WatchVerdict::Unknown => Action::Record,
        WatchVerdict::Stuck | WatchVerdict::Drifting => nudge(),
    }
}

/// The model's nudge, or a plain one built from the objective when it gave none. An agent that
/// does not know the objective yet always gets it spelled out.
pub(crate) fn nudge_text(d: &Decision, objective: &str, unseen: bool) -> String {
    let objective = super::verdict::one_line(objective, 300);
    let next = if !d.nudge.trim().is_empty() {
        d.nudge.trim().to_owned()
    } else if unseen {
        "Work on it now. If it truly needs a decision from the user, ask for that one decision.".to_owned()
    } else {
        match d.verdict {
            WatchVerdict::Drifting => format!("This is drifting away from the objective. Refocus on it: {objective}"),
            _ => format!("The objective is not met yet. Continue with the next step toward it: {objective}"),
        }
    };
    if unseen { format!("The user's objective for this session: {objective}\n\n{next}") } else { next }
}

/// The notice the user gets when a watch ends.
pub(crate) fn finish_notice(state: WatchState, stop_reason: Option<&str>, w: &WatchStatus, reason: &str) -> String {
    let why = if reason.is_empty() { String::new() } else { format!(" {reason}") };
    match (state, stop_reason) {
        (WatchState::Done, _) => format!("Watchguard: the objective is met.{why}"),
        (WatchState::NeedsUser, _) => format!("Watchguard: this session needs you.{why}"),
        (_, Some(STOP_NUDGE_CAP)) => format!(
            "Watchguard stopped: it sent {} of {} nudges and the session is still not on track.{why}",
            w.nudges_used, w.settings.max_nudges
        ),
        (_, Some(STOP_BUDGET)) => format!(
            "Watchguard stopped: its checks cost ${:.3} of the ${:.2} budget.",
            w.cost_usd, w.settings.budget_usd
        ),
        _ => format!("Watchguard stopped.{why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::SessionStatus;
    use codado_core::protocol::WatchSettings;

    fn watch() -> WatchStatus {
        WatchStatus { objective: "Make the tests pass".into(), settings: WatchSettings::default(), ..WatchStatus::default() }
    }

    fn idle() -> Facts {
        Facts { status: SessionStatus::Idle, has_answer: true, message_count: 4, ..Facts::default() }
    }

    fn decision(verdict: WatchVerdict, nudge: &str) -> Decision {
        Decision { verdict, reason: "r".into(), nudge: nudge.into() }
    }

    #[test]
    fn checks_run_only_for_an_active_idle_watch() {
        let w = watch();
        assert_eq!(gate(&w, &idle(), None), Gate::Check);
        assert_eq!(gate(&w, &idle(), Some(3)), Gate::Check);
        for state in [WatchState::Done, WatchState::NeedsUser, WatchState::Stopped, WatchState::Off] {
            assert!(matches!(gate(&WatchStatus { state, ..watch() }, &idle(), None), Gate::Skip(_)), "{state:?}");
        }
        let off = WatchStatus { settings: WatchSettings { enabled: false, ..WatchSettings::default() }, ..watch() };
        assert!(matches!(gate(&off, &idle(), None), Gate::Skip(_)));
        for status in [SessionStatus::Running, SessionStatus::AwaitingPermission] {
            assert!(matches!(gate(&w, &Facts { status, ..idle() }, None), Gate::Skip(_)), "{status:?}");
        }
        assert_eq!(gate(&w, &Facts { last_turn_aborted: true, ..idle() }, None), Gate::Skip("the user stopped the last turn"));
        assert_eq!(gate(&w, &Facts { has_answer: false, ..idle() }, None), Gate::Skip("nothing to judge yet"));
        // An error ended the turn: still judged (the agent may be able to go on).
        assert_eq!(gate(&w, &Facts { status: SessionStatus::Error, ..idle() }, None), Gate::Check);
    }

    #[test]
    fn no_check_while_a_permission_request_waits() {
        let f = Facts { pending_permissions: 1, ..idle() };
        assert_eq!(gate(&watch(), &f, None), Gate::Skip("a permission request is waiting"));
    }

    #[test]
    fn the_budget_stops_the_watch_before_a_check() {
        let w = WatchStatus { cost_usd: 0.25, ..watch() };
        assert_eq!(gate(&w, &idle(), None), Gate::Stop(STOP_BUDGET));
        let w = WatchStatus { cost_usd: 0.2499, ..watch() };
        assert_eq!(gate(&w, &idle(), None), Gate::Check);
        // A zero budget allows nothing.
        let w = WatchStatus { settings: WatchSettings { budget_usd: 0.0, ..WatchSettings::default() }, ..watch() };
        assert_eq!(gate(&w, &idle(), None), Gate::Stop(STOP_BUDGET));
    }

    #[test]
    fn the_same_messages_are_judged_once_per_turn_end_but_again_on_an_interval() {
        assert_eq!(gate(&watch(), &idle(), Some(4)), Gate::Skip("nothing new since the last check"));
        let w = WatchStatus { settings: WatchSettings { trigger: WatchTrigger::Interval, ..WatchSettings::default() }, ..watch() };
        assert_eq!(gate(&w, &idle(), Some(4)), Gate::Check);
    }

    #[test]
    fn verdicts_lead_to_actions() {
        let w = watch();
        let none = Since::default();
        assert_eq!(decide(&w, &decision(WatchVerdict::Done, ""), none, false), Action::Finish(WatchState::Done, None));
        assert_eq!(decide(&w, &decision(WatchVerdict::NeedsUser, "x"), none, false), Action::Finish(WatchState::NeedsUser, None));
        assert_eq!(decide(&w, &decision(WatchVerdict::OnTrack, "x"), none, false), Action::Record);
        assert_eq!(decide(&w, &decision(WatchVerdict::Stuck, "Run the tests."), none, false), Action::Nudge("Run the tests.".into()));
        assert_eq!(
            decide(&w, &decision(WatchVerdict::Drifting, ""), none, false),
            Action::Nudge("This is drifting away from the objective. Refocus on it: Make the tests pass".into())
        );
        assert_eq!(
            decide(&w, &decision(WatchVerdict::Stuck, "  "), none, false),
            Action::Nudge("The objective is not met yet. Continue with the next step toward it: Make the tests pass".into())
        );
    }

    #[test]
    fn an_agent_that_never_heard_of_the_objective_is_told_instead_of_handing_back_to_the_user() {
        let w = WatchStatus { objective: "Check the code of flowscan".into(), ..watch() };
        let told = decide(&w, &decision(WatchVerdict::NeedsUser, ""), Since::default(), true);
        assert_eq!(
            told,
            Action::Nudge(
                "The user's objective for this session: Check the code of flowscan\n\nWork on it now. If it truly needs a decision from the user, ask for that one decision."
                    .into()
            )
        );
        // The judge's own nudge comes after the objective, which is always spelled out.
        assert_eq!(
            decide(&w, &decision(WatchVerdict::Drifting, "Read src/flowscan first."), Since::default(), true),
            Action::Nudge("The user's objective for this session: Check the code of flowscan\n\nRead src/flowscan first.".into())
        );
        // Once the agent was told, needs_user is respected.
        assert_eq!(decide(&w, &decision(WatchVerdict::NeedsUser, ""), Since::default(), false), Action::Finish(WatchState::NeedsUser, None));
        // The limits still hold: the user writing, a permission request, the nudge cap.
        let user = Since { user_took_over: true, ..Since::default() };
        assert_eq!(decide(&w, &decision(WatchVerdict::NeedsUser, ""), user, true), Action::Record);
        let capped = WatchStatus { nudges_used: 5, ..w.clone() };
        assert_eq!(decide(&capped, &decision(WatchVerdict::NeedsUser, ""), Since::default(), true), Action::Finish(WatchState::Stopped, Some(STOP_NUDGE_CAP)));
        // Done and on track stay as they are.
        assert_eq!(decide(&w, &decision(WatchVerdict::Done, ""), Since::default(), true), Action::Finish(WatchState::Done, None));
        assert_eq!(decide(&w, &decision(WatchVerdict::OnTrack, ""), Since::default(), true), Action::Record);
    }

    #[test]
    fn the_nudge_cap_stops_the_watch() {
        let w = WatchStatus { nudges_used: 4, ..watch() };
        assert!(matches!(decide(&w, &decision(WatchVerdict::Stuck, "go"), Since::default(), false), Action::Nudge(_)));
        let w = WatchStatus { nudges_used: 5, ..watch() };
        assert_eq!(decide(&w, &decision(WatchVerdict::Stuck, "go"), Since::default(), false), Action::Finish(WatchState::Stopped, Some(STOP_NUDGE_CAP)));
        // At the cap a done or needs-user verdict is still reported as such.
        assert_eq!(decide(&w, &decision(WatchVerdict::Done, ""), Since::default(), false), Action::Finish(WatchState::Done, None));
        // max_nudges 0: report only.
        let w = WatchStatus { settings: WatchSettings { max_nudges: 0, ..WatchSettings::default() }, ..watch() };
        assert_eq!(decide(&w, &decision(WatchVerdict::Drifting, ""), Since::default(), false), Action::Finish(WatchState::Stopped, Some(STOP_NUDGE_CAP)));
    }

    #[test]
    fn no_nudge_when_a_permission_request_appeared_or_the_user_took_over() {
        let w = WatchStatus { nudges_used: 5, ..watch() };
        for since in [Since { permission_pending: true, ..Since::default() }, Since { user_took_over: true, ..Since::default() }] {
            assert_eq!(decide(&watch(), &decision(WatchVerdict::Stuck, "go"), since, false), Action::Record);
            // Not even the cap fires: nothing would have been sent.
            assert_eq!(decide(&w, &decision(WatchVerdict::Stuck, "go"), since, false), Action::Record);
        }
    }

    #[test]
    fn notices() {
        let w = WatchStatus { nudges_used: 5, cost_usd: 0.2512, ..watch() };
        assert_eq!(finish_notice(WatchState::Done, None, &w, "All tests pass."), "Watchguard: the objective is met. All tests pass.");
        assert_eq!(finish_notice(WatchState::NeedsUser, None, &w, ""), "Watchguard: this session needs you.");
        assert_eq!(
            finish_notice(WatchState::Stopped, Some(STOP_NUDGE_CAP), &w, "Same error again."),
            "Watchguard stopped: it sent 5 of 5 nudges and the session is still not on track. Same error again."
        );
        assert_eq!(finish_notice(WatchState::Stopped, Some(STOP_BUDGET), &w, ""), "Watchguard stopped: its checks cost $0.251 of the $0.25 budget.");
    }
}
