//! What a person puts into a message from MCP servers: prompts and resources
//! (`list_mcp_context`, `get_mcp_prompt`, `read_mcp_resource`, `complete_mcp_argument`;
//! docs/MCP_PLAN.md §9).
//!
//! Nothing here reaches the model by itself. A prompt comes back as the text of the person's
//! message, a resource as attachments for it: both are in the message they then send, where they
//! can be seen. An attachment keeps where it came from (`mcp-resource:<server>:<uri>`), and the
//! model is told that it is data from that server (`converter::resource_label`).

use super::server::{Server, cut};
use super::tool::{clean, human_size, model_text};
use crate::converter::TEXT_ATTACHMENT_MAX_CHARS;
use crate::hub::{HubError, HubResult, SessionHub, validate_cwd};
use base64::Engine as _;
use codado_core::mcp::{
    ListMcpContextResult, MCP_RESOURCE_SOURCE, McpArgument, McpCompletionOf, McpCompletionResult, McpPromptInfo, McpPromptResult, McpResourceInfo,
    McpResourceResult, McpServerState, McpTemplateInfo,
};
use codado_core::{AttachmentMeta, SessionId};
use codado_mcp::types::{Content, ResourceContents};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// How long a server may take to answer a person who waits for it.
const ANSWER: Duration = Duration::from_secs(30);
/// Suggestions come while typing: late ones are of no use.
const SUGGEST: Duration = Duration::from_secs(5);
/// Entries of one kind (prompts, resources, templates) listed per server.
const MAX_LISTED: usize = 2_000;
const MAX_ARGUMENTS: usize = 64;
/// Characters of one argument value.
const MAX_VALUE_CHARS: usize = 100_000;
const DESCRIPTION_CHARS: usize = 500;
/// Suggested values shown (the protocol allows a server 100).
const MAX_VALUES: usize = 100;
/// Files one resource or prompt may bring.
const MAX_FILES: usize = 20;
/// Room for codado's own line at the end of a text that was cut.
const CUT_NOTE_CHARS: usize = 200;

fn title_of(server: &Server, t: Option<&str>) -> Option<String> {
    t.map(str::trim).filter(|t| !t.is_empty()).map(|t| clean(server, &cut(t, 200)))
}

fn description_of(server: &Server, d: Option<&str>) -> String {
    clean(server, &cut(d.map(str::trim).unwrap_or_default(), DESCRIPTION_CHARS))
}

/// A name or an address the client sends back as it is: one that holds a secret of the server is
/// left out of the lists (masked, it would not work; unmasked, it would be shown).
fn usable(server: &Server, id: &str) -> bool {
    !id.is_empty() && server.mask(id) == id
}

/// The name of an attached resource: what the server calls it, else the end of its address.
fn file_name(name: Option<&str>, uri: &str) -> String {
    let tail = uri.split(['?', '#']).next().unwrap_or_default().trim_end_matches('/').rsplit(['/', ':']).next().unwrap_or_default();
    crate::server::sanitize_name(Some(name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(tail)))
}

/// `1234567` as `1,234,567`.
fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Collects what a server sent as attachments, within the limits of attached files.
struct Collector<'a> {
    hub: &'a SessionHub,
    session: Option<&'a SessionId>,
    server: &'a Server,
    attachments: Vec<AttachmentMeta>,
    notes: Vec<String>,
    /// Characters of text still allowed: one resource (or prompt) takes at most what one attached
    /// file may.
    text_left: usize,
}

impl<'a> Collector<'a> {
    fn new(hub: &'a SessionHub, session: Option<&'a SessionId>, server: &'a Server) -> Self {
        Self { hub, session, server, attachments: Vec::new(), notes: Vec::new(), text_left: TEXT_ATTACHMENT_MAX_CHARS }
    }

    async fn store(&mut self, name: &str, mime: &str, uri: &str, bytes: &[u8]) -> Result<(), String> {
        let source = format!("{MCP_RESOURCE_SOURCE}{}:{}", self.server.key.name, clean(self.server, &cut(uri, 2_000)));
        let meta = self
            .hub
            .inner
            .blobs
            .create_attachment(self.session, name, mime, bytes, Some(&source))
            .await
            .map_err(|e| format!("could not store {name}: {e}"))?;
        self.attachments.push(meta);
        Ok(())
    }

    async fn text(&mut self, name: &str, mime: &str, uri: &str, text: &str) -> Result<(), String> {
        let text = clean(self.server, text);
        let total = text.chars().count();
        if total <= self.text_left {
            self.text_left -= total;
            return self.store(name, mime, uri, text.as_bytes()).await;
        }
        let keep = self.text_left.saturating_sub(CUT_NOTE_CHARS);
        self.text_left = 0;
        if keep == 0 {
            self.notes.push(format!("{name} was left out: the texts before it reached the limit of {} characters.", grouped(TEXT_ATTACHMENT_MAX_CHARS)));
            return Ok(());
        }
        let mut kept: String = text.chars().take(keep).collect();
        kept.push_str(&format!("\n[cut by codado: the first {} of {} characters]", grouped(keep), grouped(total)));
        self.notes.push(format!("{name} is long: only its first {} of {} characters are attached.", grouped(keep), grouped(total)));
        self.store(name, mime, uri, kept.as_bytes()).await
    }

    async fn bytes(&mut self, name: &str, mime: &str, uri: &str, base64: &str) -> Result<(), String> {
        let max = self.hub.inner.config().limits.max_attachment_bytes;
        // Judged before decoding: a huge one is not decoded just to be refused.
        let size = base64.len() / 4 * 3;
        if size as u64 > max.saturating_add(3) {
            return Err(format!(
                "{name} is too large: {} (attachments may have {})",
                human_size(size),
                human_size(usize::try_from(max).unwrap_or(usize::MAX))
            ));
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(base64.trim()).map_err(|_| format!("{name} could not be decoded"))?;
        // A text sent as bytes has the limits (and the cleaning) of a text.
        if !mime.starts_with("image/") && !bytes.contains(&0)
            && let Ok(text) = std::str::from_utf8(&bytes)
        {
            return self.text(name, mime, uri, text).await;
        }
        self.store(name, mime, uri, &bytes).await?;
        if matches!(self.attachments.last(), Some(a) if a.kind == codado_core::AttachmentKind::Binary) {
            self.notes.push(format!("{name} is not text or a picture: the model is told only its name, type and size."));
        }
        Ok(())
    }

    /// One `contents` entry of a resource. `name`: what the server calls the resource.
    async fn resource(&mut self, name: Option<&str>, asked: &str, c: &ResourceContents) -> Result<(), String> {
        let uri = if c.uri.is_empty() { asked } else { c.uri.as_str() };
        let name = clean(self.server, &file_name(name, uri));
        if self.attachments.len() >= MAX_FILES {
            let note = format!("Only the first {MAX_FILES} files are attached.");
            if !self.notes.contains(&note) {
                self.notes.push(note);
            }
            return Ok(());
        }
        let mime = c.mime_type.as_deref().map(|m| clean(self.server, &cut(m, 100)).to_ascii_lowercase()).unwrap_or_default();
        match (&c.text, &c.blob) {
            (Some(text), _) => self.text(&name, if mime.is_empty() { "text/plain" } else { &mime }, uri, text).await,
            (None, Some(blob)) => self.bytes(&name, &mime, uri, blob).await,
            (None, None) => Ok(()),
        }
    }
}

impl SessionHub {
    /// The directory the request is about: the session's, or the one a new chat would start in.
    async fn context_dir(&self, session: Option<&SessionId>, cwd: Option<&str>) -> HubResult<Option<PathBuf>> {
        Ok(match (session, cwd) {
            (Some(id), _) => Some(self.session_cwd(id).await?.into()),
            (None, Some(cwd)) => Some(validate_cwd(cwd).await?.into()),
            (None, None) => None,
        })
    }

    /// The server `name` means there: one of the user's, or an approved one of the project. `used`:
    /// for a prompt or resource the person asked for, so it may know the folder (`roots`).
    async fn context_server(&self, session: Option<&SessionId>, cwd: Option<&str>, name: &str, used: bool) -> HubResult<Arc<Server>> {
        let dir = self.context_dir(session, cwd).await?;
        let (servers, pending) = self.inner.mcp.visible(dir.as_deref());
        let server = servers.into_iter().find(|s| s.key.name == name).ok_or_else(|| {
            HubError::Invalid(if pending.iter().any(|p| p == name) {
                format!("{name} waits for your approval (Settings › MCP).")
            } else {
                format!("There is no MCP server {name} here.")
            })
        })?;
        if used && let Some(dir) = &dir {
            server.add_root(dir);
        }
        server.ensure_started();
        Ok(server)
    }

    /// Prompts and resources of the running servers of a session, or of a directory. Approved
    /// servers that do not run yet are started: a new session has started none. They are not told the
    /// folder for that.
    pub async fn list_mcp_context(&self, session: Option<&SessionId>, cwd: Option<&str>) -> HubResult<ListMcpContextResult> {
        let dir = self.context_dir(session, cwd).await?;
        let mut out = ListMcpContextResult::default();
        for s in self.inner.mcp.visible(dir.as_deref()).0 {
            let server = || s.key.name.clone();
            s.ensure_started();
            if s.state() == McpServerState::Starting {
                out.starting.push(server());
                continue;
            }
            if s.lists_pending() {
                out.starting.push(server());
            }
            let (lists, completes) = (s.lists(), s.completes());
            out.prompts.extend(lists.prompts.iter().filter(|p| usable(&s, &p.name)).take(MAX_LISTED).map(|p| McpPromptInfo {
                server: server(),
                name: p.name.clone(),
                title: title_of(&s, p.title.as_deref()),
                description: description_of(&s, p.description.as_deref()),
                arguments: p
                    .arguments
                    .iter()
                    .filter(|a| usable(&s, &a.name))
                    .take(MAX_ARGUMENTS)
                    .map(|a| McpArgument {
                        name: a.name.clone(),
                        title: title_of(&s, a.title.as_deref()),
                        description: description_of(&s, a.description.as_deref()),
                        required: a.required.unwrap_or(false),
                    })
                    .collect(),
                completes,
            }));
            out.resources.extend(lists.resources.iter().filter(|r| usable(&s, &r.uri)).take(MAX_LISTED).map(|r| McpResourceInfo {
                server: server(),
                uri: r.uri.clone(),
                name: clean(&s, &cut(&r.name, 200)),
                title: title_of(&s, r.title.as_deref()),
                description: description_of(&s, r.description.as_deref()),
                mime: title_of(&s, r.mime_type.as_deref()),
                size: r.size,
            }));
            out.templates.extend(lists.templates.iter().filter(|t| usable(&s, &t.uri_template)).take(MAX_LISTED).map(|t| McpTemplateInfo {
                server: server(),
                uri_template: t.uri_template.clone(),
                name: clean(&s, &cut(&t.name, 200)),
                title: title_of(&s, t.title.as_deref()),
                description: description_of(&s, t.description.as_deref()),
                mime: title_of(&s, t.mime_type.as_deref()),
                completes,
            }));
        }
        Ok(out)
    }

    /// Fills in a prompt: the text and attachments of the message the person then sends.
    pub async fn get_mcp_prompt(
        &self,
        session: Option<&SessionId>,
        cwd: Option<&str>,
        server: &str,
        name: &str,
        arguments: &BTreeMap<String, String>,
    ) -> HubResult<McpPromptResult> {
        if arguments.len() > MAX_ARGUMENTS || arguments.values().any(|v| v.chars().count() > MAX_VALUE_CHARS) {
            return Err(HubError::Invalid("That is too much text for an argument; attach it as a file instead.".into()));
        }
        let s = self.context_server(session, cwd, server, true).await?;
        let client = s.connection(ANSWER).await.map_err(HubError::Invalid)?;
        let failed = |why: String| HubError::Invalid(format!("{server} could not fill in {}: {why}", clean(&s, &cut(name, 200))));
        let prompt = client.get_prompt(name, json!(arguments), ANSWER).await.map_err(|e| failed(s.plain_error(&e)))?;
        let mut files = Collector::new(self, session, &s);
        // Whose line it is matters only in an example conversation.
        let dialogue = prompt.messages.iter().any(|m| m.role == "assistant");
        let mut parts: Vec<String> = Vec::new();
        for m in &prompt.messages {
            match &m.content {
                Content::Text { text } => {
                    let text = model_text(&s, text.trim());
                    if text.is_empty() {
                        continue;
                    }
                    parts.push(match (dialogue, m.role == "assistant") {
                        (false, _) => text,
                        (true, true) => format!("Assistant: {text}"),
                        (true, false) => format!("User: {text}"),
                    });
                }
                Content::Resource { resource } => files.resource(None, "resource", resource).await.map_err(&failed)?,
                Content::Image { data, mime_type } => {
                    let picture = ResourceContents { uri: format!("prompt/{name}"), mime_type: Some(mime_type.clone()), text: None, blob: Some(data.clone()) };
                    files.resource(None, "picture", &picture).await.map_err(&failed)?;
                }
                Content::ResourceLink { uri, .. } => parts.push(format!("[resource: {}]", model_text(&s, uri))),
                Content::Audio { .. } => files.notes.push("The prompt has a sound in it, which was left out.".into()),
                Content::Unknown => files.notes.push("The prompt has a part codado does not know, which was left out.".into()),
            }
        }
        let mut text = parts.join("\n\n");
        let total = text.chars().count();
        if total > TEXT_ATTACHMENT_MAX_CHARS {
            text = text.chars().take(TEXT_ATTACHMENT_MAX_CHARS).collect();
            files.notes.push(format!(
                "The prompt is long: only its first {} of {} characters are used.",
                grouped(TEXT_ATTACHMENT_MAX_CHARS),
                grouped(total)
            ));
        }
        if text.is_empty() && files.attachments.is_empty() {
            return Err(failed("it came back empty".into()));
        }
        Ok(McpPromptResult { text, attachments: files.attachments, notes: files.notes })
    }

    /// Reads a resource now (so always as it is now) into attachments for the next message.
    pub async fn read_mcp_resource(&self, session: Option<&SessionId>, cwd: Option<&str>, server: &str, uri: &str) -> HubResult<McpResourceResult> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err(HubError::Invalid("Which resource? Its address is empty.".into()));
        }
        let s = self.context_server(session, cwd, server, true).await?;
        let client = s.connection(ANSWER).await.map_err(HubError::Invalid)?;
        let lists = s.lists();
        let name = lists.resources.iter().find(|r| r.uri == uri).map(|r| r.name.clone());
        let label = clean(&s, &file_name(name.as_deref(), uri));
        let failed = |why: String| HubError::Invalid(format!("{server} could not read {label}: {why}"));
        let read = client.read_resource(uri, ANSWER).await.map_err(|e| failed(s.plain_error(&e)))?;
        let mut files = Collector::new(self, session, &s);
        let several = read.contents.len() > 1;
        for c in &read.contents {
            // A folder comes as several files, each with an address of its own.
            files.resource(name.as_deref().filter(|_| !several), uri, c).await.map_err(&failed)?;
        }
        if files.attachments.is_empty() {
            return Err(failed("it sent nothing".into()));
        }
        Ok(McpResourceResult { attachments: files.attachments, notes: files.notes })
    }

    /// Values for an argument, while it is typed. A server that has none (or fails) suggests
    /// nothing: the field takes any text.
    pub async fn complete_mcp_argument(
        &self,
        session: Option<&SessionId>,
        cwd: Option<&str>,
        server: &str,
        of: McpCompletionOf,
    ) -> HubResult<McpCompletionResult> {
        let reference = match (&of.prompt, &of.template) {
            (Some(name), None) => json!({ "type": "ref/prompt", "name": name }),
            (None, Some(uri)) => json!({ "type": "ref/resource", "uri": uri }),
            _ => return Err(HubError::Invalid("complete_mcp_argument takes a prompt or a template".into())),
        };
        let s = self.context_server(session, cwd, server, false).await?;
        if s.state() != McpServerState::Ready || !s.completes() {
            return Ok(McpCompletionResult::default());
        }
        let client = s.connection(SUGGEST).await.map_err(HubError::Invalid)?;
        let known: BTreeMap<&String, &String> = of.arguments.iter().filter(|(k, v)| **k != of.argument && !v.is_empty()).collect();
        let values = match client.complete(reference, &of.argument, &of.value, json!(known), SUGGEST).await {
            Ok(c) => c.values,
            Err(e) => {
                tracing::debug!(server = %s.key.name, "no suggestions: {}", s.plain_error(&e));
                Vec::new()
            }
        };
        // A value is used as it is shown: one that would have to be changed to be shown is left out.
        Ok(McpCompletionResult { values: values.into_iter().filter(|v| !v.is_empty() && clean(&s, v) == *v).take(MAX_VALUES).collect() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resource_is_named_by_the_server_or_by_the_end_of_its_address() {
        assert_eq!(file_name(Some("Notes.md"), "x://a/b"), "Notes.md");
        assert_eq!(file_name(Some("  "), "file:///src/main.rs"), "main.rs");
        assert_eq!(file_name(None, "db://tables/users/?limit=5"), "users");
        assert_eq!(file_name(None, "memo:today"), "today");
        assert_eq!(file_name(Some("../../etc/passwd"), "x://a"), "passwd");
        assert_eq!(file_name(None, ""), "attachment");
    }

    #[test]
    fn numbers_are_grouped() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }
}
