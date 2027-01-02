//! Translation of OpenAI-compatible `chat.completion.chunk` payloads (the `data:` of each SSE
//! event) into [`StreamEvent`]s.
//!
//! Chunks are deserialized into borrowed structs: string fields without JSON escapes point into
//! the SSE buffer, so the only allocation per token is the `String` inside the emitted event.

use crate::ProviderError;
use crate::error::{GARBLED_OUTPUT_MESSAGE, GARBLED_REPETITION_MESSAGE};
use codado_core::chat::StreamEvent;
use codado_core::{FinishReason, Usage};
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;
use std::marker::PhantomData;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TranslateOptions {
    /// Fail with [`GARBLED_OUTPUT_MESSAGE`] when a thinking-mode answer without reasoning leaks
    /// DeepSeek's `<ds_safety>` tag.
    pub detect_ds_safety: bool,
    /// Route a leading inline `<think>...</think>` block in `content` to reasoning.
    pub split_think_tags: bool,
}

#[derive(Debug)]
struct ToolSlot {
    index: u32,
    id: Option<String>,
    name: Option<String>,
    started: bool,
    /// Argument fragments that arrived before the call could be announced.
    pending: String,
    /// Opaque wire fields of the call (`extra_content`), `Null` until one arrives.
    extra: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThinkState {
    /// Nothing but whitespace (or a prefix of `<think>`) seen yet.
    Start,
    Inside,
    Off,
}

const DS_SAFETY_TAG: &[u8] = b"<ds_safety>";
const TAIL_LEN: usize = 10;
/// Bytes of recent output the repetition detector looks at.
const REP_WINDOW: usize = 8 * 1024;
/// The detector runs once per this many new bytes (a loop runs for thousands of bytes, so a check
/// every 256 bytes still catches it within a few hundred tokens).
const REP_STEP: usize = 256;
/// Shortest window the detector judges at all.
const REP_MIN_WINDOW: usize = 512;
/// Longest repeated unit (bytes) rule 1 looks for.
const REP_MAX_PERIOD: usize = 256;

/// Rolling detector for degenerative token/phrase repetition loops in reasoning or content.
///
/// It is deliberately strict: a false positive throws a legitimate answer away (the step is asked
/// again with thinking off, then fails), while a real loop runs on for thousands of tokens, so it
/// is still caught a few hundred tokens later. See [`is_degenerate_repetition`].
#[derive(Default)]
struct RepetitionDetector {
    buf: Vec<u8>,
    since_check: usize,
}

impl RepetitionDetector {
    fn feed(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        self.buf.extend_from_slice(bytes);
        // Trimmed in batches: one memmove per window's worth of output, not per token.
        if self.buf.len() > 2 * REP_WINDOW {
            let drop = self.buf.len() - REP_WINDOW;
            self.buf.drain(..drop);
        }
        self.since_check += bytes.len();
        if self.buf.len() < REP_MIN_WINDOW || self.since_check < REP_STEP {
            return false;
        }
        self.since_check = 0;
        let start = self.buf.len().saturating_sub(REP_WINDOW);
        is_degenerate_repetition(&self.buf[start..])
    }
}

/// True when `tail` ends in a runaway word/phrase repetition loop. Two rules, both strict enough
/// that legitimate output (25 identical code lines, a table whose rows repeat, a list of `None`s,
/// a progress log) does not trigger:
///
/// 1. the end of `tail` is one unit of 3..=256 bytes repeated back to back: a unit whose words
///    collapse onto one word (`" the"`, `"The **the **the **the **the.\n\n"`) at least 48 times and
///    768 bytes, any other unit at least 96 times and 3 KiB;
/// 2. the last 512 bytes hold at least 64 words, at least two distinct ones, and one word that is
///    not a data literal (`none`, `null`, `true`...) makes up 70% or more of them
///    (`"the .dat the binary the the; the head the the..."`).
pub fn is_degenerate_repetition(tail: &[u8]) -> bool {
    repetition_tail_len(tail).is_some()
}

fn trim_ascii_punct(w: &[u8]) -> &[u8] {
    let mut a = 0;
    let mut b = w.len();
    while a < b && !w[a].is_ascii_alphabetic() {
        a += 1;
    }
    while b > a && !w[b - 1].is_ascii_alphabetic() {
        b -= 1;
    }
    &w[a..b]
}

fn extract_norm_words(slice: &[u8]) -> Vec<[u8; 16]> {
    let mut words = Vec::new();
    for raw in slice.split(|b| b.is_ascii_whitespace()) {
        let w = trim_ascii_punct(raw);
        if w.len() >= 2 && w.len() <= 16 && w.iter().all(|b| b.is_ascii_alphabetic()) {
            let mut norm = [0u8; 16];
            for (i, &c) in w.iter().enumerate() {
                norm[i] = c.to_ascii_lowercase();
            }
            words.push(norm);
        }
    }
    words
}

/// The most frequent word (Boyer-Moore majority candidate) and how often it occurs.
fn dominant_word(words: &[[u8; 16]]) -> Option<([u8; 16], usize)> {
    let mut cand = *words.first()?;
    let mut count = 0usize;
    for &w in words {
        if count == 0 {
            cand = w;
            count = 1;
        } else if w == cand {
            count += 1;
        } else {
            count -= 1;
        }
    }
    Some((cand, words.iter().filter(|&&w| w == cand).count()))
}

/// Repeated values in data are legitimate (`[None, None, ...]`, `true, true, false`): such a word
/// never counts as a collapsed vocabulary on its own.
fn is_data_literal(w: &[u8; 16]) -> bool {
    let end = w.iter().position(|&b| b == 0).unwrap_or(16);
    matches!(&w[..end], b"none" | b"null" | b"nil" | b"true" | b"false" | b"undefined" | b"nan" | b"yes" | b"no" | b"ok")
}

/// Whether the words of one repeated unit collapse onto a single (non-literal) word: more than
/// 60% of them are the same word.
fn collapsed_vocabulary(unit: &[u8]) -> bool {
    let words = extract_norm_words(unit);
    match dominant_word(&words) {
        Some((w, n)) => !is_data_literal(&w) && n * 100 > words.len() * 60,
        None => false,
    }
}

fn repetition_tail_len(tail: &[u8]) -> Option<usize> {
    if tail.len() < REP_MIN_WINDOW {
        return None;
    }
    // 1. Exact period repeats at the end of `tail`. The unit must contain an ASCII letter and a
    //    separator, so runs of one character (`"aaaa"`, `"\n\n\n"`, `"----"`) never count.
    let max_p = REP_MAX_PERIOD.min(tail.len() / 48);
    for p in 3..=max_p {
        let unit = &tail[tail.len() - p..];
        if !unit.iter().any(u8::is_ascii_alphabetic)
            || !unit.iter().any(|b| matches!(b, b' ' | b'\n' | b'\t' | b'*' | b'.' | b',' | b';' | b':'))
        {
            continue;
        }
        // Cheap first: at least 48 back-to-back copies before anything else is looked at.
        let quick = p * 48;
        if quick > tail.len() || !tail[tail.len() - quick..].chunks_exact(p).all(|c| c == unit) {
            continue;
        }
        let (min_reps, min_bytes): (usize, usize) = if collapsed_vocabulary(unit) { (48, 768) } else { (96, 3 * 1024) };
        let span = (p * min_reps).max(min_bytes.div_ceil(p) * p);
        if span > tail.len() || !tail[tail.len() - span..].chunks_exact(p).all(|c| c == unit) {
            continue;
        }
        let mut total = span;
        while total + p <= tail.len() && &tail[tail.len() - total - p..tail.len() - total] == unit {
            total += p;
        }
        return Some(total);
    }

    // 2. Single-word dominance collapse with some variation (`"The .dat the binary the the; the
    //    head the binary the the..."`): in the last 512 bytes, at least 64 words, at least two
    //    distinct ones, and one non-literal word is 70% or more of them.
    let win = &tail[tail.len().saturating_sub(512)..];
    // Skip partial first/last word at the window edges.
    let inner = match (win.iter().position(|b| b.is_ascii_whitespace()), win.iter().rposition(|b| b.is_ascii_whitespace())) {
        (Some(s), Some(e)) if e > s => &win[s + 1..e],
        _ => win,
    };
    let words = extract_norm_words(inner);
    if words.len() >= 64
        && let Some((w, n)) = dominant_word(&words)
        && n < words.len()
        && !is_data_literal(&w)
        && n * 100 >= words.len() * 70
    {
        return Some(win.len());
    }
    None
}

/// Strips a degenerative repetition loop from the end of stored reasoning/text (returning
/// `Cow::Borrowed` when clean, so normal messages stay byte-for-byte identical for prefix
/// caching). Only a loop that runs to the end of the text is cut (that is what a loop the stream
/// detector did not stop looks like); repetition followed by other text is left alone.
pub fn truncate_degenerate_repetition(text: &str) -> Cow<'_, str> {
    if text.len() < REP_MIN_WINDOW {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let win_start = bytes.len().saturating_sub(REP_WINDOW);
    let Some(mut rep_len) = repetition_tail_len(&bytes[win_start..]) else { return Cow::Borrowed(text) };
    // An exact loop may reach back past the window: follow it to its start.
    if rep_len > REP_WINDOW - REP_MAX_PERIOD {
        for p in 3..=REP_MAX_PERIOD.min(bytes.len()) {
            let unit = &bytes[bytes.len() - p..];
            if rep_len % p == 0 && bytes[bytes.len() - rep_len..].chunks_exact(p).all(|c| c == unit) {
                while rep_len + p <= bytes.len() && &bytes[bytes.len() - rep_len - p..bytes.len() - rep_len] == unit {
                    rep_len += p;
                }
                break;
            }
        }
    }
    let mut cut = bytes.len().saturating_sub(rep_len);
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let prefix = text[..cut].trim_end();
    if prefix.is_empty() {
        return Cow::Owned("[repetitive output truncated]".to_owned());
    }
    Cow::Owned(format!("{prefix} [repetitive tail truncated]"))
}

// Stateful translator for one response. Feed every SSE `data:` payload to
/// [`push_data`](Self::push_data), then call [`finish`](Self::finish) at `[DONE]`/EOF.
pub struct StreamTranslator {
    opts: TranslateOptions,
    tools: Vec<ToolSlot>,
    last_index: Option<u32>,
    /// Wire index → emitted index, for servers that reuse one index for several calls.
    index_map: Vec<(u32, u32)>,
    usage: Option<Usage>,
    finish: Option<FinishReason>,
    done: bool,
    finished: bool,
    produced: bool,
    saw_reasoning: bool,
    think: ThinkState,
    think_buf: String,
    tail: [u8; TAIL_LEN],
    tail_len: usize,
    reasoning_rep: RepetitionDetector,
    text_rep: RepetitionDetector,
    /// Whitespace-only content seen before any text: dropped if reasoning follows (some
    /// OpenRouter hosts send `" "` before the reasoning), prepended to the first real text.
    leading_ws: String,
    text_started: bool,
    last_error_code: Option<String>,
    last_error_status: Option<u16>,
    /// The raw error-class finish reason (`insufficient_system_resource`, `network_error`, ...).
    interrupted: Option<String>,
}

impl StreamTranslator {
    pub fn new(opts: TranslateOptions) -> Self {
        Self {
            opts,
            tools: Vec::new(),
            last_index: None,
            index_map: Vec::new(),
            usage: None,
            finish: None,
            done: false,
            finished: false,
            produced: false,
            saw_reasoning: false,
            think: if opts.split_think_tags { ThinkState::Start } else { ThinkState::Off },
            think_buf: String::new(),
            tail: [0; TAIL_LEN],
            tail_len: 0,
            reasoning_rep: RepetitionDetector::default(),
            text_rep: RepetitionDetector::default(),
            leading_ws: String::new(),
            text_started: false,
            last_error_code: None,
            last_error_status: None,
            interrupted: None,
        }
    }

    /// `data: [DONE]` was seen; further payloads are ignored.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// A finish reason arrived (the response is complete apart from a trailing usage chunk).
    pub fn saw_finish_reason(&self) -> bool {
        self.finish.is_some()
    }

    /// At least one content event (reasoning, text, tool call) was emitted. Before that, a
    /// failed request can be retried invisibly.
    pub fn produced_output(&self) -> bool {
        self.produced
    }

    /// Provider code of the last mid-stream error payload, if it carried one.
    pub fn last_error_code(&self) -> Option<&str> {
        self.last_error_code.as_deref()
    }

    /// The would-be HTTP status of the last mid-stream error payload (OpenRouter sends it as
    /// `error.code`).
    pub fn last_error_status(&self) -> Option<u16> {
        self.last_error_status
    }

    /// The error-class finish reason the provider ended the generation with
    /// (`insufficient_system_resource`, `network_error`, `aborted`, `error`,
    /// `model_context_window_exceeded`), if any. [`finish`](Self::finish) turns it into an error.
    pub fn interrupted_reason(&self) -> Option<&str> {
        self.interrupted.as_deref()
    }

    /// Feeds one SSE `data:` payload; pushes the events it produces onto `out`.
    pub fn push_data(&mut self, data: &str, out: &mut VecDeque<StreamEvent>) -> Result<(), ProviderError> {
        if self.done || self.finished {
            return Ok(());
        }
        let data = data.trim_ascii();
        if data.is_empty() {
            return Ok(());
        }
        if data == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let chunk: Chunk<'_> = serde_json::from_str(data)
            .map_err(|e| ProviderError::Decode(format!("invalid chunk JSON ({e}): {}", snippet(data, 300))))?;
        if let Some(err) = chunk.error {
            let value: Value = serde_json::from_str(err.get()).unwrap_or(Value::Null);
            let api = ApiError::from_value(&value);
            self.last_error_code = api.code.clone();
            self.last_error_status = api.status;
            let limited = api.is_rate_limit();
            let mut message = if api.message.is_empty() { snippet(data, 500) } else { api.message };
            if let Some(code) = &api.code
                && !message.contains(code.as_str())
            {
                message = format!("{message} (code {code})");
            }
            if limited {
                return Err(ProviderError::Http { status: 429, code: api.code, message, retry_after: None });
            }
            return Err(ProviderError::Stream(message));
        }
        if let Some(choice) = chunk.choices.first {
            if let Some(delta) = choice.delta {
                self.apply_delta(delta, out)?;
            }
            // OpenRouter repeats the finish reason on its trailing usage chunk: the first wins.
            if let Some(reason) = choice.finish_reason.0
                && !reason.is_empty()
                && self.finish.is_none()
            {
                let mapped = map_finish_reason(&reason);
                if mapped == FinishReason::Error {
                    self.interrupted = Some(reason.into_owned());
                }
                self.finish = Some(mapped);
            }
        }
        if let Some(raw) = chunk.usage {
            match parse_usage(raw.get()) {
                Some(u) => self.usage = Some(u),
                None => tracing::warn!(usage = raw.get(), "ignoring unparseable usage object"),
            }
        }
        Ok(())
    }

    /// Ends the response: announces tool calls still waiting for an id, then emits `Usage`
    /// (if any) followed by `Finish`. `saw_done` tells whether `[DONE]` arrived; without it and
    /// without a finish reason the connection was cut and an error is returned.
    ///
    /// An error-class finish reason ([`interrupted_reason`](Self::interrupted_reason)) is not a
    /// normal end: the provider gave up mid-generation, so `Usage` is emitted and then
    /// `Err(Stream)` is returned instead of `Finish(Error)`. The caller can retry it when nothing
    /// was produced, and shows the reason otherwise; `model_context_window_exceeded` gives a
    /// message that [`ProviderError::is_context_overflow`] recognizes.
    pub fn finish(&mut self, saw_done: bool, out: &mut VecDeque<StreamEvent>) -> Result<(), ProviderError> {
        if self.finished {
            return Ok(());
        }
        self.flush_think(out)?;
        if !self.produced && !self.leading_ws.is_empty() && self.tools.is_empty() {
            // A whitespace-only answer is still an answer.
            self.text_started = true;
            self.produced = true;
            out.push_back(StreamEvent::TextDelta { text: std::mem::take(&mut self.leading_ws) });
        }
        for slot in &mut self.tools {
            if slot.started {
                continue;
            }
            match slot.name.take() {
                Some(name) => {
                    let id = slot.id.take().unwrap_or_else(|| format!("call_{}", slot.index));
                    out.push_back(StreamEvent::ToolCallStart { index: slot.index, id, name });
                    if !slot.pending.is_empty() {
                        out.push_back(StreamEvent::ToolCallArgsDelta {
                            index: slot.index,
                            delta: std::mem::take(&mut slot.pending),
                        });
                    }
                    if !slot.extra.is_null() {
                        out.push_back(StreamEvent::ToolCallExtra { index: slot.index, extra: slot.extra.clone() });
                    }
                    slot.started = true;
                    self.produced = true;
                }
                None => tracing::warn!(index = slot.index, "dropping a streamed tool call that never got a name"),
            }
        }
        let any_tools = self.tools.iter().any(|s| s.started);
        let reason = match self.finish {
            Some(FinishReason::Stop) if any_tools => FinishReason::ToolCalls,
            Some(FinishReason::ToolCalls) if !any_tools => {
                tracing::warn!("finish_reason tool_calls without any tool call");
                FinishReason::Stop
            }
            Some(r) => r,
            None if saw_done && self.produced => {
                if any_tools {
                    FinishReason::ToolCalls
                } else {
                    FinishReason::Stop
                }
            }
            None if saw_done => {
                return Err(ProviderError::Stream("the stream ended without any output or finish reason".into()));
            }
            None => {
                return Err(ProviderError::Network("connection closed before the response finished".into()));
            }
        };
        if let Some(usage) = self.usage.take() {
            out.push_back(StreamEvent::Usage { usage });
        }
        self.finished = true;
        if reason == FinishReason::Error {
            return Err(interrupted_error(self.interrupted.as_deref().unwrap_or("error")));
        }
        out.push_back(StreamEvent::Finish { reason });
        Ok(())
    }

    fn apply_delta(&mut self, delta: Delta<'_>, out: &mut VecDeque<StreamEvent>) -> Result<(), ProviderError> {
        // Providers that send several reasoning dialects send the same text in each: use one.
        // Mistral's `thinking` chunks in a `content` array come last.
        let reasoning = non_empty(delta.reasoning_content.0)
            .or_else(|| non_empty(delta.reasoning.0))
            .or_else(|| delta.reasoning_details.and_then(|raw| reasoning_details_text(raw.get())).map(Cow::Owned))
            .or_else(|| delta.content.thinking.map(Cow::Owned));
        if let Some(text) = reasoning {
            self.emit_reasoning(text.into_owned(), out)?;
        }
        if let Some(text) = non_empty(delta.content.text) {
            if self.think == ThinkState::Off {
                self.emit_text(text, out)?;
            } else {
                self.push_think_split(&text, out)?;
            }
        }
        for tc in delta.tool_calls {
            self.apply_tool_delta(tc, out);
        }
        Ok(())
    }

    fn emit_reasoning(&mut self, text: String, out: &mut VecDeque<StreamEvent>) -> Result<(), ProviderError> {
        if text.is_empty() {
            return Ok(());
        }
        if !self.text_started {
            self.leading_ws.clear();
        }
        if self.reasoning_rep.feed(text.as_bytes()) {
            return Err(ProviderError::Stream(GARBLED_REPETITION_MESSAGE.to_owned()));
        }
        self.saw_reasoning = true;
        self.produced = true;
        out.push_back(StreamEvent::ReasoningDelta { text });
        Ok(())
    }

    fn emit_text(&mut self, text: Cow<'_, str>, out: &mut VecDeque<StreamEvent>) -> Result<(), ProviderError> {
        if text.is_empty() {
            return Ok(());
        }
        let text = if self.text_started {
            text
        } else if text.trim().is_empty() {
            self.leading_ws.push_str(&text);
            return Ok(());
        } else if self.leading_ws.is_empty() {
            text
        } else {
            let mut joined = std::mem::take(&mut self.leading_ws);
            joined.push_str(&text);
            Cow::Owned(joined)
        };
        if self.opts.detect_ds_safety && !self.saw_reasoning && self.scan_for_ds_safety(text.as_bytes()) {
            return Err(ProviderError::Stream(GARBLED_OUTPUT_MESSAGE.to_owned()));
        }
        if self.text_rep.feed(text.as_bytes()) {
            return Err(ProviderError::Stream(GARBLED_REPETITION_MESSAGE.to_owned()));
        }
        self.text_started = true;
        self.produced = true;
        out.push_back(StreamEvent::TextDelta { text: text.into_owned() });
        Ok(())
    }

    /// Looks for `<ds_safety>` in `bytes` and across the boundary with the previous delta.
    fn scan_for_ds_safety(&mut self, bytes: &[u8]) -> bool {
        if memchr::memmem::find(bytes, DS_SAFETY_TAG).is_some() {
            return true;
        }
        if self.tail_len > 0 {
            let mut joined = [0u8; 2 * TAIL_LEN];
            let head = bytes.len().min(TAIL_LEN);
            joined[..self.tail_len].copy_from_slice(&self.tail[..self.tail_len]);
            joined[self.tail_len..self.tail_len + head].copy_from_slice(&bytes[..head]);
            if memchr::memmem::find(&joined[..self.tail_len + head], DS_SAFETY_TAG).is_some() {
                return true;
            }
        }
        if bytes.len() >= TAIL_LEN {
            self.tail.copy_from_slice(&bytes[bytes.len() - TAIL_LEN..]);
            self.tail_len = TAIL_LEN;
        } else {
            let keep = (TAIL_LEN - bytes.len()).min(self.tail_len);
            self.tail.copy_within(self.tail_len - keep..self.tail_len, 0);
            self.tail[keep..keep + bytes.len()].copy_from_slice(bytes);
            self.tail_len = keep + bytes.len();
        }
        false
    }

    fn push_think_split(&mut self, text: &str, out: &mut VecDeque<StreamEvent>) -> Result<(), ProviderError> {
        const OPEN: &str = "<think>";
        const CLOSE: &str = "</think>";
        self.think_buf.push_str(text);
        loop {
            match self.think {
                ThinkState::Start => {
                    let trimmed = self.think_buf.trim_start();
                    if trimmed.is_empty() {
                        // Pure whitespace: park it with the leading-whitespace logic so this
                        // buffer never grows (and is never re-scanned) while a model idles.
                        let ws = std::mem::take(&mut self.think_buf);
                        return self.emit_text(Cow::Owned(ws), out);
                    }
                    if let Some(after) = trimmed.strip_prefix(OPEN) {
                        let skip = self.think_buf.len() - after.len();
                        self.think_buf.drain(..skip);
                        self.think = ThinkState::Inside;
                        continue;
                    }
                    if OPEN.starts_with(trimmed) {
                        return Ok(());
                    }
                    self.think = ThinkState::Off;
                    let buffered = std::mem::take(&mut self.think_buf);
                    return self.emit_text(Cow::Owned(buffered), out);
                }
                ThinkState::Inside => {
                    if let Some(pos) = self.think_buf.find(CLOSE) {
                        let reasoning = self.think_buf[..pos].to_owned();
                        let answer = self.think_buf[pos + CLOSE.len()..].trim_start_matches(['\r', '\n']).to_owned();
                        self.think_buf.clear();
                        self.think = ThinkState::Off;
                        self.emit_reasoning(reasoning, out)?;
                        return self.emit_text(Cow::Owned(answer), out);
                    }
                    // Hold back only a possible partial closing tag (ASCII, so the cut is on a
                    // char boundary).
                    let keep = partial_suffix_len(&self.think_buf, CLOSE);
                    let emit = self.think_buf.len() - keep;
                    if emit > 0 {
                        let reasoning: String = self.think_buf.drain(..emit).collect();
                        self.emit_reasoning(reasoning, out)?;
                    }
                    return Ok(());
                }
                ThinkState::Off => {
                    let buffered = std::mem::take(&mut self.think_buf);
                    return self.emit_text(Cow::Owned(buffered), out);
                }
            }
        }
    }

    fn flush_think(&mut self, out: &mut VecDeque<StreamEvent>) -> Result<(), ProviderError> {
        if self.think_buf.is_empty() {
            return Ok(());
        }
        let buffered = std::mem::take(&mut self.think_buf);
        match self.think {
            ThinkState::Inside => {
                self.emit_reasoning(buffered, out)?;
                Ok(())
            }
            ThinkState::Start | ThinkState::Off => self.emit_text(Cow::Owned(buffered), out),
        }
    }

    fn apply_tool_delta(&mut self, tc: ToolCallDelta<'_>, out: &mut VecDeque<StreamEvent>) {
        let id = non_empty(tc.id.0);
        let next_free = |tools: &[ToolSlot]| tools.iter().map(|s| s.index + 1).max().unwrap_or(0);
        let index = match tc.index {
            Some(wire) => {
                let mapped = self.index_map.iter().find(|(w, _)| *w == wire).map_or(wire, |(_, i)| *i);
                let conflict = match (id.as_deref(), self.tools.iter().find(|s| s.index == mapped)) {
                    (Some(id), Some(slot)) => slot.id.as_deref().is_some_and(|known| known != id),
                    _ => false,
                };
                if conflict {
                    // Some servers number every parallel call 0: a new id at a used index is a
                    // new call, and later id-less deltas for that wire index follow it.
                    let fresh = next_free(&self.tools);
                    self.index_map.retain(|(w, _)| *w != wire);
                    self.index_map.push((wire, fresh));
                    fresh
                } else {
                    mapped
                }
            }
            // No index (some servers): a new id opens a new call, otherwise continue the last one.
            None => match id.as_deref() {
                Some(id) => match self.tools.iter().find(|s| s.id.as_deref() == Some(id)) {
                    Some(slot) => slot.index,
                    None => next_free(&self.tools),
                },
                None => self.last_index.unwrap_or(0),
            },
        };
        self.last_index = Some(index);
        let pos = match self.tools.iter().position(|s| s.index == index) {
            Some(p) => p,
            None => {
                self.tools.push(ToolSlot {
                    index,
                    id: None,
                    name: None,
                    started: false,
                    pending: String::new(),
                    extra: Value::Null,
                });
                self.tools.len() - 1
            }
        };
        let slot = &mut self.tools[pos];
        if let Some(id) = id
            && slot.id.is_none()
        {
            slot.id = Some(id.into_owned());
        }
        let mut args = None;
        if let Some(function) = tc.function {
            if let Some(name) = non_empty(function.name.0)
                && !slot.started
            {
                slot.name = Some(name.into_owned());
            }
            args = non_empty(function.arguments.0);
        }
        // Gemini 3+ puts the thought signature here and answers 400 when it is not sent back.
        let extra_changed = match tc.extra_content.map(|raw| serde_json::from_str::<Value>(raw.get())) {
            Some(Ok(v)) => add_extra(&mut slot.extra, "extra_content", v),
            Some(Err(e)) => {
                tracing::warn!(index, error = %e, "ignoring an unparseable tool-call extra_content");
                false
            }
            None => false,
        };
        if slot.started {
            if let Some(a) = args {
                out.push_back(StreamEvent::ToolCallArgsDelta { index, delta: a.into_owned() });
            }
            if extra_changed {
                out.push_back(StreamEvent::ToolCallExtra { index, extra: slot.extra.clone() });
            }
            return;
        }
        if let Some(a) = args {
            slot.pending.push_str(&a);
        }
        if let (Some(id), Some(name)) = (&slot.id, &slot.name) {
            out.push_back(StreamEvent::ToolCallStart { index, id: id.clone(), name: name.clone() });
            if !slot.pending.is_empty() {
                out.push_back(StreamEvent::ToolCallArgsDelta { index, delta: std::mem::take(&mut slot.pending) });
            }
            if !slot.extra.is_null() {
                out.push_back(StreamEvent::ToolCallExtra { index, extra: slot.extra.clone() });
            }
            slot.started = true;
            self.produced = true;
        }
    }
}

/// Adds wire field `key` of a tool call to its opaque extras (a JSON object), merged into what
/// earlier deltas of the same call carried. Returns whether anything was added.
fn add_extra(extra: &mut Value, key: &str, v: Value) -> bool {
    if v.is_null() {
        return false;
    }
    if !extra.is_object() {
        *extra = Value::Object(serde_json::Map::new());
    }
    let Value::Object(fields) = extra else { return false };
    match fields.get_mut(key) {
        Some(old) if old.is_object() && v.is_object() => crate::request::merge_json(old, &v),
        _ => {
            fields.insert(key.to_owned(), v);
        }
    }
    true
}

/// Maps an OpenAI-style `finish_reason` (plus DeepSeek/GLM/OpenRouter extras).
///
/// GLM's `model_context_window_exceeded` is an `Error`, not `Length`: the output limit was not
/// the cause, and "send a message to continue" would only grow the overflowing prompt.
pub fn map_finish_reason(reason: &str) -> FinishReason {
    match reason {
        "stop" | "end_turn" | "stop_sequence" | "eos" => FinishReason::Stop,
        "tool_calls" | "function_call" | "tool_use" => FinishReason::ToolCalls,
        "length" | "max_tokens" => FinishReason::Length,
        "content_filter" | "sensitive" | "safety" => FinishReason::ContentFilter,
        "insufficient_system_resource" | "network_error" | "error" | "aborted" | "model_context_window_exceeded" => {
            FinishReason::Error
        }
        _ => FinishReason::Unknown,
    }
}

/// The error for a generation the provider ended with an error-class finish reason.
fn interrupted_error(reason: &str) -> ProviderError {
    if reason == "model_context_window_exceeded" {
        return ProviderError::Stream(
            "the conversation no longer fits the model's context window (finish_reason model_context_window_exceeded)"
                .to_owned(),
        );
    }
    ProviderError::Stream(format!("the provider interrupted the generation (finish_reason {reason})"))
}

/// Normalizes an OpenAI-compatible usage object.
pub fn parse_usage(json: &str) -> Option<Usage> {
    let w: WireUsage = serde_json::from_str(json).ok()?;
    let prompt = w.prompt_tokens.0.unwrap_or(0);
    let cache_read = w
        .prompt_cache_hit_tokens
        .0
        .or_else(|| w.prompt_tokens_details.as_ref().and_then(|d| d.cached_tokens.0))
        .or(w.cached_tokens.0)
        .unwrap_or(0);
    let cache_miss = w.prompt_cache_miss_tokens.0.unwrap_or_else(|| prompt.saturating_sub(cache_read));
    Some(Usage {
        input_tokens: prompt,
        output_tokens: w.completion_tokens.0.unwrap_or(0),
        reasoning_tokens: w.completion_tokens_details.as_ref().and_then(|d| d.reasoning_tokens.0).unwrap_or(0),
        cache_read_tokens: cache_read,
        cache_miss_tokens: cache_miss,
        cost_usd: w.cost.0.filter(|c| c.is_finite() && *c >= 0.0),
        estimated: false,
    })
}

/// A provider error envelope, normalized.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ApiError {
    /// The most specific code available: OpenRouter's `metadata.error_type` (or the in-flight
    /// budget reason), GLM's business code, DeepSeek's `code`, ...
    pub code: Option<String>,
    /// A numeric `code` that looks like an HTTP status (OpenRouter mid-stream errors).
    pub status: Option<u16>,
    /// The error's `type` (`rate_limit_error`, ...).
    pub kind: Option<String>,
    pub message: String,
}

impl ApiError {
    /// Whether it says, by its status, code or type (never its words alone), what an HTTP 429
    /// says: too many requests. Sent inside an answer that began with 200 it is still one.
    pub(crate) fn is_rate_limit(&self) -> bool {
        match self.code.as_deref().and_then(crate::error::business_code_retryable) {
            Some(true) => return self.code.as_deref() == Some("1302"),
            Some(false) => return false,
            None => {}
        }
        let named = |s: &Option<String>| matches!(s.as_deref(), Some("429" | "rate_limit" | "rate_limited" | "rate_limit_error" | "rate_limit_exceeded" | "too_many_requests"));
        self.status == Some(429) || named(&self.code) || named(&self.kind)
    }

    pub(crate) fn from_value(v: &Value) -> Self {
        let (code, message) = error_from_value(v);
        let inner = v.get("error").unwrap_or(v);
        let status = inner
            .get("code")
            .and_then(Value::as_u64)
            .and_then(|c| u16::try_from(c).ok())
            .filter(|c| (100..600).contains(c));
        let meta = inner.get("metadata");
        let meta_str = |k: &str| meta.and_then(|m| m.get(k)).and_then(Value::as_str).filter(|s| !s.is_empty());
        let code = if meta_str("reason") == Some("in_flight_budget_exhausted") {
            Some("in_flight_budget_exhausted".to_owned())
        } else if meta_str("limit_source") == Some("openrouter_in_flight_budget") {
            Some("openrouter_in_flight_budget".to_owned())
        } else if let Some(t) = meta_str("error_type") {
            Some(t.to_owned())
        } else {
            code
        };
        let kind = inner.get("type").and_then(Value::as_str).map(str::to_owned);
        Self { code, status, kind, message }
    }
}

/// Extracts `(code, message)` from an error JSON value: `{"error":{...}}`, the inner object, or a
/// bare string. Codes may be strings (GLM "1302") or numbers (OpenRouter 429).
pub(crate) fn error_from_value(v: &Value) -> (Option<String>, String) {
    let inner = v.get("error").unwrap_or(v);
    if let Some(s) = inner.as_str() {
        return (None, s.to_owned());
    }
    let code = inner.get("code").and_then(scalar_to_string).filter(|c| !c.is_empty());
    let mut message = inner
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| v.get("message").and_then(Value::as_str))
        .or_else(|| v.get("msg").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned();
    // OpenRouter: the upstream provider's own error sits in metadata.raw.
    if let Some(meta) = inner.get("metadata") {
        let provider = meta.get("provider_name").and_then(Value::as_str);
        let raw = meta.get("raw").map(|r| match r {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
        match (provider, raw) {
            (Some(p), Some(r)) if !r.is_empty() => message = format!("{message} [{p}: {}]", snippet(&r, 500)),
            (Some(p), _) => message = format!("{message} [{p}]"),
            (None, Some(r)) if !r.is_empty() => message = format!("{message} [{}]", snippet(&r, 500)),
            _ => {}
        }
    }
    if message.is_empty()
        && let Some(t) = inner.get("type").and_then(Value::as_str)
    {
        message = t.to_owned();
    }
    let code = code.or_else(|| {
        // Z.ai's Anthropic endpoint puts the business code in `type`.
        inner
            .get("type")
            .and_then(Value::as_str)
            .filter(|t| t.len() == 4 && t.bytes().all(|b| b.is_ascii_digit()))
            .map(str::to_owned)
    });
    (code, message)
}

fn scalar_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn snippet(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

fn non_empty(s: Option<Cow<'_, str>>) -> Option<Cow<'_, str>> {
    s.filter(|s| !s.is_empty())
}

/// Length of the longest proper prefix of `tag` that `s` ends with.
fn partial_suffix_len(s: &str, tag: &str) -> usize {
    let max = (tag.len() - 1).min(s.len());
    (1..=max).rev().find(|&k| s.as_bytes().ends_with(&tag.as_bytes()[..k])).unwrap_or(0)
}

#[derive(Deserialize)]
struct Chunk<'a> {
    #[serde(default, borrow)]
    choices: SmallList<Choice<'a>>,
    #[serde(default, borrow)]
    usage: Option<&'a RawValue>,
    #[serde(default, borrow)]
    error: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Choice<'a> {
    /// Non-streaming responses (a server that ignored `stream: true`) carry `message`.
    #[serde(default, borrow, alias = "message")]
    delta: Option<Delta<'a>>,
    #[serde(default, borrow)]
    finish_reason: LenientText<'a>,
}

#[derive(Deserialize)]
struct Delta<'a> {
    #[serde(default, borrow)]
    content: LenientContent<'a>,
    #[serde(default, borrow)]
    reasoning_content: LenientText<'a>,
    /// OpenRouter (and some vLLM builds) name the field `reasoning`.
    #[serde(default, borrow)]
    reasoning: LenientText<'a>,
    /// OpenRouter's structured reasoning; only parsed when no plain reasoning text came along.
    #[serde(default, borrow)]
    reasoning_details: Option<&'a RawValue>,
    #[serde(default, borrow)]
    tool_calls: SmallList<ToolCallDelta<'a>>,
}

/// Visible text of an OpenRouter `reasoning_details` array (`reasoning.text` / `.summary`;
/// encrypted blocks carry nothing readable).
fn reasoning_details_text(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    let mut s = String::new();
    for d in v.as_array()? {
        let text = match d.get("type").and_then(Value::as_str) {
            Some("reasoning.summary") => d.get("summary"),
            Some("reasoning.encrypted") => None,
            _ => d.get("text"),
        };
        if let Some(t) = text.and_then(Value::as_str) {
            s.push_str(t);
        }
    }
    (!s.is_empty()).then_some(s)
}

#[derive(Deserialize)]
struct ToolCallDelta<'a> {
    #[serde(default)]
    index: Option<u32>,
    #[serde(default, borrow)]
    id: LenientText<'a>,
    #[serde(default, borrow)]
    function: Option<FunctionDelta<'a>>,
    /// Gemini: `{"google": {"thought_signature": "..."}}`, to be echoed with the call.
    #[serde(default, borrow)]
    extra_content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct FunctionDelta<'a> {
    #[serde(default, borrow)]
    name: LenientText<'a>,
    #[serde(default, borrow)]
    arguments: LenientArgs<'a>,
}

#[derive(Deserialize)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: LenientU64,
    #[serde(default)]
    completion_tokens: LenientU64,
    #[serde(default)]
    prompt_cache_hit_tokens: LenientU64,
    #[serde(default)]
    prompt_cache_miss_tokens: LenientU64,
    #[serde(default)]
    cached_tokens: LenientU64,
    #[serde(default)]
    prompt_tokens_details: Option<PromptDetails>,
    #[serde(default)]
    completion_tokens_details: Option<CompletionDetails>,
    /// OpenRouter: USD actually billed.
    #[serde(default)]
    cost: LenientF64,
}

#[derive(Deserialize)]
struct PromptDetails {
    #[serde(default)]
    cached_tokens: LenientU64,
}

#[derive(Deserialize)]
struct CompletionDetails {
    #[serde(default)]
    reasoning_tokens: LenientU64,
}

/// A JSON array deserialized without allocating for the first element (deltas almost always
/// carry exactly one choice / one tool call). `null` reads as empty.
struct SmallList<T> {
    first: Option<T>,
    rest: Vec<T>,
}

impl<T> Default for SmallList<T> {
    fn default() -> Self {
        Self { first: None, rest: Vec::new() }
    }
}

impl<T> IntoIterator for SmallList<T> {
    type Item = T;
    type IntoIter = std::iter::Chain<std::option::IntoIter<T>, std::vec::IntoIter<T>>;
    fn into_iter(self) -> Self::IntoIter {
        self.first.into_iter().chain(self.rest)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for SmallList<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = SmallList<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an array or null")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(SmallList::default())
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(SmallList::default())
            }
            fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
                d.deserialize_any(self)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let first = seq.next_element()?;
                let mut rest = Vec::new();
                while let Some(x) = seq.next_element()? {
                    rest.push(x);
                }
                Ok(SmallList { first, rest })
            }
        }
        d.deserialize_any(V(PhantomData))
    }
}

/// A string field that tolerates `null`, numbers, objects (ignored) and arrays of text parts.
/// Borrows from the input when the JSON string has no escapes.
#[derive(Default)]
struct LenientText<'a>(Option<Cow<'a, str>>);

impl<'de: 'a, 'a> Deserialize<'de> for LenientText<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        LenientContent::deserialize_with(d, false).map(|c| LenientText(c.text))
    }
}

/// `delta.content`: a [`LenientText`] whose array form may also carry reasoning. Mistral streams
/// `[{"type":"thinking","thinking":[{"type":"text","text":"..."}]}, {"type":"text","text":"..."}]`;
/// the `thinking` parts land in `thinking` instead of being dropped.
#[derive(Default)]
struct LenientContent<'a> {
    text: Option<Cow<'a, str>>,
    thinking: Option<String>,
}

impl<'de: 'a, 'a> Deserialize<'de> for LenientContent<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::deserialize_with(d, true)
    }
}

impl<'a> LenientContent<'a> {
    fn text(text: Option<Cow<'a, str>>) -> Self {
        Self { text, thinking: None }
    }

    /// Without `route_thinking`, a `thinking` part is an object like any other (only a top-level
    /// `text` is read), as for every field but `content`.
    fn deserialize_with<'de: 'a, D: Deserializer<'de>>(d: D, route_thinking: bool) -> Result<Self, D::Error> {
        struct V<'a> {
            route_thinking: bool,
            _p: PhantomData<&'a ()>,
        }
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = LenientContent<'a>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a string, null or an array of text parts")
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(LenientContent::text(Some(Cow::Borrowed(v))))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(LenientContent::text(Some(Cow::Owned(v.to_owned()))))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(LenientContent::text(Some(Cow::Owned(v))))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LenientContent::default())
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LenientContent::default())
            }
            fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
                d.deserialize_any(self)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(LenientContent::default())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(LenientContent::default())
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(LenientContent::default())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(LenientContent::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut s = String::new();
                let mut thinking = String::new();
                while let Some(part) = seq.next_element::<Value>()? {
                    match &part {
                        Value::String(t) => s.push_str(t),
                        Value::Object(o)
                            if self.route_thinking && o.get("type").and_then(Value::as_str) == Some("thinking") =>
                        {
                            push_thinking(o.get("thinking"), &mut thinking);
                        }
                        Value::Object(o) => {
                            if let Some(t) = o.get("text").and_then(Value::as_str) {
                                s.push_str(t);
                            }
                        }
                        _ => {}
                    }
                }
                Ok(LenientContent {
                    text: (!s.is_empty()).then_some(Cow::Owned(s)),
                    thinking: (!thinking.is_empty()).then_some(thinking),
                })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(LenientContent::default())
            }
        }
        d.deserialize_any(V { route_thinking, _p: PhantomData })
    }
}

/// The readable text of a `thinking` part: its `text` items (reference items carry none), or a
/// plain string.
fn push_thinking(thinking: Option<&Value>, out: &mut String) {
    match thinking {
        Some(Value::String(t)) => out.push_str(t),
        Some(Value::Array(items)) => {
            for item in items {
                match item {
                    Value::String(t) => out.push_str(t),
                    Value::Object(o) => {
                        if let Some(t) = o.get("text").and_then(Value::as_str) {
                            out.push_str(t);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// Tool-call `arguments`: normally a JSON string fragment; some servers send a JSON object,
/// which is re-serialized to a string.
#[derive(Default)]
struct LenientArgs<'a>(Option<Cow<'a, str>>);

impl<'de: 'a, 'a> Deserialize<'de> for LenientArgs<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = LenientArgs<'a>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a JSON string or object")
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(LenientArgs(Some(Cow::Borrowed(v))))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(LenientArgs(Some(Cow::Owned(v.to_owned()))))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(LenientArgs(Some(Cow::Owned(v))))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LenientArgs(None))
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LenientArgs(None))
            }
            fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
                d.deserialize_any(self)
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(LenientArgs(Some(Cow::Owned(v.to_string()))))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(LenientArgs(Some(Cow::Owned(v.to_string()))))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(LenientArgs(Some(Cow::Owned(v.to_string()))))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(LenientArgs(Some(Cow::Owned(v.to_string()))))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                let v = Value::deserialize(de::value::SeqAccessDeserializer::new(seq))?;
                Ok(LenientArgs(Some(Cow::Owned(v.to_string()))))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                let v = Value::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(LenientArgs(Some(Cow::Owned(v.to_string()))))
            }
        }
        d.deserialize_any(V(PhantomData))
    }
}

#[derive(Default)]
struct LenientF64(Option<f64>);

impl<'de> Deserialize<'de> for LenientF64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Ok(LenientF64(match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        }))
    }
}

/// Token counts that may arrive as integers, floats, numeric strings or null.
#[derive(Default)]
struct LenientU64(Option<u64>);

impl<'de> Deserialize<'de> for LenientU64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Ok(LenientU64(match v {
            Value::Number(n) => n.as_u64().or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sse::SseParser;

    const FIXTURE: &str = include_str!("../tests/fixtures/deepseek_flash_tool_call.sse");

    fn run(payloads: &[&str], opts: TranslateOptions, saw_done: bool) -> Result<Vec<StreamEvent>, ProviderError> {
        let mut t = StreamTranslator::new(opts);
        let mut out = VecDeque::new();
        for p in payloads {
            t.push_data(p, &mut out)?;
        }
        t.finish(saw_done || t.is_done(), &mut out)?;
        Ok(out.into_iter().collect())
    }

    fn run_ok(payloads: &[&str]) -> Vec<StreamEvent> {
        run(payloads, TranslateOptions::default(), true).unwrap()
    }

    fn chunk_delta(delta: &str) -> String {
        format!(r#"{{"choices":[{{"index":0,"delta":{delta},"finish_reason":null}}]}}"#)
    }

    fn text(t: &str) -> StreamEvent {
        StreamEvent::TextDelta { text: t.into() }
    }
    fn reasoning(t: &str) -> StreamEvent {
        StreamEvent::ReasoningDelta { text: t.into() }
    }
    fn finish(r: FinishReason) -> StreamEvent {
        StreamEvent::Finish { reason: r }
    }

    fn fixture_events() -> Vec<StreamEvent> {
        let mut parser = SseParser::new();
        let mut t = StreamTranslator::new(TranslateOptions { detect_ds_safety: true, split_think_tags: false });
        let mut out = VecDeque::new();
        for ev in parser.push(FIXTURE.as_bytes()) {
            t.push_data(&ev.data, &mut out).unwrap();
        }
        assert!(t.is_done());
        t.finish(true, &mut out).unwrap();
        out.into_iter().collect()
    }

    #[test]
    fn real_deepseek_tool_call_fixture() {
        let events = fixture_events();
        assert_eq!(
            events[0],
            StreamEvent::ToolCallStart {
                index: 0,
                id: "call_00_ET_rw4Q3F9Z6xRernX34HUZ1859".into(),
                name: "read_file".into()
            }
        );
        let args: String = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolCallArgsDelta { index: 0, delta } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(args, r#"{"path": "notes.txt"}"#);
        let n = events.len();
        assert_eq!(
            events[n - 2],
            StreamEvent::Usage {
                usage: Usage {
                    input_tokens: 308,
                    output_tokens: 39,
                    reasoning_tokens: 0,
                    cache_read_tokens: 0,
                    cache_miss_tokens: 308,
                    cost_usd: None,
                    estimated: false,
                }
            }
        );
        assert_eq!(events[n - 1], finish(FinishReason::ToolCalls));
        // No event for the empty role chunk or empty content.
        assert!(
            !events.iter().any(|e| matches!(e, StreamEvent::TextDelta { .. } | StreamEvent::ReasoningDelta { .. }))
        );
    }

    #[test]
    fn reasoning_then_text_skips_nulls_and_empties() {
        let events = run_ok(&[
            &chunk_delta(r#"{"role":"assistant","content":null,"reasoning_content":""}"#),
            &chunk_delta(r#"{"content":null,"reasoning_content":"We"}"#),
            &chunk_delta(r#"{"content":null,"reasoning_content":" think"}"#),
            &chunk_delta(r#"{"content":"","reasoning_content":null}"#),
            &chunk_delta(r#"{"content":"Hi \"there\" é","reasoning_content":null}"#),
            r#"{"choices":[{"index":0,"delta":{"content":""},"finish_reason":"stop"}],"usage":null}"#,
            "[DONE]",
        ]);
        assert_eq!(
            events,
            vec![reasoning("We"), reasoning(" think"), text("Hi \"there\" é"), finish(FinishReason::Stop)]
        );
    }

    #[test]
    fn openrouter_reasoning_field_and_no_duplication() {
        let events = run_ok(&[
            &chunk_delta(r#"{"reasoning":"a"}"#),
            &chunk_delta(r#"{"reasoning_content":"b","reasoning":"b"}"#),
            &chunk_delta(r#"{"content":"c"}"#),
            "[DONE]",
        ]);
        assert_eq!(events, vec![reasoning("a"), reasoning("b"), text("c"), finish(FinishReason::Stop)]);
    }

    #[test]
    fn openrouter_reasoning_details_fallback() {
        let events = run_ok(&[
            &chunk_delta(
                r#"{"content":"","role":"assistant","reasoning":"We","reasoning_details":[{"type":"reasoning.text","text":"We","format":"unknown","index":0}]}"#,
            ),
            &chunk_delta(
                r#"{"content":null,"reasoning_details":[{"type":"reasoning.summary","summary":" sum","index":0},{"type":"reasoning.encrypted","data":"xyz"}]}"#,
            ),
            &chunk_delta(r#"{"content":"391","role":"assistant"}"#),
            r#"{"choices":[{"index":0,"delta":{"content":"","role":"assistant","reasoning":null},"finish_reason":"stop","native_finish_reason":"stop"}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"","role":"assistant"},"finish_reason":"stop","native_finish_reason":"stop"}],"usage":{"prompt_tokens":53,"completion_tokens":22,"total_tokens":75,"cost":0.000021189,"is_byok":false,"prompt_tokens_details":{"cached_tokens":0,"cache_write_tokens":0},"completion_tokens_details":{"reasoning_tokens":19}}}"#,
            "[DONE]",
        ]);
        assert_eq!(events[0], reasoning("We"));
        assert_eq!(events[1], reasoning(" sum"));
        assert_eq!(events[2], text("391"));
        assert_eq!(
            events[3],
            StreamEvent::Usage {
                usage: Usage {
                    input_tokens: 53,
                    output_tokens: 22,
                    reasoning_tokens: 19,
                    cache_read_tokens: 0,
                    cache_miss_tokens: 53,
                    cost_usd: Some(0.000021189),
                    estimated: false,
                }
            }
        );
        assert_eq!(events[4], finish(FinishReason::Stop));
        assert_eq!(events.len(), 5);
    }

    #[test]
    fn whitespace_before_reasoning_is_dropped() {
        let events = run_ok(&[
            &chunk_delta(r#"{"content":" "}"#),
            &chunk_delta(r#"{"reasoning":"think"}"#),
            &chunk_delta(r#"{"content":" 391"}"#),
            "[DONE]",
        ]);
        assert_eq!(events, vec![reasoning("think"), text(" 391"), finish(FinishReason::Stop)]);
        // Leading newlines of a real answer are kept.
        let events = run_ok(&[&chunk_delta(r#"{"content":"\n\n"}"#), &chunk_delta(r#"{"content":"Hi"}"#), "[DONE]"]);
        assert_eq!(events, vec![text("\n\nHi"), finish(FinishReason::Stop)]);
        // A whitespace-only answer is still an answer.
        let events = run_ok(&[&chunk_delta(r#"{"content":"\n"}"#), "[DONE]"]);
        assert_eq!(events, vec![text("\n"), finish(FinishReason::Stop)]);
    }

    #[test]
    fn first_finish_reason_wins() {
        let events = run_ok(&[
            &chunk_delta(r#"{"content":"x"}"#),
            r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
            "[DONE]",
        ]);
        assert_eq!(events.last(), Some(&finish(FinishReason::Length)));
    }

    #[test]
    fn api_error_codes() {
        let v: Value = serde_json::from_str(
            r#"{"error":{"code":402,"message":"budget","metadata":{"limit_source":"openrouter_in_flight_budget","reason":"in_flight_budget_exhausted"}}}"#,
        )
        .unwrap();
        let e = ApiError::from_value(&v);
        assert_eq!((e.code.as_deref(), e.status), (Some("in_flight_budget_exhausted"), Some(402)));
        let v: Value = serde_json::from_str(
            r#"{"error":{"code":429,"message":"Rate limit exceeded","metadata":{"error_type":"rate_limit_exceeded"}}}"#,
        )
        .unwrap();
        let e = ApiError::from_value(&v);
        assert_eq!((e.code.as_deref(), e.status), (Some("rate_limit_exceeded"), Some(429)));
        let v: Value = serde_json::from_str(r#"{"error":{"code":"1302","message":"x"}}"#).unwrap();
        let e = ApiError::from_value(&v);
        assert_eq!((e.code.as_deref(), e.status), (Some("1302"), None));
        let v: Value = serde_json::from_str(r#"{"error":{"code":1302,"message":"x"}}"#).unwrap();
        assert_eq!(ApiError::from_value(&v).status, None, "4-digit codes are not HTTP statuses");
    }

    #[test]
    fn usage_after_finish_chunk_is_emitted_before_finish() {
        let events = run_ok(&[
            &chunk_delta(r#"{"content":"x"}"#),
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":4},"completion_tokens_details":{"reasoning_tokens":2}}}"#,
            "[DONE]",
        ]);
        assert_eq!(
            events,
            vec![
                text("x"),
                StreamEvent::Usage {
                    usage: Usage {
                        input_tokens: 10,
                        output_tokens: 5,
                        reasoning_tokens: 2,
                        cache_read_tokens: 4,
                        cache_miss_tokens: 6,
                        cost_usd: None,
                        estimated: false,
                    }
                },
                finish(FinishReason::Length),
            ]
        );
    }

    #[test]
    fn usage_field_variants() {
        // DeepSeek split wins over details.
        let u = parse_usage(r#"{"prompt_tokens":100,"completion_tokens":1,"prompt_cache_hit_tokens":64,"prompt_cache_miss_tokens":36,"prompt_tokens_details":{"cached_tokens":1}}"#).unwrap();
        assert_eq!((u.cache_read_tokens, u.cache_miss_tokens), (64, 36));
        // GLM: details only.
        let u = parse_usage(r#"{"prompt_tokens":1075,"completion_tokens":241,"prompt_tokens_details":{"cached_tokens":1024},"completion_tokens_details":{"reasoning_tokens":0}}"#).unwrap();
        assert_eq!((u.input_tokens, u.cache_read_tokens, u.cache_miss_tokens), (1075, 1024, 51));
        // Top-level cached_tokens fallback, floats and strings tolerated.
        let u = parse_usage(
            r#"{"prompt_tokens":10.0,"completion_tokens":"3","cached_tokens":2,"completion_tokens_details":null}"#,
        )
        .unwrap();
        assert_eq!((u.input_tokens, u.output_tokens, u.cache_read_tokens, u.cache_miss_tokens), (10, 3, 2, 8));
        // Nothing cached: miss = prompt.
        let u = parse_usage(r#"{"prompt_tokens":7,"completion_tokens":1}"#).unwrap();
        assert_eq!((u.cache_read_tokens, u.cache_miss_tokens), (0, 7));
        // Inconsistent numbers never underflow.
        let u = parse_usage(r#"{"prompt_tokens":1,"prompt_tokens_details":{"cached_tokens":5}}"#).unwrap();
        assert_eq!(u.cache_miss_tokens, 0);
    }

    #[test]
    fn unparseable_usage_is_ignored() {
        let events = run_ok(&[&chunk_delta(r#"{"content":"x"}"#), r#"{"choices":[],"usage":"n/a"}"#, "[DONE]"]);
        assert_eq!(events, vec![text("x"), finish(FinishReason::Stop)]);
    }

    #[test]
    fn finish_reason_mapping() {
        for (s, r) in [
            ("stop", FinishReason::Stop),
            ("tool_calls", FinishReason::ToolCalls),
            ("length", FinishReason::Length),
            ("content_filter", FinishReason::ContentFilter),
            ("insufficient_system_resource", FinishReason::Error),
            ("sensitive", FinishReason::ContentFilter),
            ("network_error", FinishReason::Error),
            ("model_context_window_exceeded", FinishReason::Error),
            ("error", FinishReason::Error),
            ("aborted", FinishReason::Error),
            ("weird_new_reason", FinishReason::Unknown),
        ] {
            assert_eq!(map_finish_reason(s), r, "{s}");
        }
    }

    /// Feeds payloads, then `finish(true)`; returns every queued event and the result.
    fn run_all(payloads: &[&str]) -> (Vec<StreamEvent>, Result<(), ProviderError>, StreamTranslator) {
        let mut t = StreamTranslator::new(TranslateOptions::default());
        let mut out = VecDeque::new();
        for p in payloads {
            t.push_data(p, &mut out).unwrap();
        }
        let res = t.finish(true, &mut out);
        (out.into_iter().collect(), res, t)
    }

    #[test]
    fn error_finish_reasons_end_in_an_error_not_a_silent_finish() {
        for reason in ["insufficient_system_resource", "network_error", "aborted", "error"] {
            let finish_chunk = format!(
                r#"{{"choices":[{{"delta":{{}},"finish_reason":"{reason}"}}],"usage":{{"prompt_tokens":10,"completion_tokens":2}}}}"#
            );
            let (events, res, t) = run_all(&[&chunk_delta(r#"{"content":"x"}"#), &finish_chunk, "[DONE]"]);
            assert_eq!(t.interrupted_reason(), Some(reason));
            match res {
                Err(ProviderError::Stream(m)) => assert!(m.contains(reason) && m.contains("interrupted"), "{m}"),
                other => panic!("{reason}: {other:?}"),
            }
            // The partial answer and the billed usage are kept; no Finish event.
            assert_eq!(events[0], text("x"));
            assert!(matches!(events[1], StreamEvent::Usage { usage } if usage.output_tokens == 2), "{events:?}");
            assert_eq!(events.len(), 2, "{events:?}");
        }
        // Before any output (DeepSeek under load: role chunk, then the finish reason).
        let (events, res, t) = run_all(&[
            &chunk_delta(r#"{"role":"assistant","content":""}"#),
            r#"{"choices":[{"delta":{},"finish_reason":"insufficient_system_resource"}]}"#,
            "[DONE]",
        ]);
        assert!(events.is_empty() && res.is_err() && !t.produced_output(), "{events:?} {res:?}");
        // Normal reasons are not "interrupted".
        let length = r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#;
        let (events, res, t) = run_all(&[&chunk_delta(r#"{"content":"x"}"#), length]);
        assert!(res.is_ok() && t.interrupted_reason().is_none());
        assert_eq!(events.last(), Some(&finish(FinishReason::Length)));
    }

    #[test]
    fn context_window_exceeded_is_a_context_overflow_error_not_length() {
        let (events, res, _) = run_all(&[
            &chunk_delta(r#"{"reasoning_content":"thinking..."}"#),
            r#"{"choices":[{"delta":{},"finish_reason":"model_context_window_exceeded"}]}"#,
            "[DONE]",
        ]);
        assert_eq!(events, vec![reasoning("thinking...")]);
        let err = res.unwrap_err();
        assert!(err.is_context_overflow(), "{err:?}");
        assert!(!err.to_string().contains("output token"), "{err}");
    }

    #[test]
    fn done_without_finish() {
        let events = run_ok(&[&chunk_delta(r#"{"content":"partial"}"#), "[DONE]"]);
        assert_eq!(events, vec![text("partial"), finish(FinishReason::Stop)]);
        let err =
            run(&[&chunk_delta(r#"{"role":"assistant","content":""}"#), "[DONE]"], TranslateOptions::default(), true)
                .unwrap_err();
        assert!(matches!(err, ProviderError::Stream(_)), "{err:?}");
    }

    #[test]
    fn eof_without_done_or_finish_is_network_error() {
        let err = run(&[&chunk_delta(r#"{"content":"x"}"#)], TranslateOptions::default(), false).unwrap_err();
        assert!(matches!(err, ProviderError::Network(_)), "{err:?}");
        // With a finish reason, EOF without [DONE] is a normal end.
        let events = run(
            &[&chunk_delta(r#"{"content":"x"}"#), r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#],
            TranslateOptions::default(),
            false,
        )
        .unwrap();
        assert_eq!(events, vec![text("x"), finish(FinishReason::Stop)]);
    }

    #[test]
    fn mid_stream_error_payload() {
        let mut t = StreamTranslator::new(TranslateOptions::default());
        let mut out = VecDeque::new();
        t.push_data(&chunk_delta(r#"{"content":"x"}"#), &mut out).unwrap();
        let err = t
            .push_data(r#"{"error":{"code":"1305","message":"The service may be temporarily overloaded"}}"#, &mut out)
            .unwrap_err();
        match err {
            ProviderError::Stream(m) => assert!(m.contains("overloaded") && m.contains("1305"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(t.last_error_code(), Some("1305"));
        // OpenRouter style with metadata.
        let mut t = StreamTranslator::new(TranslateOptions::default());
        let err = t
            .push_data(
                r#"{"id":"x","error":{"code":502,"message":"Provider returned error","metadata":{"provider_name":"Z.AI","raw":"upstream boom"}},"choices":[{"delta":{"content":""},"finish_reason":"error"}]}"#,
                &mut out,
            )
            .unwrap_err();
        match err {
            ProviderError::Stream(m) => {
                assert!(m.contains("Z.AI") && m.contains("upstream boom") && m.contains("502"), "{m}")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(t.last_error_code(), Some("502"));
    }

    #[test]
    fn a_rate_limit_inside_an_answer_is_a_429() {
        let error = |json: &str| StreamTranslator::new(TranslateOptions::default()).push_data(json, &mut VecDeque::new()).unwrap_err();
        for json in [
            r#"{"error":{"code":429,"message":"Provider returned error"}}"#,
            r#"{"error":{"code":"1302","message":"too many requests at once"}}"#,
            r#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#,
            r#"{"error":{"code":"rate_limit_exceeded","message":"slow down"}}"#,
        ] {
            let e = error(json);
            assert!(e.status() == Some(429) && e.is_outage(), "{json}: {e:?}");
        }
        for json in [
            r#"{"error":{"code":502,"message":"upstream said 429"}}"#,
            r#"{"error":{"message":"rate limit, maybe"}}"#,
            r#"{"error":{"code":"1305","message":"overloaded"}}"#,
            r#"{"error":{"code":"1308","type":"rate_limit_error","message":"your plan is used up"}}"#,
        ] {
            assert!(matches!(error(json), ProviderError::Stream(_)), "{json}");
        }
    }

    #[test]
    fn invalid_json_is_decode_error() {
        let err = run(&["{not json"], TranslateOptions::default(), true).unwrap_err();
        assert!(matches!(err, ProviderError::Decode(_)));
    }

    #[test]
    fn unknown_fields_and_ping_chunks_are_ignored() {
        let events = run_ok(&[
            r#"{"type":"ping"}"#,
            r#"{"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"a","extra":{"x":[1,2]}},"logprobs":null,"native_finish_reason":null}],"system_fingerprint":"f"}"#,
            "  ",
            "[DONE]",
        ]);
        assert_eq!(events, vec![text("a"), finish(FinishReason::Stop)]);
    }

    #[test]
    fn content_as_array_of_parts() {
        let events =
            run_ok(&[&chunk_delta(r#"{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}"#), "[DONE]"]);
        assert_eq!(events, vec![text("ab"), finish(FinishReason::Stop)]);
    }

    #[test]
    fn mistral_thinking_chunks_are_reasoning() {
        // docs.mistral.ai/capabilities/reasoning: a list with a ThinkChunk while it thinks, one list
        // with the closing ThinkChunk and the first TextChunk, then plain strings.
        let think = |t: &str| format!(r#"{{"type":"thinking","thinking":[{{"type":"text","text":"{t}"}}]}}"#);
        let payloads = [
            chunk_delta(&format!(r#"{{"role":"assistant","content":[{}]}}"#, think("Two"))),
            chunk_delta(&format!(r#"{{"content":[{}]}}"#, think(" plus two"))),
            chunk_delta(
                r#"{"content":[{"type":"thinking","thinking":[{"type":"text","text":"."}],"closed":true},{"type":"text","text":"It is"}]}"#,
            ),
            chunk_delta(r#"{"content":" 4."}"#),
            "[DONE]".to_owned(),
        ];
        let payloads: Vec<&str> = payloads.iter().map(String::as_str).collect();
        let want = vec![
            reasoning("Two"),
            reasoning(" plus two"),
            reasoning("."),
            text("It is"),
            text(" 4."),
            finish(FinishReason::Stop),
        ];
        assert_eq!(run_ok(&payloads), want);
        let generic = TranslateOptions { detect_ds_safety: false, split_think_tags: true };
        assert_eq!(run(&payloads, generic, true).unwrap(), want, "the <think> splitter leaves them alone");

        // Not streamed (`message`): the same split.
        let events = run_ok(&[
            r#"{"choices":[{"index":0,"message":{"role":"assistant","content":[{"type":"thinking","thinking":[{"type":"text","text":"why"}]},{"type":"text","text":"because"}],"tool_calls":null},"finish_reason":"stop"}]}"#,
        ]);
        assert_eq!(events, vec![reasoning("why"), text("because"), finish(FinishReason::Stop)]);
    }

    #[test]
    fn thinking_chunk_shapes_and_the_other_fields_stay_as_they_were() {
        // Reference items carry no text, a plain-string `thinking` is read too, and `signature` /
        // `closed` are ignored.
        let events = run_ok(&[
            &chunk_delta(
                r#"{"content":[{"type":"thinking","thinking":[{"type":"text","text":"a"},{"type":"reference","reference_ids":[1]},{"type":"tool_reference","tool":"web_search","title":"t"},{"type":"text","text":"b"}],"signature":null,"closed":true}]}"#,
            ),
            &chunk_delta(r#"{"content":[{"type":"thinking","thinking":"c"}]}"#),
            &chunk_delta(r#"{"content":[{"type":"thinking","thinking":[]},{"type":"text","text":"d"}]}"#),
            "[DONE]",
        ]);
        assert_eq!(events, vec![reasoning("ab"), reasoning("c"), text("d"), finish(FinishReason::Stop)]);

        // One dialect per delta: a reasoning field wins over thinking chunks with the same text.
        let events = run_ok(&[
            &chunk_delta(
                r#"{"reasoning_content":"x","content":[{"type":"thinking","thinking":[{"type":"text","text":"x"}]},{"type":"text","text":"y"}]}"#,
            ),
            "[DONE]",
        ]);
        assert_eq!(events, vec![reasoning("x"), text("y"), finish(FinishReason::Stop)]);

        // Only `content` routes thinking parts: anywhere else they are objects without `text`, as before.
        let events = run_ok(&[
            &chunk_delta(
                r#"{"reasoning_content":[{"type":"thinking","thinking":[{"type":"text","text":"x"}]},{"type":"thinking","text":"t"}],"content":"y"}"#,
            ),
            "[DONE]",
        ]);
        assert_eq!(events, vec![reasoning("t"), text("y"), finish(FinishReason::Stop)]);
    }

    #[test]
    fn whole_tool_call_in_one_chunk() {
        let events = run_ok(&[
            &chunk_delta(
                r#"{"role":"assistant","tool_calls":[{"id":"tool-064305c5","index":0,"type":"function","function":{"name":"get_weather","arguments":"{\"city\": \"Paris\"}"}}]}"#,
            ),
            r#"{"choices":[{"index":0,"finish_reason":"tool_calls","delta":{"role":"assistant","content":""}}],"usage":{"prompt_tokens":222,"completion_tokens":96}}"#,
            "[DONE]",
        ]);
        assert_eq!(
            events[0],
            StreamEvent::ToolCallStart { index: 0, id: "tool-064305c5".into(), name: "get_weather".into() }
        );
        assert_eq!(events[1], StreamEvent::ToolCallArgsDelta { index: 0, delta: r#"{"city": "Paris"}"#.into() });
        assert!(matches!(events[2], StreamEvent::Usage { .. }));
        assert_eq!(events[3], finish(FinishReason::ToolCalls));
    }

    #[test]
    fn name_before_id_buffers_arguments() {
        let events = run_ok(&[
            &chunk_delta(r#"{"tool_calls":[{"index":0,"function":{"name":"edit","arguments":"{\"a\""}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"index":0,"function":{"arguments":":1"}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"index":0,"id":"call_late","function":{"arguments":"}"}}]}"#),
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            "[DONE]",
        ]);
        assert_eq!(
            events,
            vec![
                StreamEvent::ToolCallStart { index: 0, id: "call_late".into(), name: "edit".into() },
                StreamEvent::ToolCallArgsDelta { index: 0, delta: r#"{"a":1}"#.into() },
                finish(FinishReason::ToolCalls),
            ]
        );
    }

    #[test]
    fn missing_id_gets_synthesized_at_finish() {
        let events = run_ok(&[
            &chunk_delta(r#"{"tool_calls":[{"index":2,"function":{"name":"list","arguments":"{}"}}]}"#),
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            "[DONE]",
        ]);
        assert_eq!(
            events,
            vec![
                StreamEvent::ToolCallStart { index: 2, id: "call_2".into(), name: "list".into() },
                StreamEvent::ToolCallArgsDelta { index: 2, delta: "{}".into() },
                finish(FinishReason::ToolCalls),
            ]
        );
    }

    #[test]
    fn parallel_calls_and_glm_continuations_without_id() {
        let events = run_ok(&[
            &chunk_delta(
                r#"{"tool_calls":[{"id":"a","index":0,"type":"function","function":{"name":"read","arguments":"{\""}}]}"#,
            ),
            &chunk_delta(r#"{"tool_calls":[{"index":0,"type":"function","function":{"arguments":"p\":1}"}}]}"#),
            &chunk_delta(
                r#"{"tool_calls":[{"id":"b","index":1,"type":"function","function":{"name":"grep","arguments":""}},{"index":1,"function":{"arguments":"{}"}}]}"#,
            ),
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            "[DONE]",
        ]);
        assert_eq!(
            events,
            vec![
                StreamEvent::ToolCallStart { index: 0, id: "a".into(), name: "read".into() },
                StreamEvent::ToolCallArgsDelta { index: 0, delta: "{\"".into() },
                StreamEvent::ToolCallArgsDelta { index: 0, delta: "p\":1}".into() },
                StreamEvent::ToolCallStart { index: 1, id: "b".into(), name: "grep".into() },
                StreamEvent::ToolCallArgsDelta { index: 1, delta: "{}".into() },
                finish(FinishReason::ToolCalls),
            ]
        );
    }

    #[test]
    fn tool_calls_without_index() {
        let events = run_ok(&[
            &chunk_delta(r#"{"tool_calls":[{"id":"x1","function":{"name":"a","arguments":"{}"}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"id":"x2","function":{"name":"b","arguments":"{"}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"function":{"arguments":"}"}}]}"#),
            "[DONE]",
        ]);
        assert_eq!(
            events,
            vec![
                StreamEvent::ToolCallStart { index: 0, id: "x1".into(), name: "a".into() },
                StreamEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                StreamEvent::ToolCallStart { index: 1, id: "x2".into(), name: "b".into() },
                StreamEvent::ToolCallArgsDelta { index: 1, delta: "{".into() },
                StreamEvent::ToolCallArgsDelta { index: 1, delta: "}".into() },
                finish(FinishReason::ToolCalls),
            ]
        );
    }

    #[test]
    fn gemini_thought_signatures_ride_with_their_call() {
        // Gemini's OpenAI-compatible stream: whole calls in one chunk, no `index`, and only the
        // first of parallel calls signed.
        let sig = serde_json::json!({"google": {"thought_signature": "CiQBjz1rX3sig=="}});
        let chunk = serde_json::json!({"choices": [{"delta": {"role": "assistant", "tool_calls": [
            {"extra_content": sig, "function": {"arguments": "{\"path\":\"a.rs\"}", "name": "read"}, "id": "function-call-1", "type": "function"},
            {"function": {"arguments": "{}", "name": "list"}, "id": "function-call-2", "type": "function"},
        ]}, "finish_reason": "tool_calls", "index": 0}], "model": "gemini-3-flash", "object": "chat.completion.chunk"});
        let events = run_ok(&[&chunk.to_string(), "[DONE]"]);
        assert_eq!(
            events,
            vec![
                StreamEvent::ToolCallStart { index: 0, id: "function-call-1".into(), name: "read".into() },
                StreamEvent::ToolCallArgsDelta { index: 0, delta: r#"{"path":"a.rs"}"#.into() },
                StreamEvent::ToolCallExtra { index: 0, extra: serde_json::json!({ "extra_content": sig }) },
                StreamEvent::ToolCallStart { index: 1, id: "function-call-2".into(), name: "list".into() },
                StreamEvent::ToolCallArgsDelta { index: 1, delta: "{}".into() },
                finish(FinishReason::ToolCalls),
            ]
        );

        // Before the call can be announced the extras wait for it; later pieces merge in, and
        // each event carries everything so far. `null` adds nothing.
        let events = run_ok(&[
            &chunk_delta(r#"{"tool_calls":[{"index":0,"id":"c","extra_content":{"google":{"thought_signature":"AAA"}}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"index":0,"function":{"name":"read","arguments":"{}"}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"index":0,"extra_content":{"google":{"more":1}}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"index":0,"extra_content":null}]}"#),
            "[DONE]",
        ]);
        assert_eq!(
            events,
            vec![
                StreamEvent::ToolCallStart { index: 0, id: "c".into(), name: "read".into() },
                StreamEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                StreamEvent::ToolCallExtra {
                    index: 0,
                    extra: serde_json::json!({"extra_content": {"google": {"thought_signature": "AAA"}}}),
                },
                StreamEvent::ToolCallExtra {
                    index: 0,
                    extra: serde_json::json!({"extra_content": {"google": {"thought_signature": "AAA", "more": 1}}}),
                },
                finish(FinishReason::ToolCalls),
            ]
        );

        // A call announced only at the end of the stream (it never got an id) keeps its extras.
        let events = run_ok(&[
            &chunk_delta(r#"{"tool_calls":[{"index":0,"function":{"name":"read"},"extra_content":{"google":{"thought_signature":"B"}}}]}"#),
            "[DONE]",
        ]);
        assert_eq!(
            events,
            vec![
                StreamEvent::ToolCallStart { index: 0, id: "call_0".into(), name: "read".into() },
                StreamEvent::ToolCallExtra {
                    index: 0,
                    extra: serde_json::json!({"extra_content": {"google": {"thought_signature": "B"}}}),
                },
                finish(FinishReason::ToolCalls),
            ]
        );
    }

    #[test]
    fn parallel_calls_sharing_one_wire_index() {
        let events = run_ok(&[
            &chunk_delta(r#"{"tool_calls":[{"index":0,"id":"a","function":{"name":"read","arguments":"{\"p\":"}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"index":0,"id":"b","function":{"name":"grep","arguments":"{\"q\":"}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"index":0,"function":{"arguments":"2}"}}]}"#),
            "[DONE]",
        ]);
        assert_eq!(
            events,
            vec![
                StreamEvent::ToolCallStart { index: 0, id: "a".into(), name: "read".into() },
                StreamEvent::ToolCallArgsDelta { index: 0, delta: "{\"p\":".into() },
                StreamEvent::ToolCallArgsDelta { index: 0, delta: "1}".into() },
                StreamEvent::ToolCallStart { index: 1, id: "b".into(), name: "grep".into() },
                StreamEvent::ToolCallArgsDelta { index: 1, delta: "{\"q\":".into() },
                StreamEvent::ToolCallArgsDelta { index: 1, delta: "2}".into() },
                finish(FinishReason::ToolCalls),
            ]
        );
        // Repeating the same id at the same index is just a continuation.
        let events = run_ok(&[
            &chunk_delta(r#"{"tool_calls":[{"index":0,"id":"a","function":{"name":"read","arguments":"{"}}]}"#),
            &chunk_delta(r#"{"tool_calls":[{"index":0,"id":"a","function":{"arguments":"}"}}]}"#),
            "[DONE]",
        ]);
        assert_eq!(events.len(), 4);
    }

    #[test]
    fn object_arguments_are_serialized() {
        let events = run_ok(&[
            &chunk_delta(
                r#"{"tool_calls":[{"id":"t","index":0,"function":{"name":"w","arguments":{"city":"Paris"}}}]}"#,
            ),
            "[DONE]",
        ]);
        assert_eq!(events[1], StreamEvent::ToolCallArgsDelta { index: 0, delta: r#"{"city":"Paris"}"#.into() });
    }

    #[test]
    fn non_streaming_message_body_is_translated() {
        let body = r#"{"id":"x","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"Hello","reasoning_content":"think","tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"f","arguments":"{}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#;
        let events = run(&[body], TranslateOptions::default(), true).unwrap();
        assert_eq!(events[0], reasoning("think"));
        assert_eq!(events[1], text("Hello"));
        assert!(matches!(events[2], StreamEvent::ToolCallStart { .. }));
        assert_eq!(events.last(), Some(&finish(FinishReason::ToolCalls)));
    }

    #[test]
    fn ds_safety_leak_is_detected_without_reasoning() {
        let opts = TranslateOptions { detect_ds_safety: true, split_think_tags: false };
        let err = run(
            &[
                &chunk_delta(r#"{"content":"Hi! 👋 How can"}"#),
                &chunk_delta(r#"{"content":"<ds_saf"}"#),
                &chunk_delta(r#"{"content":"ety>[x]"}"#),
            ],
            opts,
            true,
        )
        .unwrap_err();
        assert!(err.should_retry_without_thinking(), "{err:?}");
        let err = run(&[&chunk_delta(r#"{"content":"a<ds_safety>b"}"#)], opts, true).unwrap_err();
        assert!(err.should_retry_without_thinking());
        // Split at every position of the tag across two deltas.
        let full = "ok <ds_safety>";
        for i in 1..full.len() {
            let (a, b) = full.split_at(i);
            let err = run(
                &[&chunk_delta(&format!(r#"{{"content":"{a}"}}"#)), &chunk_delta(&format!(r#"{{"content":"{b}"}}"#))],
                opts,
                true,
            )
            .unwrap_err();
            assert!(err.should_retry_without_thinking(), "split {i}");
        }
        // Many tiny deltas.
        let payloads: Vec<String> =
            "x<ds_safety>".chars().map(|c| chunk_delta(&format!(r#"{{"content":"{c}"}}"#))).collect();
        let refs: Vec<&str> = payloads.iter().map(String::as_str).collect();
        assert!(run(&refs, opts, true).unwrap_err().should_retry_without_thinking());
    }

    #[test]
    fn ds_safety_is_not_flagged_after_real_reasoning_or_when_disabled() {
        let opts = TranslateOptions { detect_ds_safety: true, split_think_tags: false };
        let events = run(
            &[
                &chunk_delta(r#"{"reasoning_content":"the user asks about the <ds_safety> quirk"}"#),
                &chunk_delta(r#"{"content":"It is <ds_safety>."}"#),
                "[DONE]",
            ],
            opts,
            true,
        )
        .unwrap();
        assert_eq!(events.len(), 3);
        let events =
            run(&[&chunk_delta(r#"{"content":"<ds_safety>"}"#), "[DONE]"], TranslateOptions::default(), true).unwrap();
        assert_eq!(events[0], text("<ds_safety>"));
    }

    #[test]
    fn think_tags_are_split_into_reasoning() {
        let opts = TranslateOptions { detect_ds_safety: false, split_think_tags: true };
        let pieces = ["\n<thi", "nk>I should", " answer</th", "ink>\n\nThe answer", " is 4."];
        let payloads: Vec<String> =
            pieces.iter().map(|p| chunk_delta(&serde_json::json!({ "content": p }).to_string())).collect();
        let mut refs: Vec<&str> = payloads.iter().map(String::as_str).collect();
        refs.push("[DONE]");
        let events = run(&refs, opts, true).unwrap();
        let r: String = events
            .iter()
            .filter_map(|e| if let StreamEvent::ReasoningDelta { text } = e { Some(text.as_str()) } else { None })
            .collect();
        let t: String = events
            .iter()
            .filter_map(|e| if let StreamEvent::TextDelta { text } = e { Some(text.as_str()) } else { None })
            .collect();
        assert_eq!(r, "I should answer");
        assert_eq!(t, "The answer is 4.");
        assert_eq!(events.last(), Some(&finish(FinishReason::Stop)));
    }

    #[test]
    fn think_split_passes_plain_text_through() {
        let opts = TranslateOptions { detect_ds_safety: false, split_think_tags: true };
        let events = run(
            &[&chunk_delta(r#"{"content":"<b>bold</b>"}"#), &chunk_delta(r#"{"content":" <think>"}"#), "[DONE]"],
            opts,
            true,
        )
        .unwrap();
        assert_eq!(events, vec![text("<b>bold</b>"), text(" <think>"), finish(FinishReason::Stop)]);
        // A lone "<" that turns out not to be a tag is released.
        let events =
            run(&[&chunk_delta(r#"{"content":"<"}"#), &chunk_delta(r#"{"content":"3"}"#), "[DONE]"], opts, true)
                .unwrap();
        assert_eq!(events, vec![text("<3"), finish(FinishReason::Stop)]);
        // Unterminated think block at the end becomes reasoning.
        let events = run(&[&chunk_delta(r#"{"content":"<think>hmm"}"#), "[DONE]"], opts, true).unwrap();
        assert_eq!(events, vec![reasoning("hmm"), finish(FinishReason::Stop)]);
    }

    #[test]
    fn long_whitespace_runs_stay_linear() {
        let opts = TranslateOptions { detect_ds_safety: true, split_think_tags: true };
        let mut t = StreamTranslator::new(opts);
        let mut out = VecDeque::new();
        let ws = chunk_delta(r#"{"content":"\n"}"#);
        let started = std::time::Instant::now();
        for _ in 0..50_000 {
            t.push_data(&ws, &mut out).unwrap();
        }
        t.push_data(&chunk_delta(r#"{"content":"end"}"#), &mut out).unwrap();
        t.finish(true, &mut out).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
        match &out[0] {
            StreamEvent::TextDelta { text } => assert_eq!(text.len(), 50_003),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn error_value_shapes() {
        let v: Value = serde_json::from_str(r#"{"error":{"message":"bad (request_id: 1)","type":"invalid_request_error","param":null,"code":"invalid_request_error"}}"#).unwrap();
        assert_eq!(error_from_value(&v), (Some("invalid_request_error".into()), "bad (request_id: 1)".into()));
        let v: Value = serde_json::from_str(r#"{"error":{"code":"1302","message":"rate"}}"#).unwrap();
        assert_eq!(error_from_value(&v), (Some("1302".into()), "rate".into()));
        let v: Value = serde_json::from_str(r#"{"error":{"message":"m","type":"1001"}}"#).unwrap();
        assert_eq!(error_from_value(&v).0.as_deref(), Some("1001"));
        let v: Value = serde_json::from_str(r#"{"error":"plain"}"#).unwrap();
        assert_eq!(error_from_value(&v), (None, "plain".into()));
        let v: Value = serde_json::from_str(r#"{"code":1000,"msg":"Authentication Failed","success":false}"#).unwrap();
        assert_eq!(error_from_value(&v), (Some("1000".into()), "Authentication Failed".into()));
    }

    #[test]
    fn snippet_respects_char_boundaries() {
        assert_eq!(snippet("héllo", 2), "h…");
        assert_eq!(snippet("abc", 5), "abc");
    }

    #[test]
    fn repetition_loop_in_text_or_reasoning_triggers_garbled_retry() {
        let opts = TranslateOptions { detect_ds_safety: true, split_think_tags: false };
        // Direct token-stall loop (" the" repeated for a few hundred tokens).
        let mut chunks: Vec<String> = vec![chunk_delta(r#"{"content":"The /tmp/rt-deep.dat is binary"}"#)];
        for _ in 0..400 {
            chunks.push(chunk_delta(r#"{"content":" the"}"#));
        }
        let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
        let err = run(&refs, opts, true).unwrap_err();
        assert!(err.should_retry_without_thinking(), "{err:?}");

        // Phrase loop ("The **the **the **the **the.\n\n" over and over).
        let mut chunks: Vec<String> = vec![chunk_delta(r#"{"content":"Let me run the check.\n\n"}"#)];
        for _ in 0..80 {
            chunks.push(chunk_delta(r#"{"content":"The **the **the **the **the.\n\n"}"#));
        }
        let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
        let err = run(&refs, opts, true).unwrap_err();
        assert!(err.should_retry_without_thinking(), "{err:?}");

        // Single-word dominance loop inside reasoning_content, with some variation.
        let mut chunks: Vec<String> = Vec::new();
        for i in 0..80 {
            let extra = ["head", "binary", "file", "dat"][i % 4];
            chunks.push(chunk_delta(&format!(
                r#"{{"reasoning_content":"The the {extra} the the; the the {extra} the the. "}}"#
            )));
        }
        let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
        let err = run(&refs, opts, true).unwrap_err();
        assert!(err.should_retry_without_thinking(), "{err:?}");
    }

    /// Text and reasoning a model legitimately writes: none of it may look like a loop.
    fn legitimate_repetitive_outputs() -> Vec<(&'static str, String)> {
        let mut prose = String::new();
        for i in 0..60 {
            prose.push_str(&format!(
                "Step {i}: the parser reads the header, then the body, and the writer flushes the buffer to the file. "
            ));
        }
        vec![
            ("25 identical code lines", format!("fn table() -> Vec<Option<u8>> {{\n    vec![\n{}    ]\n}}\n", "        None,\n".repeat(25))),
            ("40 identical assertions", "    assert_eq!(parse(\"x\"), Ok(()));\n".repeat(40)),
            ("table rows", format!("| item | status |\n|---|---|\n{}", "| item | ok |\n".repeat(60))),
            ("python list of Nones", format!("cache = [{}]\n", "None, ".repeat(120))),
            ("json booleans", format!("[{}]", (0..150).map(|i| if i % 7 == 0 { "false" } else { "true" }).collect::<Vec<_>>().join(", "))),
            ("progress log then ready", format!("{}READY: server listening on :8080\n", "not ready\n".repeat(30))),
            ("long prose", prose),
            ("markdown checklist", "- [ ] check the tests\n".repeat(50)),
        ]
    }

    #[test]
    fn legitimate_repetition_is_not_a_loop() {
        let opts = TranslateOptions { detect_ds_safety: true, split_think_tags: false };
        for (what, body) in legitimate_repetitive_outputs() {
            // Streamed in small pieces, as text and as reasoning.
            for field in ["content", "reasoning_content"] {
                let mut chunks: Vec<String> = Vec::new();
                let chars: Vec<char> = body.chars().collect();
                for piece in chars.chunks(7) {
                    let s: String = piece.iter().collect();
                    chunks.push(chunk_delta(&serde_json::json!({ field: s }).to_string()));
                }
                chunks.push(r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#.to_owned());
                let refs: Vec<&str> = chunks.iter().map(String::as_str).collect();
                let res = run(&refs, opts, true);
                assert!(res.is_ok(), "{what} ({field}) was flagged: {res:?}");
            }
            assert!(!is_degenerate_repetition(body.as_bytes()), "{what}");
            assert!(matches!(truncate_degenerate_repetition(&body), Cow::Borrowed(_)), "{what} was truncated");
        }
    }

    #[test]
    fn truncate_degenerate_repetition_cleans_corrupted_history_and_borrows_normal_text() {
        let normal = "The file /tmp/rt-deep.dat is binary. Let me inspect the header with xxd.";
        assert!(matches!(truncate_degenerate_repetition(normal), Cow::Borrowed(_)));

        let corrupted = format!("The /tmp/rt-deep.dat is binary. Let me run the check.{}", " the".repeat(400));
        let cleaned = truncate_degenerate_repetition(&corrupted);
        assert_eq!(cleaned, "The /tmp/rt-deep.dat is binary. Let me run the check. [repetitive tail truncated]");
        assert!(!is_degenerate_repetition(cleaned.as_bytes()));

        // A loop longer than the detector's window is cut back to where it started.
        let long = format!("Intro text.{}", " the".repeat(5_000));
        assert_eq!(truncate_degenerate_repetition(&long), "Intro text. [repetitive tail truncated]");

        let pure_repetition = " the".repeat(400);
        assert_eq!(truncate_degenerate_repetition(&pure_repetition), "[repetitive output truncated]");

        // Repetition with real text after it is not a tail: left alone.
        let then_text = format!("{}\n\nAnd then the real answer follows. {}", " the".repeat(400), "Each step of the build writes its log to disk. ".repeat(14));
        assert!(matches!(truncate_degenerate_repetition(&then_text), Cow::Borrowed(_)));
    }
}
