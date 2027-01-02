//! Startup recovery of sessions that were running when the previous daemon stopped (crash,
//! handoff or shutdown).

use crate::converter::{ConvertCtx, MediaCache};
use crate::session::{META_CONTEXT, was_running};
use codado_core::{FinishReason, Message, Part, Role, Session, SessionId, SessionStatus, ToolOutput, ToolState, now_ms};
use codado_provider::ProviderRegistry;
use codado_provider::profile::ReasoningRoundtrip;
use codado_store::Store;
use serde_json::Value;

pub(crate) const RESTART_ABORT_NOTE: &str = "Tool call was aborted: the codado daemon restarted.";
/// Result of a call that never started because an earlier call of the same step was cut off.
pub(crate) const RESTART_NOT_EXECUTED_NOTE: &str = "Not executed: an earlier tool call in this step was cut off when the codado daemon restarted, and this call may depend on it. Check the current state, then call the tool again if it is still needed.";

/// A session whose turn should continue once the daemon is up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Continuation {
    pub id: SessionId,
    /// Append the "daemon restarted" note (something was cut off).
    pub note: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Fix {
    /// Indices of parts of the last message that changed.
    pub parts: Vec<u32>,
    pub header_changed: bool,
    /// Something in flight was cut off (aborted tool or unfinished response).
    pub cut_off: bool,
    /// The turn has more work: the model must see results, or no reply exists yet.
    pub continue_turn: bool,
}

/// Repairs the last message of an interrupted session in place (the last one that is not a
/// discarded answer: a `retry_turn` cut off before its first answer continues from its own
/// starting point).
///
/// Tool calls that were running or streaming are aborted (they may have had effects). Calls
/// that never started (pending or waiting for permission) are kept pending when `resume` is on
/// so the continuing turn runs them (re-asking for permission), unless an earlier call of the
/// step was cut off: they may depend on its effects, so they are not run blindly but aborted
/// too, and the model decides once it sees what happened. Without `resume` everything
/// unfinished is aborted.
pub(crate) fn fix_messages(messages: &mut [Message], resume: bool) -> Fix {
    let mut fix = Fix::default();
    let Some(last) = messages.iter_mut().rev().find(|m| !m.discarded) else { return fix };
    if last.role == Role::User {
        fix.continue_turn = true;
        return fix;
    }
    let unfinished = last.finish.is_none();
    let mut has_calls = false;
    let mut cut_before = false;
    for (i, part) in last.parts.iter_mut().enumerate() {
        let Part::ToolCall(tc) = part else { continue };
        has_calls = true;
        let note = match tc.state {
            ToolState::Completed | ToolState::Error | ToolState::Denied => None,
            ToolState::Aborted => {
                cut_before = true;
                None
            }
            ToolState::Pending | ToolState::AwaitingPermission => {
                if resume && !unfinished && !cut_before {
                    if tc.state == ToolState::AwaitingPermission {
                        tc.state = ToolState::Pending;
                        fix.parts.push(i as u32);
                    }
                    None
                } else if resume && cut_before {
                    Some(RESTART_NOT_EXECUTED_NOTE)
                } else {
                    Some(RESTART_ABORT_NOTE)
                }
            }
            ToolState::Streaming | ToolState::Running | ToolState::Unknown => {
                cut_before = true;
                Some(RESTART_ABORT_NOTE)
            }
        };
        if let Some(note) = note {
            let partial = tc.output.take().map(|o| o.content).filter(|c| !c.trim().is_empty());
            let content = match partial {
                Some(p) => format!("{p}\n\n{note}"),
                None => note.to_owned(),
            };
            tc.state = ToolState::Aborted;
            tc.output = Some(ToolOutput::error(content));
            tc.ended_at = Some(now_ms());
            fix.parts.push(i as u32);
            fix.cut_off = true;
        }
    }
    // A response stopped by the previous daemon's shutdown counts as cut off too (a user abort
    // leaves the session idle, so it never gets here).
    let stopped = last.finish == Some(FinishReason::Aborted);
    if unfinished {
        last.finish = Some(FinishReason::Aborted);
        fix.header_changed = true;
    }
    let aborted_call = last.parts.iter().any(|p| matches!(p, Part::ToolCall(tc) if tc.state == ToolState::Aborted));
    fix.cut_off |= unfinished || stopped || aborted_call;
    // A note after an answer without calls asked the model to go on (`Turn::go_on`).
    let asked_on = last.parts.iter().any(|p| matches!(p, Part::Note { .. }));
    fix.continue_turn = has_calls || unfinished || stopped || asked_on;
    fix
}

/// Fills in the usage of the answer a crash or hard kill cut off (the last message that is not a
/// discarded answer, when it is an assistant message that streamed something and has no usage):
/// the provider billed what it streamed, but its usage never arrived. The estimate (see
/// [`crate::turn::estimate_usage`]) is priced from the catalog and added to the session's totals.
/// Returns whether the message changed. `checkpoint`: the text of the session's compaction
/// checkpoint when it lives in a blob (the meta only names it).
pub(crate) fn estimate_cut_off(
    messages: &mut [Message],
    session: &mut Session,
    providers: &ProviderRegistry,
    context_base: (u64, u64),
    checkpoint: Option<String>,
) -> bool {
    let Some(mi) = messages.iter().rposition(|m| !m.discarded) else { return false };
    let m = &messages[mi];
    let streamed = m.parts.iter().any(|p| matches!(p, Part::Reasoning { .. } | Part::Text { .. } | Part::ToolCall(_)));
    if m.role != Role::Assistant || m.usage.is_some() || !streamed {
        return false;
    }
    let Some(model) = m.model.clone() else { return false };
    let info = providers.model_info(&model);
    let roundtrip = providers.get(&model.provider).map_or(ReasoningRoundtrip::Always, |p| p.reasoning_roundtrip());
    let tools_sent = info.as_ref().is_none_or(|i| i.supports_tools);
    let context = session.meta.get(META_CONTEXT).and_then(|c| c.get("text")).and_then(Value::as_str);
    let compaction = codado_core::protocol::CompactionState::from_meta(&session.meta).map(|mut c| {
        if c.checkpoint.trim().is_empty() {
            c.checkpoint = checkpoint.unwrap_or_else(|| crate::session::MISSING_CHECKPOINT.to_owned());
        }
        c
    });
    let cache = MediaCache::default();
    let ctx = ConvertCtx {
        model: &model,
        supports_images: false,
        images: crate::converter::Images::All,
        context,
        compaction: compaction.as_ref(),
        media: &cache,
    };
    let last_context = session.usage.last_context_tokens;
    let estimate = crate::turn::estimate_usage(messages, mi, last_context, context_base, tools_sent, &ctx, roundtrip);
    let Some(usage) = crate::turn::priced(Some(estimate), info.as_ref()) else { return false };
    session.usage.add(&usage, usage.cost_usd.unwrap_or(0.0));
    messages[mi].usage = Some(usage);
    true
}

/// Repairs every interrupted session in the store; returns the ones to continue and the total
/// number of sessions. `providers` and `context_base` price the answers a crash cut off (see
/// [`estimate_cut_off`]).
pub(crate) async fn recover(
    store: &Store,
    resume: bool,
    providers: &ProviderRegistry,
    context_base: (u64, u64),
) -> anyhow::Result<(Vec<Continuation>, usize)> {
    let mut out = Vec::new();
    let sessions = store.list_sessions().await?;
    let total = sessions.len();
    for mut session in sessions {
        if !was_running(session.status) {
            continue;
        }
        let mut messages = store.load_messages(&session.id).await?;
        let fix = fix_messages(&mut messages, resume);
        // Only an answer recovery closes itself was cut off before the daemon could count it (a
        // stop the daemon saw finished and counted the answer then).
        let estimated = fix.header_changed && {
            let checkpoint = match codado_core::protocol::CompactionState::from_meta(&session.meta).and_then(|c| c.checkpoint_blob) {
                Some(sha) => store.blobs().get(&sha).await.ok().map(|b| String::from_utf8_lossy(&b).into_owned()),
                None => None,
            };
            estimate_cut_off(&mut messages, &mut session, providers, context_base, checkpoint)
        };
        if let Some(last) = messages.iter().rev().find(|m| !m.discarded) {
            for &i in &fix.parts {
                if let Some(part) = last.parts.get(i as usize) {
                    store.upsert_part(&last.id, i, part).await?;
                }
            }
            if fix.header_changed || estimated {
                let header = Message { parts: Vec::new(), ..last.clone() };
                store.update_message_header(&header).await?;
            }
        }
        let has_work = fix.continue_turn || crate::session::has_pending_input(&session);
        session.status = match (has_work, resume) {
            (true, true) => SessionStatus::Running,
            (true, false) => SessionStatus::Interrupted,
            (false, _) => SessionStatus::Idle,
        };
        store.upsert_session(&session).await?;
        if has_work && resume {
            out.push(Continuation { id: session.id.clone(), note: fix.cut_off });
        }
        tracing::info!(session = %session.id, status = ?session.status, cut_off = fix.cut_off, "recovered interrupted session");
    }
    Ok((out, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::{MessageId, MessageOrigin, ToolCallPart};

    fn assistant(parts: Vec<Part>, finish: Option<FinishReason>) -> Message {
        Message {
            id: MessageId::new(),
            session_id: SessionId::from("ses_1"),
            seq: 1,
            role: Role::Assistant,
            origin: MessageOrigin::Assistant,
            created_at: 0,
            model: None,
            parts,
            usage: None,
            finish,
            error: None,
            finished_at: None,
            discarded: false,
            removed_at: None,
            client_msg_id: None,
        }
    }

    fn call(state: ToolState, out: Option<&str>) -> Part {
        Part::ToolCall(ToolCallPart {
            call_id: "c".into(),
            name: "shell".into(),
            input: "{}".into(),
            state,
            title: None,
            output: out.map(ToolOutput::ok),
            started_at: None,
            ended_at: None,
            extra: Value::Null,
        })
    }

    fn state(p: &Part) -> ToolState {
        match p {
            Part::ToolCall(tc) => tc.state,
            _ => panic!(),
        }
    }

    fn output(p: &Part) -> String {
        match p {
            Part::ToolCall(tc) => tc.output.as_ref().map(|o| o.content.clone()).unwrap_or_default(),
            _ => panic!(),
        }
    }

    #[test]
    fn a_retry_cut_off_before_its_answer_continues() {
        // retry_turn discarded the failed answer, then the daemon stopped before the new one.
        let user = Message { role: Role::User, origin: MessageOrigin::User, seq: 0, ..assistant(vec![], None) };
        let failed = Message { discarded: true, error: Some("HTTP 500".into()), ..assistant(vec![], Some(FinishReason::Error)) };
        let mut msgs = vec![user, failed.clone()];
        let fix = fix_messages(&mut msgs, true);
        assert!(fix.continue_turn, "the user message still waits for its answer");
        assert_eq!(msgs[1], failed, "the discarded answer is left as it is");
    }

    #[test]
    fn an_answer_asked_to_go_on_continues() {
        let said = Part::Text { text: "part one".into() };
        let note = Part::Note { text: "go on".into() };
        assert!(fix_messages(&mut [assistant(vec![said.clone(), note], Some(FinishReason::Length))], true).continue_turn);
        assert!(!fix_messages(&mut [assistant(vec![said], Some(FinishReason::Stop))], true).continue_turn);
    }

    #[test]
    fn calls_that_never_started_rerun() {
        let mut msgs = vec![assistant(
            vec![
                call(ToolState::Completed, Some("ok")),
                call(ToolState::AwaitingPermission, None),
                call(ToolState::Pending, None),
            ],
            Some(FinishReason::ToolCalls),
        )];
        let fix = fix_messages(&mut msgs, true);
        assert_eq!(fix.parts, vec![1]);
        assert!(!fix.cut_off && fix.continue_turn && !fix.header_changed);
        let p = &msgs[0].parts;
        assert_eq!([state(&p[0]), state(&p[1]), state(&p[2])], [ToolState::Completed, ToolState::Pending, ToolState::Pending]);
    }

    #[test]
    fn running_tools_abort_and_the_calls_after_them_do_not_run_blindly() {
        let mut msgs = vec![assistant(
            vec![
                call(ToolState::Completed, Some("ok")),
                call(ToolState::Running, Some("half")),
                call(ToolState::AwaitingPermission, None),
                call(ToolState::Pending, None),
            ],
            Some(FinishReason::ToolCalls),
        )];
        let fix = fix_messages(&mut msgs, true);
        assert_eq!(fix.parts, vec![1, 2, 3]);
        assert!(fix.cut_off && fix.continue_turn && !fix.header_changed);
        let p = &msgs[0].parts;
        assert_eq!([state(&p[0]), state(&p[1]), state(&p[2]), state(&p[3])], [
            ToolState::Completed,
            ToolState::Aborted,
            ToolState::Aborted,
            ToolState::Aborted
        ]);
        let cut = output(&p[1]);
        assert!(cut.starts_with("half") && cut.ends_with(RESTART_ABORT_NOTE), "{cut}");
        assert_eq!(output(&p[2]), RESTART_NOT_EXECUTED_NOTE);
        assert_eq!(output(&p[3]), RESTART_NOT_EXECUTED_NOTE);

        // A call cut off by the previous daemon itself (`stop --now`) counts the same.
        let mut msgs = vec![assistant(
            vec![call(ToolState::Aborted, Some("cancelled")), call(ToolState::Pending, None)],
            Some(FinishReason::ToolCalls),
        )];
        let fix = fix_messages(&mut msgs, true);
        assert_eq!(fix.parts, vec![1]);
        assert_eq!(state(&msgs[0].parts[1]), ToolState::Aborted);
        assert!(fix.cut_off && fix.continue_turn);
    }

    #[test]
    fn without_resume_everything_unfinished_aborts() {
        let mut msgs = vec![assistant(vec![call(ToolState::Pending, None)], Some(FinishReason::ToolCalls))];
        let fix = fix_messages(&mut msgs, false);
        assert_eq!(state(&msgs[0].parts[0]), ToolState::Aborted);
        assert!(fix.cut_off && fix.continue_turn);
    }

    #[test]
    fn unfinished_stream_is_closed() {
        let mut msgs = vec![assistant(vec![Part::Text { text: "partial".into() }, call(ToolState::Streaming, None)], None)];
        let fix = fix_messages(&mut msgs, true);
        assert_eq!(msgs[0].finish, Some(FinishReason::Aborted));
        assert_eq!(state(&msgs[0].parts[1]), ToolState::Aborted);
        assert!(fix.header_changed && fix.cut_off && fix.continue_turn);
        assert_eq!(msgs[0].parts[0], Part::Text { text: "partial".into() }, "partial text is kept");
    }

    #[test]
    fn a_cut_off_answer_gets_an_estimated_priced_usage() {
        use codado_core::{ModelRef, Usage, UsageTotals};
        let (providers, _) = ProviderRegistry::from_config(&codado_core::config::Config::default());
        let model = ModelRef::new("deepseek", "deepseek-flash");
        let pricing = providers.model_info(&model).and_then(|i| i.pricing).expect("the catalog prices deepseek-flash");
        let user = Message {
            role: Role::User,
            origin: MessageOrigin::User,
            seq: 0,
            parts: vec![Part::Text { text: "q".repeat(400) }],
            ..assistant(vec![], None)
        };
        let earlier = Message {
            model: Some(model.clone()),
            usage: Some(Usage { input_tokens: 20_000, output_tokens: 10, ..Usage::default() }),
            ..assistant(vec![Part::Text { text: "a".repeat(4_000) }], Some(FinishReason::Stop))
        };
        let next = Message { seq: 2, ..user.clone() };
        let cut = Message {
            seq: 3,
            model: Some(model.clone()),
            ..assistant(vec![Part::Reasoning { text: "r".repeat(44_641), duration_ms: None }, Part::Text { text: "t".repeat(801) }], None)
        };
        let mut msgs = vec![user, earlier, next, cut];
        let mut session = session_with_totals(UsageTotals { last_context_tokens: 20_000, requests: 1, cost_usd: 0.003, ..Default::default() });
        let fix = fix_messages(&mut msgs, true);
        assert!(fix.header_changed);
        assert!(estimate_cut_off(&mut msgs, &mut session, &providers, (797, 2_911), None));
        let u = msgs[3].usage.expect("estimated usage");
        assert!(u.estimated);
        assert_eq!((u.reasoning_tokens, u.output_tokens), (11_161, 11_361));
        assert_eq!(u.input_tokens, 20_000 + (4_000 + 400) / 4, "the measured context plus what came since");
        assert_eq!(u.cache_read_tokens, 20_000);
        let cost = u.cost_usd.expect("priced");
        assert!(cost > 0.0 && (cost - pricing.cost(&u)).abs() < 1e-12, "{u:?}");
        assert_eq!(session.usage.requests, 2);
        assert_eq!(session.usage.last_context_tokens, 20_000, "an estimate keeps the measured context");
        assert!((session.usage.cost_usd - (0.003 + cost)).abs() < 1e-12 && (session.usage.estimated_cost_usd - cost).abs() < 1e-12);

        // Nothing streamed, already counted, or not an answer: nothing to estimate.
        let mut empty = vec![Message { model: Some(model.clone()), ..assistant(vec![], Some(FinishReason::Aborted)) }];
        assert!(!estimate_cut_off(&mut empty, &mut session, &providers, (797, 2_911), None));
        assert!(!estimate_cut_off(&mut msgs, &mut session, &providers, (797, 2_911), None), "the usage is there now");
        assert_eq!(session.usage.requests, 2);
    }

    fn session_with_totals(usage: codado_core::UsageTotals) -> Session {
        Session {
            id: SessionId::from("ses_1"),
            title: "t".into(),
            cwd: ".".into(),
            model: codado_core::ModelRef::new("deepseek", "deepseek-flash"),
            effort: Default::default(),
            permission_mode: Default::default(),
            status: SessionStatus::Running,
            created_at: 0,
            updated_at: 0,
            parent_id: None,
            group_id: None,
            tags: Vec::new(),
            meta: Value::Null,
            usage,
            message_count: 4,
            queued: Vec::new(),
            todos: Vec::new(),
            last_user_at: None,
            archived_at: None,
        }
    }

    #[test]
    fn finished_answer_needs_nothing_and_user_last_continues() {
        let mut msgs = vec![assistant(vec![Part::Text { text: "done".into() }], Some(FinishReason::Stop))];
        assert_eq!(fix_messages(&mut msgs, true), Fix::default());
        let mut user = assistant(vec![Part::Text { text: "q".into() }], None);
        user.role = Role::User;
        let fix = fix_messages(&mut [user], true);
        assert!(fix.continue_turn && !fix.cut_off);
        assert_eq!(fix_messages(&mut [], true), Fix::default());
    }
}
