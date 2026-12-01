//! Number formatting and the bottom status bar.

use crate::editor::str_width;
use crate::theme;
use codado_core::protocol::WatchState;
use codado_core::{Effort, ModelRef, PermissionMode};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnState {
    Connecting,
    Connected,
    Reconnecting,
    Disconnected,
}

/// Drops a `.0` decimal: `1.0k` → `1k`, `2.0 KB` → `2 KB`.
fn trim_zero(s: String) -> String {
    match s.find(".0") {
        Some(i) if !s[i + 2..].starts_with(|c: char| c.is_ascii_digit()) => format!("{}{}", &s[..i], &s[i + 2..]),
        _ => s,
    }
}

/// 999 → `999`, 1234 → `1.2k`, 45_600 → `46k`, 1_250_000 → `1.3M`.
pub fn fmt_tokens(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 9_950 {
        trim_zero(format!("{:.1}k", n as f64 / 1_000.0))
    } else if n < 999_500 {
        format!("{}k", (n + 500) / 1_000)
    } else if n < 9_950_000 {
        trim_zero(format!("{:.1}M", n as f64 / 1_000_000.0))
    } else {
        format!("{}M", (n + 500_000) / 1_000_000)
    }
}

pub fn fmt_cost(usd: f64) -> String {
    let usd = if usd.is_finite() { usd.max(0.0) } else { 0.0 };
    if usd == 0.0 {
        "$0.00".into()
    } else if usd < 0.001 {
        format!("${usd:.4}")
    } else if usd < 0.1 {
        format!("${usd:.3}")
    } else if usd < 1000.0 {
        format!("${usd:.2}")
    } else {
        format!("${usd:.0}")
    }
}

/// Price per million tokens: `$0.30`, `$0.006`, `$12.00`.
pub fn fmt_price(per_mtok: f64) -> String {
    if !per_mtok.is_finite() || per_mtok <= 0.0 {
        return "free".into();
    }
    if per_mtok < 0.1 {
        let s = format!("{per_mtok:.3}");
        let s = s.trim_end_matches('0');
        let s = if s.split('.').nth(1).is_some_and(|d| d.len() < 2) { format!("{s}0") } else { s.to_owned() };
        format!("${s}")
    } else {
        format!("${per_mtok:.2}")
    }
}

pub fn fmt_percent(ratio: f64) -> String {
    let r = if ratio.is_finite() { ratio.clamp(0.0, 9.99) } else { 0.0 };
    format!("{:.0}%", r * 100.0)
}

pub fn fmt_bytes(n: u64) -> String {
    const K: f64 = 1024.0;
    let f = n as f64;
    if f < K {
        format!("{n} B")
    } else if f < K * K {
        trim_zero(format!("{:.1} KB", f / K))
    } else if f < K * K * K {
        trim_zero(format!("{:.1} MB", f / (K * K)))
    } else {
        trim_zero(format!("{:.1} GB", f / (K * K * K)))
    }
}

/// Compact age: `now`, `5m`, `3h`, `2d`, `6w`, `1y`.
pub fn fmt_age(ms: i64) -> String {
    let s = (ms.max(0)) / 1000;
    if s < 60 {
        "now".into()
    } else if s < 3_600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h", s / 3_600)
    } else if s < 7 * 86_400 {
        format!("{}d", s / 86_400)
    } else if s < 365 * 86_400 {
        format!("{}w", s / (7 * 86_400))
    } else {
        format!("{}y", s / (365 * 86_400))
    }
}

pub fn fmt_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        trim_zero(format!("{:.1}s", ms as f64 / 1000.0))
    } else {
        format!("{}m{}s", ms / 60_000, (ms % 60_000) / 1000)
    }
}

/// One status bar item. Lower `priority` survives longer when space runs out.
#[derive(Clone, Debug)]
pub struct Segment {
    pub spans: Vec<Span<'static>>,
    pub priority: u8,
}

impl Segment {
    pub fn new(priority: u8, spans: Vec<Span<'static>>) -> Self {
        Self { spans, priority }
    }

    fn width(&self) -> usize {
        self.spans.iter().map(|s| str_width(&s.content)).sum()
    }
}

const SEP: &str = " · ";
const SEP_W: usize = 3;

/// Lays out left segments (joined by ` · `) and right segments, dropping the least important
/// ones until everything fits in `width`.
pub fn fit(mut left: Vec<Segment>, mut right: Vec<Segment>, width: usize) -> Line<'static> {
    let total = |l: &[Segment], r: &[Segment]| -> usize {
        let lw: usize = l.iter().map(Segment::width).sum::<usize>() + SEP_W * l.len().saturating_sub(1);
        let rw: usize = r.iter().map(Segment::width).sum::<usize>() + SEP_W * r.len().saturating_sub(1);
        1 + lw + if r.is_empty() { 0 } else { rw + 2 } + 1
    };
    while total(&left, &right) > width && (!left.is_empty() || !right.is_empty()) {
        let worst_left = left.iter().enumerate().max_by_key(|(i, s)| (s.priority, *i)).map(|(i, s)| (i, s.priority));
        let worst_right = right.iter().enumerate().max_by_key(|(i, s)| (s.priority, *i)).map(|(i, s)| (i, s.priority));
        match (worst_left, worst_right) {
            (Some((li, lp)), Some((ri, rp))) => {
                if rp > lp {
                    right.remove(ri);
                } else {
                    left.remove(li);
                }
            }
            (Some((li, _)), None) => {
                left.remove(li);
            }
            (None, Some((ri, _))) => {
                right.remove(ri);
            }
            (None, None) => break,
        }
    }
    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    let mut used = 1;
    for (i, seg) in left.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(SEP, theme::faint()));
            used += SEP_W;
        }
        used += seg.width();
        spans.extend(seg.spans.iter().cloned());
    }
    if !right.is_empty() {
        let rw: usize = right.iter().map(Segment::width).sum::<usize>() + SEP_W * (right.len() - 1);
        let pad = width.saturating_sub(used + rw + 1);
        spans.push(Span::raw(" ".repeat(pad)));
        for (i, seg) in right.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled(SEP, theme::faint()));
            }
            spans.extend(seg.spans.iter().cloned());
        }
    }
    Line::from(spans)
}

/// Everything the status bar shows.
#[derive(Clone, Debug, Default)]
pub struct StatusInfo {
    pub model: Option<ModelRef>,
    pub effort: Option<Effort>,
    pub mode: Option<PermissionMode>,
    pub context_used: Option<u64>,
    pub context_window: Option<u64>,
    pub cache_hit: Option<f64>,
    pub cost: Option<f64>,
    pub tok_per_sec: Option<f64>,
    pub shells: usize,
    pub conn: Option<ConnState>,
    pub hint: Option<String>,
    /// The session's watchguard, when it is watched.
    pub watch: Option<WatchInfo>,
}

/// What the status bar shows of a watch (`Session.meta.watchguard`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchInfo {
    pub state: WatchState,
    pub nudges_used: u32,
    pub max_nudges: u32,
}

/// `watch: watching`, `watch: nudged 2/5`, `watch: done`, `watch: needs you` (also when a limit
/// stopped it), `watch: off`.
fn watch_segment(w: WatchInfo) -> Segment {
    let (label, style) = match w.state {
        WatchState::Watching => ("watching".to_owned(), theme::text()),
        WatchState::Nudged => (format!("nudged {}/{}", w.nudges_used, w.max_nudges), Style::new().fg(theme::CYAN)),
        WatchState::Done => ("done".to_owned(), Style::new().fg(theme::GREEN)),
        WatchState::NeedsUser | WatchState::Stopped => ("needs you".to_owned(), Style::new().fg(theme::YELLOW).add_modifier(Modifier::BOLD)),
        WatchState::Off | WatchState::Unknown => ("off".to_owned(), theme::dim()),
    };
    Segment::new(2, vec![Span::styled("watch ", theme::dim()), Span::styled(label, style)])
}

pub fn context_style(ratio: f64) -> Style {
    if ratio >= 0.85 {
        Style::new().fg(theme::RED)
    } else if ratio >= 0.6 {
        Style::new().fg(theme::YELLOW)
    } else {
        theme::text()
    }
}

pub fn status_line(info: &StatusInfo, width: usize) -> Line<'static> {
    let mut left = Vec::new();
    if let Some(mode) = info.mode {
        left.push(Segment::new(0, vec![Span::styled(format!(" {} ", theme::mode_short(mode)), theme::mode_pill(mode))]));
    }
    if let Some(m) = &info.model {
        left.push(Segment::new(1, vec![Span::styled(m.model.clone(), theme::bold(theme::FG_BRIGHT))]));
    }
    if let Some(e) = info.effort {
        left.push(Segment::new(4, vec![Span::styled(format!("effort {e}"), theme::dim())]));
    }
    if let Some(used) = info.context_used {
        let mut spans = vec![Span::styled("ctx ", theme::dim())];
        match info.context_window.filter(|w| *w > 0) {
            Some(win) => {
                let ratio = used as f64 / win as f64;
                spans.push(Span::styled(format!("{}/{}", fmt_tokens(used), fmt_tokens(win)), theme::text()));
                spans.push(Span::styled(format!(" {}", fmt_percent(ratio)), context_style(ratio)));
            }
            None => spans.push(Span::styled(fmt_tokens(used), theme::text())),
        }
        left.push(Segment::new(1, spans));
    }
    if let Some(hit) = info.cache_hit {
        left.push(Segment::new(5, vec![Span::styled("cache ", theme::dim()), Span::styled(fmt_percent(hit), theme::text())]));
    }
    if let Some(cost) = info.cost {
        left.push(Segment::new(2, vec![Span::styled(fmt_cost(cost), Style::new().fg(theme::GREEN))]));
    }
    if let Some(rate) = info.tok_per_sec {
        left.push(Segment::new(
            3,
            vec![Span::styled(format!("{:.0}", rate.max(0.0)), Style::new().fg(theme::CYAN)), Span::styled(" tok/s", theme::dim())],
        ));
    }
    if let Some(w) = info.watch {
        left.push(watch_segment(w));
    }
    if info.shells > 0 {
        let label = if info.shells == 1 { "shell" } else { "shells" };
        left.push(Segment::new(
            3,
            vec![Span::styled(format!("{} bg {label}", info.shells), Style::new().fg(theme::ORANGE))],
        ));
    }
    let mut right = Vec::new();
    if let Some(hint) = &info.hint {
        right.push(Segment::new(0, vec![Span::styled(hint.clone(), Style::new().fg(theme::YELLOW).add_modifier(Modifier::BOLD))]));
    }
    if let Some(conn) = info.conn {
        let (glyph, label, color) = match conn {
            ConnState::Connected => ("●", "connected", theme::GREEN),
            ConnState::Connecting => ("○", "connecting…", theme::DIM),
            ConnState::Reconnecting => ("◌", "reconnecting…", theme::YELLOW),
            ConnState::Disconnected => ("●", "disconnected", theme::RED),
        };
        right.push(Segment::new(
            if conn == ConnState::Connected { 6 } else { 0 },
            vec![Span::styled(glyph, Style::new().fg(color)), Span::styled(format!(" {label}"), theme::dim())],
        ));
    }
    fit(left, right, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_text(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn tokens() {
        assert_eq!(fmt_tokens(0), "0");
        assert_eq!(fmt_tokens(999), "999");
        assert_eq!(fmt_tokens(1_000), "1k");
        assert_eq!(fmt_tokens(1_234), "1.2k");
        assert_eq!(fmt_tokens(9_960), "10k");
        assert_eq!(fmt_tokens(45_600), "46k");
        assert_eq!(fmt_tokens(128_000), "128k");
        assert_eq!(fmt_tokens(999_600), "1M");
        assert_eq!(fmt_tokens(1_260_000), "1.3M");
        assert_eq!(fmt_tokens(12_000_000), "12M");
    }

    #[test]
    fn money() {
        assert_eq!(fmt_cost(0.0), "$0.00");
        assert_eq!(fmt_cost(0.0004), "$0.0004");
        assert_eq!(fmt_cost(0.0421), "$0.042");
        assert_eq!(fmt_cost(1.5), "$1.50");
        assert_eq!(fmt_cost(f64::NAN), "$0.00");
        assert_eq!(fmt_cost(-1.0), "$0.00");
        assert_eq!(fmt_price(0.3), "$0.30");
        assert_eq!(fmt_price(0.006), "$0.006");
        assert_eq!(fmt_price(0.03), "$0.03");
        assert_eq!(fmt_price(12.0), "$12.00");
        assert_eq!(fmt_price(0.0), "free");
    }

    #[test]
    fn misc_formats() {
        assert_eq!(fmt_percent(0.873), "87%");
        assert_eq!(fmt_percent(f64::INFINITY), "0%");
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(2048), "2 KB");
        assert_eq!(fmt_bytes(1536 * 1024), "1.5 MB");
        assert_eq!(fmt_age(5_000), "now");
        assert_eq!(fmt_age(120_000), "2m");
        assert_eq!(fmt_age(3 * 3_600_000), "3h");
        assert_eq!(fmt_age(2 * 86_400_000), "2d");
        assert_eq!(fmt_age(-5), "now");
        assert_eq!(fmt_duration_ms(8_200), "8.2s");
        assert_eq!(fmt_duration_ms(125_000), "2m5s");
    }

    fn info() -> StatusInfo {
        StatusInfo {
            model: Some(ModelRef::new("deepseek", "deepseek-flash")),
            effort: Some(Effort::High),
            mode: Some(PermissionMode::AskWrites),
            context_used: Some(12_300),
            context_window: Some(128_000),
            cache_hit: Some(0.87),
            cost: Some(0.042),
            tok_per_sec: Some(64.0),
            shells: 2,
            conn: Some(ConnState::Connected),
            hint: None,
            watch: None,
        }
    }

    #[test]
    fn watch_segment_states() {
        let line = |state, used| {
            let mut i = info();
            i.watch = Some(WatchInfo { state, nudges_used: used, max_nudges: 5 });
            line_text(&status_line(&i, 200))
        };
        assert!(line(WatchState::Watching, 0).contains("watch watching"));
        assert!(line(WatchState::Nudged, 2).contains("watch nudged 2/5"));
        assert!(line(WatchState::Done, 1).contains("watch done"));
        assert!(line(WatchState::NeedsUser, 1).contains("watch needs you"));
        assert!(line(WatchState::Stopped, 5).contains("watch needs you"), "a limit that stopped it needs the user too");
        assert!(!line_text(&status_line(&info(), 200)).contains("watch"), "nothing without a watch");
        // It outlives the effort and cache figures when space runs out.
        let mut i = info();
        i.watch = Some(WatchInfo { state: WatchState::Nudged, nudges_used: 1, max_nudges: 5 });
        let t = line_text(&status_line(&i, 80));
        assert!(t.contains("nudged 1/5") && !t.contains("effort") && !t.contains("cache"), "{t:?}");
    }

    #[test]
    fn full_status_line() {
        let l = status_line(&info(), 160);
        let t = line_text(&l);
        for needle in ["ask", "deepseek-flash", "effort high", "12k/128k 10%", "cache 87%", "$0.042", "64 tok/s", "2 bg shells", "connected"] {
            assert!(t.contains(needle), "{needle:?} missing in {t:?}");
        }
        assert!(str_width(&t) <= 160);
    }

    #[test]
    fn narrow_status_line_drops_low_priority() {
        let l = status_line(&info(), 50);
        let t = line_text(&l);
        assert!(str_width(&t) <= 50, "{t:?}");
        assert!(t.contains("ask"));
        assert!(t.contains("deepseek-flash"));
        assert!(!t.contains("cache"));
        assert!(!t.contains("effort"));
    }

    #[test]
    fn disconnected_state_survives_narrowing() {
        let mut i = info();
        i.conn = Some(ConnState::Disconnected);
        let t = line_text(&status_line(&i, 40));
        assert!(t.contains("disconnected"), "{t:?}");
        assert!(str_width(&t) <= 40);
    }

    #[test]
    fn zero_width_does_not_panic() {
        let _ = status_line(&info(), 0);
        let _ = status_line(&StatusInfo::default(), 10);
    }
}
