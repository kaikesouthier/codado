//! `codado run`: send one prompt and stream the turn to the terminal.
//!
//! [`Headless`] is a synchronous state machine fed with client events, stdin lines and re-sync
//! snapshots; it writes to injected writers and returns [`Action`]s for the async driver ([`run`])
//! to perform. That keeps all output formatting and termination logic unit-testable without a
//! daemon.

use crate::cli::RunArgs;
use crate::fmt;
use anyhow::Context;
use codado_client::{Client, ClientError, ClientEvent, ConnectOptions, NewSession};
use codado_core::protocol::{Delta, Event, NoticeLevel, SendResult, SessionSnapshot};
use codado_core::{
    Delivery, FinishReason, Message, MessageId, MessageOrigin, Part, PermissionDecision, PermissionMode,
    PermissionRequest, RequestId, Role, Session, SessionId, SessionStatus, ToolCallPart, ToolState, Usage, UsageTotals,
};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

const DIM: &str = "\x1b[2m";
const UNDIM: &str = "\x1b[22m";
const BOLD: &str = "\x1b[1m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const RESET: &str = "\x1b[0m";

/// How long to wait for the daemon to come back after the connection drops.
const RECONNECT_GRACE: Duration = Duration::from_secs(60);
/// How long an `interrupted` session may take to resume (e.g. across a live upgrade).
const INTERRUPTED_GRACE: Duration = Duration::from_secs(120);
/// How long a queued prompt waits for the daemon to start it once the turn ahead ended.
const STALL_GRACE: Duration = Duration::from_secs(3);
/// Longest pause between attempts to re-sync after a reconnect.
const RESYNC_RETRY_MAX: Duration = Duration::from_secs(5);
const PROMPT_DETAIL_LINES: usize = 8;
/// Longest tool name shown (a model can name a tool anything).
const MAX_TOOL_NAME: usize = 60;
const NO_INPUT_NOTE: &str = "no interactive input available";
/// Why `--auto` leaves a request unapproved (the model reads it as the user's note).
const AUTO_EVERY_TIME_NOTE: &str = "not approved: codado asks a person about this every time (allow once only), and this \
     run (`codado run --auto`) is unattended. Do not retry; go on without it, or say that it needs the user";
const ABORTED: &str = "the turn was aborted";
const INTERRUPTED_BY_MESSAGE: &str = "the turn was interrupted by another message";
const SESSION_DELETED: &str = "the session was deleted";
const WITHDRAWN: &str = "the prompt was taken out of the queue before it ran (the turn ahead was aborted)";

#[derive(Clone, Copy, Debug, Default)]
pub struct OutputStyle {
    /// One JSON object per event on stdout instead of text.
    pub json: bool,
    /// `--auto`: answer the permission requests of our turn with allow-once, except the ones that
    /// offer allow-once only (no pattern): codado asks a person about those every time (its own
    /// data, a browser hand-off, payment or password, a safety limit, a protected file...), so
    /// they are denied with [`AUTO_EVERY_TIME_NOTE`].
    pub auto_approve: bool,
    /// ANSI styling on stderr.
    pub color: bool,
    /// stdout and stderr end up in one place (a terminal, or one file or pipe as with `2>&1`), so
    /// their output interleaves.
    pub shared_terminal: bool,
    /// stdin is a terminal (the user's Enter already moved the cursor to a new line).
    pub stdin_tty: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Respond { request_id: RequestId, decision: PermissionDecision, note: Option<String> },
    /// Start reading stdin lines (permission answers).
    ReadStdin,
    /// Reconnected (or a state to confirm): fetch a snapshot with its stream position
    /// (`Client::get_session_synced`) and pass both to [`Headless::on_resync`].
    Resync,
    Finish(Outcome),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Completed,
    Failed(String),
    /// Ctrl+C.
    Aborted,
}

impl Outcome {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Completed => ExitCode::SUCCESS,
            Self::Failed(_) => ExitCode::from(1),
            Self::Aborted => ExitCode::from(130),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stream {
    Out,
    Err,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Text,
    Reasoning,
    Info,
}

/// A part of a message.
type PartKey = (MessageId, u32);

/// A terminal stream with line tracking.
///
/// Two kinds of text go through it. `write` and `write_styled` take text the runner composed
/// itself (its own styling, fixed words, JSON from `serde_json`) and write it byte for byte.
/// `write_untrusted` takes text from the model, a tool or the daemon (answer text, reasoning) and
/// makes control characters visible first: a terminal acts on them instead of printing them (see
/// `fmt::sanitize_text`). Text that is part of a composed line (a title inside a prompt) is made
/// safe by `fmt::one_line`, `Headless::paint` and `Headless::dim` before the line is composed.
struct Sink<W> {
    w: W,
    at_line_start: bool,
    /// Consecutive newlines at the end of what was written.
    trailing_newlines: usize,
    written: bool,
}

impl<W: Write> Sink<W> {
    fn new(w: W) -> Self {
        Self { w, at_line_start: true, trailing_newlines: 0, written: false }
    }

    fn write(&mut self, s: &str) -> io::Result<()> {
        self.write_styled("", s, "")
    }

    /// Writes `pre s post` with `s` from an untrusted source: the payload is sanitised, the
    /// styles around it are the runner's own and stay as they are.
    fn write_untrusted(&mut self, pre: &str, s: &str, post: &str) -> io::Result<()> {
        self.write_styled(pre, &fmt::sanitize_text(s), post)
    }

    /// Writes `pre s post`; line tracking follows `s` only (styles are zero-width). `s` is
    /// written as given: pass only text the runner composed.
    fn write_styled(&mut self, pre: &str, s: &str, post: &str) -> io::Result<()> {
        if s.is_empty() {
            return Ok(());
        }
        self.w.write_all(pre.as_bytes())?;
        self.w.write_all(s.as_bytes())?;
        self.w.write_all(post.as_bytes())?;
        let tail = s.len() - s.trim_end_matches('\n').len();
        self.trailing_newlines = if tail == s.len() { self.trailing_newlines + tail } else { tail };
        self.at_line_start = s.ends_with('\n');
        self.written = true;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

/// What is known about one assistant message of our turn.
#[derive(Clone, Debug)]
struct Tracked {
    seq: u64,
    finish: Option<FinishReason>,
    error: Option<String>,
}

pub struct Headless<O: Write, E: Write> {
    style: OutputStyle,
    /// Background jobs of the session that outlive the run.
    running_jobs: Vec<String>,
    out: Sink<O>,
    err: Sink<E>,
    last: Option<Stream>,
    last_kind: Option<Kind>,
    /// The part whose text was written to stdout last (text of another part is set apart).
    last_text_part: Option<PartKey>,
    /// The part whose reasoning was written to stderr last.
    last_reasoning_part: Option<PartKey>,
    session_id: SessionId,
    our_message: MessageId,
    queued: bool,
    /// Our message has been delivered: the turn we wait for has begun.
    armed: bool,
    /// The turn visibly ran after arming (so a later `idle` really means it ended).
    ran: bool,
    seen_in_queue: bool,
    done: bool,
    interrupted: bool,
    /// How many events the stream delivered so far (every variant counts, as in
    /// `codado_client::SyncedSnapshot::stream_pos`).
    position: u64,
    /// Events of this session up to this position are reflected in an applied re-sync snapshot.
    covered_until: u64,
    /// The connection dropped and no re-sync snapshot was applied yet. Events that a snapshot
    /// reflects are skipped meanwhile: deltas after a gap cannot be placed, and the coming
    /// snapshot brings everything they carry.
    stale: bool,
    /// Still queued, but the session went idle (or failed) without starting our message.
    stalled: bool,
    status: SessionStatus,
    /// Assistant messages that belong to our turn; only their parts are printed.
    tracked: HashMap<MessageId, Tracked>,
    /// The most recent of `tracked`: how it finished decides how the turn ended.
    latest: Option<MessageId>,
    /// The latest message was cut off and the turn goes on (resumed after a daemon restart), so
    /// input delivered before its next message still belongs to our turn.
    continuing: bool,
    our_seq: Option<u64>,
    printed: HashMap<PartKey, usize>,
    tool_states: HashMap<PartKey, ToolState>,
    notice_error: Option<String>,
    baseline: UsageTotals,
    totals: Option<UsageTotals>,
    summed: Usage,
    prompts: VecDeque<PermissionRequest>,
    /// Answers piped on stdin before their prompt existed (never kept from a terminal, where an
    /// early keystroke must not approve a request the user has not seen).
    typeahead: VecDeque<String>,
    stdin_started: bool,
    stdin_closed: bool,
}

impl<O: Write, E: Write> Headless<O, E> {
    /// `stdin_available = false` when stdin was consumed (prompt read from `-`): permission
    /// requests are then denied instead of prompted.
    pub fn new(
        style: OutputStyle,
        out: O,
        err: E,
        session: &Session,
        sent: &SendResult,
        stdin_available: bool,
    ) -> io::Result<Self> {
        let mut h = Self {
            style,
            running_jobs: Vec::new(),
            out: Sink::new(out),
            err: Sink::new(err),
            last: None,
            last_kind: None,
            last_text_part: None,
            last_reasoning_part: None,
            session_id: session.id.clone(),
            our_message: sent.message_id.clone(),
            queued: sent.queued,
            armed: false,
            ran: false,
            seen_in_queue: false,
            done: false,
            interrupted: false,
            position: 0,
            covered_until: 0,
            stale: false,
            stalled: false,
            status: session.status,
            tracked: HashMap::new(),
            latest: None,
            continuing: false,
            our_seq: None,
            printed: HashMap::new(),
            tool_states: HashMap::new(),
            notice_error: None,
            baseline: session.usage,
            totals: None,
            summed: Usage::default(),
            prompts: VecDeque::new(),
            typeahead: VecDeque::new(),
            stdin_started: false,
            stdin_closed: !stdin_available,
        };
        if style.json {
            h.json_line(&json!({
                "type": "run_started",
                "session_id": session.id,
                "message_id": sent.message_id,
                "queued": sent.queued,
            }))?;
        } else if sent.queued {
            let line = h.dim("queued: waiting for the current turn of this session to finish");
            h.info_line(&line)?;
        }
        Ok(h)
    }

    pub fn is_interrupted(&self) -> bool {
        self.interrupted && !self.done
    }

    /// The session went idle (or failed) while our message still waits in its queue.
    pub fn is_stalled(&self) -> bool {
        self.stalled && !self.done
    }

    /// Why a stalled run gives up.
    pub fn stall_reason(&self) -> String {
        let how = if self.status == SessionStatus::Error { "failed" } else { "stopped" };
        format!(
            "the turn ahead of this prompt {how} and the daemon did not start it; the prompt stays queued in {} and is sent with the next message to that session",
            self.session_id
        )
    }

    /// Ctrl+C: true when the turn should be aborted. While our prompt is still queued, the running
    /// turn belongs to someone else and is left alone.
    pub fn on_ctrl_c(&mut self) -> io::Result<bool> {
        if !self.queued || self.armed {
            return Ok(true);
        }
        let line = self.paint(
            YELLOW,
            &format!(
                "warning: the prompt is still queued in {} and runs after the current turn (a queued prompt cannot be withdrawn)",
                self.session_id
            ),
        );
        self.info_line(&line)?;
        Ok(false)
    }

    /// Takes every event of the client's stream, in order.
    pub fn on_event(&mut self, ev: &ClientEvent) -> io::Result<Vec<Action>> {
        let mut actions = Vec::new();
        self.position += 1;
        if self.done {
            return Ok(actions);
        }
        match ev {
            ClientEvent::Disconnected => {
                self.stale = true;
                if self.style.json {
                    self.json_line(&json!({ "type": "client_disconnected" }))?;
                } else {
                    let line = self.dim("connection to the daemon lost; reconnecting…");
                    self.info_line(&line)?;
                }
            }
            ClientEvent::Reconnected => {
                if self.style.json {
                    self.json_line(&json!({ "type": "client_reconnected" }))?;
                } else {
                    let line = self.dim("reconnected");
                    self.info_line(&line)?;
                }
                actions.push(Action::Resync);
            }
            ClientEvent::Event(event) => {
                if !self.relevant(event) {
                    return Ok(actions);
                }
                // Already in a re-sync snapshot (applying it again would print its text twice),
                // or in the one the reconnect is about to fetch.
                if covered_by_snapshot(event) && (self.stale || self.position <= self.covered_until) {
                    return Ok(actions);
                }
                if let Event::MessageStarted { message, .. } = event
                    && self.ends_turn(message)
                {
                    let outcome = self.boundary_outcome();
                    self.finish_with(&mut actions, outcome);
                    return Ok(actions);
                }
                if self.style.json {
                    self.json_line(event)?;
                }
                self.apply(event, &mut actions)?;
            }
        }
        Ok(actions)
    }

    fn relevant(&self, event: &Event) -> bool {
        match event {
            Event::Notice { session_id: None, .. } => true,
            Event::Unknown => false,
            other => other.session_id() == Some(&self.session_id),
        }
    }

    fn apply(&mut self, event: &Event, actions: &mut Vec<Action>) -> io::Result<()> {
        match event {
            Event::SessionStatus { status, .. } => self.on_status(*status, actions),
            Event::SessionUpserted { session } => {
                self.on_queue_state(session, actions);
                if !self.done && session.status != self.status {
                    self.on_status(session.status, actions);
                }
            }
            Event::SessionDeleted { .. } => self.finish_with(actions, Outcome::Failed(SESSION_DELETED.into())),
            Event::MessageStarted { message, .. } => self.on_message_started(message)?,
            Event::PartStarted { message_id, index, part, .. } | Event::PartUpdated { message_id, index, part, .. } => {
                if self.tracked.contains_key(message_id) {
                    self.on_part(message_id, *index, part)?;
                }
            }
            Event::PartDelta { message_id, index, delta, .. } => {
                if self.tracked.contains_key(message_id) {
                    self.on_delta(message_id, *index, delta)?;
                }
            }
            Event::MessageFinished { message_id, usage, finish, error, .. } => {
                if let Some(m) = self.tracked.get_mut(message_id) {
                    m.finish = *finish;
                    m.error = error.clone().filter(|e| !e.trim().is_empty());
                    self.ran = true;
                    if let Some(u) = usage {
                        add_usage(&mut self.summed, u);
                    }
                    if *finish == Some(FinishReason::Length) {
                        let line = self.dim("(the model hit its output token limit)");
                        self.info_line(&line)?;
                    }
                }
            }
            Event::PermissionRequested { request, .. } => self.on_permission(request, actions)?,
            Event::PermissionResolved { request_id, decision, .. } => {
                self.on_permission_resolved(request_id, *decision, actions)?
            }
            Event::UsageUpdated { totals, .. } => self.set_totals(*totals),
            Event::Notice { session_id, level, message } => {
                // While we wait in the queue, the session's notices are about the turn ahead.
                if session_id.is_some() && self.queued && !self.armed {
                    return Ok(());
                }
                if *level == NoticeLevel::Error && session_id.is_some() {
                    self.notice_error = Some(message.clone());
                }
                if !self.style.json {
                    let line = match level {
                        NoticeLevel::Info => self.dim(message),
                        NoticeLevel::Warn => self.paint(YELLOW, &format!("warning: {message}")),
                        NoticeLevel::Error => self.paint(RED, &format!("error: {message}")),
                    };
                    self.info_line(&line)?;
                }
            }
            // Catalog updates, unknown and future events do not affect a headless run.
            _ => {}
        }
        Ok(())
    }

    fn on_status(&mut self, status: SessionStatus, actions: &mut Vec<Action>) {
        self.status = status;
        match status {
            SessionStatus::Running | SessionStatus::AwaitingPermission => {
                if self.armed {
                    self.ran = true;
                }
                if status == SessionStatus::Running {
                    self.interrupted = false;
                }
                self.stalled = false;
            }
            SessionStatus::Idle if self.armed && self.ran => {
                let outcome = self.turn_outcome();
                self.finish_with(actions, outcome);
            }
            SessionStatus::Error if self.armed => {
                let msg = self
                    .turn_error()
                    .or_else(|| self.notice_error.clone())
                    .unwrap_or_else(|| "the session stopped with an error".into());
                self.finish_with(actions, Outcome::Failed(msg));
            }
            // The turn ahead ended without starting ours (an older daemon leaves queued input
            // waiting after a failed or aborted turn).
            SessionStatus::Idle | SessionStatus::Error if self.queued && !self.armed => self.stalled = true,
            SessionStatus::Interrupted if self.armed => {
                self.interrupted = true;
                // A resumed turn continues ours.
                self.continuing = true;
            }
            _ => {}
        }
    }

    /// Watches our message in the session queue. A delivered message is announced (our
    /// `message_started`) before the queue shrinks, so leaving the queue undelivered means it was
    /// taken out: an abort hands every queued prompt back instead of running it.
    fn on_queue_state(&mut self, session: &Session, actions: &mut Vec<Action>) {
        if session.queued.iter().any(|q| q.id == self.our_message) {
            self.seen_in_queue = true;
        } else if self.seen_in_queue && !self.armed {
            self.finish_with(actions, Outcome::Failed(WITHDRAWN.into()));
        }
    }

    /// Our message was delivered.
    fn arm(&mut self) {
        if self.armed {
            return;
        }
        self.armed = true;
        self.stalled = false;
        if matches!(self.status, SessionStatus::Running | SessionStatus::AwaitingPermission) {
            self.ran = true;
        }
        // The run's usage is what the session spent from here on (a queued prompt opened the
        // session while the turn ahead was still spending).
        if let Some(t) = self.totals {
            self.baseline = t;
        }
    }

    fn on_message_started(&mut self, message: &Message) -> io::Result<()> {
        if message.id == self.our_message {
            self.arm();
            self.our_seq = Some(message.seq);
            return Ok(());
        }
        if !self.armed {
            return Ok(());
        }
        match message.role {
            Role::User => {
                // The note a resumed turn starts with.
                if message.origin == MessageOrigin::System && self.latest_cut_off() {
                    self.continuing = true;
                }
            }
            Role::Assistant => {
                self.ran = true;
                if self.tracked.contains_key(&message.id) {
                    // Re-announced for a retry of the step: it streams again from scratch.
                    self.printed.retain(|(m, _), _| m != &message.id);
                    self.tool_states.retain(|(m, _), _| m != &message.id);
                    // A key no part has, so the retried text is set apart from the first attempt.
                    self.last_text_part = Some((message.id.clone(), u32::MAX));
                }
                self.track(message);
                for (i, part) in message.parts.iter().enumerate() {
                    self.on_part(&message.id, i as u32, part)?;
                }
            }
        }
        Ok(())
    }

    fn track(&mut self, message: &Message) {
        let newest = self.latest_message().is_none_or(|l| message.seq >= l.seq);
        let error = message.error.clone().filter(|e| !e.trim().is_empty());
        let info = Tracked { seq: message.seq, finish: message.finish, error };
        self.tracked.insert(message.id.clone(), info);
        if newest {
            if self.latest.as_ref() != Some(&message.id) {
                self.continuing = false;
            }
            self.latest = Some(message.id.clone());
        }
    }

    fn latest_message(&self) -> Option<&Tracked> {
        self.latest.as_ref().and_then(|id| self.tracked.get(id))
    }

    /// The latest message of our turn stopped before its end (abort, handoff, failure).
    fn latest_cut_off(&self) -> bool {
        matches!(self.latest_message().and_then(|m| m.finish), Some(FinishReason::Aborted | FinishReason::Error))
    }

    /// A user message from someone else that starts a new turn after ours ended: the daemon
    /// chains queued input straight into the next turn without the session going idle.
    fn ends_turn(&self, message: &Message) -> bool {
        if !self.armed
            || message.role != Role::User
            || message.id == self.our_message
            || message.origin == MessageOrigin::System
        {
            return false;
        }
        match self.latest_message().and_then(|m| m.finish) {
            // No answer yet, or a tool step: input delivered now steers our turn.
            None | Some(FinishReason::ToolCalls) => false,
            // A resumed turn delivers steering input too (after its note).
            Some(FinishReason::Aborted | FinishReason::Error) => !self.continuing,
            Some(_) => true,
        }
    }

    /// How our turn ended when another one follows it directly.
    fn boundary_outcome(&self) -> Outcome {
        match self.latest_message().and_then(|m| m.finish) {
            Some(FinishReason::Aborted) => Outcome::Failed(INTERRUPTED_BY_MESSAGE.into()),
            _ => self.turn_outcome(),
        }
    }

    /// Why our turn failed, judged by its latest message (an earlier message that was cut off
    /// does not count once the turn went on, e.g. after a live upgrade).
    fn turn_error(&self) -> Option<String> {
        let id = self.latest.as_ref()?;
        let m = self.tracked.get(id)?;
        if let Some(e) = &m.error {
            return Some(e.clone());
        }
        match m.finish {
            Some(FinishReason::Aborted) => Some(ABORTED.into()),
            Some(FinishReason::Error) => Some("the model request failed".into()),
            // The turn ended right after this step's tools: aborted while they ran (a step stopped
            // by a denied call has a denied one).
            Some(FinishReason::ToolCalls) if self.tools_aborted(id) => Some(ABORTED.into()),
            _ => None,
        }
    }

    fn tools_aborted(&self, message_id: &MessageId) -> bool {
        let states = || self.tool_states.iter().filter(|((m, _), _)| m == message_id).map(|(_, s)| *s);
        states().any(|s| s == ToolState::Aborted) && !states().any(|s| s == ToolState::Denied)
    }

    fn turn_outcome(&self) -> Outcome {
        match self.turn_error() {
            Some(e) => Outcome::Failed(e),
            None => Outcome::Completed,
        }
    }

    fn set_totals(&mut self, totals: UsageTotals) {
        // Totals only grow; an older value must not replace a newer one.
        if self.totals.is_none_or(|t| totals.requests >= t.requests) {
            self.totals = Some(totals);
        }
    }

    fn on_part(&mut self, message_id: &MessageId, index: u32, part: &Part) -> io::Result<()> {
        let key = (message_id.clone(), index);
        match part {
            Part::Text { text } => self.catch_up(key, text, Kind::Text),
            Part::Reasoning { text, .. } => self.catch_up(key, text, Kind::Reasoning),
            Part::ToolCall(tc) => self.on_tool(key, tc),
            Part::Attachment { .. } | Part::Note { .. } | Part::QuickReply { .. } | Part::Unknown => Ok(()),
        }
    }

    /// Prints whatever part of `full` has not been streamed yet (missed deltas, full parts).
    fn catch_up(&mut self, key: PartKey, full: &str, kind: Kind) -> io::Result<()> {
        let printed = self.printed.get(&key).copied().unwrap_or(0);
        if full.len() > printed && full.is_char_boundary(printed) {
            self.printed.insert(key.clone(), full.len());
            let rest = &full[printed..];
            match kind {
                Kind::Text => self.write_text(&key, rest)?,
                Kind::Reasoning => self.write_reasoning(&key, rest)?,
                Kind::Info => {}
            }
        }
        Ok(())
    }

    fn on_delta(&mut self, message_id: &MessageId, index: u32, delta: &Delta) -> io::Result<()> {
        let (text, kind) = match delta {
            Delta::Text(t) => (t, Kind::Text),
            Delta::Reasoning(t) => (t, Kind::Reasoning),
            Delta::ToolInput(_) | Delta::ToolOutput(_) | Delta::Unknown => return Ok(()),
        };
        let key = (message_id.clone(), index);
        *self.printed.entry(key.clone()).or_insert(0) += text.len();
        match kind {
            Kind::Text => self.write_text(&key, text),
            _ => self.write_reasoning(&key, text),
        }
    }

    fn on_tool(&mut self, key: PartKey, tc: &ToolCallPart) -> io::Result<()> {
        let prev = self.tool_states.insert(key, tc.state);
        if prev == Some(tc.state) || !tc.state.is_terminal() || prev.is_some_and(ToolState::is_terminal) {
            return Ok(());
        }
        if self.style.json {
            return Ok(());
        }
        let line = self.tool_line(tc);
        self.info_line(&line)
    }

    fn tool_line(&self, tc: &ToolCallPart) -> String {
        let (glyph, color) = match tc.state {
            ToolState::Completed => ("✓", GREEN),
            ToolState::Error => ("✗", RED),
            ToolState::Denied => ("⊘", YELLOW),
            _ => ("■", YELLOW),
        };
        let mut line = format!("{} {}", self.paint(color, glyph), fmt::one_line(&tc.name, MAX_TOOL_NAME));
        let title = tool_title(tc);
        if !title.is_empty() {
            line.push(' ');
            line.push_str(&title);
        }
        match tc.state {
            ToolState::Error => {
                let detail = tc
                    .output
                    .as_ref()
                    .and_then(|o| o.content.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| fmt::one_line(l, 160)))
                    .unwrap_or_else(|| "failed".into());
                line.push_str(&self.paint(RED, &format!(" — {detail}")));
            }
            ToolState::Denied => line.push_str(&self.paint(YELLOW, " — denied")),
            ToolState::Aborted => line.push_str(&self.paint(YELLOW, " — aborted")),
            _ => {}
        }
        if matches!(tc.state, ToolState::Completed | ToolState::Error)
            && let (Some(start), Some(end)) = (tc.started_at, tc.ended_at)
            && end >= start
        {
            let took = fmt::elapsed(Duration::from_millis((end - start) as u64));
            line.push_str(&self.dim(&format!(" ({took})")));
        }
        line
    }

    fn on_permission(&mut self, req: &PermissionRequest, actions: &mut Vec<Action>) -> io::Result<()> {
        // A request from the turn we are queued behind belongs to whoever started that turn.
        if !self.armed {
            return Ok(());
        }
        if self.style.auto_approve {
            let every_time = always_pattern(req).is_none();
            actions.push(Action::Respond {
                request_id: req.id.clone(),
                decision: if every_time { PermissionDecision::Deny } else { PermissionDecision::AllowOnce },
                note: every_time.then(|| AUTO_EVERY_TIME_NOTE.into()),
            });
            if !self.style.json {
                let (tool, title) = (fmt::one_line(&req.tool, MAX_TOOL_NAME), fmt::one_line(&req.title, 100));
                let line = if every_time {
                    self.paint(YELLOW, &format!("denied {tool} {title} (asked every time; --auto does not answer it)"))
                } else {
                    self.dim(&format!("auto-approved {tool} {title}"))
                };
                self.info_line(&line)?;
            }
            return Ok(());
        }
        if self.prompts.iter().any(|p| p.id == req.id) {
            return Ok(());
        }
        if self.stdin_closed && self.typeahead.is_empty() {
            actions.push(Action::Respond {
                request_id: req.id.clone(),
                decision: PermissionDecision::Deny,
                note: Some(NO_INPUT_NOTE.into()),
            });
            let line = self.paint(
                YELLOW,
                &format!(
                    "denied {} {} ({NO_INPUT_NOTE}; use --auto)",
                    fmt::one_line(&req.tool, MAX_TOOL_NAME),
                    fmt::one_line(&req.title, 100)
                ),
            );
            return self.info_line(&line);
        }
        self.prompts.push_back(req.clone());
        if self.prompts.len() == 1 {
            self.show_prompt()?;
        }
        self.consume_typeahead(actions)?;
        if !self.stdin_started && !self.stdin_closed {
            self.stdin_started = true;
            actions.push(Action::ReadStdin);
        }
        Ok(())
    }

    fn show_prompt(&mut self) -> io::Result<()> {
        let Some(req) = self.prompts.front().cloned() else { return Ok(()) };
        self.break_line_for_err()?;
        // Everything below comes from the daemon or the model and decides what the person
        // approves: it is shown with control characters made visible, never acted on.
        let mut text = format!(
            "{} {} {}\n",
            self.paint(YELLOW, "?"),
            self.paint(BOLD, &fmt::one_line(&req.tool, MAX_TOOL_NAME)),
            fmt::one_line(&req.title, 200)
        );
        let lines: Vec<&str> = req.detail.lines().collect();
        for line in lines.iter().take(PROMPT_DETAIL_LINES) {
            text.push_str(&format!("  {}\n", self.dim(&fmt::one_line(line, 200))));
        }
        if lines.len() > PROMPT_DETAIL_LINES {
            let more = format!("… {} more lines", lines.len() - PROMPT_DETAIL_LINES);
            text.push_str(&format!("  {}\n", self.dim(&more)));
        }
        // "Always" is offered only when the daemon says what it would remember, and the prompt
        // says which kind of rule that is (see `always_label`).
        let always = match always_pattern(&req) {
            Some(p) => format!("[a] always ({})  ", always_label(&req.tool, p)),
            None => String::new(),
        };
        text.push_str(&format!("  allow? [y] once  {always}[n] deny › "));
        self.err.write(&text)?;
        self.err.flush()?;
        self.last = Some(Stream::Err);
        self.last_kind = Some(Kind::Info);
        Ok(())
    }

    /// A line from stdin (`None` = EOF).
    pub fn on_stdin(&mut self, line: Option<String>) -> io::Result<Vec<Action>> {
        let mut actions = Vec::new();
        if self.done {
            return Ok(actions);
        }
        match line {
            None => {
                self.stdin_closed = true;
                if self.typeahead.is_empty() {
                    self.deny_for_no_input(&mut actions)?;
                }
            }
            // Piped answers may run ahead of their prompts: a step's second request is only made
            // once its first call ran.
            Some(line) if self.prompts.is_empty() => {
                if !self.style.stdin_tty {
                    self.typeahead.push_back(line);
                }
            }
            Some(line) => self.answer(&line, &mut actions)?,
        }
        Ok(actions)
    }

    /// Applies `line` to the prompt on screen.
    fn answer(&mut self, line: &str, actions: &mut Vec<Action>) -> io::Result<()> {
        let Some(req) = self.prompts.front().cloned() else { return Ok(()) };
        if !self.style.stdin_tty {
            self.err.write("\n")?;
        } else {
            self.err.at_line_start = true;
        }
        match parse_answer(line) {
            // The daemon remembers nothing for a request that has no pattern, so "always" would be
            // "once" under a name that promises more: refuse it instead.
            Some(PermissionDecision::AllowAlways) if always_pattern(&req).is_none() => {
                self.err.write("  \"always\" is not offered for this request; please answer y or n › ")?;
                self.err.flush()?;
            }
            Some(decision) => {
                self.prompts.pop_front();
                actions.push(Action::Respond { request_id: req.id, decision, note: None });
                self.show_prompt()?;
            }
            None => {
                let offered = if always_pattern(&req).is_some() { "y, a or n" } else { "y or n" };
                self.err.write(&format!("  please answer {offered} › "))?;
                self.err.flush()?;
            }
        }
        Ok(())
    }

    /// Answers open prompts from piped lines read earlier; denies them once stdin is exhausted.
    fn consume_typeahead(&mut self, actions: &mut Vec<Action>) -> io::Result<()> {
        while !self.prompts.is_empty() {
            let Some(line) = self.typeahead.pop_front() else { break };
            self.answer(&line, actions)?;
        }
        if self.stdin_closed && self.typeahead.is_empty() {
            self.deny_for_no_input(actions)?;
        }
        Ok(())
    }

    fn deny_for_no_input(&mut self, actions: &mut Vec<Action>) -> io::Result<()> {
        if self.prompts.is_empty() {
            return Ok(());
        }
        while let Some(req) = self.prompts.pop_front() {
            actions.push(Action::Respond {
                request_id: req.id,
                decision: PermissionDecision::Deny,
                note: Some(NO_INPUT_NOTE.into()),
            });
        }
        self.err.write("\n")?;
        let line = self.paint(YELLOW, &format!("  ({NO_INPUT_NOTE}; denied)"));
        self.info_line(&line)
    }

    fn on_permission_resolved(
        &mut self,
        request_id: &RequestId,
        decision: PermissionDecision,
        actions: &mut Vec<Action>,
    ) -> io::Result<()> {
        let Some(pos) = self.prompts.iter().position(|p| &p.id == request_id) else { return Ok(()) };
        self.prompts.remove(pos);
        if pos == 0 {
            self.err.write("\n")?;
            let line = self.dim(&format!("  (answered elsewhere: {})", decision_word(decision)));
            self.info_line(&line)?;
            self.show_prompt()?;
            self.consume_typeahead(actions)?;
        }
        Ok(())
    }

    /// After a reconnect (or to confirm a state before giving up): catch up on whatever happened
    /// meanwhile from a fresh snapshot.
    ///
    /// `stream_pos` is the snapshot's place in the event stream (see
    /// `codado_client::SyncedSnapshot`): this session's events numbered up to it are already
    /// reflected in `snap`, so they are skipped when they arrive; applying them again would print
    /// their text twice.
    pub fn on_resync(&mut self, snap: &SessionSnapshot, stream_pos: u64) -> io::Result<Vec<Action>> {
        let mut actions = Vec::new();
        if self.done || snap.session.id != self.session_id {
            return Ok(actions);
        }
        self.stale = false;
        self.covered_until = self.covered_until.max(stream_pos);
        self.apply_snapshot(snap, &mut actions)?;
        Ok(actions)
    }

    fn apply_snapshot(&mut self, snap: &SessionSnapshot, actions: &mut Vec<Action>) -> io::Result<()> {
        let mut messages: Vec<&Message> = snap.messages.iter().collect();
        messages.sort_by_key(|m| m.seq);
        if let Some(ours) = messages.iter().find(|m| m.id == self.our_message) {
            self.arm();
            self.our_seq = Some(ours.seq);
            // Delivered, so the turn ran, even if it ended before any answer.
            self.ran = true;
        }
        if snap.session.queued.iter().any(|q| q.id == self.our_message) {
            self.seen_in_queue = true;
        } else if self.queued && !self.armed {
            // Neither delivered nor waiting any more (the snapshot postdates our send).
            self.finish_with(actions, Outcome::Failed(WITHDRAWN.into()));
            return Ok(());
        }
        let mut run_messages: Vec<&Message> = Vec::new();
        let mut ended = false;
        if let Some(seq) = self.our_seq {
            for m in messages.into_iter().filter(|m| m.seq >= seq) {
                if m.id != self.our_message {
                    match m.role {
                        Role::Assistant => {
                            self.ran = true;
                            self.track(m);
                            for (i, part) in m.parts.iter().enumerate() {
                                self.on_part(&m.id, i as u32, part)?;
                            }
                        }
                        Role::User if m.origin == MessageOrigin::System => {
                            if self.latest_cut_off() {
                                self.continuing = true;
                            }
                        }
                        Role::User => {
                            if self.ends_turn(m) {
                                ended = true;
                                break;
                            }
                        }
                    }
                }
                run_messages.push(m);
            }
        }
        if self.style.json {
            self.json_line(&json!({
                "type": "resync",
                "session": snap.session,
                "messages": run_messages,
                "pending_permissions": snap.pending_permissions,
            }))?;
        }
        if ended {
            let outcome = self.boundary_outcome();
            self.finish_with(actions, outcome);
            return Ok(());
        }
        // A `usage_updated` may have been missed while disconnected.
        if self.totals.is_some() || snap.session.usage != self.baseline {
            self.set_totals(snap.session.usage);
        }
        self.drop_stale_prompts(&snap.pending_permissions, actions)?;
        for req in &snap.pending_permissions {
            self.on_permission(req, actions)?;
        }
        if self.armed && matches!(snap.session.status, SessionStatus::Running | SessionStatus::AwaitingPermission) {
            self.ran = true;
        }
        self.on_status(snap.session.status, actions);
        Ok(())
    }

    /// Forgets prompts for requests the daemon no longer has (answered meanwhile, or cancelled by
    /// a restart that re-asks under a new id), and shows the prompt being answered again: the
    /// connection notices pushed it out of view.
    fn drop_stale_prompts(&mut self, pending: &[PermissionRequest], actions: &mut Vec<Action>) -> io::Result<()> {
        if self.prompts.is_empty() {
            return Ok(());
        }
        let front = self.prompts.front().map(|p| p.id.clone());
        self.prompts.retain(|p| pending.iter().any(|r| r.id == p.id));
        if self.prompts.front().map(|p| &p.id) != front.as_ref() {
            let line = self.dim("  (that request is no longer pending)");
            self.info_line(&line)?;
        }
        self.show_prompt()?;
        self.consume_typeahead(actions)
    }

    fn finish_with(&mut self, actions: &mut Vec<Action>, outcome: Outcome) {
        if !self.done {
            self.done = true;
            actions.push(Action::Finish(outcome));
        }
    }

    /// Prints the closing lines (or the JSON result) for `outcome`.
    pub fn finish(&mut self, outcome: &Outcome, elapsed: Duration) -> io::Result<()> {
        self.done = true;
        let (usage, cost) = self.run_usage();
        if self.style.json {
            let error = match outcome {
                Outcome::Completed => Value::Null,
                Outcome::Failed(e) => Value::String(e.clone()),
                Outcome::Aborted => Value::String("aborted".into()),
            };
            return self.json_line(&json!({
                "type": "run_finished",
                "session_id": self.session_id,
                "message_id": self.our_message,
                "ok": *outcome == Outcome::Completed,
                "error": error,
                "usage": usage,
                "cost_usd": cost,
                "elapsed_ms": elapsed.as_millis() as u64,
                "running_jobs": self.running_jobs,
            }));
        }
        if self.out.written && !self.out.at_line_start {
            self.out.write("\n")?;
            self.out.flush()?;
            self.last = Some(Stream::Out);
        }
        if !self.running_jobs.is_empty() {
            let text = format!("warning: still running in the background: {}. They go on until they end or the daemon stops (`codado stop`).", self.running_jobs.join(", "));
            let line = self.paint(YELLOW, &text);
            self.info_line(&line)?;
        }
        match outcome {
            Outcome::Completed => {}
            Outcome::Failed(e) => {
                let line = format!("{} {}", self.paint(RED, "error:"), fmt::sanitize_text(e));
                self.info_line(&line)?;
            }
            Outcome::Aborted => {
                let line = self.paint(YELLOW, "aborted");
                self.info_line(&line)?;
            }
        }
        let summary = self.usage_summary(usage, cost, elapsed);
        let line = self.dim(&summary);
        self.info_line(&line)
    }

    fn run_usage(&self) -> (Usage, Option<f64>) {
        match self.totals {
            Some(t) => {
                let b = self.baseline;
                let cost = (t.cost_usd - b.cost_usd).max(0.0);
                let usage = Usage {
                    input_tokens: t.input_tokens.saturating_sub(b.input_tokens),
                    output_tokens: t.output_tokens.saturating_sub(b.output_tokens),
                    reasoning_tokens: t.reasoning_tokens.saturating_sub(b.reasoning_tokens),
                    cache_read_tokens: t.cache_read_tokens.saturating_sub(b.cache_read_tokens),
                    cache_miss_tokens: t.cache_miss_tokens.saturating_sub(b.cache_miss_tokens),
                    cost_usd: Some(cost),
                    // Part of the spend is an estimate (a request stopped before its usage came).
                    estimated: t.estimated_cost_usd > b.estimated_cost_usd,
                };
                (usage, Some(cost))
            }
            // Without session totals only a provider-reported cost is known.
            None => (self.summed, self.summed.cost_usd),
        }
    }

    fn usage_summary(&self, u: Usage, cost: Option<f64>, elapsed: Duration) -> String {
        let mut parts = Vec::new();
        if u.input_tokens > 0 || u.output_tokens > 0 {
            parts.push(format!("{} in", fmt::tokens(u.input_tokens)));
            parts.push(format!("{} out", fmt::tokens(u.output_tokens)));
        }
        let cache_total = u.cache_read_tokens + u.cache_miss_tokens;
        if cache_total > 0 {
            let pct = (u.cache_read_tokens as f64 * 100.0 / cache_total as f64).round();
            parts.push(format!("cache {pct}%"));
        }
        if let Some(c) = cost {
            parts.push(if u.estimated { format!("≈{}", fmt::cost(c)) } else { fmt::cost(c) });
        }
        parts.push(fmt::elapsed(elapsed));
        parts.push(self.session_id.to_string());
        parts.join(" · ")
    }

    fn write_text(&mut self, key: &PartKey, s: &str) -> io::Result<()> {
        if self.style.json || s.is_empty() {
            return Ok(());
        }
        if self.last_text_part.as_ref() != Some(key) {
            if self.last_text_part.is_some() {
                self.set_apart_text()?;
            }
            self.last_text_part = Some(key.clone());
        }
        if self.style.shared_terminal && self.last == Some(Stream::Err) {
            if !self.err.at_line_start {
                self.err.write("\n")?;
            }
            if self.last_kind == Some(Kind::Reasoning) {
                self.err.write("\n")?;
            }
            self.err.flush()?;
        }
        self.out.write_untrusted("", s, "")?;
        self.out.flush()?;
        self.last = Some(Stream::Out);
        self.last_kind = Some(Kind::Text);
        Ok(())
    }

    /// Text of another part (the next step's answer, a resumed message) starts on its own line;
    /// on stdout alone (redirected to a file) a blank line separates the two.
    fn set_apart_text(&mut self) -> io::Result<()> {
        if !self.out.written {
            return Ok(());
        }
        let wanted = if self.style.shared_terminal { usize::from(!self.out.at_line_start) } else { 2 };
        for _ in self.out.trailing_newlines.min(wanted)..wanted {
            self.out.write("\n")?;
        }
        Ok(())
    }

    fn write_reasoning(&mut self, key: &PartKey, s: &str) -> io::Result<()> {
        if self.style.json || s.is_empty() {
            return Ok(());
        }
        if self.last_reasoning_part.as_ref() != Some(key) {
            if self.last_reasoning_part.is_some() && !self.err.at_line_start {
                self.err.write("\n")?;
            }
            self.last_reasoning_part = Some(key.clone());
        }
        if self.style.shared_terminal && self.last == Some(Stream::Out) && !self.out.at_line_start {
            self.out.write("\n")?;
            self.out.flush()?;
        }
        if self.style.color {
            self.err.write_untrusted(DIM, s, UNDIM)?;
        } else {
            self.err.write_untrusted("", s, "")?;
        }
        self.err.flush()?;
        self.last = Some(Stream::Err);
        self.last_kind = Some(Kind::Reasoning);
        Ok(())
    }

    /// Moves to the start of a line before a whole stderr line is written.
    fn break_line_for_err(&mut self) -> io::Result<()> {
        if self.style.shared_terminal {
            match self.last {
                Some(Stream::Out) if !self.out.at_line_start => {
                    self.out.write("\n")?;
                    self.out.flush()?;
                }
                Some(Stream::Err) if !self.err.at_line_start => self.err.write("\n")?,
                _ => {}
            }
        } else if !self.err.at_line_start {
            self.err.write("\n")?;
        }
        Ok(())
    }

    fn info_line(&mut self, line: &str) -> io::Result<()> {
        self.break_line_for_err()?;
        self.err.write(line)?;
        self.err.write("\n")?;
        self.err.flush()?;
        self.last = Some(Stream::Err);
        self.last_kind = Some(Kind::Info);
        Ok(())
    }

    /// One JSON value per line. The channel is value-exact (a JSON reader gets every string back
    /// unchanged) but terminal-safe: characters a terminal would act on are `\u` escapes.
    fn json_line<T: serde::Serialize + ?Sized>(&mut self, value: &T) -> io::Result<()> {
        let json = serde_json::to_string(value).map_err(io::Error::other)?;
        let mut line = fmt::json_terminal_safe(&json).into_owned();
        line.push('\n');
        self.out.write(&line)?;
        self.out.flush()
    }

    /// `s` in `color`. `s` may carry text from an untrusted source: control characters in it are
    /// made visible (`fmt::sanitize_text`), the color codes are the runner's own.
    fn paint(&self, color: &str, s: &str) -> String {
        let s = fmt::sanitize_text(s);
        if self.style.color { format!("{color}{s}{RESET}") } else { s.into_owned() }
    }

    /// `s` dimmed; sanitised like [`Self::paint`].
    fn dim(&self, s: &str) -> String {
        let s = fmt::sanitize_text(s);
        if self.style.color { format!("{DIM}{s}{UNDIM}") } else { s.into_owned() }
    }
}

/// Events a session snapshot reflects. Notices are not part of it.
fn covered_by_snapshot(event: &Event) -> bool {
    matches!(
        event,
        Event::SessionUpserted { .. }
            | Event::SessionStatus { .. }
            | Event::MessageStarted { .. }
            | Event::PartStarted { .. }
            | Event::PartDelta { .. }
            | Event::PartUpdated { .. }
            | Event::MessageFinished { .. }
            | Event::PermissionRequested { .. }
            | Event::PermissionResolved { .. }
            | Event::UsageUpdated { .. }
    )
}

fn add_usage(sum: &mut Usage, u: &Usage) {
    sum.input_tokens += u.input_tokens;
    sum.output_tokens += u.output_tokens;
    sum.reasoning_tokens += u.reasoning_tokens;
    sum.cache_read_tokens += u.cache_read_tokens;
    sum.cache_miss_tokens += u.cache_miss_tokens;
    sum.cost_usd = match (sum.cost_usd, u.cost_usd) {
        (Some(a), Some(b)) => Some(a + b),
        (a, b) => a.or(b),
    };
}

/// What "always" would remember for `req`: `None` when the daemon offers no such choice (a call
/// that must be looked at every time, such as a protected file or a URL that can carry data).
fn always_pattern(req: &PermissionRequest) -> Option<&str> {
    req.pattern.as_deref().filter(|p| !p.trim().is_empty())
}

/// What choosing "always" stores, in words: for a shell command, whether the remembered rule is a
/// read-only prefix that also covers later invocations with other arguments or only the command
/// that is on screen. Other tools remember the path, host or pattern shown.
fn always_label(tool: &str, pattern: &str) -> String {
    let shown = fmt::one_line(pattern, 60);
    if tool == "shell" {
        if codado_core::shellrule::is_prefix_pattern(pattern) {
            format!("read-only prefix rule, also matches other arguments: {shown}")
        } else {
            format!("exact command only: {shown}")
        }
    } else {
        shown
    }
}

pub fn parse_answer(line: &str) -> Option<PermissionDecision> {
    // Writers such as .NET's StandardInput may start the stream with a byte-order mark.
    match line.trim_start_matches('\u{feff}').trim().to_ascii_lowercase().as_str() {
        "y" | "yes" | "o" | "once" => Some(PermissionDecision::AllowOnce),
        "a" | "always" => Some(PermissionDecision::AllowAlways),
        "n" | "no" | "d" | "deny" => Some(PermissionDecision::Deny),
        _ => None,
    }
}

fn decision_word(d: PermissionDecision) -> &'static str {
    match d {
        PermissionDecision::AllowOnce => "allowed once",
        PermissionDecision::AllowAlways => "always allowed",
        PermissionDecision::Deny => "denied",
    }
}

/// The tool call's title, or the most telling input field while the daemon has not set one.
fn tool_title(tc: &ToolCallPart) -> String {
    let raw = tc.title.clone().filter(|t| !t.trim().is_empty()).or_else(|| {
        let v: Value = serde_json::from_str(&tc.input).ok()?;
        ["command", "path", "file_path", "pattern", "url", "query", "job_id"]
            .iter()
            .find_map(|k| v.get(*k).and_then(Value::as_str).map(str::to_owned))
    });
    raw.map(|t| fmt::one_line(&t, 100)).unwrap_or_default()
}

/// Joins the prompt words; `-` alone means "read the prompt from stdin".
fn prompt_from_args(words: &[String]) -> Option<String> {
    if words.len() == 1 && words[0] == "-" { None } else { Some(words.join(" ")) }
}

pub fn resolve_cwd(cwd: Option<&std::path::Path>) -> anyhow::Result<String> {
    let base = std::env::current_dir().context("cannot determine the current directory")?;
    let path = match cwd {
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => base.join(p),
        None => base,
    };
    let path = std::path::absolute(&path).unwrap_or(path);
    if !path.is_dir() {
        anyhow::bail!("not a directory: {}", path.display());
    }
    path.to_str()
        .map(str::to_owned)
        .with_context(|| format!("the directory path is not valid Unicode: {}", path.display()))
}

/// `cwd` is the resolved working directory for a new session (unused with `--session`).
async fn open_session(client: &Client, args: &RunArgs, cwd: String) -> anyhow::Result<Session> {
    match &args.session {
        Some(id) => {
            let id = SessionId::from(id.as_str());
            let mut session = client.get_session(&id).await.with_context(|| format!("opening session {id}"))?.session;
            if args.model.is_some() || args.effort.is_some() {
                let model = args.model.clone().unwrap_or_else(|| session.model.clone());
                client.set_model(&id, model.clone(), args.effort).await.context("switching the model")?;
                session.model = model;
                if let Some(e) = args.effort {
                    session.effort = e;
                }
            }
            // `--auto` stays with this run, which answers its own requests: switching the session
            // to auto-approval would outlive the run and cover every client's later turns.
            if args.auto && session.permission_mode == PermissionMode::ReadOnly {
                eprintln!(
                    "warning: session {} is read-only; --auto does not allow its mutating tools",
                    fmt::sanitize_line(id.as_ref())
                );
            }
            Ok(session)
        }
        // A session created for this run may keep the mode.
        None => client
            .create_session_with(NewSession {
                cwd,
                model: args.model.clone(),
                effort: args.effort,
                permission_mode: args.auto.then_some(PermissionMode::Auto),
                ..NewSession::default()
            })
            .await
            .context("creating a session"),
    }
}

fn spawn_stdin_reader(tx: mpsc::UnboundedSender<Option<String>>) {
    let _ = std::thread::Builder::new().name("codado-stdin".into()).spawn(move || {
        let stdin = io::stdin();
        let mut line = String::new();
        loop {
            line.clear();
            match stdin.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(None);
                    return;
                }
                Ok(_) => {
                    if tx.send(Some(line.trim_end_matches(['\r', '\n']).to_owned())).is_err() {
                        return;
                    }
                }
            }
        }
    });
}

/// Retry schedule for a re-sync that failed.
#[derive(Default)]
struct ResyncRetry {
    failing_since: Option<Instant>,
    attempts: u32,
    retry_at: Option<Instant>,
}

impl ResyncRetry {
    /// `Some` ends the run; `None` schedules another attempt (a reconnect re-syncs by itself).
    fn failed(&mut self, session_id: &SessionId, e: ClientError) -> Option<Action> {
        if let ClientError::Daemon { code, .. } = &e
            && code == "session_not_found"
        {
            return Some(Action::Finish(Outcome::Failed(SESSION_DELETED.into())));
        }
        let now = Instant::now();
        let since = *self.failing_since.get_or_insert(now);
        if now.duration_since(since) >= RECONNECT_GRACE {
            let why = format!("could not re-sync session {session_id} after reconnecting: {e}");
            return Some(Action::Finish(Outcome::Failed(why)));
        }
        tracing::warn!("could not re-sync session {session_id} after reconnecting: {e}");
        self.attempts += 1;
        let delay = Duration::from_millis(250u64 << self.attempts.min(5)).min(RESYNC_RETRY_MAX);
        self.retry_at = Some(now + delay);
        None
    }
}

fn on_client_event<O: Write, E: Write>(
    h: &mut Headless<O, E>,
    ev: &ClientEvent,
    disconnected_at: &mut Option<Instant>,
    resync: &mut ResyncRetry,
) -> io::Result<VecDeque<Action>> {
    match ev {
        ClientEvent::Disconnected => *disconnected_at = Some(Instant::now()),
        ClientEvent::Reconnected => {
            *disconnected_at = None;
            // The reconnect re-syncs by itself.
            resync.retry_at = None;
        }
        ClientEvent::Event(_) => {}
    }
    Ok(h.on_event(ev)?.into())
}

pub async fn run(args: RunArgs) -> anyhow::Result<ExitCode> {
    let (prompt, stdin_available) = match prompt_from_args(&args.prompt) {
        Some(p) => (p, true),
        None => {
            let text = tokio::task::spawn_blocking(|| io::read_to_string(io::stdin()))
                .await
                .context("reading the prompt from stdin")?
                .context("reading the prompt from stdin")?;
            let text = text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text);
            (text, false)
        }
    };
    if prompt.trim().is_empty() {
        anyhow::bail!("the prompt is empty");
    }
    // Validate before possibly starting a daemon.
    let cwd = if args.session.is_some() { String::new() } else { resolve_cwd(args.cwd.as_deref())? };
    let style = OutputStyle {
        json: args.json,
        auto_approve: args.auto,
        color: !args.json && crate::term::stderr_color(),
        shared_terminal: crate::term::stdout_stderr_shared(),
        stdin_tty: io::stdin().is_terminal(),
    };

    let exe = std::env::current_exe().context("cannot locate the codado executable")?;
    let (client, mut events) = Client::connect(ConnectOptions {
        client_name: "codado-run".into(),
        spawn_exe: Some(exe),
        spawn_timeout: Duration::from_secs(20),
        ..ConnectOptions::default()
    })
    .await
    .context("connecting to the codado daemon")?;
    let session = open_session(&client, &args, cwd).await?;
    client.subscribe(&session.id).await.context("subscribing to the session")?;
    let sent = client
        .send_message(&session.id, prompt, Vec::new(), Delivery::Queue)
        .await
        .context("sending the prompt")?;
    let started = Instant::now();
    let mut h = Headless::new(style, io::stdout(), io::stderr(), &session, &sent, stdin_available)?;

    let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel();
    let mut stdin_tx = Some(stdin_tx);
    let mut stdin_open = false;
    let mut disconnected_at: Option<Instant> = None;
    let mut interrupted_at: Option<Instant> = None;
    let mut stalled_at: Option<Instant> = None;
    // Whether the interrupted / stalled state was confirmed with a fresh snapshot.
    let mut interrupted_checked = false;
    let mut stall_checked = false;
    let mut resync = ResyncRetry::default();
    let ctrl_c = crate::manage::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        let deadline = [
            disconnected_at.map(|t| t + RECONNECT_GRACE),
            interrupted_at.map(|t| t + INTERRUPTED_GRACE),
            stalled_at.map(|t| t + STALL_GRACE),
            resync.retry_at,
        ]
        .into_iter()
        .flatten()
        .min();
        let mut queue: VecDeque<Action> = tokio::select! {
            ev = events.recv() => match ev {
                Some(ev) => on_client_event(&mut h, &ev, &mut disconnected_at, &mut resync)?,
                None => VecDeque::from([Action::Finish(Outcome::Failed("the connection to the daemon closed".into()))]),
            },
            line = stdin_rx.recv(), if stdin_open => {
                if line.as_ref().is_none_or(Option::is_none) {
                    stdin_open = false;
                }
                h.on_stdin(line.flatten())?.into()
            }
            _ = &mut ctrl_c => {
                if h.on_ctrl_c()? {
                    let _ = tokio::time::timeout(Duration::from_secs(3), client.abort(&session.id)).await;
                }
                h.finish(&Outcome::Aborted, started.elapsed())?;
                return Ok(Outcome::Aborted.exit_code());
            }
            _ = async { tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)).await }, if deadline.is_some() => {
                let now = Instant::now();
                let expired = |at: Option<Instant>, grace: Duration| at.is_some_and(|t| t + grace <= now);
                let fail = |why: String| VecDeque::from([Action::Finish(Outcome::Failed(why))]);
                if resync.retry_at.is_some_and(|t| t <= now) {
                    resync.retry_at = None;
                    VecDeque::from([Action::Resync])
                } else if expired(disconnected_at, RECONNECT_GRACE) {
                    fail("lost the connection to the daemon".into())
                } else if expired(stalled_at, STALL_GRACE) {
                    // A fresh snapshot confirms the state before the run gives up.
                    if std::mem::replace(&mut stall_checked, true) { fail(h.stall_reason()) } else { VecDeque::from([Action::Resync]) }
                } else if expired(interrupted_at, INTERRUPTED_GRACE) {
                    if std::mem::replace(&mut interrupted_checked, true) {
                        fail("the session was interrupted and did not resume".into())
                    } else {
                        VecDeque::from([Action::Resync])
                    }
                } else {
                    VecDeque::new()
                }
            }
        };

        while let Some(action) = queue.pop_front() {
            match action {
                Action::Respond { request_id, decision, note } => {
                    if let Err(e) = client.respond_permission(&request_id, decision, note).await {
                        tracing::warn!("could not answer permission request {request_id}: {e}");
                    }
                }
                Action::ReadStdin => {
                    if let Some(tx) = stdin_tx.take() {
                        spawn_stdin_reader(tx);
                        stdin_open = true;
                    }
                }
                Action::Resync => match client.get_session_synced(&session.id).await {
                    Ok(synced) => {
                        resync = ResyncRetry::default();
                        queue.extend(h.on_resync(&synced.snapshot, synced.stream_pos)?);
                    }
                    Err(e) => queue.extend(resync.failed(&session.id, e)),
                },
                Action::Finish(outcome) => {
                    // A slow command moves to the background: whoever reads the result must know that
                    // it is still at work.
                    if outcome == Outcome::Completed
                        && let Ok(Ok(jobs)) = tokio::time::timeout(Duration::from_secs(3), client.list_jobs(Some(&session.id))).await
                    {
                        h.running_jobs = jobs.into_iter().filter(|j| j.status == codado_core::protocol::JobStatus::Running).map(|j| j.job_id.to_string()).collect();
                    }
                    h.finish(&outcome, started.elapsed())?;
                    return Ok(outcome.exit_code());
                }
            }
        }
        interrupted_at = h.is_interrupted().then(|| interrupted_at.unwrap_or_else(Instant::now));
        interrupted_checked &= interrupted_at.is_some();
        stalled_at = h.is_stalled().then(|| stalled_at.unwrap_or_else(Instant::now));
        stall_checked &= stalled_at.is_some();
    }
}

