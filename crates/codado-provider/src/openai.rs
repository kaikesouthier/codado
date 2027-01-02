use crate::discovery::{self, CatalogOptions, DiscoveredModel, ReasoningCaps};
use crate::profile::ProviderProfile;
use crate::redact::{credentials_in, is_credential_header, redact_url};
use crate::request::{self, ModelHints};
use crate::retry::{self, Backoff, MAX_RETRY_AFTER};
use crate::sse::SseParser;
use crate::translate::{ApiError, StreamTranslator, TranslateOptions, snippet};
use crate::{EventStream, Provider, ProviderError, catalog};
use async_trait::async_trait;
use bytes::Bytes;
use codado_core::ModelInfo;
use codado_core::chat::{ChatRequest, StreamEvent};
use codado_core::config::{ProfileKind, ProviderConfig};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, LOCATION};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// After a finish reason arrived, wait at most this long for the trailing usage chunk / `[DONE]`.
const POST_FINISH_GRACE: Duration = Duration::from_secs(10);
/// Upper bound for one SSE event (or a non-streaming JSON body).
const MAX_EVENT_BYTES: usize = 64 * 1024 * 1024;
/// Upper bound for an error body we read for its message.
const MAX_ERROR_BODY: usize = 64 * 1024;
/// Upper bound for a `GET /models` body (OpenRouter's full list is about 1 MB). A misbehaving or
/// hostile endpoint must not make the daemon buffer an endless body.
const MAX_MODELS_BODY: usize = 8 * 1024 * 1024;
const MODELS_TIMEOUT: Duration = Duration::from_secs(20);

pub struct OpenAiCompatProvider {
    id: String,
    config: ProviderConfig,
    profile: ProviderProfile,
    client: reqwest::Client,
    base_url: String,
    /// Profile defaults + config headers (no auth).
    headers: HeaderMap,
    backoff: Backoff,
    state: RwLock<ModelState>,
}

struct ModelState {
    /// The displayed list (filtered, curated, config overrides applied).
    models: Arc<Vec<ModelInfo>>,
    /// Raw reasoning capabilities of every model the provider described, by id.
    caps: Arc<HashMap<String, ReasoningCaps>>,
    /// Every model of the last live `GET /models`, before `model_filter` and curation, gaps
    /// filled from the built-in catalog. Ids the list hides (a model typed by hand, a pinned
    /// older version) still get their real metadata and reasoning support from it.
    discovered: Arc<HashMap<String, ModelInfo>>,
    /// A live `GET /models` succeeded; cached seeds no longer apply.
    live: bool,
}

impl OpenAiCompatProvider {
    /// `id` is the registry key ("deepseek", "glm", ...). Fails only on invalid config.
    /// A missing API key is NOT an error here; `stream` returns `ProviderError::Config`.
    pub fn new(id: impl Into<String>, config: &ProviderConfig) -> Result<Self, ProviderError> {
        let id = id.into();
        if id.trim().is_empty() || id.contains('/') {
            return Err(ProviderError::Config(format!("invalid provider id {id:?}: must be non-empty without '/'")));
        }
        let profile = ProviderProfile::for_config(config);
        let base = match config.base_url.trim() {
            "" => profile.default_base_url,
            b => b,
        };
        if base.is_empty() {
            return Err(ProviderError::Config(format!("provider {id}: base_url is required for this profile")));
        }
        let base_url = base.trim_end_matches('/').to_owned();
        // Errors name the URL only in redacted form: a base_url that fails validation may well be
        // the one that carries a credential, and the message ends up in notices and logs.
        let parsed = reqwest::Url::parse(&base_url).map_err(|e| {
            ProviderError::Config(format!("provider {id}: invalid base_url {}: {e}", redact_url(&base_url)))
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(ProviderError::Config(format!(
                "provider {id}: base_url must be http(s), got scheme {:?}",
                parsed.scheme()
            )));
        }
        // A credential in the URL would be sent with every request, copied into the daemon's
        // logs and errors, and shown in settings. Keys belong in api_key, api_key_env or headers.
        if parsed.authority().contains('@') || parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(ProviderError::Config(format!(
                "provider {id}: base_url must not contain a user name or password, a query string or a fragment; \
                 set api_key, api_key_env or headers instead"
            )));
        }
        if parsed.scheme() == "http" && !is_loopback_host(&parsed) {
            tracing::warn!(
                provider = %id,
                base_url = %redact_url(&base_url),
                "base_url uses plain http to a non-loopback host: the API key and the conversation travel unencrypted"
            );
        }

        let mut headers = HeaderMap::new();
        let pairs = profile
            .default_headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .chain(config.headers.iter().map(|(k, v)| (k.clone(), v.clone())));
        for (k, v) in pairs {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|_| ProviderError::Config(format!("provider {id}: invalid header name {k:?}")))?;
            let mut value = HeaderValue::from_str(&v)
                .map_err(|_| ProviderError::Config(format!("provider {id}: invalid value for header {k:?}")))?;
            // Credential-like headers stay out of `Debug` output and HTTP/2 header compression
            // tables, and their values are masked in error text echoed by a server.
            value.set_sensitive(is_credential_header(&k));
            headers.insert(name, value);
        }

        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(config.connect_timeout_secs.max(1)))
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .user_agent(concat!("codado/", env!("CARGO_PKG_VERSION")))
            // A provider endpoint has no reason to redirect, and following a redirect would
            // re-send the conversation (a 307/308 repeats the body) to a host the server picks.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ProviderError::Config(format!("provider {id}: cannot build HTTP client: {e}")))?;

        let (models, caps) = discovery::initial_catalog(&id, config);
        Ok(Self {
            id,
            config: config.clone(),
            profile,
            client,
            base_url,
            headers,
            backoff: Backoff::default(),
            state: RwLock::new(ModelState {
                models: Arc::new(models),
                caps: Arc::new(caps),
                discovered: Arc::new(HashMap::new()),
                live: false,
            }),
        })
    }

    /// Overrides the retry backoff (base 500 ms, cap 30 s by default).
    pub fn with_backoff(mut self, backoff: Backoff) -> Self {
        self.backoff = backoff;
        self
    }

    pub fn profile(&self) -> &ProviderProfile {
        &self.profile
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Builds the JSON body for a request (exposed for tests and debugging).
    pub fn build_body(&self, req: &ChatRequest) -> serde_json::Value {
        let (info, caps) = self.lookup(&req.model);
        request::build_body(&self.profile, ModelHints { info: info.as_ref(), caps: caps.as_ref() }, req)
    }

    /// Model metadata used for request building: the current list, then everything the last
    /// live discovery reported (including ids `model_filter`/curation hide), then the built-in
    /// catalog. Routing suffixes (`model:nitro`) resolve to the base model.
    fn lookup(&self, model: &str) -> (Option<ModelInfo>, Option<ReasoningCaps>) {
        let (models, caps, discovered) = {
            let st = self.state.read().unwrap_or_else(|e| e.into_inner());
            (Arc::clone(&st.models), Arc::clone(&st.caps), Arc::clone(&st.discovered))
        };
        let find = |id: &str| {
            models
                .iter()
                .find(|m| m.id == id)
                .cloned()
                .or_else(|| discovered.get(id).cloned())
                .or_else(|| catalog::builtin_model(&self.id, self.profile.kind, id))
                .map(|m| (m, caps.get(id).cloned()))
        };
        let found = find(model).or_else(|| model.split_once(':').and_then(|(base, _)| find(base)));
        match found {
            Some((m, c)) => (Some(m), c),
            None => (None, caps.get(model).cloned()),
        }
    }

    fn api_key(&self) -> Option<String> {
        self.config.resolve_api_key().or_else(|| {
            if self.config.api_key_env.is_some() {
                return None;
            }
            let env = self.profile.default_api_key_env?;
            std::env::var(env).ok().filter(|k| !k.trim().is_empty())
        })
    }

    fn missing_key_error(&self) -> ProviderError {
        let env = self.config.api_key_env.as_deref().or(self.profile.default_api_key_env);
        ProviderError::Config(match env {
            Some(env) => format!("provider {}: no API key (set {env} or api_key in the config)", self.id),
            None => format!("provider {}: no API key (set api_key or api_key_env in the config)", self.id),
        })
    }

    fn auth_headers(&self, key: Option<&str>) -> Result<HeaderMap, ProviderError> {
        let mut h = self.headers.clone();
        if let Some(key) = key {
            let mut v = HeaderValue::from_str(&format!("Bearer {}", key.trim())).map_err(|_| {
                ProviderError::Config(format!("provider {}: API key contains invalid characters", self.id))
            })?;
            v.set_sensitive(true);
            h.insert(AUTHORIZATION, v);
        }
        Ok(h)
    }

    /// `GET <url>` with a bounded body: at most `MAX_MODELS_BODY` for a model list (the
    /// request's 20 s timeout covers reading it), at most `MAX_ERROR_BODY` for an error.
    async fn get_models_body(&self, url: &str, key: Option<&str>) -> Result<String, ProviderError> {
        let mut headers = self.auth_headers(key)?;
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let secrets = credentials_in(&headers);
        let mut resp = self
            .client
            .get(url)
            .headers(headers)
            .timeout(MODELS_TIMEOUT)
            .send()
            .await
            .map_err(|e| ProviderError::Network(describe_reqwest(&self.id, e)))?;
        let status = resp.status();
        if status.is_redirection() {
            return Err(redirect_error(status, resp.headers().get(LOCATION)));
        }
        if !status.is_success() {
            let retry_after = retry::parse_retry_after(resp.headers());
            // A broken error body still leaves the status to report.
            let body = read_capped(&mut resp, MAX_ERROR_BODY).await.map(|(b, _)| b).unwrap_or_default();
            return Err(http_error(status.as_u16(), &String::from_utf8_lossy(&body), retry_after).scrubbed(&secrets));
        }
        let too_big = || ProviderError::Decode(format!("the model list exceeds {} MiB", MAX_MODELS_BODY >> 20));
        if resp.content_length().is_some_and(|n| n > MAX_MODELS_BODY as u64) {
            return Err(too_big());
        }
        let (body, truncated) = read_capped(&mut resp, MAX_MODELS_BODY)
            .await
            .map_err(|e| ProviderError::Network(describe_reqwest(&self.id, e)))?;
        if truncated {
            return Err(too_big());
        }
        Ok(String::from_utf8(body).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }

    /// Replaces the displayed list, merges reasoning capabilities, and (after a live refresh)
    /// replaces the full discovery index.
    fn store_catalog(
        &self,
        models: Vec<ModelInfo>,
        caps: HashMap<String, ReasoningCaps>,
        discovered: Option<HashMap<String, ModelInfo>>,
        live: bool,
    ) {
        let mut st = self.state.write().unwrap_or_else(|e| e.into_inner());
        let mut merged = (*st.caps).clone();
        merged.extend(caps);
        st.models = Arc::new(models);
        st.caps = Arc::new(merged);
        if let Some(index) = discovered {
            st.discovered = Arc::new(index);
        }
        st.live |= live;
    }
}

#[async_trait]
impl Provider for OpenAiCompatProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn reasoning_roundtrip(&self) -> crate::profile::ReasoningRoundtrip {
        self.profile.reasoning_roundtrip
    }

    fn accepts_tool_choice_none(&self) -> bool {
        self.profile.tool_choice_none
    }

    fn models(&self) -> Vec<ModelInfo> {
        let st = self.state.read().unwrap_or_else(|e| e.into_inner());
        st.models.as_ref().clone()
    }

    async fn refresh_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let key = self.api_key();
        let openrouter = self.profile.kind == ProfileKind::Openrouter;
        if key.is_none() && self.profile.requires_api_key && !openrouter {
            // Nothing to discover without credentials; streaming reports the missing key.
            tracing::debug!(provider = %self.id, "skipping model discovery: no API key");
            return Ok(self.models());
        }
        let mut urls = Vec::with_capacity(2);
        if openrouter && key.is_some() {
            // Account-filtered list with prices recomputed over the endpoints this key may use.
            urls.push(format!("{}/models/user", self.base_url));
        }
        urls.push(format!("{}/models", self.base_url));
        let mut last_err = None;
        let mut body = None;
        for url in &urls {
            match self.get_models_body(url, key.as_deref()).await {
                Ok(b) => {
                    body = Some(b);
                    break;
                }
                Err(e) => {
                    tracing::debug!(provider = %self.id, url = %redact_url(url), error = %e, "model list request failed");
                    last_err = Some(e);
                }
            }
        }
        let Some(body) = body else {
            return Err(last_err.unwrap_or_else(|| ProviderError::Network("no model list URL".into())));
        };
        let mut discovered = discovery::parse_models_response(self.profile.kind, &body)?;
        if discovered.is_empty() {
            return Err(ProviderError::Decode("the provider returned an empty model list".into()));
        }
        let listed = discovered.len();
        // A new-api gateway lists no prices; its pricing page has them. Without prices nothing
        // of what its models cost is counted.
        if self.profile.kind == ProfileKind::OpenaiCompat
            && discovered.iter().any(|d| d.pricing.is_none())
            && discovery::looks_like_new_api(&body)
            && let Some(url) = discovery::new_api_pricing_url(&self.base_url)
        {
            match self.get_models_body(&url, key.as_deref()).await {
                Ok(b) => {
                    let listed = discovery::new_api_models(&b);
                    for d in discovered.iter_mut() {
                        let Some(m) = listed.get(&d.id) else { continue };
                        d.pricing = d.pricing.or(m.pricing);
                        d.context_window = d.context_window.or(m.context_length);
                    }
                }
                Err(e) => tracing::debug!(provider = %self.id, url = %redact_url(&url), error = %e, "pricing request failed"),
            }
        }
        // Everything the provider described, before filtering: request building and
        // `discovered_model` need the real data of ids the displayed list hides.
        let (index, caps) = discovery::index_models(&self.id, self.profile.kind, &discovered);
        let today = retry::today_utc();
        let options = CatalogOptions::from_config(&self.id, &self.config, &today);
        let (mut models, _) = discovery::build_catalog(discovered.clone(), &options);
        // Curation is a convenience: when it is what left nothing (ids of a kind it does not
        // expect, a local server's), the uncurated list is better than no models. The user's own
        // `model_filter` still applies.
        if options.curate && !models.iter().any(|m| m.source == "discovered") {
            models = discovery::build_catalog(discovered, &CatalogOptions { curate: false, ..options }).0;
        }
        if !models.iter().any(|m| m.source == "discovered") {
            let filter = &self.config.model_filter;
            return Err(ProviderError::Decode(if filter.is_empty() {
                format!("none of the {listed} models it lists looks like a chat model (text in, text out)")
            } else {
                format!("none of the {listed} models it lists matches model_filter {filter:?}")
            }));
        }
        self.store_catalog(models.clone(), caps, Some(index), true);
        Ok(models)
    }

    async fn verify_key(&self) -> Result<(), ProviderError> {
        // OpenRouter answers its model lists without checking the key; `GET /key` (the key's own
        // limits and usage) is the endpoint that refuses a wrong one (401). Same base URL, same
        // headers, same bounded body and redacted errors as a model list request.
        if self.profile.kind != ProfileKind::Openrouter {
            return Ok(());
        }
        let Some(key) = self.api_key() else {
            return Ok(());
        };
        self.get_models_body(&format!("{}/key", self.base_url), Some(key.as_str())).await.map(|_| ())
    }

    fn discovered_model(&self, id: &str) -> Option<ModelInfo> {
        let st = self.state.read().unwrap_or_else(|e| e.into_inner());
        st.discovered.get(id).cloned()
    }

    fn seed_models(&self, models: Vec<ModelInfo>) {
        {
            let st = self.state.read().unwrap_or_else(|e| e.into_inner());
            if st.live {
                return;
            }
        }
        let discovered: Vec<DiscoveredModel> = models
            .into_iter()
            .filter(|m| m.provider == self.id && m.source == "discovered")
            .map(|m| DiscoveredModel {
                id: m.id,
                name: Some(m.display_name),
                // An assumed size stays one (and a corrected one is put in again).
                context_window: m.context_source.is_none().then_some(m.context_window),
                max_output_tokens: Some(m.max_output_tokens),
                supports_images: Some(m.supports_images),
                supports_reasoning: Some(m.supports_reasoning),
                supports_tools: Some(m.supports_tools),
                effort_levels: Some(m.effort_levels),
                reasoning_caps: None,
                pricing: m.pricing,
                expiration_date: None,
                text_output: true,
                is_router: false,
            })
            .collect();
        if discovered.is_empty() {
            return;
        }
        let today = retry::today_utc();
        let (models, caps) =
            discovery::build_catalog(discovered, &CatalogOptions::from_config(&self.id, &self.config, &today));
        if models.iter().any(|m| m.source == "discovered") {
            self.store_catalog(models, caps, None, false);
        }
    }

    async fn stream(&self, req: ChatRequest, cancel: CancellationToken) -> Result<EventStream, ProviderError> {
        let key = self.api_key();
        if key.is_none() && (self.profile.requires_api_key || self.config.api_key_env.is_some()) {
            return Err(self.missing_key_error());
        }
        let body = self.build_body(&req);
        let thinking_on = body.pointer("/thinking/type").and_then(Value::as_str) == Some("enabled");
        let body =
            serde_json::to_vec(&body).map_err(|e| ProviderError::Decode(format!("cannot serialize request: {e}")))?;
        let mut headers = self.auth_headers(key.as_deref())?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        let opts = TranslateOptions {
            detect_ds_safety: self.profile.detect_ds_safety && thinking_on,
            split_think_tags: self.profile.split_think_tags,
        };
        let task = StreamTask {
            provider: self.id.clone(),
            client: self.client.clone(),
            url: format!("{}/chat/completions", self.base_url),
            headers,
            body: Bytes::from(body),
            profile: self.profile.clone(),
            cancel,
            idle: Duration::from_secs(self.config.idle_timeout_secs.max(1)),
            max_retries: self.config.max_retries,
            backoff: self.backoff,
            opts,
            parser: SseParser::new(),
            translator: StreamTranslator::new(opts),
            queue: VecDeque::new(),
            phase: Phase::Connect,
            retries: 0,
            pending_err: None,
            json_body: false,
            json_buf: Vec::new(),
        };
        Ok(Box::pin(futures::stream::unfold(task, |mut task| async move {
            let item = task.next_item().await?;
            Some((item, task))
        })))
    }
}

enum Phase {
    Connect,
    /// Asks again then, whenever this is polled: who reads the stream may take longer to come back
    /// (the daemon's request gate).
    Backoff(tokio::time::Instant),
    Streaming(reqwest::Response),
    Done,
}

enum Pump {
    Continue,
    Finished,
    Failed(ProviderError),
}

/// The per-request state machine behind the returned stream. It runs inside the consumer's task
/// (no spawn, no channel hop); dropping the stream drops the connection.
struct StreamTask {
    /// Registry key of the provider, named in network errors in place of the URL.
    provider: String,
    client: reqwest::Client,
    url: String,
    headers: HeaderMap,
    body: Bytes,
    profile: ProviderProfile,
    cancel: CancellationToken,
    idle: Duration,
    max_retries: u32,
    backoff: Backoff,
    opts: TranslateOptions,
    parser: SseParser,
    translator: StreamTranslator,
    queue: VecDeque<StreamEvent>,
    phase: Phase,
    retries: u32,
    /// The terminal error, delivered after the events queued before it.
    pending_err: Option<ProviderError>,
    /// The server answered with a JSON document instead of an event stream.
    json_body: bool,
    json_buf: Vec<u8>,
}

impl StreamTask {
    async fn next_item(&mut self) -> Option<Result<StreamEvent, ProviderError>> {
        loop {
            let active = !matches!(self.phase, Phase::Done) || !self.queue.is_empty() || self.pending_err.is_some();
            if active && self.cancel.is_cancelled() {
                self.phase = Phase::Done;
                self.queue.clear();
                self.pending_err = None;
                return Some(Err(ProviderError::Cancelled));
            }
            if let Some(ev) = self.queue.pop_front() {
                return Some(Ok(ev));
            }
            if let Some(err) = self.pending_err.take() {
                return Some(Err(err));
            }
            match std::mem::replace(&mut self.phase, Phase::Done) {
                Phase::Done => return None,
                Phase::Backoff(until) => {
                    tokio::select! {
                        biased;
                        _ = self.cancel.cancelled() => return Some(Err(ProviderError::Cancelled)),
                        _ = tokio::time::sleep_until(until) => self.phase = Phase::Connect,
                    }
                }
                Phase::Connect => match self.connect().await {
                    Ok(resp) => self.phase = Phase::Streaming(resp),
                    Err(e) => self.fail(e),
                },
                Phase::Streaming(mut resp) => match self.pump(&mut resp).await {
                    Pump::Continue => self.phase = Phase::Streaming(resp),
                    Pump::Finished => drain_in_background(resp),
                    Pump::Failed(e) => {
                        drop(resp);
                        self.fail(e);
                    }
                },
            }
        }
    }

    /// Schedules a retry, or ends the stream: events already parsed are delivered first, then
    /// the error.
    fn fail(&mut self, err: ProviderError) {
        if matches!(err, ProviderError::Cancelled) {
            self.phase = Phase::Done;
            self.queue.clear();
            self.pending_err = Some(err);
            return;
        }
        // Text the server sent is made safe before anything reads, stores or logs it.
        let err = err.scrubbed(&credentials_in(&self.headers));
        if let Some(delay) = self.retry_delay(&err) {
            self.retries += 1;
            self.parser = SseParser::new();
            self.translator = StreamTranslator::new(self.opts);
            self.json_body = false;
            self.json_buf.clear();
            self.queue.push_back(StreamEvent::Retrying {
                attempt: self.retries,
                max_attempts: self.max_retries,
                delay_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                reason: err.to_string(),
            });
            tracing::warn!(url = %redact_url(&self.url), attempt = self.retries, delay_ms = delay.as_millis() as u64, error = %err, "retrying provider request");
            self.phase = Phase::Backoff(tokio::time::Instant::now() + delay);
            return;
        }
        self.phase = Phase::Done;
        self.pending_err = Some(err);
    }

    fn retry_delay(&self, err: &ProviderError) -> Option<Duration> {
        if self.retries >= self.max_retries || self.translator.produced_output() {
            return None;
        }
        let class = match err {
            ProviderError::Cancelled => return None,
            ProviderError::Stream(_) => match self.translator.interrupted_reason() {
                // The provider gave up on the generation (error-class finish reason) before
                // producing anything: as safe to repeat as a connection drop.
                Some(reason) => self.profile.retry_class_for_finish(reason)?,
                // A mid-stream error payload before any output: classify it like the HTTP error
                // it stands for (OpenRouter sends the would-be status, GLM a business code).
                None => {
                    let status = self.translator.last_error_status();
                    let code = self.translator.last_error_code();
                    if status.is_none() && code.is_none() {
                        return None;
                    }
                    let probe = ProviderError::Http {
                        status: status.unwrap_or(0),
                        code: code.map(str::to_owned),
                        message: String::new(),
                        retry_after: None,
                    };
                    self.profile.retry_class(&probe)?
                }
            },
            other => self.profile.retry_class(other)?,
        };
        match err {
            ProviderError::Http { retry_after: Some(after), .. } => (*after <= MAX_RETRY_AFTER).then(|| retry::spread(*after)),
            _ => Some(self.backoff.delay(self.retries + 1, class)),
        }
    }

    async fn connect(&mut self) -> Result<reqwest::Response, ProviderError> {
        let request = self.client.post(&self.url).headers(self.headers.clone()).body(self.body.clone());
        let resp = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Err(ProviderError::Cancelled),
            r = tokio::time::timeout(self.idle, request.send()) => match r {
                Err(_) => return Err(ProviderError::IdleTimeout),
                Ok(Err(e)) => return Err(ProviderError::Network(describe_reqwest(&self.provider, e))),
                Ok(Ok(resp)) => resp,
            },
        };
        let status = resp.status();
        if status.is_redirection() {
            return Err(redirect_error(status, resp.headers().get(LOCATION)));
        }
        if status.is_success() {
            let content_type = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
            self.json_body = content_type.contains("json") && !content_type.contains("event-stream");
            return Ok(resp);
        }
        let retry_after = retry::parse_retry_after(resp.headers());
        let text = self.read_error_body(resp).await?;
        Err(http_error(status.as_u16(), &text, retry_after))
    }

    async fn read_error_body(&self, mut resp: reqwest::Response) -> Result<String, ProviderError> {
        let mut buf = Vec::new();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return Err(ProviderError::Cancelled),
                r = tokio::time::timeout(self.idle, resp.chunk()) => r,
            };
            match chunk {
                Ok(Ok(Some(b))) => {
                    buf.extend_from_slice(&b);
                    if buf.len() >= MAX_ERROR_BODY {
                        buf.truncate(MAX_ERROR_BODY);
                        break;
                    }
                }
                // A broken error body still leaves the status to report.
                Ok(Ok(None)) | Ok(Err(_)) | Err(_) => break,
            }
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    async fn pump(&mut self, resp: &mut reqwest::Response) -> Pump {
        let wait = if self.translator.saw_finish_reason() { self.idle.min(POST_FINISH_GRACE) } else { self.idle };
        let chunk = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Pump::Failed(ProviderError::Cancelled),
            r = tokio::time::timeout(wait, resp.chunk()) => r,
        };
        match chunk {
            Err(_) if self.translator.saw_finish_reason() => self.end_of_body(false),
            Err(_) => Pump::Failed(ProviderError::IdleTimeout),
            // The answer is complete once its finish reason arrived: a connection reset before
            // `[DONE]` (or before the trailing usage chunk) must not throw it away.
            Ok(Err(e)) if self.translator.saw_finish_reason() => {
                let error = describe_reqwest(&self.provider, e);
                tracing::debug!(url = %redact_url(&self.url), %error, "transport error after the finish reason; response kept");
                self.end_of_body(false)
            }
            Ok(Err(e)) => Pump::Failed(ProviderError::Network(describe_reqwest(&self.provider, e))),
            Ok(Ok(None)) => self.end_of_body(false),
            Ok(Ok(Some(bytes))) => self.on_bytes(&bytes),
        }
    }

    fn on_bytes(&mut self, bytes: &[u8]) -> Pump {
        if self.json_body {
            self.json_buf.extend_from_slice(bytes);
            if self.json_buf.len() > MAX_EVENT_BYTES {
                return Pump::Failed(ProviderError::Decode("response body exceeds 64 MiB".into()));
            }
            return Pump::Continue;
        }
        let mut err = None;
        let (translator, queue) = (&mut self.translator, &mut self.queue);
        self.parser.feed(bytes, |ev| {
            if err.is_none()
                && let Err(e) = feed_event(translator, ev.data, queue)
            {
                err = Some(e);
            }
        });
        if let Some(e) = err {
            return Pump::Failed(e);
        }
        if self.parser.buffered_bytes() > MAX_EVENT_BYTES {
            return Pump::Failed(ProviderError::Decode("SSE event exceeds 64 MiB".into()));
        }
        if self.translator.is_done() {
            return self.end_of_body(true);
        }
        Pump::Continue
    }

    fn end_of_body(&mut self, saw_done: bool) -> Pump {
        if self.json_body {
            let text = String::from_utf8_lossy(&std::mem::take(&mut self.json_buf)).into_owned();
            if let Err(e) = self.translator.push_data(&text, &mut self.queue) {
                return Pump::Failed(e);
            }
            return match self.translator.finish(true, &mut self.queue) {
                Ok(()) => Pump::Finished,
                Err(e) => Pump::Failed(e),
            };
        }
        if !saw_done {
            let mut err = None;
            let (translator, queue) = (&mut self.translator, &mut self.queue);
            // A trailing event without its blank line is dispatched (lenient servers); one cut
            // short after the finish reason is skipped by `feed_event`.
            self.parser.finish_with(|ev| {
                if err.is_none()
                    && let Err(e) = feed_event(translator, ev.data, queue)
                {
                    err = Some(e);
                }
            });
            if let Some(e) = err {
                return Pump::Failed(e);
            }
        }
        let saw_done = saw_done || self.translator.is_done();
        match self.translator.finish(saw_done, &mut self.queue) {
            Ok(()) => Pump::Finished,
            Err(e) => Pump::Failed(e),
        }
    }
}

/// Feeds one SSE payload to the translator. Once the finish reason arrived the answer is
/// complete, so an undecodable trailing event (a usage chunk cut short by a dropped connection,
/// proxy garbage) is logged and skipped instead of discarding the finished response.
fn feed_event(
    translator: &mut StreamTranslator,
    data: &str,
    queue: &mut VecDeque<StreamEvent>,
) -> Result<(), ProviderError> {
    match translator.push_data(data, queue) {
        Err(ProviderError::Decode(msg)) if translator.saw_finish_reason() => {
            tracing::debug!(error = %msg, "ignoring an undecodable event after the finish reason");
            Ok(())
        }
        other => other,
    }
}

/// Reads a response body, keeping at most `cap` bytes. Returns the bytes and whether the body
/// was longer (reading stops there; dropping the response closes the connection).
async fn read_capped(resp: &mut reqwest::Response, cap: usize) -> Result<(Vec<u8>, bool), reqwest::Error> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        let room = cap - buf.len();
        if chunk.len() > room {
            buf.extend_from_slice(&chunk[..room]);
            return Ok((buf, true));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((buf, false))
}

/// Reads the rest of a finished response (normally just the chunked terminator) so the HTTP/1.1
/// connection goes back to the pool instead of being closed.
fn drain_in_background(mut resp: reqwest::Response) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
    handle.spawn(async move {
        let _ =
            tokio::time::timeout(Duration::from_secs(2), async move { while let Ok(Some(_)) = resp.chunk().await {} })
                .await;
    });
}

/// Builds `ProviderError::Http` from a status and an error body that may be JSON, plain text or
/// empty (DeepSeek returns all three).
pub(crate) fn http_error(status: u16, body: &str, retry_after: Option<Duration>) -> ProviderError {
    let trimmed = body.trim();
    let api = serde_json::from_str::<Value>(trimmed).ok().map(|v| ApiError::from_value(&v)).unwrap_or_default();
    let message = if !api.message.is_empty() {
        api.message
    } else if !trimmed.is_empty() {
        snippet(trimmed, 1000)
    } else {
        reqwest::StatusCode::from_u16(status)
            .ok()
            .and_then(|s| s.canonical_reason())
            .unwrap_or("request failed")
            .to_owned()
    };
    ProviderError::Http { status, code: api.code, message, retry_after }
}

/// The error for a 3xx answer. Redirects are not followed (see the client builder), so say where
/// the server wanted to go: the person can then fix `base_url`. The target is shown redacted.
fn redirect_error(status: reqwest::StatusCode, location: Option<&HeaderValue>) -> ProviderError {
    let message = match location.and_then(|v| v.to_str().ok()) {
        Some(to) => format!(
            "the server redirected the request to {}; redirects are not followed, set base_url to that address",
            redact_url(to)
        ),
        None => "the server redirected the request; redirects are not followed, update base_url".to_owned(),
    };
    ProviderError::Http { status: status.as_u16(), code: None, message, retry_after: None }
}

/// `localhost`, `*.localhost` or a loopback address.
fn is_loopback_host(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// reqwest's Display hides the cause ("error sending request"); include the source chain.
///
/// The request URL is dropped from the error first (`without_url`): it is part of reqwest's
/// message, and everything it holds (path, any secret that slipped in) would be copied into
/// notices, the database and logs. The provider id says where the request went instead.
fn describe_reqwest(provider: &str, e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut msg = format!("provider {provider}: {e}");
    let mut source = std::error::Error::source(&e);
    while let Some(s) = source {
        let text = s.to_string();
        if !msg.contains(&text) {
            msg.push_str(": ");
            msg.push_str(&text);
        }
        source = s.source();
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(kind: ProfileKind) -> ProviderConfig {
        ProviderConfig { profile: kind, ..ProviderConfig::default() }
    }

    #[test]
    fn new_validates_config() {
        assert!(OpenAiCompatProvider::new("deepseek", &cfg(ProfileKind::Deepseek)).is_ok());
        let p = OpenAiCompatProvider::new("ds", &cfg(ProfileKind::Deepseek)).unwrap();
        assert_eq!(p.base_url(), "https://api.deepseek.com");
        assert!(matches!(OpenAiCompatProvider::new("", &cfg(ProfileKind::Deepseek)), Err(ProviderError::Config(_))));
        assert!(matches!(OpenAiCompatProvider::new("a/b", &cfg(ProfileKind::Deepseek)), Err(ProviderError::Config(_))));
        assert!(matches!(
            OpenAiCompatProvider::new("local", &cfg(ProfileKind::OpenaiCompat)),
            Err(ProviderError::Config(_))
        ));
        let mut c = cfg(ProfileKind::OpenaiCompat);
        c.base_url = "ftp://x".into();
        assert!(matches!(OpenAiCompatProvider::new("local", &c), Err(ProviderError::Config(_))));
        c.base_url = "http://127.0.0.1:11434/v1/".into();
        let p = OpenAiCompatProvider::new("local", &c).unwrap();
        assert_eq!(p.base_url(), "http://127.0.0.1:11434/v1");
        c.headers.insert("bad header".into(), "x".into());
        assert!(matches!(OpenAiCompatProvider::new("local", &c), Err(ProviderError::Config(_))));
    }

    fn local(base_url: &str) -> ProviderConfig {
        ProviderConfig { base_url: base_url.into(), ..cfg(ProfileKind::OpenaiCompat) }
    }

    fn config_error(c: &ProviderConfig) -> String {
        match OpenAiCompatProvider::new("local", c) {
            Err(ProviderError::Config(m)) => m,
            Err(other) => panic!("unexpected error {other:?}"),
            Ok(_) => panic!("the configuration was accepted: {:?}", c.base_url),
        }
    }

    #[test]
    fn base_url_credentials_query_and_fragment_are_rejected_without_echoing_them() {
        for url in [
            "http://alice:hunter2-secret@127.0.0.1:11434/v1",
            "https://tok-secret@gateway.example/v1",
            "https://:pw-secret@gateway.example/v1",
            "http://127.0.0.1:11434/v1?api-key=query-secret",
            "http://127.0.0.1:11434/v1?",
            "https://gateway.example/v1#frag-secret",
        ] {
            let message = config_error(&local(url));
            assert!(message.contains("must not contain"), "{url}: {message}");
            for secret in ["hunter2-secret", "tok-secret", "pw-secret", "query-secret", "frag-secret"] {
                assert!(!message.contains(secret), "{url}: the rejection echoes {secret}: {message}");
            }
        }
    }

    #[test]
    fn errors_about_an_unusable_base_url_show_it_redacted() {
        // Not a valid URL (bad port) and not http(s): both messages may name the URL, redacted.
        let message = config_error(&local("http://user:pw-secret@host:notaport/v1?key=query-secret"));
        assert!(message.contains("invalid base_url"), "{message}");
        assert!(!message.contains("pw-secret") && !message.contains("query-secret"), "{message}");
        let message = config_error(&local("ftp://user:pw-secret@host/v1"));
        assert!(message.contains("must be http(s)") && !message.contains("pw-secret"), "{message}");
    }

    #[test]
    fn plain_and_credential_free_base_urls_are_accepted() {
        for url in [
            "http://localhost:11434/v1",
            "http://[::1]:8080/v1/",
            "https://gateway.example/api/v1",
            "http://127.0.0.1:1",
        ] {
            assert!(OpenAiCompatProvider::new("local", &local(url)).is_ok(), "{url}");
        }
    }

    #[test]
    fn loopback_hosts_are_told_from_remote_ones() {
        let loopback = |u: &str| is_loopback_host(&reqwest::Url::parse(u).unwrap());
        assert!(
            loopback("http://localhost:1/v1") && loopback("http://LOCALHOST/v1") && loopback("http://api.localhost/v1")
        );
        assert!(loopback("http://127.0.0.1/v1") && loopback("http://127.1.2.3/v1") && loopback("http://[::1]/v1"));
        assert!(
            !loopback("http://192.168.1.10/v1")
                && !loopback("http://example.com/v1")
                && !loopback("http://localhost.example.com/v1")
        );
    }

    #[test]
    fn credential_like_config_headers_are_marked_sensitive() {
        let mut c = local("http://127.0.0.1:1/v1");
        c.headers.insert("X-Api-Key".into(), "key-value-0123456789".into());
        c.headers.insert("X-Title".into(), "codado".into());
        let p = OpenAiCompatProvider::new("local", &c).unwrap();
        assert!(p.headers.get("x-api-key").unwrap().is_sensitive());
        assert!(!p.headers.get("x-title").unwrap().is_sensitive());
        // The sensitive value never shows in the headers' Debug output.
        assert!(!format!("{:?}", p.headers).contains("key-value-0123456789"));
    }

    #[test]
    fn redirects_are_reported_with_a_redacted_target() {
        let to = HeaderValue::from_static("https://u:p-secret@other.example/v1/x?t=q-secret");
        let ProviderError::Http { status, message, .. } =
            redirect_error(reqwest::StatusCode::TEMPORARY_REDIRECT, Some(&to))
        else {
            panic!("expected an HTTP error");
        };
        assert_eq!(status, 307);
        assert!(
            message.contains("other.example/v1/x") && !message.contains("p-secret") && !message.contains("q-secret"),
            "{message}"
        );
        let ProviderError::Http { message, .. } = redirect_error(reqwest::StatusCode::FOUND, None) else { panic!() };
        assert!(message.contains("not followed"), "{message}");
    }

    #[tokio::test]
    async fn missing_key_is_a_config_error() {
        let mut c = cfg(ProfileKind::Deepseek);
        c.api_key_env = Some("CODADO_TEST_SURELY_UNSET_KEY".into());
        let p = OpenAiCompatProvider::new("deepseek", &c).unwrap();
        let req = ChatRequest {
            model: "deepseek-flash".into(),
            system: String::new(),
            messages: vec![codado_core::chat::ChatMessage::user_text("hi")],
            tools: vec![],
            max_tokens: None,
            effort: codado_core::Effort::High,
            temperature: None,
            user_id: None,
            session_key: None,
            extra: Value::Null,
        };
        match p.stream(req, CancellationToken::new()).await {
            Err(ProviderError::Config(m)) => assert!(m.contains("CODADO_TEST_SURELY_UNSET_KEY"), "{m}"),
            Err(other) => panic!("unexpected error {other:?}"),
            Ok(_) => panic!("expected a config error"),
        }
    }

    #[test]
    fn http_error_bodies() {
        let e = http_error(
            400,
            r#"{"error":{"message":"Invalid max_tokens value","type":"invalid_request_error","param":null,"code":"invalid_request_error"}}"#,
            None,
        );
        assert!(
            matches!(&e, ProviderError::Http { status: 400, message, code: Some(c), .. } if message == "Invalid max_tokens value" && c == "invalid_request_error")
        );
        let e = http_error(401, "Authentication Fails (governor)", None);
        assert!(
            matches!(&e, ProviderError::Http { status: 401, message, code: None, .. } if message == "Authentication Fails (governor)")
        );
        let e = http_error(404, "", None);
        assert!(matches!(&e, ProviderError::Http { status: 404, message, .. } if message == "Not Found"));
        let e =
            http_error(429, r#"{"error":{"code":"1302","message":"High concurrency"}}"#, Some(Duration::from_secs(2)));
        assert!(matches!(&e, ProviderError::Http { code: Some(c), retry_after: Some(_), .. } if c == "1302"));
        assert!(e.is_retryable());
    }

    #[test]
    fn lookup_resolves_builtin_and_routing_suffixes() {
        let p = OpenAiCompatProvider::new("openrouter", &cfg(ProfileKind::Openrouter)).unwrap();
        let (info, caps) = p.lookup("z-ai/glm-5.3:nitro");
        assert_eq!(info.unwrap().id, "z-ai/glm-5.3");
        assert!(caps.unwrap().mandatory);
        assert!(p.lookup("unknown/model").0.is_none());
    }

    #[test]
    fn lookup_uses_the_full_discovery_index() {
        let p = OpenAiCompatProvider::new("openrouter", &cfg(ProfileKind::Openrouter)).unwrap();
        let mut hidden = catalog::synthesized_model("openrouter", "openai/gpt-4.1");
        hidden.source = "discovered".into();
        hidden.context_window = 1_047_576;
        hidden.supports_images = true;
        let index = HashMap::from([(hidden.id.clone(), hidden.clone())]);
        p.store_catalog(p.models(), HashMap::new(), Some(index), true);
        let (info, caps) = p.lookup("openai/gpt-4.1");
        assert_eq!(info.as_ref(), Some(&hidden));
        assert!(caps.is_none());
        assert_eq!(p.discovered_model("openai/gpt-4.1"), Some(hidden));
        assert!(p.models().iter().all(|m| m.id != "openai/gpt-4.1"), "the displayed list is unchanged");
        // A cached seed never replaces the index of a live discovery.
        p.store_catalog(p.models(), HashMap::new(), None, false);
        assert!(p.discovered_model("openai/gpt-4.1").is_some());
        assert!(p.discovered_model("unknown/model").is_none());
    }

    #[test]
    fn seeding_applies_until_live_discovery() {
        let p = OpenAiCompatProvider::new("deepseek", &cfg(ProfileKind::Deepseek)).unwrap();
        let mut cached = catalog::builtin_model("deepseek", ProfileKind::Deepseek, "deepseek-flash").unwrap();
        cached.source = "discovered".into();
        cached.context_window = 999_999;
        let mut foreign = cached.clone();
        foreign.provider = "other".into();
        p.seed_models(vec![cached, foreign]);
        let models = p.models();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].context_window, 999_999);
        p.state.write().unwrap().live = true;
        p.seed_models(vec![]);
        assert_eq!(p.models()[0].context_window, 999_999);
    }
}
