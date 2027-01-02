//! Built-in model metadata (context window, max output, modalities, prices).
//!
//! These are fallbacks: live discovery (`GET /models`) fills and overrides them. Prices are USD
//! per million tokens. DeepSeek bills half price off-peak (everything except Mon–Fri 01:00–04:00
//! and 06:00–10:00 UTC); the off-peak price is listed because that is what most hours (and
//! OpenRouter's base price) use. GLM prices are Z.ai's pay-as-you-go table; Coding Plan users pay
//! in plan credits instead.

use codado_core::config::ProfileKind;
use codado_core::{Effort, ModelInfo, Pricing};

/// Thinking is mandatory: Off is not offered (it maps to the lowest level).
const LHM: &[Effort] = &[Effort::Low, Effort::High, Effort::Max];
/// Thinking can be disabled.
const OLHM: &[Effort] = &[Effort::Off, Effort::Low, Effort::High, Effort::Max];

struct Entry {
    id: &'static str,
    name: &'static str,
    context: u64,
    max_out: u64,
    images: bool,
    reasoning: bool,
    efforts: &'static [Effort],
    /// (input miss, input cache hit, output) per million tokens.
    price: Option<(f64, f64, f64)>,
}

const DEEPSEEK: &[Entry] = &[
    Entry {
        id: "deepseek-flash",
        name: "DeepSeek-V4.1-Flash",
        context: 1_048_576,
        max_out: 393_216,
        images: true,
        reasoning: true,
        efforts: OLHM,
        price: Some((0.15, 0.003, 0.60)),
    },
    Entry {
        id: "deepseek-v4-pro",
        name: "DeepSeek-V4-Pro",
        context: 1_048_576,
        max_out: 393_216,
        images: false,
        reasoning: true,
        efforts: OLHM,
        price: Some((0.66, 0.022, 1.98)),
    },
];

const GLM: &[Entry] = &[
    Entry {
        id: "glm-5.3",
        name: "GLM-5.3",
        context: 1_000_000,
        max_out: 131_072,
        images: false,
        reasoning: true,
        efforts: LHM,
        price: Some((1.4, 0.26, 4.4)),
    },
    Entry {
        id: "glm-5.3-flash",
        name: "GLM-5.3-Flash",
        context: 1_000_000,
        max_out: 131_072,
        images: true,
        reasoning: true,
        efforts: LHM,
        price: Some((0.15, 0.03, 0.50)),
    },
    Entry {
        id: "glm-5.3-flashx",
        name: "GLM-5.3-FlashX",
        context: 1_000_000,
        max_out: 131_072,
        images: true,
        reasoning: true,
        efforts: LHM,
        price: Some((0.37, 0.075, 1.25)),
    },
    Entry {
        id: "glm-5.2",
        name: "GLM-5.2",
        context: 1_000_000,
        max_out: 131_072,
        images: false,
        reasoning: true,
        efforts: &[Effort::Off, Effort::High, Effort::Max],
        price: Some((1.4, 0.26, 4.4)),
    },
    Entry {
        id: "glm-4.7",
        name: "GLM-4.7",
        context: 204_800,
        max_out: 131_072,
        images: false,
        reasoning: true,
        efforts: &[Effort::Off, Effort::High],
        price: Some((0.6, 0.11, 2.2)),
    },
];

// Prices from OpenRouter's live /models on 2026-10-18 (base, non-peak).
const OPENROUTER: &[Entry] = &[
    Entry {
        id: "z-ai/glm-5.3",
        name: "Z.ai: GLM 5.3",
        context: 1_048_576,
        max_out: 131_072,
        images: false,
        reasoning: true,
        efforts: LHM,
        price: Some((0.079, 0.078, 1.0)),
    },
    Entry {
        id: "z-ai/glm-5.3-flash",
        name: "Z.ai: GLM 5.3 Flash",
        context: 1_048_576,
        max_out: 131_072,
        images: true,
        reasoning: true,
        efforts: LHM,
        price: Some((0.048, 0.006, 0.2)),
    },
    Entry {
        id: "deepseek/deepseek-v4.1-flash",
        name: "DeepSeek: DeepSeek V4.1 Flash",
        context: 1_048_576,
        max_out: 393_216,
        images: true,
        reasoning: true,
        efforts: OLHM,
        price: Some((0.0616, 0.0016, 0.144)),
    },
    Entry {
        id: "deepseek/deepseek-v4-pro",
        name: "DeepSeek: DeepSeek V4 Pro",
        context: 1_048_576,
        max_out: 384_000,
        images: false,
        reasoning: true,
        efforts: &[Effort::Off, Effort::High, Effort::Max],
        price: Some((0.2088, 0.0174, 0.4176)),
    },
];

/// Built-in models for a provider registered under `provider_id` with the given profile.
pub fn builtin_models(provider_id: &str, kind: ProfileKind) -> Vec<ModelInfo> {
    let table = match kind {
        ProfileKind::Deepseek => DEEPSEEK,
        ProfileKind::Glm => GLM,
        ProfileKind::Openrouter => OPENROUTER,
        ProfileKind::OpenaiCompat => &[],
    };
    table.iter().map(|e| e.to_info(provider_id)).collect()
}

/// Built-in entry for one model id, if known.
pub fn builtin_model(provider_id: &str, kind: ProfileKind, model_id: &str) -> Option<ModelInfo> {
    builtin_models(provider_id, kind).into_iter().find(|m| m.id == model_id)
}

/// Conservative metadata for a model nobody describes (custom or brand-new ids): 128k context,
/// text only, tools assumed.
pub fn synthesized_model(provider_id: &str, model_id: &str) -> ModelInfo {
    ModelInfo {
        provider: provider_id.to_owned(),
        id: model_id.to_owned(),
        display_name: model_id.to_owned(),
        context_window: 131_072,
        max_output_tokens: 32_768,
        supports_images: false,
        supports_reasoning: false,
        supports_tools: true,
        effort_levels: Vec::new(),
        pricing: None,
        source: "synthesized".to_owned(),
        context_source: Some(codado_core::ContextSource::Assumed),
    }
}

impl Entry {
    fn to_info(&self, provider: &str) -> ModelInfo {
        ModelInfo {
            provider: provider.to_owned(),
            id: self.id.to_owned(),
            display_name: self.name.to_owned(),
            context_window: self.context,
            max_output_tokens: self.max_out,
            supports_images: self.images,
            supports_reasoning: self.reasoning,
            supports_tools: true,
            effort_levels: self.efforts.to_vec(),
            pricing: self.price.map(|(input, hit, output)| Pricing {
                input_per_mtok: input,
                cache_hit_per_mtok: hit,
                output_per_mtok: output,
            }),
            source: "builtin".to_owned(),
            context_source: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deepseek_flash_matches_research() {
        let m = builtin_model("deepseek", ProfileKind::Deepseek, "deepseek-flash").unwrap();
        assert_eq!(m.display_name, "DeepSeek-V4.1-Flash");
        assert_eq!(m.context_window, 1_048_576);
        assert_eq!(m.max_output_tokens, 393_216);
        assert!(m.supports_images && m.supports_reasoning && m.supports_tools);
        assert_eq!(m.effort_levels, vec![Effort::Off, Effort::Low, Effort::High, Effort::Max]);
        assert_eq!(m.source, "builtin");
        assert!(m.pricing.unwrap().cache_hit_per_mtok < m.pricing.unwrap().input_per_mtok);
        let pro = builtin_model("deepseek", ProfileKind::Deepseek, "deepseek-v4-pro").unwrap();
        assert!(!pro.supports_images, "v4-pro silently drops images");
    }

    #[test]
    fn provider_id_is_used() {
        let ms = builtin_models("my-glm", ProfileKind::Glm);
        assert!(ms.iter().all(|m| m.provider == "my-glm"));
        assert!(ms.iter().any(|m| m.id == "glm-5.3-flash" && m.supports_images));
        assert!(ms.iter().any(|m| m.id == "glm-5.3" && !m.supports_images));
        let g53 = ms.iter().find(|m| m.id == "glm-5.3").unwrap();
        assert!(!g53.effort_levels.contains(&Effort::Off), "GLM-5.3 cannot disable thinking");
        assert!(builtin_models("x", ProfileKind::OpenaiCompat).is_empty());
    }

    #[test]
    fn openrouter_defaults_present() {
        let ids: Vec<String> =
            builtin_models("openrouter", ProfileKind::Openrouter).into_iter().map(|m| m.id).collect();
        for want in ["z-ai/glm-5.3", "z-ai/glm-5.3-flash", "deepseek/deepseek-v4.1-flash", "deepseek/deepseek-v4-pro"] {
            assert!(ids.iter().any(|i| i == want), "{want}");
        }
    }

    #[test]
    fn synthesized_is_conservative() {
        let m = synthesized_model("deepseek", "deepseek-future");
        assert_eq!(m.context_window, 131_072);
        assert!(!m.supports_images);
        assert!(m.supports_tools);
    }
}
