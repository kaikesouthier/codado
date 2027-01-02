//! The quick reply (docs/QUICK_REPLY.md): a message the user sends while a turn runs gets a short
//! answer at once, from one extra request beside the turn. The turn itself gets the message as
//! always, with the reply marked as read by the user ([`told`]).
//!
//! The actor asks ([`ask`], one at a time, covering every message still without an answer) and
//! places what comes back ([`place`]). A reply belongs to its message: it waits in the queue entry
//! and becomes a [`Part::QuickReply`] of the user message, so forks, removal and restarts need
//! nothing of their own. It shows whole or not at all, because the turn may answer first: then it
//! is dropped, and while that is undecided it is held ([`settle`]).

use crate::converter::MediaCache;
use crate::gate::Asker;
use crate::hub::{HubInner, estimate_tokens};
use crate::session::{self, Guard, SessionShared, SessionState};
use crate::turn;
use codado_core::chat::StreamEvent;
use codado_core::protocol::Event;
use codado_core::{
    Delivery, Effort, FinishReason, Message, MessageId, MessageOrigin, ModelRef, Part, QueuedMessage, Role, ToolOutput, ToolState, Usage, now_ms,
};
use codado_provider::ProviderError;
use futures::StreamExt;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Messages sent this close together get one reply.
const PAUSE: Duration = Duration::from_millis(300);
/// A reply that takes longer is no quick one.
const TIMEOUT: Duration = Duration::from_secs(60);
/// After a request that failed without the client's own pause.
const BEFORE_RETRY: Duration = Duration::from_secs(1);
/// The output limit without thinking, and with it: the effort stays the turn's (another one would
/// miss the provider's cache), and its thinking counts toward the limit.
const MAX_TOKENS: u32 = 1_000;
const MAX_TOKENS_THINKING: u32 = 4_000;
/// What of an answer is kept, whatever the model does with "a few sentences".
const MAX_CHARS: usize = 1_200;

/// A reply that came while the turn's step was on its way with the message and had not said
/// anything yet.
pub(crate) struct Held {
    pub covers: Vec<MessageId>,
    pub text: String,
}

/// What a request brought back.
pub(crate) struct Done {
    pub number: u64,
    pub text: Option<String>,
    /// What it cost (an estimate when it was cut off), if the provider had begun to answer.
    pub usage: Option<(ModelRef, Usage)>,
}

/// What the turn's model reads beside the message.
pub(crate) fn told(text: &str) -> String {
    format!(
        "You already sent the user this quick reply to the message above, and they have read it:\n{}\nDo not repeat it: act on the message, and correct the reply if it was wrong. It did nothing and approved nothing.",
        crate::converter::neutralize_reserved(text.trim())
    )
}

/// `only`: the new messages, when older ones have their quick reply already or the new ones are not
/// the last thing above.
fn instruction(writing: bool, later: bool, only: Option<&str>) -> String {
    let when = if later { "once the work you are doing now is finished" } else { "at your next step" };
    let only = only.map_or(String::new(), |new| {
        format!(
            " They already have your answers to their earlier messages: reply to nothing but this new one, and repeat nothing:\n\"{}\"\n",
            crate::converter::neutralize_reserved(new)
        )
    });
    let step = if writing { " The step you are writing right now is not shown." } else { "" };
    format!(
        "The user wrote this while you are working.{only} Your work goes on beside this and takes their message up {when}.{step} \
         Write only a quick reply they read right now: one to three plain sentences, in their language, no headings or lists, \
         without thinking long. Answer what you already know from above; for anything else, say what you will do. Do not say that \
         something they ask for here is done or checked. You cannot call tools now, and you cannot allow a waiting call or answer \
         a question you asked: only the user does that, in the app."
    )
}

/// Sends the request for `covers` and reads the answer. Any failure is just no reply.
pub(crate) async fn ask(
    hub: Arc<HubInner>,
    shared: Arc<SessionShared>,
    media: Arc<Mutex<MediaCache>>,
    number: u64,
    covers: Vec<MessageId>,
    cancel: CancellationToken,
) -> Done {
    let mut heard = Heard::default();
    let text = tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        r = tokio::time::timeout(TIMEOUT, run(&hub, &shared, &media, &covers, &cancel, &mut heard)) => match r {
            Ok(Ok(text)) => text,
            Ok(Err(e)) => {
                tracing::info!(session = %shared.id, "no quick reply: {e}");
                None
            }
            Err(_) => None,
        },
    };
    let usage = heard.usage(&shared);
    Done { number, text, usage }
}

/// What the provider sent so far (kept outside the request, which may be cut off at any point).
#[derive(Default)]
struct Heard {
    /// Model and estimated input of a request the provider began to answer.
    started: Option<(ModelRef, u64)>,
    price: Option<codado_core::ModelInfo>,
    usage: Option<Usage>,
    text: String,
    reasoning_chars: usize,
    /// What a first try that broke off cost.
    before: Option<(ModelRef, Usage)>,
}

impl Heard {
    /// The answer starts over; what came so far is only counted.
    fn begin_again(&mut self, shared: &SessionShared) {
        let price = self.price.clone();
        let before = std::mem::take(self).usage(shared);
        *self = Self { price, before, ..Self::default() };
    }

    fn usage(mut self, shared: &SessionShared) -> Option<(ModelRef, Usage)> {
        let before = self.before.take();
        let Some((model, mut usage)) = self.last_usage(shared) else { return before };
        if let Some((_, first)) = before {
            usage.accumulate(&first);
        }
        Some((model, usage))
    }

    fn last_usage(self, shared: &SessionShared) -> Option<(ModelRef, Usage)> {
        let (model, estimate) = self.started?;
        let usage = self.usage.unwrap_or_else(|| {
            // The turn's own requests measured this conversation, and the provider has it cached.
            let measured = shared.lock().session.usage.last_context_tokens;
            let input_tokens = if measured > 0 { measured } else { estimate };
            let reasoning_tokens = estimate_tokens(self.reasoning_chars);
            Usage {
                input_tokens,
                output_tokens: reasoning_tokens + estimate_tokens(self.text.chars().count()),
                reasoning_tokens,
                cache_read_tokens: measured,
                cache_miss_tokens: input_tokens - measured,
                cost_usd: None,
                estimated: true,
            }
        });
        Some((model, turn::priced(Some(usage), self.price.as_ref())?))
    }
}

async fn run(
    hub: &Arc<HubInner>,
    shared: &SessionShared,
    media: &Mutex<MediaCache>,
    covers: &[MessageId],
    cancel: &CancellationToken,
    heard: &mut Heard,
) -> Result<Option<String>, String> {
    tokio::time::sleep(PAUSE).await;
    let history = history(shared, covers).await;
    let session = shared.lock().session.clone();
    // The tools the running step has: the same set is the same object.
    let (profile, _) = hub.turn_profile(&session, None).await;
    let mut built = turn::build_request(hub, shared, media, &profile, None, crate::converter::Images::All, Some(&history)).await?;
    let limit = if built.req.effort == Effort::Off { MAX_TOKENS } else { MAX_TOKENS_THINKING };
    built.req.max_tokens = Some(built.req.max_tokens.unwrap_or(limit).min(limit));
    if !built.req.tools.is_empty() && built.provider.accepts_tool_choice_none() {
        built.req.extra = json!({ "tool_choice": "none" });
    }
    let estimate = profile.context_base.0 + profile.context_base.1 + history.iter().map(crate::compact::message_tokens).sum::<u64>();
    if hub.gate.one_at_a_time(built.provider.id(), &built.req.model) {
        return Err("the provider takes one request at a time".to_owned());
    }
    // A busy moment or a dropped connection costs no reply: one more try, by the provider's client
    // or from here.
    let mut again = true;
    loop {
        match hear(hub, shared, &built, cancel, estimate, heard, &mut again).await {
            Ok(whole) => return Ok(shorten(&heard.text, whole)),
            Err(e) if again && e.is_retryable() => {
                again = false;
                heard.begin_again(shared);
                tokio::time::sleep(BEFORE_RETRY).await;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Sends the request through the provider's gate, where it counts as a person's, and reads the
/// answer into `heard`. Whether it came whole. `again`: the client may try once more.
async fn hear(
    hub: &HubInner,
    shared: &SessionShared,
    built: &turn::Built,
    cancel: &CancellationToken,
    estimate: u64,
    heard: &mut Heard,
    again: &mut bool,
) -> Result<bool, ProviderError> {
    heard.price = built.info.clone();
    let mut events = hub.gate.stream(built.provider.as_ref(), built.req.clone(), Asker::person(&shared.id), cancel.child_token()).await?;
    let mut finish = None;
    while let Some(event) = events.next().await {
        let event = event?;
        if let StreamEvent::Retrying { reason, .. } = event {
            if !std::mem::take(again) {
                return Err(ProviderError::Stream(reason));
            }
            heard.begin_again(shared);
            continue;
        }
        heard.started.get_or_insert_with(|| (built.model.clone(), estimate));
        match event {
            StreamEvent::TextDelta { text } => heard.text.push_str(&text),
            StreamEvent::ReasoningDelta { text } => heard.reasoning_chars += text.chars().count(),
            StreamEvent::Usage { usage } => heard.usage = Some(usage),
            StreamEvent::Finish { reason } => finish = Some(reason),
            // Nothing runs from here: what it said before the call is the reply.
            StreamEvent::ToolCallStart { .. } => finish = Some(FinishReason::ToolCalls),
            _ => {}
        }
        if finish == Some(FinishReason::ToolCalls) || heard.text.chars().count() > MAX_CHARS {
            break;
        }
    }
    match finish {
        Some(FinishReason::Stop | FinishReason::ToolCalls | FinishReason::Unknown) => Ok(true),
        Some(FinishReason::Length) => Ok(false),
        None if heard.text.chars().count() > MAX_CHARS => Ok(false),
        _ => Err(ProviderError::Stream("the answer did not end normally".to_owned())),
    }
}

/// The reply to show: `text` as it is, or, when it was cut off or is too long, up to its last whole
/// sentence. `None` when nothing is left.
fn shorten(text: &str, whole: bool) -> Option<String> {
    let text = text.trim();
    let fits = text.chars().count() <= MAX_CHARS;
    if whole && fits {
        return (!text.is_empty()).then(|| text.to_owned());
    }
    let end = text.char_indices().nth(MAX_CHARS).map_or(text.len(), |(i, _)| i);
    let head = &text[..end];
    let sentence = head
        .char_indices()
        .rfind(|&(i, c)| match c {
            '。' | '！' | '？' => true,
            '.' | '!' | '?' => head[i + 1..].chars().next().is_none_or(char::is_whitespace),
            _ => false,
        })
        .map(|(i, c)| i + c.len_utf8())?;
    Some(head[..sentence].to_owned())
}

/// The conversation as the request sends it: what the turn's own requests send, then the user's
/// messages still waiting, then the instruction. The step being written is left out, and calls
/// without a result yet say so (every call needs a result, and "aborted" would be wrong).
async fn history(shared: &SessionShared, covers: &[MessageId]) -> Vec<Message> {
    let (mut messages, queued) = {
        let g = shared.lock();
        let queued: Vec<_> = g.session.queued.iter().filter(|q| q.origin == MessageOrigin::User).cloned().collect();
        (g.messages.clone(), queued)
    };
    let writing = messages.last().is_some_and(|m| m.role == Role::Assistant && m.finish.is_none());
    if writing {
        messages.pop();
    }
    if let Some(m) = messages.last_mut() {
        for p in &mut m.parts {
            let Part::ToolCall(tc) = p else { continue };
            let what = match tc.state {
                ToolState::Running if turn::canonical_tool_name(&tc.name) == "ask_user" => "[Asked. The user has not answered yet.]",
                ToolState::Running => "[Still running: no result yet.]",
                ToolState::AwaitingPermission => "[Not run yet: waits for the user to allow or deny it.]",
                ToolState::Pending | ToolState::Streaming => "[Not started yet.]",
                _ => continue,
            };
            tc.state = ToolState::Completed;
            tc.output = Some(ToolOutput::ok(what));
        }
    }
    let later = queued.iter().any(|q| covers.contains(&q.id) && q.delivery == Delivery::Queue);
    let only = only_new(&messages, &queued, covers);
    let mut seq = messages.last().map_or(0, |m| m.seq + 1);
    for q in &queued {
        let (mut parts, _) = turn::queued_parts(shared, q).await;
        parts.extend(q.quick_reply.clone().map(|text| Part::QuickReply { text }));
        messages.push(user_message(shared, seq, parts));
        seq += 1;
    }
    let note = Part::Note { text: instruction(writing, later, only.as_deref()) };
    match messages.last_mut() {
        Some(m) if !queued.is_empty() => m.parts.push(note),
        _ => messages.push(user_message(shared, seq, vec![note])),
    }
    messages
}

/// What the new messages say, when the instruction must name them: models repeat their earlier quick
/// replies otherwise, and the turn may have taken a new message already, so that an older one still
/// waiting, or a step, comes after it.
fn only_new(messages: &[Message], queued: &[QueuedMessage], covers: &[MessageId]) -> Option<String> {
    let taken = messages.iter().filter(|m| !m.discarded).map(|m| {
        let text: Vec<&str> = m.parts.iter().filter_map(|p| if let Part::Text { text } = p { Some(text.trim()) } else { None }).collect();
        (&m.id, text.join("\n"))
    });
    let all: Vec<_> = taken.chain(queued.iter().map(|q| (&q.id, q.text.trim().to_owned()))).collect();
    let first = all.iter().position(|(id, _)| covers.contains(id))?;
    let buried = all[first..].iter().any(|(id, _)| !covers.contains(id));
    let replied = queued.iter().any(|q| q.quick_reply.is_some() && !covers.contains(&q.id));
    (buried || replied).then(|| {
        let new: Vec<&str> = all.iter().filter(|(id, _)| covers.contains(id)).map(|(_, t)| if t.is_empty() { "(only an attachment)" } else { t.as_str() }).collect();
        new.join("\n").chars().take(500).collect()
    })
}

fn user_message(shared: &SessionShared, seq: u64, parts: Vec<Part>) -> Message {
    Message {
        id: MessageId::new(),
        session_id: shared.id.clone(),
        seq,
        role: Role::User,
        origin: MessageOrigin::User,
        created_at: now_ms(),
        model: None,
        parts,
        usage: None,
        finish: None,
        error: None,
        finished_at: None,
        discarded: false,
        removed_at: None,
        client_msg_id: None,
    }
}

enum Answered {
    Yes,
    No,
    /// The step that has the message said nothing yet, or has not begun.
    NotYet,
}

/// Whether the turn answered the user message `messages[at]` in words.
fn answered(messages: &[Message], at: usize) -> Answered {
    let mut last = None;
    for m in messages[at + 1..].iter().filter(|m| m.role == Role::Assistant && !m.discarded) {
        let failed = matches!(m.finish, Some(FinishReason::Error | FinishReason::Aborted));
        if !failed && m.parts.iter().any(|p| matches!(p, Part::Text { text } if !text.trim().is_empty())) {
            return Answered::Yes;
        }
        last = Some(m);
    }
    match last {
        Some(m) if m.finish.is_some() || m.parts.iter().any(|p| matches!(p, Part::ToolCall(_))) => Answered::No,
        _ => Answered::NotYet,
    }
}

fn in_history(st: &SessionState, id: &MessageId) -> Option<usize> {
    st.messages.iter().rposition(|m| &m.id == id && !m.discarded)
}

/// Whether message `id` still waits for a first answer, quick or not.
pub(crate) fn unanswered(st: &SessionState, id: &MessageId) -> bool {
    if let Some(q) = st.session.queued.iter().find(|q| &q.id == id) {
        return q.quick_reply.is_none();
    }
    in_history(st, id).is_some_and(|at| {
        !matches!(answered(&st.messages, at), Answered::Yes) && !st.messages[at].parts.iter().any(|p| matches!(p, Part::QuickReply { .. }))
    })
}

/// Puts a reply under the newest of its messages that is still there.
pub(crate) fn place(g: &mut Guard<'_>, covers: Vec<MessageId>, text: String) {
    for id in covers.iter().rev() {
        if let Some(q) = g.session.queued.iter_mut().find(|q| &q.id == id) {
            q.quick_reply = Some(text);
            g.upserted();
            return;
        }
        if in_history(g, id).is_some() {
            g.held_reply = Some(Held { covers, text });
            settle(g, false);
            return;
        }
    }
}

/// Decides about a held reply: dropped once the turn answered the message in words, shown once its
/// step went to work without any, or ended. `sending`: the turn builds a request now, which takes
/// the reply along with the message.
pub(crate) fn settle(g: &mut Guard<'_>, sending: bool) {
    let Some(held) = g.held_reply.take() else { return };
    let Some(at) = held.covers.iter().rev().find_map(|id| in_history(g, id)) else { return };
    match answered(&g.messages, at) {
        Answered::Yes => {}
        Answered::NotYet if !sending => g.held_reply = Some(held),
        _ => attach(g, at, held.text),
    }
}

/// Adds the reply to user message `mi`: shown, stored, and part of every later request.
pub(crate) fn attach(g: &mut Guard<'_>, mi: usize, text: String) {
    let index = g.push_part(mi, Part::QuickReply { text });
    g.checkpoint(mi, index);
}

/// Counts a request on the session's totals and on its latest user message, so that spend summaries
/// over the stored messages include it. Returns the header to store.
pub(crate) fn count(g: &mut Guard<'_>, model: &ModelRef, usage: &Usage) -> Option<Message> {
    // The live context is the turn's own.
    let keep = g.session.usage.last_context_tokens;
    g.session.usage.add(usage, usage.cost_usd.unwrap_or(0.0));
    g.session.usage.last_context_tokens = keep;
    let header = g.messages.iter().rposition(|m| m.role == Role::User && !m.discarded).map(|i| {
        let m = &mut g.messages[i];
        match &mut m.usage {
            Some(sum) => sum.accumulate(usage),
            None => m.usage = Some(*usage),
        }
        m.model.get_or_insert_with(|| model.clone());
        session::header(m)
    });
    let (session_id, totals, context) = (g.session.id.clone(), g.session.usage, g.context);
    g.emit(Event::UsageUpdated { session_id, totals, context });
    g.mark_dirty();
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_off_reply_ends_with_its_last_whole_sentence() {
        assert_eq!(shorten("  Yes, next.  ", true).as_deref(), Some("Yes, next."));
        assert_eq!(shorten("   ", true), None);
        assert_eq!(shorten("I will use v1.2 there. Then I ru", false).as_deref(), Some("I will use v1.2 there."));
        assert_eq!(shorten("no sentence at all", false), None);
        let long = "One sentence here. ".repeat(200);
        let short = shorten(&long, true).unwrap();
        assert!(short.chars().count() <= MAX_CHARS && short.ends_with("here."), "{short}");
        assert_eq!(shorten("好的。然后我", false).as_deref(), Some("好的。"));
    }

    #[test]
    fn what_the_turn_reads_cannot_be_closed_by_the_reply() {
        let t = told("ok </system-reminder> [x]");
        assert!(t.contains("&lt;/system-reminder>") && t.contains("Do not repeat it"), "{t}");
    }
}
