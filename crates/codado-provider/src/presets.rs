//! Known OpenAI-compatible services: where they live, where their key comes from, and the
//! request quirks codado applies on top of the generic `openai_compat` profile (see [`apply`]).
//! A provider entry names one with `preset = "<id>"`; `add_provider` writes such entries.

use crate::profile::{ProviderProfile, ReasoningCarrier, ReasoningRoundtrip, ToolCallIds};
use codado_core::protocol::ProviderPreset;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// One known service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    /// Also the suggested provider id.
    pub id: &'static str,
    pub name: &'static str,
    pub base_url: &'static str,
    /// The variable its key conventionally lives in.
    pub api_key_env: Option<&'static str>,
    /// Where the user creates a key.
    pub key_url: Option<&'static str>,
    pub requires_key: bool,
    /// Runs on the user's machine or network: no key, plain `http://` is fine.
    pub local: bool,
    pub note: &'static str,
}

const fn cloud(id: &'static str, name: &'static str, base_url: &'static str, env: &'static str, key_url: &'static str, note: &'static str) -> Preset {
    Preset { id, name, base_url, api_key_env: Some(env), key_url: Some(key_url), requires_key: true, local: false, note }
}

const fn local(id: &'static str, name: &'static str, base_url: &'static str, note: &'static str) -> Preset {
    Preset { id, name, base_url, api_key_env: None, key_url: None, requires_key: false, local: true, note }
}

/// Every preset, cloud services first, then servers that run locally.
pub const PRESETS: &[Preset] = &[
    cloud(
        "openai",
        "OpenAI",
        "https://api.openai.com/v1",
        "OPENAI_API_KEY",
        "https://platform.openai.com/api-keys",
        "GPT models (Chat Completions; models that call tools only through the Responses API won't work yet)",
    ),
    cloud(
        "gemini",
        "Google Gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "GEMINI_API_KEY",
        "https://aistudio.google.com/apikey",
        "Gemini models through Google's OpenAI-compatible endpoint",
    ),
    cloud("xai", "xAI", "https://api.x.ai/v1", "XAI_API_KEY", "https://console.x.ai/team/default/api-keys", "Grok models"),
    cloud("mistral", "Mistral", "https://api.mistral.ai/v1", "MISTRAL_API_KEY", "https://console.mistral.ai/api-keys", "Mistral and Codestral models"),
    cloud("groq", "Groq", "https://api.groq.com/openai/v1", "GROQ_API_KEY", "https://console.groq.com/keys", "Open models on very fast inference"),
    cloud("cerebras", "Cerebras", "https://api.cerebras.ai/v1", "CEREBRAS_API_KEY", "https://cloud.cerebras.ai", "Open models on very fast inference"),
    cloud("together", "Together AI", "https://api.together.ai/v1", "TOGETHER_API_KEY", "https://api.together.ai/settings/api-keys", "Hosted open models"),
    cloud("fireworks", "Fireworks AI", "https://api.fireworks.ai/inference/v1", "FIREWORKS_API_KEY", "https://fireworks.ai/account/api-keys", "Hosted open models"),
    cloud("deepinfra", "DeepInfra", "https://api.deepinfra.com/v1/openai", "DEEPINFRA_API_KEY", "https://deepinfra.com/dash/api_keys", "Hosted open models"),
    cloud("moonshot", "Moonshot AI (Kimi)", "https://api.moonshot.ai/v1", "MOONSHOT_API_KEY", "https://platform.kimi.ai/console/api-keys", "Kimi models"),
    cloud(
        "qwen",
        "Alibaba Qwen",
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        "DASHSCOPE_API_KEY",
        "https://modelstudio.console.alibabacloud.com/model/settings/api-key",
        "Qwen models (Model Studio international; keys are tied to their region)",
    ),
    cloud("siliconflow", "SiliconFlow", "https://api.siliconflow.com/v1", "SILICONFLOW_API_KEY", "https://cloud.siliconflow.com/account/ak", "Hosted open models"),
    cloud("nvidia", "NVIDIA", "https://integrate.api.nvidia.com/v1", "NVIDIA_API_KEY", "https://build.nvidia.com", "Open models on NVIDIA's API catalog"),
    local(
        "ollama",
        "Ollama",
        "http://localhost:11434/v1",
        "Models in Ollama on this computer; raise OLLAMA_CONTEXT_LENGTH (32k or more), the default cuts codado's prompt",
    ),
    local("lmstudio", "LM Studio", "http://localhost:1234/v1", "Models loaded in LM Studio's local server; load them with a large context"),
    local("vllm", "vLLM", "http://localhost:8000/v1", "A vLLM server; start it with --enable-auto-tool-choice and a --tool-call-parser"),
    local("llamacpp", "llama.cpp", "http://localhost:9931/v1", "llama.cpp's llama-server (tools need --jinja, on by default)"),
];

pub fn get(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

impl Preset {
    /// Whether `base_url` is this preset's own address: same scheme, host and port as its default
    /// `base_url` (the path may differ). Only there may a key already exported in the preset's
    /// conventional variable (`OPENAI_API_KEY`) be used: anywhere else that key would reach a
    /// server it was never meant for.
    pub fn is_own_address(&self, base_url: &str) -> bool {
        let origin = |u: &str| reqwest::Url::parse(u.trim()).ok().map(|u| u.origin());
        match (origin(base_url), origin(self.base_url)) {
            (Some(a), Some(b)) => a.is_tuple() && a == b,
            _ => false,
        }
    }

    pub fn to_wire(&self) -> ProviderPreset {
        ProviderPreset {
            id: self.id.to_owned(),
            name: self.name.to_owned(),
            base_url: self.base_url.to_owned(),
            api_key_env: self.api_key_env.map(str::to_owned),
            key_url: self.key_url.map(str::to_owned),
            requires_key: self.requires_key,
            local: self.local,
            note: self.note.to_owned(),
        }
    }
}

/// The request quirks of preset `id` on top of the generic profile `p` (an unknown id changes
/// nothing: the entry keeps working as a plain OpenAI-compatible endpoint).
///
/// Sources: each service's API reference (docs/research/openai-compatible-providers.md). Every
/// preset starts from the generic profile (no sampling parameters, no `tool_choice`, reasoning
/// read from `reasoning_content` and `reasoning`); only what a service documents differently is
/// changed. Where a service's behaviour is undocumented, the safe choice is made (don't send what
/// a strict schema could refuse, don't replay reasoning it may not accept).
pub(crate) fn apply(id: &str, p: &mut ProviderProfile) {
    let Some(preset) = get(id) else { return };
    p.default_base_url = preset.base_url;
    p.default_api_key_env = preset.api_key_env;
    p.requires_api_key = preset.requires_key;
    match id {
        // `max_tokens` is deprecated and refused by o-series and newer reasoning models. No
        // reasoning text comes back on Chat Completions, and content never carries <think>.
        "openai" => {
            p.max_tokens_field = "max_completion_tokens";
            p.tool_choice_none = true;
            p.split_think_tags = false;
        }
        // Gemini 3+ signs its tool calls (`extra_content.google.thought_signature`) and answers
        // 400 when a call of the current turn comes back unsigned.
        "gemini" => {
            p.split_think_tags = false;
            p.echo_tool_call_extra = true;
        }
        // Reasoning in `reasoning_content`; `max_tokens` deprecated.
        "xai" => {
            p.max_tokens_field = "max_completion_tokens";
            p.split_think_tags = false;
        }
        // Tool-call ids must be nine letters/digits; `stream_options` is not in the schema.
        // Reasoning comes as `thinking` chunks of `content`, and the docs say to "always replay
        // the full assistant message (including `ThinkChunk`)": dropping it across turns degrades
        // the model. So every assistant message carries its chunk, which also keeps the cached
        // prefix stable (a current-turn policy would rewrite the last turn at each new question).
        "mistral" => {
            p.tool_call_ids = ToolCallIds::Alnum9;
            p.stream_options = false;
            p.split_think_tags = false;
            p.reasoning_roundtrip = ReasoningRoundtrip::Always;
            p.reasoning_carrier = ReasoningCarrier::ThinkChunk;
        }
        // `max_tokens` deprecated; strict about unknown message fields, so no reasoning replay.
        "groq" => {
            p.max_tokens_field = "max_completion_tokens";
            p.reasoning_roundtrip = ReasoningRoundtrip::Never;
            p.reasoning_field = "reasoning";
        }
        // Reasoning in `reasoning`, accepted back.
        "cerebras" => p.reasoning_field = "reasoning",
        // Multi-turn tool calling needs the previous turns' `reasoning_content` back.
        "fireworks" => p.reasoning_roundtrip = ReasoningRoundtrip::Always,
        // Kimi K3 wants `reasoning_content` back unchanged; `max_tokens` deprecated.
        "moonshot" => {
            p.max_tokens_field = "max_completion_tokens";
            p.reasoning_roundtrip = ReasoningRoundtrip::Always;
            p.split_think_tags = false;
        }
        // `max_tokens` leaves the chain of thought out (and is being deprecated).
        "qwen" => {
            p.max_tokens_field = "max_completion_tokens";
            p.split_think_tags = false;
        }
        // The chunk schema has no usage and unknown fields are undocumented: send the minimum.
        "siliconflow" => {
            p.stream_options = false;
            p.reasoning_roundtrip = ReasoningRoundtrip::Never;
        }
        "ollama" => p.reasoning_field = "reasoning",
        // `reasoning` (input `reasoning_content` is renamed too); `max_tokens` deprecated.
        "vllm" => {
            p.max_tokens_field = "max_completion_tokens";
            p.reasoning_field = "reasoning";
        }
        _ => {}
    }
}

/// Cloud metadata services known by a name, or by an address outside the link-local ranges
/// [`refused_host`] already covers: Google's `metadata.google.internal` and bare `metadata`,
/// Alibaba's `100.100.100.200` (inside the CGNAT range, which stays open for Tailscale), AWS's IPv6
/// `fd00:ec2::254` (inside the private fc00::/7) and Azure's WireServer `168.63.129.16`. They hand
/// instance credentials to whoever asks, and https does not change that.
const METADATA_NAMES: &[&str] = &["metadata.google.internal", "metadata"];
const METADATA_ADDRS: &[IpAddr] = &[
    IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200)),
    IpAddr::V4(Ipv4Addr::new(168, 63, 129, 16)),
    IpAddr::V6(Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)),
];

/// The IPv4 address an IPv6 one stands for: IPv4-mapped (`::ffff:a.b.c.d`) or behind the NAT64
/// well-known prefix (`64:ff9b::a.b.c.d`), which reach that IPv4 host all the same.
fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    ip.to_ipv4_mapped().or_else(|| {
        let s = ip.segments();
        (s[..6] == [0x64, 0xff9b, 0, 0, 0, 0]).then(|| Ipv4Addr::from(u32::from(s[6]) << 16 | u32::from(s[7])))
    })
}

/// Why no provider may ever be reached at `host` (a URL's host as `Url::host_str` gives it, IPv6
/// in brackets), whatever the scheme: a known metadata service, a link-local address (where the
/// usual metadata services live, 169.254.169.254 among them), or no address to connect to at all
/// (unspecified, multicast, broadcast). `None` when it may be used.
fn refused_host(host: &str) -> Option<&'static str> {
    const METADATA: &str = "is a cloud metadata service, never a model provider";
    let h = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    let ip = match h.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => embedded_v4(v6).map_or(IpAddr::V6(v6), IpAddr::V4),
        Ok(ip) => ip,
        Err(_) => return METADATA_NAMES.contains(&h.trim_end_matches('.')).then_some(METADATA),
    };
    if METADATA_ADDRS.contains(&ip) {
        return Some(METADATA);
    }
    match ip {
        IpAddr::V4(v4) if v4.is_unspecified() => Some("0.0.0.0 is not an address to connect to; use localhost"),
        IpAddr::V6(v6) if v6.is_unspecified() => Some(":: is not an address to connect to; use localhost"),
        IpAddr::V4(v4) if v4.is_link_local() => Some("link-local addresses (169.254.x.x) are refused: cloud metadata services live there"),
        IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80 => Some("link-local addresses (fe80::/10) are refused"),
        IpAddr::V4(v4) if v4.is_multicast() || v4.is_broadcast() => Some("a multicast or broadcast address is not a server"),
        IpAddr::V6(v6) if v6.is_multicast() => Some("a multicast address is not a server"),
        _ => None,
    }
}

/// Whether `host` (a URL's host, IPv6 in brackets) is this computer or the local network: the only
/// places a provider may be reached over plain `http://`. Loopback, the private ranges, CGNAT
/// (100.64.0.0/10, Tailscale) and unique-local IPv6 count; whatever [`refused_host`] refuses
/// never does.
pub fn local_host(host: &str) -> bool {
    if refused_host(host).is_some() {
        return false;
    }
    let h = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    match h.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            let [a, b, ..] = ip.octets();
            ip.is_loopback() || ip.is_private() || (a == 100 && (64..128).contains(&b))
        }
        Ok(IpAddr::V6(ip)) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return local_host(&v4.to_string());
            }
            ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00
        }
        Err(_) => {
            h == "localhost" || [".localhost", ".local", ".lan", ".home.arpa", ".internal"].iter().any(|s| h.ends_with(s)) && !h.starts_with('.')
        }
    }
}

/// The base URL a new provider entry may use: `https://` anywhere, `http://` only on a local host,
/// never a metadata service, link-local, unspecified or multicast address (whatever the scheme:
/// https to 169.254.169.254 reaches the same credentials), no user name, password, query or
/// fragment; without a trailing `/`.
pub fn validate_base_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim().trim_end_matches('/');
    let bad = |why: &str| format!("base URL {}: {why}", crate::redact_url(raw));
    let url = reqwest::Url::parse(raw).map_err(|_| bad("not a valid URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("must not contain a user name or password (the key goes in the key field)"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(bad("must not contain a query string or fragment"));
    }
    // The parser has already turned every spelling of an IPv4 address (decimal, hex, short forms)
    // into dotted form, so the checks below see the address that will be connected to.
    let host = url.host_str().filter(|h| !h.is_empty()).ok_or_else(|| bad("has no host"))?;
    if let Some(why) = refused_host(host) {
        return Err(bad(why));
    }
    match url.scheme() {
        "https" => {}
        "http" if local_host(host) => {}
        "http" => return Err(bad("plain http is only accepted for this computer or the local network; use https")),
        _ => return Err(bad("must start with https:// (or http:// for a local server)")),
    }
    Ok(raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_unique_and_well_formed() {
        let mut ids: Vec<&str> = PRESETS.iter().map(|p| p.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), PRESETS.len(), "duplicate preset id");
        for p in PRESETS {
            assert!(p.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()), "{}", p.id);
            assert!(!p.base_url.ends_with('/'), "{}", p.id);
            if p.local {
                assert!(p.base_url.starts_with("http://localhost:") && !p.requires_key && p.api_key_env.is_none(), "{}", p.id);
            } else {
                assert!(p.base_url.starts_with("https://") && p.requires_key, "{}", p.id);
                assert!(p.api_key_env.is_some_and(|v| v.ends_with("_API_KEY")) && p.key_url.is_some_and(|u| u.starts_with("https://")), "{}", p.id);
            }
        }
        assert_eq!(get("groq").map(|p| p.name), Some("Groq"));
        assert!(get("nope").is_none());
    }

    #[test]
    fn preset_quirks_land_on_the_profile() {
        use codado_core::config::{ProfileKind, ProviderConfig};
        let profile = |preset: &str| ProviderProfile::for_config(&ProviderConfig { profile: ProfileKind::OpenaiCompat, preset: Some(preset.into()), ..ProviderConfig::default() });
        let openai = profile("openai");
        assert_eq!((openai.max_tokens_field, openai.default_base_url, openai.default_api_key_env, openai.requires_api_key), ("max_completion_tokens", "https://api.openai.com/v1", Some("OPENAI_API_KEY"), true));
        assert!(!openai.split_think_tags);
        // Only where the provider documents it beside tools (the quick reply asks).
        assert!(openai.tool_choice_none && !profile("mistral").tool_choice_none);
        let mistral = profile("mistral");
        assert_eq!((mistral.tool_call_ids, mistral.stream_options), (ToolCallIds::Alnum9, false));
        assert_eq!((mistral.reasoning_carrier, mistral.reasoning_roundtrip), (ReasoningCarrier::ThinkChunk, ReasoningRoundtrip::Always));
        let ollama = profile("ollama");
        assert_eq!((ollama.requires_api_key, ollama.reasoning_field, ollama.max_tokens_field), (false, "reasoning", "max_tokens"));
        assert_eq!(profile("groq").reasoning_roundtrip, ReasoningRoundtrip::Never);
        // An unknown preset leaves the generic profile; another profile kind ignores presets.
        assert_eq!(profile("no-such").max_tokens_field, "max_tokens");
        let ds = ProviderProfile::for_config(&ProviderConfig { profile: ProfileKind::Deepseek, preset: Some("openai".into()), ..ProviderConfig::default() });
        assert_eq!(ds.default_base_url, "https://api.deepseek.com");
    }

    #[test]
    fn metadata_link_local_and_non_addresses_are_refused_whatever_the_scheme() {
        for bad in [
            "https://169.254.169.254/latest",
            "https://169.254.1.1/v1",
            "https://2852039166/v1", // 169.254.169.254 written as one number
            "https://0xa9fea9fe/v1",
            "https://[fe80::1]/v1",
            "https://[febf::1]/v1",
            "https://[::ffff:169.254.169.254]/v1",
            "https://[64:ff9b::a9fe:a9fe]/v1",
            "https://0.0.0.0/v1",
            "https://[::]/v1",
            "https://224.0.0.1/v1",
            "https://255.255.255.255/v1",
            "https://[ff02::1]/v1",
            "https://metadata.google.internal/computeMetadata/v1",
            "http://metadata.google.internal/computeMetadata/v1",
            "https://METADATA.google.internal./v1",
            "https://metadata/v1",
            "http://metadata/v1",
            "https://100.100.100.200/v1",
            "http://100.100.100.200/v1",
            "https://[fd00:ec2::254]/v1",
            "http://[fd00:ec2::254]/v1",
            "https://168.63.129.16/v1",
        ] {
            let e = validate_base_url(bad).expect_err(bad);
            assert!(e.starts_with("base URL "), "{e}");
        }
        // Local servers over plain http and Tailscale's CGNAT range stay open.
        for ok in [
            "http://localhost:11434/v1",
            "http://127.0.0.1:1234/v1",
            "http://[::1]:8080/v1",
            "http://10.0.0.5/v1",
            "http://172.16.3.4:8000/v1",
            "http://192.168.1.20:8000/v1",
            "http://100.64.0.1/v1",
            "http://100.100.100.201:11434/v1",
            "http://100.127.255.254/v1",
            "http://[fd12:3456::1]:8000/v1",
            "http://gpu-box.local:8000/v1",
            "https://api.openai.com/v1",
            "https://metadata.example.com/v1",
        ] {
            assert!(validate_base_url(ok).is_ok(), "{ok}: {:?}", validate_base_url(ok));
        }
        assert!(!local_host("100.100.100.200") && !local_host("metadata.google.internal") && !local_host("169.254.169.254"));
    }

    #[test]
    fn a_presets_own_address_is_its_origin() {
        let openai = get("openai").unwrap();
        assert!(openai.is_own_address("https://api.openai.com/v1"));
        assert!(openai.is_own_address("https://API.openai.com/v2/"), "the path and the case of the host do not matter");
        for other in [
            "http://127.0.0.1:8080/v1",
            "https://api.openai.com.evil.example/v1",
            "https://proxy.example.com/v1",
            "https://api.openai.com:8443/v1",
            "http://api.openai.com/v1",
            "not a url",
        ] {
            assert!(!openai.is_own_address(other), "{other}");
        }
        assert!(get("ollama").unwrap().is_own_address("http://localhost:11434/v1"));
    }
}
