//! `webfetch` tool: GET an http(s) URL and return readable text.
//!
//! The tool sends a model-chosen URL to the network, so it is gated twice: the permission layer
//! asks before the first fetch from each host (see [`crate::NetworkTarget`]), and this module
//! refuses destinations that are not on the public internet (see [`crate::netguard`]) on the
//! first URL, on every address a name resolves to, and on every redirect hop. A redirect to
//! another host is not followed: it is handed back to the model, which has to ask for it again
//! (and so go through the permission prompt for the new host).

use crate::args::{normalize_args, parse_args};
use crate::netguard::{GuardResolver, HostAllow, same_server, validate_url};
use crate::text::char_boundary;
use crate::{NetworkTarget, PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use codado_core::config::WebfetchConfig;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::error::Error as _;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

pub struct WebFetchTool;

#[derive(Deserialize)]
struct FetchArgs {
    url: String,
    #[serde(default)]
    max_chars: Option<i64>,
}

const ALIASES: &[(&str, &str)] = &[("uri", "url"), ("link", "url"), ("href", "url"), ("limit", "max_chars"), ("max_length", "max_chars")];

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
const DEFAULT_MAX_CHARS: usize = 20_000;
const LIMIT_MAX_CHARS: usize = 100_000;
const MAX_REDIRECTS: usize = 5;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "url": {"type": "string", "description": "http:// or https:// URL to fetch"},
            "max_chars": {"type": "integer", "minimum": 100, "maximum": 100000, "description": "Maximum characters of text to return (default 20000)"}
        },
        "required": ["url"],
        "additionalProperties": false
    })
}

/// One HTTP client per distinct policy (allowed private hosts, proxy use): building a client is
/// costly, and the policy rarely changes.
static CLIENTS: LazyLock<Mutex<HashMap<String, reqwest::Client>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn client_for(policy: &WebfetchConfig) -> Result<reqwest::Client, String> {
    let allow = HostAllow::from_config(&policy.allow_private_hosts);
    let key = format!("{}|{}", allow.key(), policy.use_system_proxy);
    if let Some(c) = CLIENTS.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok(c.clone());
    }
    let allow = Arc::new(allow);
    let for_redirects = allow.clone();
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("codado/{} (coding agent; webfetch)", codado_core::VERSION))
        .connect_timeout(Duration::from_secs(10))
        .timeout(TIMEOUT)
        // Names are resolved by us, and only vetted addresses are ever connected to.
        .dns_resolver(GuardResolver { allow })
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            if let Err(e) = validate_url(attempt.url(), &for_redirects) {
                return attempt.error(e);
            }
            match attempt.previous().last() {
                Some(from) if !same_server(from, attempt.url()) => attempt.stop(),
                _ => attempt.follow(),
            }
        }));
    if !policy.use_system_proxy {
        // A proxy resolves names and connects on its own, outside the address checks.
        builder = builder.no_proxy();
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    CLIENTS.lock().unwrap_or_else(|e| e.into_inner()).insert(key, client.clone());
    Ok(client)
}

/// The call's arguments as `run` reads them, or `None` when they are not valid.
fn parsed(input: &Value) -> Option<FetchArgs> {
    parse_args::<FetchArgs>("webfetch", input.clone(), &schema(), ALIASES).ok()
}

#[async_trait]
impl Tool for WebFetchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "webfetch".to_owned(),
            description: "Fetch a web page or file over http(s) with GET and return it as text: HTML is converted \
                to plain text (links become numbered references listed at the end), JSON and other text \
                formats are returned as-is. Returns at most max_chars characters (default 20000, max 100000). \
                30-second timeout, 5 MB download limit; binary content such as images or PDFs is refused. \
                Only public internet hosts can be fetched, and the user is asked before each new host."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let args = parsed(input)?;
        Some(normalize_url(&args.url).map_or(args.url, |u| u.to_string()))
    }

    /// The prompt shows the full normalized URL; what "allow always" remembers is the host.
    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let Some(args) = parsed(input) else { return crate::write::unreadable("Fetch", input) };
        let Some(target) = self.network_target(input, ctx) else {
            return PermissionInfo { title: format!("Fetch {}", args.url), detail: args.url, pattern: None };
        };
        let mut detail = target.url.clone();
        if let Some(why) = &target.always_ask {
            detail.push_str(&format!("\n({why})"));
        }
        if let Some(why) = &target.blocked {
            detail.push_str(&format!("\n({why})"));
        }
        let pattern = if target.always_ask.is_some() { None } else { Some(target.host) };
        PermissionInfo { title: format!("Fetch {}", target.url), detail, pattern }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let mut normalized = normalize_args::<FetchArgs>("webfetch", input, &schema(), ALIASES)?;
        let raw = normalized.get("url").and_then(Value::as_str).unwrap_or_default().to_owned();
        let url = normalize_url(&raw)?;
        // The prompt and the request use the URL as the URL parser reads it.
        normalized["url"] = Value::String(url.to_string());
        Ok(normalized)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    fn network_target(&self, input: &Value, ctx: &ToolCtx) -> Option<NetworkTarget> {
        let args = parsed(input)?;
        let url = normalize_url(&args.url).ok()?;
        let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
        let key = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.clone(),
        };
        let mut why = Vec::new();
        if url.query().is_some() {
            why.push("a query string");
        }
        if url.fragment().is_some() {
            why.push("a fragment");
        }
        if !url.username().is_empty() || url.password().is_some() {
            why.push("credentials");
        }
        if host.len() > 60 || host.split('.').any(|label| label.len() > 40) {
            why.push("an unusually long host name");
        }
        if path_carries_data(url.path()) {
            why.push("a long or encoded-looking path");
        }
        let always_ask = (!why.is_empty()).then(|| {
            format!("This URL has {}: data can leave inside it, so it is asked about every time.", why.join(", "))
        });
        let policy = &ctx.policy.webfetch;
        let blocked = if !policy.enabled {
            Some("webfetch is turned off in the configuration ([webfetch] enabled = false).".to_owned())
        } else {
            validate_url(&url, &HostAllow::from_config(&policy.allow_private_hosts)).err().map(|e| {
                e.trim_start_matches("Error: ").to_owned()
            })
        };
        Some(NetworkTarget { url: url.to_string(), host: key, always_ask, blocked })
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: FetchArgs = match parse_args("webfetch", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let url = match normalize_url(&args.url) {
            Ok(u) => u,
            Err(e) => return ToolOutput::error(e),
        };
        let policy = ctx.policy.webfetch.clone();
        if !policy.enabled {
            return ToolOutput::error(
                "Error: webfetch is turned off in the configuration ([webfetch] enabled = false).",
            );
        }
        // Checked before any connection: a refused destination is never contacted.
        if let Err(e) = validate_url(&url, &HostAllow::from_config(&policy.allow_private_hosts)) {
            return ToolOutput::error(e);
        }
        let max_chars = args.max_chars.map_or(DEFAULT_MAX_CHARS, |m| (m.max(100) as usize).min(LIMIT_MAX_CHARS));
        tokio::select! {
            out = fetch(url, max_chars, &policy) => out,
            _ = ctx.cancel.cancelled() => ToolOutput::error("Error: fetch cancelled."),
        }
    }
}

/// Whether a URL path (as the URL parser spells it) can carry data out the way a query string
/// can: a path over 200 characters, a segment over 64, or a segment of 32 or more that looks
/// encoded (hex, or base64-like: letters of both cases and digits mixed within words). Such a
/// URL is asked about every time, whatever host was approved.
fn path_carries_data(path: &str) -> bool {
    path.len() > 200 || path.split('/').any(|seg| seg.len() > 64 || looks_encoded(seg))
}

fn looks_encoded(seg: &str) -> bool {
    if seg.len() < 32 {
        return false;
    }
    if seg.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    if !seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'=' | b'-' | b'_' | b'%')) {
        return false;
    }
    let class = |b: u8| (b.is_ascii_uppercase(), b.is_ascii_lowercase(), b.is_ascii_digit());
    let (mut changes, mut chars) = (0, 0);
    for word in seg.split(['-', '_', '%', '+', '=']) {
        let b = word.as_bytes();
        // A capitalized word (`Article`) changes case once and says nothing.
        let start = usize::from(b.len() > 1 && b[0].is_ascii_uppercase() && b[1].is_ascii_lowercase());
        chars += b.len();
        changes += b[start..].windows(2).filter(|w| class(w[0]) != class(w[1])).count();
    }
    // Random base64 changes class at about two characters in three, random lower case and digits
    // at two in five; words, slugs and identifiers rarely at one in four.
    changes * 4 >= chars
}

fn normalize_url(raw: &str) -> Result<url::Url, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Error: `url` is empty.".to_owned());
    }
    let with_scheme = if raw.contains("://") { raw.to_owned() } else { format!("https://{raw}") };
    let url = url::Url::parse(&with_scheme).map_err(|e| format!("Error: invalid URL `{raw}`: {e}"))?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        other => Err(format!("Error: only http and https URLs can be fetched, not `{other}:`.")),
    }
}

async fn fetch(url: url::Url, max_chars: usize, policy: &WebfetchConfig) -> ToolOutput {
    let client = match client_for(policy) {
        Ok(c) => c,
        Err(e) => return ToolOutput::error(format!("Error: HTTP client unavailable: {e}")),
    };
    let request = client.get(url.clone()).header(
        reqwest::header::ACCEPT,
        "text/html,application/xhtml+xml,application/json;q=0.9,text/plain;q=0.9,*/*;q=0.5",
    );
    let mut resp = match request.send().await {
        Ok(r) => r,
        Err(e) => return ToolOutput::error(format!("Error: fetching {url} failed: {}", describe(&e))),
    };
    let status = resp.status();
    let final_url = resp.url().clone();
    if status.is_redirection()
        && let Some(location) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok())
    {
        // Only a redirect to another host gets here (same-server ones are followed): hand it back.
        let target = final_url.join(location).map_or_else(|_| location.to_owned(), |u| u.to_string());
        let target: String = target.chars().filter(|c| !c.is_control()).take(500).collect();
        return ToolOutput::ok(format!(
            "URL: {final_url}\nStatus: {status}\n\nThe server redirects to {target}, which is a different host, so \
             it was not followed. Call webfetch again with that URL if you still need it; the user will be asked \
             about the new host."
        ))
        .with_metadata(json!({"url": final_url.as_str(), "status": status.as_u16(), "redirect": target}));
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let mut body: Vec<u8> = Vec::new();
    let mut cut = false;
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                let room = MAX_BODY_BYTES - body.len();
                if chunk.len() > room {
                    body.extend_from_slice(&chunk[..room]);
                    cut = true;
                    break;
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) => {
                if body.is_empty() {
                    return ToolOutput::error(format!("Error: reading {url} failed: {}", describe(&e)));
                }
                cut = true;
                break;
            }
        }
    }
    let ct = content_type.clone();
    let converted = tokio::task::spawn_blocking(move || to_text(&ct, &body)).await;
    let (kind, text) = match converted {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return ToolOutput::error(e),
        Err(e) => return ToolOutput::error(format!("Error: converting the response failed: {e}")),
    };
    let total = text.chars().count();
    let mut out = format!("URL: {final_url}\nStatus: {}\nContent-Type: {}\n\n", status, if content_type.is_empty() { "(none)" } else { &content_type });
    let truncated = total > max_chars;
    if truncated {
        out.push_str(&text[..char_boundary(&text, max_chars)]);
        out.push_str(&format!(
            "\n\n[... truncated: showing the first {max_chars} of {total} characters; call again with a larger \
             max_chars (up to {LIMIT_MAX_CHARS}) to see more ...]"
        ));
    } else {
        out.push_str(&text);
    }
    if cut {
        out.push_str(&format!("\n[the download stopped at {} MB]", MAX_BODY_BYTES / (1024 * 1024)));
    }
    let mut result = ToolOutput::ok(out).with_metadata(json!({
        "url": final_url.as_str(),
        "status": status.as_u16(),
        "content_type": content_type,
        "kind": kind,
        "chars": total,
    }));
    result.truncated = truncated || cut;
    result.is_error = status.is_client_error() || status.is_server_error();
    result
}

/// What went wrong, for the model. A refusal by the destination policy (a redirect or a DNS answer
/// pointing at a private address) is reported as the policy's own message, not as a connection
/// failure.
fn describe(e: &reqwest::Error) -> String {
    let mut source = e.source();
    while let Some(s) = source {
        let text = s.to_string();
        if text.starts_with("Error: webfetch does not fetch") || text.starts_with("Error: URLs with a user name") {
            return text.trim_start_matches("Error: ").to_owned();
        }
        if e.is_redirect() && text.contains("too many redirects") {
            return "too many redirects".to_owned();
        }
        source = s.source();
    }
    if e.is_timeout() {
        format!("timed out after {} s", TIMEOUT.as_secs())
    } else if e.is_connect() {
        format!("could not connect ({e})")
    } else if e.is_redirect() {
        "a redirect was refused".to_owned()
    } else {
        e.to_string()
    }
}

fn mime_and_charset(content_type: &str) -> (String, Option<String>) {
    let mut parts = content_type.split(';');
    let mime = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let charset = parts.find_map(|p| {
        let (k, v) = p.split_once('=')?;
        (k.trim().eq_ignore_ascii_case("charset")).then(|| v.trim().trim_matches('"').to_ascii_lowercase())
    });
    (mime, charset)
}

fn looks_like_html(body: &[u8]) -> bool {
    let start: Vec<u8> = body.iter().skip_while(|b| b.is_ascii_whitespace()).take(256).map(u8::to_ascii_lowercase).collect();
    start.starts_with(b"<!doctype html") || start.starts_with(b"<html") || start.starts_with(b"<head")
}

fn meta_charset(body: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&body[..body.len().min(4096)]).to_ascii_lowercase();
    let i = head.find("charset=")?;
    let rest = head[i + 8..].trim_start_matches(['"', '\'']);
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')).unwrap_or(rest.len());
    (end > 0).then(|| rest[..end].to_owned())
}

fn decode(body: &[u8], charset: Option<&str>) -> String {
    let body = body.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(body);
    match charset {
        Some("iso-8859-1" | "latin1" | "latin-1" | "windows-1252" | "cp1252" | "us-ascii" | "ascii")
            if std::str::from_utf8(body).is_err() =>
        {
            body.iter().copied().map(crate::text::cp1252_char).collect()
        }
        _ => String::from_utf8_lossy(body).into_owned(),
    }
}

/// Above this element nesting depth, HTML is not given to html2text: its parser and renderer
/// slow down superlinearly with depth (minutes for a few hundred KB of nested `<div>`s, with no
/// way to stop the thread), while real pages stay far below it.
const MAX_HTML_DEPTH: usize = 1000;
/// Same, for the total work: the sum over start tags of the depth they open at.
const MAX_HTML_WORK: u64 = 20_000_000;

/// HTML elements that never have content.
fn is_void_element(name: &str) -> bool {
    const VOID: &[&str] = &[
        "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input", "keygen",
        "link", "meta", "param", "source", "track", "wbr",
    ];
    VOID.iter().any(|v| v.eq_ignore_ascii_case(name))
}

/// Elements whose end tag may be left out (the parser closes them implicitly), so their start
/// tags do not reliably add depth.
fn has_optional_end(name: &str) -> bool {
    const OPTIONAL: &[&str] = &[
        "p", "li", "dt", "dd", "option", "optgroup", "tr", "td", "th", "thead", "tbody", "tfoot", "colgroup",
        "caption", "rb", "rt", "rtc", "rp", "html", "head", "body",
    ];
    OPTIONAL.iter().any(|v| v.eq_ignore_ascii_case(name))
}

enum HtmlPiece<'a> {
    Text(&'a str),
    Tag { name: &'a str, end: bool, self_closing: bool },
}

/// Walks an HTML document in one linear pass, calling `f` for each text run and tag. Comments,
/// doctypes, processing instructions and the content of `script`/`style` are skipped.
fn scan_html<'a>(html: &'a str, mut f: impl FnMut(HtmlPiece<'a>)) {
    let b = html.as_bytes();
    let mut text_start = 0;
    let mut i = 0;
    while let Some(off) = memchr::memchr(b'<', &b[i..]) {
        let lt = i + off;
        let rest = &b[lt..];
        let is_comment = rest.starts_with(b"<!--");
        let is_decl = rest.len() > 1 && matches!(rest[1], b'!' | b'?');
        let end = rest.get(1) == Some(&b'/');
        let name_start = lt + 1 + usize::from(end);
        let is_tag = b.get(name_start).is_some_and(u8::is_ascii_alphabetic);
        if !(is_comment || is_decl || is_tag) {
            i = lt + 1; // a literal `<`
            continue;
        }
        if lt > text_start {
            f(HtmlPiece::Text(&html[text_start..lt]));
        }
        if is_comment {
            i = memchr::memmem::find(&b[lt + 4..], b"-->").map_or(b.len(), |p| lt + 4 + p + 3);
            text_start = i;
            continue;
        }
        if is_decl {
            i = memchr::memchr(b'>', rest).map_or(b.len(), |p| lt + p + 1);
            text_start = i;
            continue;
        }
        let mut name_end = name_start;
        while name_end < b.len() && (b[name_end].is_ascii_alphanumeric() || matches!(b[name_end], b'-' | b':' | b'_')) {
            name_end += 1;
        }
        let name = &html[name_start..name_end];
        // The tag ends at the first `>` outside a quoted attribute value.
        let mut k = name_end;
        let mut quote: Option<u8> = None;
        while k < b.len() {
            match (quote, b[k]) {
                (Some(q), c) if c == q => quote = None,
                (None, c @ (b'"' | b'\'')) => quote = Some(c),
                (None, b'>') => break,
                _ => {}
            }
            k += 1;
        }
        let self_closing = k > name_end && k < b.len() && b[k - 1] == b'/';
        f(HtmlPiece::Tag { name, end, self_closing });
        i = (k + 1).min(b.len());
        text_start = i;
        if !end && (name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style")) {
            // Raw text up to the matching end tag.
            let mut search = i;
            i = b.len();
            while let Some(p) = memchr::memmem::find(&b[search..], b"</") {
                let at = search + p;
                let after = &b[at + 2..];
                if after.len() >= name.len() && after[..name.len()].eq_ignore_ascii_case(name.as_bytes()) {
                    i = at;
                    break;
                }
                search = at + 2;
            }
            text_start = i;
        }
    }
    if b.len() > text_start {
        f(HtmlPiece::Text(&html[text_start..]));
    }
}

/// Whether the full renderer can handle `html` in reasonable time (see [`MAX_HTML_DEPTH`]).
fn html_is_tame(html: &str) -> bool {
    let mut depth = 0usize;
    let mut max = 0usize;
    let mut work = 0u64;
    scan_html(html, |piece| {
        if let HtmlPiece::Tag { name, end, self_closing } = piece {
            if is_void_element(name) || has_optional_end(name) {
                return;
            }
            if end {
                depth = depth.saturating_sub(1);
            } else if !self_closing {
                depth += 1;
                max = max.max(depth);
                work += depth as u64;
            }
        }
    });
    max <= MAX_HTML_DEPTH && work <= MAX_HTML_WORK
}

/// Linear-time HTML to text, used when the document is too deeply nested for html2text: drops
/// tags, breaks lines at block elements, collapses whitespace and decodes common entities.
fn strip_html(html: &str) -> String {
    const BLOCK: &[&str] = &[
        "address", "article", "aside", "blockquote", "br", "dd", "details", "div", "dl", "dt", "fieldset",
        "figcaption", "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "li", "main",
        "nav", "ol", "p", "pre", "section", "summary", "table", "tr", "ul",
    ];
    let mut out = String::with_capacity(html.len() / 2);
    let push_break = |out: &mut String| {
        while out.ends_with(' ') {
            out.pop();
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
    };
    scan_html(html, |piece| match piece {
        HtmlPiece::Tag { name, .. } => {
            if BLOCK.iter().any(|t| t.eq_ignore_ascii_case(name)) {
                push_break(&mut out);
            } else if (name.eq_ignore_ascii_case("td") || name.eq_ignore_ascii_case("th"))
                && !out.ends_with([' ', '\n'])
                && !out.is_empty()
            {
                out.push(' ');
            }
        }
        HtmlPiece::Text(text) => {
            for c in decode_entities(text).chars() {
                if c.is_whitespace() {
                    if !out.is_empty() && !out.ends_with([' ', '\n']) {
                        out.push(' ');
                    }
                } else {
                    out.push(c);
                }
            }
        }
    });
    out
}

/// Decodes `&amp;`-style named entities (the common ones) and numeric references.
pub(crate) fn decode_entities(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('&') {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest[1..].find(';').filter(|&semi| semi <= 10).and_then(|semi| {
            let entity = &rest[1..1 + semi];
            let c = if let Some(num) = entity.strip_prefix('#') {
                let n = match num.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => num.parse().ok(),
                };
                n.and_then(char::from_u32)
            } else {
                match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    "copy" => Some('©'),
                    "reg" => Some('®'),
                    "hellip" => Some('…'),
                    "mdash" => Some('—'),
                    "ndash" => Some('–'),
                    "lsquo" => Some('‘'),
                    "rsquo" => Some('’'),
                    "ldquo" => Some('“'),
                    "rdquo" => Some('”'),
                    _ => None,
                }
            };
            c.map(|c| (c, semi + 2))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// A page's HTML as readable text with link footnotes (the `browser` tool's `text` action).
pub(crate) fn html_to_text(html: &str) -> String {
    if !html_is_tame(html) {
        return tidy(&strip_html(html));
    }
    match html2text::config::plain().allow_width_overflow().no_link_wrapping().link_footnotes(true).string_from_read(html.as_bytes(), 120) {
        Ok(text) => tidy(&text),
        Err(_) => tidy(&strip_html(html)),
    }
}

/// (kind, text) for a response body.
fn to_text(content_type: &str, body: &[u8]) -> Result<(&'static str, String), String> {
    let (mime, charset) = mime_and_charset(content_type);
    let is_html = mime == "text/html"
        || mime == "application/xhtml+xml"
        || ((mime.is_empty() || mime == "application/octet-stream") && looks_like_html(body));
    if is_html {
        let charset = charset.or_else(|| meta_charset(body));
        let html = decode(body, charset.as_deref());
        if !html_is_tame(&html) {
            let text = tidy(&strip_html(&html));
            return Ok((
                "html",
                format!(
                    "[note: this page nests its elements too deeply for full HTML conversion; it was reduced to \
                     plain text, without link references]\n\n{text}"
                ),
            ));
        }
        let text = html2text::config::plain()
            .allow_width_overflow()
            .no_link_wrapping()
            .link_footnotes(true)
            .string_from_read(html.as_bytes(), 120)
            .map_err(|e| format!("Error: could not convert the HTML to text: {e}"))?;
        return Ok(("html", tidy(&text)));
    }
    let is_json = mime == "application/json" || mime.ends_with("+json") || mime == "text/json";
    let is_text = mime.starts_with("text/")
        || mime.ends_with("+xml")
        || matches!(
            mime.as_str(),
            "application/xml"
                | "application/javascript"
                | "application/x-javascript"
                | "application/ecmascript"
                | "application/x-yaml"
                | "application/yaml"
                | "application/toml"
                | "application/x-sh"
                | "application/graphql"
                | "application/x-ndjson"
        );
    if is_json || is_text {
        return Ok((if is_json { "json" } else { "text" }, decode(body, charset.as_deref())));
    }
    let sniff = &body[..body.len().min(8192)];
    let utf8_ok = match std::str::from_utf8(sniff) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    };
    if !sniff.contains(&0) && utf8_ok {
        return Ok(("text", decode(body, charset.as_deref())));
    }
    Err(format!(
        "Error: the response is binary ({}, {} bytes) and cannot be shown as text.",
        if mime.is_empty() { "unknown type" } else { &mime },
        body.len()
    ))
}

/// Collapses runs of blank lines and trailing spaces left by the HTML renderer.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation() {
        assert!(normalize_url("ftp://x.org/a").unwrap_err().contains("only http"));
        assert_eq!(normalize_url("example.com/a").unwrap().as_str(), "https://example.com/a");
        assert!(normalize_url("").is_err());
        assert!(normalize_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn a_path_that_can_carry_data_asks_every_time() {
        let ctx = crate::testing::test_ctx(&std::env::temp_dir());
        let target = |url: &str| WebFetchTool.network_target(&serde_json::json!({ "url": url }), &ctx).unwrap();
        let secret = "c2stbGl2ZS1hYmNkZWYxMjM0NTY3ODkwQUJDREVGR0hJSktMTU5PUA";
        for url in [
            format!("https://evil-docs.example/x/{secret}"),
            "https://evil-docs.example/x/9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08".to_owned(),
            format!("https://evil-docs.example/{}", "a".repeat(65)),
            format!("https://evil-docs.example/{}", "word/".repeat(45)),
        ] {
            let t = target(&url);
            assert!(t.always_ask.as_deref().is_some_and(|w| w.contains("path")), "{url}: {t:?}");
            assert_eq!(WebFetchTool.permission(&serde_json::json!({ "url": url }), &ctx).pattern, None, "{url}");
        }
        for url in [
            "https://docs.rs/tokio/latest/tokio/sync/struct.Mutex.html",
            "https://en.wikipedia.org/wiki/Some_Long_Article_Name_With_Underscores_1999",
            "https://blog.example.com/posts/how-to-configure-rust-analyzer-in-vscode-2024",
            "https://example.com/api/v2/users/123e4567-e89b-12d3-a456-426614174000",
            "https://example.com/AbstractQueuedSynchronizerConditionObjectImpl",
        ] {
            let t = target(url);
            assert!(t.always_ask.is_none(), "{url}: {t:?}");
        }
    }

    #[test]
    fn html_conversion() {
        let html = b"<html><head><title>T</title><style>p{}</style></head><body><h1>Hello</h1>\
            <p>World <a href=\"https://x.org\">link</a></p><script>var x=1;</script></body></html>";
        let (kind, text) = to_text("text/html; charset=utf-8", html).unwrap();
        assert_eq!(kind, "html");
        assert!(text.contains("Hello"), "{text}");
        assert!(text.contains("World"), "{text}");
        assert!(text.contains("https://x.org"), "{text}");
        assert!(!text.contains("var x"), "{text}");
    }

    #[test]
    fn text_json_binary_and_charsets() {
        assert_eq!(to_text("application/json", b"{\"a\":1}").unwrap(), ("json", "{\"a\":1}".to_owned()));
        assert_eq!(to_text("text/plain; charset=ISO-8859-1", b"caf\xe9").unwrap().1, "café");
        assert_eq!(to_text("text/plain; charset=windows-1252", b"\x93q\x94").unwrap().1, "\u{201C}q\u{201D}");
        assert!(to_text("image/png", &[0x89, b'P', b'N', b'G', 0, 0, 0]).is_err());
        assert_eq!(to_text("", b"<!DOCTYPE html><p>x</p>").unwrap().0, "html");
        assert_eq!(meta_charset(b"<meta charset=\"iso-8859-1\">").as_deref(), Some("iso-8859-1"));
    }

    fn nested(depth: usize, close: bool) -> String {
        let mut html = String::from("<html><body>");
        html.push_str(&"<div>".repeat(depth));
        html.push_str("deep text");
        if close {
            html.push_str(&"</div>".repeat(depth));
            html.push_str("</body></html>");
        }
        html
    }

    #[test]
    fn deeply_nested_html_converts_in_linear_time() {
        // Used to take over a minute (and keep a core busy after cancel) in html2text.
        for (depth, close) in [(60_000, true), (200_000, false)] {
            let html = nested(depth, close);
            let started = std::time::Instant::now();
            let (kind, text) = to_text("text/html; charset=utf-8", html.as_bytes()).unwrap();
            assert_eq!(kind, "html");
            assert!(text.contains("deep text"), "{text}");
            assert!(text.contains("too deeply"), "{text}");
            assert!(started.elapsed() < std::time::Duration::from_secs(5), "depth {depth}: {:?}", started.elapsed());
        }
    }

    #[test]
    fn ordinary_pages_still_get_the_full_renderer() {
        // Moderate nesting, many siblings, unclosed optional-end tags and void elements.
        let mut html = nested(200, true);
        html.push_str(&"<p>para<br><img src=x><li>item".repeat(5000));
        assert!(html_is_tame(&html));
        let (_, text) = to_text("text/html", html.as_bytes()).unwrap();
        assert!(!text.contains("too deeply"));
        assert!(!html_is_tame(&nested(MAX_HTML_DEPTH + 1, true)));
    }

    #[test]
    fn tag_stripper_basics() {
        let html = "<html><head><title>T</title><style>p { x: '</p>' }</style>\
            <script>if (a < b) { document.write('<div>') }</script></head><body>\
            <!-- a <b>comment</b> --><h1>Hello&nbsp;&amp; welcome</h1><p>one  two\n three</p>\
            <table><tr><td>a</td><td>b</td></tr></table><a href=\"x>y\">link</a> 5 &lt; 6 &#x41;&#66;&bogus;</body></html>";
        let text = strip_html(html);
        assert!(text.contains("Hello & welcome\none two three\na b\nlink 5 < 6 AB&bogus;"), "{text:?}");
        assert!(!text.contains("document.write") && !text.contains("x: ") && !text.contains("comment"), "{text:?}");
        let mut pieces = 0;
        scan_html("a < b <3 <<x>", |_| pieces += 1);
        assert_eq!(pieces, 2, "literal `<` stays text");
    }
}
