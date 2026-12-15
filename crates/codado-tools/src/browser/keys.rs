//! Keys as the DevTools protocol's `Input.dispatchKeyEvent` takes them: chords (`"ctrl+a"`,
//! `"shift+tab"`, `"enter"`), several separated by spaces, and typed text one character at a time.

use serde_json::{Value, json};

/// CDP modifier bits.
const ALT: i64 = 1;
const CTRL: i64 = 2;
const META: i64 = 4;
const SHIFT: i64 = 8;

/// One key: what `dispatchKeyEvent` needs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Key {
    pub key: String,
    pub code: String,
    pub vk: i64,
    /// What it types (Enter types `\r`), if anything.
    pub text: Option<String>,
}

fn named(name: &str) -> Option<Key> {
    let k = |key: &str, code: &str, vk: i64, text: Option<&str>| Some(Key { key: key.into(), code: code.into(), vk, text: text.map(str::to_owned) });
    match name {
        "enter" | "return" => k("Enter", "Enter", 13, Some("\r")),
        "tab" => k("Tab", "Tab", 9, None),
        "space" | "spacebar" => k(" ", "Space", 32, Some(" ")),
        "backspace" | "back" => k("Backspace", "Backspace", 8, None),
        "delete" | "del" => k("Delete", "Delete", 46, None),
        "escape" | "esc" => k("Escape", "Escape", 27, None),
        "up" | "arrowup" => k("ArrowUp", "ArrowUp", 38, None),
        "down" | "arrowdown" => k("ArrowDown", "ArrowDown", 40, None),
        "left" | "arrowleft" => k("ArrowLeft", "ArrowLeft", 37, None),
        "right" | "arrowright" => k("ArrowRight", "ArrowRight", 39, None),
        "home" => k("Home", "Home", 36, None),
        "end" => k("End", "End", 35, None),
        "pageup" | "pgup" => k("PageUp", "PageUp", 33, None),
        "pagedown" | "pgdn" => k("PageDown", "PageDown", 34, None),
        "insert" | "ins" => k("Insert", "Insert", 45, None),
        _ => {
            if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<i64>().ok())
                && (1..=12).contains(&n)
            {
                let f = format!("F{n}");
                return Some(Key { key: f.clone(), code: f, vk: 111 + n, text: None });
            }
            None
        }
    }
}

/// A printable character as a key press (US layout codes where they exist).
pub(crate) fn char_key(c: char) -> Key {
    let (code, vk) = match c {
        'a'..='z' => (format!("Key{}", c.to_ascii_uppercase()), c.to_ascii_uppercase() as i64),
        'A'..='Z' => (format!("Key{c}"), c as i64),
        '0'..='9' => (format!("Digit{c}"), c as i64),
        ' ' => ("Space".into(), 32),
        '-' => ("Minus".into(), 189),
        '=' => ("Equal".into(), 187),
        ',' => ("Comma".into(), 188),
        '.' => ("Period".into(), 190),
        '/' => ("Slash".into(), 191),
        ';' => ("Semicolon".into(), 186),
        '\'' => ("Quote".into(), 222),
        '[' => ("BracketLeft".into(), 219),
        ']' => ("BracketRight".into(), 221),
        '\\' => ("Backslash".into(), 220),
        '`' => ("Backquote".into(), 192),
        _ => (String::new(), 0),
    };
    Key { key: c.to_string(), code, vk, text: Some(c.to_string()) }
}

/// One chord: modifiers and a key.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Chord {
    pub modifiers: i64,
    pub key: Key,
}

pub(crate) fn modifier_bits(names: &[String]) -> i64 {
    names.iter().fold(0, |m, n| {
        m | match n.as_str() {
            "alt" | "option" => ALT,
            "ctrl" | "control" => CTRL,
            "meta" | "cmd" | "command" | "win" | "super" => META,
            "shift" => SHIFT,
            _ => 0,
        }
    })
}

/// `"ctrl+a delete"` → two chords.
pub(crate) fn parse_chords(keys: &str) -> Result<Vec<Chord>, String> {
    let mut out = Vec::new();
    for part in keys.split_whitespace() {
        let pieces: Vec<&str> = part.split('+').filter(|p| !p.is_empty()).collect();
        // `ctrl++` means ctrl and the plus key.
        let (mods, last) = if part.ends_with("++") { (&pieces[..], "+") } else { pieces.split_last().map(|(l, m)| (m, *l)).ok_or_else(|| format!("Error: empty key in `{keys}`."))? };
        let modifiers = modifier_bits(&mods.iter().map(|m| m.to_ascii_lowercase()).collect::<Vec<_>>());
        let lower = last.to_ascii_lowercase();
        let key = match named(&lower) {
            Some(k) => k,
            None if last.chars().count() == 1 => {
                let c = last.chars().next().unwrap_or(' ');
                // With ctrl/alt/meta the key names the letter; shift makes it upper case.
                let c = if modifiers & SHIFT != 0 { c.to_ascii_uppercase() } else { c };
                char_key(c)
            }
            None if ["ctrl", "control", "alt", "shift", "meta", "cmd"].contains(&lower.as_str()) => {
                return Err(format!("Error: `{part}` has no key after its modifiers."));
            }
            None => return Err(format!("Error: unknown key `{last}` (use names like enter, tab, escape, backspace, delete, up, down, pageup, f5, or one character).")),
        };
        out.push(Chord { modifiers, key });
    }
    if out.is_empty() {
        return Err("Error: no keys given.".into());
    }
    Ok(out)
}

/// The `Input.dispatchKeyEvent` calls for one press of a chord: down (with text unless a
/// command modifier is held), up.
pub(crate) fn press_events(chord: &Chord) -> [Value; 2] {
    let k = &chord.key;
    let command = chord.modifiers & (CTRL | ALT | META) != 0;
    let mut down = json!({
        "type": if k.text.is_some() && !command { "keyDown" } else { "rawKeyDown" },
        "modifiers": chord.modifiers,
        "key": k.key,
        "code": k.code,
        "windowsVirtualKeyCode": k.vk,
        "nativeVirtualKeyCode": k.vk,
    });
    if let Some(t) = &k.text
        && !command
    {
        down["text"] = json!(t);
        down["unmodifiedText"] = json!(t);
    }
    let up = json!({
        "type": "keyUp",
        "modifiers": chord.modifiers,
        "key": k.key,
        "code": k.code,
        "windowsVirtualKeyCode": k.vk,
        "nativeVirtualKeyCode": k.vk,
    });
    [down, up]
}

/// Whether a chord would type text into a field (Enter submits; Tab moves focus).
pub(crate) fn types_text(chord: &Chord) -> bool {
    chord.modifiers & (CTRL | ALT | META) == 0 && chord.key.text.as_deref().is_some_and(|t| t != "\r")
        || (chord.modifiers & CTRL != 0 && chord.key.key.eq_ignore_ascii_case("v"))
}

/// Whether a chord selects everything or copies or cuts what is selected (ctrl or cmd with a, c,
/// x or Insert; shift+Delete): kept off a page that shows a password codado typed.
pub(crate) fn selects_or_copies(chord: &Chord) -> bool {
    let k = chord.key.key.to_ascii_lowercase();
    (chord.modifiers & (CTRL | META) != 0 && matches!(k.as_str(), "a" | "c" | "x" | "insert")) || (chord.modifiers & SHIFT != 0 && k == "delete")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords() {
        let c = parse_chords("ctrl+a Delete shift+Tab enter F5 ctrl++").unwrap();
        assert_eq!(c[0].modifiers, CTRL);
        assert_eq!(c[0].key.code, "KeyA");
        assert_eq!(c[1].key.key, "Delete");
        assert_eq!(c[2].modifiers, SHIFT);
        assert_eq!(c[2].key.key, "Tab");
        assert_eq!(c[3].key.text.as_deref(), Some("\r"));
        assert_eq!(c[4].key.vk, 116);
        assert_eq!(c[5].key.key, "+");
        assert!(parse_chords("ctrl+").is_err());
        assert!(parse_chords("hyper").is_err());
        let [down, up] = press_events(&c[0]);
        assert_eq!(down["type"], "rawKeyDown");
        assert!(down.get("text").is_none(), "ctrl+a types nothing");
        assert_eq!(up["type"], "keyUp");
        let [down, _] = press_events(&parse_chords("x").unwrap()[0]);
        assert_eq!((down["type"].as_str(), down["text"].as_str()), (Some("keyDown"), Some("x")));
        assert!(types_text(&parse_chords("x").unwrap()[0]));
        assert!(types_text(&parse_chords("ctrl+v").unwrap()[0]));
        assert!(!types_text(&parse_chords("enter").unwrap()[0]));
        assert!(!types_text(&parse_chords("ctrl+a").unwrap()[0]));
        for copying in ["ctrl+a", "ctrl+c", "ctrl+x", "meta+a", "cmd+c", "ctrl+Insert", "shift+Delete", "ctrl+shift+c"] {
            assert!(selects_or_copies(&parse_chords(copying).unwrap()[0]), "{copying}");
        }
        for not in ["a", "ctrl+v", "Delete", "shift+a", "alt+c"] {
            assert!(!selects_or_copies(&parse_chords(not).unwrap()[0]), "{not}");
        }
    }
}
