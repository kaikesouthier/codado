//! Colors and styles for the chrome around the transcript (sidebar, header, composer, status
//! bar, overlays). The transcript itself is styled by `codado_view::Theme`.

use codado_core::{PermissionMode, SessionStatus};
use ratatui::style::{Color, Modifier, Style};

pub const FG: Color = Color::Rgb(205, 210, 222);
pub const FG_BRIGHT: Color = Color::Rgb(236, 239, 246);
pub const DIM: Color = Color::Rgb(128, 134, 150);
pub const FAINT: Color = Color::Rgb(86, 92, 108);
pub const BORDER: Color = Color::Rgb(62, 67, 82);
pub const BORDER_FOCUS: Color = Color::Rgb(96, 112, 150);
pub const PANEL: Color = Color::Rgb(30, 32, 40);
pub const PANEL_HI: Color = Color::Rgb(44, 48, 62);
pub const SELECT: Color = Color::Rgb(50, 58, 82);
pub const ACCENT: Color = Color::Rgb(122, 162, 247);
pub const PURPLE: Color = Color::Rgb(187, 154, 247);
pub const GREEN: Color = Color::Rgb(158, 206, 106);
pub const YELLOW: Color = Color::Rgb(224, 175, 104);
pub const RED: Color = Color::Rgb(247, 118, 142);
pub const CYAN: Color = Color::Rgb(125, 207, 255);
pub const ORANGE: Color = Color::Rgb(255, 158, 100);
pub const CHIP_BG: Color = Color::Rgb(40, 46, 62);
pub const CHIP_IMG_BG: Color = Color::Rgb(46, 42, 66);

pub fn text() -> Style {
    Style::new().fg(FG)
}

pub fn bright() -> Style {
    Style::new().fg(FG_BRIGHT)
}

pub fn dim() -> Style {
    Style::new().fg(DIM)
}

pub fn faint() -> Style {
    Style::new().fg(FAINT)
}

pub fn border() -> Style {
    Style::new().fg(BORDER)
}

pub fn bold(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

pub fn key_hint() -> Style {
    Style::new().fg(FG).add_modifier(Modifier::BOLD)
}

pub fn chip() -> Style {
    Style::new().fg(FG_BRIGHT).bg(CHIP_BG)
}

pub fn chip_image() -> Style {
    Style::new().fg(FG_BRIGHT).bg(CHIP_IMG_BG)
}

pub fn paste_chip() -> Style {
    Style::new().fg(CYAN).bg(CHIP_BG)
}

pub fn selected() -> Style {
    Style::new().bg(SELECT).fg(FG_BRIGHT)
}

pub fn match_hl() -> Style {
    Style::new().fg(YELLOW).add_modifier(Modifier::BOLD)
}

pub fn mode_color(mode: PermissionMode) -> Color {
    match mode {
        PermissionMode::Auto => RED,
        PermissionMode::AcceptEdits => PURPLE,
        PermissionMode::AskWrites => ACCENT,
        PermissionMode::ReadOnly => GREEN,
    }
}

pub fn mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Auto => "auto",
        PermissionMode::AcceptEdits => "accept edits",
        PermissionMode::AskWrites => "ask writes",
        PermissionMode::ReadOnly => "read only",
    }
}

/// Short label for the status bar.
pub fn mode_short(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Auto => "auto",
        PermissionMode::AcceptEdits => "edits",
        PermissionMode::AskWrites => "ask",
        PermissionMode::ReadOnly => "read-only",
    }
}

pub fn mode_pill(mode: PermissionMode) -> Style {
    Style::new().fg(Color::Rgb(20, 22, 28)).bg(mode_color(mode)).add_modifier(Modifier::BOLD)
}

pub fn status_color(status: SessionStatus) -> Color {
    match status {
        SessionStatus::Running => ACCENT,
        SessionStatus::AwaitingPermission => YELLOW,
        SessionStatus::Error => RED,
        SessionStatus::Interrupted => ORANGE,
        SessionStatus::Idle | SessionStatus::Unknown => DIM,
    }
}

pub const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
