//! Drawing: sidebar, header, transcript, pending area, composer, status bar, popups, overlays.

use super::*;
use crate::editor::str_width;
use crate::overlays::{self, PermissionView};
use crate::sidebar::{RowState, SidebarView, truncate};
use crate::status::{self, StatusInfo, WatchInfo};
use crate::theme;
use codado_core::TodoStatus;
use ratatui::buffer::Buffer;
use ratatui::layout::Position;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Widget};

const MAX_EDITOR_ROWS: usize = 10;
const MAX_POPUP_ROWS: usize = 8;

fn fill(buf: &mut Buffer, r: Rect, style: Style) {
    buf.set_style(r, style);
}

fn line_width(l: &Line) -> usize {
    l.spans.iter().map(|s| str_width(&s.content)).sum()
}

impl App {
    fn now_ms(&self) -> i64 {
        self.wall_clock.unwrap_or_else(codado_core::now_ms)
    }

    fn row_state(&self, s: &Session) -> RowState {
        let st = self.states.get(&s.id);
        RowState {
            unread: st.is_some_and(|x| x.unread),
            pending: st.map_or(0, |x| x.pending.len()),
            focused: self.current.as_ref() == Some(&s.id),
        }
    }

    pub(super) fn render(&mut self, frame: &mut Frame) {
        let area = frame.area();
        self.layout = LastLayout { area, ..LastLayout::default() };
        let mut cursor: Option<Position>;
        {
            let buf = frame.buffer_mut();
            if area.width < 24 || area.height < 8 {
                let msg = Line::styled("terminal too small", theme::dim());
                buf.set_line(area.x, area.y, &msg, area.width);
                return;
            }
            let show_sidebar = self.sidebar_on && area.width >= sidebar::MIN_TERMINAL_WIDTH;
            let main = if show_sidebar {
                let side = Rect::new(area.x, area.y, sidebar::WIDTH, area.height);
                self.draw_sidebar(side, buf);
                for y in area.y..area.bottom() {
                    buf[(area.x + sidebar::WIDTH, y)].set_symbol("│").set_style(theme::border());
                }
                Rect::new(area.x + sidebar::WIDTH + 1, area.y, area.width - sidebar::WIDTH - 1, area.height)
            } else {
                area
            };
            cursor = self.draw_main(main, buf);
        }
        let buf = frame.buffer_mut();
        if let Some(ov) = self.overlay.as_mut() {
            // Dim everything behind the modal.
            for cell in buf.content.iter_mut() {
                cell.set_fg(theme::FAINT);
                cell.modifier.remove(Modifier::BOLD);
            }
            let now_ms = self.wall_clock.unwrap_or_else(codado_core::now_ms);
            let spinner = self.spinner;
            let states = &self.states;
            let current = self.current.clone();
            let rows = |s: &Session| {
                let st = states.get(&s.id);
                RowState {
                    unread: st.is_some_and(|x| x.unread),
                    pending: st.map_or(0, |x| x.pending.len()),
                    focused: current.as_ref() == Some(&s.id),
                }
            };
            cursor = match ov {
                Overlay::Models(p) => Some(p.render(area, buf, &self.models)),
                Overlay::Sessions(sw) => Some(sw.render(area, buf, &self.sessions, &rows, now_ms, spinner)),
                Overlay::ConfirmDelete { title, .. } => {
                    overlays::render_confirm_delete(area, buf, title);
                    None
                }
                Overlay::Help { scroll } => {
                    overlays::render_help(area, buf, scroll);
                    None
                }
                Overlay::Text { title, lines, scroll } => {
                    overlays::render_text(area, buf, title, lines, scroll);
                    None
                }
                Overlay::Confirm { title, lines, yes, scroll, .. } => {
                    overlays::render_confirm(area, buf, title, lines, yes, scroll);
                    None
                }
                Overlay::Image(v) => {
                    v.render(area, buf);
                    None
                }
            };
        }
        if self.color_depth == codado_view::ColorDepth::Ansi256 {
            for cell in buf.content.iter_mut() {
                cell.fg = codado_view::theme::to_256(cell.fg);
                cell.bg = codado_view::theme::to_256(cell.bg);
            }
        }
        if let Some(pos) = cursor
            && area.contains(pos)
        {
            if self.fake_cursor {
                let cell = &mut buf[(pos.x, pos.y)];
                let style = cell.style().add_modifier(Modifier::REVERSED);
                cell.set_style(style);
            }
            frame.set_cursor_position(pos);
        }
    }

    fn draw_sidebar(&mut self, area: Rect, buf: &mut Buffer) {
        fill(buf, area, Style::new());
        let others = self.others_pending();
        let now_ms = self.now_ms();
        let states = &self.states;
        let current = self.current.clone();
        let rows = move |s: &Session| {
            let st = states.get(&s.id);
            RowState {
                unread: st.is_some_and(|x| x.unread),
                pending: st.map_or(0, |x| x.pending.len()),
                focused: current.as_ref() == Some(&s.id),
            }
        };
        let view = SidebarView {
            sessions: &self.sessions,
            rows: &rows,
            now_ms,
            spinner: self.spinner,
            scroll: self.sidebar_scroll,
            others_pending: others,
        };
        let (hits, scroll) = sidebar::render(&view, area, buf);
        self.sidebar_scroll = scroll;
        self.layout.sidebar = Some(area);
        self.layout.sidebar_rows = hits;
    }

    fn draw_main(&mut self, main: Rect, buf: &mut Buffer) -> Option<Position> {
        let header = Rect::new(main.x, main.y, main.width, 1);
        let status_r = Rect::new(main.x, main.bottom() - 1, main.width, 1);
        self.draw_header(header, buf);
        self.draw_status(status_r, buf);

        // Composer geometry.
        let box_w = main.width;
        let text_w = box_w.saturating_sub(5).max(1) as usize;
        self.composer.editor.set_width(text_w);
        let layout = self.composer.editor.layout(text_w);
        let body_h = main.height.saturating_sub(2) as usize;
        let max_rows = MAX_EDITOR_ROWS.min((body_h.saturating_sub(6) / 2).max(1));
        let editor_rows = layout.visual_rows().clamp(1, max_rows);
        let chips_rows = usize::from(!self.composer.attachments.is_empty());
        let composer_h = (editor_rows + chips_rows + 2) as u16;

        let pending_lines = self.pending_lines(main.width as usize);
        let room = main.height.saturating_sub(2 + composer_h);
        let pending_h = (pending_lines.len() as u16).min(room / 3);
        let transcript_h = room.saturating_sub(pending_h);

        let transcript_r = Rect::new(main.x, main.y + 1, main.width, transcript_h);
        let pending_r = Rect::new(main.x, transcript_r.bottom(), main.width, pending_h);
        let composer_r = Rect::new(main.x, pending_r.bottom(), box_w, composer_h);

        // Breathing room under the header and above the composer when there is space.
        let mut body = transcript_r;
        if body.height > 8 {
            body.y += 1;
            body.height -= 1;
        }
        if body.height > 8 {
            body.height -= 1;
        }
        self.draw_transcript(body, buf);
        let skip = pending_lines.len().saturating_sub(pending_h as usize);
        for (i, l) in pending_lines.iter().skip(skip).enumerate() {
            buf.set_line(pending_r.x, pending_r.y + i as u16, l, pending_r.width);
        }
        let mut cursor = self.draw_composer(composer_r, buf, &layout, editor_rows, chips_rows > 0);

        if let Some((req, total)) = self.pending_for_current() {
            let req = req.clone();
            let note = self.perm_note.as_ref().filter(|(id, _)| *id == req.id).map(|(_, e)| e);
            let view = PermissionView { request: &req, index: 0, total, note };
            let max_h = transcript_r.height.saturating_add(pending_h);
            let h = overlays::permission_height(&view, max_h).max(5).min(max_h);
            if h >= 4 && main.width > 12 {
                let rect = Rect::new(main.x + 1, pending_r.bottom().saturating_sub(h), main.width - 2, h);
                cursor = overlays::render_permission(&view, rect, buf);
            }
        } else if self.completion_visible() {
            self.draw_completion(composer_r, buf);
        }
        if self.overlay.is_some() {
            return None;
        }
        cursor
    }

    fn draw_header(&mut self, r: Rect, buf: &mut Buffer) {
        fill(buf, r, Style::new().bg(theme::PANEL));
        let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
        let right = match self.current_session() {
            Some(s) => {
                let row = self.row_state(s);
                let (g, gs) = sidebar::glyph(s, row, self.spinner);
                if g != " " {
                    spans.push(Span::styled(g, gs));
                    spans.push(Span::raw(" "));
                }
                let title = sidebar::display_title(s);
                spans.push(Span::styled(truncate(&title, (r.width as usize).saturating_sub(40).max(12)), theme::bold(theme::FG_BRIGHT)));
                spans.push(Span::styled("  ·  ", theme::faint()));
                spans.push(Span::styled(s.model.model.clone(), Style::new().fg(theme::ACCENT)));
                spans.push(Span::styled("  ·  ", theme::faint()));
                spans.push(Span::styled(s.effort.to_string(), theme::dim()));
                let (label, color) = match s.status {
                    SessionStatus::Running => ("running", theme::ACCENT),
                    SessionStatus::AwaitingPermission => ("awaiting permission", theme::YELLOW),
                    SessionStatus::Error => ("error", theme::RED),
                    SessionStatus::Interrupted => ("interrupted", theme::ORANGE),
                    _ => ("idle", theme::DIM),
                };
                spans.push(Span::styled("  ·  ", theme::faint()));
                spans.push(Span::styled(label, Style::new().fg(color)));
                overlays::short_path(&s.cwd, 28)
            }
            None => {
                spans.push(Span::styled("codado", theme::bold(theme::ACCENT)));
                spans.push(Span::styled("  ·  ", theme::faint()));
                let label = match self.conn {
                    ConnState::Connecting => "connecting to the daemon…",
                    ConnState::Reconnecting => "reconnecting…",
                    ConnState::Disconnected => "disconnected",
                    ConnState::Connected => {
                        if self.awaiting_created || self.open.iter().any(|id| self.states.get(id).is_some_and(|s| s.loading)) {
                            "opening session…"
                        } else {
                            "no session"
                        }
                    }
                };
                spans.push(Span::styled(label, theme::dim()));
                overlays::short_path(&self.config.cwd, 28)
            }
        };
        let left = Line::from(spans);
        let lw = line_width(&left);
        let rw = str_width(&right);
        buf.set_line(r.x, r.y, &left, r.width);
        if lw + rw + 6 <= r.width as usize {
            let x = r.right() - rw as u16 - 1;
            buf.set_line(x, r.y, &Line::styled(right, theme::faint()), rw as u16);
        }
    }

    fn draw_status(&mut self, r: Rect, buf: &mut Buffer) {
        let now = self.now;
        let mut info = StatusInfo { conn: Some(self.conn), ..StatusInfo::default() };
        if let Some(s) = self.current_session() {
            info.model = Some(s.model.clone());
            info.effort = Some(s.effort);
            info.mode = Some(s.permission_mode);
            info.context_used = Some(s.usage.last_context_tokens);
            info.context_window = self.models.iter().find(|m| m.model_ref() == s.model).map(|m| m.context_window);
            if s.usage.cache_read_tokens + s.usage.cache_miss_tokens > 0 {
                info.cache_hit = Some(s.usage.cache_hit_ratio());
            }
            info.cost = Some(s.usage.cost_usd);
            info.watch = codado_core::protocol::WatchStatus::from_meta(&s.meta).map(|w| WatchInfo {
                state: w.state,
                nudges_used: w.nudges_used,
                max_nudges: w.settings.max_nudges,
            });
            if let Some(st) = self.states.get(&s.id) {
                if s.status == SessionStatus::Running {
                    info.tok_per_sec = st.rate.rate(now);
                }
                info.shells = st.tools.running.len();
            }
        }
        if self.ctrl_c_at.is_some() {
            info.hint = Some("press Ctrl+C again to quit".into());
        } else if self.burst.is_active() {
            info.hint = Some(format!("pasting… {} chars", self.burst.buffered_chars()));
        }
        let line = status::status_line(&info, r.width as usize);
        buf.set_line(r.x, r.y, &line, r.width);
    }

    fn draw_transcript(&mut self, r: Rect, buf: &mut Buffer) {
        let inner = Rect::new(r.x + 1, r.y, r.width.saturating_sub(2), r.height);
        self.layout.transcript = inner;
        if inner.is_empty() {
            return;
        }
        let current = self.current.clone();
        let loading = current.as_ref().and_then(|id| self.states.get(id)).is_some_and(|s| s.loading);
        let st = current.as_ref().and_then(|id| self.states.get_mut(id));
        let mut drew = false;
        let mut pill: Option<(String, Style)> = None;
        if let Some(st) = st
            && let Some(t) = st.transcript.as_mut()
            && !t.view().messages.is_empty()
        {
            // Following the output needs no total: after a resize that would force a full
            // layout, while `render` alone only lays out what it draws.
            if st.scroll > 0 {
                let total = t.total_lines(inner.width);
                st.max_scroll = total.saturating_sub(inner.height as usize);
                st.scroll = st.scroll.min(st.max_scroll);
            }
            if st.scroll == 0 {
                st.new_below = false;
            }
            t.render(inner, buf, st.scroll);
            drew = true;
            if st.scroll > 0 {
                pill = Some(if st.new_below {
                    (" ↓ new ".into(), Style::new().fg(theme::PANEL).bg(theme::ACCENT).add_modifier(Modifier::BOLD))
                } else {
                    (format!(" ↓ {} more ", st.scroll), Style::new().fg(theme::FG).bg(theme::PANEL_HI))
                });
            }
        }
        if !drew {
            if loading {
                let c = overlays::centered(inner, 24, 1);
                let frame = theme::SPINNER[self.spinner % theme::SPINNER.len()];
                buf.set_line(c.x, c.y, &Line::from(vec![Span::styled(frame, Style::new().fg(theme::ACCENT)), Span::styled(" loading session…", theme::dim())]), c.width);
            } else {
                self.draw_welcome(inner, buf);
            }
        }
        if let Some((text, style)) = pill {
            let w = str_width(&text) as u16;
            if inner.width > w + 2 && inner.height > 1 {
                let rect = Rect::new(inner.right() - w - 1, inner.bottom() - 1, w, 1);
                buf.set_line(rect.x, rect.y, &Line::styled(text, style), w);
                self.layout.new_pill = Some(rect);
            }
        }
    }

    fn draw_welcome(&self, r: Rect, buf: &mut Buffer) {
        let keys: [(&str, &str, &str, &str); 4] = [
            ("enter", "send", "/", "commands"),
            ("shift+enter", "newline", "@", "attach a file"),
            ("ctrl+p", "switch session", "ctrl+b", "sidebar"),
            ("esc", "stop the agent", "F1", "all keys"),
        ];
        let mut lines: Vec<Line> = vec![
            Line::from(vec![Span::styled("codado", theme::bold(theme::ACCENT))]),
            Line::styled(format!("coding agent · v{}", codado_core::VERSION), theme::dim()),
            Line::raw(""),
        ];
        for (k1, v1, k2, v2) in keys {
            lines.push(Line::from(vec![
                Span::styled(format!("{k1:>12}"), theme::key_hint()),
                Span::styled(format!("  {v1:<16}"), theme::dim()),
                Span::styled(format!("{k2:>7}"), theme::key_hint()),
                Span::styled(format!("  {v2}"), theme::dim()),
            ]));
        }
        let w = lines.iter().map(line_width).max().unwrap_or(0) as u16;
        let h = lines.len() as u16;
        let top = r.y + r.height.saturating_sub(h) / 2;
        let left = r.x + r.width.saturating_sub(w) / 2;
        for (i, l) in lines.iter().enumerate() {
            let y = top + i as u16;
            if y >= r.bottom() {
                break;
            }
            let lw = line_width(l) as u16;
            let x = if i < 2 { r.x + r.width.saturating_sub(lw) / 2 } else { left };
            buf.set_line(x, y, l, r.right().saturating_sub(x));
        }
    }

    /// Lines between the transcript and the composer: other sessions' requests, the todo
    /// list, queued messages, and notices last (closest to the input).
    fn pending_lines(&self, width: usize) -> Vec<Line<'static>> {
        let mut out = self.status_lines(width);
        let w = width.saturating_sub(4);
        for n in &self.notices {
            let (g, color) = match n.level {
                NoticeLevel::Error => ("✗", theme::RED),
                NoticeLevel::Warn => ("!", theme::YELLOW),
                NoticeLevel::Info => ("·", theme::DIM),
            };
            let text = n.text.lines().next().unwrap_or_default();
            out.push(Line::from(vec![
                Span::styled(format!("  {g} "), Style::new().fg(color).add_modifier(Modifier::BOLD)),
                Span::styled(truncate(text, w), Style::new().fg(if n.level == NoticeLevel::Info { theme::DIM } else { color })),
            ]));
        }
        out
    }

    fn status_lines(&self, width: usize) -> Vec<Line<'static>> {
        let mut out: Vec<Line<'static>> = Vec::new();
        let w = width.saturating_sub(4);
        let sidebar_visible = self.sidebar_on && self.layout.area.width >= sidebar::MIN_TERMINAL_WIDTH;
        let others = self.others_pending();
        if others > 0 && !sidebar_visible {
            let text = if others == 1 { "1 permission request in another session".to_owned() } else { format!("{others} permission requests in other sessions") };
            out.push(Line::from(vec![
                Span::styled("  ! ", Style::new().fg(theme::YELLOW).add_modifier(Modifier::BOLD)),
                Span::styled(text, Style::new().fg(theme::YELLOW)),
                Span::styled("  ctrl+p", theme::key_hint()),
            ]));
        }
        let Some(s) = self.current_session() else { return out };
        let todos: &[codado_core::TodoItem] = if s.todos.is_empty() {
            self.states.get(&s.id).and_then(|st| st.tools.todos.as_deref()).unwrap_or_default()
        } else {
            &s.todos
        };
        if !todos.is_empty() {
            let done = todos.iter().filter(|t| t.status == TodoStatus::Completed).count();
            out.push(Line::from(vec![
                Span::styled("  Todo ", theme::bold(theme::FG_BRIGHT)),
                Span::styled(format!("{done}/{}", todos.len()), theme::dim()),
            ]));
            let max = 6usize;
            let first_open = todos.iter().position(|t| t.status != TodoStatus::Completed).unwrap_or(0);
            let start = first_open.saturating_sub(1).min(todos.len().saturating_sub(max));
            for t in todos.iter().skip(start).take(max) {
                let (g, gs, ts) = match t.status {
                    TodoStatus::Completed => ("✓", Style::new().fg(theme::GREEN), theme::faint().add_modifier(Modifier::CROSSED_OUT)),
                    TodoStatus::InProgress => ("▸", Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD), theme::bright().add_modifier(Modifier::BOLD)),
                    _ => ("○", theme::dim(), theme::text()),
                };
                out.push(Line::from(vec![
                    Span::styled(format!("    {g} "), gs),
                    Span::styled(truncate(t.content.lines().next().unwrap_or_default(), w.saturating_sub(4)), ts),
                ]));
            }
            let hidden = todos.len().saturating_sub(start + max);
            if hidden > 0 {
                out.push(Line::styled(format!("      … {hidden} more"), theme::faint()));
            }
        }
        let mut queued: Vec<(String, Delivery, Option<&str>)> =
            s.queued.iter().map(|q| (q.text.clone(), q.delivery, q.quick_reply.as_deref())).collect();
        for q in self.queued_local.iter().filter(|q| q.session == s.id) {
            if !queued.iter().any(|(t, ..)| *t == q.text) {
                queued.push((q.text.clone(), q.delivery, None));
            }
        }
        let shown = queued.len().min(3);
        for (text, delivery, reply) in queued.iter().take(shown) {
            let (label, bg) = match delivery {
                Delivery::Steer => ("  steer  ", theme::PURPLE),
                Delivery::Interrupt => (" interrupt ", theme::RED),
                Delivery::Queue => (" queued  ", theme::PANEL_HI),
            };
            let fg = if *delivery == Delivery::Queue { theme::FG } else { theme::PANEL };
            let first = text.lines().next().unwrap_or_default();
            out.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(label, Style::new().fg(fg).bg(bg)),
                Span::raw(" "),
                Span::styled(truncate(first, w.saturating_sub(12)), theme::dim()),
            ]));
            // The quick reply to it (docs/QUICK_REPLY.md); the transcript shows all of it later.
            for (i, line) in reply.iter().flat_map(|r| word_wrap(r, w.saturating_sub(6), 4)).enumerate() {
                out.push(Line::from(vec![Span::styled(if i == 0 { "  ↳ " } else { "    " }, theme::faint()), Span::styled(line, theme::text())]));
            }
        }
        if queued.len() > shown {
            out.push(Line::styled(format!("  … {} more queued", queued.len() - shown), theme::faint()));
        }
        out
    }

    fn draw_composer(&mut self, r: Rect, buf: &mut Buffer, layout: &crate::editor::Layout, rows: usize, chips: bool) -> Option<Position> {
        let session = self.current_session();
        let busy = self.current.as_ref().is_some_and(|id| self.is_busy(id));
        let mode = session.map(|s| s.permission_mode);
        let focused = self.overlay.is_none() && self.pending_for_current().is_none();
        let border = if focused { Style::new().fg(theme::BORDER_FOCUS) } else { theme::border() };
        let mut title = vec![Span::styled("─", border)];
        if let Some(mode) = mode {
            title.push(Span::styled(format!(" {} ", theme::mode_label(mode)), theme::mode_pill(mode)));
            title.push(Span::styled(" shift+tab ", theme::faint()));
        }
        let hints = if busy {
            vec![
                Span::styled(" enter ", theme::key_hint()),
                Span::styled("queue ", theme::dim()),
                Span::styled(" alt+s ", theme::key_hint()),
                Span::styled("steer ", theme::dim()),
                Span::styled(" esc ", theme::key_hint()),
                Span::styled("stop ", theme::dim()),
            ]
        } else {
            vec![
                Span::styled(" enter ", theme::key_hint()),
                Span::styled("send ", theme::dim()),
                Span::styled(" shift+enter ", theme::key_hint()),
                Span::styled("newline ", theme::dim()),
            ]
        };
        let hints_w: usize = hints.iter().map(|s| str_width(&s.content)).sum();
        let mut block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(border)
            .title(Line::from(title));
        if hints_w + 4 < r.width as usize {
            block = block.title_bottom(Line::from(hints).right_aligned());
        }
        let inner = block.inner(r);
        Clear.render(r, buf);
        block.render(r, buf);
        if inner.is_empty() {
            return None;
        }
        let mut y = inner.y;
        if chips {
            self.draw_chips(Rect::new(inner.x + 1, y, inner.width.saturating_sub(2), 1), buf);
            y += 1;
        }
        let text_x = inner.x + 2;
        let text_w = inner.width.saturating_sub(3);
        let (crow, ccol) = layout.cursor;
        let first_row = if crow >= rows { crow + 1 - rows } else { 0 };
        let ed = &self.composer.editor;
        let labels = ed.label_ranges();
        if ed.is_empty() {
            buf.set_line(inner.x, y, &Line::styled("› ", Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD)), 2);
            let placeholder = if busy {
                "queue a follow-up · alt+s to steer the running turn"
            } else if self.current.is_none() {
                "waiting for a session…"
            } else {
                "ask anything · / commands · @ attach files"
            };
            buf.set_line(text_x, y, &Line::styled(truncate(placeholder, text_w as usize), theme::faint()), text_w);
        } else {
            for i in 0..rows {
                let ri = first_row + i;
                let ry = y + i as u16;
                if ri == 0 {
                    buf.set_line(inner.x, ry, &Line::styled("› ", Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD)), 2);
                }
                let Some(row) = layout.rows.get(ri) else { continue };
                let line = styled_row(ed.text(), row.start, row.end, &labels);
                buf.set_line(text_x, ry, &line, text_w);
            }
            if first_row > 0 {
                buf.set_line(inner.right().saturating_sub(2), y, &Line::styled("↑", theme::faint()), 1);
            }
        }
        let cy = y + (crow - first_row) as u16;
        Some(Position::new((text_x + ccol as u16).min(inner.right().saturating_sub(1)), cy.min(inner.bottom().saturating_sub(1))))
    }

    fn draw_chips(&self, r: Rect, buf: &mut Buffer) {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut used = 0usize;
        let n = self.composer.attachments.len();
        for (i, a) in self.composer.attachments.iter().enumerate() {
            let (tag, tag_bg, style) = match a.kind {
                AttachmentKind::Image { .. } => (" IMG ", theme::PURPLE, theme::chip_image()),
                AttachmentKind::Text => (" TXT ", theme::ACCENT, theme::chip()),
                _ => (" BIN ", theme::DIM, theme::chip()),
            };
            let label = format!(" {} ", truncate(&attachment_label(a), 40));
            let w = str_width(tag) + str_width(&label) + 1;
            let more = n - i;
            if used + w + 8 > r.width as usize && more > 0 && i > 0 {
                spans.push(Span::styled(format!("+{more} more"), theme::dim()));
                break;
            }
            spans.push(Span::styled(tag, Style::new().fg(theme::PANEL).bg(tag_bg).add_modifier(Modifier::BOLD)));
            spans.push(Span::styled(label, style));
            spans.push(Span::raw(" "));
            used += w;
        }
        buf.set_line(r.x, r.y, &Line::from(spans), r.width);
    }

    fn draw_completion(&mut self, composer: Rect, buf: &mut Buffer) {
        let Some(c) = self.completion.as_ref() else { return };
        let rows = if c.items.is_empty() { 1 } else { c.items.len().min(MAX_POPUP_ROWS) };
        let h = rows as u16 + 2;
        if composer.y < h + 1 {
            return;
        }
        let label_w = c.items.iter().map(|i| str_width(&i.label) + if i.hint.is_empty() { 0 } else { str_width(&i.hint) + 1 }).max().unwrap_or(10);
        let detail_w = c.items.iter().map(|i| str_width(&i.detail)).max().unwrap_or(0);
        let want = (label_w + detail_w + 6).clamp(24, 72) as u16;
        let w = want.min(composer.width.saturating_sub(2));
        let ed = &self.composer.editor;
        let before = &ed.text()[..c.start.min(ed.text().len())];
        let col = str_width(before.rsplit('\n').next().unwrap_or_default()) as u16;
        let x = (composer.x + 1 + col % composer.width.max(1)).min(composer.right().saturating_sub(w + 1));
        let rect = Rect::new(x, composer.y - h, w, h);
        let inner = overlays::panel(buf, rect, Line::raw(""), theme::border());
        if let Some(status) = &c.status {
            buf.set_line(inner.x + 1, inner.y, &Line::styled(status.clone(), theme::dim()), inner.width.saturating_sub(1));
            return;
        }
        let first = c.selected.saturating_sub(rows - 1);
        for (i, item) in c.items.iter().enumerate().skip(first).take(rows) {
            let y = inner.y + (i - first) as u16;
            let selected = i == c.selected;
            let base = if selected { theme::selected() } else { Style::new().bg(theme::PANEL) };
            let label_style = if selected { base.add_modifier(Modifier::BOLD) } else { base.fg(theme::FG) };
            let mut spans = vec![Span::styled(" ", base)];
            let avail = inner.width as usize;
            let label = truncate(&item.label, avail.saturating_sub(2));
            let mut cur = String::new();
            let mut hl = false;
            for (ci, ch) in label.chars().enumerate() {
                let is = item.positions.binary_search(&ci).is_ok();
                if is != hl && !cur.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut cur), if hl { label_style.patch(theme::match_hl()) } else { label_style }));
                }
                hl = is;
                cur.push(ch);
            }
            if !cur.is_empty() {
                spans.push(Span::styled(cur, if hl { label_style.patch(theme::match_hl()) } else { label_style }));
            }
            let mut used = 1 + str_width(&label);
            if !item.hint.is_empty() && used + str_width(&item.hint) + 4 < avail {
                spans.push(Span::styled(format!(" {}", item.hint), base.fg(theme::FAINT)));
                used += 1 + str_width(&item.hint);
            }
            let room = avail.saturating_sub(used + 2);
            if !item.detail.is_empty() && room > 6 {
                let d = truncate(&item.detail, room);
                spans.push(Span::styled(" ".repeat(avail.saturating_sub(used + str_width(&d) + 1)), base));
                spans.push(Span::styled(d, base.fg(theme::DIM)));
            }
            buf.set_style(Rect::new(inner.x, y, inner.width, 1), base);
            buf.set_line(inner.x, y, &Line::from(spans), inner.width);
        }
    }
}

/// One editor row as a styled line; paste chips get the chip style.
fn styled_row(text: &str, start: usize, end: usize, labels: &[(usize, usize)]) -> Line<'static> {
    let mut spans = Vec::new();
    let mut pos = start;
    for &(s, e) in labels {
        if e <= start || s >= end {
            continue;
        }
        let cs = s.max(start);
        let ce = e.min(end);
        if cs > pos {
            spans.push(Span::styled(text[pos..cs].to_owned(), theme::bright()));
        }
        spans.push(Span::styled(text[cs..ce].to_owned(), theme::paste_chip()));
        pos = ce;
    }
    if pos < end {
        spans.push(Span::styled(text[pos..end].to_owned(), theme::bright()));
    }
    Line::from(spans)
}

/// `text` in at most `max` lines of `w` columns, cut with an ellipsis.
fn word_wrap(text: &str, w: usize, max: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let full = lines.len() == max;
        match lines.last_mut() {
            Some(l) if str_width(l) + 1 + str_width(word) <= w => {
                l.push(' ');
                l.push_str(word);
            }
            Some(l) if full => {
                *l = truncate(&format!("{l} …"), w);
                return lines;
            }
            _ => lines.push(truncate(word, w)),
        }
    }
    lines
}
