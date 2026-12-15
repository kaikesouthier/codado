//! Passwords codado typed into pages (saved logins, generated ones): kept per session, shared by
//! all of its tabs (a popup that echoes one is the same session's), and taken out of everything
//! the model is shown, in the forms a page or codado's own formatting turns them into: quotes
//! swapped, white space collapsed, percent- or form-encoded, JSON- or HTML-escaped, or cut short
//! with "…" after at least [`PREFIX`] characters.

use std::sync::{Arc, Mutex};

/// What a secret is shown as.
pub(crate) const MASK: &str = "••••••••";
/// The shortest start of a secret that is still taken out where a text was cut short after it.
const PREFIX: usize = 8;

/// The session's secrets (cheap to clone: every tab holds the same list).
#[derive(Clone, Debug, Default)]
pub(crate) struct Secrets(Arc<Mutex<Vec<String>>>);

impl Secrets {
    fn list(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn add(&self, secret: &str) {
        let mut l = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if secret.chars().count() >= 4 && !l.iter().any(|s| s == secret) {
            l.push(secret.to_owned());
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// `text` with every secret, in any of its forms, masked.
    pub(crate) fn redact(&self, text: &str) -> String {
        redact(text, &self.list())
    }

    /// Whether `text` holds a secret in one of its whole forms.
    pub(crate) fn found_in(&self, text: &str) -> bool {
        self.list().iter().any(|s| forms(s).iter().any(|f| text.contains(f.as_str())))
    }
}

/// `encodeURIComponent` (`unreserved`: what stays as it is), upper- or lower-case hex.
fn percent(s: &str, unreserved: &str, lower: bool) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || unreserved.as_bytes().contains(&b) {
            out.push(char::from(b));
        } else if lower {
            out.push_str(&format!("%{b:02x}"));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The forms a secret may show up in, longest first.
pub(crate) fn forms(secret: &str) -> Vec<String> {
    let collapsed = secret.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut v: Vec<String> = Vec::new();
    for base in [secret.to_owned(), collapsed, secret.trim().to_owned()] {
        v.push(base.replace('"', "'"));
        v.push(base.replace('\'', "\""));
        v.push(base);
    }
    for lower in [false, true] {
        // encodeURIComponent, and the strict form of RFC 3986.
        v.push(percent(secret, "-_.!~*'()", lower));
        v.push(percent(secret, "-_.~", lower));
    }
    v.push(url::form_urlencoded::byte_serialize(secret.as_bytes()).collect());
    if let Ok(json) = serde_json::to_string(secret) {
        v.push(json[1..json.len() - 1].to_owned());
    }
    v.push(secret.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;"));
    v.retain(|f| f.chars().count() >= 4);
    v.sort_by_key(|f| std::cmp::Reverse(f.len()));
    v.dedup();
    v
}

/// `text` with every one of `secrets` masked, in each of its [`forms`], and their starts of at
/// least [`PREFIX`] characters where the text was cut short after them ("…", or its end).
pub(crate) fn redact(text: &str, secrets: &[String]) -> String {
    let mut t = text.to_owned();
    for s in secrets.iter().filter(|s| s.chars().count() >= 4) {
        let fs = forms(s);
        for f in &fs {
            if t.contains(f.as_str()) {
                t = t.replace(f.as_str(), MASK);
            }
        }
        for f in &fs {
            let chars: Vec<char> = f.chars().collect();
            for n in (PREFIX..chars.len()).rev() {
                let start: String = chars[..n].iter().collect();
                let cut = format!("{start}…");
                if t.contains(&cut) {
                    t = t.replace(&cut, &format!("{MASK}…"));
                }
                if t.ends_with(&start) {
                    t.truncate(t.len() - start.len());
                    t.push_str(MASK);
                }
            }
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_is_masked() {
        let secrets = Secrets::default();
        secrets.add("pw");
        assert!(secrets.is_empty(), "too short to be told apart from text");
        let generated = "aB3!#%+=?@x y\"z'";
        secrets.add(generated);
        let other = Secrets(secrets.0.clone());
        assert!(!other.is_empty(), "every tab of the session holds the same list");
        let shown = [
            generated.to_owned(),
            generated.replace('"', "'"),
            "aB3!#%+=?@x y'z'".to_owned(),
            url::form_urlencoded::byte_serialize(generated.as_bytes()).collect::<String>(),
            "aB3!%23%25%2B%3D%3F%40x%20y%22z'".to_owned(),
            "aB3%21%23%25%2b%3d%3f%40x%20y%22z%27".to_owned(),
            serde_json::to_string(generated).unwrap(),
            "aB3!#%+=?@x y&quot;z&#39;".to_owned(),
        ];
        for s in &shown {
            let text = format!("before {s} after");
            let out = other.redact(&text);
            assert!(out.contains(MASK) && !out.contains("aB3"), "{s}: {out}");
            assert!(other.found_in(&text), "{s}");
        }
        // White space collapsed, and a value cut short after its first characters.
        let spaced = Secrets::default();
        spaced.add("correct  horse\tbattery staple 42");
        assert_eq!(spaced.redact("pw=\"correct horse battery staple 42\""), format!("pw=\"{MASK}\""));
        assert_eq!(spaced.redact("value=\"correct horse b…\" next"), format!("value=\"{MASK}…\" next"));
        assert_eq!(spaced.redact("ends with correct horse"), format!("ends with {MASK}"));
        assert_eq!(spaced.redact("correct horse is a phrase"), "correct horse is a phrase", "a start inside a text is left alone");
        assert!(!spaced.found_in("nothing here"));
    }
}
