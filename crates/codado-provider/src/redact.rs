//! Keeping credentials and terminal control characters out of provider text.
//!
//! Provider text ends up in notices, in the session database and in logs. Two kinds of text
//! need care: URLs (a `base_url` can carry a user name, a password or a query token) and text
//! that came from the remote server (an error body can echo the request's credentials, and can
//! carry terminal control sequences that act on whoever reads it).

use reqwest::header::HeaderMap;

/// Shortest credential that is masked in server text. Shorter values would also match ordinary
/// words and make the message unreadable; real keys are far longer.
const MIN_MASKED_SECRET: usize = 8;

/// `raw` with everything that may carry a credential removed: the user info is masked
/// (`***@`), and the query and fragment are cut (`?…`). What stays is the scheme, host, port and
/// path, which is what tells a person where a request went.
///
/// Purely lexical, so it also works on text that is not a valid URL (an invalid `base_url` is
/// reported through it), and it never fails.
///
/// ```
/// use codado_provider::redact_url;
/// assert_eq!(redact_url("https://user:pw@host:8443/v1?key=abc#frag"), "https://***@host:8443/v1?…");
/// assert_eq!(redact_url("http://127.0.0.1:11434/v1"), "http://127.0.0.1:11434/v1");
/// ```
pub fn redact_url(raw: &str) -> String {
    let raw = raw.trim();
    let (base, elided) = match raw.find(['?', '#']) {
        Some(i) => (&raw[..i], true),
        None => (raw, false),
    };
    let (scheme, rest) = match base.split_once("://") {
        Some((scheme, rest)) => (Some(scheme), rest),
        None => (None, base),
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (masked, host) = match authority.rsplit_once('@') {
        Some((_, host)) => ("***@", host),
        None => ("", authority),
    };
    let mut out = String::with_capacity(raw.len());
    if let Some(scheme) = scheme {
        out.push_str(scheme);
        out.push_str("://");
    }
    out.push_str(masked);
    out.push_str(host);
    out.push_str(path);
    if elided {
        out.push_str("?…");
    }
    out
}

/// The credentials a request carries: every header value marked sensitive, with a `Bearer `
/// prefix taken off, so text that echoes just the key is recognised too.
pub(crate) fn credentials_in(headers: &HeaderMap) -> Vec<String> {
    headers
        .values()
        .filter(|v| v.is_sensitive())
        .filter_map(|v| v.to_str().ok())
        .map(|v| v.strip_prefix("Bearer ").unwrap_or(v).trim().to_owned())
        .filter(|v| v.len() >= MIN_MASKED_SECRET)
        .collect()
}

/// Whether a header carries a credential by its name, so its value is marked sensitive: it is
/// then redacted from `Debug` output and never indexed by HTTP/2 header compression.
pub(crate) fn is_credential_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["auth", "key", "token", "secret", "password", "passwd", "credential", "cookie", "session"]
        .iter()
        .any(|part| name.contains(part))
}

/// Text received from a server, made safe to show, store and log: every secret in `secrets`
/// is masked (a gateway may echo the request headers back in an error body) and control
/// characters are written as visible escapes (`\x1b`) instead of acting on a terminal. Newline
/// and tab stay.
pub(crate) fn scrub_remote_text(text: &str, secrets: &[String]) -> String {
    let mut text = std::borrow::Cow::Borrowed(text);
    for secret in secrets {
        if text.contains(secret.as_str()) {
            text = std::borrow::Cow::Owned(text.replace(secret.as_str(), "<redacted>"));
        }
    }
    escape_controls(&text)
}

/// Control characters, bidirectional controls and line separators as visible escapes.
fn escape_controls(text: &str) -> String {
    use std::fmt::Write as _;
    let hostile = |c: char| {
        (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
            || matches!(c, '\u{2028}' | '\u{2029}')
    };
    if !text.chars().any(hostile) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len() + 16);
    for c in text.chars() {
        if !hostile(c) {
            out.push(c);
        } else if u32::from(c) < 0x80 {
            // Writing to a `String` cannot fail.
            let _ = write!(out, "\\x{:02x}", u32::from(c));
        } else {
            let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn urls_lose_user_info_query_and_fragment() {
        assert_eq!(redact_url("https://user:pw@host:8443/v1?key=abc#frag"), "https://***@host:8443/v1?…");
        assert_eq!(redact_url("https://tok@gateway.example/v1"), "https://***@gateway.example/v1");
        assert_eq!(redact_url("http://127.0.0.1:11434/v1?token=s3cr3t"), "http://127.0.0.1:11434/v1?…");
        assert_eq!(redact_url("https://host/v1#frag"), "https://host/v1?…");
        assert_eq!(redact_url("https://api.deepseek.com"), "https://api.deepseek.com");
        assert_eq!(redact_url("  http://[::1]:8080/a/b/  "), "http://[::1]:8080/a/b/");
    }

    #[test]
    fn text_that_is_not_a_url_is_redacted_too() {
        let shown = redact_url("user:pass@host/v1?x=1");
        assert!(!shown.contains("pass") && !shown.contains("x=1"), "{shown}");
        let shown = redact_url("not a url?secret=1");
        assert!(!shown.contains("secret"), "{shown}");
        // An `@` in the path or query is not user info.
        assert_eq!(redact_url("https://host/a@b"), "https://host/a@b");
        assert_eq!(redact_url(""), "");
    }

    #[test]
    fn credentials_are_the_sensitive_header_values_without_the_bearer_prefix() {
        let mut headers = HeaderMap::new();
        let mut auth = HeaderValue::from_static("Bearer sk-live-0123456789");
        auth.set_sensitive(true);
        headers.insert("authorization", auth);
        let mut short = HeaderValue::from_static("abc");
        short.set_sensitive(true);
        headers.insert("x-short", short);
        headers.insert("x-public", HeaderValue::from_static("not-a-secret-value"));
        assert_eq!(credentials_in(&headers), vec!["sk-live-0123456789".to_owned()]);
    }

    #[test]
    fn credential_headers_are_recognised_by_name() {
        for name in
            ["Authorization", "Proxy-Authorization", "X-API-Key", "api-key", "X-Auth-Token", "Cookie", "x-secret"]
        {
            assert!(is_credential_header(name), "{name}");
        }
        for name in ["HTTP-Referer", "X-Title", "Accept", "User-Agent", "OpenAI-Organization"] {
            assert!(!is_credential_header(name), "{name}");
        }
    }

    #[test]
    fn remote_text_loses_secrets_and_control_characters() {
        let secrets = vec!["sk-live-0123456789".to_owned()];
        let out =
            scrub_remote_text("bad key sk-live-0123456789 \u{1b}[31mred\u{1b}[0m\u{7}\r\nnext\tline\u{9b}", &secrets);
        assert_eq!(out, "bad key <redacted> \\x1b[31mred\\x1b[0m\\x07\\x0d\nnext\tline\\u{9b}");
        assert_eq!(scrub_remote_text("plain: é 日本 ✓", &secrets), "plain: é 日本 ✓");
        assert_eq!(scrub_remote_text("a\u{202e}b", &[]), "a\\u{202e}b");
    }
}
