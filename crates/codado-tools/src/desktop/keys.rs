//! Key chords as models write them: `ctrl+s`, `Return`, `ctrl+shift+Page_Down`, `alt+f4`, a
//! space-separated sequence (`ctrl+a Delete`), in xdotool, Windows or browser spellings.

/// A key without a character of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Named {
    Ctrl,
    Shift,
    Alt,
    Win,
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    Space,
    F(u8),
    CapsLock,
    NumLock,
    ScrollLock,
    PrintScreen,
    Pause,
    /// The context-menu key.
    Menu,
}

impl Named {
    pub fn is_modifier(self) -> bool {
        matches!(self, Named::Ctrl | Named::Shift | Named::Alt | Named::Win)
    }

    pub fn label(self) -> String {
        match self {
            Named::Ctrl => "ctrl".into(),
            Named::Shift => "shift".into(),
            Named::Alt => "alt".into(),
            Named::Win => "win".into(),
            Named::Enter => "enter".into(),
            Named::Tab => "tab".into(),
            Named::Escape => "esc".into(),
            Named::Backspace => "backspace".into(),
            Named::Delete => "delete".into(),
            Named::Insert => "insert".into(),
            Named::Home => "home".into(),
            Named::End => "end".into(),
            Named::PageUp => "pageup".into(),
            Named::PageDown => "pagedown".into(),
            Named::Up => "up".into(),
            Named::Down => "down".into(),
            Named::Left => "left".into(),
            Named::Right => "right".into(),
            Named::Space => "space".into(),
            Named::F(n) => format!("f{n}"),
            Named::CapsLock => "capslock".into(),
            Named::NumLock => "numlock".into(),
            Named::ScrollLock => "scrolllock".into(),
            Named::PrintScreen => "printscreen".into(),
            Named::Pause => "pause".into(),
            Named::Menu => "menu".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Named(Named),
    /// A character key, lower case for letters (`s` in `ctrl+s`).
    Char(char),
}

impl Key {
    pub fn label(self) -> String {
        match self {
            Key::Named(n) => n.label(),
            Key::Char(c) => c.to_string(),
        }
    }
}

/// Modifiers held while `key` is pressed. A modifier pressed alone (`alt`) has no `key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    pub mods: Vec<Named>,
    pub key: Option<Key>,
}

impl Chord {
    pub fn has(&self, m: Named) -> bool {
        self.mods.contains(&m) || self.key == Some(Key::Named(m))
    }

    pub fn label(&self) -> String {
        let mut parts: Vec<String> = self.mods.iter().map(|m| m.label()).collect();
        if let Some(k) = self.key {
            parts.push(k.label());
        }
        parts.join("+")
    }

    /// Whether the chord acts outside the app that has focus, or hands the focus to another app:
    /// the Windows key (Start menu, Run, switching desktops), switching apps, closing the window
    /// (Alt+F4: the next window in line gets the keys), the Start menu, Task Manager, the secure
    /// attention sequence. Refused in every mode.
    pub fn is_system(&self) -> bool {
        let key = self.key;
        self.has(Named::Win)
            || (self.has(Named::Alt) && matches!(key, Some(Key::Named(Named::Tab | Named::Escape | Named::F(4)))))
            || (self.has(Named::Ctrl) && key == Some(Key::Named(Named::Escape)))
            || (self.has(Named::Ctrl) && self.has(Named::Alt) && key == Some(Key::Named(Named::Delete)))
    }

    /// Whether the chord can put characters into a text field (typing or pasting): refused in a
    /// password field. Navigation keys, Enter, Escape and Backspace are not.
    pub fn enters_text(&self) -> bool {
        match self.key {
            Some(Key::Char(_)) => true,
            Some(Key::Named(Named::Space)) => true,
            Some(Key::Named(Named::Insert)) => self.has(Named::Shift),
            _ => false,
        }
    }
}

fn named(word: &str) -> Option<Named> {
    let w: String = word.chars().filter(|c| !matches!(c, '_' | '-' | ' ')).collect::<String>().to_ascii_lowercase();
    Some(match w.as_str() {
        "ctrl" | "control" | "ctl" | "lctrl" | "rctrl" | "controll" | "controlr" | "leftctrl" | "rightctrl" => Named::Ctrl,
        "shift" | "lshift" | "rshift" | "shiftl" | "shiftr" | "leftshift" | "rightshift" => Named::Shift,
        "alt" | "lalt" | "ralt" | "altl" | "altr" | "option" | "opt" | "altgr" | "menukey" => Named::Alt,
        "win" | "windows" | "super" | "superl" | "superr" | "meta" | "metal" | "cmd" | "command" | "lwin" | "rwin" | "os" => Named::Win,
        "enter" | "return" | "kpenter" | "ret" | "newline" => Named::Enter,
        "tab" => Named::Tab,
        "esc" | "escape" => Named::Escape,
        "backspace" | "back" | "bksp" | "bs" => Named::Backspace,
        "delete" | "del" | "kpdelete" => Named::Delete,
        "insert" | "ins" => Named::Insert,
        "home" | "kphome" => Named::Home,
        "end" | "kpend" => Named::End,
        "pageup" | "pgup" | "prior" | "kpprior" => Named::PageUp,
        "pagedown" | "pgdn" | "pgdown" | "next" | "kpnext" => Named::PageDown,
        "up" | "arrowup" | "uparrow" | "kpup" => Named::Up,
        "down" | "arrowdown" | "downarrow" | "kpdown" => Named::Down,
        "left" | "arrowleft" | "leftarrow" | "kpleft" => Named::Left,
        "right" | "arrowright" | "rightarrow" | "kpright" => Named::Right,
        "space" | "spacebar" | "spc" => Named::Space,
        "capslock" | "caps" => Named::CapsLock,
        "numlock" => Named::NumLock,
        "scrolllock" => Named::ScrollLock,
        "printscreen" | "print" | "prtsc" | "prtscn" | "snapshot" => Named::PrintScreen,
        "pause" | "break" => Named::Pause,
        "menu" | "apps" | "contextmenu" | "application" => Named::Menu,
        f if f.len() >= 2 && f.starts_with('f') && f[1..].chars().all(|c| c.is_ascii_digit()) => {
            let n: u8 = f[1..].parse().ok()?;
            if (1..=24).contains(&n) { Named::F(n) } else { return None }
        }
        _ => return None,
    })
}

fn char_word(word: &str) -> Option<char> {
    let mut chars = word.chars();
    if let (Some(c), None) = (chars.next(), chars.clone().next()) {
        if c.is_control() || c.is_whitespace() {
            return None;
        }
        return Some(c.to_lowercase().next().unwrap_or(c));
    }
    let w = word.to_ascii_lowercase();
    Some(match w.as_str() {
        "plus" => '+',
        "minus" | "hyphen" | "dash" => '-',
        "equal" | "equals" => '=',
        "comma" => ',',
        "period" | "dot" => '.',
        "slash" => '/',
        "backslash" => '\\',
        "semicolon" => ';',
        "apostrophe" | "quote" => '\'',
        "grave" | "backtick" => '`',
        "bracketleft" | "leftbracket" => '[',
        "bracketright" | "rightbracket" => ']',
        _ => return None,
    })
}

/// Splits one chord on `+`, keeping a literal `+` key (`ctrl++`, `+`).
fn chord_parts(chord: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = chord.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '+' && !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        } else if c == '+' {
            // A `+` that starts a part is the key itself (`ctrl++`, or `+` alone).
            cur.push('+');
            parts.push(std::mem::take(&mut cur));
            // Skip the separator that may follow it.
            if i + 1 < chars.len() && chars[i + 1] == '+' {
                i += 1;
            }
        } else {
            cur.push(c);
        }
        i += 1;
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

/// Parses a key sequence: chords separated by spaces, keys of a chord joined by `+`.
pub fn parse_keys(text: &str) -> Result<Vec<Chord>, String> {
    let mut out = Vec::new();
    for chord in text.split_whitespace() {
        let parts = chord_parts(chord);
        if parts.is_empty() {
            continue;
        }
        let mut mods: Vec<Named> = Vec::new();
        let mut key: Option<Key> = None;
        for (i, p) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            let k = match named(p) {
                Some(n) => Key::Named(n),
                None => match char_word(p) {
                    Some(c) => Key::Char(c),
                    None => return Err(format!("unknown key `{p}` in `{chord}` (use names like ctrl, shift, alt, enter, tab, esc, f5, pageup, or a single character)")),
                },
            };
            match k {
                Key::Named(n) if n.is_modifier() && !last => {
                    if !mods.contains(&n) {
                        mods.push(n);
                    }
                }
                _ if !last => return Err(format!("`{p}` in `{chord}` is not a modifier; only the last key of a chord may be another key")),
                k => key = Some(k),
            }
        }
        // `ctrl` alone: a modifier pressed and released.
        if let Some(Key::Named(n)) = key
            && n.is_modifier()
            && mods.is_empty()
        {
            out.push(Chord { mods: vec![], key: Some(Key::Named(n)) });
            continue;
        }
        out.push(Chord { mods, key });
    }
    if out.is_empty() {
        return Err("no keys given (example: \"ctrl+s\" or \"enter\")".to_owned());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(s: &str) -> Chord {
        let v = parse_keys(s).unwrap();
        assert_eq!(v.len(), 1, "{s}");
        v.into_iter().next().unwrap()
    }

    #[test]
    fn parses_common_spellings() {
        assert_eq!(one("ctrl+s"), Chord { mods: vec![Named::Ctrl], key: Some(Key::Char('s')) });
        assert_eq!(one("Ctrl+Shift+S"), Chord { mods: vec![Named::Ctrl, Named::Shift], key: Some(Key::Char('s')) });
        assert_eq!(one("Return").key, Some(Key::Named(Named::Enter)));
        assert_eq!(one("Page_Down").key, Some(Key::Named(Named::PageDown)));
        assert_eq!(one("super+e").mods, vec![Named::Win]);
        assert_eq!(one("alt+F4").key, Some(Key::Named(Named::F(4))));
        assert_eq!(one("ctrl++").key, Some(Key::Char('+')));
        assert_eq!(one("+").key, Some(Key::Char('+')));
        assert_eq!(one("ctrl+plus").key, Some(Key::Char('+')));
        assert_eq!(one("ctrl+minus").key, Some(Key::Char('-')));
        assert_eq!(one("alt").key, Some(Key::Named(Named::Alt)));
        assert_eq!(one("BackSpace").key, Some(Key::Named(Named::Backspace)));
        let seq = parse_keys("ctrl+a Delete").unwrap();
        assert_eq!(seq.len(), 2);
        assert_eq!(seq[1].key, Some(Key::Named(Named::Delete)));
        assert_eq!(one("ctrl+shift+s").label(), "ctrl+shift+s");
    }

    #[test]
    fn rejects_unknown_and_misplaced_keys() {
        assert!(parse_keys("ctrl+banana").is_err());
        assert!(parse_keys("s+ctrl").is_err());
        assert!(parse_keys("  ").is_err());
        assert!(parse_keys("f25").is_err());
    }

    #[test]
    fn system_and_text_chords() {
        for s in ["win+r", "super", "alt+tab", "ctrl+esc", "alt+esc", "ctrl+shift+esc", "ctrl+alt+delete", "alt+f4", "ctrl+alt+f4"] {
            assert!(one(s).is_system(), "{s}");
        }
        for s in ["f4", "ctrl+f4", "ctrl+s", "enter", "ctrl+tab", "alt"] {
            assert!(!one(s).is_system(), "{s}");
        }
        for s in ["a", "ctrl+v", "shift+insert", "space", "1"] {
            assert!(one(s).enters_text(), "{s}");
        }
        for s in ["tab", "shift+tab", "enter", "esc", "backspace", "left", "f5"] {
            assert!(!one(s).enters_text(), "{s}");
        }
    }
}
