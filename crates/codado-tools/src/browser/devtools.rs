//! What web development needs from the browser: the page's console and uncaught errors, its
//! network requests, JavaScript on local development pages, and viewport emulation.
//!
//! Requests are always recorded (the settle wait follows them anyway). The console needs the
//! DevTools `Runtime` domain, which scripts on a page can notice, so it turns on by itself only on
//! local development pages (this machine, and private hosts the user listed under
//! `[webfetch] allow_private_hosts`) and off again when the tab leaves them; on other sites it
//! turns on when the model first reads that tab's console (the browser then replays what the page
//! logged before). `evaluate` runs only in the page's own main JavaScript world, and only when that
//! world's origin, as the browser reports it, is a local development origin: a page that moved
//! elsewhere meanwhile never gets the script.

use super::args::{NetworkArgs, ViewportArgs, short, short_keep_lines};
use super::engine::Page;
use super::site::{self, UrlPolicy};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Console messages and requests kept per tab.
pub(crate) const KEEP: usize = 500;
/// Characters of a response body or a script's value shown; all of it is saved to a file.
const SHOWN: usize = 20_000;
/// Requests and console messages listed per read (the newest).
const LIST_MAX: usize = 150;
/// Stack frames shown per error.
const FRAMES: usize = 5;
/// Longest a script runs, its promise included.
const EVAL_TIMEOUT: Duration = Duration::from_secs(30);

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_owned()
}

// ---------------------------------------------------------------------------------------------
// Console

/// Why the console of a tab is being recorded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Capture {
    /// It is not (a site nobody asked about).
    #[default]
    Off,
    /// The tab shows a local development page; off again when it leaves.
    Auto,
    /// The model read this tab's console; it stays on.
    Asked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Level {
    Debug,
    Info,
    Warning,
    Error,
    /// An uncaught exception or an unhandled promise rejection.
    Uncaught,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warning => "warning",
            Level::Error => "error",
            Level::Uncaught => "uncaught",
        }
    }

    /// The least level a `console` read shows (`None`: all).
    fn least(name: Option<&str>) -> Level {
        match name {
            Some("info") => Level::Info,
            Some("warning") => Level::Warning,
            Some("error") => Level::Error,
            _ => Level::Debug,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConsoleEntry {
    pub seq: u64,
    /// `None`: not a message but the page the tab moved to.
    pub level: Option<Level>,
    pub text: String,
    /// `url:line:column`.
    pub source: Option<String>,
    pub stack: Vec<String>,
}

/// The page's main JavaScript world: where `evaluate` runs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MainWorld {
    pub id: i64,
    pub unique: String,
    pub origin: String,
}

#[derive(Debug, Default)]
pub(crate) struct Console {
    pub capture: Capture,
    pub entries: VecDeque<ConsoleEntry>,
    pub seq: u64,
    /// The newest message a `console` read returned.
    pub read: u64,
    /// Messages dropped (only the newest [`KEEP`] are kept) before anyone read them.
    pub dropped_unread: u64,
    pub main: Option<MainWorld>,
}

impl Console {
    fn push(&mut self, level: Option<Level>, text: String, source: Option<String>, stack: Vec<String>) {
        self.seq += 1;
        self.entries.push_back(ConsoleEntry { seq: self.seq, level, text: short_keep_lines(&text, 2000), source, stack });
        while self.entries.len() > KEEP {
            if let Some(e) = self.entries.pop_front()
                && e.seq > self.read
                && e.level.is_some()
            {
                self.dropped_unread += 1;
            }
        }
    }
}

/// `at fn (url:line:col)` lines of a `Runtime.StackTrace`.
fn frames_of(trace: Option<&Value>) -> Vec<String> {
    let Some(frames) = trace.and_then(|t| t.get("callFrames")).and_then(Value::as_array) else { return Vec::new() };
    frames
        .iter()
        .map(|f| {
            let name = s(f, "functionName");
            let line = f.get("lineNumber").and_then(Value::as_i64).unwrap_or(0) + 1;
            let col = f.get("columnNumber").and_then(Value::as_i64).unwrap_or(0) + 1;
            let at = format!("{}:{line}:{col}", short(&s(f, "url"), 150));
            if name.is_empty() { format!("at {at}") } else { format!("at {name} ({at})") }
        })
        .collect()
}

/// Where an exception happened: `url:line:col`.
fn location(d: &Value) -> Option<String> {
    let url = s(d, "url");
    if url.is_empty() {
        return None;
    }
    let line = d.get("lineNumber").and_then(Value::as_i64).unwrap_or(0) + 1;
    let col = d.get("columnNumber").and_then(Value::as_i64).unwrap_or(0) + 1;
    Some(format!("{}:{line}:{col}", short(&url, 150)))
}

/// A `Runtime.RemoteObject` as console text (`quoted`: strings inside an object or array).
fn remote_text(o: &Value, quoted: bool) -> String {
    let t = s(o, "type");
    let desc = s(o, "description");
    let unser = s(o, "unserializableValue");
    match t.as_str() {
        "string" => {
            let v = s(o, "value");
            if quoted { serde_json::to_string(&v).unwrap_or(v) } else { v }
        }
        "number" | "boolean" => {
            if !unser.is_empty() {
                unser
            } else {
                o.get("value").map_or(desc, Value::to_string)
            }
        }
        "bigint" => if unser.is_empty() { desc } else { unser },
        "undefined" => "undefined".to_owned(),
        "function" => format!("ƒ {}", short(desc.lines().next().unwrap_or(""), 60)),
        "object" => match s(o, "subtype").as_str() {
            "null" => "null".to_owned(),
            "error" => desc,
            _ => o.get("preview").map_or(desc, preview_text),
        },
        _ => if desc.is_empty() { o.get("value").map(Value::to_string).unwrap_or_default() } else { desc },
    }
}

/// A `Runtime.ObjectPreview`: `{a: 1, b: "x"}`, `[1, 2]`, `Map(2) {"a" => 1}`.
fn preview_text(p: &Value) -> String {
    let sub = s(p, "subtype");
    let desc = s(p, "description");
    let more = if p.get("overflow").and_then(Value::as_bool).unwrap_or(false) { ", …" } else { "" };
    let props = p.get("properties").and_then(Value::as_array).cloned().unwrap_or_default();
    let value = |pp: &Value| -> String {
        match s(pp, "type").as_str() {
            "string" => serde_json::to_string(&s(pp, "value")).unwrap_or_default(),
            "function" => "ƒ".to_owned(),
            "accessor" => "(…)".to_owned(),
            "object" if s(pp, "subtype") == "null" => "null".to_owned(),
            "object" => pp.get("valuePreview").map_or_else(|| s(pp, "value"), preview_text),
            _ => s(pp, "value"),
        }
    };
    match sub.as_str() {
        "array" | "typedarray" => format!("[{}{more}]", props.iter().map(value).collect::<Vec<_>>().join(", ")),
        "map" | "set" | "weakmap" | "weakset" => {
            let entries = p.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
            let items: Vec<String> = entries
                .iter()
                .map(|e| {
                    let v = e.get("value").map(preview_text).unwrap_or_default();
                    match e.get("key") {
                        Some(k) => format!("{} => {v}", preview_text(k)),
                        None => v,
                    }
                })
                .collect();
            format!("{desc} {{{}{more}}}", items.join(", "))
        }
        "node" | "date" | "regexp" | "error" => desc,
        _ if props.is_empty() && !desc.is_empty() && desc != "Object" => desc,
        _ => {
            let body = props.iter().map(|pp| format!("{}: {}", s(pp, "name"), value(pp))).collect::<Vec<_>>().join(", ");
            if desc.is_empty() || desc == "Object" { format!("{{{body}{more}}}") } else { format!("{desc} {{{body}{more}}}") }
        }
    }
}

/// The arguments of a `console.*` call as one text, with `%s`, `%d`, `%o`, `%c`… applied.
fn format_args(args: &[Value]) -> String {
    let mut parts = Vec::new();
    let mut rest = args.iter().peekable();
    if let Some(first) = args.first()
        && s(first, "type") == "string"
        && args.len() > 1
        && s(first, "value").contains('%')
    {
        rest.next();
        let fmt = s(first, "value");
        let mut out = String::new();
        let mut chars = fmt.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match chars.peek().copied() {
                Some(spec @ ('s' | 'd' | 'i' | 'f' | 'o' | 'O' | 'j')) => {
                    chars.next();
                    match rest.next() {
                        Some(a) => out.push_str(&remote_text(a, false)),
                        None => {
                            out.push('%');
                            out.push(spec);
                        }
                    }
                }
                Some('c') => {
                    chars.next();
                    rest.next();
                }
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                _ => out.push('%'),
            }
        }
        parts.push(out);
    }
    parts.extend(rest.map(|a| remote_text(a, false)));
    parts.join(" ")
}

/// The message and stack of an uncaught exception's `Runtime.ExceptionDetails`.
fn exception_text(d: &Value) -> (String, Vec<String>) {
    let head = s(d, "text");
    let Some(ex) = d.get("exception") else { return (head, Vec::new()) };
    let desc = s(ex, "description");
    if desc.is_empty() {
        let v = remote_text(ex, true);
        return (if head.is_empty() { v } else { format!("{head} {v}") }, Vec::new());
    }
    let mut lines = desc.lines();
    let first = lines.next().unwrap_or_default().trim().to_owned();
    let stack: Vec<String> = lines.map(str::trim).filter(|l| l.starts_with("at ")).map(str::to_owned).collect();
    let text = if head.is_empty() || first.starts_with(&head) { first } else { format!("{head} {first}") };
    (text, stack)
}

/// Records a `Runtime.*` or `Log.*` event of a page. `main`: it came on the page's own session
/// (not an out-of-process frame's); `main_frame`: the page's main frame id.
pub(crate) fn console_event(c: &mut Console, main_frame: &str, main: bool, method: &str, p: &Value) {
    match method {
        "Runtime.consoleAPICalled" => {
            let kind = s(p, "type");
            let level = match kind.as_str() {
                "error" | "assert" => Level::Error,
                "warning" => Level::Warning,
                "debug" => Level::Debug,
                "endGroup" | "profile" | "profileEnd" | "clear" | "timeStamp" => return,
                _ => Level::Info,
            };
            let args = p.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut text = format_args(&args);
            if kind == "assert" {
                text = if text.is_empty() { "Assertion failed".to_owned() } else { format!("Assertion failed: {text}") };
            }
            let frames = frames_of(p.get("stackTrace"));
            let source = frames.first().map(|f| f.trim_start_matches("at ").rsplit_once(" (").map_or(f.trim_start_matches("at "), |(_, at)| at.trim_end_matches(')')).to_owned());
            let stack = if level >= Level::Error || kind == "trace" { frames.into_iter().take(FRAMES).collect() } else { Vec::new() };
            c.push(Some(level), text, source, stack);
        }
        "Runtime.exceptionThrown" => {
            let d = p.get("exceptionDetails").cloned().unwrap_or(Value::Null);
            let (text, from_description) = exception_text(&d);
            let mut stack = frames_of(d.get("stackTrace"));
            if stack.is_empty() {
                stack = from_description;
            }
            stack.truncate(FRAMES);
            c.push(Some(Level::Uncaught), text, location(&d), stack);
        }
        "Log.entryAdded" => {
            let Some(e) = p.get("entry") else { return };
            let level = match s(e, "level").as_str() {
                "error" => Level::Error,
                "warning" => Level::Warning,
                "info" => Level::Info,
                _ => return,
            };
            let source = s(e, "source");
            let mut text = s(e, "text");
            if !matches!(source.as_str(), "" | "network" | "javascript" | "console-api" | "other") {
                text = format!("[{source}] {text}");
            }
            let url = s(e, "url");
            let at = (!url.is_empty()).then(|| match e.get("lineNumber").and_then(Value::as_i64) {
                Some(n) => format!("{}:{}", short(&url, 150), n + 1),
                None => short(&url, 150),
            });
            let stack = if level >= Level::Error { frames_of(e.get("stackTrace")).into_iter().take(FRAMES).collect() } else { Vec::new() };
            c.push(Some(level), text, at, stack);
        }
        "Runtime.executionContextCreated" if main => {
            let Some(ctx) = p.get("context") else { return };
            let aux = ctx.get("auxData").cloned().unwrap_or(Value::Null);
            if aux.get("isDefault").and_then(Value::as_bool) == Some(true) && s(&aux, "frameId") == main_frame {
                c.main = Some(MainWorld { id: ctx.get("id").and_then(Value::as_i64).unwrap_or(0), unique: s(ctx, "uniqueId"), origin: s(ctx, "origin") });
            }
        }
        "Runtime.executionContextDestroyed" if main => {
            let id = p.get("executionContextId").and_then(Value::as_i64);
            let unique = s(p, "executionContextUniqueId");
            if c.main.as_ref().is_some_and(|w| Some(w.id) == id || (!unique.is_empty() && w.unique == unique)) {
                c.main = None;
            }
        }
        "Runtime.executionContextsCleared" if main => c.main = None,
        _ => {}
    }
}

/// A main-frame navigation to `url`: marks it in the console and turns recording on for a local
/// development page (or off when an automatic recording leaves one). `Some(true)`: send
/// `Runtime.enable`; `Some(false)`: `Runtime.disable`.
pub(crate) fn on_navigation(c: &mut Console, url: &str, policy: &UrlPolicy) -> Option<bool> {
    let dev = site::is_dev(url, policy);
    let change = match (c.capture, dev) {
        (Capture::Off, true) => {
            c.capture = Capture::Auto;
            Some(true)
        }
        (Capture::Auto, false) => {
            c.capture = Capture::Off;
            c.main = None;
            Some(false)
        }
        _ => None,
    };
    if c.capture != Capture::Off && url != "about:blank" {
        c.push(None, short(url, 200), None, Vec::new());
    }
    change
}

fn entry_text(e: &ConsoleEntry) -> String {
    let Some(level) = e.level else { return format!("  — the tab moved to {} —", e.text) };
    let mut out = format!("  [{}] {}", level.tag(), e.text.replace('\n', "\n      "));
    if let Some(at) = &e.source {
        out.push_str(&format!(" ({at})"));
    }
    for f in &e.stack {
        out.push_str(&format!("\n      {f}"));
    }
    out
}

/// One line for an uncaught error, for the report after an action.
pub(crate) fn uncaught_line(e: &ConsoleEntry) -> String {
    let first = e.text.lines().next().unwrap_or_default();
    match &e.source {
        Some(at) => format!("{} ({at})", short(first, 200)),
        None => short(first, 200),
    }
}

/// The text of a `console` read; marks what it returns as read.
pub(crate) fn read_console(c: &mut Console, level: Option<&str>, all: bool) -> String {
    let least = Level::least(level);
    let from = if all { 0 } else { c.read };
    let fresh: Vec<&ConsoleEntry> = c.entries.iter().filter(|e| e.seq > from).collect();
    let shown: Vec<&ConsoleEntry> = fresh.iter().copied().filter(|e| e.level.is_none_or(|l| l >= least)).collect();
    let messages = shown.iter().filter(|e| e.level.is_some()).count();
    let dropped = std::mem::take(&mut c.dropped_unread);
    c.read = c.seq;
    let filter = level.map(|l| format!(" ({l} and up)")).unwrap_or_default();
    let when = if all { "kept for this tab" } else { "since the last look" };
    if messages == 0 {
        return format!("no console messages{filter} {when}");
    }
    let mut lines = vec![format!("{messages} message{}{filter} {when}:", if messages == 1 { "" } else { "s" })];
    if dropped > 0 && !all {
        lines.push(format!("  … {dropped} older messages were dropped (a tab keeps the last {KEEP})"));
    }
    let skip = shown.len().saturating_sub(LIST_MAX);
    if skip > 0 {
        lines.push(format!("  … {skip} earlier ones not shown (use level to narrow it down)"));
    }
    lines.extend(shown[skip..].iter().map(|e| entry_text(e)));
    lines.join("\n")
}

// ---------------------------------------------------------------------------------------------
// Network

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Request {
    pub seq: u64,
    /// The browser's request id.
    pub id: String,
    /// The DevTools session that saw it (the page's, or an out-of-process frame's).
    pub session: String,
    pub method: String,
    pub url: String,
    /// The browser's resource type: `Document`, `Script`, `Fetch`, `XHR`…
    pub kind: String,
    pub status: Option<i64>,
    pub status_text: String,
    pub mime: String,
    /// Bytes over the network.
    pub size: Option<u64>,
    /// Seconds, on the browser's clock.
    pub start: f64,
    pub end: Option<f64>,
    pub failed: Option<String>,
    pub cached: bool,
    /// A redirect: the next request (same id) carries on.
    pub redirect: bool,
    pub req_headers: Vec<(String, String)>,
    pub req_hidden: usize,
    pub resp_headers: Vec<(String, String)>,
    pub resp_hidden: usize,
}

impl Request {
    fn pending(&self) -> bool {
        self.end.is_none() && self.failed.is_none()
    }

    fn respond(&mut self, r: &Value) {
        self.status = r.get("status").and_then(Value::as_f64).map(|x| x as i64);
        self.status_text = s(r, "statusText");
        self.mime = s(r, "mimeType");
        (self.resp_headers, self.resp_hidden) = safe_headers(r.get("headers"));
        let flag = |k: &str| r.get(k).and_then(Value::as_bool).unwrap_or(false);
        self.cached |= flag("fromDiskCache") || flag("fromServiceWorker") || flag("fromPrefetchCache");
    }
}

#[derive(Debug, Default)]
pub(crate) struct Network {
    pub entries: VecDeque<Request>,
    pub seq: u64,
    /// The newest request a `network` read listed.
    pub read: u64,
    /// Requests still loading when last listed: listed again once they end.
    pub pending_seen: Vec<u64>,
    pub dropped_unread: u64,
}

impl Network {
    fn find(&mut self, session: &str, id: &str) -> Option<&mut Request> {
        self.entries.iter_mut().rev().find(|r| r.id == id && r.session == session)
    }
}

/// The headers shown: common ones that carry no credentials. Any other (cookies, authorization,
/// a service's own key header such as `Ocp-Apim-Subscription-Key` or `x-functions-key`, anything
/// unknown) is left out and counted.
const SHOWN_HEADERS: &[&str] = &[
    "accept", "accept-encoding", "accept-language", "accept-ranges", "access-control-allow-credentials", "access-control-allow-headers", "access-control-allow-methods",
    "access-control-allow-origin", "access-control-expose-headers", "access-control-max-age", "access-control-request-headers", "access-control-request-method", "age", "allow",
    "alt-svc", "cache-control", "connection", "content-disposition", "content-encoding", "content-language", "content-length", "content-location", "content-range",
    "content-security-policy", "content-security-policy-report-only", "content-type", "cross-origin-embedder-policy", "cross-origin-opener-policy", "cross-origin-resource-policy",
    "date", "dnt", "etag", "expires", "host", "if-match", "if-modified-since", "if-none-match", "if-range", "if-unmodified-since", "keep-alive", "last-modified", "link", "location",
    "nel", "origin", "permissions-policy", "pragma", "priority", "range", "referer", "referrer-policy", "report-to", "retry-after", "server", "server-timing",
    "strict-transport-security", "timing-allow-origin", "traceparent", "tracestate", "transfer-encoding", "upgrade-insecure-requests", "user-agent", "vary", "via",
    "x-cache", "x-content-type-options", "x-correlation-id", "x-frame-options", "x-powered-by", "x-request-id", "x-requested-with", "x-response-time", "x-served-by",
    "x-xss-protection",
];
/// Prefixes of header names shown too (client hints, fetch metadata, rate limits, tracing).
const SHOWN_HEADER_PREFIXES: &[&str] = &["sec-ch-", "sec-fetch-", "x-ratelimit-", "ratelimit-", "x-trace", "x-b3-", "x-amzn-trace-id", "x-cloud-trace-context"];

/// The headers that are safe to show, and how many were not.
pub(crate) fn safe_headers(h: Option<&Value>) -> (Vec<(String, String)>, usize) {
    let Some(Value::Object(m)) = h else { return (Vec::new(), 0) };
    let mut hidden = 0;
    let mut shown: Vec<(String, String)> = Vec::new();
    for (k, v) in m {
        let name = k.to_ascii_lowercase();
        if !SHOWN_HEADERS.contains(&name.as_str()) && !SHOWN_HEADER_PREFIXES.iter().any(|p| name.starts_with(p)) {
            hidden += 1;
            continue;
        }
        let value = match v {
            Value::String(x) => x.clone(),
            other => other.to_string(),
        };
        // Addresses in headers carry their query parameters' secrets too.
        let value = if matches!(name.as_str(), "location" | "content-location" | "referer" | "link") { mask_url(&value) } else { value };
        shown.push((name, short(&value, 200)));
    }
    shown.sort();
    shown.truncate(40);
    (shown, hidden)
}

/// Whether a query parameter (or JSON key) of this name holds a secret.
fn secret_name(key: &str, json: bool) -> bool {
    const PARTS: &[&str] =
        &["token", "secret", "password", "passwd", "passphrase", "pwd", "apikey", "api_key", "api-key", "signature", "credential", "session", "cookie", "csrf", "xsrf", "private_key", "privatekey", "authorization", "jwt"];
    // Short names, only as the whole name (`code` is no secret in `zipcode`).
    const WHOLE: &[&str] = &["pw", "pass", "pin", "otp", "sig", "key", "code", "auth", "ticket", "assertion", "samlresponse"];
    const WHOLE_JSON: &[&str] = &["pw", "pass", "pin", "otp", "sig", "auth"];
    let k = key.to_ascii_lowercase();
    PARTS.iter().any(|p| k.contains(p)) || (if json { WHOLE_JSON } else { WHOLE }).contains(&k.as_str()) || (!json && k.contains("auth"))
}

/// `a=1&token=x` with the secrets' values masked: `a=1&token=…`.
fn mask_pairs(pairs: &str) -> String {
    pairs
        .split('&')
        .map(|kv| match kv.split_once('=') {
            Some((k, v)) if !v.is_empty() && secret_name(&url::form_urlencoded::parse(k.as_bytes()).next().map_or_else(|| k.to_owned(), |(k, _)| k.into_owned()), false) => format!("{k}=…"),
            _ => kv.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// An address with the values of secret-looking parameters masked, in its query and in its
/// fragment (where sign-ins put tokens): `?code=…&state=s#access_token=…`.
pub(crate) fn mask_url(url: &str) -> String {
    let (rest, fragment) = match url.split_once('#') {
        Some((r, f)) => (r, Some(f)),
        None => (url, None),
    };
    let mut out = match rest.split_once('?') {
        Some((base, query)) => format!("{base}?{}", mask_pairs(query)),
        None => rest.to_owned(),
    };
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(&if f.contains('=') { mask_pairs(f) } else { f.to_owned() });
    }
    out
}

/// The end of a JSON string that starts at `b[start]` (the index of its closing quote).
fn string_end(b: &[u8], start: usize) -> Option<usize> {
    let mut j = start + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'"' => return Some(j),
            _ => j += 1,
        }
    }
    None
}

/// A response body with the values of credential-looking keys masked: `"access_token": "…"` in
/// JSON (any depth), `access_token=…` in a form-encoded body.
pub(crate) fn mask_body(body: &str, mime: &str) -> String {
    if mime.contains("x-www-form-urlencoded") {
        return mask_pairs(body.trim());
    }
    let b = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let (mut i, mut copied) = (0, 0);
    while i < b.len() {
        if b[i] != b'"' {
            i += 1;
            continue;
        }
        let Some(end) = string_end(b, i) else { break };
        let key = &body[i + 1..end];
        let mut k = end + 1;
        while k < b.len() && b[k].is_ascii_whitespace() {
            k += 1;
        }
        if k < b.len() && b[k] == b':' && secret_name(key, true) {
            k += 1;
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            // The value's text, and where the scan goes on (past a string's closing quote).
            let value_end = match b.get(k) {
                Some(b'"') => string_end(b, k).map(|e| (k + 1, e, e + 1)),
                Some(c) if c.is_ascii_digit() || *c == b'-' => {
                    let e = (k..b.len()).find(|&m| !matches!(b[m], b'0'..=b'9' | b'.' | b'-' | b'+' | b'e' | b'E')).unwrap_or(b.len());
                    Some((k, e, e))
                }
                _ => None,
            };
            if let Some((from, to, next)) = value_end
                && to > from
            {
                out.push_str(&body[copied..from]);
                out.push('…');
                copied = to;
                i = next;
                continue;
            }
        }
        i = end + 1;
    }
    out.push_str(&body[copied..]);
    out
}

/// Records a `Network.*` event of a page (`session`: the one it came on).
pub(crate) fn network_event(n: &mut Network, session: &str, method: &str, p: &Value) {
    let id = s(p, "requestId");
    let ts = p.get("timestamp").and_then(Value::as_f64);
    match method {
        "Network.requestWillBeSent" => {
            let req = p.get("request").cloned().unwrap_or(Value::Null);
            let url = s(&req, "url");
            if url.starts_with("data:") {
                return;
            }
            if let Some(r) = p.get("redirectResponse").filter(|r| r.is_object())
                && let Some(prev) = n.find(session, &id)
            {
                prev.respond(r);
                prev.end = ts;
                prev.redirect = true;
            }
            let (req_headers, req_hidden) = safe_headers(req.get("headers"));
            n.seq += 1;
            n.entries.push_back(Request {
                seq: n.seq,
                id,
                session: session.to_owned(),
                method: s(&req, "method"),
                url,
                kind: s(p, "type"),
                start: ts.unwrap_or(0.0),
                req_headers,
                req_hidden,
                ..Request::default()
            });
            while n.entries.len() > KEEP {
                if let Some(r) = n.entries.pop_front()
                    && r.seq > n.read
                {
                    n.dropped_unread += 1;
                }
            }
        }
        "Network.responseReceived" => {
            if let Some(r) = n.find(session, &id) {
                if let Some(resp) = p.get("response") {
                    r.respond(resp);
                }
                let kind = s(p, "type");
                if !kind.is_empty() {
                    r.kind = kind;
                }
            }
        }
        "Network.loadingFinished" => {
            if let Some(r) = n.find(session, &id) {
                r.size = p.get("encodedDataLength").and_then(Value::as_f64).map(|x| x.max(0.0) as u64);
                r.end = ts.or(Some(r.start));
            }
        }
        "Network.loadingFailed" => {
            if let Some(r) = n.find(session, &id) {
                let blocked = s(p, "blockedReason");
                r.failed = Some(if p.get("canceled").and_then(Value::as_bool).unwrap_or(false) {
                    "canceled".to_owned()
                } else if !blocked.is_empty() {
                    format!("blocked: {blocked}")
                } else {
                    s(p, "errorText")
                });
                r.end = ts.or(Some(r.start));
                let kind = s(p, "type");
                if !kind.is_empty() {
                    r.kind = kind;
                }
            }
        }
        "Network.requestServedFromCache" => {
            if let Some(r) = n.find(session, &id) {
                r.cached = true;
            }
        }
        _ => {}
    }
}

fn kind_name(kind: &str) -> String {
    match kind {
        "" => "other".to_owned(),
        "CSPViolationReport" => "csp-report".to_owned(),
        k => k.to_ascii_lowercase(),
    }
}

/// Whether the request matches the filter. Its address is matched as it is shown (secrets
/// masked), so a filter cannot probe what is not shown.
fn wanted(r: &Request, a: &NetworkArgs, shown_url: &dyn Fn(&str) -> String) -> bool {
    if let Some(u) = &a.url
        && !shown_url(&mask_url(&r.url)).to_ascii_lowercase().contains(&u.to_ascii_lowercase())
    {
        return false;
    }
    if let Some(kind) = &a.resource {
        let k = kind_name(&r.kind);
        let main = ["document", "script", "stylesheet", "image", "font", "fetch", "xhr", "media", "websocket"];
        let ok = match kind.as_str() {
            "fetch" => k == "fetch" || k == "xhr",
            "other" => !main.contains(&k.as_str()),
            other => k == other,
        };
        if !ok {
            return false;
        }
    }
    let Some(status) = &a.status else { return true };
    let code = r.status.filter(|_| r.failed.is_none());
    match status.as_str() {
        "failed" => r.failed.is_some(),
        "errors" => r.failed.is_some() || code.is_some_and(|c| c >= 400),
        "pending" => r.pending(),
        "ok" => r.failed.is_none() && code.is_some_and(|c| c < 400),
        class if class.ends_with("xx") => code.is_some_and(|c| c / 100 == i64::from(class.as_bytes()[0] - b'0')),
        exact => code.is_some_and(|c| c.to_string() == exact),
    }
}

fn duration_ms(r: &Request) -> Option<u64> {
    r.end.map(|e| ((e - r.start).max(0.0) * 1000.0).round() as u64)
}

fn request_line(r: &Request) -> String {
    let status = match (&r.failed, r.status) {
        (Some(f), _) => format!("failed ({f})"),
        (None, Some(c)) => c.to_string(),
        (None, None) if r.pending() => "pending".to_owned(),
        (None, None) => "—".to_owned(),
    };
    let mut extras: Vec<String> = Vec::new();
    if r.failed.is_none() {
        if !r.mime.is_empty() && !r.redirect {
            extras.push(r.mime.clone());
        }
        if let Some(n) = r.size.filter(|_| !r.redirect) {
            extras.push(super::actions::human_size(n));
        }
    }
    if r.cached {
        extras.push("from cache".to_owned());
    }
    if let Some(ms) = duration_ms(r) {
        extras.push(format!("{ms} ms"));
    }
    if r.redirect {
        extras.push("redirect".to_owned());
    }
    let tail = if extras.is_empty() { String::new() } else { format!(" · {}", extras.join(" · ")) };
    format!("  r{} {} {status} {} {}{tail}", r.seq, r.method, kind_name(&r.kind), short(&mask_url(&r.url), 150))
}

/// The text of a `network` list; marks what it lists as read. `shown_url`: what an address
/// shows as (the session's secrets taken out).
pub(crate) fn list_requests(n: &mut Network, a: &NetworkArgs, shown_url: &dyn Fn(&str) -> String) -> String {
    let from = if a.all { 0 } else { n.read };
    let pending_seen = std::mem::take(&mut n.pending_seen);
    let fresh: Vec<&Request> = n.entries.iter().filter(|r| r.seq > from || (pending_seen.contains(&r.seq) && !r.pending())).collect();
    let shown: Vec<&Request> = fresh.iter().copied().filter(|r| wanted(r, a, shown_url)).collect();
    n.pending_seen = fresh.iter().filter(|r| r.pending()).map(|r| r.seq).chain(n.entries.iter().filter(|r| r.seq <= from && r.pending() && pending_seen.contains(&r.seq)).map(|r| r.seq)).collect();
    n.read = n.seq;
    let dropped = std::mem::take(&mut n.dropped_unread);
    let filtered = a.url.is_some() || a.status.is_some() || a.resource.is_some();
    let when = if a.all { "kept for this tab" } else { "since the last look" };
    if shown.is_empty() {
        let unmatched = if filtered && !fresh.is_empty() { format!(" ({} others did not match the filter)", fresh.len()) } else { String::new() };
        return format!("no requests{} {when}{unmatched}", if filtered { " matching the filter" } else { "" });
    }
    let failed = shown.iter().filter(|r| r.failed.is_some()).count();
    let errors = shown.iter().filter(|r| r.failed.is_none() && r.status.is_some_and(|c| c >= 400)).count();
    let mut notes = Vec::new();
    if failed > 0 {
        notes.push(format!("{failed} failed"));
    }
    if errors > 0 {
        notes.push(format!("{errors} with an error status"));
    }
    let mut lines = vec![format!(
        "{} request{} {when}{}{}:",
        shown.len(),
        if shown.len() == 1 { "" } else { "s" },
        if filtered { format!(" matching the filter (of {})", fresh.len()) } else { String::new() },
        if notes.is_empty() { String::new() } else { format!(", {}", notes.join(", ")) }
    )];
    if dropped > 0 && !a.all {
        lines.push(format!("  … {dropped} older requests were dropped (a tab keeps the last {KEEP})"));
    }
    let skip = shown.len().saturating_sub(LIST_MAX);
    if skip > 0 {
        lines.push(format!("  … {skip} earlier ones not shown (filter with url, status or resource)"));
    }
    lines.extend(shown[skip..].iter().map(|r| request_line(r)));
    let example = shown.iter().rev().find(|r| r.failed.is_none() && !r.redirect).or(shown.last()).map_or(0, |r| r.seq);
    lines.push(format!("A request's headers and response body: {{\"action\": \"network\", \"id\": \"r{example}\"}}."));
    lines.join("\n")
}

/// The request `id` (`r12`) names.
pub(crate) fn request(n: &Network, id: &str) -> Option<Request> {
    let seq: u64 = id.trim_start_matches('r').parse().ok()?;
    n.entries.iter().find(|r| r.seq == seq).cloned()
}

fn headers_line(label: &str, h: &[(String, String)], hidden: usize) -> String {
    let mut line = format!("{label}: ");
    if h.is_empty() {
        line.push_str("none to show");
    } else {
        line.push_str(&h.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("; "));
    }
    if hidden > 0 {
        line.push_str(&format!(" ({hidden} not shown: cookies, credentials and headers codado does not list)"));
    }
    line
}

fn textual(mime: &str) -> bool {
    let m = mime.to_ascii_lowercase();
    m.starts_with("text/") || ["json", "xml", "javascript", "ecmascript", "svg", "x-www-form-urlencoded", "graphql", "csv", "yaml", "x-ndjson"].iter().any(|t| m.contains(t))
}

/// Text that may be long: the first [`SHOWN`] characters, the whole of it saved to a file in the
/// session's saved-output folder.
pub(crate) fn long_text(text: &str, outputs: Option<&Path>, stem: &str) -> String {
    let total = text.chars().count();
    if total <= SHOWN {
        return text.to_owned();
    }
    let head: String = text.chars().take(SHOWN).collect();
    match save_text(outputs, stem, text) {
        Some(path) => format!("{head}\n… the whole of it ({total} characters) is saved to {}; read or grep it for the rest", path.display()),
        None => format!("{head}\n… {} more characters not shown", total - SHOWN),
    }
}

fn save_text(dir: Option<&Path>, stem: &str, text: &str) -> Option<PathBuf> {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = dir?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    let path = dir.join(format!("{stem}-{stamp}-{}.txt", N.fetch_add(1, Ordering::Relaxed)));
    crate::privdir::create_private_file(&path, text.as_bytes()).ok()?;
    Some(path)
}

// ---------------------------------------------------------------------------------------------
// Viewport

/// A tab's emulation, as last set.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Emulation {
    /// The size is overridden (`width`, `height`, `scale`, `mobile` apply).
    pub sized: bool,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub mobile: bool,
    pub touch: bool,
    /// `light` or `dark`; `None`: the system's.
    pub color_scheme: Option<String>,
}

impl Default for Emulation {
    fn default() -> Self {
        Self { sized: false, width: 0, height: 0, scale: 1.0, mobile: false, touch: false, color_scheme: None }
    }
}

impl Emulation {
    /// What `v` makes of this emulation (`current`: the viewport's CSS size now, for a size given
    /// in part).
    pub(crate) fn with(&self, v: &ViewportArgs, current: (u32, u32)) -> Emulation {
        if v.reset {
            return Emulation::default();
        }
        let mut e = self.clone();
        if !e.sized {
            (e.width, e.height) = current;
        }
        match v.preset.as_deref() {
            Some("mobile") => (e.sized, e.width, e.height, e.scale, e.mobile, e.touch) = (true, 390, 844, 3.0, true, true),
            Some("tablet") => (e.sized, e.width, e.height, e.scale, e.mobile, e.touch) = (true, 820, 1180, 2.0, true, true),
            Some("desktop") => (e.sized, e.width, e.height, e.scale, e.mobile, e.touch) = (true, 1280, 800, 1.0, false, false),
            _ => {}
        }
        if let Some(w) = v.width {
            (e.sized, e.width) = (true, w);
        }
        if let Some(h) = v.height {
            (e.sized, e.height) = (true, h);
        }
        if let Some(x) = v.scale {
            (e.sized, e.scale) = (true, x);
        }
        if let Some(m) = v.mobile {
            (e.sized, e.mobile) = (true, m);
        }
        if let Some(t) = v.touch {
            e.touch = t;
        }
        match v.color_scheme.as_deref() {
            Some("none") => e.color_scheme = None,
            Some(c) => e.color_scheme = Some(c.to_owned()),
            None => {}
        }
        e
    }

    pub(crate) fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.sized {
            parts.push(format!("{}×{}", self.width, self.height));
            if (self.scale - 1.0).abs() > f64::EPSILON {
                parts.push(format!("{}× pixels", self.scale));
            }
            if self.mobile {
                parts.push("mobile".to_owned());
            }
        } else {
            parts.push("the window's own size".to_owned());
        }
        parts.push(if self.touch { "touch" } else { "no touch" }.to_owned());
        parts.push(match &self.color_scheme {
            Some(c) => format!("{c} color scheme"),
            None => "the system's color scheme".to_owned(),
        });
        parts.join(", ")
    }
}

// ---------------------------------------------------------------------------------------------
// The actions

/// Turns a value of the page into JSON: circular references, DOM nodes, functions, maps and sets,
/// errors and very large objects become readable stand-ins.
const SERIALIZE_JS: &str = r#"function() {
  const seen = new WeakSet();
  let budget = 5000;
  const conv = (v, depth) => {
    if (--budget < 0) return '[…]';
    if (v === undefined) return '[undefined]';
    if (typeof v === 'function') return '[Function ' + (v.name || 'anonymous') + ']';
    if (typeof v === 'bigint') return v.toString() + 'n';
    if (typeof v === 'symbol') return v.toString();
    if (typeof v === 'number' && !Number.isFinite(v)) return String(v);
    if (v === null || typeof v !== 'object') return v;
    if (seen.has(v)) return '[Circular]';
    if (depth > 8) return '[…]';
    seen.add(v);
    try {
      if (typeof Node !== 'undefined' && v instanceof Node) {
        const h = v.outerHTML ?? v.textContent ?? v.nodeName;
        return h.length > 500 ? h.slice(0, 500) + '…' : h;
      }
      if (v instanceof Error) return {name: v.name, message: v.message, stack: String(v.stack || '').split('\n').slice(0, 6).join('\n')};
      if (v instanceof Date) return isNaN(v) ? 'Invalid Date' : v.toISOString();
      if (v instanceof RegExp) return v.toString();
      if (v instanceof Map) return {'[Map]': [...v].slice(0, 200).map(([k, x]) => [conv(k, depth + 1), conv(x, depth + 1)])};
      if (v instanceof Set) return {'[Set]': [...v].slice(0, 200).map((x) => conv(x, depth + 1))};
      if (typeof Promise !== 'undefined' && v instanceof Promise) return '[Promise]';
      if (Array.isArray(v) || ArrayBuffer.isView(v)) {
        const a = Array.from(v).slice(0, 1000).map((x) => conv(x, depth + 1));
        if (v.length > 1000) a.push('… ' + (v.length - 1000) + ' more');
        return a;
      }
    } catch (e) {
      return '[unreadable]';
    }
    const out = {};
    let n = 0;
    for (const k in v) {
      if (n++ >= 300) { out['…'] = 'more keys'; break; }
      try { out[k] = conv(v[k], depth + 1); } catch (e) { out[k] = '[unreadable]'; }
    }
    return out;
  };
  return conv(this, 0);
}"#;

impl Page<'_> {
    /// The newest console message's number (for what an action adds).
    pub(crate) fn console_seq(&self) -> u64 {
        self.state(|p| p.console.seq).unwrap_or(0)
    }

    /// Uncaught errors recorded after message `seq`.
    pub(crate) fn uncaught_since(&self, seq: u64) -> Vec<String> {
        self.state(|p| p.console.entries.iter().filter(|e| e.seq > seq && e.level == Some(Level::Uncaught)).map(uncaught_line).collect()).unwrap_or_default()
    }

    /// Turns console recording on for this tab, for `why`. `true` when it was off.
    pub(crate) async fn console_on(&self, why: Capture) -> Result<bool, String> {
        let was = self
            .state_mut(|p| {
                let was = p.console.capture;
                if was == Capture::Off {
                    p.console.capture = why;
                }
                was
            })
            .ok_or("Error: the tab closed.")?;
        if was != Capture::Off {
            return Ok(false);
        }
        // The browser replays what the page logged so far before it answers.
        self.call("Runtime.enable", json!({})).await?;
        let _ = self.call("Log.enable", json!({})).await;
        Ok(true)
    }

    /// `console`: the page's messages and uncaught errors since the last read.
    pub(crate) async fn read_console(&mut self, level: Option<&str>, all: bool) -> Result<String, String> {
        let started = self.console_on(Capture::Asked).await?;
        let text = self.state_mut(|p| read_console(&mut p.console, level, all)).ok_or("Error: the tab closed.")?;
        let text = self.tab.secrets.redact(&text);
        Ok(if started {
            format!("{text}\n(The console of this tab is recorded from now on; what the page logged before came from the browser's own record. Scripts on a page can notice that its console is read.)")
        } else {
            text
        })
    }

    /// `network` without `id`.
    pub(crate) fn list_network(&self, a: &NetworkArgs) -> Result<String, String> {
        let secrets = self.tab.secrets.clone();
        let text = self.state_mut(|p| list_requests(&mut p.network, a, &|u| secrets.redact(u))).ok_or("Error: the tab closed.")?;
        Ok(self.tab.secrets.redact(&text))
    }

    /// `network` with `id`: the request, its headers (no credentials) and its response body. A
    /// body is read only from the page's own site, a site the call was approved for (`covered`;
    /// `None`: any) or a local development host: never another site's answer the page could not
    /// read itself.
    pub(crate) async fn request_detail(&self, id: &str, outputs: Option<&Path>, covered: Option<&[String]>, policy: &UrlPolicy) -> Result<String, String> {
        let r = self
            .state(|p| request(&p.network, id))
            .flatten()
            .ok_or_else(|| format!("Error: this tab has no request {id} (it keeps the last {KEEP}; ids come from `network`)."))?;
        let req_site = site::site_of(&r.url);
        let own_site = req_site.is_some() && self.urls().iter().all(|u| site::site_of(u) == req_site);
        let readable = covered.is_none_or(|c| req_site.as_ref().is_some_and(|s| c.contains(s))) || own_site || site::is_dev(&r.url, policy);
        let mut lines = vec![format!("{} {} {}", id, r.method, mask_url(&r.url))];
        let mut status = match (&r.failed, r.status) {
            (Some(f), _) => format!("Failed: {f}"),
            (None, Some(c)) => format!("Status: {c}{}", if r.status_text.is_empty() { String::new() } else { format!(" {}", r.status_text) }),
            (None, None) => "Status: pending".to_owned(),
        };
        status.push_str(&format!(" · {}", kind_name(&r.kind)));
        if !r.mime.is_empty() {
            status.push_str(&format!(" · {}", r.mime));
        }
        if let Some(n) = r.size {
            status.push_str(&format!(" · {}", super::actions::human_size(n)));
        }
        if let Some(ms) = duration_ms(&r) {
            status.push_str(&format!(" · {ms} ms"));
        }
        if r.cached {
            status.push_str(" · from cache");
        }
        lines.push(status);
        lines.push(headers_line("Request headers", &r.req_headers, r.req_hidden));
        if r.status.is_some() {
            lines.push(headers_line("Response headers", &r.resp_headers, r.resp_hidden));
        }
        let body = if !readable {
            format!("Body: not shown: the request went to {}, not this page's site or one this call was approved for", req_site.as_deref().unwrap_or("an address of no site"))
        } else if r.redirect {
            "Body: none (a redirect)".to_owned()
        } else if r.failed.is_some() {
            "Body: none (the request failed)".to_owned()
        } else if r.pending() {
            "Body: not yet (the response is still loading)".to_owned()
        } else {
            match self.call_on(&r.session, "Network.getResponseBody", json!({"requestId": r.id})).await {
                Err(_) => "Body: the browser no longer has it (it keeps the bodies of the page's recent requests only)".to_owned(),
                Ok(v) => {
                    let raw = s(&v, "body");
                    let base64 = v.get("base64Encoded").and_then(Value::as_bool).unwrap_or(false);
                    let text = if base64 {
                        use base64::Engine as _;
                        match base64::engine::general_purpose::STANDARD.decode(raw.as_bytes()) {
                            Ok(bytes) if textual(&r.mime) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                            Ok(bytes) => match String::from_utf8(bytes) {
                                Ok(t) if !t.contains('\0') => Some(t),
                                Ok(t) => return Ok(finish(lines, format!("Body: binary ({}), not shown", super::actions::human_size(t.len() as u64)), &self.tab.secrets)),
                                Err(e) => {
                                    let image = if r.mime.starts_with("image/") { "; a screenshot shows images" } else { "" };
                                    return Ok(finish(lines, format!("Body: binary ({}, {}), not shown{image}", r.mime, super::actions::human_size(e.as_bytes().len() as u64)), &self.tab.secrets));
                                }
                            },
                            Err(_) => None,
                        }
                    } else {
                        Some(raw)
                    };
                    match text {
                        Some(t) if t.is_empty() => "Body: empty".to_owned(),
                        Some(t) => {
                            let t = self.tab.secrets.redact(&mask_body(&t, &r.mime));
                            format!("Body ({} characters):\n{}", t.chars().count(), long_text(&t, outputs, &format!("browser-{}-{id}", self.tab.name)))
                        }
                        None => "Body: not readable".to_owned(),
                    }
                }
            }
        };
        Ok(finish(lines, body, &self.tab.secrets))
    }

    /// `evaluate`: runs `expression` in the page's main world, when that world's origin is a local
    /// development origin. Its value comes back as JSON.
    pub(crate) async fn evaluate(&mut self, expression: &str, policy: &UrlPolicy, outputs: Option<&Path>) -> Result<String, String> {
        let url = self.url();
        if !site::is_dev(&url, policy) {
            return Err(not_dev(&url));
        }
        self.console_on(Capture::Auto).await?;
        // The world is reported as soon as recording is on; after a navigation it follows the commit.
        let since = Instant::now();
        let world = loop {
            if let Some(w) = self.state(|p| p.console.main.clone()).flatten() {
                break w;
            }
            if since.elapsed() > Duration::from_secs(5) || self.gone() {
                return Err("Error: the page's JavaScript is not ready yet (it may still be loading): wait_for something on it, then try again.".into());
            }
            if !self.sleep(Duration::from_millis(50)).await {
                return Err("Tool call was aborted.".into());
            }
        };
        if !site::is_dev(&world.origin, policy) {
            return Err(not_dev(&world.origin));
        }
        let params = json!({
            "expression": expression,
            "uniqueContextId": world.unique,
            "objectGroup": "codado-eval",
            "awaitPromise": true,
            "replMode": true,
            "userGesture": true,
            "returnByValue": false,
            "generatePreview": false,
        });
        let call = self.b.conn.call_with_timeout("Runtime.evaluate", params, Some(&self.tab.session), EVAL_TIMEOUT);
        tokio::pin!(call);
        let r = loop {
            tokio::select! {
                r = &mut call => break r.map_err(|e| super::engine::cdp_message("Runtime.evaluate", &e))?,
                () = self.sleep_or_event(Duration::from_millis(250)) => {
                    if let Some(d) = self.dialog() {
                        return Ok(format!("the script opened {} {} dialog (\"{}\"); its value comes once the dialog is answered, and is not reported", super::actions::article(&d.kind).to_lowercase(), d.kind, short(&d.message, 100)));
                    }
                    if self.cancel.is_cancelled() {
                        return Err("Tool call was aborted.".into());
                    }
                }
            }
        };
        let result = self.eval_value(&r).await;
        let _ = self.call("Runtime.releaseObjectGroup", json!({"objectGroup": "codado-eval"})).await;
        let value = result?;
        let text = match &value {
            Value::String(t) if t == "[undefined]" => "undefined".to_owned(),
            v => serde_json::to_string_pretty(v).unwrap_or_default(),
        };
        let text = self.tab.secrets.redact(&text);
        let text = long_text(&text, outputs, &format!("browser-{}-evaluate", self.tab.name));
        Ok(if text.contains('\n') { format!("\n{text}") } else { text })
    }

    async fn sleep_or_event(&self, max: Duration) {
        let notified = self.b.hub.notify.notified();
        tokio::select! {
            _ = notified => {}
            _ = tokio::time::sleep(max) => {}
            _ = self.cancel.cancelled() => {}
        }
    }

    /// The JSON value of `Runtime.evaluate`'s answer, or the exception it threw.
    async fn eval_value(&self, r: &Value) -> Result<Value, String> {
        if let Some(d) = r.get("exceptionDetails") {
            let (text, stack) = exception_text(d);
            let mut msg = format!("Error: the script threw: {}", short(&text, 500));
            for f in stack.iter().take(3) {
                msg.push_str(&format!("\n      {f}"));
            }
            return Err(msg);
        }
        let o = r.get("result").cloned().unwrap_or(Value::Null);
        if s(&o, "type") == "undefined" {
            return Ok(Value::String("[undefined]".into()));
        }
        let unser = s(&o, "unserializableValue");
        if !unser.is_empty() {
            return Ok(Value::String(unser));
        }
        if let Some(v) = o.get("value") {
            return Ok(v.clone());
        }
        let Some(object) = o.get("objectId").and_then(Value::as_str) else { return Ok(Value::String(s(&o, "description"))) };
        let r = self.call("Runtime.callFunctionOn", json!({"functionDeclaration": SERIALIZE_JS, "objectId": object, "returnByValue": true, "awaitPromise": false})).await?;
        if r.get("exceptionDetails").is_some() {
            return Ok(Value::String(s(&o, "description")));
        }
        Ok(r.get("result").and_then(|v| v.get("value")).cloned().unwrap_or(Value::Null))
    }

    /// `viewport`: the tab's size, pixel ratio, touch and color scheme.
    pub(crate) async fn set_viewport(&mut self, v: &ViewportArgs) -> Result<String, String> {
        let (_, _, vw, vh) = self.viewport().await?;
        let current = (vw.round().max(1.0) as u32, vh.round().max(1.0) as u32);
        let before = self.tab.emulation.clone();
        let next = before.with(v, current);
        // Touch first: the size and color changes wake the page's listeners.
        if next.touch != before.touch || v.reset {
            self.call("Emulation.setTouchEmulationEnabled", json!({"enabled": next.touch, "maxTouchPoints": if next.touch { 5 } else { 1 }})).await?;
        }
        if next.sized {
            self.call(
                "Emulation.setDeviceMetricsOverride",
                json!({"width": next.width, "height": next.height, "deviceScaleFactor": next.scale, "mobile": next.mobile, "screenWidth": next.width, "screenHeight": next.height}),
            )
            .await?;
        } else if before.sized {
            self.call("Emulation.clearDeviceMetricsOverride", json!({})).await?;
        }
        if next.color_scheme != before.color_scheme || v.reset {
            let features = match &next.color_scheme {
                Some(c) => json!([{"name": "prefers-color-scheme", "value": c}]),
                None => json!([]),
            };
            self.call("Emulation.setEmulatedMedia", json!({"features": features})).await?;
        }
        self.tab.emulation = next.clone();
        let inner = self.eval("[window.innerWidth, window.innerHeight]").await.ok();
        let laid_out = inner.as_ref().and_then(Value::as_array).and_then(|a| Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?)));
        let mut text = next.describe();
        if let Some((w, h)) = laid_out {
            text.push_str(&format!("; the page now lays out at {w:.0}×{h:.0} CSS pixels"));
            if next.sized && next.mobile && w > f64::from(next.width) + 1.0 {
                // What phones do with a page that does not say it fits their width.
                text.push_str(&format!(
                    ", wider than the {} px screen: the page has no <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">, so a phone shows it zoomed out",
                    next.width
                ));
            }
        }
        Ok(text)
    }
}

fn finish(mut lines: Vec<String>, body: String, secrets: &super::secrets::Secrets) -> String {
    lines.push(body);
    secrets.redact(&lines.join("\n"))
}

fn not_dev(url: &str) -> String {
    let what = site::site_of(url).unwrap_or_else(|| if url.is_empty() { "a blank tab".to_owned() } else { short(url, 80) });
    format!(
        "Error: `evaluate` runs only on local development pages (localhost, 127.0.0.1, [::1], or a private host the user listed under [webfetch] allow_private_hosts), not on {what}. Read other sites with snapshot, text, console and network."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(u: &str) -> String {
        u.to_owned()
    }

    fn policy() -> UrlPolicy {
        UrlPolicy::default()
    }

    #[test]
    fn console_messages_errors_and_navigation() {
        let mut c = Console { capture: Capture::Auto, ..Console::default() };
        let ev = |c: &mut Console, method: &str, p: Value| console_event(c, "F1", true, method, &p);
        ev(
            &mut c,
            "Runtime.consoleAPICalled",
            json!({"type": "log", "args": [
                {"type": "string", "value": "loaded %d items in %s%c!"},
                {"type": "number", "value": 3},
                {"type": "string", "value": "app"},
                {"type": "string", "value": "color: red"},
                {"type": "object", "className": "Object", "description": "Object", "preview": {"type": "object", "description": "Object", "overflow": false, "properties": [
                    {"name": "a", "type": "number", "value": "1"},
                    {"name": "b", "type": "string", "value": "x"},
                    {"name": "c", "type": "object", "subtype": "null", "value": "null"},
                    {"name": "d", "type": "object", "value": "Array(2)", "valuePreview": {"type": "object", "subtype": "array", "description": "Array(2)", "overflow": false, "properties": [{"name": "0", "type": "number", "value": "1"}, {"name": "1", "type": "number", "value": "2"}]}}
                ]}}
            ], "stackTrace": {"callFrames": [{"functionName": "boot", "url": "http://localhost:5173/app.js", "lineNumber": 3, "columnNumber": 8}]}}),
        );
        ev(&mut c, "Runtime.consoleAPICalled", json!({"type": "warning", "args": [{"type": "string", "value": "slow"}]}));
        ev(&mut c, "Runtime.consoleAPICalled", json!({"type": "assert", "args": []}));
        ev(
            &mut c,
            "Runtime.exceptionThrown",
            json!({"exceptionDetails": {"text": "Uncaught", "url": "http://localhost:5173/app.js", "lineNumber": 11, "columnNumber": 4,
                "exception": {"type": "object", "subtype": "error", "description": "TypeError: Cannot read properties of undefined (reading 'x')\n    at render (http://localhost:5173/app.js:12:5)\n    at http://localhost:5173/app.js:30:1"}}}),
        );
        ev(&mut c, "Runtime.exceptionThrown", json!({"exceptionDetails": {"text": "Uncaught (in promise)", "exception": {"type": "string", "value": "nope"}}}));
        ev(&mut c, "Log.entryAdded", json!({"entry": {"source": "network", "level": "error", "text": "Failed to load resource: the server responded with a status of 404 (Not Found)", "url": "http://localhost:5173/missing"}}));
        ev(&mut c, "Log.entryAdded", json!({"entry": {"source": "violation", "level": "verbose", "text": "noise"}}));
        assert_eq!(on_navigation(&mut c, "http://localhost:5173/next", &policy()), None, "already recording");

        let text = read_console(&mut c, None, false);
        assert!(text.starts_with("6 messages since the last look:"), "{text}");
        assert!(text.contains("[info] loaded 3 items in app! {a: 1, b: \"x\", c: null, d: [1, 2]} (http://localhost:5173/app.js:4:9)"), "{text}");
        assert!(text.contains("[warning] slow"), "{text}");
        assert!(text.contains("[error] Assertion failed"), "{text}");
        assert!(text.contains("[uncaught] Uncaught TypeError: Cannot read properties of undefined (reading 'x') (http://localhost:5173/app.js:12:5)\n      at render (http://localhost:5173/app.js:12:5)"), "{text}");
        assert!(text.contains("[uncaught] Uncaught (in promise) \"nope\""), "{text}");
        assert!(text.contains("[error] Failed to load resource") && text.contains("(http://localhost:5173/missing)"), "{text}");
        assert!(!text.contains("noise"));
        assert!(text.contains("— the tab moved to http://localhost:5173/next —"), "{text}");
        assert_eq!(read_console(&mut c, None, false), "no console messages since the last look");
        let errors = read_console(&mut c, Some("error"), true);
        assert!(errors.starts_with("4 messages (error and up) kept for this tab:") && !errors.contains("slow"), "{errors}");
        let uncaught: Vec<String> = c.entries.iter().filter(|e| e.level == Some(Level::Uncaught)).map(uncaught_line).collect();
        assert_eq!(uncaught[0], "Uncaught TypeError: Cannot read properties of undefined (reading 'x') (http://localhost:5173/app.js:12:5)");
    }

    #[test]
    fn the_console_turns_on_by_itself_only_on_local_development_pages() {
        let mut c = Console::default();
        assert_eq!(on_navigation(&mut c, "https://github.com/login", &policy()), None);
        assert!(c.entries.is_empty(), "nothing is recorded on a site nobody asked about");
        assert_eq!(on_navigation(&mut c, "http://localhost:3000/", &policy()), Some(true));
        assert_eq!(c.capture, Capture::Auto);
        assert_eq!(on_navigation(&mut c, "http://127.0.0.1:3000/x", &policy()), None);
        assert_eq!(on_navigation(&mut c, "https://accounts.google.com/", &policy()), Some(false));
        assert_eq!(c.capture, Capture::Off);
        c.capture = Capture::Asked;
        assert_eq!(on_navigation(&mut c, "https://example.com/", &policy()), None, "asked for: it stays on");
        assert_eq!(on_navigation(&mut c, "http://localhost:3000/", &policy()), None);
        assert_eq!(c.capture, Capture::Asked);
        // The main world is the main frame's default one.
        console_event(&mut c, "F1", true, "Runtime.executionContextCreated", &json!({"context": {"id": 3, "origin": "http://localhost:3000", "uniqueId": "u3", "auxData": {"isDefault": true, "frameId": "F1"}}}));
        console_event(&mut c, "F1", true, "Runtime.executionContextCreated", &json!({"context": {"id": 4, "origin": "", "uniqueId": "u4", "auxData": {"isDefault": false, "frameId": "F1"}}}));
        console_event(&mut c, "F1", true, "Runtime.executionContextCreated", &json!({"context": {"id": 5, "origin": "https://ads.example", "uniqueId": "u5", "auxData": {"isDefault": true, "frameId": "F2"}}}));
        assert_eq!(c.main, Some(MainWorld { id: 3, unique: "u3".into(), origin: "http://localhost:3000".into() }));
        console_event(&mut c, "F1", true, "Runtime.executionContextDestroyed", &json!({"executionContextId": 4}));
        assert!(c.main.is_some());
        console_event(&mut c, "F1", true, "Runtime.executionContextDestroyed", &json!({"executionContextId": 3, "executionContextUniqueId": "u3"}));
        assert_eq!(c.main, None);
    }

    #[test]
    fn requests_are_recorded_listed_and_filtered() {
        let mut n = Network::default();
        let ev = |n: &mut Network, method: &str, p: Value| network_event(n, "S", method, &p);
        ev(&mut n, "Network.requestWillBeSent", json!({"requestId": "1", "type": "Document", "timestamp": 10.0, "request": {"method": "GET", "url": "http://localhost:5173/", "headers": {"Accept": "text/html", "Cookie": "sid=1"}}}));
        ev(&mut n, "Network.responseReceived", json!({"requestId": "1", "type": "Document", "response": {"status": 200, "statusText": "OK", "mimeType": "text/html", "headers": {"Set-Cookie": "sid=2", "Content-Type": "text/html"}}}));
        ev(&mut n, "Network.loadingFinished", json!({"requestId": "1", "timestamp": 10.052, "encodedDataLength": 4200}));
        ev(&mut n, "Network.requestWillBeSent", json!({"requestId": "2", "type": "Fetch", "timestamp": 11.0, "request": {"method": "POST", "url": "http://localhost:5173/api/save?token=abc123&x=1", "headers": {"Authorization": "Bearer s3cret", "X-Trace": "t1"}}}));
        ev(&mut n, "Network.responseReceived", json!({"requestId": "2", "type": "Fetch", "response": {"status": 500, "statusText": "Internal Server Error", "mimeType": "application/json", "headers": {}}}));
        ev(&mut n, "Network.loadingFinished", json!({"requestId": "2", "timestamp": 11.03, "encodedDataLength": 120}));
        ev(&mut n, "Network.requestWillBeSent", json!({"requestId": "3", "type": "Fetch", "timestamp": 12.0, "request": {"method": "GET", "url": "http://localhost:9/x"}}));
        ev(&mut n, "Network.loadingFailed", json!({"requestId": "3", "type": "Fetch", "timestamp": 12.001, "errorText": "net::ERR_CONNECTION_REFUSED"}));
        ev(&mut n, "Network.requestWillBeSent", json!({"requestId": "4", "type": "Document", "timestamp": 13.0, "request": {"method": "GET", "url": "http://localhost:5173/old"}}));
        ev(&mut n, "Network.requestWillBeSent", json!({"requestId": "4", "type": "Document", "timestamp": 13.01, "redirectResponse": {"status": 302, "statusText": "Found", "headers": {}}, "request": {"method": "GET", "url": "http://localhost:5173/new"}}));
        ev(&mut n, "Network.requestWillBeSent", json!({"requestId": "5", "type": "Image", "timestamp": 14.0, "request": {"method": "GET", "url": "data:image/png;base64,AAAA"}}));
        ev(&mut n, "Network.requestWillBeSent", json!({"requestId": "6", "type": "Script", "timestamp": 15.0, "request": {"method": "GET", "url": "http://localhost:5173/slow.js"}}));

        let all = list_requests(&mut n, &NetworkArgs::default(), &same);
        assert!(all.starts_with("6 requests since the last look, 1 failed, 1 with an error status:"), "{all}");
        assert!(all.contains("  r1 GET 200 document http://localhost:5173/ · text/html · 4 KB · 52 ms"), "{all}");
        assert!(all.contains("  r2 POST 500 fetch http://localhost:5173/api/save?token=…&x=1 · application/json · 120 B · 30 ms"), "{all}");
        assert!(all.contains("  r3 GET failed (net::ERR_CONNECTION_REFUSED) fetch http://localhost:9/x · 1 ms"), "{all}");
        assert!(all.contains("  r4 GET 302 document http://localhost:5173/old · 10 ms · redirect"), "{all}");
        assert!(all.contains("  r5 GET pending document http://localhost:5173/new"), "{all}");
        assert!(all.contains("  r6 GET pending script http://localhost:5173/slow.js"), "{all}");
        assert!(!all.contains("data:"), "{all}");
        assert!(!all.contains("abc123"), "{all}");
        // Next time: only what is new, and what was still loading and has ended since.
        ev(&mut n, "Network.loadingFailed", json!({"requestId": "6", "timestamp": 15.5, "canceled": true}));
        let next = list_requests(&mut n, &NetworkArgs::default(), &same);
        assert!(next.starts_with("1 request since the last look, 1 failed:") && next.contains("r6 GET failed (canceled)"), "{next}");
        assert_eq!(list_requests(&mut n, &NetworkArgs::default(), &same), "no requests since the last look");
        // Filters, over every request kept.
        let f = |n: &mut Network, a: NetworkArgs| list_requests(n, &NetworkArgs { all: true, ..a }, &same);
        let errors = f(&mut n, NetworkArgs { status: Some("errors".into()), ..Default::default() });
        assert!(errors.contains("r2 ") && errors.contains("r3 ") && errors.contains("r6 ") && !errors.contains("r1 "), "{errors}");
        let fivexx = f(&mut n, NetworkArgs { status: Some("5xx".into()), ..Default::default() });
        assert!(fivexx.starts_with("1 request kept for this tab matching the filter (of 6)"), "{fivexx}");
        let api = f(&mut n, NetworkArgs { url: Some("/API/".into()), resource: Some("fetch".into()), ..Default::default() });
        assert!(api.contains("r2 ") && !api.contains("r3 "), "{api}");
        assert!(f(&mut n, NetworkArgs { status: Some("404".into()), ..Default::default() }).starts_with("no requests matching the filter kept for this tab"));
        // One request: no credentials among its headers.
        let r2 = request(&n, "r2").unwrap();
        assert_eq!(r2.req_headers, vec![("x-trace".to_owned(), "t1".to_owned())]);
        assert_eq!(r2.req_hidden, 1);
        let r1 = request(&n, "r1").unwrap();
        assert_eq!((r1.req_hidden, r1.resp_hidden), (1, 1));
        assert_eq!(headers_line("Response headers", &r1.resp_headers, r1.resp_hidden), "Response headers: content-type: text/html (1 not shown: cookies, credentials and headers codado does not list)");
        assert!(request(&n, "r99").is_none());
    }

    #[test]
    fn headers_and_addresses_hide_credentials() {
        let (shown, hidden) = safe_headers(Some(&json!({
            "Cookie": "a", "Set-Cookie": "b", "Authorization": "c", "Proxy-Authorization": "d", "X-API-Key": "e", "X-Auth-Token": "f", "X-CSRF-Token": "g",
            "Ocp-Apim-Subscription-Key": "h", "x-functions-key": "i", "X-Goog-Api-Key": "j", "Private-Token": "k", "X-Custom": "l",
            "Content-Type": "text/plain", "X-Request-Id": "42", "Location": "/cb?code=abc&state=s", "Sec-Fetch-Mode": "cors"
        })));
        assert_eq!(hidden, 12, "credentials, and any header not on the list: {shown:?}");
        assert_eq!(
            shown,
            vec![
                ("content-type".to_owned(), "text/plain".to_owned()),
                ("location".to_owned(), "/cb?code=…&state=s".to_owned()),
                ("sec-fetch-mode".to_owned(), "cors".to_owned()),
                ("x-request-id".to_owned(), "42".to_owned())
            ]
        );
        assert_eq!(mask_url("https://a.test/cb?code=1&access_token=xyz&state=s#frag"), "https://a.test/cb?code=…&access_token=…&state=s#frag");
        assert_eq!(mask_url("https://a.test/cb#access_token=xyz&token_type=bearer&expires_in=3600"), "https://a.test/cb#access_token=…&token_type=…&expires_in=3600");
        assert_eq!(
            mask_url("https://a.test/l?user=ana&pass=p1&pwd=p2&pw=p3&passphrase=p4&zipcode=12345&sig=s&author=x"),
            "https://a.test/l?user=ana&pass=…&pwd=…&pw=…&passphrase=…&zipcode=12345&sig=…&author=…"
        );
        assert_eq!(mask_url("https://a.test/x"), "https://a.test/x");
    }

    #[test]
    fn bodies_mask_credential_values() {
        let body = r#"{"access_token": "eyJ.abc", "token_type":"bearer", "expires_in": 3600, "user": {"name": "ana", "password": "p\"w", "pin": 1234}, "items": [{"refresh_token":"r1"}], "code": "not_found", "author": "jo"}"#;
        assert_eq!(
            mask_body(body, "application/json"),
            r#"{"access_token": "…", "token_type":"…", "expires_in": 3600, "user": {"name": "ana", "password": "…", "pin": …}, "items": [{"refresh_token":"…"}], "code": "not_found", "author": "jo"}"#
        );
        assert_eq!(mask_body("access_token=abc&scope=repo&token_type=bearer", "application/x-www-form-urlencoded"), "access_token=…&scope=repo&token_type=…");
        assert_eq!(mask_body("no json here \"", "text/plain"), "no json here \"", "an unfinished string is left as it is");
        assert_eq!(mask_body("{\"items\": [1, 2, 3], \"owner\": \"demo\"}", "application/json"), "{\"items\": [1, 2, 3], \"owner\": \"demo\"}");
    }

    #[test]
    fn viewports_merge_until_reset() {
        let none = Emulation::default();
        let mobile = none.with(&ViewportArgs { preset: Some("mobile".into()), color_scheme: Some("dark".into()), ..Default::default() }, (1280, 900));
        assert_eq!((mobile.width, mobile.height, mobile.scale, mobile.mobile, mobile.touch), (390, 844, 3.0, true, true));
        assert_eq!(mobile.describe(), "390×844, 3× pixels, mobile, touch, dark color scheme");
        let wider = mobile.with(&ViewportArgs { width: Some(430), ..Default::default() }, (390, 844));
        assert_eq!((wider.width, wider.height, wider.touch, wider.color_scheme.as_deref()), (430, 844, true, Some("dark")));
        let half = none.with(&ViewportArgs { width: Some(600), ..Default::default() }, (1280, 900));
        assert_eq!((half.width, half.height, half.scale), (600, 900, 1.0), "the other side stays as it is");
        let only_dark = none.with(&ViewportArgs { color_scheme: Some("dark".into()), ..Default::default() }, (1280, 900));
        assert!(!only_dark.sized);
        assert_eq!(only_dark.describe(), "the window's own size, no touch, dark color scheme");
        let system = only_dark.with(&ViewportArgs { color_scheme: Some("none".into()), ..Default::default() }, (1280, 900));
        assert_eq!(system.color_scheme, None);
        assert_eq!(wider.with(&ViewportArgs { reset: true, ..Default::default() }, (430, 844)), Emulation::default());
    }

    #[test]
    fn long_text_is_saved_whole() {
        let dir = tempfile::tempdir().unwrap();
        let short_one = long_text("hello", Some(dir.path()), "t");
        assert_eq!(short_one, "hello");
        let big = "x".repeat(SHOWN + 10);
        let shown = long_text(&big, Some(dir.path()), "browser-t1-r3");
        assert!(shown.contains(&format!("the whole of it ({} characters) is saved to", SHOWN + 10)), "{}", &shown[SHOWN..]);
        let saved: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].file_name().unwrap().to_string_lossy().starts_with("browser-t1-r3-"));
        assert_eq!(std::fs::read_to_string(&saved[0]).unwrap().len(), SHOWN + 10);
        assert!(long_text(&big, None, "t").ends_with("… 10 more characters not shown"));
    }
}
