use crate::markdown::{self, MdOptions};
use crate::par;
use crate::parts::{self, MdStream, PlainStream, Rendered, gutter};
use crate::theme::Theme;
use crate::tools::{self, SPINNER, ToolCtx};
use crate::wrap;
use codado_core::protocol::{Event, SessionSnapshot};
use codado_core::state::{Applied, SessionView};
use codado_core::{Message, Part, Role, SessionStatus, ToolState};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptOptions {
    /// Finished reasoning collapses to one summary line.
    pub collapse_reasoning: bool,
    /// Show tool outputs expanded (otherwise header + first few lines).
    pub expand_tools: bool,
}

impl Default for TranscriptOptions {
    fn default() -> Self {
        Self { collapse_reasoning: true, expand_tools: false }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TranscriptStats {
    pub parts_rendered: u64,
    pub cache_hits: u64,
    pub lines_drawn: u64,
}

/// What lies under a screen cell of the transcript (see [`Transcript::hit_test`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Index into `view().messages`.
    pub message: usize,
    /// Part index for assistant parts; `None` for user messages, gaps and footers.
    pub part: Option<usize>,
}

/// Messages needing layout above which `render` walks up from the bottom (O(visible)) instead of
/// rebuilding the prefix sums (O(stale)). Resizes and option toggles stay cheap per frame.
const LAZY_STALE: usize = 256;
/// Stale messages above which layout runs on several threads.
const PAR_MIN_STALE: usize = 64;

/// Spacing class of a rendered block, used to decide on blank lines between blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GapKind {
    Text,
    ThoughtLine,
    ThoughtOpen,
    Tool,
    Attachment,
    Other,
}

fn gap_between(prev: GapKind, cur: GapKind) -> bool {
    use GapKind::*;
    !matches!(
        (prev, cur),
        (Tool, Tool)
            | (ThoughtLine, Tool)
            | (ThoughtLine, Text)
            | (ThoughtLine, ThoughtLine)
            | (Tool, ThoughtLine)
            | (Attachment, Attachment)
            | (Tool, Attachment)
    )
}

enum Stream {
    Md(Box<MdStream>),
    Plain(PlainStream),
}

/// Cached lines of one block (an assistant part, or a whole user message) at one width.
struct BlockRender {
    width: u16,
    epoch: u64,
    version: u64,
    /// Rendered with syntax highlighting, or there was nothing to highlight.
    highlighted: bool,
    kind: GapKind,
    /// Stable lines. For a streaming part, the rendered prefix of complete blocks.
    head: Vec<Line<'static>>,
    /// Re-rendered on every update of a streaming part; empty otherwise.
    tail: Vec<Line<'static>>,
    spinner: Option<(usize, u16)>,
    stream: Option<Stream>,
}

impl BlockRender {
    fn len(&self) -> usize {
        self.head.len() + self.tail.len()
    }

    fn line(&self, i: usize) -> Option<&Line<'static>> {
        match self.head.get(i) {
            Some(l) => Some(l),
            None => self.tail.get(i - self.head.len()),
        }
    }
}

#[derive(Default)]
struct Block {
    version: u64,
    expanded: Option<bool>,
    render: Option<BlockRender>,
}

#[derive(Clone, Copy, Debug)]
enum SegKind {
    Blank,
    Extra(usize),
    Block(usize),
}

#[derive(Clone, Copy, Debug)]
struct Seg {
    start: usize,
    kind: SegKind,
}

/// Line layout of one message at one width: segments map message lines to block lines.
struct Layout {
    width: u16,
    epoch: u64,
    version: u64,
    height: usize,
    segs: Vec<Seg>,
    extra: Vec<Line<'static>>,
    spinner: Option<usize>,
}

#[derive(Default)]
struct MsgCache {
    version: u64,
    blocks: Vec<Block>,
    layout: Option<Layout>,
}

impl MsgCache {
    fn layout_valid(&self, width: u16, epoch: u64) -> bool {
        self.layout.as_ref().is_some_and(|l| l.width == width && l.epoch == epoch && l.version == self.version)
    }
}

struct Ctx<'a> {
    theme: &'a Theme,
    opts: &'a TranscriptOptions,
    cwd: &'a str,
    epoch: u64,
    last: usize,
    status: SessionStatus,
}

#[derive(Default)]
struct Counters {
    rendered: u64,
    hits: u64,
}

/// The blocks a message shows. Discarded messages show none here: retried attempts and what the
/// user removed from the context are no part of the conversation.
fn block_count(msg: &Message) -> usize {
    if msg.discarded {
        0
    } else if msg.role == Role::User {
        1
    } else {
        msg.parts.len()
    }
}

fn is_streaming(ctx: &Ctx<'_>, i: usize, msg: &Message) -> bool {
    msg.role == Role::Assistant
        && i == ctx.last
        && msg.finish.is_none()
        && msg.error.is_none()
        && !matches!(ctx.status, SessionStatus::Error | SessionStatus::Interrupted)
}

#[allow(clippy::too_many_arguments)]
fn ensure_block(
    ctx: &Ctx<'_>,
    i: usize,
    msg: &Message,
    b: usize,
    block: &mut Block,
    width: u16,
    highlight: bool,
    c: &mut Counters,
) {
    if let Some(r) = &block.render
        && r.width == width
        && r.epoch == ctx.epoch
        && r.version == block.version
        && (r.highlighted || !highlight)
    {
        c.hits += 1;
        return;
    }
    c.rendered += 1;
    let theme = ctx.theme;
    let w = width as usize;
    let version = block.version;
    let epoch = ctx.epoch;
    let make = |r: Rendered, kind: GapKind| BlockRender {
        width,
        epoch,
        version,
        highlighted: highlight || !r.has_code,
        kind,
        head: r.lines,
        tail: Vec::new(),
        spinner: r.spinner,
        stream: None,
    };
    if msg.role == Role::User {
        block.render = Some(make(parts::render_user(msg, theme, w, highlight), GapKind::Text));
        return;
    }
    let tail = is_streaming(ctx, i, msg) && b + 1 == msg.parts.len();
    let Some(part) = msg.parts.get(b) else {
        block.render = Some(make(Rendered { lines: Vec::new(), spinner: None, has_code: false }, GapKind::Other));
        return;
    };
    match part {
        Part::Text { text } if tail => {
            let reuse = matches!(&block.render, Some(r) if r.width == width && r.epoch == epoch
                && matches!(&r.stream, Some(Stream::Md(s)) if s.valid_for(text)));
            if !reuse {
                block.render = Some(BlockRender {
                    stream: Some(Stream::Md(Box::default())),
                    ..make(Rendered { lines: Vec::new(), spinner: None, has_code: false }, GapKind::Text)
                });
            }
            if let Some(r) = block.render.as_mut() {
                r.version = version;
                r.highlighted = true;
                if let Some(Stream::Md(s)) = &mut r.stream {
                    s.update(text, &mut r.head, &mut r.tail, w, theme, &gutter());
                }
            }
        }
        Part::Reasoning { text, .. } if tail => {
            let reuse = matches!(&block.render, Some(r) if r.width == width && r.epoch == epoch
                && matches!(&r.stream, Some(Stream::Plain(s)) if s.valid_for(text)));
            if !reuse {
                block.render = Some(BlockRender {
                    stream: Some(Stream::Plain(PlainStream::default())),
                    ..make(
                        Rendered {
                            lines: vec![parts::thinking_header(theme, w)],
                            spinner: Some((0, 0)),
                            has_code: false,
                        },
                        GapKind::ThoughtOpen,
                    )
                });
            }
            if let Some(r) = block.render.as_mut() {
                r.version = version;
                r.highlighted = true;
                if let Some(Stream::Plain(s)) = &mut r.stream {
                    s.update(text, &mut r.head, &mut r.tail, w, theme.reasoning, &gutter());
                }
            }
        }
        Part::Text { text } => {
            let mut lines = Vec::new();
            let opts = MdOptions { highlight, base_style: theme.assistant, hard_breaks: false };
            let info = markdown::render_into(text, w, theme, &opts, &gutter(), None, &mut lines);
            block.render = Some(make(Rendered { lines, spinner: None, has_code: info.has_code }, GapKind::Text));
        }
        Part::Reasoning { text, duration_ms } => {
            let expanded = block.expanded.unwrap_or(!ctx.opts.collapse_reasoning);
            let r = parts::render_reasoning(text, *duration_ms, parts::reasoning_tokens(msg, b), expanded, theme, w);
            block.render = Some(make(r, if expanded { GapKind::ThoughtOpen } else { GapKind::ThoughtLine }));
        }
        Part::ToolCall(tc) => {
            let expanded = block.expanded.unwrap_or(ctx.opts.expand_tools);
            let r = tools::render_tool(tc, &ToolCtx { theme, cwd: ctx.cwd, expanded }, w);
            block.render = Some(make(r, GapKind::Tool));
        }
        Part::Attachment { attachment } => {
            let lines = parts::chip_lines(std::slice::from_ref(attachment), w, &gutter(), theme);
            block.render = Some(make(Rendered { lines, spinner: None, has_code: false }, GapKind::Attachment));
        }
        // codado's note to the model: nothing to show. A quick reply shows with its user message.
        Part::Note { .. } | Part::QuickReply { .. } => {}
        Part::Unknown => {
            let mut spans = gutter();
            spans.push(Span::styled(wrap::truncate("unsupported item", w.saturating_sub(2)).into_owned(), theme.dim));
            let line = if w > 2 { Line::from(spans) } else { Line::default() };
            block.render = Some(make(Rendered { lines: vec![line], spinner: None, has_code: false }, GapKind::Other));
        }
    }
}

fn layout_message(ctx: &Ctx<'_>, i: usize, msg: &Message, mc: &mut MsgCache, width: u16, c: &mut Counters) -> usize {
    if let Some(l) = &mc.layout
        && l.width == width
        && l.epoch == ctx.epoch
        && l.version == mc.version
    {
        return l.height;
    }
    let n_blocks = block_count(msg);
    if mc.blocks.len() != n_blocks {
        mc.blocks.resize_with(n_blocks, Block::default);
    }
    let w = width as usize;
    let mut segs = Vec::new();
    let mut extra = Vec::new();
    let mut spinner = None;
    let mut line = 0usize;
    let mut prev: Option<GapKind> = None;
    for (b, block) in mc.blocks.iter_mut().enumerate().take(n_blocks) {
        ensure_block(ctx, i, msg, b, block, width, false, c);
        let Some(r) = &block.render else { continue };
        let len = r.len();
        if len == 0 {
            continue;
        }
        if prev.is_some_and(|p| gap_between(p, r.kind)) {
            segs.push(Seg { start: line, kind: SegKind::Blank });
            line += 1;
        }
        segs.push(Seg { start: line, kind: SegKind::Block(b) });
        line += len;
        prev = Some(r.kind);
    }
    if msg.role == Role::Assistant {
        if line == 0 && is_streaming(ctx, i, msg) {
            spinner = Some(line);
            segs.push(Seg { start: line, kind: SegKind::Extra(extra.len()) });
            extra.push(parts::working_line(ctx.theme, w));
            line += 1;
        }
        let footer = parts::render_footer(msg, ctx.theme, w);
        if !footer.is_empty() {
            if prev.is_some_and(|p| matches!(p, GapKind::Text | GapKind::ThoughtOpen)) {
                segs.push(Seg { start: line, kind: SegKind::Blank });
                line += 1;
            }
            segs.push(Seg { start: line, kind: SegKind::Extra(extra.len()) });
            line += footer.len();
            extra.extend(footer);
        }
    }
    if line > 0 && i > 0 {
        for s in &mut segs {
            s.start += 1;
        }
        segs.insert(0, Seg { start: 0, kind: SegKind::Blank });
        spinner = spinner.map(|s| s + 1);
        line += 1;
    }
    mc.layout = Some(Layout { width, epoch: ctx.epoch, version: mc.version, height: line, segs, extra, spinner });
    line
}

/// One session's transcript. Owns the `SessionView` it renders.
///
/// Performance contract: applying a delta re-renders only the affected part on the next draw;
/// `render` touches only visible lines; layout of untouched parts is cached per width; scroll
/// position → part lookup is O(log n).
pub struct Transcript {
    view: SessionView,
    theme: Theme,
    opts: TranscriptOptions,
    msgs: Vec<MsgCache>,
    /// `prefix[i]` = number of lines before message `i` (valid for `i <= prefix_valid`).
    prefix: Vec<usize>,
    prefix_valid: usize,
    prefix_width: u16,
    epoch: u64,
    spinner_frame: usize,
    stats: TranscriptStats,
    cwd: String,
    status: SessionStatus,
}

impl Transcript {
    pub fn new(snapshot: SessionSnapshot, theme: Theme, opts: TranscriptOptions) -> Self {
        let view = SessionView::from_snapshot(snapshot);
        let n = view.messages.len();
        Self {
            cwd: view.session.cwd.clone(),
            status: view.session.status,
            msgs: (0..n).map(|_| MsgCache::default()).collect(),
            prefix: vec![0; n + 1],
            prefix_valid: 0,
            prefix_width: 0,
            epoch: 1,
            spinner_frame: 0,
            stats: TranscriptStats::default(),
            view,
            theme,
            opts,
        }
    }

    /// Replaces all content (after reconnect / re-sync).
    pub fn reset(&mut self, snapshot: SessionSnapshot) {
        let new_view = SessionView::from_snapshot(snapshot);
        let same = new_view.session.id == self.view.session.id && new_view.session.cwd == self.cwd;
        let old_view = std::mem::replace(&mut self.view, new_view);
        let old_msgs = std::mem::take(&mut self.msgs);
        let n = self.view.messages.len();
        // Unchanged leading messages keep their caches (a re-sync usually differs only at the
        // tail). The last message of either side may change streaming state, so it never does.
        let mut keep = 0;
        if same {
            let limit = n.min(old_view.messages.len()).saturating_sub(1);
            while keep < limit && old_view.messages[keep] == self.view.messages[keep] {
                keep += 1;
            }
        }
        self.msgs = old_msgs.into_iter().take(keep).collect();
        self.msgs.resize_with(n, MsgCache::default);
        self.prefix.resize(n + 1, 0);
        self.prefix_valid = self.prefix_valid.min(keep);
        self.cwd = self.view.session.cwd.clone();
        self.status = self.view.session.status;
    }

    /// Applies an event for this session. Returns true if anything visible changed.
    pub fn apply(&mut self, event: &Event) -> bool {
        match self.view.apply(event) {
            Applied::Nothing | Applied::Permissions => false,
            Applied::Session => {
                let mut changed = false;
                if self.view.session.cwd != self.cwd {
                    self.cwd = self.view.session.cwd.clone();
                    self.invalidate_all();
                    changed = true;
                }
                if self.view.session.status != self.status {
                    self.status = self.view.session.status;
                    if let Some(last) = self.view.messages.len().checked_sub(1)
                        && self.unfinished_assistant(last)
                    {
                        self.touch_message(last, false);
                        changed = true;
                    }
                }
                changed
            }
            Applied::Message { message, part } => {
                let grew = self.msgs.len() < self.view.messages.len();
                self.sync_len();
                match (event, part) {
                    // Many messages changed at once, anywhere in the history.
                    (Event::MessagesDiscarded { message_ids, .. } | Event::MessagesRestored { message_ids, .. } | Event::MessagesErased { message_ids, .. }, _) => {
                        let changed: Vec<usize> =
                            self.view.messages.iter().enumerate().filter(|(_, m)| message_ids.contains(&m.id)).map(|(i, _)| i).collect();
                        for i in changed {
                            self.touch_message(i, true);
                        }
                    }
                    (Event::PartDelta { .. }, Some(p)) => self.touch_block(message, p as usize, false),
                    (_, Some(p)) => {
                        self.touch_block(message, p as usize, true);
                        if p > 0 {
                            // The previous part stopped being the streaming tail.
                            self.touch_block(message, p as usize - 1, false);
                        }
                    }
                    (_, None) => {
                        self.touch_message(message, true);
                        if grew && message > 0 && self.unfinished_assistant(message - 1) {
                            self.touch_message(message - 1, false);
                        }
                    }
                }
                true
            }
        }
    }

    pub fn view(&self) -> &SessionView {
        &self.view
    }

    pub fn options(&self) -> &TranscriptOptions {
        &self.opts
    }

    pub fn set_options(&mut self, opts: TranscriptOptions) {
        if opts != self.opts {
            self.opts = opts;
            self.invalidate_all();
        }
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.invalidate_all();
    }

    /// Overrides expansion of one part (tool output, reasoning); `None` returns to the default
    /// from the options. Returns true if anything changed.
    pub fn set_part_expanded(&mut self, message: usize, part: usize, expanded: Option<bool>) -> bool {
        let Some(msg) = self.view.messages.get(message) else { return false };
        if msg.role == Role::User || part >= msg.parts.len() {
            return false;
        }
        let n = msg.parts.len();
        let Some(mc) = self.msgs.get_mut(message) else { return false };
        mc.blocks.resize_with(n, Block::default);
        let b = &mut mc.blocks[part];
        if b.expanded == expanded {
            return false;
        }
        b.expanded = expanded;
        b.version += 1;
        b.render = None;
        mc.version += 1;
        self.prefix_valid = self.prefix_valid.min(message);
        true
    }

    /// Flips the expansion of a tool call or reasoning part. Returns true if anything changed.
    pub fn toggle_part(&mut self, message: usize, part: usize) -> bool {
        let Some(p) = self.view.messages.get(message).and_then(|m| m.parts.get(part)) else { return false };
        let default = match p {
            Part::ToolCall(_) => self.opts.expand_tools,
            Part::Reasoning { .. } => !self.opts.collapse_reasoning,
            _ => return false,
        };
        let current =
            self.msgs.get(message).and_then(|mc| mc.blocks.get(part)).and_then(|b| b.expanded).unwrap_or(default);
        let next = !current;
        self.set_part_expanded(message, part, if next == default { None } else { Some(next) })
    }

    /// Total wrapped line count at `width`.
    pub fn total_lines(&mut self, width: u16) -> usize {
        if width == 0 {
            return 0;
        }
        self.ensure_prefix(width)
    }

    /// Line range of message `index` at `width` (for jumping between messages).
    pub fn message_lines(&mut self, width: u16, index: usize) -> Option<Range<usize>> {
        if width == 0 || index >= self.msgs.len() {
            return None;
        }
        self.ensure_prefix(width);
        Some(self.prefix[index]..self.prefix[index + 1])
    }

    /// Draws the window of lines ending `scroll_from_bottom` lines above the end
    /// (0 = pinned to the newest line) into `area`.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, scroll_from_bottom: usize) {
        let area = area.intersection(buf.area);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                buf[(x, y)].reset();
            }
        }
        let (w, h) = (area.width, area.height as usize);
        if w == 0 || h == 0 {
            return;
        }
        let Some((mut mi, mut off)) = self.window_start(w, h, scroll_from_bottom) else { return };
        let frame = SPINNER[self.spinner_frame % SPINNER.len()];
        let n = self.msgs.len();
        let mut y = 0usize;
        while y < h && mi < n {
            let height = self.layout_one(mi, w);
            while off < height && y < h {
                self.draw_line(mi, off, Position::new(area.x, area.y + y as u16), w, buf, frame);
                y += 1;
                off += 1;
            }
            mi += 1;
            off = 0;
        }
        self.stats.lines_drawn += y as u64;
    }

    /// What is drawn at screen cell (`column`, `row`) when rendering `area` with
    /// `scroll_from_bottom` (same arguments as [`Transcript::render`]).
    pub fn hit_test(&mut self, area: Rect, scroll_from_bottom: usize, column: u16, row: u16) -> Option<Hit> {
        if !area.contains(Position::new(column, row)) {
            return None;
        }
        let (w, h) = (area.width, area.height as usize);
        let (mut mi, mut off) = self.window_start(w, h, scroll_from_bottom)?;
        let mut skip = (row - area.y) as usize;
        let n = self.msgs.len();
        loop {
            if mi >= n {
                return None;
            }
            let height = self.layout_one(mi, w);
            if off + skip < height {
                off += skip;
                break;
            }
            skip -= height - off;
            mi += 1;
            off = 0;
        }
        let layout = self.msgs[mi].layout.as_ref()?;
        let k = layout.segs.partition_point(|s| s.start <= off).checked_sub(1)?;
        let part = match layout.segs[k].kind {
            SegKind::Block(b) if self.view.messages[mi].role == Role::Assistant => Some(b),
            _ => None,
        };
        Some(Hit { message: mi, part })
    }

    /// Plain text of the transcript lines in `range` at `width` (copy / selection / export).
    pub fn plain_lines(&mut self, width: u16, range: Range<usize>) -> Vec<String> {
        let total = self.total_lines(width);
        let (start, end) = (range.start.min(total), range.end.min(total));
        if start >= end {
            return Vec::new();
        }
        let n = self.msgs.len();
        let mut mi = self.prefix[1..=n].partition_point(|&p| p <= start);
        let mut off = start - self.prefix[mi];
        let mut out = Vec::with_capacity(end - start);
        while out.len() < end - start && mi < n {
            let height = self.layout_one(mi, width);
            while off < height && out.len() < end - start {
                let text = self
                    .line_ref(mi, off, width, false)
                    .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>().trim_end().to_owned());
                out.push(text.unwrap_or_default());
                off += 1;
            }
            mi += 1;
            off = 0;
        }
        out
    }

    /// Widest rendered line at `width`, padding included. Never exceeds `width`; exposed for
    /// layout diagnostics and tests. O(total lines).
    pub fn max_line_width(&mut self, width: u16) -> usize {
        self.total_lines(width);
        let mut max = 0;
        for mi in 0..self.msgs.len() {
            let height = self.layout_one(mi, width);
            for off in 0..height {
                if let Some(l) = self.line_ref(mi, off, width, true) {
                    max = max.max(wrap::line_width(l));
                }
            }
        }
        max
    }

    /// Animation frame for spinners (running tools, live reasoning). Returns true while
    /// something is animating, so the caller knows to keep ticking.
    pub fn set_spinner_frame(&mut self, frame: u64) -> bool {
        self.spinner_frame = (frame % SPINNER.len() as u64) as usize;
        self.is_animating()
    }

    /// True while the newest message is streaming or a tool is running.
    pub fn is_animating(&self) -> bool {
        let Some(last) = self.view.messages.len().checked_sub(1) else { return false };
        let m = &self.view.messages[last];
        let running = m.parts.iter().any(|p| matches!(p, Part::ToolCall(tc) if tc.state == ToolState::Running));
        running
            || (self.unfinished_assistant(last)
                && !matches!(self.status, SessionStatus::Error | SessionStatus::Interrupted))
    }

    pub fn stats(&self) -> TranscriptStats {
        self.stats
    }

    fn unfinished_assistant(&self, i: usize) -> bool {
        self.view.messages.get(i).is_some_and(|m| m.role == Role::Assistant && m.finish.is_none() && m.error.is_none())
    }

    fn invalidate_all(&mut self) {
        self.epoch += 1;
        self.prefix_valid = 0;
    }

    fn sync_len(&mut self) {
        let n = self.view.messages.len();
        if self.msgs.len() < n {
            self.msgs.resize_with(n, MsgCache::default);
            self.prefix.resize(n + 1, 0);
        }
    }

    fn touch_block(&mut self, mi: usize, b: usize, reset: bool) {
        let Some(msg) = self.view.messages.get(mi) else { return };
        if msg.role == Role::User {
            self.touch_message(mi, reset);
            return;
        }
        let n = block_count(msg);
        let Some(mc) = self.msgs.get_mut(mi) else { return };
        if mc.blocks.len() != n {
            mc.blocks.resize_with(n, Block::default);
        }
        if let Some(bl) = mc.blocks.get_mut(b) {
            bl.version += 1;
            if reset {
                bl.render = None;
            }
        }
        mc.version += 1;
        self.prefix_valid = self.prefix_valid.min(mi);
    }

    fn touch_message(&mut self, mi: usize, reset: bool) {
        let Some(msg) = self.view.messages.get(mi) else { return };
        let n = block_count(msg);
        let Some(mc) = self.msgs.get_mut(mi) else { return };
        mc.blocks.resize_with(n, Block::default);
        for bl in &mut mc.blocks {
            bl.version += 1;
            if reset {
                bl.render = None;
            }
        }
        mc.version += 1;
        self.prefix_valid = self.prefix_valid.min(mi);
    }

    fn ensure_prefix(&mut self, w: u16) -> usize {
        if self.prefix_width != w {
            self.prefix_width = w;
            self.prefix_valid = 0;
        }
        let n = self.msgs.len();
        if self.prefix_valid < n {
            let from = self.prefix_valid;
            self.layout_range(from, n, w);
            for i in from..n {
                let h = self.msgs[i].layout.as_ref().map_or(0, |l| l.height);
                self.prefix[i + 1] = self.prefix[i] + h;
            }
            self.prefix_valid = n;
        }
        self.prefix[n]
    }

    fn layout_range(&mut self, from: usize, to: usize, w: u16) {
        let ctx = Ctx {
            theme: &self.theme,
            opts: &self.opts,
            cwd: &self.cwd,
            epoch: self.epoch,
            last: self.view.messages.len().saturating_sub(1),
            status: self.status,
        };
        let messages = &self.view.messages[from..to];
        let caches = &mut self.msgs[from..to];
        let stale = caches.iter().filter(|mc| !mc.layout_valid(w, ctx.epoch)).count();
        let mut c = Counters::default();
        if stale >= PAR_MIN_STALE {
            let rendered = AtomicU64::new(0);
            let hits = AtomicU64::new(0);
            par::for_each_mut(caches, 8, |j, mc| {
                let mut lc = Counters::default();
                layout_message(&ctx, from + j, &messages[j], mc, w, &mut lc);
                rendered.fetch_add(lc.rendered, Ordering::Relaxed);
                hits.fetch_add(lc.hits, Ordering::Relaxed);
            });
            c.rendered = rendered.into_inner();
            c.hits = hits.into_inner();
        } else {
            for (j, mc) in caches.iter_mut().enumerate() {
                layout_message(&ctx, from + j, &messages[j], mc, w, &mut c);
            }
        }
        self.stats.parts_rendered += c.rendered;
        self.stats.cache_hits += c.hits;
    }

    fn layout_one(&mut self, i: usize, w: u16) -> usize {
        if self.msgs[i].layout_valid(w, self.epoch) {
            return self.msgs[i].layout.as_ref().map_or(0, |l| l.height);
        }
        let ctx = Ctx {
            theme: &self.theme,
            opts: &self.opts,
            cwd: &self.cwd,
            epoch: self.epoch,
            last: self.view.messages.len().saturating_sub(1),
            status: self.status,
        };
        let mut c = Counters::default();
        let h = layout_message(&ctx, i, &self.view.messages[i], &mut self.msgs[i], w, &mut c);
        self.stats.parts_rendered += c.rendered;
        self.stats.cache_hits += c.hits;
        h
    }

    /// First visible (message, line-in-message) for a viewport of height `h`.
    fn window_start(&mut self, w: u16, h: usize, s: usize) -> Option<(usize, usize)> {
        let n = self.msgs.len();
        if n == 0 || h == 0 || w == 0 {
            return None;
        }
        let stale = if self.prefix_width == w { n - self.prefix_valid } else { n };
        if stale > LAZY_STALE {
            // Walk up from the bottom laying out only what the window needs.
            let need = s.saturating_add(h);
            let mut acc = 0usize;
            let mut i = n;
            let mut walked = 0;
            while i > 0 && walked <= LAZY_STALE {
                i -= 1;
                walked += 1;
                acc += self.layout_one(i, w);
                if acc >= need {
                    return Some((i, acc - need));
                }
            }
            if i == 0 {
                return (acc > 0).then_some((0, 0));
            }
        }
        let total = self.ensure_prefix(w);
        if total == 0 {
            return None;
        }
        let start = if total <= h { 0 } else { total.saturating_sub(s).max(h) - h };
        let mi = self.prefix[1..=n].partition_point(|&p| p <= start);
        (mi < n).then(|| (mi, start - self.prefix[mi]))
    }

    fn seg_at(&self, mi: usize, off: usize) -> Option<Seg> {
        let layout = self.msgs.get(mi)?.layout.as_ref()?;
        let k = layout.segs.partition_point(|s| s.start <= off).checked_sub(1)?;
        Some(layout.segs[k])
    }

    /// The line at `off` in message `mi` (layout must be current). `highlight` upgrades the
    /// block to its syntax-highlighted rendering first (drawing); text-only callers skip it.
    fn line_ref(&mut self, mi: usize, off: usize, w: u16, highlight: bool) -> Option<&Line<'static>> {
        let seg = self.seg_at(mi, off)?;
        match seg.kind {
            SegKind::Blank => None,
            SegKind::Extra(first) => self.msgs[mi].layout.as_ref()?.extra.get(first + off - seg.start),
            SegKind::Block(b) => {
                if highlight {
                    self.upgrade_highlight(mi, b, w);
                }
                self.msgs[mi].blocks.get(b)?.render.as_ref()?.line(off - seg.start)
            }
        }
    }

    fn draw_line(&mut self, mi: usize, off: usize, at: Position, w: u16, buf: &mut Buffer, frame: &str) {
        let Some(seg) = self.seg_at(mi, off) else { return };
        let spinner_col = match seg.kind {
            SegKind::Blank => None,
            SegKind::Extra(_) => self.msgs[mi].layout.as_ref().and_then(|l| l.spinner).filter(|s| *s == off).map(|_| 0),
            SegKind::Block(b) => {
                self.upgrade_highlight(mi, b, w);
                self.msgs[mi]
                    .blocks
                    .get(b)
                    .and_then(|bl| bl.render.as_ref())
                    .and_then(|r| r.spinner)
                    .filter(|(l, _)| *l == off - seg.start)
                    .map(|(_, c)| c)
            }
        };
        if let Some(line) = self.line_ref(mi, off, w, true) {
            buf.set_line(at.x, at.y, line, w);
        }
        if let Some(c) = spinner_col
            && c < w
            && let Some(cell) = buf.cell_mut(Position::new(at.x + c, at.y))
        {
            cell.set_symbol(frame);
        }
    }

    /// Re-renders a visible block with syntax highlighting the first time it is drawn. The
    /// layout pass renders without highlighting (identical line count) to keep cold layout fast.
    fn upgrade_highlight(&mut self, mi: usize, b: usize, w: u16) {
        let needs = self.msgs[mi].blocks.get(b).and_then(|bl| bl.render.as_ref()).is_some_and(|r| !r.highlighted);
        if !needs {
            return;
        }
        let ctx = Ctx {
            theme: &self.theme,
            opts: &self.opts,
            cwd: &self.cwd,
            epoch: self.epoch,
            last: self.view.messages.len().saturating_sub(1),
            status: self.status,
        };
        let block = &mut self.msgs[mi].blocks[b];
        let Some(old) = block.render.take() else { return };
        let old_len = old.len();
        let mut c = Counters::default();
        ensure_block(&ctx, mi, &self.view.messages[mi], b, block, w, true, &mut c);
        if block.render.as_ref().map_or(0, BlockRender::len) != old_len {
            // Highlighted output must not change the layout; keep the plain lines if it would.
            let mut old = old;
            old.highlighted = true;
            block.render = Some(old);
        }
        self.stats.parts_rendered += c.rendered;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discarded_messages_have_no_blocks() {
        let m: Message = serde_json::from_value(serde_json::json!({
            "id": "m", "session_id": "s", "seq": 0, "role": "user", "created_at": 1,
            "parts": [{"type": "text", "text": "x"}]
        }))
        .unwrap();
        assert_eq!(block_count(&m), 1);
        assert_eq!(block_count(&Message { discarded: true, removed_at: Some(1), ..m.clone() }), 0);
        let answer = Message { role: Role::Assistant, ..m };
        assert_eq!(block_count(&answer), 1);
        assert_eq!(block_count(&Message { discarded: true, ..answer }), 0);
    }

    #[test]
    fn transcript_is_send() {
        fn is_send<T: Send>() {}
        is_send::<Transcript>();
    }

    #[test]
    fn gaps() {
        assert!(!gap_between(GapKind::Tool, GapKind::Tool));
        assert!(gap_between(GapKind::Text, GapKind::Tool));
        assert!(gap_between(GapKind::Tool, GapKind::Text));
        assert!(!gap_between(GapKind::ThoughtLine, GapKind::Text));
        assert!(gap_between(GapKind::ThoughtOpen, GapKind::Text));
    }
}
