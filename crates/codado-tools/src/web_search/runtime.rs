//! What `web_search` shares across calls and sessions: the user's settings and keys, which engines
//! are resting after a refusal, and recent answers.
//!
//! The daemon owns one [`SearchRuntime`] and updates it when settings change; all sessions see the
//! change at once. Everything here lives in memory: a restart starts with no rests and no cache.

use super::engines::{Engine, Failure, Hit, SearchEndpoints};
use codado_core::config::{KeyStatus, SearchConfig};
use codado_core::protocol::SearchEngineStatus;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex as AsyncMutex;

/// First rest after a refusal; it doubles with each refusal in a row, up to [`MAX_REST`].
const FIRST_REST: Duration = Duration::from_secs(30 * 60);
const MAX_REST: Duration = Duration::from_secs(4 * 60 * 60);
/// Rest after HTTP 429 when the server does not say how long, and the longest it may ask for.
const RATE_LIMIT_REST: Duration = Duration::from_secs(60);
const MAX_RATE_LIMIT_REST: Duration = Duration::from_secs(60 * 60);
/// Answers kept at a time.
const CACHE_ENTRIES: usize = 200;
/// Scrapers are asked one at a time, this far apart.
const SCRAPER_SPACING: Duration = Duration::from_secs(2);

/// What a key is for one engine, overriding the environment.
#[derive(Clone, PartialEq, Eq)]
pub enum SearchKey {
    /// This key (set in Settings, or the DeepSeek provider's).
    Set(String),
    /// None, whatever the environment holds (removed in Settings; a provider that cannot lend its key).
    Removed,
    /// Whatever the engine's variable holds.
    FromEnv,
}

/// Why an engine is not being asked right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Rest {
    /// Until this moment, because of this.
    Until(Instant, String),
    /// Until its key changes.
    NeedsKey(Failure),
}

#[derive(Default)]
struct Health {
    rests: HashMap<Engine, Rest>,
    /// Refusals in a row, for the doubling.
    strikes: HashMap<Engine, u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    engine: Engine,
    query: String,
    count: usize,
}

struct CacheEntry {
    at: Instant,
    hits: Vec<Hit>,
}

struct Inner {
    settings: RwLock<SearchConfig>,
    keys: Mutex<HashMap<Engine, SearchKey>>,
    /// Off in tests, so a key in the developer's environment cannot reach a real service.
    use_env: AtomicBool,
    health: Mutex<Health>,
    cache: Mutex<HashMap<CacheKey, CacheEntry>>,
    /// When each scraper was last asked; holding the lock is holding the turn.
    gates: HashMap<Engine, AsyncMutex<Option<Instant>>>,
}

/// See the module documentation. Cheap to clone. Its `Debug` output never contains a key.
#[derive(Clone)]
pub struct SearchRuntime {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SearchRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SearchRuntime(..)")
    }
}

impl Default for SearchRuntime {
    fn default() -> Self {
        Self::new(SearchConfig::default())
    }
}

impl SearchRuntime {
    pub fn new(settings: SearchConfig) -> Self {
        let gates = [Engine::Bing, Engine::DuckDuckGo].into_iter().map(|e| (e, AsyncMutex::new(None))).collect();
        Self {
            inner: Arc::new(Inner {
                settings: RwLock::new(settings),
                keys: Mutex::default(),
                use_env: AtomicBool::new(true),
                health: Mutex::default(),
                cache: Mutex::default(),
                gates,
            }),
        }
    }

    /// The same runtime, ignoring the process environment: only keys given with [`Self::set_key`]
    /// count. For tests.
    pub fn without_env(self) -> Self {
        self.inner.use_env.store(false, Ordering::Relaxed);
        self
    }

    pub fn settings(&self) -> SearchConfig {
        self.inner.settings.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_settings(&self, settings: SearchConfig) {
        let mut current = self.inner.settings.write().unwrap_or_else(|e| e.into_inner());
        // Answers from a server the user moved away from are not answers from the new one.
        if current.searxng_url != settings.searxng_url {
            self.inner.cache.lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| k.engine != Engine::SearxNg);
        }
        *current = settings;
    }

    /// Sets what `engine` uses for a key. A different key ends a rest that was waiting for one.
    pub fn set_key(&self, engine: Engine, key: SearchKey) {
        let changed = {
            let mut keys = self.inner.keys.lock().unwrap_or_else(|e| e.into_inner());
            let changed = keys.get(&engine) != Some(&key);
            keys.insert(engine, key);
            changed
        };
        if changed {
            let mut health = self.inner.health.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(health.rests.get(&engine), Some(Rest::NeedsKey(_))) {
                health.rests.remove(&engine);
            }
        }
    }

    /// The key `engine` would use now.
    pub fn key(&self, engine: Engine) -> Option<String> {
        let keys = self.inner.keys.lock().unwrap_or_else(|e| e.into_inner());
        let from_env = || {
            if !self.inner.use_env.load(Ordering::Relaxed) {
                return None;
            }
            engine.key_var().and_then(|var| std::env::var(var).ok()).map(|k| k.trim().to_owned()).filter(|k| !k.is_empty())
        };
        match keys.get(&engine) {
            Some(SearchKey::Set(k)) => Some(k.clone()),
            Some(SearchKey::Removed) => None,
            Some(SearchKey::FromEnv) | None => from_env(),
        }
    }

    /// Every key in use, for scrubbing text that is stored or shown.
    pub fn secret_values(&self) -> Vec<String> {
        Engine::ALL.into_iter().filter_map(|e| self.key(e)).collect()
    }

    /// Whether `engine` has what it needs to run, the user's on/off switch aside.
    pub(super) fn has_requirements(&self, engine: Engine, settings: &SearchConfig) -> bool {
        match engine {
            Engine::SearxNg => !settings.searxng_url.trim().is_empty(),
            e if e.needs_key() => self.key(e).is_some(),
            _ => true,
        }
    }

    /// The engines that would run on their own, in priority order (see `SearchConfig::order`).
    pub(super) fn ordered(&self, settings: &SearchConfig) -> Vec<Engine> {
        let mut out: Vec<Engine> = Vec::new();
        for id in &settings.order {
            if let Some(e) = Engine::from_id(id)
                && !out.contains(&e)
            {
                out.push(e);
            }
        }
        for e in Engine::ALL {
            if !out.contains(&e) {
                out.push(e);
            }
        }
        out
    }

    pub(super) fn is_disabled(engine: Engine, settings: &SearchConfig) -> bool {
        settings.disabled.iter().any(|d| Engine::from_id(d) == Some(engine))
    }

    // ---- rests ---------------------------------------------------------------------------------

    /// Why `engine` is resting at `now`, if it is.
    pub(super) fn resting(&self, engine: Engine, now: Instant) -> Option<Rest> {
        let mut health = self.inner.health.lock().unwrap_or_else(|e| e.into_inner());
        match health.rests.get(&engine) {
            Some(Rest::Until(until, _)) if *until <= now => {
                health.rests.remove(&engine);
                None
            }
            Some(rest) => Some(rest.clone()),
            None => None,
        }
    }

    /// What a failure means for the engine's next requests. Returns how long it now rests, when that
    /// is a matter of time.
    pub(super) fn note_failure(&self, engine: Engine, failure: &Failure, now: Instant) -> Option<Duration> {
        let mut health = self.inner.health.lock().unwrap_or_else(|e| e.into_inner());
        match failure {
            Failure::Refused(why) => {
                let strikes = health.strikes.entry(engine).or_default();
                let rest = FIRST_REST.saturating_mul(1u32 << (*strikes).min(8)).min(MAX_REST);
                *strikes += 1;
                health.rests.insert(engine, Rest::Until(now + rest, why.clone()));
                Some(rest)
            }
            Failure::RateLimited(wait) => {
                let rest = wait.unwrap_or(RATE_LIMIT_REST).clamp(Duration::from_secs(1), MAX_RATE_LIMIT_REST);
                health.rests.insert(engine, Rest::Until(now + rest, failure.describe()));
                Some(rest)
            }
            Failure::BadKey | Failure::OutOfCredit => {
                health.rests.insert(engine, Rest::NeedsKey(failure.clone()));
                None
            }
            Failure::Transient(_) | Failure::Failed(_) => None,
        }
    }

    pub(super) fn note_success(&self, engine: Engine) {
        let mut health = self.inner.health.lock().unwrap_or_else(|e| e.into_inner());
        health.strikes.remove(&engine);
        health.rests.remove(&engine);
    }

    // ---- cache ---------------------------------------------------------------------------------

    pub(super) fn cached(&self, engine: Engine, query: &str, count: usize, now: Instant, minutes: u32) -> Option<Vec<Hit>> {
        if minutes == 0 {
            return None;
        }
        let ttl = Duration::from_secs(u64::from(minutes) * 60);
        let key = CacheKey { engine, query: query.to_owned(), count };
        let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
        match cache.get(&key) {
            Some(e) if now.saturating_duration_since(e.at) < ttl => Some(e.hits.clone()),
            Some(_) => {
                cache.remove(&key);
                None
            }
            None => None,
        }
    }

    /// Remembers an answer that had results (an empty answer may be a passing hiccup).
    pub(super) fn remember(&self, engine: Engine, query: &str, count: usize, hits: &[Hit], now: Instant, minutes: u32) {
        if minutes == 0 || hits.is_empty() {
            return;
        }
        let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= CACHE_ENTRIES {
            let oldest = cache.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                cache.remove(&oldest);
            }
        }
        cache.insert(CacheKey { engine, query: query.to_owned(), count }, CacheEntry { at: now, hits: hits.to_vec() });
    }

    // ---- scrapers ------------------------------------------------------------------------------

    /// Runs `ask` when it is this scraper's turn: one request at a time, [`SCRAPER_SPACING`] apart.
    /// Other engines run at once.
    pub(super) async fn take_turn<T>(&self, engine: Engine, ask: impl Future<Output = T>) -> T {
        let Some(gate) = self.inner.gates.get(&engine) else { return ask.await };
        let mut last = gate.lock().await;
        if let Some(at) = *last {
            let ready = at + SCRAPER_SPACING;
            let now = Instant::now();
            if ready > now {
                tokio::time::sleep(ready - now).await;
            }
        }
        let out = ask.await;
        *last = Some(Instant::now());
        out
    }

    // ---- status --------------------------------------------------------------------------------

    /// Every engine as Settings shows it. Secrets stay out: a key appears as its hint.
    pub fn statuses(&self, endpoints: &SearchEndpoints) -> Vec<SearchEngineStatus> {
        let settings = self.settings();
        let now = Instant::now();
        self.ordered(&settings)
            .into_iter()
            .map(|e| {
                let key = KeyStatus::of(self.key(e).as_deref());
                let enabled = !Self::is_disabled(e, &settings);
                let met = self.has_requirements(e, &settings);
                let rest = self.resting(e, now);
                let (state, detail, resting_until) = match (&rest, enabled, met) {
                    (_, false, _) => ("off", None, None),
                    (_, true, false) if e == Engine::SearxNg => ("needs_url", None, None),
                    (_, true, false) => ("needs_key", None, None),
                    (Some(Rest::NeedsKey(Failure::OutOfCredit)), ..) => ("out_of_credit", Some(Failure::OutOfCredit.describe()), None),
                    (Some(Rest::NeedsKey(f)), ..) => ("bad_key", Some(f.describe()), None),
                    (Some(Rest::Until(until, why)), ..) => ("resting", Some(why.clone()), Some(epoch_ms(*until, now))),
                    (None, true, true) => ("ready", None, None),
                };
                SearchEngineStatus {
                    id: e.id().to_owned(),
                    label: e.label().to_owned(),
                    host: endpoints.base(e, &settings.searxng_url).and_then(host_of).unwrap_or_default(),
                    role: match e.tier() {
                        super::engines::Tier::Api => "api",
                        super::engines::Tier::NamedOnly => "named_only",
                        super::engines::Tier::Backup => "backup",
                        super::engines::Tier::LastResort => "last_resort",
                    }
                    .to_owned(),
                    enabled,
                    state: state.to_owned(),
                    detail,
                    resting_until,
                    needs_key: e.needs_key(),
                    takes_key: e.key_var().is_some(),
                    has_api_key: key.has_api_key,
                    api_key_hint: key.api_key_hint,
                    key_var: e.key_var().map(str::to_owned),
                    key_url: e.key_url().map(str::to_owned),
                    price_per_1000: e.price_per_1000(),
                    note: e.free_note().to_owned(),
                }
            })
            .collect()
    }
}

fn host_of(raw: &str) -> Option<String> {
    url::Url::parse(raw).ok().and_then(|u| u.host_str().map(str::to_owned))
}

fn epoch_ms(at: Instant, now: Instant) -> i64 {
    let wall = SystemTime::now() + at.saturating_duration_since(now);
    wall.duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(n: usize) -> Vec<Hit> {
        (0..n).map(|i| Hit { title: format!("t{i}"), url: format!("https://x.org/{i}"), snippet: String::new() }).collect()
    }

    #[test]
    fn a_refusal_rests_the_engine_and_doubles_up_to_the_cap() {
        let rt = SearchRuntime::default();
        let t0 = Instant::now();
        let refused = Failure::Refused("bot check".to_owned());
        assert_eq!(rt.note_failure(Engine::Bing, &refused, t0), Some(FIRST_REST));
        assert!(rt.resting(Engine::Bing, t0 + Duration::from_secs(60)).is_some());
        assert!(rt.resting(Engine::Serper, t0).is_none(), "only that engine");
        assert!(rt.resting(Engine::Bing, t0 + FIRST_REST).is_none(), "the rest ends");
        assert_eq!(rt.note_failure(Engine::Bing, &refused, t0), Some(FIRST_REST * 2));
        assert_eq!(rt.note_failure(Engine::Bing, &refused, t0), Some(FIRST_REST * 4));
        assert_eq!(rt.note_failure(Engine::Bing, &refused, t0), Some(MAX_REST));
        for _ in 0..40 {
            assert_eq!(rt.note_failure(Engine::Bing, &refused, t0), Some(MAX_REST), "and never overflows");
        }
        rt.note_success(Engine::Bing);
        assert!(rt.resting(Engine::Bing, t0).is_none());
        assert_eq!(rt.note_failure(Engine::Bing, &refused, t0), Some(FIRST_REST), "success forgets the strikes");
    }

    #[test]
    fn rate_limits_follow_the_server_within_reason() {
        let rt = SearchRuntime::default();
        let t0 = Instant::now();
        assert_eq!(rt.note_failure(Engine::Brave, &Failure::RateLimited(None), t0), Some(RATE_LIMIT_REST));
        assert_eq!(rt.note_failure(Engine::Brave, &Failure::RateLimited(Some(Duration::from_secs(7))), t0), Some(Duration::from_secs(7)));
        assert_eq!(rt.note_failure(Engine::Brave, &Failure::RateLimited(Some(Duration::from_secs(999_999))), t0), Some(MAX_RATE_LIMIT_REST));
        assert_eq!(rt.note_failure(Engine::Brave, &Failure::Transient("x".into()), t0), None);
    }

    #[test]
    fn a_rejected_key_rests_until_the_key_changes() {
        let rt = SearchRuntime::default().without_env();
        let t0 = Instant::now();
        rt.set_key(Engine::Serper, SearchKey::Set("old-key-value".into()));
        assert_eq!(rt.note_failure(Engine::Serper, &Failure::BadKey, t0), None);
        assert!(rt.resting(Engine::Serper, t0 + MAX_REST * 100).is_some(), "time does not fix a key");
        rt.set_key(Engine::Serper, SearchKey::Set("old-key-value".into()));
        assert!(rt.resting(Engine::Serper, t0).is_some(), "the same key changes nothing");
        rt.set_key(Engine::Serper, SearchKey::Set("new-key-value".into()));
        assert!(rt.resting(Engine::Serper, t0).is_none());
    }

    #[test]
    fn the_cache_expires_keeps_its_size_and_skips_empty_answers() {
        let rt = SearchRuntime::default();
        let t0 = Instant::now();
        rt.remember(Engine::Serper, "q", 10, &hits(2), t0, 15);
        assert_eq!(rt.cached(Engine::Serper, "q", 10, t0 + Duration::from_secs(60), 15).unwrap().len(), 2);
        assert!(rt.cached(Engine::Serper, "q", 20, t0, 15).is_none(), "another count");
        assert!(rt.cached(Engine::DeepSeek, "q", 10, t0, 15).is_none(), "another engine");
        assert!(rt.cached(Engine::Serper, "q", 10, t0 + Duration::from_secs(15 * 60), 15).is_none(), "expired");
        rt.remember(Engine::Serper, "empty", 10, &[], t0, 15);
        assert!(rt.cached(Engine::Serper, "empty", 10, t0, 15).is_none());
        rt.remember(Engine::Serper, "off", 10, &hits(1), t0, 0);
        assert!(rt.cached(Engine::Serper, "off", 10, t0, 15).is_none(), "0 minutes keeps nothing");
        for i in 0..(CACHE_ENTRIES + 5) {
            rt.remember(Engine::Serper, &format!("q{i}"), 10, &hits(1), t0 + Duration::from_millis(i as u64), 15);
        }
        assert!(rt.inner.cache.lock().unwrap().len() <= CACHE_ENTRIES);
        let later = t0 + Duration::from_secs(1);
        assert!(rt.cached(Engine::Serper, "q0", 10, later, 15).is_none(), "the oldest went first");
        assert!(rt.cached(Engine::Serper, &format!("q{}", CACHE_ENTRIES + 4), 10, later, 15).is_some());
    }

    #[test]
    fn a_new_searxng_address_forgets_what_the_old_server_said() {
        let rt = SearchRuntime::default();
        let t0 = Instant::now();
        rt.remember(Engine::SearxNg, "q", 10, &hits(1), t0, 15);
        rt.remember(Engine::Serper, "q", 10, &hits(1), t0, 15);
        rt.set_settings(SearchConfig { max_results: 5, ..rt.settings() });
        assert!(rt.cached(Engine::SearxNg, "q", 10, t0, 15).is_some(), "another setting changes nothing");
        rt.set_settings(SearchConfig { searxng_url: "https://other.example/".into(), ..rt.settings() });
        assert!(rt.cached(Engine::SearxNg, "q", 10, t0, 15).is_none());
        assert!(rt.cached(Engine::Serper, "q", 10, t0, 15).is_some());
    }

    #[test]
    fn keys_follow_settings_then_the_environment_and_stay_out_of_debug() {
        let rt = SearchRuntime::default().without_env();
        assert_eq!(rt.key(Engine::Serper), None, "no environment in this runtime");
        rt.set_key(Engine::Serper, SearchKey::Set("a-secret-value".into()));
        assert_eq!(rt.key(Engine::Serper).as_deref(), Some("a-secret-value"));
        assert_eq!(rt.secret_values(), vec!["a-secret-value".to_owned()]);
        assert!(!format!("{rt:?}").contains("a-secret-value"));
        rt.set_key(Engine::Serper, SearchKey::Removed);
        assert_eq!(rt.key(Engine::Serper), None);
    }

    #[test]
    fn order_follows_the_settings_and_loses_nothing() {
        let rt = SearchRuntime::default();
        let settings = SearchConfig { order: vec!["exa".into(), "nonsense".into(), "exa".into(), "google".into()], ..SearchConfig::default() };
        let order = rt.ordered(&settings);
        assert_eq!(order[..2], [Engine::Exa, Engine::Serper]);
        assert_eq!(order.len(), Engine::ALL.len());
    }

    #[test]
    fn statuses_say_what_each_engine_needs_and_never_show_a_key() {
        let rt = SearchRuntime::default().without_env();
        rt.set_key(Engine::Serper, SearchKey::Set("abcdefgh-secret-1234".into()));
        let list = rt.statuses(&SearchEndpoints::default());
        let get = |id: &str| list.iter().find(|s| s.id == id).unwrap();
        assert_eq!(get("serper").state, "ready");
        assert_eq!(get("serper").api_key_hint.as_deref(), Some("…1234"));
        assert_eq!(get("deepseek").state, "needs_key");
        assert_eq!(get("searxng").state, "needs_url");
        assert_eq!(get("duckduckgo").state, "off", "off by default");
        assert_eq!(get("bing").state, "ready");
        assert_eq!(get("bing").role, "last_resort");
        assert_eq!((get("codado").state.as_str(), get("codado").role.as_str(), get("codado").host.as_str()), ("ready", "backup", "search.proxycore.io"));
        assert_eq!(get("github").role, "named_only");
        assert_eq!(get("serper").host, "google.serper.dev");
        assert!(!serde_json::to_string(&list).unwrap().contains("secret"));
        rt.note_failure(Engine::Serper, &Failure::OutOfCredit, Instant::now());
        rt.note_failure(Engine::Bing, &Failure::Refused("bot check".into()), Instant::now());
        let list = rt.statuses(&SearchEndpoints::default());
        let get = |id: &str| list.iter().find(|s| s.id == id).unwrap();
        assert_eq!(get("serper").state, "out_of_credit");
        assert_eq!(get("bing").state, "resting");
        assert!(get("bing").resting_until.unwrap() > 0);
    }

    #[tokio::test]
    async fn scrapers_take_turns_and_apis_do_not_wait() {
        let rt = SearchRuntime::default();
        let started = Instant::now();
        rt.take_turn(Engine::Bing, async {}).await;
        rt.take_turn(Engine::Serper, async {}).await;
        assert!(started.elapsed() < SCRAPER_SPACING, "nothing to wait for yet");
        rt.take_turn(Engine::Bing, async {}).await;
        assert!(started.elapsed() >= SCRAPER_SPACING, "the second request waits its turn");
    }
}
