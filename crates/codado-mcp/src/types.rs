//! The MCP message payloads the client reads. Lenient: unknown fields are ignored, missing ones
//! take defaults, and unknown content types are kept as [`Content::Unknown`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The protocol revision codado asks for.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// Revisions codado can talk (a server may answer with an older one).
pub const SUPPORTED_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Implementation {
    pub name: String,
    pub version: String,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ServerCapabilities {
    pub tools: Option<Value>,
    pub resources: Option<Value>,
    pub prompts: Option<Value>,
    pub logging: Option<Value>,
    pub completions: Option<Value>,
}

impl ServerCapabilities {
    pub fn has_tools(&self) -> bool {
        self.tools.is_some()
    }
    pub fn has_resources(&self) -> bool {
        self.resources.is_some()
    }
    pub fn has_prompts(&self) -> bool {
        self.prompts.is_some()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct InitializeResult {
    pub protocol_version: String,
    pub capabilities: ServerCapabilities,
    pub server_info: Implementation,
    pub instructions: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolAnnotations {
    pub title: Option<String>,
    pub read_only_hint: Option<bool>,
    pub destructive_hint: Option<bool>,
    pub idempotent_hint: Option<bool>,
    pub open_world_hint: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolDef {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub input_schema: Value,
    pub output_schema: Option<Value>,
    pub annotations: Option<ToolAnnotations>,
}

impl ToolDef {
    /// The title to show: `title`, else the annotations' title.
    pub fn display_title(&self) -> Option<&str> {
        self.title.as_deref().or_else(|| self.annotations.as_ref().and_then(|a| a.title.as_deref())).filter(|t| !t.trim().is_empty())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ResourceContents {
    pub uri: String,
    pub mime_type: Option<String>,
    pub text: Option<String>,
    /// Base64.
    pub blob: Option<String>,
}

/// One block of a tool result (or of a prompt message).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    Text {
        #[serde(default)]
        text: String,
    },
    Image {
        #[serde(default)]
        data: String,
        #[serde(default, rename = "mimeType")]
        mime_type: String,
    },
    Audio {
        #[serde(default)]
        data: String,
        #[serde(default, rename = "mimeType")]
        mime_type: String,
    },
    ResourceLink {
        #[serde(default)]
        uri: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default, rename = "mimeType")]
        mime_type: Option<String>,
        #[serde(default)]
        size: Option<u64>,
    },
    Resource {
        #[serde(default)]
        resource: ResourceContents,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CallToolResult {
    #[serde(deserialize_with = "lenient_contents")]
    pub content: Vec<Content>,
    pub structured_content: Option<Value>,
    pub is_error: bool,
}

/// Content blocks one by one, so one block of an unexpected shape does not lose the others.
fn lenient_contents<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Content>, D::Error> {
    let raw = Vec::<Value>::deserialize(d).unwrap_or_default();
    Ok(raw.into_iter().map(|v| serde_json::from_value(v).unwrap_or(Content::Unknown)).collect())
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Resource {
    pub uri: String,
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub mime_type: Option<String>,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadResourceResult {
    pub contents: Vec<ResourceContents>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptArgument {
    pub name: String,
    pub description: Option<String>,
    pub required: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prompt {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub arguments: Vec<PromptArgument>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptMessage {
    #[serde(default)]
    pub role: String,
    pub content: Content,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GetPromptResult {
    pub description: Option<String>,
    pub messages: Vec<PromptMessage>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_results_keep_every_block_they_can_read() {
        let r: CallToolResult = serde_json::from_value(json!({
            "content": [
                {"type": "text", "text": "hi"},
                {"type": "image", "data": "AAAA", "mimeType": "image/png"},
                {"type": "resource_link", "uri": "file:///x", "name": "x"},
                {"type": "resource", "resource": {"uri": "test://a", "text": "body"}},
                {"type": "hologram", "data": 1},
                {"type": "text", "text": 5}
            ],
            "isError": true,
            "structuredContent": {"n": 1}
        }))
        .unwrap();
        assert!(r.is_error);
        assert_eq!(r.content.len(), 6);
        assert_eq!(r.content[0], Content::Text { text: "hi".into() });
        assert!(matches!(&r.content[1], Content::Image { mime_type, .. } if mime_type == "image/png"));
        assert!(matches!(&r.content[2], Content::ResourceLink { uri, .. } if uri == "file:///x"));
        assert!(matches!(&r.content[3], Content::Resource { resource } if resource.text.as_deref() == Some("body")));
        assert_eq!(r.content[4], Content::Unknown);
        assert_eq!(r.content[5], Content::Unknown, "a block of the wrong shape is kept as unknown");
        assert_eq!(r.structured_content, Some(json!({"n": 1})));
    }

    #[test]
    fn tool_definitions_read_annotations_and_titles() {
        let t: ToolDef = serde_json::from_value(json!({
            "name": "get", "inputSchema": {"type": "object"},
            "annotations": {"title": "Get it", "readOnlyHint": true}
        }))
        .unwrap();
        assert_eq!(t.display_title(), Some("Get it"));
        assert_eq!(t.annotations.unwrap().read_only_hint, Some(true));
    }
}
