use ratatui::style::{Color, Modifier, Style};

/// How many colors the terminal can show. `Ansi256` maps every 24-bit color (including syntax
/// highlighting) to the nearest xterm-256 palette entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorDepth {
    #[default]
    TrueColor,
    Ansi256,
}

/// All styles the transcript uses. One place to restyle the app.
#[derive(Clone, Debug)]
pub struct Theme {
    /// User message text.
    pub user: Style,
    /// The `▌` bar left of user messages.
    pub user_bar: Style,
    /// Assistant body text.
    pub assistant: Style,
    /// Reasoning text (live and expanded).
    pub reasoning: Style,
    /// "Thinking" / "Thought for 8.2s" headers.
    pub reasoning_header: Style,
    /// Tool name in tool-call headers.
    pub tool_header: Style,
    pub tool_ok: Style,
    pub tool_err: Style,
    pub tool_running: Style,
    /// Tool output bodies (shell output, read contents...).
    pub tool_output: Style,
    /// Added diff lines (foreground + background tint).
    pub diff_add: Style,
    /// Removed diff lines (foreground + background tint).
    pub diff_del: Style,
    /// Diff hunk separators and line numbers.
    pub diff_hunk: Style,
    /// Inline code.
    pub code: Style,
    /// Fenced code blocks: foreground for unhighlighted code and the panel background.
    pub code_block: Style,
    pub heading: Style,
    pub link: Style,
    pub quote: Style,
    pub dim: Style,
    pub error: Style,
    /// Attachment chips.
    pub attachment: Style,
    /// Awaiting-permission markers and warnings (output limit reached...).
    pub warning: Style,
    /// Spinners, list bullets and numbers, live "Thinking" label.
    pub accent: Style,
    /// Rules, table borders, quote bars, tool-output gutters.
    pub border: Style,
    /// Origin labels on messages not typed by the user ("watchguard ›").
    pub label: Style,
    /// Second-level headings.
    pub heading2: Style,
    pub color_depth: ColorDepth,
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

// Catppuccin Mocha (MIT), chosen so UI chrome and syntax colors agree.
const TEXT: Color = rgb(0xcdd6f4);
const SUBTEXT1: Color = rgb(0xbac2de);
const SUBTEXT0: Color = rgb(0xa6adc8);
const OVERLAY2: Color = rgb(0x9399b2);
const OVERLAY1: Color = rgb(0x7f849c);
const OVERLAY0: Color = rgb(0x6c7086);
const SURFACE2: Color = rgb(0x585b70);
const SURFACE0: Color = rgb(0x313244);
const BASE: Color = rgb(0x1e1e2e);
const BLUE: Color = rgb(0x89b4fa);
const LAVENDER: Color = rgb(0xb4befe);
const SAPPHIRE: Color = rgb(0x74c7ec);
const MAUVE: Color = rgb(0xcba6f7);
const GREEN: Color = rgb(0xa6e3a1);
const RED: Color = rgb(0xf38ba8);
const PEACH: Color = rgb(0xfab387);
const YELLOW: Color = rgb(0xf9e2af);
const TEAL: Color = rgb(0x94e2d5);
const ADD_BG: Color = rgb(0x1f3326);
const DEL_BG: Color = rgb(0x3b2230);

impl Theme {
    /// Calm dark palette (24-bit). Use [`Theme::with_color_depth`] for 256-color terminals.
    pub fn dark() -> Self {
        Self {
            user: Style::new().fg(TEXT),
            user_bar: Style::new().fg(BLUE),
            assistant: Style::new(),
            reasoning: Style::new().fg(OVERLAY1).add_modifier(Modifier::ITALIC),
            reasoning_header: Style::new().fg(OVERLAY2),
            tool_header: Style::new().fg(TEXT).add_modifier(Modifier::BOLD),
            tool_ok: Style::new().fg(GREEN),
            tool_err: Style::new().fg(RED),
            tool_running: Style::new().fg(SAPPHIRE),
            tool_output: Style::new().fg(SUBTEXT0),
            diff_add: Style::new().fg(GREEN).bg(ADD_BG),
            diff_del: Style::new().fg(RED).bg(DEL_BG),
            diff_hunk: Style::new().fg(OVERLAY0),
            code: Style::new().fg(PEACH),
            code_block: Style::new().fg(SUBTEXT1).bg(BASE),
            heading: Style::new().fg(LAVENDER).add_modifier(Modifier::BOLD),
            link: Style::new().fg(SAPPHIRE).add_modifier(Modifier::UNDERLINED),
            quote: Style::new().fg(SUBTEXT0).add_modifier(Modifier::ITALIC),
            dim: Style::new().fg(OVERLAY0),
            error: Style::new().fg(RED),
            attachment: Style::new().fg(TEAL).bg(SURFACE0),
            warning: Style::new().fg(YELLOW),
            accent: Style::new().fg(MAUVE),
            border: Style::new().fg(SURFACE2),
            label: Style::new().fg(PEACH).add_modifier(Modifier::BOLD),
            heading2: Style::new().fg(BLUE).add_modifier(Modifier::BOLD),
            color_depth: ColorDepth::TrueColor,
        }
    }

    /// Returns this theme with every color converted for `depth`.
    pub fn with_color_depth(&self, depth: ColorDepth) -> Self {
        let mut t = self.clone();
        t.color_depth = depth;
        if depth == ColorDepth::Ansi256 {
            for s in t.styles_mut() {
                *s = to_256_style(*s);
            }
            // The dark diff tints would both land on the gray ramp; keep red/green apart.
            if t.diff_add.bg.is_some() {
                t.diff_add.bg = Some(Color::Indexed(22));
            }
            if t.diff_del.bg.is_some() {
                t.diff_del.bg = Some(Color::Indexed(52));
            }
        }
        t
    }

    fn styles_mut(&mut self) -> [&mut Style; 26] {
        [
            &mut self.user,
            &mut self.user_bar,
            &mut self.assistant,
            &mut self.reasoning,
            &mut self.reasoning_header,
            &mut self.tool_header,
            &mut self.tool_ok,
            &mut self.tool_err,
            &mut self.tool_running,
            &mut self.tool_output,
            &mut self.diff_add,
            &mut self.diff_del,
            &mut self.diff_hunk,
            &mut self.code,
            &mut self.code_block,
            &mut self.heading,
            &mut self.link,
            &mut self.quote,
            &mut self.dim,
            &mut self.error,
            &mut self.attachment,
            &mut self.warning,
            &mut self.accent,
            &mut self.border,
            &mut self.label,
            &mut self.heading2,
        ]
    }

    /// Converts a color produced at render time (syntax highlighting) for this theme's depth.
    pub(crate) fn color(&self, c: Color) -> Color {
        match self.color_depth {
            ColorDepth::TrueColor => c,
            ColorDepth::Ansi256 => to_256(c),
        }
    }
}

fn to_256_style(mut s: Style) -> Style {
    s.fg = s.fg.map(to_256);
    s.bg = s.bg.map(to_256);
    s.underline_color = s.underline_color.map(to_256);
    s
}

/// Nearest xterm-256 color (6×6×6 cube or the 24-step gray ramp) for a 24-bit color.
pub fn to_256(c: Color) -> Color {
    let Color::Rgb(r, g, b) = c else { return c };
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let nearest_level = |v: u8| -> usize {
        LEVELS.iter().enumerate().min_by_key(|(_, l)| (i32::from(**l) - i32::from(v)).abs()).map_or(0, |(i, _)| i)
    };
    let (ri, gi, bi) = (nearest_level(r), nearest_level(g), nearest_level(b));
    let cube = (LEVELS[ri], LEVELS[gi], LEVELS[bi]);
    let cube_idx = 16 + 36 * ri + 6 * gi + bi;
    let avg = (u32::from(r) + u32::from(g) + u32::from(b)) / 3;
    let gray_i = ((avg.saturating_sub(8)) / 10).min(23);
    let gray_v = (8 + 10 * gray_i) as u8;
    let dist = |(a, b2, c2): (u8, u8, u8)| -> i32 {
        // Weighted for perceived brightness (green matters most).
        let dr = i32::from(a) - i32::from(r);
        let dg = i32::from(b2) - i32::from(g);
        let db = i32::from(c2) - i32::from(b);
        3 * dr * dr + 4 * dg * dg + 2 * db * db
    };
    if dist((gray_v, gray_v, gray_v)) < dist(cube) {
        Color::Indexed(232 + gray_i as u8)
    } else {
        Color::Indexed(cube_idx as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_to_256() {
        assert_eq!(to_256(Color::Rgb(0, 0, 0)), Color::Indexed(16));
        assert_eq!(to_256(Color::Rgb(255, 255, 255)), Color::Indexed(231));
        assert_eq!(to_256(Color::Rgb(128, 128, 128)), Color::Indexed(244));
        assert_eq!(to_256(Color::Reset), Color::Reset);
        let t = Theme::dark().with_color_depth(ColorDepth::Ansi256);
        for s in t.clone().styles_mut() {
            assert!(!matches!(s.fg, Some(Color::Rgb(..))));
            assert!(!matches!(s.bg, Some(Color::Rgb(..))));
        }
        assert_eq!(t.color(Color::Rgb(255, 0, 0)), Color::Indexed(196));
    }

    #[test]
    fn dark_tints_stay_dark_in_256() {
        let t = Theme::dark().with_color_depth(ColorDepth::Ansi256);
        // Panel backgrounds must not jump to bright colors.
        for bg in [t.code_block.bg, t.diff_add.bg, t.diff_del.bg] {
            match bg {
                Some(Color::Indexed(i)) => assert!(i <= 59 || (232..=240).contains(&i), "{i}"),
                other => panic!("{other:?}"),
            }
        }
    }
}
