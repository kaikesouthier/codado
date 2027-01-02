//! Renderers for user messages, reasoning, attachments, message footers, and the incremental
//! (streaming) state for text and reasoning parts.

use crate::fmt;
use crate::highlight::StreamHl;
use crate::markdown::{self, CodePanel, MdOptions};
use crate::theme::Theme;
use crate::tools::SPINNER;
use crate::wrap::{self, blank_with_prefix, spans_width, str_width};
use codado_core::{AttachmentKind, AttachmentMeta, FinishReason, Message, MessageOrigin, Part};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// Lines of one rendered block plus the position of an animated spinner glyph, if any.
pub(crate) struct Rendered {
    pub lines: Vec<Line<'static>>,
    pub spinner: Option<(usize, u16)>,
    /// Rendered without highlighting although it contains highlightable code.
    pub has_code: bool,
}

/// Assistant content is indented by two cells; column 0 holds markers (glyphs, bars).
pub(crate) fn gutter() -> Vec<Span<'static>> {
    vec![Span::raw("  ")]
}

pub(crate) fn chip_text(a: &AttachmentMeta) -> String {
    let name = wrap::sanitize(&a.name).into_owned();
    match &a.kind {
        AttachmentKind::Image { width, height } => format!("image {name} {width}×{height}"),
        _ => format!("file {name} {}", fmt::size(a.size)),
    }
}

/// Attachment chips flowed onto lines after `prefix`.
pub(crate) fn chip_lines(
    atts: &[AttachmentMeta],
    width: usize,
    prefix: &[Span<'static>],
    theme: &Theme,
) -> Vec<Line<'static>> {
    let prefix: &[Span<'static>] = if spans_width(prefix) + 3 > width { &[] } else { prefix };
    let avail = width.saturating_sub(spans_width(prefix)).max(1);
    let mut lines = Vec::new();
    let mut cur: Vec<Span<'static>> = prefix.to_vec();
    let mut cur_w = 0;
    for a in atts {
        let text = format!("[{}]", chip_text(a));
        let text = if str_width(&text) > avail { wrap::truncate(&text, avail).into_owned() } else { text };
        let w = str_width(&text);
        if cur_w > 0 && cur_w + 1 + w > avail {
            lines.push(Line::from(std::mem::replace(&mut cur, prefix.to_vec())));
            cur_w = 0;
        }
        if cur_w > 0 {
            cur.push(Span::raw(" "));
            cur_w += 1;
        }
        cur.push(Span::styled(text, theme.attachment));
        cur_w += w;
    }
    if cur_w > 0 {
        lines.push(Line::from(cur));
    }
    lines
}

fn origin_label(origin: &MessageOrigin) -> Option<String> {
    Some(match origin {
        MessageOrigin::User => return None,
        MessageOrigin::Assistant => "assistant ›".to_owned(),
        MessageOrigin::Orchestrator => "orchestrator ›".to_owned(),
        MessageOrigin::Watchguard => "watchguard ›".to_owned(),
        MessageOrigin::System => "system ›".to_owned(),
        MessageOrigin::Session(id) => {
            let s = id.as_str();
            let tail: String = s.chars().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect();
            format!("session …{tail} ›")
        }
        MessageOrigin::Other(s) => format!("{} ›", wrap::sanitize(s)),
    })
}

fn bar_style(origin: &MessageOrigin, theme: &Theme) -> Style {
    match origin {
        MessageOrigin::User => theme.user_bar,
        MessageOrigin::Watchguard => theme.warning,
        MessageOrigin::Orchestrator => theme.accent,
        MessageOrigin::System => theme.dim,
        MessageOrigin::Session(_) => theme.tool_running,
        MessageOrigin::Assistant | MessageOrigin::Other(_) => theme.label,
    }
}

/// A user-role message: colored bar, optional origin label, markdown text, attachment chips.
/// Typed line breaks are kept (soft breaks render as hard breaks): users write and paste
/// multi-line prompts that would otherwise collapse into one paragraph.
pub(crate) fn render_user(msg: &Message, theme: &Theme, width: usize, highlight: bool) -> Rendered {
    let bar_st = bar_style(&msg.origin, theme);
    let bar = vec![Span::styled("▌", bar_st), Span::raw(" ")];
    let mut lines = Vec::new();
    let mut has_code = false;
    if let Some(label) = origin_label(&msg.origin) {
        let mut spans = bar.clone();
        spans.push(Span::styled(label, theme.label));
        lines.push(wrap::fit_line(Line::from(spans), width));
    }
    let opts = MdOptions { highlight, base_style: theme.user, hard_breaks: true };
    let mut i = 0;
    let mut last_was_text = false;
    while i < msg.parts.len() {
        match &msg.parts[i] {
            Part::Text { text } => {
                i += 1;
                if text.trim().is_empty() {
                    continue;
                }
                if last_was_text {
                    lines.push(blank_with_prefix(&bar, width));
                }
                let info = markdown::render_into(text, width, theme, &opts, &bar, None, &mut lines);
                has_code |= info.has_code;
                last_was_text = true;
            }
            Part::Attachment { .. } => {
                let mut atts = Vec::new();
                while let Some(Part::Attachment { attachment }) = msg.parts.get(i) {
                    atts.push(attachment.clone());
                    i += 1;
                }
                lines.extend(chip_lines(&atts, width, &bar, theme));
                last_was_text = false;
            }
            Part::Unknown => {
                i += 1;
                let mut spans = bar.clone();
                spans.push(Span::styled("unsupported item", theme.dim));
                lines.push(wrap::fit_line(Line::from(spans), width));
                last_was_text = false;
            }
            // What the agent answered at once while it was working, outside the user's bar.
            Part::QuickReply { text } => {
                i += 1;
                lines.push(Line::default());
                lines.push(wrap::fit_line(Line::styled("  ↳ Quick reply", theme.dim), width));
                let opts = MdOptions { highlight, base_style: theme.dim, hard_breaks: false };
                markdown::render_into(text, width, theme, &opts, &[Span::raw("    ")], None, &mut lines);
                last_was_text = false;
            }
            Part::Reasoning { .. } | Part::ToolCall(_) | Part::Note { .. } => i += 1,
        }
    }
    if lines.is_empty() {
        lines.push(blank_with_prefix(&bar, width));
    }
    Rendered { lines, spinner: None, has_code }
}

/// Reasoning token count for part `index`: exact from usage when it is the only reasoning
/// part, proportional when there are several, else estimated from characters.
pub(crate) fn reasoning_tokens(msg: &Message, index: usize) -> (u64, bool) {
    let chars = |p: &Part| match p {
        Part::Reasoning { text, .. } => text.chars().count() as u64,
        _ => 0,
    };
    let mine = msg.parts.get(index).map_or(0, chars);
    match msg.usage.filter(|u| u.reasoning_tokens > 0) {
        Some(u) => {
            let parts = msg.parts.iter().filter(|p| chars(p) > 0).count();
            let total: u64 = msg.parts.iter().map(chars).sum();
            if parts <= 1 || total == 0 {
                (u.reasoning_tokens, true)
            } else {
                (u.reasoning_tokens.saturating_mul(mine) / total, false)
            }
        }
        None => (mine.div_ceil(4), false),
    }
}

fn reasoning_body(text: &str) -> &str {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if !line.trim().is_empty() {
            break;
        }
        start += line.len();
    }
    text[start..].trim_end()
}

/// A finished reasoning part: one summary line, plus the full text when expanded.
pub(crate) fn render_reasoning(
    text: &str,
    duration_ms: Option<u64>,
    tokens: (u64, bool),
    expanded: bool,
    theme: &Theme,
    width: usize,
) -> Rendered {
    let body = reasoning_body(text);
    if body.is_empty() {
        return Rendered { lines: Vec::new(), spinner: None, has_code: false };
    }
    let mut spans = vec![
        Span::styled(if expanded { "▾" } else { "▸" }, theme.dim),
        Span::raw(" "),
        Span::styled("Thought", theme.reasoning_header),
    ];
    let mut detail = String::new();
    if let Some(d) = duration_ms {
        detail.push_str(" for ");
        detail.push_str(&fmt::duration_ms(d));
    }
    let (n, exact) = tokens;
    if n > 0 {
        detail.push_str(" · ");
        if !exact {
            detail.push('~');
        }
        detail.push_str(&fmt::tokens(n));
        detail.push_str(if n == 1 { " token" } else { " tokens" });
    }
    spans.push(Span::styled(detail, theme.dim));
    let mut header = Line::from(spans);
    if wrap::line_width(&header) > width {
        let text: String = header.spans.iter().map(|s| s.content.as_ref()).collect();
        header = Line::from(Span::styled(wrap::truncate(&text, width).into_owned(), theme.dim));
    }
    let mut lines = vec![header];
    if expanded {
        let g = gutter();
        wrap::wrap_plain(body, width, theme.reasoning, &g, &g, &mut lines);
    }
    Rendered { lines, spinner: None, has_code: false }
}

/// The live "Thinking" header (its glyph is animated by the transcript's spinner).
pub(crate) fn thinking_header(theme: &Theme, width: usize) -> Line<'static> {
    if width < 10 {
        return Line::from(Span::styled(SPINNER[0], theme.accent));
    }
    Line::from(vec![Span::styled(SPINNER[0], theme.accent), Span::raw(" "), Span::styled("Thinking", theme.accent)])
}

/// The placeholder shown while an assistant message has no visible content yet.
pub(crate) fn working_line(theme: &Theme, width: usize) -> Line<'static> {
    if width < 10 {
        return Line::from(Span::styled(SPINNER[0], theme.accent));
    }
    Line::from(vec![Span::styled(SPINNER[0], theme.accent), Span::raw(" "), Span::styled("Working…", theme.dim)])
}

/// Error / interruption notes under an assistant message.
pub(crate) fn render_footer(msg: &Message, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let note = |glyph: &'static str, text: &str, style: Style, lines: &mut Vec<Line<'static>>| {
        let first = vec![Span::styled(glyph, style), Span::raw(" ")];
        let cont = gutter();
        let mut capped = String::new();
        for (i, l) in text.trim().lines().enumerate() {
            if i == 20 {
                capped.push_str("\n…");
                break;
            }
            if i > 0 {
                capped.push('\n');
            }
            capped.push_str(l);
        }
        let start = lines.len();
        wrap::wrap_plain(&capped, width, style, &first, &cont, lines);
        if lines.len() == start {
            lines.push(Line::from(first));
        }
    };
    if let Some(err) = msg.error.as_deref().filter(|e| !e.trim().is_empty()) {
        note("✗", err, theme.error, &mut lines);
        return lines;
    }
    match msg.finish {
        Some(FinishReason::Aborted) => note("⊘", "interrupted", theme.dim, &mut lines),
        Some(FinishReason::Length) => {
            note("!", "output limit reached; the reply was cut off", theme.warning, &mut lines)
        }
        Some(FinishReason::ContentFilter) => {
            note("!", "stopped by the provider's content filter", theme.warning, &mut lines)
        }
        Some(FinishReason::Error) => note("✗", "failed", theme.error, &mut lines),
        _ => {}
    }
    lines
}

/// Incremental state of a streaming markdown part: lines for the stable prefix (complete
/// blocks) are rendered once; only the tail is re-rendered on each update. A top-level fenced
/// code block that is still open is rendered line by line: rows of completed code lines join
/// the stable head immediately and only the partial last line is re-rendered.
#[derive(Default)]
pub(crate) struct MdStream {
    stable: usize,
    head_has_content: bool,
    /// Highlighter for an open fence that is not at column 0 (rendered by the markdown pass).
    hl: Option<StreamHl>,
    code: Option<OpenCode>,
}

/// A column-0 fenced code block that has not been closed yet.
struct OpenCode {
    info: String,
    fence: (u8, usize),
    /// Offset of the first code byte (after the opener line).
    body: usize,
    /// Offset after the last complete code line already rendered into the head.
    done: usize,
    lines: usize,
    hl: Option<StreamHl>,
}

impl MdStream {
    pub(crate) fn valid_for(&self, text: &str) -> bool {
        let end = self.code.as_ref().map_or(self.stable, |c| c.done);
        text.len() >= end && text.is_char_boundary(self.stable) && text.is_char_boundary(end)
    }

    pub(crate) fn update(
        &mut self,
        text: &str,
        head: &mut Vec<Line<'static>>,
        tail: &mut Vec<Line<'static>>,
        width: usize,
        theme: &Theme,
        base: &[Span<'static>],
    ) {
        let opts = MdOptions { highlight: true, base_style: theme.assistant, hard_breaks: false };
        loop {
            if self.code.is_none() {
                let rel = markdown::stable_boundary(&text[self.stable..]);
                if rel > 0 {
                    let chunk = &text[self.stable..self.stable + rel];
                    let mut tmp = Vec::new();
                    markdown::render_into(chunk, width, theme, &opts, base, None, &mut tmp);
                    if !tmp.is_empty() {
                        if self.head_has_content {
                            head.push(blank_with_prefix(base, width));
                        }
                        head.append(&mut tmp);
                        self.head_has_content = true;
                    }
                    self.stable += rel;
                }
                if let Some((info, ch, len, opener)) = markdown::open_fence_line(&text[self.stable..]) {
                    if self.head_has_content {
                        head.push(blank_with_prefix(base, width));
                    }
                    self.head_has_content = true;
                    let body = self.stable + opener;
                    let hl = StreamHl::new(&info, theme);
                    self.code = Some(OpenCode { info, fence: (ch, len), body, done: body, lines: 0, hl });
                }
            }
            let Some(code) = self.code.as_mut() else { break };
            let prefix = markdown::top_prefix(base, width);
            let panel = CodePanel::new(theme, width, prefix.clone(), prefix, &code.info);
            let mut closed_at = None;
            for raw in text[code.done..].split_inclusive('\n') {
                if !raw.ends_with('\n') {
                    break;
                }
                let t = raw.trim_start_matches([' ', '\t']);
                if markdown::leading_indent(raw) <= 3 && markdown::closes_fence(t, code.fence.0, code.fence.1) {
                    closed_at = Some(code.done + raw.len());
                    break;
                }
                let line = raw.strip_suffix('\n').unwrap_or(raw);
                let line = line.strip_suffix('\r').unwrap_or(line);
                let hl = code.hl.as_mut().and_then(|h| h.push_line(raw, theme));
                panel.rows(line, hl.as_ref(), code.lines == 0, head);
                code.lines += 1;
                code.done += raw.len();
            }
            if let Some(end) = closed_at {
                if code.lines == 0 {
                    panel.rows("", None, true, head);
                }
                if let Some(h) = code.hl.as_mut() {
                    h.finish_into_cache(&code.info, &text[code.body..code.done], theme);
                }
                self.stable = end;
                self.code = None;
                continue;
            }
            tail.clear();
            let partial = &text[code.done..];
            let partial = partial.strip_suffix('\r').unwrap_or(partial);
            let t = partial.trim_start_matches([' ', '\t']);
            // A partial line made of fence characters is probably the closing fence arriving.
            let maybe_close = !t.is_empty() && t.trim_end().bytes().all(|b| b == code.fence.0);
            if !maybe_close && (code.lines == 0 || !partial.is_empty()) {
                let hl = code.hl.as_ref().and_then(|h| h.peek(partial, theme));
                panel.rows(partial, hl.as_ref(), code.lines == 0, tail);
            }
            return;
        }
        tail.clear();
        let mut tmp = Vec::new();
        markdown::render_into(&text[self.stable..], width, theme, &opts, base, Some(&mut self.hl), &mut tmp);
        if !tmp.is_empty() {
            if self.head_has_content {
                tail.push(blank_with_prefix(base, width));
            }
            tail.append(&mut tmp);
        }
    }
}

/// Incremental state of a streaming plain-text part (reasoning): complete source lines are
/// wrapped once; only the last, partial line is re-wrapped.
#[derive(Default)]
pub(crate) struct PlainStream {
    stable: usize,
    started: bool,
}

impl PlainStream {
    pub(crate) fn valid_for(&self, text: &str) -> bool {
        text.len() >= self.stable && text.is_char_boundary(self.stable)
    }

    pub(crate) fn update(
        &mut self,
        text: &str,
        head: &mut Vec<Line<'static>>,
        tail: &mut Vec<Line<'static>>,
        width: usize,
        style: Style,
        base: &[Span<'static>],
    ) {
        let rest = &text[self.stable..];
        if let Some(nl) = rest.rfind('\n') {
            for line in rest[..nl].split('\n') {
                if !self.started && line.trim().is_empty() {
                    continue;
                }
                self.started = true;
                wrap::wrap_plain(line, width, style, base, base, head);
            }
            self.stable += nl + 1;
        }
        tail.clear();
        let partial = &text[self.stable..];
        if !partial.is_empty() && (self.started || !partial.trim().is_empty()) {
            wrap::wrap_plain(partial, width, style, base, base, tail);
        }
    }
}
