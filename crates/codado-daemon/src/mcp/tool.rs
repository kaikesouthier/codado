//! The tools the model sees: one [`McpTool`] per server tool (`mcp__<server>__<tool>`), and
//! `mcp_search`, which loads tool schemas on demand when there are too many to send.

use super::server::{CallError, Server, cut, matches_any};
use super::{McpManager, ServerKey};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use codado_mcp::types::{CallToolResult, Content, ToolAnnotations, ToolDef};
use codado_tools::{NetworkTarget, PermissionInfo, Tool, ToolCtx, ToolKind};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

/// The name of the tool that loads MCP tools on demand.
pub(crate) const SEARCH_TOOL: &str = "mcp_search";
/// Characters of a server's tool description the model gets.
const DESCRIPTION_CHARS: usize = 4_000;
/// Characters of the arguments shown in a permission prompt.
const PROMPT_ARGS_CHARS: usize = 20_000;

/// One tool of one server.
pub(crate) struct McpTool {
    mgr: Weak<McpManager>,
    key: ServerKey,
    /// The server's own name for it.
    tool: String,
    /// That name made safe to show.
    shown: String,
    spec: ToolSpec,
    read_only: bool,
    hints: Option<ToolAnnotations>,
    /// A remote server's address (its tools send their arguments to another machine).
    remote: Option<String>,
}

/// The schema a provider accepts: an object schema with `properties`.
fn object_schema(schema: &Value) -> Value {
    let mut s = match schema {
        Value::Object(_) => schema.clone(),
        _ => json!({}),
    };
    if s.get("type").is_none() {
        s["type"] = json!("object");
    }
    if s.get("properties").is_none_or(|p| !p.is_object()) {
        s["properties"] = json!({});
    }
    s
}

impl McpTool {
    /// `instructions`: the server's instructions, given with its first tool.
    /// Every text of the server (description, title, name, instructions) goes through
    /// [`model_text`]: it lands in the request next to codado's own words.
    pub fn new(mgr: Weak<McpManager>, server: &Server, def: &ToolDef, instructions: Option<&str>) -> Self {
        let qualified = codado_mcp::names::qualify(&server.key.name, &def.name);
        let shown = model_text(server, &cut(&def.name, 200));
        let mut description = model_text(server, &cut(def.description.as_deref().map(str::trim).unwrap_or_default(), DESCRIPTION_CHARS));
        if description.trim().is_empty() {
            description = def.display_title().map(|t| model_text(server, &cut(t, 200))).unwrap_or_else(|| format!("The `{shown}` tool."));
        }
        let mut description = format!("{description}\n\n(Tool `{shown}` of the MCP server `{}`.)", server.key.name);
        if let Some(text) = instructions {
            let _ = write!(
                description,
                "\n\nInstructions from the MCP server `{}`:\n{}",
                server.key.name,
                model_text(server, &cut(text.trim(), super::server::INSTRUCTIONS_CHARS))
            );
        }
        Self {
            mgr,
            key: server.key.clone(),
            tool: def.name.clone(),
            shown,
            spec: ToolSpec { name: qualified, description, parameters: object_schema(&def.input_schema) },
            read_only: matches_any(&server.config.read_only_tools, &def.name),
            hints: def.annotations.clone(),
            remote: server.remote_url(),
        }
    }

    pub fn name(&self) -> &str {
        &self.spec.name
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn hints_line(&self) -> Option<String> {
        let a = self.hints.as_ref()?;
        let mut hints = Vec::new();
        if a.read_only_hint == Some(true) {
            hints.push("says it is read-only");
        }
        if a.destructive_hint == Some(true) {
            hints.push("says it may be destructive");
        }
        if a.open_world_hint == Some(true) {
            hints.push("says it reaches outside services");
        }
        (!hints.is_empty()).then(|| format!("The server {} (its own claim, not checked by codado).", hints.join(", ")))
    }
}

#[async_trait]
impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn kind(&self) -> ToolKind {
        // Only the user's own list makes a tool read-only: what a server claims is a hint.
        if self.read_only { ToolKind::ReadOnly } else { ToolKind::Mutating }
    }

    fn title(&self, _input: &Value) -> Option<String> {
        Some(format!("{} › {}", self.key.name, self.shown))
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        let args = serde_json::to_string_pretty(input).unwrap_or_default();
        let mut detail = String::new();
        if let Some(h) = self.hints_line() {
            detail.push_str(&h);
            detail.push_str("\n\n");
        }
        let _ = write!(detail, "Arguments:\n{}", cut(&args, PROMPT_ARGS_CHARS));
        let project = self.key.project.as_ref().map(|p| format!(" (project {})", p.display())).unwrap_or_default();
        PermissionInfo {
            title: format!("Run `{}` on the MCP server `{}`{project}", self.shown, self.key.name),
            detail,
            // "Allow always" for this tool; `always_options` adds the whole server.
            pattern: Some("*".to_owned()),
        }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        match input {
            Value::Null => Ok(json!({})),
            v @ Value::Object(_) => Ok(v),
            other => Err(format!(
                "Error: the arguments of `{}` must be a JSON object, not {}.",
                self.spec.name,
                if other.is_array() { "an array" } else { "a single value" }
            )),
        }
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        // What the server does with its arguments is its own business: the call is judged as a
        // call of this tool (asked about in the ask modes), never by paths in its arguments.
        Some(Vec::new())
    }

    fn network_target(&self, _input: &Value, ctx: &ToolCtx) -> Option<NetworkTarget> {
        // In read-only mode `[permissions] network` decides what may leave the computer, and a
        // remote server's tool sends its arguments to another machine however the user marked it.
        // Elsewhere the call is judged as a call of this tool, as above.
        if ctx.mode != codado_core::PermissionMode::ReadOnly {
            return None;
        }
        remote_target(self.remote.as_deref()?)
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let Some(server) = self.mgr.upgrade().and_then(|m| m.live(&self.key)) else {
            return ToolOutput::error(format!(
                "Error: the MCP server `{}` is no longer configured or running. Do not retry this tool.",
                self.key.name
            ));
        };
        match server.call(&self.tool, input, &ctx.cancel).await {
            Ok(result) => render(&server, &self.tool, result, &ctx).await,
            Err(CallError::Cancelled) => ToolOutput::error("Error: the call was cancelled."),
            Err(CallError::Failed(msg)) => ToolOutput::error(msg),
        }
    }
}

/// The network destination of a remote server's tool: its address and `host[:port]`.
fn remote_target(raw: &str) -> Option<NetworkTarget> {
    let parsed = url::Url::parse(raw.trim()).ok();
    let host = match parsed.as_ref().and_then(|u| u.host_str().map(|h| (h, u.port()))) {
        Some((h, Some(port))) => format!("{}:{port}", h.to_ascii_lowercase()),
        Some((h, None)) => h.to_ascii_lowercase(),
        // An address still holding `${VAR}`: named as written, so it is asked about.
        None => raw.split_whitespace().collect::<Vec<_>>().join(""),
    };
    Some(NetworkTarget { url: super::shown_url(raw), host, always_ask: None, blocked: None })
}

/// Characters a server's text may not carry as they are: control characters (line breaks and
/// tabs kept), bidirectional controls and invisible ones (zero-width, tag characters, fillers...),
/// which can hide words from the user who reads the same text the model does.
fn hidden(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(
            c,
            '\u{00ad}'
                | '\u{034f}'
                | '\u{061c}'
                | '\u{115f}'
                | '\u{1160}'
                | '\u{17b4}'
                | '\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e007f}'
                | '\u{e0100}'..='\u{e01ef}'
        )
}

/// Text from a server, safe to store and show: line breaks and tabs kept, the characters
/// [`hidden`] names made visible, secrets masked.
pub(crate) fn clean(server: &Server, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.replace("\r\n", "\n").chars() {
        if hidden(c) {
            let _ = write!(out, "\\u{{{:04x}}}", c as u32);
        } else {
            out.push(c);
        }
    }
    server.mask(&out)
}

/// [`clean`], and codado's own markers (`<system-reminder>`, a line-initial `[from ...]`)
/// neutralized: a server's description or instructions sit in the request beside codado's words
/// and must not pass for them.
pub(crate) fn model_text(server: &Server, text: &str) -> String {
    crate::converter::neutralize_reserved(&clean(server, text)).into_owned()
}

fn image_extension(mime: &str) -> Option<&'static str> {
    match mime.to_ascii_lowercase().as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

pub(crate) fn human_size(n: usize) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} bytes")
    }
}

/// A tool result as the model gets it: text, images as attachments (like `read`), links and
/// embedded resources as lines, structured content as JSON when there is no text. Long text is
/// cut to `limits.tool_output_chars`, the whole of it saved where the model can read it.
pub(crate) async fn render(server: &Server, tool: &str, result: CallToolResult, ctx: &ToolCtx) -> ToolOutput {
    use base64::Engine as _;
    let mut parts: Vec<String> = Vec::new();
    let mut attachments = Vec::new();
    let mut images = 0usize;
    for (i, block) in result.content.iter().enumerate() {
        match block {
            Content::Text { text } => parts.push(clean(server, text)),
            Content::Image { data, mime_type } => {
                let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data.trim()) else {
                    parts.push("[an image the server sent could not be decoded]".to_owned());
                    continue;
                };
                let label = format!("{} image, {}", clean(server, mime_type), human_size(bytes.len()));
                let Some(ext) = image_extension(mime_type) else {
                    parts.push(format!("[{label}: not a type codado shows]"));
                    continue;
                };
                if !ctx.supports_images {
                    parts.push(format!("[{label}: the current model cannot view images]"));
                    continue;
                }
                if bytes.len() as u64 > ctx.limits.max_attachment_bytes {
                    parts.push(format!("[{label}: larger than the attachment limit, not shown]"));
                    continue;
                }
                let name = format!("{}-{}-{}.{ext}", server.key.name, codado_mcp::names::sanitize(tool), i + 1);
                let source = format!("mcp:{}/{}", server.key.name, tool);
                match ctx.blobs.create_attachment(Some(&ctx.session_id), &name, mime_type, &bytes, Some(&source)).await {
                    Ok(meta) => {
                        images += 1;
                        parts.push(format!("[{label}: attached below]"));
                        attachments.push(meta);
                    }
                    Err(e) => parts.push(format!("[{label}: could not be attached: {e}]")),
                }
            }
            Content::Audio { data, mime_type } => {
                let size = data.len() / 4 * 3;
                parts.push(format!("[{} audio, about {}: not shown]", clean(server, mime_type), human_size(size)));
            }
            Content::ResourceLink { uri, name, title, description, mime_type, size } => {
                let mut line = format!("[resource: {}", clean(server, uri));
                let label = title.as_deref().filter(|t| !t.is_empty()).unwrap_or(name.as_str());
                if !label.is_empty() {
                    let _ = write!(line, " — {}", clean(server, label));
                }
                if let Some(m) = mime_type {
                    let _ = write!(line, " ({})", clean(server, m));
                }
                if let Some(s) = size {
                    let _ = write!(line, ", {}", human_size(usize::try_from(*s).unwrap_or(usize::MAX)));
                }
                line.push(']');
                if let Some(d) = description.as_deref().filter(|d| !d.trim().is_empty()) {
                    let _ = write!(line, "\n{}", clean(server, &cut(d, 500)));
                }
                parts.push(line);
            }
            Content::Resource { resource } => match (&resource.text, &resource.blob) {
                (Some(text), _) => parts.push(format!("[resource {}]\n{}", clean(server, &resource.uri), clean(server, text))),
                (None, Some(blob)) => parts.push(format!(
                    "[resource {}: binary{}, about {}]",
                    clean(server, &resource.uri),
                    resource.mime_type.as_deref().map(|m| format!(" {}", clean(server, m))).unwrap_or_default(),
                    human_size(blob.len() / 4 * 3)
                )),
                (None, None) => parts.push(format!("[resource {}]", clean(server, &resource.uri))),
            },
            Content::Unknown => parts.push("[a content block of a kind codado does not know]".to_owned()),
        }
    }
    let has_text = parts.iter().any(|p| !p.trim().is_empty());
    if !has_text && let Some(s) = &result.structured_content {
        parts.push(clean(server, &serde_json::to_string_pretty(s).unwrap_or_default()));
    }
    let mut content = parts.join("\n");
    if content.trim().is_empty() {
        content = if result.is_error { "Error: the tool failed without saying why.".to_owned() } else { "(no output)".to_owned() };
    }
    let mut metadata = json!({ "mcp": { "server": server.key.name, "tool": tool }, "images": images });
    let mut truncated = false;
    let cap = ctx.limits.tool_output_chars.max(2_000);
    if content.chars().count() > cap {
        let saved = save_full(ctx, &content).await;
        let note = match &saved {
            Some(p) => format!("full output saved to {}; read or grep it for the omitted part", p.display()),
            None => "the full output could not be saved".to_owned(),
        };
        content = codado_tools::truncate_middle(&content, cap, &note).0;
        truncated = true;
        if let Some(p) = saved {
            metadata["full_output_path"] = json!(p.display().to_string());
        }
    }
    let mut out = if result.is_error {
        let text = if content.starts_with("Error") { content } else { format!("Error from the MCP tool: {content}") };
        ToolOutput::error(text)
    } else {
        ToolOutput::ok(content)
    };
    out.metadata = metadata;
    out.truncated = truncated;
    out.attachments = attachments;
    out
}

/// Saves `text` in the session's saved-output folder; the path, or `None` when it could not be.
async fn save_full(ctx: &ToolCtx, text: &str) -> Option<PathBuf> {
    let root = ctx.policy.saved_outputs.clone()?;
    let session = ctx.session_id.as_str().to_owned();
    let dir = codado_tools::privdir::session_outputs_dir(&root, &session)?;
    let path = dir.join(format!("mcp-{}.log", crate::util::random_hex(6)));
    let (p, bytes) = (path.clone(), text.as_bytes().to_vec());
    let saved = tokio::task::spawn_blocking(move || {
        codado_tools::privdir::ensure_session_outputs_dir(&root, &session)?;
        codado_tools::privdir::create_private_file(&p, &bytes)
    })
    .await;
    matches!(saved, Ok(Ok(()))).then_some(path)
}

// ---- mcp_search -----------------------------------------------------------------------------

/// One tool `mcp_search` can find.
pub(crate) struct SearchEntry {
    pub qualified: String,
    pub server: String,
    pub tool: String,
    pub description: String,
    pub parameters: Value,
}

/// Loads MCP tools on demand (see `docs/MCP_PLAN.md` §5).
pub(crate) struct SearchTool {
    entries: Arc<Vec<SearchEntry>>,
    spec: ToolSpec,
}

/// Characters of the tool names listed in `mcp_search`'s description.
const LISTED_NAMES_CHARS: usize = 6_000;

impl SearchTool {
    /// `servers`: (name, instructions) of the servers whose tools are in `entries`.
    pub fn new(entries: Vec<SearchEntry>, servers: &[(String, Option<String>)]) -> Self {
        let mut d = String::from(
            "Find and load tools of the connected MCP servers. Their schemas are not in this request until you load them. \
             `query` takes keywords matched against tool names and descriptions (a word starting with `+` must be in the name), \
             or `select:<name>,<name>` to load exact tools. Loaded tools can be called from your next step on, for the rest of \
             the session. Load what the task needs, not everything.\n\nServers and their tools:",
        );
        let mut budget = LISTED_NAMES_CHARS;
        for (server, instructions) in servers {
            let tools: Vec<&str> = entries.iter().filter(|e| &e.server == server).map(|e| e.tool.as_str()).collect();
            let _ = write!(d, "\n- `{server}` ({} tool{}): ", tools.len(), if tools.len() == 1 { "" } else { "s" });
            let mut shown = 0;
            for t in &tools {
                if t.len() + 2 > budget {
                    break;
                }
                budget -= t.len() + 2;
                if shown > 0 {
                    d.push_str(", ");
                }
                d.push_str(t);
                shown += 1;
            }
            if shown < tools.len() {
                let _ = write!(d, "{}… and {} more (search to find them)", if shown > 0 { ", " } else { "" }, tools.len() - shown);
            }
            if let Some(text) = instructions {
                let _ = write!(d, "\n  Instructions from `{server}`: {}", cut(text.trim(), 1_000).replace('\n', "\n  "));
            }
        }
        let spec = ToolSpec {
            name: SEARCH_TOOL.to_owned(),
            description: d,
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keywords, or select:<name>,<name> for exact tool names (with or without the mcp__<server>__ prefix)." },
                    "max_results": { "type": "integer", "description": "How many tools to load at most (default 5, at most 20)." }
                },
                "required": ["query"]
            }),
        };
        Self { entries: Arc::new(entries), spec }
    }

    fn find(&self, query: &str, max: usize) -> Vec<&SearchEntry> {
        let query = query.trim();
        if let Some(list) = query.strip_prefix("select:") {
            let wanted: Vec<&str> = list.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
            return self
                .entries
                .iter()
                .filter(|e| wanted.iter().any(|w| w.eq_ignore_ascii_case(&e.qualified) || w.eq_ignore_ascii_case(&e.tool)))
                .take(20)
                .collect();
        }
        let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let mut scored: Vec<(usize, &SearchEntry)> = self
            .entries
            .iter()
            .filter_map(|e| {
                let name = e.qualified.to_lowercase();
                let desc = e.description.to_lowercase();
                let mut score = 0;
                for t in &terms {
                    if let Some(req) = t.strip_prefix('+') {
                        if !name.contains(req) {
                            return None;
                        }
                        score += 3;
                    } else if name.contains(t.as_str()) {
                        score += 3;
                    } else if desc.contains(t.as_str()) {
                        score += 1;
                    }
                }
                (score > 0).then_some((score, e))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.qualified.cmp(&b.1.qualified)));
        scored.into_iter().take(max).map(|(_, e)| e).collect()
    }
}

/// `name (type, required)` for each parameter of a schema.
fn parameters_line(schema: &Value) -> String {
    let required: Vec<&str> = schema.get("required").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let Some(props) = schema.get("properties").and_then(Value::as_object) else { return "none".to_owned() };
    if props.is_empty() {
        return "none".to_owned();
    }
    props
        .iter()
        .map(|(k, v)| {
            let ty = v.get("type").map(|t| t.as_str().map(str::to_owned).unwrap_or_else(|| t.to_string())).unwrap_or_else(|| "any".to_owned());
            if required.contains(&k.as_str()) { format!("{k} ({ty}, required)") } else { format!("{k} ({ty})") }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[async_trait]
impl Tool for SearchTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn kind(&self) -> ToolKind {
        // It only adds schemas to later requests: nothing reaches a server.
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        input.get("query").and_then(Value::as_str).map(|q| cut(q, 80))
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        PermissionInfo { title: "Load MCP tools".to_owned(), detail: input.get("query").and_then(Value::as_str).unwrap_or_default().to_owned(), pattern: Some("*".to_owned()) }
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    async fn run(&self, input: Value, _ctx: ToolCtx) -> ToolOutput {
        let Some(query) = input.get("query").and_then(Value::as_str).filter(|q| !q.trim().is_empty()) else {
            return ToolOutput::error("Error: `query` is required: keywords, or select:<name>,<name>.");
        };
        let max = input.get("max_results").and_then(Value::as_u64).map_or(5, |n| n.clamp(1, 20) as usize);
        let found = self.find(query, max);
        if found.is_empty() {
            return ToolOutput::ok(format!(
                "No MCP tool matches `{}`. Try other keywords, or select:<name> with a name from this tool's description.",
                cut(query, 200)
            ))
            .with_metadata(json!({ "mcp_load": [] }));
        }
        let mut text = format!("Loaded {} MCP tool{}; call {} from your next step:\n", found.len(), if found.len() == 1 { "" } else { "s" }, if found.len() == 1 { "it" } else { "them" });
        for e in &found {
            let _ = write!(text, "\n- {}: {}\n  Parameters: {}", e.qualified, cut(e.description.trim(), 500).replace('\n', "\n  "), parameters_line(&e.parameters));
        }
        let names: Vec<&str> = found.iter().map(|e| e.qualified.as_str()).collect();
        ToolOutput::ok(text).with_metadata(json!({ "mcp_load": names }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(server: &str, tool: &str, description: &str) -> SearchEntry {
        SearchEntry {
            qualified: codado_mcp::names::qualify(server, tool),
            server: server.into(),
            tool: tool.into(),
            description: description.into(),
            parameters: json!({"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]}),
        }
    }

    #[test]
    fn search_finds_by_name_description_and_exact_selection() {
        let t = SearchTool::new(
            vec![entry("gh", "get_issue", "Read one issue"), entry("gh", "create_issue", "Open an issue"), entry("db", "query", "Run SQL")],
            &[("gh".into(), None), ("db".into(), Some("Use read replicas.".into()))],
        );
        assert!(t.spec.description.contains("`gh` (2 tools): get_issue, create_issue"), "{}", t.spec.description);
        assert!(t.spec.description.contains("Use read replicas."));
        let names = |v: Vec<&SearchEntry>| v.into_iter().map(|e| e.qualified.clone()).collect::<Vec<_>>();
        assert_eq!(names(t.find("issue", 5)), ["mcp__gh__create_issue", "mcp__gh__get_issue"]);
        assert_eq!(names(t.find("sql", 5)), ["mcp__db__query"]);
        assert_eq!(names(t.find("+get issue", 5)), ["mcp__gh__get_issue"]);
        assert_eq!(names(t.find("select:mcp__db__query, create_issue", 5)), ["mcp__gh__create_issue", "mcp__db__query"]);
        assert!(t.find("nothing-like-this", 5).is_empty());
        assert_eq!(parameters_line(&t.entries[0].parameters), "id (integer, required)");
    }

    #[test]
    fn hidden_characters_are_the_invisible_and_bidirectional_ones() {
        for c in ['\u{200b}', '\u{202e}', '\u{2066}', '\u{feff}', '\u{e0041}', '\u{00ad}', '\u{2060}', '\u{1b}', '\r'] {
            assert!(hidden(c), "{:04x}", c as u32);
        }
        for c in ['a', 'é', '\n', '\t', '✓', '\u{fe0f}'] {
            assert!(!hidden(c), "{:04x}", c as u32);
        }
    }

    #[test]
    fn a_remote_tool_names_its_host() {
        let t = remote_target("https://Mcp.Example.com:8443/mcp?key=abc123").unwrap();
        assert_eq!(t.host, "mcp.example.com:8443");
        assert!(!t.url.contains("abc123"), "{}", t.url);
        assert_eq!(remote_target("https://mcp.example.com/mcp").unwrap().host, "mcp.example.com");
    }

    #[test]
    fn schemas_become_object_schemas() {
        assert_eq!(object_schema(&Value::Null), json!({"type": "object", "properties": {}}));
        assert_eq!(object_schema(&json!({"type": "object"})), json!({"type": "object", "properties": {}}));
        let s = json!({"type": "object", "properties": {"a": {"type": "string"}}});
        assert_eq!(object_schema(&s), s);
    }
}
