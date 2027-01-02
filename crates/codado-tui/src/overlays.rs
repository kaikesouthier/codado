//! Modal overlays: model picker, session switcher, delete confirmation, help, image viewer and
//! the permission prompt. State lives here; key handling lives in `app`.

use crate::editor::{Editor, str_width};
use crate::fuzzy::{self, Match};
use crate::sidebar::{self, RowState, display_title, truncate};
use crate::status::{fmt_age, fmt_bytes, fmt_price, fmt_tokens};
use crate::theme;
use codado_core::{AttachmentKind, AttachmentMeta, ModelInfo, ModelRef, PermissionRequest, Session, SessionId};
use codado_view::display_safe;
use image::DynamicImage;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, StatefulWidget, Widget};
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::thread::ThreadProtocol;
use ratatui_image::{Resize, StatefulImage};
use std::sync::Arc;

pub enum Overlay {
    Models(ModelPicker),
    Sessions(SessionSwitcher),
    ConfirmDelete { id: SessionId, title: String },
    Help { scroll: u16 },
    Image(ImageViewer),
    /// Lines to read (`/mcp`): a scrollable panel, closed with Esc.
    Text { title: String, lines: Vec<String>, scroll: u16 },
    /// Lines to read, then `y` runs `action` (`yes` says what it does) and `n`/Esc closes.
    Confirm { title: String, lines: Vec<String>, yes: String, action: Box<crate::app::Action>, scroll: u16 },
}

/// Centered rect of at most `w`×`h` inside `area`.
pub fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

/// Clears `rect`, draws a rounded panel with `title`, returns the inner area.
pub fn panel(buf: &mut Buffer, rect: Rect, title: Line<'_>, border: Style) -> Rect {
    Clear.render(rect, buf);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border)
        .style(Style::new().bg(theme::PANEL))
        .title(title);
    let inner = block.inner(rect);
    block.render(rect, buf);
    inner
}

fn title_line(text: &str) -> Line<'static> {
    Line::from(vec![Span::raw(" "), Span::styled(text.to_owned(), theme::bold(theme::FG_BRIGHT)), Span::raw(" ")])
}

/// Draws a one-line query box (`> query`) and returns the cursor position.
fn query_box(buf: &mut Buffer, area: Rect, query: &Editor, placeholder: &str) -> Position {
    let prompt = Span::styled("› ", Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD));
    let line = if query.is_empty() {
        Line::from(vec![prompt, Span::styled(placeholder.to_owned(), theme::faint())])
    } else {
        Line::from(vec![prompt, Span::styled(query.text().to_owned(), theme::bright())])
    };
    buf.set_line(area.x + 1, area.y, &line, area.width.saturating_sub(2));
    let before = str_width(&query.text()[..query.cursor()]);
    Position::new((area.x + 3 + before as u16).min(area.right().saturating_sub(1)), area.y)
}

fn hint_line(items: &[(&str, &str)]) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    for (i, (k, v)) in items.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", theme::dim()));
        }
        spans.push(Span::styled((*k).to_owned(), theme::key_hint()));
        spans.push(Span::styled(format!(" {v}"), theme::dim()));
    }
    Line::from(spans)
}

fn highlighted(text: &str, positions: &[usize], base: Style) -> Vec<Span<'static>> {
    if positions.is_empty() {
        return vec![Span::styled(text.to_owned(), base)];
    }
    let mut spans = Vec::new();
    let mut cur = String::new();
    let mut cur_hl = false;
    for (i, c) in text.chars().enumerate() {
        let hl = positions.binary_search(&i).is_ok();
        if hl != cur_hl && !cur.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut cur), if cur_hl { base.patch(theme::match_hl()) } else { base }));
        }
        cur_hl = hl;
        cur.push(c);
    }
    if !cur.is_empty() {
        spans.push(Span::styled(cur, if cur_hl { base.patch(theme::match_hl()) } else { base }));
    }
    spans
}

/// Moves a list selection: single steps wrap around, page jumps stop at the ends.
fn step(selected: usize, len: usize, delta: isize) -> usize {
    let n = len as isize;
    let next = selected as isize + delta;
    if delta.abs() == 1 { next.rem_euclid(n) as usize } else { next.clamp(0, n - 1) as usize }
}

// ---------------------------------------------------------------------------------------------
// Model picker

pub struct ModelPicker {
    pub query: Editor,
    pub selected: usize,
    pub current: Option<ModelRef>,
    pub loading: bool,
    /// Indices into the model list, in display order (grouped by provider).
    pub filtered: Vec<usize>,
    scroll: usize,
}

impl ModelPicker {
    pub fn new(current: Option<ModelRef>, models: &[ModelInfo]) -> Self {
        let mut p = Self { query: Editor::new(), selected: 0, current, loading: models.is_empty(), filtered: Vec::new(), scroll: 0 };
        p.refilter(models);
        if let Some(cur) = &p.current
            && let Some(i) = p.filtered.iter().position(|&m| models[m].model_ref() == *cur)
        {
            p.selected = i;
        }
        p
    }

    pub fn refilter(&mut self, models: &[ModelInfo]) {
        let q = self.query.text().trim().to_owned();
        let keys: Vec<String> = models.iter().map(|m| format!("{}/{} {}", m.provider, m.id, m.display_name)).collect();
        let ranked = fuzzy::rank(&q, keys.iter().enumerate().map(|(i, k)| (i, k.as_str())), usize::MAX);
        // Group by provider: providers ordered by their best-ranked model.
        let mut providers: Vec<&str> = Vec::new();
        for (i, _) in &ranked {
            let p = models[*i].provider.as_str();
            if !providers.contains(&p) {
                providers.push(p);
            }
        }
        if q.is_empty() {
            providers.sort_unstable();
        }
        let mut out = Vec::with_capacity(ranked.len());
        for p in providers {
            out.extend(ranked.iter().filter(|(i, _)| models[*i].provider == p).map(|(i, _)| *i));
        }
        let prev = self.filtered.get(self.selected).copied();
        self.filtered = out;
        self.selected = prev.and_then(|m| self.filtered.iter().position(|&x| x == m)).unwrap_or(0);
        if self.selected >= self.filtered.len() {
            self.selected = 0;
        }
    }

    pub fn selected_model<'a>(&self, models: &'a [ModelInfo]) -> Option<&'a ModelInfo> {
        self.filtered.get(self.selected).and_then(|&i| models.get(i))
    }

    pub fn move_by(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            return;
        }
        self.selected = step(self.selected, self.filtered.len(), delta);
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, models: &[ModelInfo]) -> Position {
        let groups = {
            let mut g: Vec<&str> = self.filtered.iter().map(|&i| models[i].provider.as_str()).collect();
            g.dedup();
            g.len()
        };
        let want_h = (self.filtered.len() + groups + 6).max(12) as u16;
        let rect = centered(area, area.width.saturating_sub(6).min(108), area.height.saturating_sub(4).min(want_h));
        let title = if self.loading { title_line("Select model · loading…") } else { title_line("Select model") };
        let inner = panel(buf, rect, title, Style::new().fg(theme::BORDER_FOCUS));
        if inner.height < 4 || inner.width < 20 {
            return Position::new(inner.x, inner.y);
        }
        let cursor = query_box(buf, inner, &self.query, "search models");
        let list = Rect::new(inner.x, inner.y + 2, inner.width, inner.height.saturating_sub(4));
        let footer_y = inner.bottom() - 1;
        buf.set_line(
            inner.x,
            footer_y,
            &hint_line(&[("↑↓", "move"), ("enter", "select"), ("r", "refresh"), ("esc", "close")]),
            inner.width,
        );

        // Display rows: provider headers + models.
        enum RowKind {
            Header(String),
            Model(usize, usize),
        }
        let mut rows: Vec<RowKind> = Vec::new();
        let mut last_provider: Option<&str> = None;
        for (pos, &mi) in self.filtered.iter().enumerate() {
            let p = models[mi].provider.as_str();
            if last_provider != Some(p) {
                rows.push(RowKind::Header(p.to_owned()));
                last_provider = Some(p);
            }
            rows.push(RowKind::Model(pos, mi));
        }
        if rows.is_empty() {
            let msg = if self.loading { "  loading models…" } else { "  no models match" };
            buf.set_line(list.x, list.y, &Line::styled(msg, theme::faint()), list.width);
            return cursor;
        }
        let sel_row = rows.iter().position(|r| matches!(r, RowKind::Model(p, _) if *p == self.selected)).unwrap_or(0);
        let h = list.height as usize;
        if sel_row < self.scroll + 1 {
            self.scroll = sel_row.saturating_sub(1);
        } else if h > 0 && sel_row >= self.scroll + h {
            self.scroll = sel_row + 1 - h;
        }
        let w = list.width as usize;
        let show_cache = w >= 70;
        let show_badges = w >= 86;
        // marker+space (3) · ctx (10) · prices (15) · cache (15) · badges (2+8+1+11).
        let fixed = 3 + 10 + 15 + if show_cache { 15 } else { 0 } + if show_badges { 22 } else { 0 };
        let name_w = w.saturating_sub(fixed).max(8);
        for (i, row) in rows.iter().enumerate().skip(self.scroll).take(h) {
            let y = list.y + (i - self.scroll) as u16;
            match row {
                RowKind::Header(p) => {
                    let line = Line::from(vec![Span::styled(format!(" {p}"), theme::bold(theme::PURPLE))]);
                    buf.set_line(list.x, y, &line, list.width);
                }
                RowKind::Model(pos, mi) => {
                    let m = &models[*mi];
                    let selected = *pos == self.selected;
                    let is_current = self.current.as_ref().is_some_and(|c| *c == m.model_ref());
                    let base = if selected { theme::selected() } else { Style::new().bg(theme::PANEL) };
                    let name = if m.display_name.trim().is_empty() { m.id.clone() } else { m.display_name.clone() };
                    let name = truncate(&name, name_w);
                    let mut spans = vec![
                        Span::styled(if is_current { " ●" } else { "  " }, base.fg(theme::GREEN)),
                        Span::styled(format!(" {name}"), if selected { base.add_modifier(Modifier::BOLD) } else { base.fg(theme::FG) }),
                        Span::styled(" ".repeat(name_w.saturating_sub(str_width(&name))), base),
                        Span::styled(format!("{:>6} ctx", fmt_tokens(m.context_window)), base.fg(theme::FG)),
                    ];
                    let (pin, pout, pcache) = match &m.pricing {
                        Some(p) => (fmt_price(p.input_per_mtok), fmt_price(p.output_per_mtok), fmt_price(p.cache_hit_per_mtok)),
                        None => ("–".into(), "–".into(), "–".into()),
                    };
                    spans.push(Span::styled(format!("  {:>13}", format!("{pin}/{pout}")), base.fg(theme::GREEN)));
                    if show_cache {
                        spans.push(Span::styled(format!("  cache {:>7}", pcache), base.fg(theme::DIM)));
                    }
                    if show_badges {
                        spans.push(Span::styled("  ", base));
                        if m.supports_images {
                            spans.push(Span::styled(" vision ", Style::new().fg(theme::PANEL).bg(theme::CYAN)));
                        } else {
                            spans.push(Span::styled("        ", base));
                        }
                        spans.push(Span::styled(" ", base));
                        if m.supports_reasoning {
                            spans.push(Span::styled(" reasoning ", Style::new().fg(theme::PANEL).bg(theme::PURPLE)));
                        }
                    }
                    buf.set_style(Rect::new(list.x, y, list.width, 1), base);
                    buf.set_line(list.x, y, &Line::from(spans), list.width);
                }
            }
        }
        cursor
    }
}

// ---------------------------------------------------------------------------------------------
// Session switcher

pub struct SessionSwitcher {
    pub query: Editor,
    pub selected: usize,
    /// (index into the session list, match).
    pub filtered: Vec<(usize, Match)>,
    scroll: usize,
}

impl SessionSwitcher {
    pub fn new(sessions: &[Session], focused: Option<&SessionId>) -> Self {
        let mut s = Self { query: Editor::new(), selected: 0, filtered: Vec::new(), scroll: 0 };
        s.refilter(sessions);
        if let Some(f) = focused
            && let Some(i) = s.filtered.iter().position(|(i, _)| sessions[*i].id == *f)
        {
            s.selected = i;
        }
        s
    }

    pub fn refilter(&mut self, sessions: &[Session]) {
        let titles: Vec<String> = sessions.iter().map(display_title).collect();
        self.filtered = fuzzy::rank(self.query.text(), titles.iter().enumerate().map(|(i, t)| (i, t.as_str())), usize::MAX);
        if self.selected >= self.filtered.len() {
            self.selected = 0;
        }
    }

    pub fn selected_id(&self, sessions: &[Session]) -> Option<SessionId> {
        self.filtered.get(self.selected).and_then(|(i, _)| sessions.get(*i)).map(|s| s.id.clone())
    }

    pub fn move_by(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            return;
        }
        self.selected = step(self.selected, self.filtered.len(), delta);
    }

    pub fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        sessions: &[Session],
        rows: &dyn Fn(&Session) -> RowState,
        now_ms: i64,
        spinner: usize,
    ) -> Position {
        let rect = centered(area, area.width.saturating_sub(8).min(90), area.height.saturating_sub(4).min(24));
        let inner = panel(buf, rect, title_line("Switch session"), Style::new().fg(theme::BORDER_FOCUS));
        if inner.height < 4 || inner.width < 16 {
            return Position::new(inner.x, inner.y);
        }
        let cursor = query_box(buf, inner, &self.query, "search sessions");
        let list = Rect::new(inner.x, inner.y + 2, inner.width, inner.height.saturating_sub(4));
        buf.set_line(
            inner.x,
            inner.bottom() - 1,
            &hint_line(&[("↑↓", "move"), ("enter", "open"), ("^N", "new"), ("esc", "close")]),
            inner.width,
        );
        if self.filtered.is_empty() {
            buf.set_line(list.x, list.y, &Line::styled("  no sessions match", theme::faint()), list.width);
            return cursor;
        }
        let h = list.height as usize;
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if h > 0 && self.selected >= self.scroll + h {
            self.scroll = self.selected + 1 - h;
        }
        let w = list.width as usize;
        for (row, (si, m)) in self.filtered.iter().enumerate().skip(self.scroll).take(h) {
            let s = &sessions[*si];
            let y = list.y + (row - self.scroll) as u16;
            let selected = row == self.selected;
            let base = if selected { theme::selected() } else { Style::new().bg(theme::PANEL) };
            let (g, gs) = sidebar::glyph(s, rows(s), spinner);
            let age = fmt_age(now_ms - s.updated_at.max(s.created_at));
            let cwd = short_path(&s.cwd, 24);
            let right = format!("{}  {}  {:>3} ", cwd, s.model.model, age);
            let title_w = w.saturating_sub(4 + str_width(&right) + 1);
            let title = truncate(&display_title(s), title_w);
            let positions: Vec<usize> = m.positions.iter().copied().filter(|&p| p < title.chars().count()).collect();
            let mut spans = vec![Span::styled(" ", base), Span::styled(g, base.patch(gs)), Span::styled(" ", base)];
            let tstyle = if selected { base.add_modifier(Modifier::BOLD) } else { base.fg(theme::FG) };
            spans.extend(highlighted(&title, &positions, tstyle));
            spans.push(Span::styled(" ".repeat(title_w.saturating_sub(str_width(&title)) + 1), base));
            spans.push(Span::styled(right, base.fg(theme::FAINT)));
            buf.set_style(Rect::new(list.x, y, list.width, 1), base);
            buf.set_line(list.x, y, &Line::from(spans), list.width);
        }
        cursor
    }
}

/// Keeps the end of `s` (file names matter more than their directories): `…/src/lib.rs`.
pub fn truncate_start(s: &str, max: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    if str_width(s) <= max {
        return s.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut w = 0;
    for g in s.graphemes(true).rev() {
        let gw = crate::editor::grapheme_width(g);
        if w + gw > max.saturating_sub(1) {
            break;
        }
        kept.push(g);
        w += gw;
    }
    kept.reverse();
    format!("…{}", kept.concat())
}

/// `C:\Users\me\code\proj` → `…\code\proj` within `max` columns.
pub fn short_path(p: &str, max: usize) -> String {
    if str_width(p) <= max {
        return p.to_owned();
    }
    let sep = if p.contains('\\') { '\\' } else { '/' };
    let parts: Vec<&str> = p.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
    let mut out = String::new();
    for part in parts.iter().rev() {
        let candidate = if out.is_empty() { part.to_string() } else { format!("{part}{sep}{out}") };
        if str_width(&candidate) + 2 > max {
            break;
        }
        out = candidate;
    }
    if out.is_empty() { truncate(parts.last().copied().unwrap_or(p), max) } else { format!("…{sep}{out}") }
}

// ---------------------------------------------------------------------------------------------
// Confirm delete / help

pub fn render_confirm_delete(area: Rect, buf: &mut Buffer, title: &str) {
    let rect = centered(area, 56, 7);
    let inner = panel(buf, rect, title_line("Delete session"), Style::new().fg(theme::RED));
    if inner.height < 3 {
        return;
    }
    let t = truncate(title, inner.width.saturating_sub(6) as usize);
    buf.set_line(inner.x + 1, inner.y, &Line::from(vec![Span::styled("Delete ", theme::text()), Span::styled(format!("“{t}”"), theme::bold(theme::FG_BRIGHT)), Span::styled("?", theme::text())]), inner.width - 1);
    buf.set_line(inner.x + 1, inner.y + 1, &Line::styled("Its messages and attachments are removed for good.", theme::dim()), inner.width - 1);
    let keys = Line::from(vec![
        Span::styled(" y ", Style::new().fg(theme::PANEL).bg(theme::RED).add_modifier(Modifier::BOLD)),
        Span::styled(" delete    ", theme::text()),
        Span::styled(" n ", Style::new().fg(theme::PANEL).bg(theme::DIM).add_modifier(Modifier::BOLD)),
        Span::styled(" keep", theme::text()),
    ]);
    buf.set_line(inner.x + 1, inner.bottom() - 1, &keys, inner.width - 1);
}

const HELP: &[(&str, &str)] = &[
    ("Enter", "send (queues while running)"),
    ("Shift+Enter · Alt+Enter · Ctrl+J", "newline"),
    ("Ctrl+Enter · Alt+S", "steer the running turn"),
    ("Esc", "abort the running turn"),
    ("Ctrl+C", "clear input · abort · quit (twice)"),
    ("Up / Down", "history (at first/last line)"),
    ("Ctrl+←/→", "jump words"),
    ("Ctrl+U", "clear input"),
    ("Ctrl+V · Alt+V", "paste image / text from clipboard"),
    ("Tab", "accept completion"),
    ("@", "attach a file"),
    ("/", "commands"),
    ("PgUp / PgDn · wheel", "scroll transcript"),
    ("Ctrl+Home / Ctrl+End", "top / follow output"),
    ("Ctrl+B", "toggle sidebar"),
    ("Ctrl+P", "switch session"),
    ("Ctrl+N", "new session"),
    ("Ctrl+X", "delete session"),
    ("Shift+Tab · Alt+M", "cycle permission mode"),
    ("Ctrl+O", "expand tool output"),
    ("Ctrl+T", "expand reasoning"),
    ("Ctrl+I", "view latest image"),
    ("Ctrl+L", "redraw screen"),
];

pub fn render_help(area: Rect, buf: &mut Buffer, scroll: &mut u16) {
    let rect = centered(area, area.width.saturating_sub(4).min(84), area.height.saturating_sub(4).min(44));
    let inner = panel(buf, rect, title_line("Keys & commands"), Style::new().fg(theme::BORDER_FOCUS));
    let mut lines: Vec<Line> = vec![Line::styled(" Keys", theme::bold(theme::PURPLE))];
    for (k, v) in HELP {
        lines.push(Line::from(vec![
            Span::styled(format!("   {k:<36}"), theme::key_hint()),
            Span::styled((*v).to_owned(), theme::dim()),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(" Commands", theme::bold(theme::PURPLE)));
    for c in crate::commands::COMMANDS {
        let name = if c.args.is_empty() { format!("/{}", c.name) } else { format!("/{} {}", c.name, c.args) };
        lines.push(Line::from(vec![
            Span::styled(format!("   {name:<36}"), Style::new().fg(theme::ACCENT)),
            Span::styled(c.help.to_owned(), theme::dim()),
        ]));
    }
    let h = inner.height.saturating_sub(1) as usize;
    let max = lines.len().saturating_sub(h) as u16;
    *scroll = (*scroll).min(max);
    for (i, l) in lines.iter().skip(*scroll as usize).take(h).enumerate() {
        buf.set_line(inner.x, inner.y + i as u16, l, inner.width);
    }
    if inner.height > 0 {
        buf.set_line(inner.x, inner.bottom() - 1, &hint_line(&[("↑↓", "scroll"), ("esc", "close")]), inner.width);
    }
}

/// A panel of plain lines (`/mcp`), made safe to display; a line starting with `#` is a heading.
pub fn render_text(area: Rect, buf: &mut Buffer, title: &str, lines: &[String], scroll: &mut u16) {
    render_lines(area, buf, title, lines, scroll, &[("↑↓", "scroll"), ("esc", "close")]);
}

/// [`render_text`] with `y` and `n` to answer.
pub fn render_confirm(area: Rect, buf: &mut Buffer, title: &str, lines: &[String], yes: &str, scroll: &mut u16) {
    render_lines(area, buf, title, lines, scroll, &[("y", yes), ("n", "cancel"), ("↑↓", "scroll")]);
}

fn render_lines(area: Rect, buf: &mut Buffer, title: &str, lines: &[String], scroll: &mut u16, keys: &[(&str, &str)]) {
    let rect = centered(area, area.width.saturating_sub(4).min(100), area.height.saturating_sub(4).min(40));
    let inner = panel(buf, rect, title_line(&display_safe(title)), Style::new().fg(theme::BORDER_FOCUS));
    let shown: Vec<Line> = lines
        .iter()
        .map(|l| match l.strip_prefix("# ") {
            Some(h) => Line::styled(format!(" {}", display_safe(h)), theme::bold(theme::PURPLE)),
            None => Line::styled(format!(" {}", display_safe(l)), theme::text()),
        })
        .collect();
    let h = inner.height.saturating_sub(1) as usize;
    let max = shown.len().saturating_sub(h) as u16;
    *scroll = (*scroll).min(max);
    for (i, l) in shown.iter().skip(*scroll as usize).take(h).enumerate() {
        buf.set_line(inner.x, inner.y + i as u16, l, inner.width);
    }
    if inner.height > 0 {
        buf.set_line(inner.x, inner.bottom() - 1, &hint_line(keys), inner.width);
    }
}

// ---------------------------------------------------------------------------------------------
// Image viewer

pub enum ViewerProto {
    /// Resized/encoded on the runtime's worker thread.
    Threaded(Box<ThreadProtocol>),
    /// Encoded inline (snapshots, halfblocks).
    Inline(Box<StatefulProtocol>),
}

pub enum ImageState {
    Loading,
    Ready { image: Arc<DynamicImage>, proto: Option<ViewerProto> },
    Failed(String),
}

pub struct ImageViewer {
    pub list: Vec<AttachmentMeta>,
    pub index: usize,
    pub state: ImageState,
}

impl ImageViewer {
    pub fn current(&self) -> Option<&AttachmentMeta> {
        self.list.get(self.index)
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let rect = centered(area, area.width.saturating_sub(4), area.height.saturating_sub(2));
        let name = self.current().map(|m| m.name.clone()).unwrap_or_default();
        let title = title_line(&format!("Image {}/{} · {}", self.index + 1, self.list.len().max(1), truncate(&name, 40)));
        let inner = panel(buf, rect, title, Style::new().fg(theme::BORDER_FOCUS));
        if inner.height < 3 || inner.width < 10 {
            return;
        }
        let img_area = Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), inner.height - 1);
        let info = self.current().map(|m| {
            let dims = match m.kind {
                AttachmentKind::Image { width, height } => format!("{width}×{height}"),
                _ => String::new(),
            };
            format!("{dims}  {}  {}", fmt_bytes(m.size), m.mime)
        });
        match &mut self.state {
            ImageState::Loading => {
                let c = centered(img_area, 20, 1);
                buf.set_line(c.x, c.y, &Line::styled("loading image…", theme::dim()), c.width);
            }
            ImageState::Failed(e) => {
                let c = centered(img_area, img_area.width, 1);
                buf.set_line(c.x, c.y, &Line::styled(truncate(e, c.width as usize), Style::new().fg(theme::RED)), c.width);
            }
            ImageState::Ready { image, proto } => {
                // Natural size at a 10×20 px cell, enlarged up to 3× for small images.
                let natural_w = (image.width().div_ceil(10) as u16).saturating_mul(3).max(1);
                let natural_h = (image.height().div_ceil(20) as u16).saturating_mul(3).max(1);
                let bound = centered(img_area, natural_w.min(img_area.width), natural_h.min(img_area.height));
                let fit = fit_rect(bound, image.width(), image.height());
                let resize = Resize::Scale(None);
                match proto {
                    Some(ViewerProto::Threaded(p)) => StatefulImage::default().resize(resize).render(fit, buf, p.as_mut()),
                    Some(ViewerProto::Inline(p)) => StatefulImage::default().resize(resize).render(fit, buf, p.as_mut()),
                    None => {
                        let c = centered(img_area, 30, 1);
                        buf.set_line(c.x, c.y, &Line::styled("image preview unavailable", theme::dim()), c.width);
                    }
                }
            }
        }
        let mut spans = vec![Span::styled(format!(" {}", info.unwrap_or_default()), theme::dim())];
        spans.push(Span::raw("   "));
        spans.extend(hint_line(&[("←→", "prev/next"), ("esc", "close")]).spans);
        buf.set_line(inner.x, inner.bottom() - 1, &Line::from(spans), inner.width);
    }
}

/// Largest rect inside `area` with the image's aspect ratio (cells are ~1:2).
fn fit_rect(area: Rect, w: u32, h: u32) -> Rect {
    if w == 0 || h == 0 || area.is_empty() {
        return area;
    }
    // Cells are about twice as tall as wide, so width in cells = 2 × height in cells for a square.
    let aspect = w as f64 / h as f64 * 2.0;
    let (mut cw, mut ch) = (area.width as f64, area.width as f64 / aspect);
    if ch > area.height as f64 {
        ch = area.height as f64;
        cw = ch * aspect;
    }
    let cw = (cw.round() as u16).clamp(1, area.width);
    let ch = (ch.round() as u16).clamp(1, area.height);
    centered(area, cw, ch)
}

/// A halfblocks picker for headless rendering (snapshots, no terminal query).
pub fn headless_picker() -> Picker {
    Picker::halfblocks()
}

// ---------------------------------------------------------------------------------------------
// Permission prompt

pub struct PermissionView<'a> {
    pub request: &'a PermissionRequest,
    pub index: usize,
    pub total: usize,
    pub note: Option<&'a Editor>,
}

fn detail_lines(req: &PermissionRequest, max: usize, width: usize) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let shell = matches!(req.tool.as_str(), "shell" | "bash" | "job_kill");
    let lines: Vec<&str> = req.detail.lines().collect();
    let total = lines.len();
    for (i, raw) in lines.iter().enumerate() {
        if out.len() >= max {
            break;
        }
        if out.len() + 1 == max && total > max {
            out.push(Line::styled(format!("  … {} more lines", total - i), theme::faint()));
            break;
        }
        // The request text decides what the person approves: control and bidi characters are
        // shown as escapes (the daemon already does so; this holds for a daemon that does not).
        let raw = display_safe(raw).replace('\t', "    ");
        let text = truncate(&raw, width.saturating_sub(4));
        let line = if shell {
            let prefix = if i == 0 { "$ " } else { "  " };
            Line::from(vec![Span::styled(format!("  {prefix}"), theme::faint()), Span::styled(text, Style::new().fg(theme::YELLOW))])
        } else if text.starts_with("+++") || text.starts_with("---") {
            Line::styled(format!("  {text}"), theme::dim())
        } else if text.starts_with('+') {
            Line::styled(format!("  {text}"), Style::new().fg(theme::GREEN))
        } else if text.starts_with('-') {
            Line::styled(format!("  {text}"), Style::new().fg(theme::RED))
        } else if text.starts_with("@@") {
            Line::styled(format!("  {text}"), Style::new().fg(theme::CYAN))
        } else {
            Line::styled(format!("  {text}"), theme::text())
        };
        out.push(line);
    }
    out
}

/// Height the permission prompt wants at `width`.
pub fn permission_height(view: &PermissionView, max_height: u16) -> u16 {
    let detail = view.request.detail.lines().count().min(14) as u16;
    let note = if view.note.is_some() { 2 } else { 0 };
    let wide = u16::from(!view.request.always_options.is_empty());
    (4 + detail + if detail > 0 { 1 } else { 0 } + note + wide).min(max_height)
}

pub fn render_permission(view: &PermissionView, rect: Rect, buf: &mut Buffer) -> Option<Position> {
    let req = view.request;
    let counter = if view.total > 1 { format!(" {} of {} ", view.index + 1, view.total) } else { String::new() };
    let title = Line::from(vec![
        Span::raw(" "),
        Span::styled("Permission required", Style::new().fg(theme::YELLOW).add_modifier(Modifier::BOLD)),
        Span::raw(" "),
        Span::styled(counter, theme::dim()),
    ]);
    let inner = panel(buf, rect, title, Style::new().fg(theme::YELLOW));
    if inner.height < 2 || inner.width < 10 {
        return None;
    }
    let w = inner.width as usize;
    let tool = display_safe(&req.tool);
    let title = display_safe(&req.title);
    let head = Line::from(vec![
        Span::styled(format!(" {tool} "), Style::new().fg(theme::PANEL).bg(theme::YELLOW).add_modifier(Modifier::BOLD)),
        Span::raw(" "),
        Span::styled(truncate(&title, w.saturating_sub(str_width(&tool) + 4)), theme::bold(theme::FG_BRIGHT)),
    ]);
    buf.set_line(inner.x + 1, inner.y, &head, inner.width - 1);
    let note_rows: u16 = if view.note.is_some() { 2 } else { 0 };
    let detail_max = inner.height.saturating_sub(3 + note_rows) as usize;
    let mut y = inner.y + 2;
    if detail_max > 0 && !req.detail.trim().is_empty() {
        for l in detail_lines(req, detail_max, w) {
            buf.set_line(inner.x, y, &l, inner.width);
            y += 1;
        }
    }
    let mut cursor = None;
    if let Some(note) = view.note {
        let ny = inner.bottom().saturating_sub(3).max(inner.y);
        let label = Span::styled(" note to the model: ", Style::new().fg(theme::YELLOW));
        let line = if note.is_empty() {
            Line::from(vec![label, Span::styled("why not? (enter to deny, esc to go back)", theme::faint())])
        } else {
            Line::from(vec![label, Span::styled(note.text().to_owned(), theme::bright())])
        };
        buf.set_line(inner.x, ny, &line, inner.width);
        let before = str_width(&note.text()[..note.cursor()]) as u16;
        cursor = Some(Position::new((inner.x + 20 + before).min(inner.right().saturating_sub(1)), ny));
    }
    let key = |k: &str, bg| Span::styled(format!(" {k} "), Style::new().fg(theme::PANEL).bg(bg).add_modifier(Modifier::BOLD));
    // A broader "always" (an MCP server's every tool) on its own row above the choices.
    if let Some(wide) = req.always_options.first()
        && inner.height >= 3
    {
        let line = Line::from(vec![Span::raw(" "), key("S", theme::ACCENT), Span::styled(format!(" {}", display_safe(&wide.label).to_lowercase()), theme::text())]);
        buf.set_line(inner.x, inner.bottom() - 2, &line, inner.width);
    }
    let actions = action_row(req, w, key);
    buf.set_line(inner.x, inner.bottom() - 1, &actions, inner.width);
    cursor
}

/// The row of choices at the bottom of the prompt, as long as `w` columns allow: long labels when
/// they fit, then without the pattern, then terse. Everything but the "always" label takes 49
/// columns in the long form (31 in the terse one). A request that offers no "always" (a protected
/// file, a network path, a URL that can carry data) has no such key and label at all, which leaves
/// 45 and 27.
fn action_row<'a>(req: &PermissionRequest, w: usize, key: impl Fn(&str, ratatui::style::Color) -> Span<'a>) -> Line<'a> {
    const LONG_FIXED: usize = 49;
    const TERSE_FIXED: usize = 31;
    let mut spans = vec![Span::raw(" "), key("a", theme::GREEN)];
    let Some(choice) = always_choice(req) else {
        let (once, deny, note) = if w >= 45 { (" allow once  ", " deny  ", " deny with note") } else { (" once ", " deny ", " note") };
        spans.extend([
            Span::styled(once, theme::text()),
            key("d", theme::RED),
            Span::styled(deny, theme::text()),
            key("n", theme::ORANGE),
            Span::styled(note, theme::text()),
        ]);
        return Line::from(spans);
    };
    let long_extra = choice.long_extra();
    let mid = format!(" always {}", choice.tag_or("allow "));
    let terse = format!(" always {}", choice.tag_or(""));
    let (once, always, deny, note) = if w >= LONG_FIXED + long_extra + 6 {
        let room = w - LONG_FIXED - long_extra;
        (" allow once  ", format!(" always: {} {}", choice.fit(room), choice.tag()), " deny  ", " deny with note")
    } else if w >= LONG_FIXED + mid.chars().count() {
        (" allow once  ", mid, " deny  ", " deny with note")
    } else if w >= TERSE_FIXED + terse.chars().count() {
        (" once ", terse, " deny ", " note")
    } else {
        (" once ", " always ".to_owned(), " deny ", " note")
    };
    spans.extend([
        Span::styled(once, theme::text()),
        key("A", theme::ACCENT),
        Span::styled(always, theme::text()),
        Span::raw(" "),
        key("d", theme::RED),
        Span::styled(deny, theme::text()),
        key("n", theme::ORANGE),
        Span::styled(note, theme::text()),
    ]);
    Line::from(spans)
}

/// What "always allow" would remember for a request, as the prompt shows it.
struct AlwaysChoice {
    /// The text the daemon would remember, made safe to display.
    pattern: String,
    /// Shell rules only: whether the rule is a read-only prefix or the exact command.
    kind: Option<&'static str>,
}

impl AlwaysChoice {
    /// `(prefix) ` / `(exact) ` after the pattern, or nothing for other tools.
    fn tag(&self) -> String {
        self.tag_or("")
    }

    /// The tag when there is one, else `fallback`: the label used when the pattern itself does not
    /// fit.
    fn tag_or(&self, fallback: &str) -> String {
        match self.kind {
            Some(k) => format!("({k}) "),
            None => fallback.to_owned(),
        }
    }

    /// Columns the long label takes besides the pattern: ` always: ` and the space after the
    /// pattern (10) plus the tag.
    fn long_extra(&self) -> usize {
        10 + self.tag().chars().count()
    }

    /// The pattern cut to `room` columns: a command keeps its beginning, a path its end.
    fn fit(&self, room: usize) -> String {
        if self.kind.is_some() { truncate(&self.pattern, room) } else { truncate_start(&self.pattern, room) }
    }
}

/// `None` when the request offers no "always allow": the daemon sends no pattern (a call that must
/// be looked at every time) or an empty one. Then the choice is not shown and its key does nothing
/// (see [`offers_always`]).
fn always_choice(req: &PermissionRequest) -> Option<AlwaysChoice> {
    let pattern = req.pattern.as_deref().filter(|p| !p.trim().is_empty())?;
    // An MCP tool's rule is the tool with any arguments: say so instead of showing `*`.
    if pattern == "*" && req.tool.starts_with("mcp__") {
        return Some(AlwaysChoice { pattern: "this tool".into(), kind: None });
    }
    let kind = (req.tool == "shell").then(|| codado_core::shellrule::rule_kind(pattern));
    Some(AlwaysChoice { pattern: display_safe(pattern).into_owned(), kind })
}

/// Whether "always allow" is offered for `req`.
pub fn offers_always(req: &PermissionRequest) -> bool {
    always_choice(req).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::{MessageId, Pricing, RequestId};

    fn model(p: &str, id: &str) -> ModelInfo {
        ModelInfo {
            provider: p.into(),
            id: id.into(),
            display_name: id.to_uppercase(),
            context_window: 128_000,
            max_output_tokens: 8_000,
            supports_images: id.contains("vl"),
            supports_reasoning: true,
            supports_tools: true,
            effort_levels: vec![],
            pricing: Some(Pricing { input_per_mtok: 0.3, cache_hit_per_mtok: 0.006, output_per_mtok: 1.2 }),
            source: "builtin".into(),
            context_source: None,
        }
    }

    #[test]
    fn picker_groups_by_provider_and_filters() {
        let models = vec![model("glm", "glm-5.3"), model("deepseek", "deepseek-flash"), model("deepseek", "deepseek-v4-pro"), model("glm", "glm-4.5v")];
        let mut p = ModelPicker::new(Some(ModelRef::new("deepseek", "deepseek-v4-pro")), &models);
        let providers: Vec<&str> = p.filtered.iter().map(|&i| models[i].provider.as_str()).collect();
        assert_eq!(providers, vec!["deepseek", "deepseek", "glm", "glm"]);
        assert_eq!(p.selected_model(&models).unwrap().id, "deepseek-v4-pro");
        p.query.insert_str("glm");
        p.refilter(&models);
        assert!(p.filtered.iter().all(|&i| models[i].provider == "glm"));
        p.move_by(1);
        p.move_by(1);
        assert_eq!(p.selected, 0, "wraps around");
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        p.render(area, &mut buf, &models);
    }

    #[test]
    fn truncate_keeps_the_end() {
        assert_eq!(truncate_start("crates/codado-provider/src/profile.rs", 16), "…/src/profile.rs");
        assert_eq!(truncate_start("short", 16), "short");
        assert_eq!(truncate_start("abc", 0), "");
        assert!(str_width(&truncate_start("世界世界世界", 5)) <= 5);
    }

    #[test]
    fn short_paths() {
        assert_eq!(short_path("C:\\a", 10), "C:\\a");
        assert_eq!(short_path(r"C:\Users\me\code\proj", 13), r"…\code\proj");
        assert_eq!(short_path(r"C:\Users\me\code\proj", 14), r"…\me\code\proj");
        assert_eq!(short_path("/home/me/code/proj", 12), "…/code/proj");
    }

    #[test]
    fn fit_rect_keeps_aspect() {
        let r = fit_rect(Rect::new(0, 0, 100, 40), 1000, 1000);
        assert_eq!(r.width, 80);
        assert_eq!(r.height, 40);
        let r = fit_rect(Rect::new(0, 0, 10, 10), 0, 5);
        assert_eq!(r, Rect::new(0, 0, 10, 10));
    }

    #[test]
    fn permission_prompt_renders_diff_and_note() {
        let req = PermissionRequest {
            id: RequestId::from("req_1"),
            session_id: SessionId::from("ses_1"),
            message_id: MessageId::from("msg_1"),
            call_id: "c1".into(),
            tool: "edit".into(),
            title: "src/main.rs".into(),
            detail: "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n".into(),
            pattern: Some("src/main.rs".into()),
            created_at: 0,
            always_options: Vec::new(),
        };
        let note = Editor::new();
        let view = PermissionView { request: &req, index: 0, total: 2, note: Some(&note) };
        let h = permission_height(&view, 30);
        let area = Rect::new(0, 0, 90, h);
        let mut buf = Buffer::empty(area);
        assert!(render_permission(&view, area, &mut buf).is_some());
        let text: String = (0..h).map(|y| (0..90).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>() + "\n").collect();
        assert!(text.contains("+new"), "{text}");
        assert!(text.contains("1 of 2"));
        assert!(text.contains("always: src/main.rs"), "{text}");
        assert!(text.contains("note to the model"));
    }

    fn request(tool: &str, title: &str, detail: &str, pattern: Option<&str>) -> PermissionRequest {
        PermissionRequest {
            id: RequestId::from("req_1"),
            session_id: SessionId::from("ses_1"),
            message_id: MessageId::from("msg_1"),
            call_id: "c1".into(),
            tool: tool.into(),
            title: title.into(),
            detail: detail.into(),
            pattern: pattern.map(str::to_owned),
            created_at: 0,
            always_options: Vec::new(),
        }
    }

    fn prompt_text(req: &PermissionRequest, width: u16) -> String {
        let view = PermissionView { request: req, index: 0, total: 1, note: None };
        let h = permission_height(&view, 30);
        let area = Rect::new(0, 0, width, h);
        let mut buf = Buffer::empty(area);
        render_permission(&view, area, &mut buf);
        (0..h).map(|y| (0..width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>() + "\n").collect()
    }

    #[test]
    fn the_prompt_says_whether_a_shell_rule_is_a_prefix_or_the_exact_command() {
        let prefix = request("shell", "git status --short", "git status --short", Some("git status"));
        let text = prompt_text(&prefix, 100);
        assert!(text.contains("always: git status (prefix)"), "{text}");
        let exact = request("shell", "python build.py", "python build.py", Some("python build.py"));
        let text = prompt_text(&exact, 100);
        assert!(text.contains("always: python build.py (exact)"), "{text}");
        // Other tools keep showing the path that would be remembered, without a tag.
        let edit = request("edit", "src/a.rs", "", Some("src/a.rs"));
        let text = prompt_text(&edit, 100);
        assert!(text.contains("always: src/a.rs"), "{text}");
        assert!(!text.contains("(prefix)") && !text.contains("(exact)"), "{text}");
        // A command that does not fit is cut at its end, so what is left is still its beginning;
        // the kind stays visible at every width.
        let long = request("shell", "x", "x", Some("python a-very-long-script-name-that-does-not-fit-on-the-row.py --flag"));
        let text = prompt_text(&long, 90);
        assert!(text.contains("always: python a-very") && text.contains("…") && text.contains("(exact)"), "{text}");
        for width in [30u16, 40, 50, 60, 70, 80] {
            let text = prompt_text(&prefix, width);
            let row = text.lines().rev().nth(1).unwrap_or_default();
            assert!(row.contains("always"), "{width}: {text}");
            if width >= 50 {
                assert!(row.contains("(prefix)"), "{width}: {text}");
            }
        }
    }

    #[test]
    fn a_request_without_a_pattern_offers_allow_once_and_deny_only() {
        for pattern in [None, Some(""), Some("   ")] {
            let req = request("write", ".git/config", "diff", pattern);
            assert!(!offers_always(&req), "{pattern:?}");
            for width in [30u16, 44, 45, 60, 90] {
                let text = prompt_text(&req, width);
                assert!(!text.contains("always") && !text.contains(" A "), "{pattern:?} at {width}: {text}");
                let row = text.lines().rev().nth(1).unwrap_or_default();
                assert!(row.contains("once") && row.contains("deny"), "{width}: {text}");
            }
        }
        assert!(offers_always(&request("write", "x", "", Some("x"))));
    }

    #[test]
    fn the_prompt_shows_hostile_characters_as_escapes() {
        let req = request(
            "shell",
            "echo ok\u{1b}[2K\u{202e}",
            "cd \u{202e}/tmp\u{2066}\nsecond\u{7} line\u{200b}",
            Some("echo\u{202e}"),
        );
        let text = prompt_text(&req, 110);
        assert!(!text.chars().any(|c| c.is_control() && c != '\n'), "{text:?}");
        for hidden in ['\u{202e}', '\u{2066}', '\u{200b}'] {
            assert!(!text.contains(hidden), "U+{:04X} reached the screen: {text:?}", u32::from(hidden));
        }
        assert!(text.contains("\\x1b[2K") && text.contains("\\u{202e}") && text.contains("\\x07"), "{text}");
        // Escaped by the daemon already: escaping again changes nothing.
        let once = request("shell", "a\\u{202e}b", "", None);
        assert!(prompt_text(&once, 60).contains("a\\u{202e}b"));
    }

}
