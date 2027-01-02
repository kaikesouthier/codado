use crate::Provider;
use crate::catalog;
use crate::openai::OpenAiCompatProvider;
use codado_core::config::{Config, ProviderConfig};
use codado_core::{ContextSource, ModelInfo, ModelRef};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// Time budget for one provider's `GET /models` during [`ProviderRegistry::refresh_all`].
pub const REFRESH_TIMEOUT: Duration = Duration::from_secs(20);

/// All providers, keyed by id. Cheap to clone; clones share registrations and model updates.
#[derive(Clone, Default)]
pub struct ProviderRegistry {
    inner: Arc<RwLock<Inner>>,
}

#[derive(Default)]
struct Inner {
    providers: BTreeMap<String, Arc<dyn Provider>>,
    configs: HashMap<String, ProviderConfig>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// One `OpenAiCompatProvider` per `[providers.*]` entry. Entries that fail to build are
    /// skipped and reported in the returned warnings.
    pub fn from_config(config: &Config) -> (Self, Vec<String>) {
        let mut reg = Self::new();
        let mut warnings = Vec::new();
        for (id, cfg) in &config.providers {
            match OpenAiCompatProvider::new(id.clone(), cfg) {
                Ok(p) => {
                    reg.write().configs.insert(id.clone(), cfg.clone());
                    reg.register(Arc::new(p));
                }
                Err(e) => warnings.push(format!("provider {id} skipped: {e}")),
            }
        }
        (reg, warnings)
    }

    /// Adds or replaces a provider (tests register mocks this way; future plugins too).
    pub fn register(&mut self, provider: Arc<dyn Provider>) {
        let id = provider.id().to_owned();
        self.write().providers.insert(id, provider);
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Provider>> {
        self.read().providers.get(id).cloned()
    }

    /// Ids of all registered providers, sorted.
    pub fn provider_ids(&self) -> Vec<String> {
        self.read().providers.keys().cloned().collect()
    }

    /// Metadata for a model: the provider's current list (discovered, or built-in before
    /// discovery, with config overrides), then everything its last discovery reported (ids
    /// hidden by `model_filter` or curation), then the built-in catalog, then config entries. An
    /// id nobody knows under a known provider gets conservative synthesized metadata (128k
    /// context, no images) so custom models still work. Unknown providers give `None`.
    pub fn model_info(&self, model: &ModelRef) -> Option<ModelInfo> {
        let (provider, config) = {
            let g = self.read();
            (g.providers.get(&model.provider).cloned()?, g.configs.get(&model.provider).cloned())
        };
        let models = provider.models();
        let find = |id: &str| -> Option<ModelInfo> {
            if let Some(m) = models.iter().find(|m| m.id == id) {
                return Some(m.clone());
            }
            if let Some(m) = provider.discovered_model(id) {
                return Some(m);
            }
            let cfg = config.as_ref()?;
            catalog::builtin_model(&model.provider, cfg.profile, id).or_else(|| {
                cfg.models.iter().find(|m| m.id == id).map(|m| {
                    let mut m = m.clone();
                    m.provider = model.provider.clone();
                    m
                })
            })
        };
        let found = find(&model.model).or_else(|| {
            // OpenRouter routing suffixes (`:nitro`, `:floor`, ...) share the base model's data.
            let (base, _) = model.model.split_once(':')?;
            let mut m = find(base)?;
            m.id = model.model.clone();
            Some(m)
        });
        let mut info = found.unwrap_or_else(|| catalog::synthesized_model(&model.provider, &model.model));
        if let Some(c) = &config {
            correct_size(c, &mut info);
        }
        Some(info)
    }

    /// Every provider's current models, grouped by provider id.
    pub fn list_models(&self) -> Vec<ModelInfo> {
        let providers: Vec<(Arc<dyn Provider>, Option<ProviderConfig>)> = {
            let g = self.read();
            g.providers.iter().map(|(id, p)| (p.clone(), g.configs.get(id).filter(|c| !c.context_sizes.is_empty()).cloned())).collect()
        };
        let mut out = Vec::new();
        for (p, config) in providers {
            let mut models = p.models();
            if let Some(c) = &config {
                models.iter_mut().for_each(|m| correct_size(c, m));
            }
            out.extend(models);
        }
        out
    }

    /// Refreshes every provider with `discover_models` concurrently (bounded time, e.g. 20 s
    /// each). Failures keep the previous list and are returned as warnings.
    pub async fn refresh_all(&self) -> Vec<String> {
        self.refresh_all_with_timeout(REFRESH_TIMEOUT).await
    }

    /// [`refresh_all`](Self::refresh_all) with a custom per-provider time budget.
    pub async fn refresh_all_with_timeout(&self, timeout: Duration) -> Vec<String> {
        let targets: Vec<(String, Arc<dyn Provider>)> = {
            let g = self.read();
            g.providers
                .iter()
                .filter(|(id, _)| g.configs.get(*id).is_none_or(|c| c.discover_models))
                .map(|(id, p)| (id.clone(), Arc::clone(p)))
                .collect()
        };
        let tasks = targets.into_iter().map(|(id, provider)| async move {
            match tokio::time::timeout(timeout, provider.refresh_models()).await {
                Ok(Ok(_)) => None,
                Ok(Err(e)) => Some(format!("{id}: model discovery failed ({e}); keeping the previous model list")),
                Err(_) => Some(format!(
                    "{id}: model discovery timed out after {:.1} s; keeping the previous model list",
                    timeout.as_secs_f64()
                )),
            }
        });
        futures::future::join_all(tasks).await.into_iter().flatten().collect()
    }

    /// Seeds providers with a previously cached catalog (daemon start, before discovery).
    pub fn seed_models(&self, models: Vec<ModelInfo>) {
        let mut by_provider: HashMap<String, Vec<ModelInfo>> = HashMap::new();
        for m in models {
            by_provider.entry(m.provider.clone()).or_default().push(m);
        }
        for (id, group) in by_provider {
            if let Some(p) = self.get(&id) {
                p.seed_models(group);
            }
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Inner> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }
}

/// The size the user gave for a model (`context_sizes`) in place of an assumed one.
fn correct_size(config: &ProviderConfig, m: &mut ModelInfo) {
    if m.context_source == Some(ContextSource::Assumed)
        && let Some(&size) = config.context_sizes.get(&m.id).filter(|s| **s > 0)
    {
        m.context_window = size;
        m.max_output_tokens = m.max_output_tokens.min(size);
        m.context_source = Some(ContextSource::User);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EventStream, ProviderError};
    use async_trait::async_trait;
    use codado_core::chat::ChatRequest;
    use codado_core::config::ProfileKind;
    use std::sync::Mutex;
    use tokio_util::sync::CancellationToken;

    struct Mock {
        id: String,
        models: Mutex<Vec<ModelInfo>>,
        refresh: fn() -> Result<(), ProviderError>,
        delay: Duration,
    }

    #[async_trait]
    impl Provider for Mock {
        fn id(&self) -> &str {
            &self.id
        }
        fn models(&self) -> Vec<ModelInfo> {
            self.models.lock().unwrap().clone()
        }
        async fn refresh_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
            tokio::time::sleep(self.delay).await;
            (self.refresh)()?;
            let mut m = catalog::synthesized_model(&self.id, "fresh");
            m.source = "discovered".into();
            *self.models.lock().unwrap() = vec![m];
            Ok(self.models())
        }
        fn seed_models(&self, models: Vec<ModelInfo>) {
            *self.models.lock().unwrap() = models;
        }
        async fn stream(&self, _req: ChatRequest, _cancel: CancellationToken) -> Result<EventStream, ProviderError> {
            Err(ProviderError::Config("mock".into()))
        }
    }

    fn mock(id: &str, refresh: fn() -> Result<(), ProviderError>, delay: Duration) -> Arc<Mock> {
        Arc::new(Mock { id: id.into(), models: Mutex::new(vec![]), refresh, delay })
    }

    #[test]
    fn from_config_builds_defaults_and_reports_bad_entries() {
        let mut config = Config::default();
        config.providers.insert(
            "broken".into(),
            ProviderConfig { profile: ProfileKind::OpenaiCompat, base_url: String::new(), ..ProviderConfig::default() },
        );
        let (reg, warnings) = ProviderRegistry::from_config(&config);
        assert_eq!(reg.provider_ids(), vec!["deepseek", "glm", "openrouter"]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("broken"));
        let models = reg.list_models();
        assert!(models.iter().any(|m| m.provider == "deepseek" && m.id == "deepseek-flash"));
        assert!(models.iter().any(|m| m.provider == "openrouter" && m.id == "z-ai/glm-5.3-flash"));
    }

    #[test]
    fn an_assumed_size_is_marked_and_the_users_correction_counts_only_there() {
        let mut config = Config::default();
        config.providers.insert(
            "own".into(),
            ProviderConfig {
                profile: ProfileKind::OpenaiCompat,
                base_url: "https://own.example/v1".into(),
                context_sizes: [("quiet".to_owned(), 256_000), ("told".to_owned(), 999_000)].into(),
                ..ProviderConfig::default()
            },
        );
        let (reg, _) = ProviderRegistry::from_config(&config);
        let found = |id: &str| ModelInfo { source: "discovered".into(), ..catalog::synthesized_model("own", id) };
        let told = ModelInfo { context_window: 32_000, context_source: None, ..found("told") };
        reg.seed_models(vec![found("quiet"), found("other"), told]);
        let size = |id: &str| {
            let i = reg.model_info(&ModelRef::new("own", id)).unwrap();
            let listed = reg.list_models().into_iter().find(|m| m.provider == "own" && m.id == id).unwrap();
            assert_eq!((listed.context_window, listed.context_source), (i.context_window, i.context_source), "{id}");
            (i.context_window, i.context_source)
        };
        assert_eq!(size("quiet"), (256_000, Some(ContextSource::User)));
        assert_eq!(size("other"), (131_072, Some(ContextSource::Assumed)));
        assert_eq!(size("told"), (32_000, None), "the provider's own word wins");
    }

    #[test]
    fn a_base_url_with_credentials_is_skipped_and_the_warning_does_not_repeat_them() {
        let mut config = Config::default();
        for (id, url) in [
            ("userinfo", "https://alice:hunter2-secret@gateway.example/v1"),
            ("query", "https://gateway.example/v1?api_key=query-secret"),
        ] {
            config.providers.insert(
                id.into(),
                ProviderConfig { profile: ProfileKind::OpenaiCompat, base_url: url.into(), ..ProviderConfig::default() },
            );
        }
        let (reg, warnings) = ProviderRegistry::from_config(&config);
        assert_eq!(reg.provider_ids(), vec!["deepseek", "glm", "openrouter"], "the entries are not registered");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        for w in &warnings {
            assert!(w.contains("skipped"), "{w}");
            assert!(!w.contains("hunter2-secret") && !w.contains("query-secret"), "{w}");
        }
    }

    #[test]
    fn model_info_lookup_order() {
        let mut config = Config::default();
        let ds = config.providers.get_mut("deepseek").unwrap();
        let mut custom = catalog::synthesized_model("deepseek", "deepseek-custom");
        custom.context_window = 5000;
        custom.source = "config".into();
        ds.models.push(custom);
        let (reg, _) = ProviderRegistry::from_config(&config);
        let flash = reg.model_info(&"deepseek/deepseek-flash".parse().unwrap()).unwrap();
        assert_eq!(flash.context_window, 1_048_576);
        assert!(flash.supports_images);
        let c = reg.model_info(&"deepseek/deepseek-custom".parse().unwrap()).unwrap();
        assert_eq!(c.context_window, 5000);
        let unknown = reg.model_info(&"deepseek/deepseek-v9".parse().unwrap()).unwrap();
        assert_eq!((unknown.context_window, unknown.supports_images), (131_072, false));
        assert_eq!(unknown.source, "synthesized");
        assert!(reg.model_info(&"nope/x".parse().unwrap()).is_none());
        let nitro = reg.model_info(&"openrouter/z-ai/glm-5.3:nitro".parse().unwrap()).unwrap();
        assert_eq!(nitro.id, "z-ai/glm-5.3:nitro");
        assert_eq!(nitro.context_window, 1_048_576);
    }

    #[test]
    fn clones_share_registrations() {
        let reg = ProviderRegistry::new();
        let mut clone = reg.clone();
        clone.register(mock("m", || Ok(()), Duration::ZERO));
        assert!(reg.get("m").is_some());
        assert!(reg.model_info(&"m/anything".parse().unwrap()).is_some());
    }

    #[tokio::test]
    async fn refresh_all_collects_warnings_and_keeps_going() {
        let mut reg = ProviderRegistry::new();
        reg.register(mock("ok", || Ok(()), Duration::ZERO));
        reg.register(mock("bad", || Err(ProviderError::Network("boom".into())), Duration::ZERO));
        let warnings = reg.refresh_all().await;
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].starts_with("bad:") && warnings[0].contains("boom"), "{warnings:?}");
        assert!(reg.list_models().iter().any(|m| m.provider == "ok" && m.id == "fresh"));
    }

    #[tokio::test]
    async fn refresh_all_times_out_slow_providers() {
        let mut reg = ProviderRegistry::new();
        reg.register(mock("slow", || Ok(()), Duration::from_secs(3600)));
        reg.register(mock("fast", || Ok(()), Duration::from_millis(10)));
        let started = std::time::Instant::now();
        let warnings = reg.refresh_all_with_timeout(Duration::from_millis(300)).await;
        assert!(started.elapsed() < Duration::from_secs(5), "providers refresh concurrently");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("timed out"), "{warnings:?}");
        assert!(reg.list_models().iter().any(|m| m.provider == "fast"));
    }

    #[test]
    fn seed_models_routes_by_provider() {
        let mut reg = ProviderRegistry::new();
        reg.register(mock("a", || Ok(()), Duration::ZERO));
        reg.register(mock("b", || Ok(()), Duration::ZERO));
        reg.seed_models(vec![catalog::synthesized_model("a", "x"), catalog::synthesized_model("zzz", "y")]);
        assert_eq!(reg.get("a").unwrap().models().len(), 1);
        assert!(reg.get("b").unwrap().models().is_empty());
    }
}
