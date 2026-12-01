//! Multi-line composer editor: one `String` buffer with a byte cursor that always sits on a
//! grapheme boundary, soft wrapping with display-width (wide char) awareness, word jumps, and
//! atomic paste chips (`[Pasted 42 lines]`) whose content is kept aside and expanded on send.

use ratatui::buffer::CellWidth;
use unicode_segmentation::UnicodeSegmentation;

/// Pastes with more lines than this collapse into a chip.
pub const PASTE_COLLAPSE_LINES: usize = 20;
/// Single-line pastes longer than this (minified JSON, logs) collapse too.
pub const PASTE_COLLAPSE_CHARS: usize = 4000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteBlock {
    pub label: String,
    pub content: String,
}

/// One visual row: a byte range of the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub start: usize,
    pub end: usize,
    pub width: usize,
    /// The row ends a logical line (followed by `\n` or the end of the buffer).
    pub hard_end: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub rows: Vec<Row>,
    /// Cursor as (visual row, column). The row may equal `rows.len()` when the cursor sits just
    /// past a completely full last row; renderers then show one extra empty row.
    pub cursor: (usize, usize),
}

impl Layout {
    /// Rows needed to show the text and the cursor.
    pub fn visual_rows(&self) -> usize {
        self.rows.len().max(self.cursor.0 + 1)
    }
}

#[derive(Clone, Debug)]
pub struct Editor {
    text: String,
    cursor: usize,
    pastes: Vec<PasteBlock>,
    goal_col: Option<usize>,
    width: usize,
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

pub fn grapheme_width(g: &str) -> usize {
    if g.chars().any(char::is_control) { 0 } else { g.cell_width() as usize }
}

pub fn str_width(s: &str) -> usize {
    s.graphemes(true).map(grapheme_width).sum()
}

/// Normalizes newlines, expands tabs and drops other control characters.
pub fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn char_class(g: &str) -> u8 {
    let c = g.chars().next().unwrap_or(' ');
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

impl Editor {
    pub fn new() -> Self {
        Self { text: String::new(), cursor: 0, pastes: Vec::new(), goal_col: None, width: 80 }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn pastes(&self) -> &[PasteBlock] {
        &self.pastes
    }

    /// True when there is nothing but whitespace.
    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Width used for vertical cursor movement; the renderer keeps it current.
    pub fn set_width(&mut self, width: usize) {
        self.width = width.max(1);
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.pastes.clear();
        self.goal_col = None;
    }

    /// Replaces the buffer (history recall); the cursor goes to the end.
    pub fn set_text(&mut self, text: &str) {
        self.text = sanitize(text);
        self.cursor = self.text.len();
        self.pastes.clear();
        self.goal_col = None;
    }

    /// Restores a full state (draft recall), keeping paste chips.
    pub fn set_state(&mut self, text: String, pastes: Vec<PasteBlock>) {
        self.text = text;
        self.cursor = self.text.len();
        self.pastes = pastes;
        self.goal_col = None;
        self.prune_pastes();
    }

    /// The text with every paste chip replaced by its content.
    pub fn expanded(&self) -> String {
        let mut out = self.text.clone();
        for p in &self.pastes {
            if let Some(i) = out.find(&p.label) {
                out.replace_range(i..i + p.label.len(), &p.content);
            }
        }
        out
    }

    /// Byte ranges of paste chips present in the buffer, sorted.
    pub fn label_ranges(&self) -> Vec<(usize, usize)> {
        let mut v: Vec<(usize, usize)> = self
            .pastes
            .iter()
            .filter_map(|p| self.text.find(&p.label).map(|i| (i, i + p.label.len())))
            .collect();
        v.sort_unstable();
        v
    }

    fn prune_pastes(&mut self) {
        let text = &self.text;
        self.pastes.retain(|p| text.contains(&p.label));
    }

    /// Moves `pos` out of the inside of a chip (to its end).
    fn snap(&self, pos: usize) -> usize {
        for (s, e) in self.label_ranges() {
            if s < pos && pos < e {
                return e;
            }
        }
        pos
    }

    fn prev_boundary(&self, pos: usize) -> usize {
        self.text[..pos].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self, pos: usize) -> usize {
        self.text[pos..].graphemes(true).next().map_or(self.text.len(), |g| pos + g.len())
    }

    pub fn insert_str(&mut self, s: &str) {
        let s = sanitize(s);
        if s.is_empty() {
            return;
        }
        self.cursor = self.snap(self.cursor);
        self.text.insert_str(self.cursor, &s);
        self.cursor += s.len();
        self.goal_col = None;
    }

    pub fn insert_char(&mut self, c: char) {
        let mut buf = [0u8; 4];
        self.insert_str(c.encode_utf8(&mut buf));
    }

    pub fn newline(&mut self) {
        self.insert_str("\n");
    }

    /// Inserts pasted text, collapsing big pastes into a chip. Returns true when collapsed.
    pub fn paste(&mut self, s: &str) -> bool {
        let s = sanitize(s);
        let lines = s.lines().count();
        if lines > PASTE_COLLAPSE_LINES || s.chars().count() > PASTE_COLLAPSE_CHARS {
            let base = if lines > 1 {
                format!("[Pasted {lines} lines")
            } else {
                format!("[Pasted {} chars", s.chars().count())
            };
            let mut label = format!("{base}]");
            let mut n = 2;
            while self.text.contains(&label) || self.pastes.iter().any(|p| p.label == label) {
                label = format!("{base} #{n}]");
                n += 1;
            }
            self.cursor = self.snap(self.cursor);
            self.text.insert_str(self.cursor, &label);
            self.cursor += label.len();
            self.pastes.push(PasteBlock { label, content: s });
            self.goal_col = None;
            true
        } else {
            self.insert_str(&s);
            false
        }
    }

    fn remove_range(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        // Widen to whole chips so a chip is never half-deleted.
        let (mut start, mut end) = (start, end);
        for (s, e) in self.label_ranges() {
            if s < end && start < e {
                start = start.min(s);
                end = end.max(e);
            }
        }
        self.text.replace_range(start..end, "");
        self.cursor = start;
        self.prune_pastes();
        self.goal_col = None;
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        if let Some((s, _)) = self.label_ranges().into_iter().find(|&(_, e)| e == self.cursor) {
            self.remove_range(s, self.cursor);
            return;
        }
        let p = self.prev_boundary(self.cursor);
        self.remove_range(p, self.cursor);
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.text.len() {
            return;
        }
        if let Some((_, e)) = self.label_ranges().into_iter().find(|&(s, _)| s == self.cursor) {
            self.remove_range(self.cursor, e);
            return;
        }
        let n = self.next_boundary(self.cursor);
        self.remove_range(self.cursor, n);
    }

    pub fn delete_word_back(&mut self) {
        let start = self.word_left_pos();
        self.remove_range(start, self.cursor);
    }

    pub fn delete_word_forward(&mut self) {
        let end = self.word_right_pos();
        let cursor = self.cursor;
        self.remove_range(cursor, end);
    }

    /// Removes the last `n` chars before the cursor (paste-burst retraction).
    pub fn retract_chars(&mut self, n: usize) -> String {
        let mut start = self.cursor;
        for _ in 0..n {
            match self.text[..start].chars().next_back() {
                Some(c) => start -= c.len_utf8(),
                None => break,
            }
        }
        let taken = self.text[start..self.cursor].to_owned();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
        self.prune_pastes();
        taken
    }

    /// Replaces `start..end` with `with` and puts the cursor after it.
    pub fn replace_range(&mut self, start: usize, end: usize, with: &str) {
        let start = start.min(self.text.len());
        let end = end.clamp(start, self.text.len());
        if !self.text.is_char_boundary(start) || !self.text.is_char_boundary(end) {
            return;
        }
        let with = sanitize(with);
        self.text.replace_range(start..end, &with);
        self.cursor = start + with.len();
        self.prune_pastes();
        self.goal_col = None;
    }

    pub fn left(&mut self) {
        self.goal_col = None;
        if let Some((s, _)) = self.label_ranges().into_iter().find(|&(_, e)| e == self.cursor) {
            self.cursor = s;
            return;
        }
        self.cursor = self.prev_boundary(self.cursor);
    }

    pub fn right(&mut self) {
        self.goal_col = None;
        if let Some((_, e)) = self.label_ranges().into_iter().find(|&(s, _)| s == self.cursor) {
            self.cursor = e;
            return;
        }
        self.cursor = self.next_boundary(self.cursor);
    }

    fn word_left_pos(&self) -> usize {
        let mut pos = self.cursor;
        let mut class = None;
        while pos > 0 {
            let p = self.prev_boundary(pos);
            let c = char_class(&self.text[p..pos]);
            match class {
                None if c == 0 => {}
                None => class = Some(c),
                Some(k) if k != c => break,
                Some(_) => {}
            }
            pos = p;
        }
        self.label_ranges().into_iter().find(|&(s, e)| s < pos && pos < e).map_or(pos, |(s, _)| s)
    }

    fn word_right_pos(&self) -> usize {
        let mut pos = self.cursor;
        let mut class = None;
        while pos < self.text.len() {
            let n = self.next_boundary(pos);
            let c = char_class(&self.text[pos..n]);
            match class {
                None if c == 0 => {}
                None => class = Some(c),
                Some(k) if k != c => break,
                Some(_) => {}
            }
            pos = n;
        }
        self.snap(pos)
    }

    pub fn word_left(&mut self) {
        self.goal_col = None;
        self.cursor = self.word_left_pos();
    }

    pub fn word_right(&mut self) {
        self.goal_col = None;
        self.cursor = self.word_right_pos();
    }

    /// Start of the logical line.
    pub fn home(&mut self) {
        self.goal_col = None;
        self.cursor = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
    }

    /// End of the logical line.
    pub fn end(&mut self) {
        self.goal_col = None;
        self.cursor = self.text[self.cursor..].find('\n').map_or(self.text.len(), |i| self.cursor + i);
    }

    pub fn move_to_start(&mut self) {
        self.goal_col = None;
        self.cursor = 0;
    }

    pub fn move_to_end(&mut self) {
        self.goal_col = None;
        self.cursor = self.text.len();
    }

    /// Byte offset in `row` closest to display column `goal` without passing it.
    fn byte_at_col(&self, row: Row, goal: usize) -> usize {
        let mut acc = 0;
        let mut last_start = row.start;
        for (off, g) in self.text[row.start..row.end].grapheme_indices(true) {
            let gw = grapheme_width(g);
            let at = row.start + off;
            if acc + gw > goal {
                return self.snap(at);
            }
            acc += gw;
            last_start = at;
        }
        // Past the end: a soft-wrapped row's end belongs to the next row visually.
        if row.hard_end || row.start == row.end { self.snap(row.end) } else { self.snap(last_start) }
    }

    /// Moves up one visual row. Returns false when already on the first row.
    pub fn up(&mut self) -> bool {
        let layout = self.layout(self.width);
        let (r, c) = layout.cursor;
        let r = r.min(layout.rows.len().saturating_sub(1));
        if r == 0 {
            return false;
        }
        let goal = self.goal_col.unwrap_or(c);
        self.cursor = self.byte_at_col(layout.rows[r - 1], goal);
        self.goal_col = Some(goal);
        true
    }

    /// Moves down one visual row. Returns false when already on the last row.
    pub fn down(&mut self) -> bool {
        let layout = self.layout(self.width);
        let (r, c) = layout.cursor;
        if r + 1 >= layout.rows.len() {
            return false;
        }
        let goal = self.goal_col.unwrap_or(c);
        self.cursor = self.byte_at_col(layout.rows[r + 1], goal);
        self.goal_col = Some(goal);
        true
    }

    pub fn on_first_row(&self) -> bool {
        self.layout(self.width).cursor.0 == 0
    }

    pub fn on_last_row(&self) -> bool {
        let l = self.layout(self.width);
        l.cursor.0 + 1 >= l.rows.len()
    }

    /// The whitespace-free token that ends at the cursor: `(start, token)`.
    pub fn token_before_cursor(&self) -> (usize, &str) {
        let before = &self.text[..self.cursor];
        let start = before.rfind(char::is_whitespace).map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
        (start, &self.text[start..self.cursor])
    }

    pub fn line_count(&self) -> usize {
        self.text.split('\n').count()
    }

    /// Soft-wraps the buffer into rows no wider than `width` columns (words move to the next
    /// row when possible; chips never break) and locates the cursor.
    pub fn layout(&self, width: usize) -> Layout {
        let w = width.max(1);
        let labels = self.label_ranges();
        let mut rows = Vec::new();
        let mut line_start = 0;
        for line in self.text.split('\n') {
            let le = line_start + line.len();
            wrap_line(&self.text, line_start, le, w, &labels, &mut rows);
            line_start = le + 1;
        }
        let mut cursor = (rows.len().saturating_sub(1), 0);
        for (i, r) in rows.iter().enumerate() {
            if self.cursor >= r.start && (self.cursor < r.end || (self.cursor == r.end && r.hard_end)) {
                cursor = (i, str_width(&self.text[r.start..self.cursor]));
                break;
            }
        }
        if cursor.1 >= w {
            cursor = (cursor.0 + 1, 0);
        }
        Layout { rows, cursor }
    }
}

fn wrap_line(text: &str, ls: usize, le: usize, w: usize, labels: &[(usize, usize)], rows: &mut Vec<Row>) {
    let inside_label = |pos: usize| labels.iter().any(|&(s, e)| s < pos && pos < e);
    let mut row_start = ls;
    let mut row_w = 0usize;
    // Byte offset just after the last breakable space in the current row, and the row width there.
    let mut brk: Option<(usize, usize)> = None;
    for (off, g) in text[ls..le].grapheme_indices(true) {
        let pos = ls + off;
        let gw = grapheme_width(g);
        if row_w > 0 && row_w + gw > w {
            if let Some((bp, bw)) = brk.filter(|&(bp, _)| bp > row_start && bp <= pos) {
                rows.push(Row { start: row_start, end: bp, width: bw, hard_end: false });
                row_start = bp;
                row_w -= bw;
            }
            if row_w > 0 && row_w + gw > w {
                rows.push(Row { start: row_start, end: pos, width: row_w, hard_end: false });
                row_start = pos;
                row_w = 0;
            }
            brk = None;
        }
        row_w += gw;
        if g == " " && !inside_label(pos) && !inside_label(pos + 1) {
            brk = Some((pos + 1, row_w));
        }
    }
    rows.push(Row { start: row_start, end: le, width: row_w, hard_end: true });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ed(text: &str) -> Editor {
        let mut e = Editor::new();
        e.insert_str(text);
        e
    }

    #[test]
    fn insert_and_delete_ascii() {
        let mut e = ed("hello");
        e.backspace();
        assert_eq!(e.text(), "hell");
        e.left();
        e.left();
        e.insert_char('X');
        assert_eq!(e.text(), "heXll");
        e.delete();
        assert_eq!(e.text(), "heXl");
        e.move_to_start();
        e.backspace();
        assert_eq!(e.text(), "heXl");
        e.move_to_end();
        e.delete();
        assert_eq!(e.text(), "heXl");
    }

    #[test]
    fn graphemes_are_atomic() {
        let mut e = ed("a👍🏽b");
        e.left();
        e.backspace();
        assert_eq!(e.text(), "ab");
        let mut e = ed("e\u{301}x");
        e.left();
        e.left();
        assert_eq!(e.cursor(), 0);
    }

    #[test]
    fn sanitize_normalizes() {
        assert_eq!(sanitize("a\r\nb\rc\td\u{7}"), "a\nb\nc    d");
    }

    #[test]
    fn word_jumps() {
        let mut e = ed("foo bar_baz  qux.rs");
        e.word_left();
        assert_eq!(&e.text()[e.cursor()..], "rs");
        e.word_left();
        assert_eq!(&e.text()[e.cursor()..], ".rs");
        e.word_left();
        assert_eq!(&e.text()[e.cursor()..], "qux.rs");
        e.word_left();
        assert_eq!(&e.text()[e.cursor()..], "bar_baz  qux.rs");
        e.word_right();
        assert_eq!(&e.text()[e.cursor()..], "  qux.rs");
        e.move_to_start();
        e.word_right();
        assert_eq!(&e.text()[e.cursor()..], " bar_baz  qux.rs");
    }

    #[test]
    fn delete_words() {
        let mut e = ed("cargo test --all");
        e.delete_word_back();
        assert_eq!(e.text(), "cargo test --");
        e.delete_word_back();
        assert_eq!(e.text(), "cargo test ");
        e.move_to_start();
        e.delete_word_forward();
        assert_eq!(e.text(), " test ");
    }

    #[test]
    fn home_end_are_line_relative() {
        let mut e = ed("first\nsecond line");
        e.home();
        assert_eq!(&e.text()[e.cursor()..], "second line");
        e.end();
        assert_eq!(e.cursor(), e.text().len());
        e.move_to_start();
        e.end();
        assert_eq!(e.cursor(), 5);
    }

    #[test]
    fn wrap_prefers_spaces_and_tracks_cursor() {
        let e = ed("hello world foo");
        let l = e.layout(11);
        let rows: Vec<&str> = l.rows.iter().map(|r| &e.text()[r.start..r.end]).collect();
        assert_eq!(rows, vec!["hello ", "world foo"]);
        assert_eq!(l.cursor, (1, 9));
    }

    #[test]
    fn wrap_hard_splits_long_words() {
        let e = ed("abcdefghij");
        let l = e.layout(4);
        let rows: Vec<&str> = l.rows.iter().map(|r| &e.text()[r.start..r.end]).collect();
        assert_eq!(rows, vec!["abcd", "efgh", "ij"]);
        for r in &l.rows {
            assert!(r.width <= 4);
        }
    }

    #[test]
    fn wide_chars_never_overflow() {
        let e = ed("ab世界cd世");
        let l = e.layout(3);
        for r in &l.rows {
            assert!(r.width <= 3, "{:?}", l.rows);
        }
        let e = ed("a 世世世");
        let l = e.layout(3);
        for r in &l.rows {
            assert!(r.width <= 3, "{:?}", l.rows);
        }
        let joined: String = l.rows.iter().map(|r| &e.text()[r.start..r.end]).collect();
        assert_eq!(joined, "a 世世世");
    }

    #[test]
    fn cursor_past_full_row_moves_to_next_row() {
        let e = ed("abcd");
        let l = e.layout(4);
        assert_eq!(l.cursor, (1, 0));
        assert_eq!(l.visual_rows(), 2);
    }

    #[test]
    fn cursor_with_wide_chars() {
        let mut e = ed("世界x");
        e.left();
        assert_eq!(e.layout(80).cursor, (0, 4));
    }

    #[test]
    fn up_down_keep_goal_column() {
        let mut e = ed("long first line\nab\nthird line here");
        e.set_width(80);
        assert!(e.up());
        assert_eq!(&e.text()[e.cursor()..], "\nthird line here");
        assert!(e.up());
        assert_eq!(&e.text()[e.cursor()..], "\nab\nthird line here");
        assert!(!e.up());
        assert!(e.down());
        assert!(e.down());
        assert_eq!(e.cursor(), e.text().len());
        assert!(!e.down());
    }

    #[test]
    fn up_down_through_soft_wraps() {
        let mut e = ed("aaaa bbbb cccc");
        e.set_width(5);
        assert_eq!(e.layout(5).rows.len(), 3);
        assert!(e.up());
        assert!(e.up());
        assert!(!e.up());
        assert!(e.on_first_row());
    }

    #[test]
    fn big_paste_collapses_and_expands() {
        let big: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let mut e = ed("see: ");
        assert!(e.paste(&big));
        assert!(e.text().contains("[Pasted 30 lines]"));
        e.insert_str(" thanks");
        let x = e.expanded();
        assert!(x.starts_with("see: line 0\n"));
        assert!(x.ends_with("line 29\n thanks"));
        assert!(e.paste(&big));
        assert!(e.text().contains("[Pasted 30 lines #2]"));
        assert_eq!(e.pastes().len(), 2);
    }

    #[test]
    fn chips_are_atomic() {
        let big: String = (0..25).map(|i| format!("{i}\n")).collect();
        let mut e = ed("x ");
        e.paste(&big);
        e.insert_str(" y");
        e.left();
        e.left();
        e.left();
        assert_eq!(e.cursor(), 2, "left jumps over the whole chip");
        e.right();
        assert_eq!(&e.text()[e.cursor()..], " y");
        e.backspace();
        assert_eq!(e.text(), "x  y");
        assert!(e.pastes().is_empty());
    }

    #[test]
    fn chip_survives_wrap_without_breaking() {
        let big: String = (0..25).map(|i| format!("{i}\n")).collect();
        let mut e = ed("aaaaaaaaaa ");
        e.paste(&big);
        let l = e.layout(20);
        let ranges = e.label_ranges();
        let (s, en) = ranges[0];
        for r in &l.rows {
            assert!(!(r.start > s && r.start < en), "chip broken across rows: {:?}", l.rows);
        }
    }

    #[test]
    fn long_single_line_paste_collapses_by_chars() {
        let mut e = Editor::new();
        assert!(e.paste(&"x".repeat(5000)));
        assert!(e.text().starts_with("[Pasted 5000 chars]"));
        assert_eq!(e.expanded().len(), 5000);
    }

    #[test]
    fn small_paste_is_inserted_with_crlf_normalized() {
        let mut e = Editor::new();
        assert!(!e.paste("a\r\nb"));
        assert_eq!(e.text(), "a\nb");
    }

    #[test]
    fn retract_chars_takes_last_typed() {
        let mut e = ed("hi ab");
        assert_eq!(e.retract_chars(2), "ab");
        assert_eq!(e.text(), "hi ");
        assert_eq!(e.retract_chars(10), "hi ");
        assert!(e.is_empty());
    }

    #[test]
    fn token_before_cursor() {
        let e = ed("look at @src/ma");
        assert_eq!(e.token_before_cursor(), (8, "@src/ma"));
        let e = ed("/mod");
        assert_eq!(e.token_before_cursor(), (0, "/mod"));
        let e = ed("a\n@x");
        assert_eq!(e.token_before_cursor(), (2, "@x"));
        let e = ed("é @ü");
        assert_eq!(e.token_before_cursor().1, "@ü");
    }

    #[test]
    fn empty_buffer_layout() {
        let e = Editor::new();
        let l = e.layout(10);
        assert_eq!(l.rows.len(), 1);
        assert_eq!(l.cursor, (0, 0));
        let e = ed("a\n");
        let l = e.layout(10);
        assert_eq!(l.rows.len(), 2);
        assert_eq!(l.cursor, (1, 0));
    }

    #[test]
    fn huge_buffer_layout_is_linear() {
        let e = ed(&"word ".repeat(20_000));
        let t = std::time::Instant::now();
        let l = e.layout(80);
        assert!(l.rows.len() > 1000);
        assert!(t.elapsed().as_secs() < 2);
    }
}
