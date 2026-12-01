//! Sessions sidebar: ordering, status glyphs and rendering.

use crate::editor::str_width;
use crate::status::fmt_age;
use crate::theme;
use codado_core::{Session, SessionId, SessionStatus};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

pub const WIDTH: u16 = 28;
/// Below this terminal width the sidebar hides itself.
pub const MIN_TERMINAL_WIDTH: u16 = 100;

/// The user's last message first, else creation time, then id (ULIDs sort by creation too). Never
/// `updated_at`: every model step bumps it, and rows would jump while agents work.
pub fn order(sessions: &mut [Session]) {
    let time = |s: &Session| s.last_user_at.unwrap_or(s.created_at);
    sessions.sort_by(|a, b| time(b).cmp(&time(a)).then_with(|| b.id.cmp(&a.id)));
}

/// Per-row state the sidebar needs beyond the `Session` itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowState {
    pub unread: bool,
    pub pending: usize,
    pub focused: bool,
}

pub fn glyph(session: &Session, row: RowState, spinner_frame: usize) -> (&'static str, Style) {
    if row.pending > 0 || session.status == SessionStatus::AwaitingPermission {
        return ("!", Style::new().fg(theme::YELLOW).add_modifier(Modifier::BOLD));
    }
    match session.status {
        SessionStatus::Running => (theme::SPINNER[spinner_frame % theme::SPINNER.len()], Style::new().fg(theme::ACCENT)),
        SessionStatus::Error => ("✗", Style::new().fg(theme::RED).add_modifier(Modifier::BOLD)),
        _ if row.unread => ("●", Style::new().fg(theme::CYAN)),
        SessionStatus::Interrupted => ("○", Style::new().fg(theme::ORANGE)),
        _ => (" ", theme::dim()),
    }
}

/// Truncates to `max` display columns, appending `…` when cut.
pub fn truncate(s: &str, max: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    if str_width(s) <= max {
        return s.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 0;
    for g in s.graphemes(true) {
        let gw = crate::editor::grapheme_width(g);
        if w + gw > max.saturating_sub(1) {
            break;
        }
        out.push_str(g);
        w += gw;
    }
    out.push('…');
    out
}

pub fn display_title(s: &Session) -> String {
    let t = s.title.trim();
    if t.is_empty() { "untitled".into() } else { codado_view::display_safe(&t.replace(['\n', '\r', '\t'], " ")).into_owned() }
}

pub struct SidebarView<'a> {
    pub sessions: &'a [Session],
    pub rows: &'a dyn Fn(&Session) -> RowState,
    pub now_ms: i64,
    pub spinner: usize,
    pub scroll: usize,
    /// Pending permission requests in sessions other than the focused one.
    pub others_pending: usize,
}

/// Draws the sidebar and returns `(screen row, session id)` for every visible session row
/// plus the scroll offset actually used.
pub fn render(view: &SidebarView, area: Rect, buf: &mut Buffer) -> (Vec<(u16, SessionId)>, usize) {
    let mut hits = Vec::new();
    if area.width < 6 || area.height < 3 {
        return (hits, 0);
    }
    let w = area.width as usize;
    let count = view.sessions.len();
    let header = Line::from(vec![
        Span::styled(" Sessions", theme::bold(theme::FG_BRIGHT)),
        Span::raw(" ".repeat(w.saturating_sub(9 + count.to_string().len() + 1))),
        Span::styled(count.to_string(), theme::dim()),
    ]);
    buf.set_line(area.x, area.y, &header, area.width);

    let footer_rows: u16 = if view.others_pending > 0 { 2 } else { 1 };
    let list_top = area.y + 2;
    let list_bottom = area.bottom().saturating_sub(footer_rows + 1);
    let list_h = list_bottom.saturating_sub(list_top) as usize;

    let focused = view.sessions.iter().position(|s| (view.rows)(s).focused);
    let mut scroll = view.scroll.min(count.saturating_sub(list_h));
    if let Some(f) = focused {
        if f < scroll {
            scroll = f;
        } else if list_h > 0 && f >= scroll + list_h {
            scroll = f + 1 - list_h;
        }
    }

    if count == 0 {
        buf.set_line(area.x, list_top, &Line::styled("  no sessions yet", theme::faint()), area.width);
    }
    for (i, s) in view.sessions.iter().enumerate().skip(scroll).take(list_h) {
        let y = list_top + (i - scroll) as u16;
        let row = (view.rows)(s);
        let (g, gs) = glyph(s, row, view.spinner);
        let age = fmt_age(view.now_ms - s.updated_at.max(s.created_at));
        let title_w = w.saturating_sub(4 + age.len() + 1);
        let title = truncate(&display_title(s), title_w);
        let pad = title_w.saturating_sub(str_width(&title));
        let base = if row.focused { theme::selected() } else { Style::new() };
        let title_style = if row.focused {
            base.add_modifier(Modifier::BOLD)
        } else if row.unread || s.status == SessionStatus::Running {
            base.fg(theme::FG_BRIGHT)
        } else {
            base.fg(theme::FG)
        };
        let bar = if row.focused { Span::styled("▌", base.fg(theme::ACCENT)) } else { Span::raw(" ") };
        let line = Line::from(vec![
            bar,
            Span::styled(g, base.patch(gs)),
            Span::styled(" ", base),
            Span::styled(title, title_style),
            Span::styled(" ".repeat(pad + 1), base),
            Span::styled(age, base.fg(theme::FAINT)),
            Span::styled(" ", base),
        ]);
        buf.set_style(Rect::new(area.x, y, area.width, 1), base);
        buf.set_line(area.x, y, &line, area.width);
        hits.push((y, s.id.clone()));
    }
    if scroll > 0 {
        buf.set_line(area.right().saturating_sub(3), list_top.saturating_sub(1), &Line::styled(" ↑ ", theme::faint()), 3);
    }
    if scroll + list_h < count {
        buf.set_line(area.right().saturating_sub(3), list_bottom, &Line::styled(" ↓ ", theme::faint()), 3);
    }

    let mut fy = area.bottom() - footer_rows;
    if view.others_pending > 0 {
        let n = view.others_pending;
        let text = if n == 1 { " ! 1 request waiting".to_owned() } else { format!(" ! {n} requests waiting") };
        buf.set_line(area.x, fy, &Line::styled(text, Style::new().fg(theme::YELLOW).add_modifier(Modifier::BOLD)), area.width);
        fy += 1;
    }
    let hints = Line::from(vec![
        Span::styled(" ^N", theme::key_hint()),
        Span::styled(" new  ", theme::dim()),
        Span::styled("^P", theme::key_hint()),
        Span::styled(" find  ", theme::dim()),
        Span::styled("^X", theme::key_hint()),
        Span::styled(" del", theme::dim()),
    ]);
    buf.set_line(area.x, fy, &hints, area.width);
    (hits, scroll)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::{Effort, ModelRef, PermissionMode, UsageTotals};

    #[test]
    fn session_titles_cannot_carry_bidi_controls_or_line_breaks() {
        let mut s = session("a", 0, SessionStatus::Idle);
        s.title = "fix \u{202e}gnp.exe\ncase".into();
        let shown = display_title(&s);
        assert!(!shown.contains('\u{202e}') && shown.contains("\\u{202e}") && !shown.contains('\n'), "{shown:?}");
    }

    pub(crate) fn session(id: &str, created: i64, status: SessionStatus) -> Session {
        Session {
            id: SessionId::from(id),
            title: format!("session {id}"),
            cwd: "C:\\work".into(),
            model: ModelRef::new("deepseek", "deepseek-flash"),
            effort: Effort::High,
            permission_mode: PermissionMode::AskWrites,
            status,
            created_at: created,
            updated_at: created,
            parent_id: None,
            group_id: None,
            tags: vec![],
            meta: serde_json::Value::Null,
            usage: UsageTotals::default(),
            message_count: 0,
            queued: vec![],
            todos: vec![],
            last_user_at: None,
            archived_at: None,
        }
    }

    #[test]
    fn a_step_does_not_move_a_row_and_a_message_does() {
        let mut v = vec![session("ses_a", 10, SessionStatus::Idle), session("ses_b", 20, SessionStatus::Running), session("ses_c", 30, SessionStatus::Idle)];
        v[1].updated_at = 9_000;
        v[2].last_user_at = Some(40);
        order(&mut v);
        let ids = |v: &[Session]| v.iter().map(|s| s.id.to_string()).collect::<Vec<_>>();
        assert_eq!(ids(&v), ["ses_c", "ses_b", "ses_a"], "the agent's steps count for nothing");
        let a = v.iter_mut().find(|s| s.id.as_str() == "ses_a").unwrap();
        a.last_user_at = Some(50);
        order(&mut v);
        assert_eq!(ids(&v), ["ses_a", "ses_c", "ses_b"]);
    }

    #[test]
    fn newest_first() {
        let mut v = vec![
            session("ses_a", 10, SessionStatus::Idle),
            session("ses_c", 30, SessionStatus::Idle),
            session("ses_b", 30, SessionStatus::Idle),
            session("ses_d", 20, SessionStatus::Idle),
        ];
        order(&mut v);
        let ids: Vec<&str> = v.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["ses_c", "ses_b", "ses_d", "ses_a"]);
    }

    #[test]
    fn glyphs() {
        let row = RowState::default();
        assert_eq!(glyph(&session("a", 0, SessionStatus::Running), row, 0).0, "⠋");
        assert_eq!(glyph(&session("a", 0, SessionStatus::Running), row, 1).0, "⠙");
        assert_eq!(glyph(&session("a", 0, SessionStatus::AwaitingPermission), row, 0).0, "!");
        assert_eq!(glyph(&session("a", 0, SessionStatus::Idle), RowState { pending: 1, ..row }, 0).0, "!");
        assert_eq!(glyph(&session("a", 0, SessionStatus::Error), row, 0).0, "✗");
        assert_eq!(glyph(&session("a", 0, SessionStatus::Idle), RowState { unread: true, ..row }, 0).0, "●");
        assert_eq!(glyph(&session("a", 0, SessionStatus::Idle), row, 0).0, " ");
    }

    #[test]
    fn truncation_is_width_aware() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate("世界世界", 5), "世界…");
        assert_eq!(truncate("abc", 0), "");
        assert!(str_width(&truncate("👍🏽👍🏽👍🏽", 4)) <= 4);
    }

    #[test]
    fn render_keeps_focused_visible_and_reports_hits() {
        let mut sessions: Vec<Session> = (0..40).map(|i| session(&format!("ses_{i:02}"), i, SessionStatus::Idle)).collect();
        order(&mut sessions);
        let focused_id = SessionId::from("ses_00");
        let rows = |s: &Session| RowState { focused: s.id == focused_id, ..RowState::default() };
        let view = SidebarView { sessions: &sessions, rows: &rows, now_ms: 100_000, spinner: 0, scroll: 0, others_pending: 2 };
        let area = Rect::new(0, 0, WIDTH, 20);
        let mut buf = Buffer::empty(area);
        let (hits, scroll) = render(&view, area, &mut buf);
        assert!(scroll > 0);
        assert!(hits.iter().any(|(_, id)| *id == focused_id));
        for (y, _) in &hits {
            assert!(*y < 20);
        }
        let all: String = (0..area.height)
            .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("2 requests waiting"), "{all}");
    }

    #[test]
    fn tiny_area_does_not_panic() {
        let sessions = vec![session("a", 0, SessionStatus::Idle)];
        let rows = |_: &Session| RowState::default();
        let view = SidebarView { sessions: &sessions, rows: &rows, now_ms: 0, spinner: 0, scroll: 99, others_pending: 0 };
        for (w, h) in [(0, 0), (5, 2), (28, 3), (28, 4)] {
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            let _ = render(&view, area, &mut buf);
        }
    }
}
