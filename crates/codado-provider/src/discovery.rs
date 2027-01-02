//! Live model discovery: parsing `GET /models` responses (DeepSeek, OpenRouter, Z.ai and plain
//! OpenAI-compatible lists), filtering, curation, and merging with built-in knowledge and config
//! overrides.

use crate::ProviderError;
use crate::catalog;
use codado_core::config::{ProfileKind, ProviderConfig};
use codado_core::{Effort, ModelInfo, Pricing};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// How a model accepts reasoning effort (OpenRouter's `reasoning` object).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffortSupport {
    /// No `supported_efforts` key: reasoning can only be switched on or off.
    OnOff,
    /// `supported_efforts: null`: every level is accepted.
    Any,
    /// The advertised levels (`"max"`, `"xhigh"`, `"high"`, `"medium"`, `"low"`, `"minimal"`, `"none"`).
    Levels(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReasoningCaps {
    /// Reasoning cannot be disabled (sending "none" is a 400).
    pub mandatory: bool,
    pub efforts: EffortSupport,
}

impl ReasoningCaps {
    pub fn accepts(&self, level: &str) -> bool {
        match &self.efforts {
            EffortSupport::OnOff => false,
            EffortSupport::Any => true,
            EffortSupport::Levels(v) => v.iter().any(|s| s == level),
        }
    }

    /// codado effort levels offered for these capabilities (openrouter.md §3.2).
    pub fn effort_levels(&self) -> Vec<Effort> {
        let mut out = Vec::new();
        match &self.efforts {
            EffortSupport::OnOff => {
                if !self.mandatory {
                    out.push(Effort::Off);
                }
                out.push(Effort::High);
            }
            EffortSupport::Any => {
                if !self.mandatory {
                    out.push(Effort::Off);
                }
                out.extend([Effort::Low, Effort::High, Effort::Max]);
            }
            EffortSupport::Levels(_) => {
                if !self.mandatory && self.accepts("none") {
                    out.push(Effort::Off);
                }
                if self.accepts("low") || self.accepts("minimal") {
                    out.push(Effort::Low);
                }
                out.push(Effort::High);
                if self.accepts("max") || self.accepts("xhigh") {
                    out.push(Effort::Max);
                }
            }
        }
        out
    }

    /// Best-effort reconstruction from a `ModelInfo` (cached catalogs carry no raw caps).
    pub fn from_model_info(m: &ModelInfo) -> Option<Self> {
        if !m.supports_reasoning {
            return None;
        }
        let mandatory = !m.effort_levels.is_empty() && !m.effort_levels.contains(&Effort::Off);
        let has_levels = m.effort_levels.iter().any(|e| matches!(e, Effort::Low | Effort::Max));
        if !has_levels {
            return Some(Self { mandatory, efforts: EffortSupport::OnOff });
        }
        let levels = m.effort_levels.iter().map(|e| crate::request::effort_str(*e).to_owned()).collect();
        Some(Self { mandatory, efforts: EffortSupport::Levels(levels) })
    }
}

/// One entry of a `/models` response with everything optional (each provider fills a different
/// subset; gaps are filled from the built-in catalog).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiscoveredModel {
    pub id: String,
    pub name: Option<String>,
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub supports_images: Option<bool>,
    pub supports_reasoning: Option<bool>,
    pub supports_tools: Option<bool>,
    pub effort_levels: Option<Vec<Effort>>,
    pub reasoning_caps: Option<ReasoningCaps>,
    pub pricing: Option<Pricing>,
    /// `YYYY-MM-DD` after which the model is gone.
    pub expiration_date: Option<String>,
    /// Produces text (false for image/audio generators).
    pub text_output: bool,
    /// A meta-router with dynamic pricing (`openrouter/auto`, price "-1").
    pub is_router: bool,
}

/// Parses a `/models` body. Accepts `{"data":[...]}` or a bare array.
pub fn parse_models_response(kind: ProfileKind, body: &str) -> Result<Vec<DiscoveredModel>, ProviderError> {
    let v: Value =
        serde_json::from_str(body.trim()).map_err(|e| ProviderError::Decode(format!("model list is not JSON: {e}")))?;
    let items = match &v {
        Value::Array(a) => a,
        Value::Object(o) => match o.get("data").or_else(|| o.get("models")) {
            Some(Value::Array(a)) => a,
            _ => return Err(ProviderError::Decode("model list has no `data` array".into())),
        },
        _ => return Err(ProviderError::Decode("model list is neither an object nor an array".into())),
    };
    Ok(items.iter().filter_map(|item| parse_model(kind, item)).collect())
}

fn parse_model(kind: ProfileKind, m: &Value) -> Option<DiscoveredModel> {
    let id = m.get("id").and_then(Value::as_str)?.trim();
    if id.is_empty() {
        return None;
    }
    let top = m.get("top_provider");
    let arch = m.get("architecture");
    // Mistral `capabilities{function_calling, vision, completion_chat}`, DeepInfra `metadata`.
    let caps = m.get("capabilities").filter(|c| c.is_object());
    let meta = m.get("metadata").filter(|c| c.is_object());
    let tags: Vec<&str> = meta.and_then(|x| x.get("tags")).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let flag = |v: Option<&Value>| v.and_then(Value::as_bool);
    let input_mods = arch.and_then(|a| a.get("input_modalities")).or_else(|| m.get("input_modalities"));
    let output_mods = arch.and_then(|a| a.get("output_modalities")).or_else(|| m.get("output_modalities"));
    // Modalities are names (`["text", "image"]`) or, in the model-spec lists some gateways serve
    // (OpenScale, `schema_version` 2.x), objects with a `type` that carry that modality's limits,
    // parameters and prices.
    let text_in = modality(input_mods, "text");
    let text_out = modality(output_mods, "text");
    let spec_params = text_out.and_then(|t| t.get("supported_parameters")).and_then(Value::as_object);
    let params: Option<Vec<&str>> = m
        .get("supported_parameters")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .or_else(|| spec_params.map(|p| p.keys().map(String::as_str).collect()));

    let mut d = DiscoveredModel {
        id: id.to_owned(),
        name: m.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned),
        context_window: positive(m.get("context_window"))
            .or_else(|| positive(m.get("context_length")))
            .or_else(|| positive(top.and_then(|t| t.get("context_length"))))
            .or_else(|| positive(m.get("max_context_length")))
            .or_else(|| positive(m.get("max_model_len")))
            .or_else(|| positive(meta.and_then(|x| x.get("context_length"))))
            .or_else(|| positive(text_in.and_then(|t| t.pointer("/supported_inputs/max_context_length/value")))),
        max_output_tokens: positive(m.get("max_output_tokens"))
            .or_else(|| positive(top.and_then(|t| t.get("max_completion_tokens"))))
            .or_else(|| positive(m.get("max_completion_tokens")))
            .or_else(|| positive(meta.and_then(|x| x.get("max_tokens"))))
            .or_else(|| positive(text_out.and_then(|t| t.pointer("/max_length/value")))),
        supports_images: input_mods
            .and_then(Value::as_array)
            .map(|a| a.iter().any(|x| modality_type(x) == Some("image")))
            .or_else(|| flag(caps.and_then(|c| c.get("vision"))))
            .or_else(|| flag(m.get("supports_image_in")))
            .or_else(|| (!tags.is_empty()).then(|| tags.contains(&"vision"))),
        text_output: output_mods.and_then(Value::as_array).is_none_or(|a| a.iter().any(|x| modality_type(x) == Some("text")))
            && chat_model(id, m, caps),
        expiration_date: m.get("expiration_date").and_then(Value::as_str).map(str::to_owned),
        is_router: id.starts_with("openrouter/"),
        ..DiscoveredModel::default()
    };

    if let Some(params) = &params {
        d.supports_tools = Some(params.contains(&"tools"));
        d.supports_reasoning = Some(params.contains(&"reasoning") || params.contains(&"include_reasoning"));
    }
    if let Some(t) = flag(caps.and_then(|c| c.get("function_calling"))) {
        d.supports_tools = Some(t);
    }
    if d.supports_reasoning.is_none() {
        d.supports_reasoning = flag(m.get("supports_reasoning")).or_else(|| tags.contains(&"reasoning").then_some(true));
    }

    // OpenRouter: the `reasoning` object drives effort levels and the request mapping.
    if let Some(r) = m.get("reasoning").filter(|r| r.is_object()) {
        let mandatory = r.get("mandatory").and_then(Value::as_bool).unwrap_or(false);
        let efforts = match r.get("supported_efforts") {
            None => EffortSupport::OnOff,
            Some(Value::Null) => EffortSupport::Any,
            Some(Value::Array(a)) => {
                EffortSupport::Levels(a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            }
            Some(_) => EffortSupport::OnOff,
        };
        let caps = ReasoningCaps { mandatory, efforts };
        d.supports_reasoning = Some(true);
        d.effort_levels = Some(caps.effort_levels());
        d.reasoning_caps = Some(caps);
    }

    // DeepSeek: `effort.supported_levels`; thinking can also be disabled (profile knowledge).
    if let Some(levels) = m.get("effort").and_then(|e| e.get("supported_levels")).and_then(Value::as_array) {
        let mut out = Vec::new();
        if kind == ProfileKind::Deepseek {
            out.push(Effort::Off);
        }
        for l in levels.iter().filter_map(Value::as_str) {
            let e = match l {
                "low" | "minimal" => Effort::Low,
                "high" | "medium" => Effort::High,
                "max" | "xhigh" | "ultra" => Effort::Max,
                "none" => Effort::Off,
                _ => continue,
            };
            if !out.contains(&e) {
                out.push(e);
            }
        }
        out.sort_by_key(|e| effort_rank(*e));
        d.supports_reasoning = Some(true);
        d.effort_levels = Some(out);
    }

    if let Some(p) = m.get("pricing").filter(|p| p.is_object()) {
        let input = per_mtok(p.get("prompt"));
        let output = per_mtok(p.get("completion"));
        match (input, output) {
            (Some(i), Some(o)) if i >= 0.0 && o >= 0.0 => {
                let hit = per_mtok(p.get("input_cache_read")).filter(|h| *h >= 0.0).unwrap_or(i);
                d.pricing = Some(Pricing { input_per_mtok: i, cache_hit_per_mtok: hit, output_per_mtok: o });
            }
            (Some(i), _) | (_, Some(i)) if i < 0.0 => d.is_router = true,
            _ => {}
        }
    }

    // Model-spec lists: `reasoning_effort` is an enum of the exact values the model takes. Only
    // the values codado sends as they are (`request::effort_str`) become levels, so every level
    // offered is one the model accepts (`medium` or `xhigh` alone would be sent as something else).
    if d.effort_levels.is_none()
        && let Some(values) = spec_params.and_then(|p| p.get("reasoning_effort")).and_then(|r| r.get("values")).and_then(Value::as_array)
    {
        let mut out: Vec<Effort> = values
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|v| match v {
                "none" => Some(Effort::Off),
                "low" => Some(Effort::Low),
                "high" => Some(Effort::High),
                "max" => Some(Effort::Max),
                _ => None,
            })
            .collect();
        out.sort_by_key(|e| effort_rank(*e));
        out.dedup();
        if out.iter().any(|e| *e != Effort::Off) {
            d.supports_reasoning = Some(true);
            d.effort_levels = Some(out);
        }
    }
    // Model-spec prices: per token, on the modality they apply to.
    if d.pricing.is_none() && !d.is_router {
        let price = |entry: Option<&Value>, ty: &str| {
            entry
                .and_then(|e| e.get("pricing"))
                .and_then(Value::as_array)?
                .iter()
                .find(|p| p.get("type").and_then(Value::as_str) == Some(ty) && p.get("unit").and_then(Value::as_str).is_none_or(|u| u == "token"))
                .and_then(|p| per_mtok(p.get("cost_usd")))
        };
        if let (Some(i), Some(o)) = (price(text_in, "prompt"), price(text_out, "completion"))
            && i >= 0.0
            && o >= 0.0
        {
            let hit = price(text_in, "cached_prompt").filter(|h| *h >= 0.0).unwrap_or(i);
            d.pricing = Some(Pricing { input_per_mtok: i, cache_hit_per_mtok: hit, output_per_mtok: o });
        }
    }
    Some(d)
}

/// A modality entry's name: the string itself, or an object's `type`.
fn modality_type(v: &Value) -> Option<&str> {
    v.as_str().or_else(|| v.get("type").and_then(Value::as_str))
}

/// The object entry for modality `ty` in a model-spec modality list.
fn modality<'a>(list: Option<&'a Value>, ty: &str) -> Option<&'a Value> {
    list?.as_array()?.iter().find(|x| x.is_object() && modality_type(x) == Some(ty))
}

/// Whether a listed model can chat: not when the service says so (`type` embedding/image/audio/
/// rerank/moderation, Mistral `completion_chat: false`), nor for ids of well-known non-chat
/// families (embeddings, speech, transcription, image and video generation, moderation), which
/// OpenAI-compatible lists mix in with the chat models.
fn chat_model(id: &str, m: &Value, caps: Option<&Value>) -> bool {
    if caps.and_then(|c| c.get("completion_chat")).and_then(Value::as_bool) == Some(false) {
        return false;
    }
    if let Some(t) = m.get("type").and_then(Value::as_str) {
        let t = t.to_ascii_lowercase();
        if ["embedding", "embeddings", "image", "audio", "rerank", "moderation", "transcribe", "speech", "video"].iter().any(|k| t.contains(k)) {
            return false;
        }
    }
    let id = id.to_ascii_lowercase();
    const NON_CHAT: &[&str] = &["embed", "whisper", "tts", "dall-e", "moderation", "rerank", "transcribe", "speech", "gpt-image", "imagen", "sora", "realtime", "-audio"];
    !NON_CHAT.iter().any(|k| id.contains(k))
}

fn effort_rank(e: Effort) -> u8 {
    match e {
        Effort::Off => 0,
        Effort::Low => 1,
        Effort::High => 2,
        Effort::Max => 3,
    }
}

fn positive(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 1.0).map(|f| f as u64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|n| *n > 0)
}

/// OpenRouter prices are per-token USD strings ("0.000000048") → USD per million tokens.
fn per_mtok(v: Option<&Value>) -> Option<f64> {
    let f = match v? {
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        Value::Number(n) => n.as_f64()?,
        _ => return None,
    };
    if !f.is_finite() {
        return None;
    }
    // Round away float noise (0.0000000016 × 1e6 = 0.0016000000000000003).
    Some(((f * 1e6) * 1e9).round() / 1e9)
}

/// Whether a `/models` body comes from a "new-api" gateway (what many OpenAI-compatible
/// resellers run): its entries list `supported_endpoint_types`, or the envelope has `success`. Its
/// model list carries no prices; its public `GET /api/pricing` does ([`parse_new_api_pricing`]).
pub fn looks_like_new_api(body: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(body) else { return false };
    v.get("success").is_some_and(Value::is_boolean)
        || v.get("data").and_then(Value::as_array).is_some_and(|d| d.iter().any(|m| m.get("supported_endpoint_types").is_some()))
}

/// Prices from a new-api gateway's `GET /api/pricing`, by model id. A per-token model
/// (`quota_type` 0) costs `model_ratio` × 2 USD per million input tokens (the gateway's quota unit:
/// 500 000 quota = 1 USD) times the default group's ratio; output costs that times
/// `completion_ratio`, cache hits that times `cache_ratio` (the input price without one).
/// Per-call models (`quota_type` 1) and models billed by an expression or a billing plugin (video,
/// images) are left out: no per-token price describes them.
pub fn parse_new_api_pricing(body: &str) -> HashMap<String, Pricing> {
    new_api_models(body).into_iter().filter_map(|(id, m)| m.pricing.map(|p| (id, p))).collect()
}

/// What a new-api pricing page says of a model: its per-token price, and its context window
/// (`context_length`, listed for some).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NewApiModel {
    pub pricing: Option<Pricing>,
    pub context_length: Option<u64>,
}

/// Every model of a new-api pricing page (see [`parse_new_api_pricing`]).
pub fn new_api_models(body: &str) -> HashMap<String, NewApiModel> {
    let mut out = HashMap::new();
    let Ok(v) = serde_json::from_str::<Value>(body) else { return out };
    let ratio = |x: Option<&Value>| x.and_then(Value::as_f64).filter(|r| r.is_finite() && *r >= 0.0);
    let groups = v.get("group_ratio");
    let first_auto = v.get("auto_groups").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str);
    let group = ratio(groups.and_then(|g| g.get("default")))
        .or_else(|| ratio(first_auto.and_then(|name| groups.and_then(|g| g.get(name)))))
        .unwrap_or(1.0);
    for m in v.get("data").and_then(Value::as_array).into_iter().flatten() {
        let Some(id) = m.get("model_name").and_then(Value::as_str) else { continue };
        let context_length = positive(m.get("context_length"));
        let entry: &mut NewApiModel = out.entry(id.to_owned()).or_default();
        entry.context_length = context_length;
        let per_token = m.get("quota_type").and_then(Value::as_i64).unwrap_or(0) == 0;
        let by_expression = m.get("billing_mode").and_then(Value::as_str).is_some_and(|b| b != "ratio")
            || m.get("billing_plugin_variants").and_then(Value::as_array).is_some_and(|v| !v.is_empty());
        let Some(model_ratio) = ratio(m.get("model_ratio")).filter(|r| *r > 0.0) else { continue };
        if !per_token || by_expression {
            continue;
        }
        let input = model_ratio * 2.0 * group;
        entry.pricing = Some(Pricing {
            input_per_mtok: input,
            cache_hit_per_mtok: input * ratio(m.get("cache_ratio")).unwrap_or(1.0),
            output_per_mtok: input * ratio(m.get("completion_ratio")).unwrap_or(1.0),
        });
    }
    out
}

/// Where a new-api gateway publishes its prices: `/api/pricing` on the base URL's host.
pub fn new_api_pricing_url(base_url: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(base_url).ok()?;
    url.set_path("/api/pricing");
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

/// Options for [`build_catalog`].
#[derive(Clone, Debug)]
pub struct CatalogOptions<'a> {
    pub provider_id: &'a str,
    pub kind: ProfileKind,
    /// Substring allow-list (empty = everything).
    pub filter: &'a [String],
    pub curate: bool,
    /// Config entries: always included, override everything else.
    pub overrides: &'a [ModelInfo],
    /// `YYYY-MM-DD`.
    pub today: &'a str,
}

impl<'a> CatalogOptions<'a> {
    pub fn from_config(provider_id: &'a str, config: &'a ProviderConfig, today: &'a str) -> Self {
        Self {
            provider_id,
            kind: config.profile,
            filter: &config.model_filter,
            curate: config.curate_models,
            overrides: &config.models,
            today,
        }
    }
}

/// The final model list of a provider: discovered entries (filtered, curated, gaps filled from
/// the built-in catalog) plus config overrides. Also returns the raw reasoning capabilities by id.
pub fn build_catalog(
    discovered: Vec<DiscoveredModel>,
    opts: &CatalogOptions<'_>,
) -> (Vec<ModelInfo>, HashMap<String, ReasoningCaps>) {
    let mut kept: Vec<DiscoveredModel> = discovered
        .into_iter()
        .filter(|d| usable(d, opts.today))
        .filter(|d| opts.filter.is_empty() || opts.filter.iter().any(|f| d.id.contains(f.as_str())))
        .collect();
    if opts.curate {
        kept = curate(kept, opts.today);
    }
    let builtin = catalog::builtin_models(opts.provider_id, opts.kind);
    let mut caps = HashMap::new();
    let mut models: Vec<ModelInfo> = kept
        .into_iter()
        .map(|d| {
            if let Some(c) = &d.reasoning_caps {
                caps.insert(d.id.clone(), c.clone());
            }
            merge_with_builtin(opts.provider_id, d, &builtin)
        })
        .collect();
    sort_models(&mut models);
    apply_overrides(opts.provider_id, &mut models, opts.overrides);
    (models, caps)
}

/// Every discovered model by id, before `model_filter` and curation, gaps filled from the
/// built-in catalog, plus the raw reasoning capabilities of each. Request building and
/// `ProviderRegistry::model_info` use it for ids the displayed list hides (a model the user
/// typed, a pinned older version), so they get real metadata instead of guesses.
pub fn index_models(
    provider_id: &str,
    kind: ProfileKind,
    discovered: &[DiscoveredModel],
) -> (HashMap<String, ModelInfo>, HashMap<String, ReasoningCaps>) {
    let builtin = catalog::builtin_models(provider_id, kind);
    let mut caps = HashMap::new();
    let mut models = HashMap::with_capacity(discovered.len());
    for d in discovered {
        if let Some(c) = &d.reasoning_caps {
            caps.insert(d.id.clone(), c.clone());
        }
        models.insert(d.id.clone(), merge_with_builtin(provider_id, d.clone(), &builtin));
    }
    (models, caps)
}

/// Models that can never be used for chat, whatever the curation setting.
fn usable(d: &DiscoveredModel, today: &str) -> bool {
    !d.id.ends_with(":batch") && d.text_output && !expired(d.expiration_date.as_deref(), today, 0)
}

fn expired(date: Option<&str>, today: &str, grace_days: i64) -> bool {
    let Some(exp) = date.map(str::trim).and_then(|d| d.get(..10)).and_then(parse_ymd) else { return false };
    let Some(now) = parse_ymd(today) else { return false };
    exp < now + grace_days
}

fn parse_ymd(s: &str) -> Option<i64> {
    let mut it = s.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    crate::retry::days_from_civil(y, m, d).map(|v| v as i64)
}

/// OpenRouter's routing variants (`model:free`, `model:nitro`...): the same model again, served
/// differently. Only these suffixes mark a variant; a `:` elsewhere is part of the name
/// (Ollama's `llama3.2:latest`, a Windows path from llama.cpp).
const ROUTING_VARIANTS: &[&str] = &["free", "batch", "beta", "extended", "thinking", "online", "nitro", "floor", "exacto"];

/// Whether `id` is an OpenRouter-style routing variant of another id.
fn is_routing_variant(id: &str) -> bool {
    id.rsplit_once(':').is_some_and(|(_, v)| ROUTING_VARIANTS.iter().any(|r| v.eq_ignore_ascii_case(r)))
}

/// Keeps the few models worth showing: no `:free`/`:batch`/other routing variants, no `~`
/// aliases, no dated snapshot of a model also listed undated, no `-exp` previews, nothing
/// expiring within two weeks, tools required, no meta-routers, and only the newest version within
/// each family (`glm-#-flash`, `deepseek-v#-pro`, ...). Removing everything yields an empty list.
pub fn curate(models: Vec<DiscoveredModel>, today: &str) -> Vec<DiscoveredModel> {
    let candidates: Vec<DiscoveredModel> = models
        .into_iter()
        .filter(|d| {
            !is_routing_variant(&d.id)
                && !d.id.contains('~')
                && !d.is_router
                && d.supports_tools != Some(false)
                && !is_experimental(&d.id)
                && !expired(d.expiration_date.as_deref(), today, 14)
        })
        .collect();
    // A dated snapshot goes only when its undated alias is listed too: then the alias is the one
    // to pick. Alone, the dated id can be the newest canonical model (`grok-4-0709`,
    // `kimi-k2-instruct-0905`), which must stay visible.
    let listed: HashSet<String> = candidates.iter().map(|d| d.id.to_ascii_lowercase()).collect();
    let candidates: Vec<DiscoveredModel> = candidates
        .into_iter()
        .filter(|d| undated(&d.id).is_none_or(|base| !listed.contains(&base.to_ascii_lowercase())))
        .collect();
    let mut newest: HashMap<String, Vec<u32>> = HashMap::new();
    for d in &candidates {
        if let Some(f) = family(&d.id) {
            let entry = newest.entry(f.variant_key).or_default();
            if f.version > *entry {
                *entry = f.version;
            }
        }
    }
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|d| match family(&d.id) {
            Some(f) => newest.get(&f.variant_key).is_none_or(|v| *v == f.version),
            None => true,
        })
        .filter(|d| seen.insert(d.id.clone()))
        .collect()
}

pub(crate) struct Family {
    /// Vendor + name before the version (`z-ai/glm`): used for sorting.
    pub stem: String,
    /// Id with the version replaced by `#` (`z-ai/glm-#-flash`): models sharing it supersede
    /// each other.
    pub variant_key: String,
    pub version: Vec<u32>,
}

/// Splits `vendor/name-1.2-variant` into family parts. `None` when the id has no version number.
pub(crate) fn family(id: &str) -> Option<Family> {
    let lower = id.to_ascii_lowercase();
    let (vendor, name) = match lower.split_once('/') {
        Some((v, n)) => (v, n),
        None => ("", lower.as_str()),
    };
    let bytes = name.as_bytes();
    let start = bytes.iter().position(u8::is_ascii_digit)?;
    let mut end = start;
    while end < bytes.len()
        && (bytes[end].is_ascii_digit() || (bytes[end] == b'.' && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)))
    {
        end += 1;
    }
    let version: Vec<u32> = name[start..end].split('.').filter_map(|p| p.parse().ok()).collect();
    let prefix = &name[..start];
    let stem_name = prefix.trim_end_matches(['-', '_', '.']);
    let stem_name = stem_name
        .strip_suffix("-v")
        .or_else(|| stem_name.strip_suffix('v').filter(|s| s.ends_with('-')))
        .unwrap_or(stem_name);
    let stem_name = stem_name.trim_end_matches(['-', '_']);
    let join = |n: &str| if vendor.is_empty() { n.to_owned() } else { format!("{vendor}/{n}") };
    Some(Family { stem: join(stem_name), variant_key: join(&format!("{prefix}#{}", &name[end..])), version })
}

/// `-MMDD`, `-YYYYMMDD` or `-YYYY-MM-DD` at the end of the id (before any `:variant`).
#[cfg(test)]
pub(crate) fn is_dated_snapshot(id: &str) -> bool {
    undated(id).is_some()
}

/// The id without its date (`-MMDD`, `-YYYYMMDD` or `-YYYY-MM-DD` before any `:variant`, which is
/// kept), or `None` when it has none.
pub(crate) fn undated(id: &str) -> Option<String> {
    let (base, variant) = match id.split_once(':') {
        Some((b, v)) => (b, Some(v)),
        None => (id, None),
    };
    let segs: Vec<&str> = base.rsplit('-').take(3).collect();
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let valid_md = |m: &str, d: &str| {
        let (Ok(m), Ok(d)) = (m.parse::<u32>(), d.parse::<u32>()) else { return false };
        (1..=12).contains(&m) && (1..=31).contains(&d)
    };
    let date_len = match segs.as_slice() {
        [d, m, y, ..] if digits(y, 4) && digits(m, 2) && digits(d, 2) && y.starts_with("20") && valid_md(m, d) => 11,
        [last, ..] if digits(last, 4) && valid_md(&last[..2], &last[2..]) => 5,
        [last, ..] if digits(last, 8) && last.starts_with("20") && valid_md(&last[4..6], &last[6..]) => 9,
        _ => return None,
    };
    // A bare date is no snapshot of anything.
    let stem = base.get(..base.len().checked_sub(date_len)?).filter(|s| !s.is_empty())?;
    Some(match variant {
        Some(v) => format!("{stem}:{v}"),
        None => stem.to_owned(),
    })
}

fn is_experimental(id: &str) -> bool {
    let name = id.rsplit('/').next().unwrap_or(id);
    name.split(['-', ':']).any(|s| s.eq_ignore_ascii_case("exp") || s.eq_ignore_ascii_case("experimental"))
}

fn merge_with_builtin(provider_id: &str, d: DiscoveredModel, builtin: &[ModelInfo]) -> ModelInfo {
    let b = builtin.iter().find(|b| b.id == d.id);
    let fallback = catalog::synthesized_model(provider_id, &d.id);
    let base = b.unwrap_or(&fallback);
    let context_window = d.context_window.unwrap_or(base.context_window);
    let max_output_tokens = d
        .max_output_tokens
        .or_else(|| b.map(|b| b.max_output_tokens))
        .unwrap_or_else(|| base.max_output_tokens.min(context_window));
    ModelInfo {
        provider: provider_id.to_owned(),
        id: d.id.clone(),
        display_name: d.name.unwrap_or_else(|| base.display_name.clone()),
        context_window,
        max_output_tokens,
        supports_images: d.supports_images.unwrap_or(base.supports_images),
        supports_reasoning: d.supports_reasoning.unwrap_or(base.supports_reasoning),
        supports_tools: d.supports_tools.unwrap_or(base.supports_tools),
        effort_levels: d.effort_levels.unwrap_or_else(|| base.effort_levels.clone()),
        pricing: d.pricing.or(base.pricing),
        source: "discovered".to_owned(),
        context_source: if d.context_window.is_some() { None } else { base.context_source },
    }
}

/// Groups by family stem, then cheapest first.
fn sort_models(models: &mut [ModelInfo]) {
    let price = |m: &ModelInfo| m.pricing.map(|p| p.input_per_mtok + p.output_per_mtok);
    models.sort_by(|a, b| {
        let (sa, sb) = (sort_stem(&a.id), sort_stem(&b.id));
        sa.cmp(&sb)
            .then_with(|| match (price(a), price(b)) {
                (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            })
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Family stem for grouping; ids without a version use their first name token
/// (`deepseek-flash` groups with `deepseek-v4-pro`).
fn sort_stem(id: &str) -> String {
    if let Some(f) = family(id) {
        return f.stem;
    }
    let lower = id.to_ascii_lowercase();
    let (vendor, name) = lower.split_once('/').unwrap_or(("", lower.as_str()));
    let first = name.split(['-', '_', '.']).next().unwrap_or(name);
    if vendor.is_empty() { first.to_owned() } else { format!("{vendor}/{first}") }
}

/// Config entries replace same-id entries (whole entry; config wins) or are appended.
pub fn apply_overrides(provider_id: &str, models: &mut Vec<ModelInfo>, overrides: &[ModelInfo]) {
    for o in overrides {
        let mut o = o.clone();
        o.provider = provider_id.to_owned();
        if o.source.is_empty() {
            o.source = "config".to_owned();
        }
        if o.display_name.is_empty() {
            o.display_name = o.id.clone();
        }
        match models.iter_mut().find(|m| m.id == o.id) {
            Some(slot) => *slot = o,
            None => models.push(o),
        }
    }
}

/// Built-in list merged with config overrides (the state before any discovery).
pub fn initial_catalog(provider_id: &str, config: &ProviderConfig) -> (Vec<ModelInfo>, HashMap<String, ReasoningCaps>) {
    let mut models = catalog::builtin_models(provider_id, config.profile);
    let caps = models.iter().filter_map(|m| builtin_caps(config.profile, &m.id).map(|c| (m.id.clone(), c))).collect();
    apply_overrides(provider_id, &mut models, &config.models);
    (models, caps)
}

/// Raw OpenRouter reasoning capabilities for the built-in OpenRouter entries (as listed by
/// `GET /models` on 2026-10-18).
fn builtin_caps(kind: ProfileKind, id: &str) -> Option<ReasoningCaps> {
    if kind != ProfileKind::Openrouter {
        return None;
    }
    let levels = |v: &[&str]| EffortSupport::Levels(v.iter().map(|s| (*s).to_owned()).collect());
    match id {
        "z-ai/glm-5.3" | "z-ai/glm-5.3-flash" => {
            Some(ReasoningCaps { mandatory: true, efforts: levels(&["max", "high", "low"]) })
        }
        "deepseek/deepseek-v4.1-flash" => {
            Some(ReasoningCaps { mandatory: false, efforts: levels(&["max", "high", "low", "none"]) })
        }
        "deepseek/deepseek-v4-pro" => {
            Some(ReasoningCaps { mandatory: false, efforts: levels(&["xhigh", "high", "none"]) })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new-api `/api/pricing` body, trimmed to what the parser reads.
    const NEW_API_PRICING: &str = r#"{"success":true,"auto_groups":["default"],"group_ratio":{"default":1,"vip":0.5},
      "data":[
        {"model_name":"flash-chat","quota_type":0,"model_ratio":0.04,"completion_ratio":4.375,"cache_ratio":0.125},
        {"model_name":"plain","quota_type":0,"model_ratio":1.5,"context_length":1048576},
        {"model_name":"per-call","quota_type":1,"model_ratio":0,"model_price":0.02},
        {"model_name":"image","quota_type":0,"model_ratio":37.5,"billing_mode":"tiered_expr","billing_expr":"fixed(0.1)"},
        {"model_name":"video","quota_type":0,"model_ratio":37.5,"billing_plugin_variants":[{"plugin_key":"v"}]}
      ]}"#;

    #[test]
    fn new_api_prices_come_from_ratios() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-12;
        let p = parse_new_api_pricing(NEW_API_PRICING);
        let flash = p["flash-chat"];
        assert!(close(flash.input_per_mtok, 0.08) && close(flash.output_per_mtok, 0.35) && close(flash.cache_hit_per_mtok, 0.01), "{flash:?}");
        let plain = p["plain"];
        assert!(close(plain.input_per_mtok, 3.0) && close(plain.output_per_mtok, 3.0) && close(plain.cache_hit_per_mtok, 3.0), "{plain:?}");
        assert!(!p.contains_key("per-call") && !p.contains_key("image") && !p.contains_key("video"), "no per-token price for those");
        // The default group's ratio applies.
        let half = parse_new_api_pricing(&NEW_API_PRICING.replace(r#""default":1,"#, r#""default":0.5,"#));
        assert!(close(half["flash-chat"].input_per_mtok, 0.04));
        assert!(parse_new_api_pricing("not json").is_empty());
        let models = new_api_models(NEW_API_PRICING);
        assert_eq!(models["plain"].context_length, Some(1_048_576));
        assert_eq!((models["image"].pricing, models["flash-chat"].context_length), (None, None));

        assert!(looks_like_new_api(r#"{"data":[{"id":"m","supported_endpoint_types":["openai"]}],"object":"list"}"#));
        assert!(looks_like_new_api(r#"{"data":[],"success":true}"#));
        assert!(!looks_like_new_api(r#"{"data":[{"id":"m","object":"model"}],"object":"list"}"#));
        assert_eq!(new_api_pricing_url("https://gw.example/v1").as_deref(), Some("https://gw.example/api/pricing"));
        assert_eq!(new_api_pricing_url("http://127.0.0.1:8080/v1/?x=1").as_deref(), Some("http://127.0.0.1:8080/api/pricing"));
    }

    #[test]
    fn openai_compatible_lists_drop_non_chat_models_and_read_more_metadata() {
        let openai = r#"{"object":"list","data":[{"id":"gpt-5.2"},{"id":"text-embedding-3-large"},{"id":"whisper-1"},{"id":"tts-1-hd"},{"id":"dall-e-3"},{"id":"gpt-image-1"},{"id":"omni-moderation-latest"},{"id":"gpt-4o-realtime-preview"},{"id":"gpt-4o-transcribe"}]}"#;
        let chat: Vec<String> = parse_models_response(ProfileKind::OpenaiCompat, openai).unwrap().into_iter().filter(|d| usable(d, TODAY)).map(|d| d.id).collect();
        assert_eq!(chat, vec!["gpt-5.2"]);
        let mistral = r#"{"data":[{"id":"mistral-medium-latest","max_context_length":131072,"capabilities":{"completion_chat":true,"function_calling":true,"vision":true}},{"id":"mistral-embed","capabilities":{"completion_chat":false}}]}"#;
        let d = parse_models_response(ProfileKind::OpenaiCompat, mistral).unwrap();
        assert!(usable(&d[0], TODAY) && !usable(&d[1], TODAY));
        assert_eq!((d[0].context_window, d[0].supports_tools, d[0].supports_images), (Some(131_072), Some(true), Some(true)));
        let vllm = r#"{"data":[{"id":"Qwen/Qwen3-Coder","max_model_len":65536}]}"#;
        assert_eq!(parse_models_response(ProfileKind::OpenaiCompat, vllm).unwrap()[0].context_window, Some(65_536));
        let deepinfra = r#"{"data":[{"id":"zai-org/GLM-5","metadata":{"context_length":202752,"max_tokens":32768,"tags":["reasoning","vision"]}}]}"#;
        let d = &parse_models_response(ProfileKind::OpenaiCompat, deepinfra).unwrap()[0];
        assert_eq!((d.context_window, d.max_output_tokens, d.supports_reasoning, d.supports_images), (Some(202_752), Some(32_768), Some(true), Some(true)));
        let together = r#"[{"id":"BAAI/bge-large-en-v1.5","type":"embedding"},{"id":"moonshotai/Kimi-K3","type":"chat","context_length":262144}]"#;
        let kept: Vec<String> = parse_models_response(ProfileKind::OpenaiCompat, together).unwrap().into_iter().filter(|d| usable(d, TODAY)).map(|d| d.id).collect();
        assert_eq!(kept, vec!["moonshotai/Kimi-K3"]);
    }


    const OPENROUTER: &str = include_str!("../tests/fixtures/openrouter_models.json");
    const DEEPSEEK: &str = include_str!("../tests/fixtures/deepseek_models.json");
    /// Three entries of OpenScale's `GET /v1/models` (2026-12-11), a model-spec list
    /// (`schema_version` 2.4) whose modalities are objects carrying limits, parameters and prices.
    const OPENSCALE: &str = include_str!("../tests/fixtures/openscale_models.json");
    const TODAY: &str = "2026-10-18";

    #[test]
    fn model_spec_lists_with_modality_objects_are_understood() {
        let all = parse_models_response(ProfileKind::OpenaiCompat, OPENSCALE).unwrap();
        let ds = all.iter().find(|d| d.id == "deepseek/deepseek-v4.1-flash").unwrap();
        assert!(ds.text_output && usable(ds, TODAY), "a text model, so usable");
        assert_eq!(ds.supports_images, Some(true));
        assert_eq!(ds.context_window, Some(1_048_568));
        assert_eq!(ds.max_output_tokens, Some(384_000));
        assert_eq!(ds.supports_tools, Some(true));
        assert_eq!(ds.supports_reasoning, Some(true));
        assert_eq!(ds.effort_levels.as_deref(), Some(&[Effort::Off, Effort::Low, Effort::High, Effort::Max][..]));
        let p = ds.pricing.expect("prices from the modality objects");
        assert!(
            (p.input_per_mtok - 0.06).abs() < 1e-9 && (p.cache_hit_per_mtok - 0.003).abs() < 1e-9 && (p.output_per_mtok - 0.24).abs() < 1e-9,
            "{p:?}"
        );
        // Only the values sent as they are become levels: `medium` and `xhigh` are left out.
        let qwen = all.iter().find(|d| d.id == "qwen/qwen3.8-27b").unwrap();
        assert_eq!(qwen.effort_levels.as_deref(), Some(&[Effort::Off, Effort::Low][..]));
        let text_only = all.iter().find(|d| d.id == "z-ai/glm-5.3-abliterated").unwrap();
        assert_eq!(text_only.supports_images, Some(false));
        assert!(text_only.text_output);
        // What used to leave nothing ("no discovered model passed model_filter [] and curation").
        for curate in [true, false] {
            let opts = CatalogOptions { provider_id: "openscale", kind: ProfileKind::OpenaiCompat, filter: &[], curate, overrides: &[], today: TODAY };
            let (models, _) = build_catalog(all.clone(), &opts);
            assert!(models.iter().any(|m| m.source == "discovered" && m.id == "deepseek/deepseek-v4.1-flash"), "curate={curate}: {models:?}");
        }
    }

    fn or_opts<'a>(filter: &'a [String], curate: bool, overrides: &'a [ModelInfo]) -> CatalogOptions<'a> {
        CatalogOptions {
            provider_id: "openrouter",
            kind: ProfileKind::Openrouter,
            filter,
            curate,
            overrides,
            today: TODAY,
        }
    }

    fn ids(models: &[ModelInfo]) -> Vec<&str> {
        models.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn openrouter_fixture_parses() {
        let d = parse_models_response(ProfileKind::Openrouter, OPENROUTER).unwrap();
        assert!(d.len() > 100, "{}", d.len());
        let flash = d.iter().find(|m| m.id == "z-ai/glm-5.3-flash").unwrap();
        assert_eq!(flash.context_window, Some(1_048_576));
        assert_eq!(flash.max_output_tokens, Some(943_718));
        assert_eq!(flash.supports_images, Some(true));
        assert_eq!(flash.supports_tools, Some(true));
        assert!(flash.reasoning_caps.as_ref().unwrap().mandatory);
        assert_eq!(flash.effort_levels.as_deref(), Some(&[Effort::Low, Effort::High, Effort::Max][..]));
        let p = flash.pricing.unwrap();
        assert!((p.input_per_mtok - 0.048).abs() < 1e-12, "{p:?}");
        assert!((p.cache_hit_per_mtok - 0.006).abs() < 1e-12);
        assert!((p.output_per_mtok - 0.2).abs() < 1e-12);
    }

    #[test]
    fn openrouter_effort_levels_follow_research_rule() {
        let d = parse_models_response(ProfileKind::Openrouter, OPENROUTER).unwrap();
        let get = |id: &str| d.iter().find(|m| m.id == id).unwrap().effort_levels.clone().unwrap_or_default();
        assert_eq!(get("deepseek/deepseek-v4.1-flash"), vec![Effort::Off, Effort::Low, Effort::High, Effort::Max]);
        assert_eq!(
            get("deepseek/deepseek-v4-pro"),
            vec![Effort::Off, Effort::High, Effort::Max],
            "xhigh counts as max"
        );
        assert_eq!(get("z-ai/glm-5.3"), vec![Effort::Low, Effort::High, Effort::Max], "mandatory: no Off");
        // On/off-only (no supported_efforts key).
        assert_eq!(get("z-ai/glm-5.1"), vec![Effort::Off, Effort::High]);
    }

    #[test]
    fn default_filter_and_curation_on_real_list() {
        let filter = vec!["z-ai/glm-5".to_owned(), "deepseek/deepseek-v4".to_owned()];
        let d = parse_models_response(ProfileKind::Openrouter, OPENROUTER).unwrap();
        let (models, caps) = build_catalog(d, &or_opts(&filter, true, &[]));
        let got = ids(&models);
        for want in [
            "z-ai/glm-5.3",
            "z-ai/glm-5.3-flash",
            "z-ai/glm-5.3-flashx",
            "deepseek/deepseek-v4.1-flash",
            "deepseek/deepseek-v4-pro",
        ] {
            assert!(got.contains(&want), "missing {want}: {got:?}");
        }
        for gone in [
            "z-ai/glm-5.2",       // superseded by 5.3
            "z-ai/glm-5.1",       // superseded
            "z-ai/glm-5",         // superseded
            "z-ai/glm-5.3:batch", // batch variant
            "z-ai/glm-5.3-flash:batch",
            "deepseek/deepseek-v4.1-flash:batch",
            "deepseek/deepseek-v4-flash",        // superseded by v4.1-flash
            "deepseek/deepseek-v4.1-flash-1017", // dated snapshot
            "deepseek/deepseek-v4-pro-0813",     // dated snapshot
            "deepseek/deepseek-v4-flash-0731",
            "deepseek/deepseek-v4-flash-vision-exp", // -exp preview
            "~deepseek/deepseek-v4-flash-latest",    // alias
        ] {
            assert!(!got.contains(&gone), "{gone} should be curated out: {got:?}");
        }
        assert!((5..=15).contains(&models.len()), "{got:?}");
        assert!(models.iter().all(|m| m.source == "discovered" && m.provider == "openrouter" && m.supports_tools));
        // Sorted by family (deepseek before z-ai), cheapest first inside a family.
        let first_glm = got.iter().position(|i| i.starts_with("z-ai/")).unwrap();
        assert!(got[..first_glm].iter().all(|i| i.starts_with("deepseek/")));
        let glm_prices: Vec<f64> = models[first_glm..]
            .iter()
            .filter(|m| family(&m.id).unwrap().stem == "z-ai/glm")
            .map(|m| m.pricing.map(|p| p.input_per_mtok + p.output_per_mtok).unwrap_or(f64::MAX))
            .collect();
        assert!(glm_prices.windows(2).all(|w| w[0] <= w[1]), "{glm_prices:?}");
        assert!(caps.get("z-ai/glm-5.3").unwrap().mandatory);
    }

    #[test]
    fn index_keeps_models_hidden_by_filter_and_curation() {
        let filter = vec!["z-ai/glm-5".to_owned(), "deepseek/deepseek-v4".to_owned()];
        let d = parse_models_response(ProfileKind::Openrouter, OPENROUTER).unwrap();
        let (index, caps) = index_models("openrouter", ProfileKind::Openrouter, &d);
        let (models, _) = build_catalog(d.clone(), &or_opts(&filter, true, &[]));
        assert!(index.len() > 100 && index.len() > models.len(), "{} indexed", index.len());
        // Superseded within its family, so not listed, but its real data is kept.
        assert!(!models.iter().any(|m| m.id == "z-ai/glm-5.1"));
        let old = index.get("z-ai/glm-5.1").expect("curated-out models are indexed");
        assert_eq!((old.source.as_str(), old.provider.as_str()), ("discovered", "openrouter"));
        assert!(old.supports_reasoning);
        assert_eq!(old.effort_levels, vec![Effort::Off, Effort::High]);
        assert_eq!(caps.get("z-ai/glm-5.1").map(|c| &c.efforts), Some(&EffortSupport::OnOff));
        // Models that survive the filter carry the same data in both.
        let listed = models.iter().find(|m| m.id == "z-ai/glm-5.3").unwrap();
        assert_eq!(index.get("z-ai/glm-5.3"), Some(listed));
        assert!(caps.get("z-ai/glm-5.3").unwrap().mandatory);
    }

    #[test]
    fn unfiltered_uncurated_keeps_hundreds_minus_unusable() {
        let d = parse_models_response(ProfileKind::Openrouter, OPENROUTER).unwrap();
        let total = d.len();
        let (models, _) = build_catalog(d, &or_opts(&[], false, &[]));
        assert!(models.len() < total, "batch variants are always dropped");
        assert!(!models.iter().any(|m| m.id.ends_with(":batch")));
        assert!(models.iter().any(|m| m.id.ends_with(":free")), "free kept when not curating");
        assert!(models.iter().any(|m| m.id.starts_with('~')), "aliases kept when not curating");
    }

    #[test]
    fn curation_without_filter_is_much_smaller() {
        let d = parse_models_response(ProfileKind::Openrouter, OPENROUTER).unwrap();
        let total = d.len();
        let (models, _) = build_catalog(d, &or_opts(&[], true, &[]));
        assert!(models.len() < total / 2, "{} of {total}", models.len());
        assert!(models.iter().all(|m| !m.id.contains(':') && !m.id.contains('~') && m.supports_tools));
    }

    #[test]
    fn expired_models_are_dropped() {
        let mut d = DiscoveredModel {
            id: "a/old-1".into(),
            text_output: true,
            expiration_date: Some("2026-10-01".into()),
            ..Default::default()
        };
        assert!(!usable(&d, TODAY));
        d.expiration_date = Some("2026-10-25".into());
        assert!(usable(&d, TODAY), "not yet expired");
        assert!(curate(vec![d.clone()], TODAY).is_empty(), "expiring within two weeks is curated out");
        d.expiration_date = Some("2027-06-01".into());
        assert_eq!(curate(vec![d.clone()], TODAY).len(), 1);
        // Malformed dates never panic and never expire a model.
        for bad in ["2026-10-1é", "é", "", "tomorrow", "2026-13-45"] {
            d.expiration_date = Some(bad.into());
            assert!(usable(&d, TODAY), "{bad}");
        }
    }

    #[test]
    fn deepseek_list_maps_and_fills_pricing_from_builtin() {
        let d = parse_models_response(ProfileKind::Deepseek, DEEPSEEK).unwrap();
        let opts = CatalogOptions {
            provider_id: "deepseek",
            kind: ProfileKind::Deepseek,
            filter: &[],
            curate: true,
            overrides: &[],
            today: TODAY,
        };
        let (models, _) = build_catalog(d, &opts);
        assert_eq!(ids(&models), vec!["deepseek-flash", "deepseek-v4-pro"]);
        let flash = &models[0];
        assert_eq!(flash.display_name, "DeepSeek-V4.1-Flash");
        assert_eq!(flash.context_window, 1_048_576);
        assert_eq!(flash.max_output_tokens, 393_216);
        assert!(flash.supports_images && flash.supports_reasoning && flash.supports_tools);
        assert_eq!(flash.effort_levels, vec![Effort::Off, Effort::Low, Effort::High, Effort::Max]);
        assert!(flash.pricing.is_some(), "prices come from the built-in table");
        assert_eq!(flash.source, "discovered");
        assert!(!models[1].supports_images);
    }

    #[test]
    fn bare_openai_list_uses_builtin_or_conservative_defaults() {
        let body = r#"{"object":"list","data":[{"id":"glm-5.3","object":"model","created":1,"owned_by":"z-ai"},{"id":"glm-5.3-highspeed","object":"model"},{"id":"glm-4.5","object":"model"},{"id":"glm-5.3-flash","object":"model"}]}"#;
        let d = parse_models_response(ProfileKind::Glm, body).unwrap();
        let opts = CatalogOptions {
            provider_id: "glm",
            kind: ProfileKind::Glm,
            filter: &[],
            curate: true,
            overrides: &[],
            today: TODAY,
        };
        let (models, _) = build_catalog(d, &opts);
        let got = ids(&models);
        assert!(got.contains(&"glm-5.3") && got.contains(&"glm-5.3-flash") && got.contains(&"glm-5.3-highspeed"));
        assert!(!got.contains(&"glm-4.5"), "superseded by glm-5.3");
        let m = models.iter().find(|m| m.id == "glm-5.3").unwrap();
        assert_eq!(m.context_window, 1_000_000);
        assert_eq!(m.effort_levels, vec![Effort::Low, Effort::High, Effort::Max]);
        let unknown = models.iter().find(|m| m.id == "glm-5.3-highspeed").unwrap();
        assert_eq!(unknown.context_window, 131_072);
        assert!(!unknown.supports_images);
    }

    #[test]
    fn config_overrides_win_and_are_always_included() {
        let filter = vec!["z-ai/glm-5".to_owned()];
        let mut custom = catalog::synthesized_model("whatever", "my/custom-model");
        custom.context_window = 4242;
        custom.source = String::new();
        let mut over = catalog::synthesized_model("x", "z-ai/glm-5.3");
        over.context_window = 7;
        let overrides = vec![custom, over];
        let d = parse_models_response(ProfileKind::Openrouter, OPENROUTER).unwrap();
        let (models, _) = build_catalog(d, &or_opts(&filter, true, &overrides));
        let c = models.iter().find(|m| m.id == "my/custom-model").unwrap();
        assert_eq!((c.context_window, c.provider.as_str(), c.source.as_str()), (4242, "openrouter", "config"));
        assert_eq!(models.iter().find(|m| m.id == "z-ai/glm-5.3").unwrap().context_window, 7);
        assert_eq!(models.iter().filter(|m| m.id == "z-ai/glm-5.3").count(), 1);
    }

    #[test]
    fn family_parsing() {
        let f = family("z-ai/glm-5.3-flash").unwrap();
        assert_eq!(
            (f.stem.as_str(), f.variant_key.as_str(), f.version.clone()),
            ("z-ai/glm", "z-ai/glm-#-flash", vec![5, 3])
        );
        let f = family("deepseek/deepseek-v4.1-flash").unwrap();
        assert_eq!((f.stem.as_str(), f.variant_key.as_str()), ("deepseek/deepseek", "deepseek/deepseek-v#-flash"));
        assert_eq!(family("deepseek/deepseek-v4-pro").unwrap().variant_key, "deepseek/deepseek-v#-pro");
        assert_eq!(family("glm-5").unwrap().version, vec![5]);
        assert_eq!(family("openai/gpt-4o-mini").unwrap().variant_key, "openai/gpt-#o-mini");
        assert!(family("mistral/codestral").is_none());
        assert!(family("z-ai/glm-5.3").unwrap().version > family("z-ai/glm-5").unwrap().version);
    }

    #[test]
    fn dated_snapshots_and_previews() {
        for id in ["deepseek/deepseek-v4-pro-0813", "x/model-20250101", "openai/gpt-4o-2024-08-06", "a/b-1231:free"] {
            assert!(is_dated_snapshot(id), "{id}");
        }
        for id in ["z-ai/glm-5.3", "qwen/qwen3-235b-a22b-2507", "x/model-9000", "x/model-8b", "meta/llama-3.1-405b"] {
            assert!(!is_dated_snapshot(id), "{id}");
        }
        assert!(is_experimental("deepseek/deepseek-v3.2-exp"));
        assert!(is_experimental("google/gemini-2.0-flash-exp:free"));
        assert!(!is_experimental("x/expert-model"));
        assert_eq!(undated("openai/gpt-4o-2024-08-06").as_deref(), Some("openai/gpt-4o"));
        assert_eq!(undated("x/model-20250101").as_deref(), Some("x/model"));
        assert_eq!(undated("a/b-1231:free").as_deref(), Some("a/b:free"));
        assert_eq!(undated("0905"), None, "a bare date is no snapshot");
    }

    fn chat(id: &str) -> DiscoveredModel {
        DiscoveredModel { id: id.into(), text_output: true, ..Default::default() }
    }

    fn curated(list: &[&str]) -> Vec<String> {
        curate(list.iter().map(|id| chat(id)).collect(), TODAY).into_iter().map(|d| d.id).collect()
    }

    #[test]
    fn a_dated_id_is_hidden_only_next_to_its_undated_alias() {
        // Alone, the dated id is the canonical name of the newest model.
        assert_eq!(curated(&["grok-4-0709", "grok-code-fast-1"]), ["grok-4-0709", "grok-code-fast-1"]);
        assert_eq!(curated(&["moonshotai/kimi-k2-instruct-0905"]), ["moonshotai/kimi-k2-instruct-0905"]);
        // Next to its alias, the snapshot goes and the alias stays.
        assert_eq!(curated(&["gpt-4o-2024-08-06", "gpt-4o"]), ["gpt-4o"]);
        assert_eq!(curated(&["x/model-0905", "X/Model"]), ["X/Model"]);
        // An alias that is itself curated out (a routing variant) does not hide the snapshot.
        assert_eq!(curated(&["x/model-0905", "x/model:free"]), ["x/model-0905"]);
    }

    #[test]
    fn local_server_ids_with_a_colon_survive_curation() {
        // Ollama tags every model; llama.cpp on Windows may report the model's path.
        let ollama = r#"{"object":"list","data":[{"id":"llama3.2:latest"},{"id":"qwen2.5-coder:7b"},{"id":"gpt-oss:20b"}]}"#;
        let d = parse_models_response(ProfileKind::OpenaiCompat, ollama).unwrap();
        let opts = CatalogOptions { provider_id: "ollama", kind: ProfileKind::OpenaiCompat, filter: &[], curate: true, overrides: &[], today: TODAY };
        let (models, _) = build_catalog(d, &opts);
        assert_eq!(ids(&models).len(), 3, "{:?}", ids(&models));
        assert_eq!(curated(&[r"C:\models\qwen3-coder-30b.gguf"]), [r"C:\models\qwen3-coder-30b.gguf"]);
        // OpenRouter's routing variants still go.
        assert_eq!(curated(&["z-ai/glm-5.3", "z-ai/glm-5.3:free", "z-ai/glm-5.3:nitro", "z-ai/glm-5.3:batch"]), ["z-ai/glm-5.3"]);
        // Curating everything away leaves an empty list, not an error.
        assert!(curated(&["x/a:free", "~x/alias"]).is_empty());
    }

    #[test]
    fn caps_reconstruction_from_model_info() {
        let m = catalog::builtin_model("openrouter", ProfileKind::Openrouter, "z-ai/glm-5.3").unwrap();
        let c = ReasoningCaps::from_model_info(&m).unwrap();
        assert!(c.mandatory);
        assert!(c.accepts("low") && c.accepts("max") && !c.accepts("none"));
        let mut toggle = m.clone();
        toggle.effort_levels = vec![Effort::Off, Effort::High];
        assert_eq!(ReasoningCaps::from_model_info(&toggle).unwrap().efforts, EffortSupport::OnOff);
        let mut none = m;
        none.supports_reasoning = false;
        assert!(ReasoningCaps::from_model_info(&none).is_none());
    }

    #[test]
    fn invalid_bodies() {
        assert!(parse_models_response(ProfileKind::Openrouter, "nope").is_err());
        assert!(parse_models_response(ProfileKind::Openrouter, r#"{"x":1}"#).is_err());
        assert!(
            parse_models_response(ProfileKind::Openrouter, r#"{"data":[{"noid":1},{"id":""}]}"#).unwrap().is_empty()
        );
        assert_eq!(parse_models_response(ProfileKind::Openrouter, "\n  [{\"id\":\"a\"}]").unwrap().len(), 1);
    }
}
