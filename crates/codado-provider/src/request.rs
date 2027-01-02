//! `ChatRequest` → OpenAI-compatible JSON body, with per-profile thinking/effort parameters and
//! the reasoning round-trip policy.

use crate::discovery::{EffortSupport, ReasoningCaps};
use crate::profile::{ProviderProfile, ReasoningCarrier, ReasoningRoundtrip, ThinkingStyle};
use codado_core::chat::{ChatMessage, ChatRequest, ContentPart, ToolSpec};
use codado_core::{Effort, ModelInfo};
use serde_json::{Map, Value, json};

/// What the request builder knows about the target model.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ModelHints<'a> {
    pub info: Option<&'a ModelInfo>,
    /// Raw reasoning capabilities (OpenRouter `reasoning` object), when discovered.
    pub caps: Option<&'a ReasoningCaps>,
}

pub(crate) fn build_body(profile: &ProviderProfile, hints: ModelHints<'_>, req: &ChatRequest) -> Value {
    let model = hints.info;
    let mut body = Map::new();
    body.insert("model".into(), Value::String(req.model.clone()));
    body.insert("messages".into(), Value::Array(build_messages(profile, req)));
    body.insert("stream".into(), Value::Bool(true));
    if profile.stream_options {
        body.insert("stream_options".into(), json!({ "include_usage": true }));
    }
    if !req.tools.is_empty() {
        body.insert("tools".into(), Value::Array(req.tools.iter().map(tool_json).collect()));
        if profile.tool_stream {
            body.insert("tool_stream".into(), Value::Bool(true));
        }
        if profile.tool_choice_auto {
            body.insert("tool_choice".into(), Value::from("auto"));
        }
    }
    if let Some(n) = req.max_tokens.or(profile.default_max_tokens) {
        body.insert(profile.max_tokens_field.into(), Value::from(clamp_max_tokens(n, profile, model)));
    }
    if profile.session_affinity {
        let key = match req.session_key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            Some(k) => truncate_chars(k, 256).to_owned(),
            None => session_key(req),
        };
        body.insert("session_id".into(), Value::String(key));
    }
    if let (Some(field), Some(user)) = (profile.user_id_field, req.user_id.as_deref().map(str::trim)) {
        // GLM documents 6..=128 characters; DeepSeek ≤512; OpenRouter is lenient.
        let len = user.chars().count();
        let ok = match profile.thinking {
            ThinkingStyle::Glm => (6..=128).contains(&len),
            _ => (1..=512).contains(&len),
        };
        if ok {
            body.insert(field.into(), Value::from(user));
        }
    }
    if profile.require_parameters {
        body.insert("provider".into(), json!({ "require_parameters": true }));
    }
    let thinking = apply_thinking(&mut body, profile, hints, &req.model, req.effort);
    if let Some(t) = req.temperature.filter(|t| t.is_finite()) {
        // deepseek.md §2.1: temperature is ignored in thinking mode; only send it when off.
        let ignored = profile.thinking == ThinkingStyle::Deepseek && thinking;
        if !ignored {
            let t = f64::from(t.clamp(0.0, profile.max_temperature));
            body.insert("temperature".into(), Value::from((t * 1e4).round() / 1e4));
        }
    }
    let mut body = Value::Object(body);
    merge_json(&mut body, &req.extra);
    body
}

fn build_messages(profile: &ProviderProfile, req: &ChatRequest) -> Vec<Value> {
    let mut out = Vec::with_capacity(req.messages.len() + 1);
    if !req.system.is_empty() {
        out.push(json!({ "role": "system", "content": req.system }));
    }
    let last_user = req.messages.iter().rposition(|m| matches!(m, ChatMessage::User { .. }));
    for (i, msg) in req.messages.iter().enumerate() {
        match msg {
            ChatMessage::User { content } => {
                out.push(json!({ "role": "user", "content": user_content(content) }));
            }
            ChatMessage::Assistant { reasoning, text, tool_calls } => {
                let text = text.as_deref().unwrap_or_default();
                // Strict APIs (such as DeepSeek) reject assistant messages where both content
                // and tool_calls are empty ("model output must contain either output text or tool calls, these cannot both be empty").
                if tool_calls.is_empty() && text.trim().is_empty() {
                    continue;
                }
                let mut o = Map::new();
                o.insert("role".into(), Value::from("assistant"));
                let send_reasoning = match profile.reasoning_roundtrip {
                    ReasoningRoundtrip::Never => false,
                    ReasoningRoundtrip::Always => true,
                    ReasoningRoundtrip::CurrentTurn => last_user.is_none_or(|u| i > u),
                };
                let replay = reasoning.as_deref().filter(|r| send_reasoning && !r.is_empty());
                let content = match replay {
                    Some(r) if profile.reasoning_carrier == ReasoningCarrier::ThinkChunk => think_chunk_content(r, text),
                    _ if !text.is_empty() => Value::from(text),
                    _ if profile.null_content_with_tool_calls && !tool_calls.is_empty() => Value::Null,
                    _ => Value::from(""),
                };
                o.insert("content".into(), content);
                if send_reasoning && profile.reasoning_carrier == ReasoningCarrier::Field {
                    match replay {
                        Some(r) => {
                            o.insert(profile.reasoning_field.into(), Value::from(r));
                        }
                        None if profile.blank_reasoning => {
                            o.insert(profile.reasoning_field.into(), Value::from(""));
                        }
                        None => {}
                    }
                }
                if !tool_calls.is_empty() {
                    let calls = tool_calls
                        .iter()
                        .map(|c| {
                            // Arguments are echoed byte-for-byte (prefix caching); only a call
                            // that never produced any gets "{}" so the history stays valid JSON.
                            let args = if c.arguments.trim().is_empty() { "{}" } else { c.arguments.as_str() };
                            let mut call = json!({ "id": wire_call_id(profile, &c.id), "type": "function", "function": { "name": c.name, "arguments": args } });
                            if profile.echo_tool_call_extra {
                                echo_extra(&mut call, &c.extra);
                            }
                            call
                        })
                        .collect();
                    o.insert("tool_calls".into(), Value::Array(calls));
                }
                out.push(Value::Object(o));
            }
            ChatMessage::Tool { call_id, content } => {
                out.push(json!({ "role": "tool", "tool_call_id": wire_call_id(profile, call_id), "content": content }));
            }
        }
    }
    out
}

/// An assistant `content` that carries its reasoning ([`ReasoningCarrier::ThinkChunk`]): the
/// thinking chunk, then the answer's text chunk, left out when there is no text (a message that
/// went straight to tool calls), so no empty chunk is invented.
fn think_chunk_content(reasoning: &str, text: &str) -> Value {
    let mut chunks = vec![json!({ "type": "thinking", "thinking": [{ "type": "text", "text": reasoning }] })];
    if !text.is_empty() {
        chunks.push(json!({ "type": "text", "text": text }));
    }
    Value::Array(chunks)
}

/// Adds a call's opaque extras (fields the provider sent with it, such as Gemini's
/// `extra_content`) to the wire call unchanged; they never replace the call's own fields.
fn echo_extra(call: &mut Value, extra: &Value) {
    let (Value::Object(call), Value::Object(extra)) = (call, extra) else { return };
    for (k, v) in extra {
        if !matches!(k.as_str(), "id" | "type" | "function") {
            call.insert(k.clone(), v.clone());
        }
    }
}

/// A tool-call id as the provider accepts it: unchanged, or (for `Alnum9`) nine letters and
/// digits: an id of that shape passes through, any other is hashed (FNV-1a) into one, the same in
/// the call and in its result, and stable across requests (the cached prefix stays identical).
fn wire_call_id<'a>(profile: &ProviderProfile, id: &'a str) -> std::borrow::Cow<'a, str> {
    use crate::profile::ToolCallIds;
    if profile.tool_call_ids == ToolCallIds::AsIs || (id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric())) {
        return std::borrow::Cow::Borrowed(id);
    }
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in id.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let mut out = String::with_capacity(9);
    for _ in 0..9 {
        out.push(char::from(ALPHABET[(h % 62) as usize]));
        h /= 62;
        if h == 0 {
            h = 0x9e37_79b9_7f4a_7c15;
        }
    }
    std::borrow::Cow::Owned(out)
}

/// Text-only content becomes a plain string (multiple text parts joined by a blank line);
/// anything with an image becomes the content-part array with base64 `data:` URIs.
fn user_content(parts: &[ContentPart]) -> Value {
    let text_only = parts.iter().all(|p| matches!(p, ContentPart::Text { .. }));
    if text_only {
        let mut texts = parts.iter().filter_map(|p| match p {
            ContentPart::Text { text } if !text.is_empty() => Some(text.as_str()),
            _ => None,
        });
        let first = texts.next().unwrap_or_default();
        let Some(second) = texts.next() else { return Value::from(first) };
        let mut joined = String::with_capacity(first.len() + second.len() + 2);
        joined.push_str(first);
        for t in std::iter::once(second).chain(texts) {
            joined.push_str("\n\n");
            joined.push_str(t);
        }
        return Value::String(joined);
    }
    Value::Array(
        parts
            .iter()
            .filter_map(|p| match p {
                ContentPart::Text { text } if text.is_empty() => None,
                ContentPart::Text { text } => Some(json!({ "type": "text", "text": text })),
                ContentPart::Image { mime, data_base64 } => {
                    Some(json!({ "type": "image_url", "image_url": { "url": data_uri(mime, data_base64) } }))
                }
            })
            .collect(),
    )
}

fn data_uri(mime: &str, data_base64: &str) -> String {
    if data_base64.starts_with("data:") {
        return data_base64.to_owned();
    }
    let mime = if mime.trim().is_empty() { "image/png" } else { mime.trim() };
    let mut s = String::with_capacity(data_base64.len() + mime.len() + 13);
    s.push_str("data:");
    s.push_str(mime);
    s.push_str(";base64,");
    s.push_str(data_base64);
    s
}

fn tool_json(t: &ToolSpec) -> Value {
    let parameters =
        if t.parameters.is_null() { json!({ "type": "object", "properties": {} }) } else { t.parameters.clone() };
    json!({
        "type": "function",
        "function": { "name": t.name, "description": t.description, "parameters": parameters },
    })
}

fn clamp_max_tokens(n: u32, profile: &ProviderProfile, model: Option<&ModelInfo>) -> u32 {
    let mut n = n.max(1);
    if let Some(cap) = profile.max_tokens_cap {
        n = n.min(cap);
    }
    if let Some(m) = model.filter(|m| m.max_output_tokens > 0) {
        n = n.min(u32::try_from(m.max_output_tokens).unwrap_or(u32::MAX));
    }
    n
}

pub(crate) fn effort_str(e: Effort) -> &'static str {
    match e {
        Effort::Off => "none",
        Effort::Low => "low",
        Effort::High => "high",
        Effort::Max => "max",
    }
}

fn truncate_chars(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// A stable per-conversation key for sticky routing when the caller does not pass
/// `extra.session_id`: FNV-1a over the system prompt and the first user message, which never
/// change within a session (history is append-only) and differ between sessions.
fn session_key(req: &ChatRequest) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = OFFSET;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            h ^= u64::from(*b);
            h = h.wrapping_mul(PRIME);
        }
        h ^= 0xff;
        h = h.wrapping_mul(PRIME);
    };
    feed(req.system.as_bytes());
    if let Some(ChatMessage::User { content }) = req.messages.iter().find(|m| matches!(m, ChatMessage::User { .. })) {
        for part in content {
            match part {
                ContentPart::Text { text } => feed(text.as_bytes()),
                // Hashing megabytes of base64 per request buys nothing: length + head suffice.
                ContentPart::Image { mime, data_base64 } => {
                    feed(mime.as_bytes());
                    feed(&data_base64.len().to_le_bytes());
                    feed(&data_base64.as_bytes()[..data_base64.len().min(256)]);
                }
            }
        }
    }
    format!("codado-{h:016x}")
}

/// Inserts the thinking/effort parameters; returns whether thinking is enabled.
fn apply_thinking(
    body: &mut Map<String, Value>,
    profile: &ProviderProfile,
    hints: ModelHints<'_>,
    model_id: &str,
    effort: Effort,
) -> bool {
    let model = hints.info;
    match profile.thinking {
        ThinkingStyle::Deepseek => {
            // deepseek.md §9.4: always explicit (the server default is thinking on).
            if effort == Effort::Off {
                body.insert("thinking".into(), json!({ "type": "disabled" }));
                false
            } else {
                body.insert("thinking".into(), json!({ "type": "enabled" }));
                body.insert("reasoning_effort".into(), Value::from(effort_str(effort)));
                true
            }
        }
        ThinkingStyle::Glm => {
            let enabled = json!({ "type": "enabled", "clear_thinking": false });
            match glm_version(model_id) {
                // glm.md §3.2/§9.4: 5.3+ always thinks; "disabled" is a 400 (code 1210).
                Some(v) if v >= (5, 3) => {
                    let e = if effort == Effort::Off { Effort::Low } else { effort };
                    body.insert("thinking".into(), enabled);
                    body.insert("reasoning_effort".into(), Value::from(effort_str(e)));
                    true
                }
                Some((5, 2)) if effort != Effort::Off => {
                    // Only high and max are distinct on 5.2.
                    let e = if effort == Effort::Max { Effort::Max } else { Effort::High };
                    body.insert("thinking".into(), enabled);
                    body.insert("reasoning_effort".into(), Value::from(effort_str(e)));
                    true
                }
                _ if effort == Effort::Off => {
                    body.insert("thinking".into(), json!({ "type": "disabled" }));
                    false
                }
                _ => {
                    body.insert("thinking".into(), enabled);
                    true
                }
            }
        }
        ThinkingStyle::Openrouter => {
            let derived;
            let caps = match hints.caps {
                Some(c) => Some(c),
                None => {
                    derived = model.and_then(ReasoningCaps::from_model_info);
                    derived.as_ref()
                }
            };
            match (caps, model) {
                (Some(caps), _) => {
                    let (value, on) = openrouter_reasoning(caps, effort);
                    body.insert("reasoning".into(), value);
                    on
                }
                // Known model without reasoning: never send the parameter (with
                // require_parameters it would filter out every endpoint).
                (None, Some(_)) => false,
                // Unknown model (in no list, not even the full discovery index): no way to tell
                // whether "none" is allowed (a 400 on mandatory-reasoning models), and with
                // require_parameters a `reasoning` the model lacks makes OpenRouter answer 404
                // "No endpoints found" to every request. Leave the model's default instead.
                (None, None) if effort == Effort::Off || profile.require_parameters => false,
                (None, None) => {
                    body.insert("reasoning".into(), json!({ "effort": effort_str(effort) }));
                    true
                }
            }
        }
        ThinkingStyle::OpenaiEffort => {
            if let Some(m) = model
                && m.supports_reasoning
                && effort != Effort::Off
                && m.effort_levels.contains(&effort)
            {
                body.insert("reasoning_effort".into(), Value::from(effort_str(effort)));
            }
            effort != Effort::Off
        }
    }
}

/// openrouter.md §3.2/§9.3: the `reasoning` object for a model's advertised capabilities.
/// Returns the value and whether reasoning is on.
fn openrouter_reasoning(caps: &ReasoningCaps, effort: Effort) -> (Value, bool) {
    if caps.efforts == EffortSupport::OnOff {
        let on = !(effort == Effort::Off && !caps.mandatory);
        return (json!({ "enabled": on }), on);
    }
    let pick = |candidates: &[&'static str], fallback: &'static str| {
        candidates.iter().copied().find(|c| caps.accepts(c)).unwrap_or(fallback)
    };
    let level = match effort {
        Effort::Off if !caps.mandatory && caps.accepts("none") => "none",
        // Mandatory reasoning: Off becomes the lightest level instead of a 400.
        Effort::Off | Effort::Low => pick(&["low", "minimal"], "high"),
        Effort::High => "high",
        Effort::Max => pick(&["max", "xhigh"], "high"),
    };
    (json!({ "effort": level }), level != "none")
}

/// `glm-5.3-flash` → (5, 3); `glm-5-turbo` → (5, 0); anything else → None.
pub(crate) fn glm_version(model: &str) -> Option<(u32, u32)> {
    let lower = model.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let rest = name.strip_prefix("glm-")?;
    let num: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let mut it = num.split('.');
    let major = it.next()?.parse().ok()?;
    let minor = it.next().and_then(|m| m.parse().ok()).unwrap_or(0);
    Some((major, minor))
}

/// Deep merge: objects merge recursively, `null` deletes a key, anything else replaces.
pub(crate) fn merge_json(base: &mut Value, patch: &Value) {
    let (Value::Object(b), Value::Object(p)) = (base, patch) else { return };
    for (k, v) in p {
        if v.is_null() {
            b.remove(k);
            continue;
        }
        match b.get_mut(k) {
            Some(existing) if existing.is_object() && v.is_object() => merge_json(existing, v),
            _ => {
                b.insert(k.clone(), v.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_choose_the_output_limit_field_and_mistral_gets_nine_character_ids() {
        use codado_core::chat::{ChatMessage, ChatRequest, ChatToolCall};
        use codado_core::config::{ProfileKind, ProviderConfig};
        let profile = |preset: &str| ProviderProfile::for_config(&ProviderConfig { profile: ProfileKind::OpenaiCompat, preset: Some(preset.into()), ..ProviderConfig::default() });
        let req = ChatRequest {
            model: "m".into(),
            system: String::new(),
            messages: vec![
                ChatMessage::Assistant {
                    reasoning: None,
                    text: None,
                    tool_calls: vec![ChatToolCall { id: "call_00_abcdef".into(), name: "read".into(), arguments: "{}".into(), extra: Value::Null }, ChatToolCall { id: "Ab3dE6gH9".into(), name: "read".into(), arguments: "{}".into(), extra: Value::Null }],
                },
                ChatMessage::Tool { call_id: "call_00_abcdef".into(), content: "x".into() },
                ChatMessage::Tool { call_id: "Ab3dE6gH9".into(), content: "y".into() },
            ],
            tools: Vec::new(),
            max_tokens: Some(1000),
            effort: Effort::Off,
            temperature: None,
            user_id: None,
            session_key: None,
            extra: Value::Null,
        };
        let openai = build_body(&profile("openai"), ModelHints::default(), &req);
        assert_eq!(openai["max_completion_tokens"], 1000);
        assert!(openai.get("max_tokens").is_none());
        let mistral = build_body(&profile("mistral"), ModelHints::default(), &req);
        assert_eq!(mistral["max_tokens"], 1000);
        assert!(mistral.get("stream_options").is_none());
        let call_ids: Vec<&str> = mistral["messages"][0]["tool_calls"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert!(call_ids.iter().all(|id| id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric())), "{call_ids:?}");
        assert_eq!(call_ids[1], "Ab3dE6gH9", "a valid id passes through");
        assert_eq!(mistral["messages"][1]["tool_call_id"], call_ids[0], "the result names the same id as the call");
        assert_eq!(mistral["messages"][2]["tool_call_id"], "Ab3dE6gH9");
        let again = build_body(&profile("mistral"), ModelHints::default(), &req);
        assert_eq!(again["messages"], mistral["messages"], "stable across requests");
        let generic = build_body(&ProviderProfile::for_kind(ProfileKind::OpenaiCompat), ModelHints::default(), &req);
        assert_eq!(generic["messages"][0]["tool_calls"][0]["id"], "call_00_abcdef");
    }

    #[test]
    fn gemini_thought_signatures_round_trip_and_other_bodies_stay_byte_identical() {
        use crate::translate::{StreamTranslator, TranslateOptions};
        use codado_core::chat::{ChatToolCall, StreamEvent};
        use codado_core::config::{ProfileKind, ProviderConfig};
        let preset = |id: &str| {
            ProviderProfile::for_config(&ProviderConfig {
                profile: ProfileKind::OpenaiCompat,
                preset: Some(id.into()),
                ..ProviderConfig::default()
            })
        };

        // Gemini's answer: two parallel calls, only the first signed.
        let sig = json!({"google": {"thought_signature": "CiQBjz1rX3sig=="}});
        let chunk = json!({"choices": [{"delta": {"role": "assistant", "tool_calls": [
            {"extra_content": sig, "function": {"arguments": "{\"path\":\"a.rs\"}", "name": "read"}, "id": "function-call-1", "type": "function"},
            {"function": {"arguments": "{}", "name": "list"}, "id": "function-call-2", "type": "function"},
        ]}, "finish_reason": "tool_calls", "index": 0}]});
        let mut t = StreamTranslator::new(TranslateOptions::default());
        let mut events = std::collections::VecDeque::new();
        t.push_data(&chunk.to_string(), &mut events).unwrap();
        t.finish(true, &mut events).unwrap();
        let mut calls: Vec<ChatToolCall> = Vec::new();
        for ev in events {
            match ev {
                StreamEvent::ToolCallStart { id, name, .. } => {
                    calls.push(ChatToolCall { id, name, arguments: String::new(), extra: Value::Null });
                }
                StreamEvent::ToolCallArgsDelta { index, delta } => calls[index as usize].arguments.push_str(&delta),
                StreamEvent::ToolCallExtra { index, extra } => calls[index as usize].extra = extra,
                _ => {}
            }
        }
        // Stored with the session and read back (the daemon persists these fields as JSON).
        let calls: Vec<ChatToolCall> = serde_json::from_str(&serde_json::to_string(&calls).unwrap()).unwrap();
        let history = |calls: Vec<ChatToolCall>| {
            vec![
                ChatMessage::user_text("read a.rs and list"),
                ChatMessage::Assistant { reasoning: None, text: None, tool_calls: calls },
                ChatMessage::Tool { call_id: "function-call-1".into(), content: "fn main() {}".into() },
                ChatMessage::Tool { call_id: "function-call-2".into(), content: "a.rs".into() },
            ]
        };
        let signed = req("gemini-3-flash", history(calls.clone()));
        let unsigned =
            req("gemini-3-flash", history(calls.iter().map(|c| ChatToolCall { extra: Value::Null, ..c.clone() }).collect()));

        let gemini = preset("gemini");
        let body = build_body(&gemini, ModelHints::default(), &signed);
        let wire = &body["messages"][2]["tool_calls"];
        assert_eq!(wire[0]["extra_content"], sig, "the signature goes back unchanged on its call: {wire}");
        assert_eq!(wire[0]["id"], "function-call-1");
        assert_eq!(wire[0]["function"], json!({"name": "read", "arguments": "{\"path\":\"a.rs\"}"}));
        assert!(wire[1].get("extra_content").is_none(), "the unsigned call stays unsigned: {wire}");

        // Extras never replace the call's own fields.
        let mut hostile = signed.clone();
        if let ChatMessage::Assistant { tool_calls, .. } = &mut hostile.messages[1] {
            tool_calls[0].extra = json!({"id": "x", "type": "x", "function": "x", "extra_content": sig});
        }
        assert_eq!(build_body(&gemini, ModelHints::default(), &hostile)["messages"], body["messages"]);

        // Everyone else sends the bytes they sent before calls had extras (prefix caching), and
        // so does Gemini for a history without signatures.
        let bytes = |p: &ProviderProfile, r: &ChatRequest| serde_json::to_string(&build_body(p, ModelHints::default(), r)).unwrap();
        let mut others: Vec<(String, ProviderProfile)> =
            [ProfileKind::Deepseek, ProfileKind::Glm, ProfileKind::Openrouter, ProfileKind::OpenaiCompat]
                .into_iter()
                .map(|k| (format!("{k:?}"), profile(k)))
                .collect();
        others.extend(crate::presets::PRESETS.iter().filter(|p| p.id != "gemini").map(|p| (p.id.to_owned(), preset(p.id))));
        for (name, p) in &others {
            assert!(!p.echo_tool_call_extra, "{name}");
            assert_eq!(bytes(p, &signed), bytes(p, &unsigned), "{name}");
        }
        let mut gemini_before = gemini.clone();
        gemini_before.echo_tool_call_extra = false;
        assert_eq!(bytes(&gemini, &unsigned), bytes(&gemini_before, &unsigned));
        assert_ne!(bytes(&gemini, &signed), bytes(&gemini, &unsigned));
    }

    #[test]
    fn mistral_replays_reasoning_as_thinking_chunks_and_other_bodies_stay_byte_identical() {
        use crate::translate::{StreamTranslator, TranslateOptions};
        use codado_core::chat::StreamEvent;
        use codado_core::config::ProviderConfig;
        let preset = |id: &str| {
            ProviderProfile::for_config(&ProviderConfig {
                profile: ProfileKind::OpenaiCompat,
                preset: Some(id.into()),
                ..ProviderConfig::default()
            })
        };
        let mistral = preset("mistral");
        let think = |r: &str| json!({"type": "thinking", "thinking": [{"type": "text", "text": r}]});

        // Every assistant message carries its reasoning in `content`, old turns too; one without
        // reasoning keeps plain content, and `reasoning_content` (refused by the schema) never appears.
        let body = build_body(&mistral, ModelHints::default(), &req("mistral-medium-3-5", tool_loop_history()));
        let (a, b) = (wire_call_id(&mistral, "call_00_a"), wire_call_id(&mistral, "call_01_b"));
        let want = json!({
            "model": "mistral-medium-3-5",
            "stream": true,
            "messages": [
                {"role":"system","content":"You are codado."},
                {"role":"user","content":"first question"},
                {"role":"assistant","content":[think("old thought"),{"type":"text","text":"old answer"}]},
                {"role":"user","content":"read notes.txt"},
                {"role":"assistant","content":[think("I should read it")],
                 "tool_calls":[{"id":a,"type":"function","function":{"name":"read","arguments":"{\"path\": \"notes.txt\"}"}}]},
                {"role":"tool","tool_call_id":a,"content":"hello"},
                {"role":"assistant","content":"checking more",
                 "tool_calls":[{"id":b,"type":"function","function":{"name":"list","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":b,"content":"a\nb"}
            ]
        });
        assert_eq!(body, want);

        // What Mistral streams goes back in the shape it came in, on a later turn as well.
        let stream = [
            json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": [think("Two plus two")]}}]}),
            json!({"choices": [{"index": 0, "delta": {"content": [think("."), {"type": "text", "text": "It is"}]}}]}),
            json!({"choices": [{"index": 0, "delta": {"content": " 4."}, "finish_reason": "stop"}]}),
        ];
        let mut t = StreamTranslator::new(TranslateOptions::default());
        let mut events = std::collections::VecDeque::new();
        for chunk in &stream {
            t.push_data(&chunk.to_string(), &mut events).unwrap();
        }
        t.finish(true, &mut events).unwrap();
        let (mut reasoning, mut text) = (String::new(), String::new());
        for ev in events {
            match ev {
                StreamEvent::ReasoningDelta { text: d } => reasoning.push_str(&d),
                StreamEvent::TextDelta { text: d } => text.push_str(&d),
                _ => {}
            }
        }
        let history = vec![
            ChatMessage::user_text("2+2?"),
            ChatMessage::Assistant { reasoning: Some(reasoning), text: Some(text), tool_calls: vec![] },
            ChatMessage::user_text("thanks"),
        ];
        let body = build_body(&mistral, ModelHints::default(), &req("mistral-small-2603", history));
        assert_eq!(body["messages"][2]["content"], json!([think("Two plus two."), {"type": "text", "text": "It is 4."}]));

        // Without stored reasoning Mistral sends what it sent before.
        let mut mistral_before = mistral.clone();
        mistral_before.reasoning_carrier = ReasoningCarrier::Field;
        mistral_before.reasoning_roundtrip = ReasoningRoundtrip::CurrentTurn;
        let bytes = |p: &ProviderProfile, r: &ChatRequest| serde_json::to_string(&build_body(p, ModelHints::default(), r)).unwrap();
        let mut plain = req("mistral-medium-3-5", tool_loop_history());
        for m in &mut plain.messages {
            if let ChatMessage::Assistant { reasoning, .. } = m {
                *reasoning = None;
            }
        }
        assert_eq!(bytes(&mistral, &plain), bytes(&mistral_before, &plain));

        // Everyone else keeps reasoning in its field and plain content, in every turn position.
        let mut others: Vec<(String, ProviderProfile)> =
            [ProfileKind::Deepseek, ProfileKind::Glm, ProfileKind::Openrouter, ProfileKind::OpenaiCompat]
                .into_iter()
                .map(|k| (format!("{k:?}"), profile(k)))
                .collect();
        others.extend(crate::presets::PRESETS.iter().filter(|p| p.id != "mistral").map(|p| (p.id.to_owned(), preset(p.id))));
        let mut current = req("m", tool_loop_history());
        current.messages.drain(..3);
        for (name, p) in &others {
            assert_eq!(p.reasoning_carrier, ReasoningCarrier::Field, "{name}");
            for r in [req("m", tool_loop_history()), current.clone()] {
                let body = build_body(p, ModelHints::default(), &r);
                for m in body["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "assistant") {
                    assert!(m["content"].is_string() || m["content"].is_null(), "{name}: {m}");
                }
            }
        }
    }

    use codado_core::chat::ChatToolCall;
    use codado_core::config::ProfileKind;

    fn profile(kind: ProfileKind) -> ProviderProfile {
        ProviderProfile::for_kind(kind)
    }

    fn req(model: &str, messages: Vec<ChatMessage>) -> ChatRequest {
        ChatRequest {
            model: model.into(),
            system: "You are codado.".into(),
            messages,
            tools: vec![],
            max_tokens: None,
            effort: Effort::High,
            temperature: None,
            user_id: None,
            session_key: None,
            extra: Value::Null,
        }
    }

    fn assistant(reasoning: Option<&str>, text: Option<&str>, calls: &[(&str, &str, &str)]) -> ChatMessage {
        ChatMessage::Assistant {
            reasoning: reasoning.map(str::to_owned),
            text: text.map(str::to_owned),
            tool_calls: calls
                .iter()
                .map(|(id, name, args)| ChatToolCall {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: (*args).into(),
                    extra: Value::Null,
                })
                .collect(),
        }
    }

    fn tool_loop_history() -> Vec<ChatMessage> {
        vec![
            ChatMessage::user_text("first question"),
            assistant(Some("old thought"), Some("old answer"), &[]),
            ChatMessage::user_text("read notes.txt"),
            assistant(Some("I should read it"), None, &[("call_00_a", "read", r#"{"path": "notes.txt"}"#)]),
            ChatMessage::Tool { call_id: "call_00_a".into(), content: "hello".into() },
            assistant(None, Some("checking more"), &[("call_01_b", "list", "")]),
            ChatMessage::Tool { call_id: "call_01_b".into(), content: "a\nb".into() },
        ]
    }

    #[test]
    fn deepseek_golden_body() {
        let mut r = req("deepseek-flash", tool_loop_history());
        r.tools = vec![ToolSpec {
            name: "read".into(),
            description: "Read a file".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
        }];
        r.max_tokens = Some(32_768);
        r.temperature = Some(0.7);
        let body = build_body(&profile(ProfileKind::Deepseek), ModelHints::default(), &r);
        let want = json!({
            "model": "deepseek-flash",
            "stream": true,
            "stream_options": {"include_usage": true},
            "max_tokens": 32768,
            "thinking": {"type": "enabled"},
            "reasoning_effort": "high",
            "tools": [{"type":"function","function":{"name":"read","description":"Read a file","parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}}],
            "messages": [
                {"role":"system","content":"You are codado."},
                {"role":"user","content":"first question"},
                {"role":"assistant","content":"old answer","reasoning_content":"old thought"},
                {"role":"user","content":"read notes.txt"},
                {"role":"assistant","content":null,"reasoning_content":"I should read it",
                 "tool_calls":[{"id":"call_00_a","type":"function","function":{"name":"read","arguments":"{\"path\": \"notes.txt\"}"}}]},
                {"role":"tool","tool_call_id":"call_00_a","content":"hello"},
                {"role":"assistant","content":"checking more","reasoning_content":"",
                 "tool_calls":[{"id":"call_01_b","type":"function","function":{"name":"list","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"call_01_b","content":"a\nb"}
            ]
        });
        assert_eq!(body, want);
    }

    #[test]
    fn deepseek_reasoning_is_echoed_on_every_assistant_message() {
        let body = build_body(
            &profile(ProfileKind::Deepseek),
            ModelHints::default(),
            &req("deepseek-v4-pro", tool_loop_history()),
        );
        let msgs = body["messages"].as_array().unwrap();
        let assistants: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "assistant").collect();
        assert_eq!(assistants.len(), 3);
        // Old turn kept verbatim (cache prefix + model context), current turn mandatory, "" when none.
        assert_eq!(assistants[0]["reasoning_content"], "old thought");
        assert_eq!(assistants[1]["reasoning_content"], "I should read it");
        assert_eq!(assistants[2]["reasoning_content"], "");
    }

    #[test]
    fn deepseek_effort_mapping() {
        for (effort, thinking, re) in [
            (Effort::Off, "disabled", None),
            (Effort::Low, "enabled", Some("low")),
            (Effort::High, "enabled", Some("high")),
            (Effort::Max, "enabled", Some("max")),
        ] {
            let mut r = req("deepseek-flash", vec![ChatMessage::user_text("hi")]);
            r.effort = effort;
            r.temperature = Some(0.3);
            let body = build_body(&profile(ProfileKind::Deepseek), ModelHints::default(), &r);
            assert_eq!(body["thinking"]["type"], thinking, "{effort:?}");
            assert_eq!(body.get("reasoning_effort").and_then(Value::as_str), re, "{effort:?}");
            // Temperature only when thinking is off.
            assert_eq!(body.get("temperature").is_some(), effort == Effort::Off, "{effort:?}");
        }
    }

    #[test]
    fn glm_params_per_model() {
        let p = profile(ProfileKind::Glm);
        let mut r = req("glm-5.3", vec![ChatMessage::user_text("hi")]);
        r.tools = vec![ToolSpec { name: "t".into(), description: String::new(), parameters: Value::Null }];
        r.effort = Effort::Off;
        r.temperature = Some(1.7);
        r.max_tokens = Some(500_000);
        let body = build_body(&p, ModelHints::default(), &r);
        assert_eq!(body["thinking"], json!({"type":"enabled","clear_thinking":false}));
        assert_eq!(body["reasoning_effort"], "low", "5.3 cannot disable thinking: Off maps to low");
        assert_eq!(body["tool_stream"], true);
        assert_eq!(body["temperature"], 1.0);
        assert_eq!(body["max_tokens"], 131_072);
        assert_eq!(body["tools"][0]["function"]["parameters"], json!({"type":"object","properties":{}}));
        assert_eq!(body["tools"][0]["function"]["description"], "");

        r.model = "glm-5.3-flash".into();
        r.effort = Effort::Max;
        assert_eq!(build_body(&p, ModelHints::default(), &r)["reasoning_effort"], "max");

        r.model = "glm-5.2".into();
        r.effort = Effort::Low;
        assert_eq!(build_body(&p, ModelHints::default(), &r)["reasoning_effort"], "high");
        r.effort = Effort::Off;
        let b = build_body(&p, ModelHints::default(), &r);
        assert_eq!(b["thinking"], json!({"type":"disabled"}));
        assert!(b.get("reasoning_effort").is_none());

        r.model = "glm-4.7".into();
        r.effort = Effort::High;
        let b = build_body(&p, ModelHints::default(), &r);
        assert_eq!(b["thinking"], json!({"type":"enabled","clear_thinking":false}));
        assert!(b.get("reasoning_effort").is_none());

        // No tools → no tool_stream.
        r.tools.clear();
        assert!(build_body(&p, ModelHints::default(), &r).get("tool_stream").is_none());
    }

    #[test]
    fn glm_assistant_messages_use_empty_string_content_and_blank_reasoning() {
        let body = build_body(&profile(ProfileKind::Glm), ModelHints::default(), &req("glm-5.3", tool_loop_history()));
        let msgs = body["messages"].as_array().unwrap();
        let tool_msg = &msgs[4];
        assert_eq!(tool_msg["content"], "");
        assert_eq!(tool_msg["reasoning_content"], "I should read it");
        assert_eq!(msgs[6]["reasoning_content"], "");
        assert_eq!(msgs[2]["reasoning_content"], "old thought");
    }

    #[test]
    fn generic_current_turn_policy_omits_old_and_empty_reasoning() {
        let body = build_body(
            &profile(ProfileKind::OpenaiCompat),
            ModelHints::default(),
            &req("local-model", tool_loop_history()),
        );
        let msgs = body["messages"].as_array().unwrap();
        assert!(msgs[2].get("reasoning_content").is_none(), "old turn");
        assert_eq!(msgs[4]["reasoning_content"], "I should read it");
        assert!(msgs[6].get("reasoning_content").is_none(), "no stored reasoning → omitted");
        assert!(body.get("thinking").is_none());
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn generic_effort_only_when_model_lists_it() {
        let model = ModelInfo {
            provider: "local".into(),
            id: "m".into(),
            display_name: "m".into(),
            context_window: 1000,
            max_output_tokens: 100,
            supports_images: false,
            supports_reasoning: true,
            supports_tools: true,
            effort_levels: vec![Effort::Low, Effort::High],
            pricing: None,
            source: "config".into(),
            context_source: None,
        };
        let p = profile(ProfileKind::OpenaiCompat);
        let mut r = req("m", vec![ChatMessage::user_text("x")]);
        r.max_tokens = Some(5000);
        let b = build_body(&p, ModelHints { info: Some(&model), caps: None }, &r);
        assert_eq!(b["reasoning_effort"], "high");
        assert_eq!(b["max_tokens"], 100, "clamped to the model's max output");
        r.effort = Effort::Max;
        assert!(build_body(&p, ModelHints { info: Some(&model), caps: None }, &r).get("reasoning_effort").is_none());
    }

    fn caps(mandatory: bool, levels: Option<&[&str]>) -> ReasoningCaps {
        ReasoningCaps {
            mandatory,
            efforts: match levels {
                Some(l) => EffortSupport::Levels(l.iter().map(|s| (*s).to_owned()).collect()),
                None => EffortSupport::OnOff,
            },
        }
    }

    fn or_reasoning(c: Option<&ReasoningCaps>, info: Option<&ModelInfo>, effort: Effort) -> Option<Value> {
        let p = profile(ProfileKind::Openrouter);
        let mut r = req("m", vec![ChatMessage::user_text("x")]);
        r.effort = effort;
        build_body(&p, ModelHints { info, caps: c }, &r).get("reasoning").cloned()
    }

    #[test]
    fn openrouter_effort_mapping_follows_advertised_caps() {
        let glm = caps(true, Some(&["max", "high", "low"]));
        assert_eq!(or_reasoning(Some(&glm), None, Effort::Off), Some(json!({"effort":"low"})), "mandatory: never none");
        assert_eq!(or_reasoning(Some(&glm), None, Effort::Low), Some(json!({"effort":"low"})));
        assert_eq!(or_reasoning(Some(&glm), None, Effort::High), Some(json!({"effort":"high"})));
        assert_eq!(or_reasoning(Some(&glm), None, Effort::Max), Some(json!({"effort":"max"})));
        let pro = caps(false, Some(&["xhigh", "high", "none"]));
        assert_eq!(or_reasoning(Some(&pro), None, Effort::Off), Some(json!({"effort":"none"})));
        assert_eq!(or_reasoning(Some(&pro), None, Effort::Low), Some(json!({"effort":"high"})));
        assert_eq!(or_reasoning(Some(&pro), None, Effort::Max), Some(json!({"effort":"xhigh"})));
        let minimal = caps(false, Some(&["high", "minimal"]));
        assert_eq!(or_reasoning(Some(&minimal), None, Effort::Low), Some(json!({"effort":"minimal"})));
        assert_eq!(
            or_reasoning(Some(&minimal), None, Effort::Off),
            Some(json!({"effort":"minimal"})),
            "no none listed"
        );
        let toggle = caps(false, None);
        assert_eq!(or_reasoning(Some(&toggle), None, Effort::Off), Some(json!({"enabled":false})));
        assert_eq!(or_reasoning(Some(&toggle), None, Effort::Max), Some(json!({"enabled":true})));
        let any = ReasoningCaps { mandatory: false, efforts: EffortSupport::Any };
        assert_eq!(or_reasoning(Some(&any), None, Effort::Off), Some(json!({"effort":"none"})));
        // Unknown model: no "none" (could be a 400), and with require_parameters no guessed
        // level either (an unsupported `reasoning` is a 404 for every request).
        assert_eq!(or_reasoning(None, None, Effort::Off), None);
        assert_eq!(or_reasoning(None, None, Effort::High), None);
        assert_eq!(or_reasoning(None, None, Effort::Max), None);
        let body = build_body(&profile(ProfileKind::Openrouter), ModelHints::default(), &req("acme/new", vec![]));
        assert_eq!(body["provider"], json!({"require_parameters": true}), "routing guarantees kept");
        // Without require_parameters an unsupported level is just ignored upstream: send it.
        let mut lenient = profile(ProfileKind::Openrouter);
        lenient.require_parameters = false;
        let b = build_body(&lenient, ModelHints::default(), &req("acme/new", vec![ChatMessage::user_text("x")]));
        assert_eq!(b.get("reasoning"), Some(&json!({"effort":"high"})));
        assert!(b.get("provider").is_none());
        // Known model without reasoning: never send it.
        let mut plain = crate::catalog::synthesized_model("openrouter", "m");
        plain.supports_reasoning = false;
        assert_eq!(or_reasoning(None, Some(&plain), Effort::High), None);
        // Caps reconstructed from a cached ModelInfo.
        let cached = crate::catalog::builtin_model("openrouter", ProfileKind::Openrouter, "z-ai/glm-5.3").unwrap();
        assert_eq!(or_reasoning(None, Some(&cached), Effort::Off), Some(json!({"effort":"low"})));
    }

    #[test]
    fn openrouter_golden_body() {
        let p = profile(ProfileKind::Openrouter);
        let mut r = req("z-ai/glm-5.3-flash", tool_loop_history());
        r.tools =
            vec![ToolSpec { name: "read".into(), description: "Read".into(), parameters: json!({"type":"object"}) }];
        let glm = caps(true, Some(&["max", "high", "low"]));
        let body = build_body(&p, ModelHints { info: None, caps: Some(&glm) }, &r);
        assert!(body.get("stream_options").is_none(), "deprecated no-op on OpenRouter");
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["max_tokens"], 32768, "explicit default keeps the in-flight budget sane");
        // An explicit request (the daemon always sends one) is capped for the same reason.
        let mut big = r.clone();
        big.max_tokens = Some(131_072);
        assert_eq!(build_body(&p, ModelHints::default(), &big)["max_tokens"], 65_536);
        big.max_tokens = Some(20_000);
        assert_eq!(build_body(&p, ModelHints::default(), &big)["max_tokens"], 20_000);
        assert_eq!(body["provider"], json!({"require_parameters": true}));
        assert_eq!(body["reasoning"], json!({"effort":"high"}));
        let sid = body["session_id"].as_str().unwrap();
        assert!(sid.starts_with("codado-") && sid.len() <= 256);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs[2]["reasoning"], "old thought");
        assert_eq!(msgs[4]["reasoning"], "I should read it");
        assert!(msgs[4].get("reasoning_content").is_none());
        assert!(msgs[6].get("reasoning").is_none(), "nothing to replay");
        assert_eq!(msgs[4]["content"], Value::Null);
        // The session key is stable across turns of one conversation and differs between them.
        let mut later = r.clone();
        later.messages.push(ChatMessage::user_text("next"));
        assert_eq!(build_body(&p, ModelHints::default(), &later)["session_id"], sid);
        let other = req("z-ai/glm-5.3-flash", vec![ChatMessage::user_text("another task")]);
        assert_ne!(build_body(&p, ModelHints::default(), &other)["session_id"], sid);
        // The daemon's session key wins over the derived one; extra wins over both.
        let mut explicit = r.clone();
        explicit.session_key = Some("ses_01J".into());
        explicit.user_id = Some("install-7".into());
        let b = build_body(&p, ModelHints::default(), &explicit);
        assert_eq!(b["session_id"], "ses_01J");
        assert_eq!(b["user"], "install-7");
        assert!(b.get("user_id").is_none());
        explicit.extra = json!({"session_id": "from-extra"});
        assert_eq!(build_body(&p, ModelHints::default(), &explicit)["session_id"], "from-extra");
        explicit.extra = Value::Null;
        explicit.session_key = Some("é".repeat(300));
        assert_eq!(
            build_body(&p, ModelHints::default(), &explicit)["session_id"].as_str().unwrap().chars().count(),
            256
        );
    }

    #[test]
    fn user_id_mapping_per_profile() {
        let mut r = req("deepseek-flash", vec![ChatMessage::user_text("x")]);
        r.user_id = Some("codado-install-1".into());
        r.session_key = Some("ses_1".into());
        let b = build_body(&profile(ProfileKind::Deepseek), ModelHints::default(), &r);
        assert_eq!(b["user_id"], "codado-install-1");
        assert!(b.get("session_id").is_none(), "DeepSeek has no session routing");
        let b = build_body(&profile(ProfileKind::Glm), ModelHints::default(), &r);
        assert_eq!(b["user_id"], "codado-install-1");
        r.user_id = Some("abc".into());
        assert!(
            build_body(&profile(ProfileKind::Glm), ModelHints::default(), &r).get("user_id").is_none(),
            "GLM needs ≥6 chars"
        );
        assert!(build_body(&profile(ProfileKind::OpenaiCompat), ModelHints::default(), &r).get("user").is_none());
    }

    #[test]
    fn user_content_shapes() {
        assert_eq!(user_content(&[]), json!(""));
        assert_eq!(user_content(&[ContentPart::Text { text: "a".into() }]), json!("a"));
        assert_eq!(
            user_content(&[
                ContentPart::Text { text: "<env>".into() },
                ContentPart::Text { text: String::new() },
                ContentPart::Text { text: "hi".into() }
            ]),
            json!("<env>\n\nhi")
        );
        let v = user_content(&[
            ContentPart::Text { text: "What is this?".into() },
            ContentPart::Text { text: String::new() },
            ContentPart::Image { mime: "image/png".into(), data_base64: "iVBORw0KGgo=".into() },
            ContentPart::Image { mime: String::new(), data_base64: "data:image/jpeg;base64,/9j/".into() },
        ]);
        assert_eq!(
            v,
            json!([
                {"type":"text","text":"What is this?"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgo="}},
                {"type":"image_url","image_url":{"url":"data:image/jpeg;base64,/9j/"}}
            ])
        );
    }

    #[test]
    fn extra_is_deep_merged_last() {
        let mut r = req("deepseek-flash", vec![ChatMessage::user_text("x")]);
        r.extra = json!({
            "user_id": "codado-install-1",
            "thinking": {"type": "disabled"},
            "stream_options": null,
            "provider": {"require_parameters": true}
        });
        let b = build_body(&profile(ProfileKind::Deepseek), ModelHints::default(), &r);
        assert_eq!(b["user_id"], "codado-install-1");
        assert_eq!(b["thinking"], json!({"type":"disabled"}));
        assert!(b.get("stream_options").is_none(), "null deletes");
        assert_eq!(b["provider"]["require_parameters"], true);
        assert_eq!(b["reasoning_effort"], "high", "untouched keys stay");

        let mut base = json!({"a": {"b": 1, "c": {"d": 2}}, "x": [1]});
        merge_json(&mut base, &json!({"a": {"c": {"e": 3}, "b": null}, "x": {"y": 1}}));
        assert_eq!(base, json!({"a": {"c": {"d": 2, "e": 3}}, "x": {"y": 1}}));
        // Non-object patches are ignored.
        let mut base = json!({"a": 1});
        merge_json(&mut base, &json!([1, 2]));
        assert_eq!(base, json!({"a": 1}));
    }

    #[test]
    fn empty_system_is_omitted_and_unicode_survives() {
        let mut r = req("deepseek-flash", vec![ChatMessage::user_text("héllo 世界 👋\r\n")]);
        r.system.clear();
        let b = build_body(&profile(ProfileKind::Deepseek), ModelHints::default(), &r);
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["content"], "héllo 世界 👋\r\n");
    }

    #[test]
    fn glm_versions() {
        assert_eq!(glm_version("glm-5.3-flash"), Some((5, 3)));
        assert_eq!(glm_version("glm-5.3"), Some((5, 3)));
        assert_eq!(glm_version("GLM-5-turbo"), Some((5, 0)));
        assert_eq!(glm_version("glm-4.6v"), Some((4, 6)));
        assert_eq!(glm_version("z-ai/glm-5.10"), Some((5, 10)));
        assert_eq!(glm_version("chatglm"), None);
        assert_eq!(glm_version("glm-x"), None);
    }

    #[test]
    fn building_a_large_history_is_fast() {
        let mut msgs = Vec::new();
        for i in 0..5_000 {
            msgs.push(ChatMessage::user_text(format!("question {i} {}", "x".repeat(200))));
            msgs.push(assistant(Some(&"r".repeat(300)), Some(&"a".repeat(300)), &[("c", "read", r#"{"path":"a"}"#)]));
            msgs.push(ChatMessage::Tool { call_id: "c".into(), content: "y".repeat(500) });
        }
        let r = req("deepseek-flash", msgs);
        let start = std::time::Instant::now();
        let body = build_body(&profile(ProfileKind::Deepseek), ModelHints::default(), &r);
        let bytes = serde_json::to_vec(&body).unwrap();
        let elapsed = start.elapsed();
        assert!(bytes.len() > 6_000_000);
        assert!(elapsed < std::time::Duration::from_secs(2), "{elapsed:?}");
    }
}
