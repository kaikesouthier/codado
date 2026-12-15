//! Tool-call blocks: one header line (state glyph, name, title, compact stats) plus an optional
//! body (diff, output tail, error, live preview of streaming arguments).

use crate::fmt;
use crate::partial_json::{self, Field};
use crate::parts::{Rendered, chip_lines, gutter};
use crate::theme::Theme;
use crate::wrap::{self, Wrapper, pad_line, spans_width, str_width};
use codado_core::{ToolCallPart, ToolState};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;
use std::borrow::Cow;

pub(crate) const SPINNER: [&str; 4] = ["◐", "◓", "◑", "◒"];

const DIFF_ROWS: usize = 20;
const TAIL_ROWS: usize = 8;
const ERROR_ROWS: usize = 8;
const PREVIEW_ROWS: usize = 6;
const OTHER_ROWS: usize = 3;
/// Upper bound for expanded bodies so one giant output cannot dominate memory.
const EXPANDED_ROWS: usize = 1000;
/// Long output lines are cut before wrapping (minified files, base64...).
const MAX_LINE_CHARS: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Read,
    Write,
    Edit,
    Shell,
    Grep,
    Glob,
    List,
    Todo,
    WebFetch,
    Job,
    Task,
    Desktop,
    Browser,
    Other,
}

impl Kind {
    fn of(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "read" | "read_file" | "view" | "cat" => Self::Read,
            "write" | "write_file" | "create" => Self::Write,
            "edit" | "multiedit" | "str_replace" | "apply_patch" | "patch" => Self::Edit,
            "shell" | "bash" | "exec" | "run" | "powershell" | "exec_command" => Self::Shell,
            "grep" | "search" | "rg" => Self::Grep,
            "glob" | "find" => Self::Glob,
            "list" | "ls" | "tree" => Self::List,
            "todo" | "todo_write" | "todowrite" => Self::Todo,
            "webfetch" | "web_fetch" | "fetch" => Self::WebFetch,
            "job_output" | "job_kill" => Self::Job,
            "task" | "subagent" => Self::Task,
            "desktop" | "computer" | "computer_use" => Self::Desktop,
            "browser" => Self::Browser,
            _ => Self::Other,
        }
    }

    fn path_title(self) -> bool {
        matches!(self, Self::Read | Self::Write | Self::Edit | Self::List)
    }
}

pub(crate) struct ToolCtx<'a> {
    pub theme: &'a Theme,
    pub cwd: &'a str,
    pub expanded: bool,
}

fn meta_u64(meta: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| match meta.get(*k) {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_i64().map(|v| v.max(0) as u64)),
        Some(Value::Array(a)) => Some(a.len() as u64),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    })
}

fn meta_i64(meta: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|k| match meta.get(*k) {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    })
}

fn meta_str<'v>(meta: &'v Value, keys: &[&str]) -> Option<&'v str> {
    keys.iter().find_map(|k| meta.get(*k).and_then(Value::as_str)).filter(|s| !s.is_empty())
}

fn is_windowsish(p: &str) -> bool {
    p.contains('\\') || p.as_bytes().get(1) == Some(&b':')
}

/// `path` relative to `cwd` when it lies inside it (case-insensitive for Windows paths,
/// `/` and `\` treated alike); otherwise unchanged.
pub(crate) fn display_path<'a>(path: &'a str, cwd: &str) -> Cow<'a, str> {
    let cwd = cwd.trim_end_matches(['/', '\\']);
    if cwd.is_empty() || path.len() <= cwd.len() {
        return Cow::Borrowed(path);
    }
    let fold = is_windowsish(cwd) || is_windowsish(path);
    let is_sep = |c: char| c == '/' || c == '\\';
    let mut pchars = path.char_indices();
    for c in cwd.chars() {
        let Some((_, pc)) = pchars.next() else { return Cow::Borrowed(path) };
        let same = (is_sep(c) && is_sep(pc)) || c == pc || (fold && c.to_lowercase().eq(pc.to_lowercase()));
        if !same {
            return Cow::Borrowed(path);
        }
    }
    match pchars.next() {
        Some((i, c)) if is_sep(c) => {
            let rest = &path[i + c.len_utf8()..];
            if rest.is_empty() { Cow::Borrowed(".") } else { Cow::Borrowed(rest) }
        }
        _ => Cow::Borrowed(path),
    }
}

fn first_line(s: &str) -> (Cow<'_, str>, bool) {
    let s = s.trim();
    match s.split_once('\n') {
        Some((a, _)) => (Cow::Owned(format!("{} …", a.trim_end())), true),
        None => (Cow::Borrowed(s), false),
    }
}

/// `https://www.GitHub.com/login` → `github.com`; `http://localhost:3000/` → `localhost:3000`.
fn url_host(url: &str) -> String {
    let u = url.trim();
    let rest = match u.split_once("://") {
        Some((scheme, rest))
            if !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) =>
        {
            rest
        }
        _ => u,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h).to_ascii_lowercase();
    match host.strip_prefix("www.") {
        Some(h) => h.to_owned(),
        None => host,
    }
}

/// The host of the first page a `browser` call opens (its first `navigate` or `new_tab` with a
/// url), from the arguments as they stand: whole, or still streaming (then read loosely: the
/// actions are flat objects, so each `{` starts one).
fn browser_host(input: &str) -> Option<String> {
    let opens = |action: Option<&str>| matches!(action, Some("navigate" | "new_tab"));
    let host = |url: &str| Some(url_host(url)).filter(|h| !h.is_empty());
    if let Ok(v) = serde_json::from_str::<Value>(input) {
        let actions = v.get("actions").and_then(Value::as_array)?;
        let url = actions
            .iter()
            .filter(|a| opens(a.get("action").and_then(Value::as_str)))
            .find_map(|a| a.get("url").and_then(Value::as_str).filter(|u| !u.trim().is_empty()))?;
        return host(url);
    }
    input.split('{').skip(2).find_map(|chunk| {
        let fields = partial_json::string_fields(&format!("{{{chunk}"));
        let action = partial_json::field(&fields, "action").filter(|f| f.complete).map(|f| f.value.as_str());
        if !opens(action) {
            return None;
        }
        partial_json::field(&fields, "url").and_then(|f| host(&f.value))
    })
}

fn derive_title(kind: Kind, fields: &[Field], cwd: &str, input: &str) -> String {
    let get = |k: &str| partial_json::field(fields, k).map(|f| f.value.as_str()).filter(|v| !v.trim().is_empty());
    let t = match kind {
        Kind::Read | Kind::Write | Kind::Edit | Kind::List => get("path")
            .or_else(|| get("file_path"))
            .or_else(|| get("filePath"))
            .map(|p| display_path(p, cwd).into_owned()),
        Kind::Shell => get("command").or_else(|| get("cmd")).map(str::to_owned),
        Kind::Grep => get("pattern").map(|p| match get("path").filter(|x| *x != ".") {
            Some(dir) => format!("{p}  in {}", display_path(dir, cwd)),
            None => p.to_owned(),
        }),
        Kind::Glob => get("pattern").map(str::to_owned),
        Kind::WebFetch => get("url").map(str::to_owned),
        Kind::Job => get("job_id").map(str::to_owned),
        Kind::Task => get("description")
            .or_else(|| get("title"))
            .or_else(|| get("summary"))
            .or_else(|| get("prompt"))
            .map(str::to_owned),
        Kind::Todo => None,
        // The daemon titles a call "notepad: click e2, type"; while it streams, the app.
        Kind::Desktop => Some(get("app").unwrap_or("screen").to_owned()),
        // The daemon titles it "github.com: navigate, fill e4"; before that, the first site it opens.
        Kind::Browser => Some(browser_host(input).unwrap_or_else(|| "browser".to_owned())),
        Kind::Other => ["path", "file_path", "command", "pattern", "url", "query", "name", "description"]
            .iter()
            .find_map(|k| get(k))
            .map(|v| display_path(v, cwd).into_owned()),
    };
    t.unwrap_or_default()
}

struct Stat {
    text: String,
    style: Style,
    /// Joined to the previous stat with a plain space instead of " · ".
    tight: bool,
}

impl Stat {
    fn new(text: impl Into<String>, style: Style) -> Self {
        Self { text: text.into(), style, tight: false }
    }
}

fn diff_counts(diff: &str) -> (u64, u64) {
    let mut add = 0;
    let mut del = 0;
    for l in diff.lines() {
        if l.starts_with("+++") || l.starts_with("---") {
            continue;
        }
        if l.starts_with('+') {
            add += 1;
        } else if l.starts_with('-') {
            del += 1;
        }
    }
    (add, del)
}

fn diff_of(meta: &Value) -> Option<&str> {
    meta_str(meta, &["diff", "unified_diff", "patch"])
}

fn duration(tc: &ToolCallPart, meta: Option<&Value>) -> Option<u64> {
    meta.and_then(|m| meta_u64(m, &["duration_ms", "elapsed_ms"])).or_else(|| match (tc.started_at, tc.ended_at) {
        (Some(a), Some(b)) if b >= a => Some((b - a) as u64),
        _ => None,
    })
}

fn todo_list(v: &Value) -> Option<Vec<(String, String)>> {
    let items = v.get("todos").or_else(|| v.get("items")).and_then(Value::as_array)?;
    Some(
        items
            .iter()
            .filter_map(|it| {
                let content = it.get("content").or_else(|| it.get("text")).and_then(Value::as_str)?;
                let status = it.get("status").and_then(Value::as_str).unwrap_or("pending");
                Some((content.to_owned(), status.to_owned()))
            })
            .collect(),
    )
}

/// Todo items: the tool's validated `metadata.todos` when present, else the arguments.
fn todo_items(tc: &ToolCallPart) -> Vec<(String, String)> {
    if let Some(items) = tc.output.as_ref().and_then(|o| todo_list(&o.metadata)) {
        return items;
    }
    serde_json::from_str::<Value>(&tc.input).ok().and_then(|v| todo_list(&v)).unwrap_or_default()
}

/// Lines shown by `read`: its numbered `{n:>6}\t` rows (footer and notes excluded).
fn numbered_lines(content: &str) -> u64 {
    content
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            let digits = t.bytes().take_while(u8::is_ascii_digit).count();
            digits > 0 && t.as_bytes().get(digits) == Some(&b'\t')
        })
        .count() as u64
}

/// What a paid captcha solve cost: `$0.0015`, `$0.00145`, `$0.12`.
fn solve_cost(usd: f64) -> String {
    if !usd.is_finite() || usd <= 0.0 {
        return "$0".to_owned();
    }
    if usd >= 0.01 {
        return format!("${usd:.2}");
    }
    let s = format!("{usd:.5}");
    format!("${}", s.trim_end_matches('0').trim_end_matches('.'))
}

/// `metadata.captcha` of a `browser` call: "captcha passed (free)", "captcha solved · $0.0015"...
fn captcha_stat(c: &Value, theme: &Theme) -> Option<Stat> {
    let state = c.get("state").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    let method = c.get("method").and_then(Value::as_str).unwrap_or("auto");
    Some(match state {
        "passed" => match method {
            "solve" => match c.get("cost_usd").and_then(Value::as_f64).filter(|v| *v > 0.0) {
                Some(cost) => Stat::new(format!("captcha solved · {}", solve_cost(cost)), theme.tool_ok),
                None => Stat::new("captcha solved", theme.tool_ok),
            },
            "handoff" => Stat::new("captcha passed", theme.tool_ok),
            _ => Stat::new("captcha passed (free)", theme.tool_ok),
        },
        "waiting" => Stat::new("captcha waiting", theme.warning),
        "challenge" => Stat::new("captcha challenge left", theme.warning),
        "failed" => Stat::new("captcha failed", theme.tool_err),
        // `captcha` found none on the page.
        "none" => return None,
        other => Stat::new(format!("captcha {other}"), theme.dim),
    })
}

fn stats(tc: &ToolCallPart, kind: Kind, theme: &Theme) -> Vec<Stat> {
    let mut out = Vec::new();
    let meta = tc.output.as_ref().map(|o| &o.metadata);
    match tc.state {
        ToolState::Denied => {
            out.push(Stat::new("denied", theme.dim));
            return out;
        }
        ToolState::AwaitingPermission => {
            out.push(Stat::new("awaiting permission", theme.warning));
            return out;
        }
        ToolState::Streaming | ToolState::Pending => return out,
        _ => {}
    }
    match kind {
        Kind::Edit | Kind::Write => {
            if let Some(m) = meta {
                let counted = diff_of(m).map(diff_counts);
                let add = meta_u64(m, &["additions", "added", "lines_added", "insertions"]).or(counted.map(|c| c.0));
                let del = meta_u64(m, &["deletions", "removed", "lines_removed"]).or(counted.map(|c| c.1));
                if add.is_some() || del.is_some() {
                    let (a, d) = (add.unwrap_or(0), del.unwrap_or(0));
                    out.push(Stat::new(format!("+{a}"), theme.tool_ok));
                    if d > 0 || kind == Kind::Edit {
                        out.push(Stat { tight: true, ..Stat::new(format!("−{d}"), theme.tool_err) });
                    }
                }
                if m.get("created").and_then(Value::as_bool) == Some(true) {
                    out.push(Stat::new("new file", theme.dim));
                }
            }
        }
        Kind::Shell => {
            if let Some(code) = meta.and_then(|m| meta_i64(m, &["exit_code", "exitCode", "code", "status"]))
                && code != 0
            {
                out.push(Stat::new(format!("exit {code}"), theme.tool_err));
            }
            if meta.is_some_and(|m| m.get("timed_out").and_then(Value::as_bool) == Some(true)) {
                out.push(Stat::new("timed out", theme.warning));
            } else if meta.is_some_and(|m| m.get("cancelled").and_then(Value::as_bool) == Some(true)) {
                out.push(Stat::new("cancelled", theme.dim));
            }
            if let Some(d) = duration(tc, meta).filter(|d| *d >= 100) {
                out.push(Stat::new(fmt::duration_ms(d), theme.dim));
            }
        }
        Kind::Read => {
            let has_media = tc.output.as_ref().is_some_and(|o| !o.attachments.is_empty());
            if let Some(n) = meta.and_then(|m| meta_u64(m, &["lines", "line_count", "num_lines"])) {
                out.push(Stat::new(fmt::plural(n, "line", "lines"), theme.dim));
            } else if let Some(o) = tc.output.as_ref().filter(|o| !o.is_error && !o.content.is_empty() && !has_media) {
                let n = match numbered_lines(&o.content) {
                    0 => o.content.lines().count() as u64,
                    n => n,
                };
                out.push(Stat::new(fmt::plural(n, "line", "lines"), theme.dim));
            }
        }
        Kind::Grep => {
            if let Some(n) = meta.and_then(|m| meta_u64(m, &["matches", "match_count", "count"])) {
                out.push(Stat::new(fmt::plural(n, "match", "matches"), theme.dim));
            }
        }
        Kind::Glob | Kind::List => {
            if let Some(n) = meta.and_then(|m| meta_u64(m, &["count", "files", "entries", "matches"])) {
                let (one, many) = if kind == Kind::Glob { ("file", "files") } else { ("entry", "entries") };
                out.push(Stat::new(fmt::plural(n, one, many), theme.dim));
            }
        }
        Kind::Todo => {
            let items = todo_items(tc);
            if !items.is_empty() {
                let done = items.iter().filter(|(_, s)| s == "completed" || s == "done").count();
                out.push(Stat::new(format!("{done}/{} done", items.len()), theme.dim));
            }
        }
        Kind::Task => {
            // `kind` since agents are child sessions; `agent` in older `task` results.
            if let Some(agent) = meta.and_then(|m| meta_str(m, &["kind", "agent"])) {
                out.push(Stat::new(agent, theme.dim));
            }
            if let Some(steps) = meta.and_then(|m| meta_u64(m, &["steps"])) {
                out.push(Stat::new(fmt::plural(steps, "step", "steps"), theme.dim));
            }
            if let Some(d) = duration(tc, meta).filter(|d| *d >= 1000) {
                out.push(Stat::new(fmt::duration_ms(d), theme.dim));
            }
        }
        Kind::Desktop => {
            match meta.and_then(|m| meta_str(m, &["stopped"])) {
                Some("hotkey") => out.push(Stat::new("stopped by hotkey", theme.warning)),
                Some("takeover") => out.push(Stat::new("you took over", theme.warning)),
                _ => {
                    if let Some(n) = meta.and_then(|m| meta_u64(m, &["actions"])).filter(|n| *n > 0) {
                        out.push(Stat::new(fmt::plural(n, "action", "actions"), theme.dim));
                    }
                    if let Some(n) = meta.and_then(|m| meta_u64(m, &["screenshots"])).filter(|n| *n > 0) {
                        out.push(Stat::new(fmt::plural(n, "screenshot", "screenshots"), theme.dim));
                    }
                }
            }
            if let Some(d) = duration(tc, meta).filter(|d| *d >= 1000) {
                out.push(Stat::new(fmt::duration_ms(d), theme.dim));
            }
        }
        Kind::Browser => {
            if let Some(m) = meta {
                if let Some(n) = meta_u64(m, &["actions"]).filter(|n| *n > 0) {
                    out.push(Stat::new(fmt::plural(n, "action", "actions"), theme.dim));
                }
                if let Some(n) = meta_u64(m, &["screenshots"]).filter(|n| *n > 0) {
                    out.push(Stat::new(fmt::plural(n, "screenshot", "screenshots"), theme.dim));
                }
                // Uncaught JavaScript errors the page threw after the call's actions.
                if let Some(n) = meta_u64(m, &["errors"]).filter(|n| *n > 0) {
                    out.push(Stat::new(fmt::plural(n, "page error", "page errors"), theme.tool_err));
                }
                if let Some(s) = m.get("captcha").and_then(|c| captcha_stat(c, theme)) {
                    out.push(s);
                }
                match meta_str(m, &["handoff"]) {
                    Some("done") => out.push(Stat::new("handed back", theme.dim)),
                    Some("solved") => out.push(Stat::new("solved by you", theme.dim)),
                    Some("timeout") => out.push(Stat::new("hand-off timed out", theme.warning)),
                    Some("skipped") => out.push(Stat::new("hand-off skipped", theme.dim)),
                    Some(other) => out.push(Stat::new(format!("hand-off {other}"), theme.dim)),
                    None => {}
                }
                match meta_str(m, &["stopped"]) {
                    Some("site") => out.push(Stat::new("stopped: new site", theme.warning)),
                    Some("dialog") => out.push(Stat::new("stopped: dialog", theme.warning)),
                    _ => {}
                }
            }
            if let Some(d) = duration(tc, meta).filter(|d| *d >= 1000) {
                out.push(Stat::new(fmt::duration_ms(d), theme.dim));
            }
        }
        Kind::WebFetch | Kind::Job | Kind::Other => {
            if let Some(d) = duration(tc, meta).filter(|d| *d >= 1000) {
                out.push(Stat::new(fmt::duration_ms(d), theme.dim));
            }
        }
    }
    if tc.state == ToolState::Aborted {
        out.push(Stat::new("interrupted", theme.dim));
    }
    out
}

fn header(tc: &ToolCallPart, kind: Kind, ctx: &ToolCtx<'_>, width: usize, fields: &[Field]) -> (Line<'static>, bool) {
    let theme = ctx.theme;
    let failed = tc.state == ToolState::Error
        || (tc.state == ToolState::Completed && tc.output.as_ref().is_some_and(|o| o.is_error));
    let (glyph, gstyle, spin) = match tc.state {
        ToolState::Streaming => ("…", theme.tool_running, false),
        ToolState::Pending => ("○", theme.dim, false),
        ToolState::AwaitingPermission => ("?", theme.warning.add_modifier(Modifier::BOLD), false),
        ToolState::Running => (SPINNER[0], theme.tool_running, true),
        ToolState::Completed if failed => ("✗", theme.tool_err, false),
        ToolState::Completed => ("✓", theme.tool_ok, false),
        ToolState::Error => ("✗", theme.tool_err, false),
        ToolState::Denied | ToolState::Aborted => ("⊘", theme.dim, false),
        ToolState::Unknown => ("·", theme.dim, false),
    };
    let title_src = tc
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(|t| {
            if kind.path_title() || kind == Kind::Other {
                display_path(t.trim(), ctx.cwd).into_owned()
            } else {
                t.to_owned()
            }
        })
        .unwrap_or_else(|| derive_title(kind, fields, ctx.cwd, &tc.input));
    let (title, _) = first_line(&title_src);
    let title = wrap::sanitize(&title).into_owned();
    let name = wrap::sanitize(&tc.name).into_owned();
    let stats = stats(tc, kind, theme);

    let name_w = str_width(&name);
    if width <= 2 {
        return (Line::from(Span::styled(glyph, gstyle)), spin);
    }
    let fixed = 2 + name_w;
    let stats_w: usize = stats.iter().enumerate().map(|(i, s)| str_width(&s.text) + sep(i, s).len()).sum();
    let title_w = str_width(&title);
    let min_title = if title.is_empty() { 0 } else { 1 + title_w.min(12) };
    let show_stats = !stats.is_empty() && fixed + min_title + stats_w <= width;
    let room = width.saturating_sub(fixed + 1 + if show_stats { stats_w } else { 0 });
    let mut spans = vec![Span::styled(glyph, gstyle), Span::raw(" ")];
    spans.push(Span::styled(wrap::truncate(&name, width - 2).into_owned(), theme.tool_header));
    if !title.is_empty() && room >= 2 && fixed < width {
        let shown = if title_w <= room {
            Cow::Borrowed(title.as_str())
        } else if kind.path_title() {
            wrap::truncate_start(&title, room)
        } else {
            wrap::truncate(&title, room)
        };
        spans.push(Span::raw(" "));
        spans.push(Span::styled(shown.into_owned(), title_style(theme)));
    }
    if show_stats {
        for (i, s) in stats.iter().enumerate() {
            spans.push(Span::styled(sep(i, s), theme.dim));
            spans.push(Span::styled(s.text.clone(), s.style));
        }
    }
    (Line::from(spans), spin)
}

fn sep(i: usize, s: &Stat) -> &'static str {
    match (i, s.tight) {
        (0, _) => "  ",
        (_, true) => " ",
        _ => " · ",
    }
}

fn title_style(theme: &Theme) -> Style {
    theme.tool_output
}

/// Renders one tool call at `width` (header + body, body indented by the gutter).
pub(crate) fn render_tool(tc: &ToolCallPart, ctx: &ToolCtx<'_>, width: usize) -> Rendered {
    let kind = Kind::of(&tc.name);
    let fields = partial_json::string_fields(&tc.input);
    let (head, spin) = header(tc, kind, ctx, width, &fields);
    let mut lines = vec![head];
    let theme = ctx.theme;
    let g = gutter();
    let out = tc.output.as_ref();
    let expanded = ctx.expanded;
    let failed = tc.state == ToolState::Error || (tc.state == ToolState::Completed && out.is_some_and(|o| o.is_error));
    match tc.state {
        ToolState::Streaming => streaming_preview(kind, &fields, theme, width, &mut lines),
        ToolState::AwaitingPermission | ToolState::Pending => permission_preview(kind, &fields, ctx, width, &mut lines),
        ToolState::Running => {
            if let Some(o) = out.filter(|o| !o.content.is_empty()) {
                let rows = if expanded { EXPANDED_ROWS } else { TAIL_ROWS };
                tail_rows(&o.content, rows, !expanded, width, theme.tool_output, theme, &mut lines);
            }
        }
        ToolState::Denied => {
            if let Some(o) = out.filter(|o| !o.content.trim().is_empty()) {
                head_rows(&o.content, 2, true, width, theme.dim, theme, &mut lines);
            }
        }
        _ if failed => {
            if let Some(o) = out.filter(|o| !o.content.trim().is_empty()) {
                if kind == Kind::Shell {
                    // Command output: the error is at the end (compiler/test summaries).
                    let rows = if expanded { EXPANDED_ROWS } else { TAIL_ROWS };
                    tail_rows(&o.content, rows, !expanded, width, theme.tool_output, theme, &mut lines);
                } else {
                    let rows = if expanded { EXPANDED_ROWS } else { ERROR_ROWS };
                    head_rows(&o.content, rows, false, width, theme.error, theme, &mut lines);
                }
            }
        }
        _ => completed_body(tc, kind, ctx, width, &mut lines),
    }
    if kind == Kind::Todo {
        todo_rows(tc, theme, width, &mut lines);
    }
    if let Some(o) = out
        && !o.attachments.is_empty()
    {
        lines.extend(chip_lines(&o.attachments, width, &g, theme));
    }
    Rendered { lines, spinner: spin.then_some((0, 0)), has_code: false }
}

fn completed_body(tc: &ToolCallPart, kind: Kind, ctx: &ToolCtx<'_>, width: usize, lines: &mut Vec<Line<'static>>) {
    let theme = ctx.theme;
    let expanded = ctx.expanded;
    let Some(o) = tc.output.as_ref() else { return };
    match kind {
        Kind::Edit | Kind::Write => {
            if let Some(diff) = diff_of(&o.metadata) {
                let max = if expanded { EXPANDED_ROWS } else { DIFF_ROWS };
                diff_rows(diff, width, max, theme, lines);
            }
        }
        Kind::Shell => {
            let rows = if expanded { EXPANDED_ROWS } else { TAIL_ROWS };
            tail_rows(&o.content, rows, !expanded, width, theme.tool_output, theme, lines);
        }
        Kind::Todo | Kind::Job if !expanded => {}
        Kind::Read | Kind::Grep | Kind::Glob | Kind::List | Kind::WebFetch | Kind::Job => {
            if expanded {
                head_rows(&o.content, EXPANDED_ROWS, false, width, theme.tool_output, theme, lines);
            }
        }
        Kind::Todo => {}
        Kind::Task | Kind::Desktop | Kind::Browser | Kind::Other => {
            let rows = if expanded { EXPANDED_ROWS } else { OTHER_ROWS };
            head_rows(&o.content, rows, !expanded, width, theme.tool_output, theme, lines);
        }
    }
}

fn streaming_preview(kind: Kind, fields: &[Field], theme: &Theme, width: usize, lines: &mut Vec<Line<'static>>) {
    let get = |k: &str| partial_json::field(fields, k).map(|f| f.value.as_str());
    match kind {
        Kind::Write => {
            if let Some(c) = get("content").filter(|c| !c.is_empty()) {
                tail_rows(c, PREVIEW_ROWS, true, width, theme.tool_output, theme, lines);
            }
        }
        Kind::Edit => {
            if let Some(c) = get("new_string").filter(|c| !c.is_empty()) {
                tail_rows(c, PREVIEW_ROWS, true, width, theme.tool_output, theme, lines);
            }
        }
        Kind::Shell => {
            if let Some(c) = get("command").filter(|c| c.trim().contains('\n')) {
                tail_rows(c.trim(), PREVIEW_ROWS, true, width, theme.code, theme, lines);
            }
        }
        _ => {}
    }
}

fn permission_preview(kind: Kind, fields: &[Field], ctx: &ToolCtx<'_>, width: usize, lines: &mut Vec<Line<'static>>) {
    let theme = ctx.theme;
    let get = |k: &str| partial_json::field(fields, k).map(|f| f.value.as_str());
    let max = if ctx.expanded { EXPANDED_ROWS } else { DIFF_ROWS };
    match kind {
        Kind::Edit => {
            let (Some(old), Some(new)) = (get("old_string"), get("new_string")) else { return };
            let mut diff = String::new();
            for l in old.lines() {
                diff.push('-');
                diff.push_str(l);
                diff.push('\n');
            }
            for l in new.lines() {
                diff.push('+');
                diff.push_str(l);
                diff.push('\n');
            }
            diff_rows(&diff, width, max, theme, lines);
        }
        Kind::Write => {
            if let Some(c) = get("content") {
                let mut diff = String::new();
                for l in c.lines() {
                    diff.push('+');
                    diff.push_str(l);
                    diff.push('\n');
                }
                diff_rows(&diff, width, max, theme, lines);
            }
        }
        Kind::Shell => {
            if let Some(c) = get("command").filter(|c| c.trim().contains('\n')) {
                head_rows(c.trim(), max, false, width, theme.code, theme, lines);
            }
        }
        _ => {}
    }
}

fn todo_rows(tc: &ToolCallPart, theme: &Theme, width: usize, lines: &mut Vec<Line<'static>>) {
    let g = gutter();
    for (content, status) in todo_items(tc).into_iter().take(50) {
        let (mark, mstyle, tstyle) = match status.as_str() {
            "completed" | "done" => ("✓ ", theme.tool_ok, theme.dim),
            "in_progress" | "active" => ("◐ ", theme.accent, theme.assistant.add_modifier(Modifier::BOLD)),
            "cancelled" => ("⊘ ", theme.dim, theme.dim.add_modifier(Modifier::CROSSED_OUT)),
            _ => ("○ ", theme.dim, theme.assistant),
        };
        let mut first = g.clone();
        first.push(Span::styled(mark, mstyle));
        let mut cont = g.clone();
        cont.push(Span::raw("  "));
        let clean = wrap::sanitize(&content).into_owned();
        let mut w = Wrapper::new(width, &first, &cont);
        w.push(tstyle, &clean);
        w.finish_into(lines);
    }
}

fn cut_line(line: &str) -> Cow<'_, str> {
    if line.len() <= MAX_LINE_CHARS {
        return Cow::Borrowed(line);
    }
    let mut end = MAX_LINE_CHARS;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    Cow::Owned(format!("{}…", &line[..end]))
}

fn body_line(raw: &str, truncate: bool, width: usize, style: Style, lines: &mut Vec<Line<'static>>) {
    let g = gutter();
    let clean = wrap::sanitize(&cut_line(raw)).into_owned();
    let clean = clean.trim_end();
    if truncate {
        let avail = width.saturating_sub(spans_width(&g)).max(1);
        let mut spans = if spans_width(&g) < width { g } else { Vec::new() };
        let shown = wrap::truncate(clean, avail);
        if !shown.is_empty() {
            spans.push(Span::styled(shown.into_owned(), style));
        }
        lines.push(Line::from(spans));
    } else {
        let mut w = Wrapper::new(width, &g, &g).keep_indent(true);
        w.push(style, clean);
        w.finish_into(lines);
    }
}

fn marker(text: String, width: usize, theme: &Theme, lines: &mut Vec<Line<'static>>) {
    let g = gutter();
    let mut w = Wrapper::new(width, &g, &g);
    w.push(theme.dim, &text);
    w.finish_into(lines);
}

/// The last `max` lines of `text` (trailing blank lines ignored), with an "earlier lines" marker.
fn tail_rows(
    text: &str,
    max: usize,
    truncate: bool,
    width: usize,
    style: Style,
    theme: &Theme,
    lines: &mut Vec<Line<'static>>,
) {
    let text = text.trim_end_matches(['\n', '\r', ' ', '\t']);
    if text.is_empty() {
        return;
    }
    let total = text.bytes().filter(|b| *b == b'\n').count() + 1;
    let mut start = 0;
    if total > max {
        let mut seen = 0;
        for (i, b) in text.bytes().enumerate().rev() {
            if b == b'\n' {
                seen += 1;
                if seen == max {
                    start = i + 1;
                    break;
                }
            }
        }
        let n = total - max;
        marker(format!("… {n} earlier {}", if n == 1 { "line" } else { "lines" }), width, theme, lines);
    }
    for l in wrap::logical_lines(&text[start..]) {
        body_line(l, truncate, width, style, lines);
    }
}

/// The first `max` lines of `text`, with a "more lines" marker.
fn head_rows(
    text: &str,
    max: usize,
    truncate: bool,
    width: usize,
    style: Style,
    theme: &Theme,
    lines: &mut Vec<Line<'static>>,
) {
    let text = text.trim_end_matches(['\n', '\r', ' ', '\t']);
    if text.is_empty() {
        return;
    }
    let mut n = 0;
    let mut it = wrap::logical_lines(text);
    for l in it.by_ref() {
        body_line(l, truncate, width, style, lines);
        n += 1;
        if n == max {
            break;
        }
    }
    let rest = it.count();
    if rest > 0 {
        marker(format!("… {rest} more {}", if rest == 1 { "line" } else { "lines" }), width, theme, lines);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Add,
    Del,
    Ctx,
    Note,
    Sep,
}

/// Renders a unified diff with line numbers, `+`/`-` signs and tinted full-width rows.
pub(crate) fn diff_rows(diff: &str, width: usize, max: usize, theme: &Theme, lines: &mut Vec<Line<'static>>) {
    let mut rows: Vec<(Row, Option<u64>, &str)> = Vec::new();
    let mut new = 0u64;
    let mut seen_hunk = false;
    let mut numbered = false;
    for raw in diff.split('\n') {
        let l = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some((_, n)) = l.strip_prefix("@@").and_then(parse_hunk) {
            if seen_hunk {
                rows.push((Row::Sep, None, ""));
            }
            new = n;
            seen_hunk = true;
            numbered = true;
            continue;
        }
        if !seen_hunk
            && (l.starts_with("--- ") || l.starts_with("+++ ") || l.starts_with("diff ") || l.starts_with("index "))
        {
            continue;
        }
        if let Some(t) = l.strip_prefix('+') {
            rows.push((Row::Add, numbered.then_some(new), t));
            new += 1;
        } else if let Some(t) = l.strip_prefix('-') {
            // Deleted lines carry no number: one column of new-file numbers reads cleanly.
            rows.push((Row::Del, None, t));
        } else if l.starts_with('\\') {
            rows.push((Row::Note, None, l));
        } else {
            let t = l.strip_prefix(' ').unwrap_or(l);
            rows.push((Row::Ctx, numbered.then_some(new), t));
            new += 1;
        }
    }
    while rows.last().is_some_and(|(k, _, t)| *k == Row::Ctx && t.is_empty()) {
        rows.pop();
    }
    if rows.is_empty() {
        return;
    }
    let shown = rows.len().min(max);
    let num_w = rows[..shown].iter().filter_map(|(_, n, _)| *n).max().map_or(0, |m| m.to_string().len());
    let g = gutter();
    let add_bg = Style::new().bg(theme.diff_add.bg.unwrap_or_default());
    let del_bg = Style::new().bg(theme.diff_del.bg.unwrap_or_default());
    for (kind, num, text) in &rows[..shown] {
        if *kind == Row::Sep {
            let mut spans = g.clone();
            spans.push(Span::styled(format!("{:>w$}", "⋮", w = num_w.max(1)), theme.diff_hunk));
            lines.push(wrap::fit_line(Line::from(spans), width));
            continue;
        }
        let (sign, sign_style, text_style, bg) = match kind {
            Row::Add => ("+", theme.diff_add.add_modifier(Modifier::BOLD), theme.diff_add, Some(add_bg)),
            Row::Del => ("-", theme.diff_del.add_modifier(Modifier::BOLD), theme.diff_del, Some(del_bg)),
            Row::Note => ("", theme.dim, theme.dim, None),
            _ => (" ", theme.dim, theme.tool_output, None),
        };
        let fill = bg.unwrap_or_default();
        let mut first = g.clone();
        let mut cont = g.clone();
        if num_w > 0 {
            let n = num.map(|n| n.to_string()).unwrap_or_default();
            first.push(Span::styled(format!("{n:>num_w$} "), theme.diff_hunk.patch(fill)));
            cont.push(Span::styled(" ".repeat(num_w + 1), fill));
        }
        if !sign.is_empty() {
            first.push(Span::styled(format!("{sign} "), sign_style));
            cont.push(Span::styled("  ", fill));
        }
        let clean = wrap::sanitize(&cut_line(text)).into_owned();
        let mut w = Wrapper::new(width, &first, &cont).keep_indent(true);
        w.push(text_style, clean.trim_end());
        for mut line in w.finish() {
            if let Some(bg) = bg {
                pad_line(&mut line, width, bg);
            }
            lines.push(line);
        }
    }
    if rows.len() > shown {
        let rest = rows[shown..].iter().filter(|(k, _, _)| *k != Row::Sep).count();
        marker(format!("… {rest} more {}", if rest == 1 { "line" } else { "lines" }), width, theme, lines);
    }
}

/// `" -12,7 +12,9 @@ ..."` → (12, 12).
fn parse_hunk(rest: &str) -> Option<(u64, u64)> {
    let body = rest.trim_start();
    let end = body.find("@@")?;
    let mut old = None;
    let mut new = None;
    for tok in body[..end].split_whitespace() {
        let num = |t: &str| t.split(',').next().and_then(|n| n.parse::<u64>().ok());
        if let Some(t) = tok.strip_prefix('-') {
            old = num(t);
        } else if let Some(t) = tok.strip_prefix('+') {
            new = num(t);
        }
    }
    Some((old?, new?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_paths() {
        let cwd = r"C:\Users\dev\My Projects\acme";
        assert_eq!(display_path(r"C:\Users\dev\My Projects\acme\src\main.rs", cwd), r"src\main.rs");
        assert_eq!(display_path(r"c:/users/dev/my projects/acme/src/lib.rs", cwd), "src/lib.rs");
        assert_eq!(display_path(r"C:\Users\dev\My Projects\acme2\x.rs", cwd), r"C:\Users\dev\My Projects\acme2\x.rs");
        assert_eq!(display_path("/home/u/p/a.rs", "/home/u/p/"), "a.rs");
        assert_eq!(display_path("/home/u/P/a.rs", "/home/u/p"), "/home/u/P/a.rs");
        assert_eq!(display_path("src/a.rs", "/home/u/p"), "src/a.rs");
        assert_eq!(display_path("", ""), "");
    }

    #[test]
    fn hunk_headers() {
        assert_eq!(parse_hunk(" -12,7 +12,9 @@ fn x"), Some((12, 12)));
        assert_eq!(parse_hunk(" -1 +1 @@"), Some((1, 1)));
        assert_eq!(parse_hunk(" garbage"), None);
    }

    #[test]
    fn read_line_counts_ignore_footers() {
        let out = "     1\tuse std::io;\n     2\t\n   120\tfn main() {}\n\n[showing lines 1-3 of 120; use offset=4 to continue]";
        assert_eq!(numbered_lines(out), 3);
        assert_eq!(numbered_lines("plain text\nmore"), 0);
    }

    #[test]
    fn kinds() {
        assert_eq!(Kind::of("Read"), Kind::Read);
        assert_eq!(Kind::of("bash"), Kind::Shell);
        assert_eq!(Kind::of("mcp__x__y"), Kind::Other);
        assert_eq!(Kind::of("desktop"), Kind::Desktop);
        assert_eq!(Kind::of("browser"), Kind::Browser);
    }

    fn call(name: &str, input: &str, state: ToolState, title: Option<&str>, metadata: Value) -> ToolCallPart {
        ToolCallPart {
            call_id: "c1".into(),
            name: name.into(),
            input: input.into(),
            state,
            title: title.map(Into::into),
            output: Some(codado_core::ToolOutput { metadata, ..Default::default() }),
            started_at: Some(1_000),
            ended_at: Some(3_500),
            extra: Value::Null,
        }
    }

    fn stat_texts(tc: &ToolCallPart) -> Vec<String> {
        stats(tc, Kind::of(&tc.name), &Theme::dark()).into_iter().map(|s| s.text).collect()
    }

    fn title_of(input: &str) -> String {
        derive_title(Kind::Browser, &partial_json::string_fields(input), "", input)
    }

    #[test]
    fn browser_titles() {
        // Whole arguments: the first navigate / new_tab, not a url some other action names.
        let input = r#"{"actions":[{"action":"wait_for","url":"https://late.test/"},{"action":"navigate","url":"https://www.GitHub.com/signup?x=1"}]}"#;
        assert_eq!(title_of(input), "github.com");
        assert_eq!(title_of(r#"{"actions":[{"action":"new_tab","url":"http://localhost:5173/"}]}"#), "localhost:5173");
        assert_eq!(title_of(r#"{"actions":[{"action":"click","ref":"e9"}]}"#), "browser");
        assert_eq!(title_of(""), "browser");
        // Still streaming.
        assert_eq!(
            title_of(
                r#"{"tab":"t2","actions":[{"action":"click","ref":"e1","at":[1,2]},{"action":"navigate","url":"https:\/\/docs.rs\/ser"#
            ),
            "docs.rs"
        );
        assert_eq!(title_of(r#"{"actions":[{"action":"wait_for","url":"https://x.test/"#), "browser");
        assert_eq!(title_of(r#"{"actions":[{"action":"navi"#), "browser");
        assert_eq!(url_host("https://user:pw@Sub.Example.com:8443/a?b#c"), "sub.example.com:8443");
        assert_eq!(url_host("example.org/path"), "example.org");
    }

    #[test]
    fn browser_header_keeps_the_daemon_title() {
        let tc = call(
            "browser",
            "{}",
            ToolState::Completed,
            Some("github.com: navigate, fill e4, click e9"),
            serde_json::json!({"actions": 3}),
        );
        let theme = Theme::dark();
        let ctx = ToolCtx { theme: &theme, cwd: r"C:\repo", expanded: false };
        let (line, _) = header(&tc, Kind::Browser, &ctx, 120, &[]);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("browser github.com: navigate, fill e4, click e9"), "{text}");
        assert!(text.contains("3 actions"), "{text}");
        assert!(text.contains("2.5s"), "{text}");
    }

    #[test]
    fn browser_stats() {
        let s = |md: Value| stat_texts(&call("browser", "{}", ToolState::Completed, None, md));
        assert_eq!(s(serde_json::json!({"actions": 3, "screenshots": 1})), ["3 actions", "1 screenshot", "2.5s"]);
        assert_eq!(
            s(serde_json::json!({"actions": 2, "captcha": {"kind": "turnstile", "state": "passed", "method": "auto"}})),
            ["2 actions", "captcha passed (free)", "2.5s"]
        );
        assert_eq!(
            s(
                serde_json::json!({"actions": 1, "captcha": {"kind": "recaptcha_v2", "state": "passed", "method": "solve", "cost_usd": 0.0015, "service": "2captcha"}})
            ),
            ["1 action", "captcha solved · $0.0015", "2.5s"]
        );
        assert_eq!(
            s(serde_json::json!({"captcha": {"state": "challenge", "method": "auto"}})),
            ["captcha challenge left", "2.5s"]
        );
        assert_eq!(s(serde_json::json!({"captcha": {"state": "waiting"}})), ["captcha waiting", "2.5s"]);
        assert_eq!(s(serde_json::json!({"actions": 1, "screenshots": 1, "errors": 2})), ["1 action", "1 screenshot", "2 page errors", "2.5s"]);
        assert_eq!(s(serde_json::json!({"actions": 1, "errors": 1})), ["1 action", "1 page error", "2.5s"]);
        assert_eq!(
            s(serde_json::json!({"captcha": {"state": "failed", "method": "solve"}})),
            ["captcha failed", "2.5s"]
        );
        assert_eq!(
            s(
                serde_json::json!({"actions": 1, "captcha": {"state": "passed", "method": "handoff"}, "handoff": "solved"})
            ),
            ["1 action", "captcha passed", "solved by you", "2.5s"]
        );
        assert_eq!(s(serde_json::json!({"handoff": "done"})), ["handed back", "2.5s"]);
        assert_eq!(s(serde_json::json!({"handoff": "timeout"})), ["hand-off timed out", "2.5s"]);
        assert_eq!(s(serde_json::json!({"handoff": "skipped"})), ["hand-off skipped", "2.5s"]);
        assert_eq!(s(serde_json::json!({"actions": 2, "stopped": "site"})), ["2 actions", "stopped: new site", "2.5s"]);
        assert_eq!(s(serde_json::json!({"actions": ["captcha (free)"], "captcha": {"kind": null, "state": "none", "method": "auto"}})), ["1 action", "2.5s"]);
        assert_eq!(s(serde_json::json!({"actions": ["click e3"], "stopped": "dialog"})), ["1 action", "stopped: dialog", "2.5s"]);
        assert_eq!(solve_cost(0.00145), "$0.00145");
        assert_eq!(solve_cost(0.00299), "$0.00299");
        assert_eq!(solve_cost(0.12), "$0.12");
        // Waiting for permission: nothing but that.
        assert_eq!(
            stat_texts(&call("browser", "{}", ToolState::AwaitingPermission, None, Value::Null)),
            ["awaiting permission"]
        );
    }
}
