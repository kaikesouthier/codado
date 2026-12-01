//! Markdown → wrapped, styled `Line`s (pulldown-cmark events straight into ratatui spans).

use crate::highlight::{self, HlBlock, HlLine, StreamHl};
use crate::theme::Theme;
use crate::wrap::{self, Wrapper, blank_with_prefix, pad_line, push_span, spans_width, str_width};
use pulldown_cmark::{Alignment, CodeBlockKind, CowStr, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

/// Renders markdown to wrapped lines no wider than `width` display columns (unicode-width aware).
/// Must tolerate unfinished markdown (streaming): an unclosed code fence renders as a code block.
pub fn render_markdown(text: &str, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let opts = MdOptions { highlight: true, base_style: theme.assistant, hard_breaks: false };
    render_into(text, width as usize, theme, &opts, &[], None, &mut out);
    out
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MdOptions {
    /// Syntax-highlight code blocks. When false, highlightable blocks render plain and
    /// [`MdInfo::has_code`] reports them; the line layout is identical either way.
    pub highlight: bool,
    pub base_style: Style,
    /// Render soft line breaks (a single newline inside a paragraph) as hard breaks instead of
    /// spaces. Typed text (user messages) expects its line breaks kept; model output follows
    /// CommonMark, where a single newline joins lines.
    pub hard_breaks: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MdInfo {
    /// A highlightable code block was rendered without highlighting.
    pub has_code: bool,
}

/// Renders `text` into `out`, every line starting with `base` (gutters, bars). `stream_hl`
/// enables incremental highlighting of an unclosed (still streaming) code block.
pub(crate) fn render_into(
    text: &str,
    width: usize,
    theme: &Theme,
    opts: &MdOptions,
    base: &[Span<'static>],
    stream_hl: Option<&mut Option<StreamHl>>,
    out: &mut Vec<Line<'static>>,
) -> MdInfo {
    let width = width.max(1);
    let mut md = Md {
        theme,
        width,
        opts,
        base,
        src: text,
        out,
        emitted: 0,
        deferred_blank: None,
        containers: Vec::new(),
        lists: Vec::new(),
        inline: Vec::new(),
        styles: vec![opts.base_style],
        links: Vec::new(),
        pending_blank: false,
        code: None,
        html: None,
        table: None,
        info: MdInfo::default(),
        stream_hl,
    };
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for (ev, range) in Parser::new_ext(text, options).into_offset_iter() {
        md.event(ev, range);
    }
    md.finish();
    md.info
}

type Run<'a> = (Style, Cow<'a, str>);

enum Container {
    Quote,
    Item { marker: Span<'static>, width: usize, used: bool },
}

struct ListState {
    next: Option<u64>,
    loose: bool,
    items: usize,
}

struct CodeState {
    info: String,
    text: String,
    fenced: bool,
}

struct LinkState {
    url: String,
    mark: (usize, usize),
}

#[derive(Default)]
struct Table<'a> {
    aligns: Vec<Alignment>,
    rows: Vec<Vec<Vec<Run<'a>>>>,
    header_rows: usize,
    row: Option<Vec<Vec<Run<'a>>>>,
    cell: Option<Vec<Run<'a>>>,
    in_head: bool,
}

struct Md<'a, 't> {
    theme: &'t Theme,
    width: usize,
    opts: &'t MdOptions,
    base: &'t [Span<'static>],
    src: &'a str,
    out: &'t mut Vec<Line<'static>>,
    emitted: usize,
    deferred_blank: Option<Line<'static>>,
    containers: Vec<Container>,
    lists: Vec<ListState>,
    /// Logical lines (split by hard breaks) of the paragraph being built.
    inline: Vec<Vec<Run<'a>>>,
    styles: Vec<Style>,
    links: Vec<LinkState>,
    pending_blank: bool,
    code: Option<CodeState>,
    html: Option<String>,
    table: Option<Table<'a>>,
    info: MdInfo,
    stream_hl: Option<&'t mut Option<StreamHl>>,
}

fn cow_text(t: CowStr<'_>) -> Cow<'_, str> {
    match t {
        CowStr::Borrowed(s) => wrap::sanitize(s),
        other => Cow::Owned(wrap::sanitize(&other).into_owned()),
    }
}

fn spaces(n: usize) -> Span<'static> {
    Span::raw(" ".repeat(n))
}

impl<'a> Md<'a, '_> {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn push_style(&mut self, f: impl FnOnce(Style) -> Style) {
        let s = f(self.style());
        self.styles.push(s);
    }

    fn pop_style(&mut self) {
        if self.styles.len() > 1 {
            self.styles.pop();
        }
    }

    fn event(&mut self, ev: Event<'a>, range: Range<usize>) {
        match ev {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag, range),
            Event::Text(t) => {
                if let Some(code) = &mut self.code {
                    code.text.push_str(&t);
                } else if let Some(html) = &mut self.html {
                    html.push_str(&t);
                } else {
                    let st = self.style();
                    self.push_text(st, cow_text(t));
                }
            }
            Event::Code(t) => {
                let st = self.style().patch(self.theme.code);
                self.push_text(st, cow_text(t));
            }
            Event::InlineMath(t) | Event::DisplayMath(t) => {
                let st = self.style().patch(self.theme.code);
                self.push_text(st, cow_text(t));
            }
            Event::Html(t) => {
                if let Some(html) = &mut self.html {
                    html.push_str(&t);
                } else {
                    let st = self.theme.dim;
                    self.push_text(st, cow_text(t));
                }
            }
            Event::InlineHtml(t) => {
                let tag = t.trim().to_ascii_lowercase();
                if matches!(tag.as_str(), "<br>" | "<br/>" | "<br />") {
                    self.hard_break();
                } else {
                    let st = self.theme.dim;
                    self.push_text(st, cow_text(t));
                }
            }
            Event::FootnoteReference(label) => {
                let st = self.theme.link;
                self.push_text(st, Cow::Owned(format!("[^{label}]")));
            }
            Event::SoftBreak if self.opts.hard_breaks => self.hard_break(),
            Event::SoftBreak => {
                let st = self.style();
                self.push_text(st, Cow::Borrowed(" "));
            }
            Event::HardBreak => self.hard_break(),
            Event::Rule => {
                self.begin_block();
                let (first, _) = self.prefixes();
                let avail = self.width.saturating_sub(spans_width(&first)).max(1);
                let mut spans = first;
                spans.push(Span::styled("─".repeat(avail), self.theme.border));
                self.emit(Line::from(spans));
                self.pending_blank = true;
            }
            Event::TaskListMarker(done) => {
                let (mark, st) = if done { ("[✓] ", self.theme.tool_ok) } else { ("[ ] ", self.theme.dim) };
                self.push_text(st, Cow::Borrowed(mark));
            }
        }
    }

    fn start(&mut self, tag: Tag<'a>) {
        match tag {
            Tag::Paragraph => {
                self.begin_block();
                if matches!(self.containers.last(), Some(Container::Item { .. }))
                    && let Some(l) = self.lists.last_mut()
                {
                    l.loose = true;
                }
            }
            Tag::Heading { level, .. } => {
                self.begin_block();
                let st = match level {
                    HeadingLevel::H1 => self.theme.heading,
                    HeadingLevel::H2 => self.theme.heading2,
                    _ => self.opts.base_style.add_modifier(Modifier::BOLD),
                };
                self.styles.push(st);
            }
            Tag::BlockQuote(_) => {
                self.begin_block();
                self.containers.push(Container::Quote);
                let q = self.theme.quote;
                self.push_style(|s| s.patch(q));
            }
            Tag::CodeBlock(kind) => {
                self.begin_block();
                let (info, fenced) = match kind {
                    CodeBlockKind::Fenced(info) => (info.to_string(), true),
                    CodeBlockKind::Indented => (String::new(), false),
                };
                self.code = Some(CodeState { info, text: String::new(), fenced });
            }
            Tag::HtmlBlock => {
                self.begin_block();
                self.html = Some(String::new());
            }
            Tag::List(start) => {
                self.begin_block();
                self.lists.push(ListState { next: start, loose: false, items: 0 });
            }
            Tag::Item => {
                self.flush_inline();
                let depth = self.lists.len().saturating_sub(1);
                let (marker, loose_again) = match self.lists.last_mut() {
                    Some(l) => {
                        let again = l.items > 0 && l.loose;
                        l.items += 1;
                        let m = match &mut l.next {
                            Some(n) => {
                                let m = format!("{n}. ");
                                *n += 1;
                                m
                            }
                            None => ["• ", "◦ ", "▪ "][depth % 3].to_owned(),
                        };
                        (m, again)
                    }
                    None => ("• ".to_owned(), false),
                };
                self.pending_blank = loose_again;
                self.begin_block();
                let width = str_width(&marker);
                let style = if marker.starts_with(char::is_numeric) { self.theme.accent } else { self.theme.dim };
                self.containers.push(Container::Item { marker: Span::styled(marker, style), width, used: false });
            }
            Tag::Table(aligns) => {
                self.begin_block();
                self.table = Some(Table { aligns, ..Default::default() });
            }
            Tag::TableHead => {
                if let Some(t) = &mut self.table {
                    t.in_head = true;
                    t.row = Some(Vec::new());
                }
            }
            Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.row = Some(Vec::new());
                }
            }
            Tag::TableCell => {
                if let Some(t) = &mut self.table {
                    t.cell = Some(Vec::new());
                }
            }
            Tag::Emphasis => self.push_style(|s| s.add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(|s| s.add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(|s| s.add_modifier(Modifier::CROSSED_OUT)),
            Tag::Superscript | Tag::Subscript => self.push_style(|s| s),
            Tag::Link { dest_url, .. } => {
                let mark = self.mark();
                self.links.push(LinkState { url: dest_url.to_string(), mark });
                let l = self.theme.link;
                self.push_style(|s| s.patch(l));
            }
            Tag::Image { dest_url, .. } => {
                let st = self.theme.dim;
                self.push_text(st, Cow::Borrowed("[image: "));
                let mark = self.mark();
                self.links.push(LinkState { url: dest_url.to_string(), mark });
                self.push_style(|s| s.patch(st));
            }
            Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::MetadataBlock(_) => self.begin_block(),
        }
    }

    fn end(&mut self, tag: TagEnd, range: Range<usize>) {
        match tag {
            TagEnd::Paragraph => {
                self.flush_inline();
                self.pending_blank = true;
            }
            TagEnd::Heading(_) => {
                self.flush_inline();
                self.pop_style();
                self.pending_blank = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_inline();
                self.pop_style();
                self.containers.pop();
                self.pending_blank = true;
            }
            TagEnd::CodeBlock => {
                if let Some(code) = self.code.take() {
                    let closed = !code.fenced
                        || fence_closed(&self.src[range.start.min(self.src.len())..range.end.min(self.src.len())]);
                    self.emit_code(code, closed);
                }
                self.pending_blank = true;
            }
            TagEnd::HtmlBlock => {
                if let Some(html) = self.html.take() {
                    self.emit_html(&html);
                }
                self.pending_blank = true;
            }
            TagEnd::List(_) => {
                self.flush_inline();
                self.lists.pop();
                self.pending_blank = true;
            }
            TagEnd::Item => {
                self.flush_inline();
                if let Some(Container::Item { used: false, .. }) = self.containers.last() {
                    let (first, _) = self.prefixes();
                    self.emit(Line::from(first));
                }
                self.containers.pop();
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.emit_table(t);
                }
                self.pending_blank = true;
            }
            TagEnd::TableHead => {
                if let Some(t) = &mut self.table {
                    if let Some(row) = t.row.take() {
                        t.rows.push(row);
                        t.header_rows += 1;
                    }
                    t.in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(t) = &mut self.table
                    && let Some(row) = t.row.take()
                {
                    t.rows.push(row);
                }
            }
            TagEnd::TableCell => {
                if let Some(t) = &mut self.table
                    && let Some(cell) = t.cell.take()
                {
                    t.row.get_or_insert_with(Vec::new).push(cell);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Superscript | TagEnd::Subscript => {
                self.pop_style()
            }
            TagEnd::Link => {
                self.pop_style();
                if let Some(link) = self.links.pop() {
                    let text = self.text_since(link.mark);
                    let url = link.url.trim();
                    let same = url == text
                        || url.strip_prefix("mailto:") == Some(text.as_str())
                        || url.trim_end_matches('/') == text.trim_end_matches('/');
                    if !url.is_empty() && !same {
                        let st = self.theme.dim;
                        self.push_text(st, Cow::Owned(format!(" ({url})")));
                    }
                }
            }
            TagEnd::Image => {
                self.pop_style();
                let st = self.theme.dim;
                self.push_text(st, Cow::Borrowed("]"));
                if let Some(link) = self.links.pop()
                    && !link.url.trim().is_empty()
                {
                    self.push_text(st, Cow::Owned(format!(" ({})", link.url.trim())));
                }
            }
            TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::MetadataBlock(_) => {
                self.flush_inline();
                self.pending_blank = true;
            }
        }
    }

    fn finish(&mut self) {
        if let Some(code) = self.code.take() {
            self.emit_code(code, false);
        }
        if let Some(t) = self.table.take() {
            self.emit_table(t);
        }
        if let Some(html) = self.html.take() {
            self.emit_html(&html);
        }
        self.flush_inline();
    }

    /// Where new inline runs go: the open table cell, else the paragraph.
    fn sink(&mut self) -> &mut Vec<Run<'a>> {
        if let Some(t) = &mut self.table {
            return t.cell.get_or_insert_with(Vec::new);
        }
        if self.inline.is_empty() {
            self.inline.push(Vec::new());
        }
        let last = self.inline.len() - 1;
        &mut self.inline[last]
    }

    fn push_text(&mut self, style: Style, text: Cow<'a, str>) {
        if text.is_empty() {
            return;
        }
        let sink = self.sink();
        if let Some((s, t)) = sink.last_mut()
            && *s == style
        {
            t.to_mut().push_str(&text);
            return;
        }
        sink.push((style, text));
    }

    fn hard_break(&mut self) {
        if self.table.is_some() {
            let st = self.style();
            self.push_text(st, Cow::Borrowed(" "));
        } else {
            if self.inline.is_empty() {
                self.inline.push(Vec::new());
            }
            self.inline.push(Vec::new());
        }
    }

    fn mark(&mut self) -> (usize, usize) {
        let line = if self.table.is_some() { 0 } else { self.inline.len().saturating_sub(1) };
        let len = self.sink().len();
        (line, len)
    }

    fn text_since(&mut self, (line, run): (usize, usize)) -> String {
        let mut s = String::new();
        if let Some(t) = &self.table {
            if let Some(cell) = &t.cell {
                for (_, text) in cell.iter().skip(run) {
                    s.push_str(text);
                }
            }
            return s;
        }
        for (i, l) in self.inline.iter().enumerate().skip(line) {
            let skip = if i == line { run } else { 0 };
            for (_, text) in l.iter().skip(skip) {
                s.push_str(text);
            }
        }
        s
    }

    /// First-line and continuation prefixes for the current container stack.
    fn prefixes(&self) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        let mut first: Vec<Span<'static>> = self.base.to_vec();
        let mut cont: Vec<Span<'static>> = self.base.to_vec();
        for c in &self.containers {
            match c {
                Container::Quote => {
                    let bar = Span::styled("│ ", self.theme.border);
                    first.push(bar.clone());
                    cont.push(bar);
                }
                Container::Item { marker, width, used } => {
                    if *used {
                        first.push(spaces(*width));
                    } else {
                        first.push(marker.clone());
                    }
                    cont.push(spaces(*width));
                }
            }
        }
        let w = spans_width(&first).max(spans_width(&cont));
        if w + 1 > self.width {
            // Deep nesting in a tiny width: drop prefixes rather than overflow.
            return (Vec::new(), Vec::new());
        }
        (first, cont)
    }

    fn emit(&mut self, line: Line<'static>) {
        if let Some(blank) = self.deferred_blank.take() {
            self.out.push(blank);
        }
        self.out.push(line);
        self.emitted += 1;
        for c in &mut self.containers {
            if let Container::Item { used, .. } = c {
                *used = true;
            }
        }
    }

    /// Starts a block: the separating blank line is emitted only once the block produces a
    /// line, so empty blocks (a lone `#`, an empty paragraph) leave no gap.
    fn begin_block(&mut self) {
        self.flush_inline();
        if self.pending_blank && self.emitted > 0 {
            let (_, cont) = self.prefixes();
            self.deferred_blank = Some(blank_with_prefix(&cont, self.width));
        }
        self.pending_blank = false;
    }

    fn flush_inline(&mut self) {
        if self.inline.iter().all(|l| l.iter().all(|(_, t)| t.trim().is_empty())) {
            self.inline.clear();
            return;
        }
        let logical = std::mem::take(&mut self.inline);
        let (first, cont) = self.prefixes();
        let mut lines = Vec::new();
        for (i, runs) in logical.iter().enumerate() {
            let mut w = Wrapper::new(self.width, if i == 0 { &first } else { &cont }, &cont);
            for (st, t) in runs {
                w.push(*st, t);
            }
            w.finish_into(&mut lines);
        }
        for l in lines {
            self.emit(l);
        }
    }

    fn emit_code(&mut self, code: CodeState, closed: bool) {
        let CodeState { info, text, .. } = code;
        let theme = self.theme;
        let (first, cont) = self.prefixes();
        let panel = CodePanel::new(theme, self.width, first, cont, &info);
        let src_lines: Vec<&str> = highlight::code_lines(&text).collect();
        let highlightable = highlight::has_syntax(&info);
        let hl: Option<HlBlock> = if !highlightable {
            None
        } else if let Some(slot) = self.stream_hl.as_deref_mut() {
            if closed {
                if let Some(s) = slot.as_mut() {
                    s.finish_into_cache(&info, &text, theme);
                }
                *slot = None;
                highlight::highlight_block(&info, &text, theme)
            } else {
                if !slot.as_ref().is_some_and(|s| s.matches(&info, &text, theme)) {
                    *slot = StreamHl::new(&info, theme);
                }
                slot.as_mut().and_then(|s| s.update(&text, theme)).map(Arc::new)
            }
        } else if self.opts.highlight {
            highlight::highlight_block(&info, &text, theme)
        } else {
            self.info.has_code = true;
            None
        };
        let hl = hl.filter(|h| h.len() == src_lines.len());
        let mut rows = Vec::new();
        for (i, src) in src_lines.iter().enumerate() {
            panel.rows(src, hl.as_ref().map(|h| &h[i]), i == 0, &mut rows);
        }
        for row in rows {
            self.emit(row);
        }
    }

    fn emit_html(&mut self, html: &str) {
        let (first, cont) = self.prefixes();
        let mut lines = Vec::new();
        let body = html.trim_end_matches('\n');
        wrap::wrap_plain(body, self.width, self.theme.dim, &first, &cont, &mut lines);
        for l in lines {
            self.emit(l);
        }
    }

    fn emit_table(&mut self, t: Table<'a>) {
        let theme = self.theme;
        let ncols = t.rows.iter().map(Vec::len).max().unwrap_or(0).max(t.aligns.len());
        if ncols == 0 || t.rows.is_empty() {
            return;
        }
        let (first, cont) = self.prefixes();
        let pw = spans_width(&first).max(spans_width(&cont));
        let avail = self.width.saturating_sub(pw);
        let cell_w = |cell: &Vec<Run<'_>>| -> usize { cell.iter().map(|(_, t)| str_width(t.trim())).sum() };
        let mut natural = vec![0usize; ncols];
        for row in &t.rows {
            for (c, cell) in row.iter().enumerate() {
                natural[c] = natural[c].max(cell_w(cell));
            }
        }
        for n in &mut natural {
            *n = (*n).max(1);
        }
        let sep_w = 3 * (ncols - 1);
        let budget = avail.saturating_sub(sep_w);
        let total: usize = natural.iter().sum();
        let widths = if total <= budget {
            Some(natural.clone())
        } else {
            let min_w: Vec<usize> = natural.iter().map(|n| (*n).min(6)).collect();
            if min_w.iter().sum::<usize>() > budget {
                None
            } else {
                // Largest cap C such that Σ min(natural, max(C, min)) fits.
                let fit =
                    |cap: usize| -> usize { natural.iter().zip(&min_w).map(|(n, m)| (*n).min(cap.max(*m))).sum() };
                let (mut lo, mut hi) = (1usize, *natural.iter().max().unwrap_or(&1));
                while lo < hi {
                    let mid = (lo + hi).div_ceil(2);
                    if fit(mid) <= budget { lo = mid } else { hi = mid - 1 }
                }
                let mut w: Vec<usize> = natural.iter().zip(&min_w).map(|(n, m)| (*n).min(lo.max(*m))).collect();
                // Hand leftover cells to the columns that were cut the most.
                let mut left = budget.saturating_sub(w.iter().sum());
                while left > 0 {
                    let Some((i, _)) = w
                        .iter()
                        .enumerate()
                        .filter(|(i, wi)| **wi < natural[*i])
                        .max_by_key(|(i, wi)| natural[*i] - **wi)
                    else {
                        break;
                    };
                    w[i] += 1;
                    left -= 1;
                }
                Some(w)
            }
        };
        let Some(widths) = widths else {
            self.emit_table_records(&t, ncols, &first, &cont);
            return;
        };
        let border = theme.border;
        let mut first_line = true;
        for (r, row) in t.rows.iter().enumerate() {
            let header = r < t.header_rows;
            let mut cells: Vec<Vec<Line<'static>>> = Vec::with_capacity(ncols);
            for (c, &cw) in widths.iter().enumerate() {
                let mut w = Wrapper::new(cw, &[], &[]);
                if let Some(cell) = row.get(c) {
                    for (st, text) in cell {
                        let st = if header { st.add_modifier(Modifier::BOLD) } else { *st };
                        w.push(st, text);
                    }
                }
                cells.push(w.finish());
            }
            let height = cells.iter().map(Vec::len).max().unwrap_or(1);
            for k in 0..height {
                let prefix = if first_line { &first } else { &cont };
                let mut spans = prefix.clone();
                for c in 0..ncols {
                    let (content, cw) = match cells[c].get(k) {
                        Some(l) => (l.spans.clone(), wrap::line_width(l)),
                        None => (Vec::new(), 0),
                    };
                    let pad = widths[c].saturating_sub(cw);
                    let align = t.aligns.get(c).copied().unwrap_or(Alignment::None);
                    let (lpad, rpad) = match align {
                        Alignment::Right => (pad, 0),
                        Alignment::Center => (pad / 2, pad - pad / 2),
                        Alignment::Left | Alignment::None => (0, pad),
                    };
                    if lpad > 0 {
                        spans.push(spaces(lpad));
                    }
                    spans.extend(content);
                    let last = c + 1 == ncols;
                    if rpad > 0 && !last {
                        spans.push(spaces(rpad));
                    }
                    if !last {
                        spans.push(Span::styled(" │ ", border));
                    }
                }
                self.emit(Line::from(spans));
                first_line = false;
            }
            if header && r + 1 == t.header_rows {
                let mut spans = cont.clone();
                let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
                spans.push(Span::styled(rule.join("─┼─"), border));
                self.emit(Line::from(spans));
            }
        }
    }

    /// Narrow fallback: one "Header: value" line per cell, records separated by blank lines.
    fn emit_table_records(&mut self, t: &Table<'a>, ncols: usize, first: &[Span<'static>], cont: &[Span<'static>]) {
        let header_text = |c: usize| -> String {
            t.rows
                .first()
                .filter(|_| t.header_rows > 0)
                .and_then(|r| r.get(c))
                .map(|cell| cell.iter().map(|(_, s)| s.as_ref()).collect::<String>().trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("{}", c + 1))
        };
        let data = &t.rows[t.header_rows.min(t.rows.len())..];
        let mut first_line = true;
        for (r, row) in data.iter().enumerate() {
            if r > 0 {
                self.deferred_blank = Some(blank_with_prefix(cont, self.width));
            }
            for c in 0..ncols {
                let label = format!("{}: ", header_text(c));
                let p = if first_line { first } else { cont };
                let mut w = Wrapper::new(self.width, p, cont);
                w.push(self.theme.dim.add_modifier(Modifier::BOLD), &label);
                if let Some(cell) = row.get(c) {
                    for (st, text) in cell {
                        w.push(*st, text);
                    }
                }
                for l in w.finish() {
                    self.emit(l);
                }
                first_line = false;
            }
        }
    }
}

/// The prefix of a top-level block (no containers), dropped when it leaves no room.
pub(crate) fn top_prefix(base: &[Span<'static>], width: usize) -> Vec<Span<'static>> {
    if spans_width(base) + 1 > width { Vec::new() } else { base.to_vec() }
}

/// Geometry and styles of a fenced code panel. Rows are rendered per source line, so a block
/// that is still streaming can be rendered line by line with the same result as all at once.
pub(crate) struct CodePanel<'t> {
    theme: &'t Theme,
    first: Vec<Span<'static>>,
    cont: Vec<Span<'static>>,
    avail: usize,
    pad: usize,
    inner: usize,
    label: String,
    panel: Style,
}

impl<'t> CodePanel<'t> {
    pub(crate) fn new(
        theme: &'t Theme,
        width: usize,
        mut first: Vec<Span<'static>>,
        mut cont: Vec<Span<'static>>,
        info: &str,
    ) -> Self {
        let mut pw = spans_width(&first).max(spans_width(&cont));
        if pw + 4 > width {
            first.clear();
            cont.clear();
            pw = 0;
        }
        let avail = width.saturating_sub(pw).max(1);
        // One cell of padding on each side inside the panel (none when it would not fit).
        let pad = usize::from(avail >= 3);
        Self {
            theme,
            first,
            cont,
            avail,
            pad,
            inner: avail - 2 * pad,
            label: highlight::lang_display(info),
            panel: Style::new().bg(theme.code_block.bg.unwrap_or_default()),
        }
    }

    /// Appends the rows of one source line. `hl` holds its highlighted runs (plain when
    /// `None`); the first line of a block carries the first-line prefix and the language label.
    pub(crate) fn rows(&self, src: &str, hl: Option<&HlLine>, first_line: bool, out: &mut Vec<Line<'static>>) {
        let plain = self.theme.code_block;
        let owned: Vec<(Style, Cow<'_, str>)> = match hl {
            Some(h) => h.iter().map(|(st, t)| (plain.patch(*st), wrap::sanitize_local(t))).collect(),
            None => vec![(plain, wrap::sanitize_local(src))],
        };
        let mut w = Wrapper::new(self.inner, &[], &[]).keep_indent(true);
        for (st, t) in &owned {
            w.push(*st, t);
        }
        for (k, row) in w.finish().into_iter().enumerate() {
            let first_row = first_line && k == 0;
            let prefix = if first_row { &self.first } else { &self.cont };
            let mut spans = prefix.clone();
            if self.pad == 1 {
                spans.push(Span::styled(" ", self.panel));
            }
            let content_w = wrap::line_width(&row);
            spans.extend(row.spans);
            let mut line = Line::from(spans);
            let target = spans_width(prefix) + self.avail;
            let label_w = str_width(&self.label);
            if first_row && self.pad == 1 && label_w > 0 && content_w + label_w + 3 <= self.avail {
                pad_line(&mut line, target - label_w - 1, self.panel);
                line.spans.push(Span::styled(self.label.clone(), self.theme.dim.bg(self.panel.bg.unwrap_or_default())));
                push_span(&mut line.spans, " ", self.panel);
            } else {
                pad_line(&mut line, target, self.panel);
            }
            out.push(line);
        }
    }
}

/// Byte offset up to which `src` can be rendered as finished markdown while more text is still
/// arriving, or 0. Candidates: the start of a column-0 line after a blank line, the start of a
/// column-0 fence opener, and the end of the closing line of a fence opened at column 0 (all
/// outside fenced code). Such lines always begin a new top-level block, so rendering both
/// sides separately (joined by one blank line) gives the same lines as rendering the whole.
pub(crate) fn stable_boundary(src: &str) -> usize {
    // (fence char, fence length, opened at column 0)
    let mut fence: Option<(u8, usize, bool)> = None;
    let mut boundary = 0;
    let mut off = 0;
    let mut prev_blank = false;
    for line in src.split_inclusive('\n') {
        let complete = line.ends_with('\n');
        let indent = leading_indent(line);
        let t = line.trim_start_matches([' ', '\t']);
        if let Some((ch, len, top)) = fence {
            if complete && indent <= 3 && closes_fence(t, ch, len) {
                fence = None;
                if top {
                    boundary = off + line.len();
                }
            }
            prev_blank = false;
        } else {
            let blank = t.trim().is_empty();
            // Fences indented 4+ are either indented code or nested in a list item; a column-0
            // line after a blank line ends both, so only 0-3 indents can hide boundaries.
            let opener = if indent <= 3 { opens_fence(t) } else { None };
            if !blank && indent == 0 && (prev_blank || opener.is_some()) {
                boundary = off;
            }
            if let Some((ch, len)) = opener {
                fence = Some((ch, len, indent == 0));
                prev_blank = false;
            } else {
                prev_blank = complete && blank;
            }
        }
        off += line.len();
    }
    boundary
}

/// Indentation in columns (tab stops of 4), as CommonMark measures it.
pub(crate) fn leading_indent(line: &str) -> usize {
    let mut col = 0;
    for b in line.bytes() {
        match b {
            b' ' => col += 1,
            b'\t' => col += 4 - col % 4,
            _ => break,
        }
    }
    col
}

/// A complete column-0 fence opener at the start of `src`: (info, fence char, length, opener
/// line length including its newline).
pub(crate) fn open_fence_line(src: &str) -> Option<(String, u8, usize, usize)> {
    let nl = src.find('\n')?;
    let line = &src[..nl];
    let (ch, len) = opens_fence(line)?;
    let info = line[len..].trim().to_owned();
    Some((info, ch, len, nl + 1))
}

fn opens_fence(t: &str) -> Option<(u8, usize)> {
    let b = t.as_bytes();
    let ch = *b.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = b.iter().take_while(|c| **c == ch).count();
    if len < 3 {
        return None;
    }
    // A backtick fence's info string may not contain backticks.
    if ch == b'`' && t[len..].contains('`') {
        return None;
    }
    Some((ch, len))
}

pub(crate) fn closes_fence(t: &str, ch: u8, len: usize) -> bool {
    let t = t.trim_end();
    let n = t.bytes().take_while(|c| *c == ch).count();
    n >= len && n == t.len()
}

/// True when the source of a fenced code block ends with a closing fence line.
fn fence_closed(block: &str) -> bool {
    let trimmed = block.trim_end_matches(['\n', '\r', ' ']);
    let mut lines = trimmed.lines();
    let Some(open) = lines.next() else { return false };
    let Some(last) = trimmed.lines().last() else { return false };
    if trimmed.lines().count() < 2 {
        return false;
    }
    let open = open.trim_start();
    let fence_char = match open.chars().next() {
        Some(c @ ('`' | '~')) => c,
        _ => return false,
    };
    let open_len = open.chars().take_while(|c| *c == fence_char).count();
    let last = last.trim();
    let close_len = last.chars().take_while(|c| *c == fence_char).count();
    close_len >= open_len.max(3) && last.chars().all(|c| c == fence_char)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>().trim_end().to_owned())
            .collect()
    }

    fn md(text: &str, width: u16) -> Vec<String> {
        plain(&render_markdown(text, width, &Theme::dark()))
    }

    #[test]
    fn paragraphs_and_headings() {
        let out = md("# Title\n\nSome *emphasis* and **strong** text.\n\n## Sub\nmore", 40);
        assert_eq!(out, ["Title", "", "Some emphasis and strong text.", "", "Sub", "", "more"]);
    }

    #[test]
    fn lists_nested_numbered_and_tasks() {
        let out = md("- one\n- two\n  - nested item\n- three\n\n1. first\n2. second\n\n- [x] done\n- [ ] todo", 40);
        assert_eq!(
            out,
            [
                "• one",
                "• two",
                "  ◦ nested item",
                "• three",
                "",
                "1. first",
                "2. second",
                "",
                "• [✓] done",
                "• [ ] todo"
            ]
        );
    }

    #[test]
    fn list_items_hang_indent() {
        let out = md("- a long item that will need to wrap onto the next line", 20);
        assert_eq!(out, ["• a long item that", "  will need to wrap", "  onto the next line"]);
    }

    #[test]
    fn loose_list_has_blank_lines() {
        let out = md("- a\n\n- b\n", 20);
        assert_eq!(out, ["• a", "", "• b"]);
    }

    #[test]
    fn block_quotes() {
        let out = md("> quoted text\n>\n> second para", 30);
        assert_eq!(out, ["│ quoted text", "│", "│ second para"]);
    }

    #[test]
    fn code_blocks_fill_width_and_label() {
        let lines = render_markdown("```rust\nfn main() {}\n```", 30, &Theme::dark());
        assert_eq!(lines.len(), 1);
        assert_eq!(wrap::line_width(&lines[0]), 30);
        let text = plain(&lines);
        assert_eq!(text[0], " fn main() {}            rust");
    }

    #[test]
    fn unclosed_fence_renders_as_code() {
        let lines = render_markdown("text\n\n```python\ndef f():\n    pass", 40, &Theme::dark());
        let text = plain(&lines);
        assert_eq!(text[0], "text");
        assert_eq!(text[2], format!(" def f():{}python", " ".repeat(24)));
        assert_eq!(text[3], "     pass");
        assert!(lines[3].spans.iter().any(|s| s.style.bg.is_some()));
    }

    #[test]
    fn tables_align_and_fall_back() {
        let src = "| Name | Size |\n|:-----|-----:|\n| foo | 12 |\n| barbaz | 3 |";
        assert_eq!(md(src, 40), ["Name   │ Size", "───────┼─────", "foo    │   12", "barbaz │    3"]);
        let narrow = md(src, 8);
        assert_eq!(narrow, ["Name:", "foo", "Size: 12", "", "Name:", "barbaz", "Size: 3"]);
    }

    #[test]
    fn wide_table_wraps_cells() {
        let src = "| a | b |\n|---|---|\n| short | a much longer cell that has to wrap |";
        let out = md(src, 30);
        for l in &out {
            assert!(str_width(l) <= 30, "{l:?}");
        }
        assert!(out.len() > 3);
    }

    #[test]
    fn links_and_rules() {
        let out = md("see [docs](https://example.com) or <https://x.dev>\n\n---", 60);
        assert_eq!(out, ["see docs (https://example.com) or https://x.dev", "", &"─".repeat(60)]);
    }

    #[test]
    fn never_wider_than_width() {
        let src = "# Heading with a fairly long title\n\n> quote with `code` and **bold** text that wraps\n\n\
                   - item\n  - nested with 日本語のテキスト and emoji 👍🏽👍🏽\n\n\
                   ```rust\nfn very_long_function_name_without_breaks_abcdefghijklmnopqrstuvwxyz() {}\n```\n\n\
                   | col | other |\n|---|---|\n| 中文 | x |";
        let theme = Theme::dark();
        for w in 1..60u16 {
            for l in render_markdown(src, w, &theme) {
                assert!(wrap::line_width(&l) <= w as usize, "width {w}: {l:?}");
            }
        }
    }

    #[test]
    fn highlight_does_not_change_layout() {
        let src = "intro\n\n```rust\nfn main() {\n\tlet s = \"héllo wörld 日本\"; // comment that is long enough to wrap around\n}\n```\n";
        let theme = Theme::dark();
        for w in [10usize, 20, 33, 80] {
            let mut a = Vec::new();
            let mut b = Vec::new();
            let on = render_into(
                src,
                w,
                &theme,
                &MdOptions { highlight: true, base_style: Style::new(), hard_breaks: false },
                &[],
                None,
                &mut a,
            );
            let off = render_into(
                src,
                w,
                &theme,
                &MdOptions { highlight: false, base_style: Style::new(), hard_breaks: false },
                &[],
                None,
                &mut b,
            );
            assert!(!on.has_code);
            assert!(off.has_code);
            assert_eq!(plain(&a), plain(&b), "width {w}");
        }
    }

    #[test]
    fn stable_boundaries() {
        assert_eq!(stable_boundary("para one\n\npara two"), 10);
        assert_eq!(stable_boundary("para one\n\n"), 0);
        assert_eq!(stable_boundary("- a\n\n  continued"), 0);
        assert_eq!(stable_boundary("```\ncode\n\nmore code\n"), 0);
        assert_eq!(stable_boundary("```\ncode\n\nmore\n```\n\nafter"), 20);
        assert_eq!(stable_boundary("a\n\nb\n\nc"), 6);
        assert_eq!(stable_boundary("x\n\n    indented code"), 0);
    }

    #[test]
    fn split_render_equals_full_render() {
        let docs = [
            "# Title\n\nIntro paragraph with `code`.\n\n- a\n- b\n\n1. one\n\n2. two\n\n> quote\n\n```rust\nfn x() {}\n\nfn y() {}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nEnd.",
            "Para\n\n---\n\nmore\n\n- loose\n\n- list\n\n  with continuation\n\ndone",
        ];
        let theme = Theme::dark();
        let opts = MdOptions { highlight: true, base_style: Style::new(), hard_breaks: false };
        for doc in docs {
            for w in [20usize, 50, 90] {
                let mut full = Vec::new();
                render_into(doc, w, &theme, &opts, &[], None, &mut full);
                let b = stable_boundary(doc);
                assert!(b > 0);
                let mut head = Vec::new();
                render_into(&doc[..b], w, &theme, &opts, &[], None, &mut head);
                let mut tail = Vec::new();
                render_into(&doc[b..], w, &theme, &opts, &[], None, &mut tail);
                let mut joined = head;
                joined.push(Line::default());
                joined.extend(tail);
                assert_eq!(plain(&joined), plain(&full), "width {w}");
            }
        }
    }

    fn md_hard(text: &str, width: usize) -> Vec<String> {
        let mut out = Vec::new();
        let opts = MdOptions { highlight: false, base_style: Style::new(), hard_breaks: true };
        render_into(text, width, &Theme::dark(), &opts, &[], None, &mut out);
        plain(&out)
    }

    #[test]
    fn soft_breaks_join_lines_by_default() {
        assert_eq!(md("a\nb", 40), ["a b"]);
    }

    #[test]
    fn hard_breaks_option_keeps_single_newlines() {
        assert_eq!(md_hard("a\nb", 40), ["a", "b"]);
        assert_eq!(
            md_hard("first line\r\nsecond line\n\nnew paragraph", 40),
            ["first line", "second line", "", "new paragraph"]
        );
        // Each kept line wraps on its own, under the container's continuation prefix.
        assert_eq!(
            md_hard("- item one\n  more words that wrap here\n- two", 16),
            ["• item one", "  more words", "  that wrap here", "• two"]
        );
        assert_eq!(md_hard("> a\n> b", 20), ["│ a", "│ b"]);
        // Styles carry across the break; trailing-space and backslash hard breaks still work.
        assert_eq!(md_hard("**bold\nstill bold**  \nnext\\\nlast", 40), ["bold", "still bold", "next", "last"]);
        let mut out = Vec::new();
        let opts = MdOptions { highlight: false, base_style: Style::new(), hard_breaks: true };
        render_into("**bold\nstill bold**", 40, &Theme::dark(), &opts, &[], None, &mut out);
        assert!(
            out[1].spans.iter().any(|s| s.content.contains("still") && s.style.add_modifier.contains(Modifier::BOLD)),
            "{:?}",
            out[1]
        );
        // Code blocks and tables are unaffected.
        assert_eq!(md_hard("```\nx\ny\n```", 10).len(), 2);
        assert_eq!(md_hard("| a | b |\n|---|---|\n| 1 | 2 |", 40), ["a │ b", "──┼──", "1 │ 2"]);
    }

    #[test]
    fn fence_detection() {
        assert!(fence_closed("```rust\nx\n```"));
        assert!(fence_closed("~~~~\nx\n~~~~\n"));
        assert!(!fence_closed("```rust\nx\n"));
        assert!(!fence_closed("````\nx\n```"));
        assert!(!fence_closed("```"));
    }
}
