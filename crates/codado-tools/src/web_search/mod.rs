//! `web_search` tool: search the public web and return titles, URLs and snippets.
//!
//! By default every engine the user set up is asked at the same moment and the answers are merged
//! ([`SearchMode::All`]); the model can name one engine instead, and Settings can ask for one at a
//! time with fallback ([`SearchMode::First`]). The engines that use an API come first. Codado's own
//! server, which needs no key, is asked when they gave nothing useful (or none is set up). Bing's and
//! DuckDuckGo's pages are a last resort, used only when everything else failed, because Bing often answers scripts with unrelated pages and DuckDuckGo with a bot check.
//!
//! Codado does not try to get past a bot check. A refusal rests that engine for a while (see
//! [`runtime`]), and the search goes on with the others.
//!
//! The permission layer asks once for all the hosts a call may contact (see
//! [`crate::NetworkTarget`]), so a query never reaches a host the user was not told about. Requests
//! go through the `webfetch` client: the same destination checks ([`crate::netguard`]), no system
//! proxy unless configured, and `[webfetch] enabled = false` turns this tool off too.
//!
//! See `docs/SEARCH_PLAN.md` for the measurements behind these choices.

mod engines;
mod merge;
mod query;
mod runtime;

pub use engines::{Engine, SearchEndpoints};
pub use runtime::{SearchKey, SearchRuntime};

use crate::args::{normalize_args, parse_args};
use crate::netguard::{HostAllow, validate_url};
use crate::text::{cut_line, truncate_middle};
use crate::webfetch::client_for;
use crate::{NetworkTarget, PermissionInfo, Tool, ToolCtx, ToolKind, ToolPolicy};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use codado_core::config::{SearchMode, WebfetchConfig, strip_url_credentials};
use codado_core::protocol::TestSearchEngineResult;
use engines::{Ask, Failure, Hit, Tier};
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use merge::{Merged, Source};
use query::{FOCUSED, fit, reduce};
use runtime::Rest;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use url::Url;

pub struct WebSearchTool {
    endpoints: SearchEndpoints,
}

impl WebSearchTool {
    pub fn new() -> Self {
        Self { endpoints: SearchEndpoints::default() }
    }

    pub fn with_endpoints(endpoints: SearchEndpoints) -> Self {
        Self { endpoints }
    }
}

impl Default for WebSearchTool {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    max_results: Option<i64>,
    #[serde(default)]
    engine: Option<String>,
}

const ALIASES: &[(&str, &str)] = &[
    ("q", "query"),
    ("search_query", "query"),
    ("keywords", "query"),
    ("term", "query"),
    ("limit", "max_results"),
    ("count", "max_results"),
    ("provider", "engine"),
    ("backend", "engine"),
];

const MAX_RESULTS: usize = 30;
/// A pasted error may be long; each engine gets the part that fits it (see [`query`]).
const MAX_QUERY_CHARS: usize = 1000;
/// After the first useful answer, how long the slower engines still get.
const GRACE: Duration = Duration::from_secs(4);
/// How long a search of several engines takes at most, whatever they do.
const ALL_ENGINES_LIMIT: Duration = Duration::from_secs(12);
/// The pause before a second try at a request that failed in passing.
const RETRY_PAUSE: Duration = Duration::from_millis(300);
const SETTINGS_HINT: &str = "the user can add or fix keys in Settings → Web search";
/// What a key test searches for: something every engine has plenty of.
const TEST_QUERY: &str = "rust programming language";

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_QUERY_CHARS,
                "description": "Distinctive keywords, or exact error text in double quotes. site:, \"phrase\" and -word work. A long query is shortened for each engine."
            },
            "max_results": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_RESULTS,
                "description": "Number of results to return (default 8, maximum 30)"
            },
            "engine": {
                "type": "string",
                "enum": ["auto", "all", "serper", "deepseek", "brave", "tavily", "exa", "langsearch", "searxng", "github", "codado", "bing", "duckduckgo"],
                "description": "Leave out to use what the user set up (usually every engine at once, merged). Name one only for a reason: serper is Google (official docs), deepseek does well on long questions and error text, github searches GitHub issues and pull requests."
            }
        },
        "required": ["query"],
        "additionalProperties": false
    })
}

/// What the `engine` argument asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    /// What Settings say.
    Auto,
    /// Every engine at once, whatever Settings say.
    All,
    Named(Engine),
}

fn choose_engine(raw: Option<&str>) -> Result<Choice, String> {
    match raw.map(|e| e.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "auto" | "default") => Ok(Choice::Auto),
        Some("all" | "every" | "everything") => Ok(Choice::All),
        Some(other) => Engine::from_id(other).map(Choice::Named).ok_or_else(|| {
            let names: Vec<&str> = Engine::ALL.iter().map(|e| e.id()).collect();
            format!("Error: unknown search engine `{other}`; use auto, all, {}.", names.join(", "))
        }),
    }
}

/// The query as sent: control characters become spaces, characters with no visible form go (they
/// could carry data past a prompt that shows nothing of them, see [`query::is_hidden`]), whitespace
/// collapses. What the prompt shows is what the engines get. `Err` when nothing is left or it is too
/// long to be a search.
fn clean_query(raw: &str) -> Result<String, String> {
    let query: String = raw.chars().filter(|c| !query::is_hidden(*c)).map(|c| if c.is_control() { ' ' } else { c }).collect();
    let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
    if query.is_empty() {
        return Err("Error: `query` must not be empty.".to_owned());
    }
    let n = query.chars().count();
    if n > MAX_QUERY_CHARS {
        return Err(format!("Error: the query is {n} characters long; keep it under {MAX_QUERY_CHARS} (search for key terms, not whole texts)."));
    }
    Ok(query)
}

/// One engine a call may contact.
struct Target {
    engine: Engine,
    base: Url,
    host: String,
    key: Option<String>,
}

/// An engine whose address is refused. An address from a hand-edited config.toml may hold a password,
/// so only what is safe to show is kept.
struct Refused {
    shown: String,
    host: String,
    why: String,
}

/// What a call will do. Built from one reading of the arguments and the settings, for the prompt and
/// for the run alike.
struct Plan {
    query: String,
    max_results: usize,
    named: Option<Engine>,
    mode: SearchMode,
    /// Engines that use an API, by priority.
    front: Vec<Target>,
    /// Used when nothing in `front` was useful: codado's own server.
    backup: Vec<Target>,
    /// Used only when everything above failed.
    last_resort: Vec<Target>,
    /// Engines that will not be contacted because of their address.
    refused: Vec<Refused>,
    cache_minutes: u32,
    webfetch: WebfetchConfig,
}

impl Plan {
    fn targets(&self) -> impl Iterator<Item = &Target> {
        self.front.iter().chain(&self.backup).chain(&self.last_resort)
    }

    /// Results to ask an engine for: its share of the list, and a full page at least, since the
    /// filters thin it out.
    fn want(&self) -> usize {
        let share = if self.mode == SearchMode::All { self.front.len().max(1) } else { 1 };
        self.max_results.div_ceil(share).max(10)
    }

    /// The hosts a call may contact, one word each: what the prompt approves.
    fn hosts(&self) -> String {
        let mut hosts: Vec<&str> = Vec::new();
        for t in self.targets() {
            if !hosts.contains(&t.host.as_str()) {
                hosts.push(&t.host);
            }
        }
        hosts.join(" ")
    }
}

/// `host`, or `host:port` for a non-default port: what "allow always" remembers.
fn host_key(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// Why the destination policy refuses the request, if it does.
fn refusal(url: &Url, policy: &WebfetchConfig) -> Option<String> {
    if !policy.enabled {
        return Some("web access is turned off in the configuration ([webfetch] enabled = false).".to_owned());
    }
    validate_url(url, &HostAllow::from_config(&policy.allow_private_hosts)).err().map(|e| e.trim_start_matches("Error: ").to_owned())
}

/// The destination policy for a search: the user's own SearXNG server may sit on their own network.
/// Its host is added only when the policy would refuse it (`localhost`, a private address). A public
/// name stays under the public-only rule, so a change in its DNS cannot turn it into a local address.
/// Link-local and metadata addresses stay refused for any host.
fn search_policy(policy: &ToolPolicy, searxng_url: &str) -> WebfetchConfig {
    let mut webfetch = policy.webfetch.clone();
    if let Ok(url) = Url::parse(searxng_url.trim())
        && refusal(&url, &webfetch).is_some()
        && let Some(host) = url.host_str()
    {
        webfetch.allow_private_hosts.push(host.to_owned());
    }
    webfetch
}

fn plan(args: &SearchArgs, endpoints: &SearchEndpoints, policy: &ToolPolicy) -> Result<Plan, String> {
    let query = clean_query(&args.query)?;
    let runtime = &policy.search;
    let settings = runtime.settings();
    let default_results = (settings.max_results as usize).clamp(1, MAX_RESULTS);
    let max_results = args.max_results.map_or(default_results, |n| (n.max(1) as usize).min(MAX_RESULTS));
    let choice = choose_engine(args.engine.as_deref())?;
    let engines: Vec<Engine> = match choice {
        Choice::Named(e) => {
            if SearchRuntime::is_disabled(e, &settings) {
                return Err(format!("Error: the {} engine is turned off in Settings → Web search. Search without naming an engine.", e.id()));
            }
            if !runtime.has_requirements(e, &settings) {
                let needs = match e.key_var() {
                    Some(var) => format!("an API key ({var})"),
                    None => "a server address".to_owned(),
                };
                return Err(format!("Error: the {} engine needs {needs}; {SETTINGS_HINT}. Search without naming an engine.", e.id()));
            }
            vec![e]
        }
        Choice::Auto | Choice::All => runtime
            .ordered(&settings)
            .into_iter()
            .filter(|e| e.tier() != Tier::NamedOnly && !SearchRuntime::is_disabled(*e, &settings) && runtime.has_requirements(*e, &settings))
            .collect(),
    };
    if engines.is_empty() {
        return Err(format!("Error: no search engine is available: every engine is off or missing its key; {SETTINGS_HINT}."));
    }
    let webfetch = search_policy(policy, &settings.searxng_url);
    let (mut front, mut backup, mut last_resort, mut refused) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for engine in engines {
        let Some(raw) = endpoints.base(engine, &settings.searxng_url) else { continue };
        // A bad address, which only a hand-edited config.toml can hold, stops that engine, not the search.
        let Ok(base) = Url::parse(raw) else {
            let why = "it is not a URL; fix it in Settings → Web search.".to_owned();
            refused.push(Refused { shown: format!("the {} address", engine.label()), host: engine.id().to_owned(), why });
            continue;
        };
        let why = if base.query().is_some() || base.fragment().is_some() {
            Some("a server address holds no query string or fragment; fix it in Settings → Web search.".to_owned())
        } else {
            refusal(&base, &webfetch)
        };
        if let Some(why) = why {
            refused.push(Refused { shown: strip_url_credentials(base.as_str()), host: host_key(&base).unwrap_or_else(|| engine.id().to_owned()), why });
            continue;
        }
        let Some(host) = host_key(&base) else { continue };
        let target = Target { engine, base, host, key: runtime.key(engine) };
        // A named engine is the whole plan, whatever kind it is.
        match engine.tier() {
            _ if matches!(choice, Choice::Named(_)) => front.push(target),
            Tier::Backup => backup.push(target),
            Tier::LastResort => last_resort.push(target),
            Tier::Api | Tier::NamedOnly => front.push(target),
        }
    }
    let mode = match choice {
        Choice::All => SearchMode::All,
        Choice::Named(_) => SearchMode::First,
        Choice::Auto => settings.mode,
    };
    let named = if let Choice::Named(e) = choice { Some(e) } else { None };
    Ok(Plan { query, max_results, named, mode, front, backup, last_resort, refused, cache_minutes: settings.cache_minutes, webfetch })
}

fn parsed(input: &Value) -> Option<SearchArgs> {
    parse_args::<SearchArgs>("web_search", input.clone(), &schema(), ALIASES).ok()
}

fn labelled<'a>(targets: impl IntoIterator<Item = &'a Target>) -> String {
    let names: Vec<String> = targets.into_iter().map(|t| format!("{} ({})", t.engine.label(), t.host)).collect();
    names.join(", ")
}

/// The URL of a call as the prompt shows it. For an engine that takes the query in the body this is
/// just its address; the query is in the prompt's title.
fn shown_url(t: &Target, query: &str) -> Option<Url> {
    let sent = fit(query, t.engine.limit());
    engines::request_url(&Ask { engine: t.engine, base: &t.base, key: None, query: &sent, original: None, count: 10, page: 0 }).ok()
}

#[async_trait]
impl Tool for WebSearchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "web_search".to_owned(),
            description: "Search the web for documentation, error messages, API references or current \
                information. Returns ranked results with titles, URLs and snippets; read a result in full with \
                webfetch. Every engine the user set up is searched at once and the results merged, so do not \
                retry with another engine when a search works. Write distinctive keywords, or the exact error \
                text in double quotes, not whole sentences: a long query is shortened for each engine, and the \
                result says how. For a big question, make several focused searches in the same response; they \
                run in parallel. When every engine fails, the error says why: do not repeat the same search \
                right away. The user is asked before the first search on each engine."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let q = clean_query(&parsed(input)?.query).ok()?;
        Some(format!("Search \"{}\"", cut_line(&q, 120)))
    }

    /// The prompt names every engine the query may reach; "allow always" remembers their hosts.
    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let Some(args) = parsed(input) else { return crate::write::unreadable("Search the web", input) };
        let p = match plan(&args, &self.endpoints, &ctx.policy) {
            Ok(p) => p,
            Err(e) => return PermissionInfo { title: "Search the web".to_owned(), detail: e, pattern: None },
        };
        let title = match p.named {
            Some(e) => format!("Search {}: \"{}\"", e.label(), p.query),
            None => format!("Search the web: \"{}\"", p.query),
        };
        let mut detail = match p.targets().next().map(|t| (t, shown_url(t, &p.query))) {
            Some((t, Some(url))) if p.named.is_some() => format!("{url}\n(the query is sent to {})", t.engine.label()),
            Some(_) => {
                let steps = [(&p.front, ""), (&p.backup, "if those find nothing useful"), (&p.last_resort, "only if those fail")];
                let mut sentence = String::new();
                for (targets, when) in steps.into_iter().filter(|(t, _)| !t.is_empty()) {
                    if sentence.is_empty() {
                        sentence = format!("The query is sent to {}", labelled(targets));
                    } else {
                        sentence.push_str(&format!(", and to {} {when}", labelled(targets)));
                    }
                }
                sentence + "."
            }
            None => String::new(),
        };
        for r in &p.refused {
            if !detail.is_empty() {
                detail.push('\n');
            }
            detail.push_str(&format!("({}: {})", r.shown, r.why));
        }
        let hosts = p.hosts();
        PermissionInfo { title, detail, pattern: (!hosts.is_empty()).then_some(hosts) }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let normalized = normalize_args::<SearchArgs>("web_search", input, &schema(), ALIASES)?;
        // A query that cannot be sent is refused before anyone is asked about it. Whether the engine
        // is available depends on the settings, which `plan` reads.
        let args: SearchArgs =
            serde_json::from_value(normalized.clone()).map_err(|e| format!("Error: invalid arguments for web_search: {e}."))?;
        clean_query(&args.query)?;
        choose_engine(args.engine.as_deref())?;
        Ok(normalized)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    fn network_target(&self, input: &Value, ctx: &ToolCtx) -> Option<NetworkTarget> {
        let args = parsed(input)?;
        let p = plan(&args, &self.endpoints, &ctx.policy).ok()?;
        if let Some(t) = p.targets().next() {
            let url = shown_url(t, &p.query).map_or_else(|| t.base.to_string(), |u| u.to_string());
            return Some(NetworkTarget { url, host: p.hosts(), always_ask: None, blocked: None });
        }
        // Every engine is refused: the call will not contact anything.
        let r = p.refused.into_iter().next()?;
        Some(NetworkTarget { url: r.shown, host: r.host, always_ask: None, blocked: Some(r.why) })
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: SearchArgs = match parse_args("web_search", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let p = match plan(&args, &self.endpoints, &ctx.policy) {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(e),
        };
        // Checked before any connection: a refused destination is never contacted.
        if p.targets().next().is_none() {
            let (shown, why) = p.refused.first().map_or(("any engine", "none is reachable"), |r| (r.shown.as_str(), r.why.as_str()));
            return ToolOutput::error(format!("Error: web_search will not reach {shown}: {why}"));
        }
        let client = match client_for(&p.webfetch) {
            Ok(c) => c,
            Err(e) => return ToolOutput::error(format!("Error: could not build the HTTP client: {e}")),
        };
        let outcomes = tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => return ToolOutput::error("Error: search cancelled."),
            o = execute(&client, &p, &ctx.policy.search) => o,
        };
        format_outcomes(&p, &outcomes, ctx.limits.tool_output_chars)
    }
}

/// How one engine's part of a search ended.
#[derive(Debug)]
enum Status {
    Answered,
    Failed(Failure, Option<Duration>),
    Resting(Rest),
    /// It was still working when the search moved on.
    TooSlow,
}

#[derive(Debug)]
struct Outcome {
    engine: Engine,
    status: Status,
    hits: Vec<Hit>,
    on_topic: bool,
    ms: u64,
    cached: bool,
    /// The query the engine got, when not the one asked.
    shortened: Option<String>,
    /// Results dropped because they were not about the query (a scraper's junk).
    dropped: usize,
}

impl Outcome {
    /// It gave results that look right, so there is no need to go further.
    fn usable(&self) -> bool {
        !self.hits.is_empty() && self.on_topic
    }

    fn failed(&self) -> bool {
        !matches!(self.status, Status::Answered)
    }
}

/// Asks once, and once more if the failure was a passing one.
async fn ask_once(client: &reqwest::Client, a: &Ask<'_>) -> Result<Vec<Hit>, Failure> {
    match engines::ask(client, a).await {
        Err(Failure::Transient(_)) => {
            tokio::time::sleep(RETRY_PAUSE).await;
            engines::ask(client, a).await
        }
        other => other,
    }
}

/// The results of `sent` from one engine, over as many pages as `want` takes.
async fn ask_pages(client: &reqwest::Client, t: &Target, sent: &str, original: Option<&str>, want: usize) -> Result<Vec<Hit>, Failure> {
    let pages = t.engine.page_size().map_or(1, |size| want.div_ceil(size).clamp(1, 3));
    let mut hits = Vec::new();
    for page in 0..pages {
        let a = Ask { engine: t.engine, base: &t.base, key: t.key.as_deref(), query: sent, original, count: want, page };
        match ask_once(client, &a).await {
            Ok(more) => {
                let done = more.is_empty();
                hits.extend(more);
                if done {
                    break;
                }
            }
            // The pages already read are still good.
            Err(_) if page > 0 => break,
            Err(e) => return Err(e),
        }
    }
    Ok(hits)
}

/// One engine's whole part of a search. What a scraper returns that fails the on-topic check is what
/// Bing serves scripts: unrelated pages, some of them adult sites. Nobody needs to see it, so it is
/// dropped here, however the engine came to be asked.
async fn ask_engine(client: &reqwest::Client, p: &Plan, t: &Target, runtime: &SearchRuntime) -> Outcome {
    let mut outcome = ask_engine_raw(client, p, t, runtime).await;
    if t.engine.tier() == Tier::LastResort && !outcome.on_topic {
        outcome.dropped = outcome.hits.len();
        outcome.hits.clear();
    }
    outcome
}

/// Rests, cache, the request, a focused second try.
async fn ask_engine_raw(client: &reqwest::Client, p: &Plan, t: &Target, runtime: &SearchRuntime) -> Outcome {
    let started = Instant::now();
    let done = |status, hits: Vec<Hit>, on_topic, shortened, cached| Outcome {
        engine: t.engine,
        status,
        hits,
        on_topic,
        ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        cached,
        shortened,
        dropped: 0,
    };
    if let Some(rest) = runtime.resting(t.engine, started) {
        return done(Status::Resting(rest), Vec::new(), true, None, false);
    }
    let want = p.want();
    let sent = fit(&p.query, t.engine.limit());
    let shortened = (sent != p.query).then(|| sent.clone());
    if let Some(hits) = runtime.cached(t.engine, &sent, want, started, p.cache_minutes) {
        let on_topic = merge::on_topic(&p.query, &hits);
        return done(Status::Answered, hits, on_topic, shortened, true);
    }
    let original = shortened.as_ref().map(|_| p.query.as_str());
    let first = runtime.take_turn(t.engine, ask_pages(client, t, &sent, original, want)).await;
    let mut hits = match first {
        Ok(hits) => hits,
        Err(failure) => {
            let rest = runtime.note_failure(t.engine, &failure, Instant::now());
            return done(Status::Failed(failure, rest), Vec::new(), true, shortened, false);
        }
    };
    let mut on_topic = merge::on_topic(&p.query, &hits);
    let mut shortened = shortened;
    // A long question that found nothing useful often does better as its key words. Scrapers are
    // asked as little as possible.
    let long = p.query.chars().count() > FOCUSED.chars || p.query.split_whitespace().count() > FOCUSED.words;
    if long && (hits.is_empty() || !on_topic) && t.engine.tier() != Tier::LastResort {
        let focused = reduce(&p.query, FOCUSED);
        if focused != sent
            && !focused.is_empty()
            && let Ok(again) = ask_pages(client, t, &focused, Some(&p.query), want).await
        {
            let again_on_topic = merge::on_topic(&p.query, &again);
            if !again.is_empty() && (hits.is_empty() || again_on_topic) {
                hits = again;
                on_topic = again_on_topic;
                shortened = Some(focused);
            }
        }
    }
    runtime.note_success(t.engine);
    runtime.remember(t.engine, &sent, want, &hits, Instant::now(), p.cache_minutes);
    done(Status::Answered, hits, on_topic, shortened, false)
}

/// Every engine of `targets` at once. Waits [`GRACE`] after the first useful answer and
/// [`ALL_ENGINES_LIMIT`] at most; an engine still working then is reported as too slow.
async fn fan_out(client: &reqwest::Client, p: &Plan, targets: &[Target], runtime: &SearchRuntime) -> Vec<Outcome> {
    let mut pending: FuturesUnordered<_> = targets
        .iter()
        .enumerate()
        .map(|(i, t)| async move { (i, ask_engine(client, p, t, runtime).await) })
        .collect();
    let mut slots: Vec<Option<Outcome>> = targets.iter().map(|_| None).collect();
    let limit = tokio::time::sleep(ALL_ENGINES_LIMIT);
    tokio::pin!(limit);
    let mut grace: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;
    loop {
        tokio::select! {
            next = pending.next() => match next {
                Some((i, outcome)) => {
                    if grace.is_none() && outcome.usable() {
                        grace = Some(Box::pin(tokio::time::sleep(GRACE)));
                    }
                    slots[i] = Some(outcome);
                }
                None => break,
            },
            () = &mut limit => break,
            () = async {
                match grace.as_mut() {
                    Some(g) => g.await,
                    None => std::future::pending().await,
                }
            } => break,
        }
    }
    drop(pending);
    slots
        .into_iter()
        .zip(targets)
        .map(|(slot, t)| {
            slot.unwrap_or(Outcome {
                engine: t.engine,
                status: Status::TooSlow,
                hits: Vec::new(),
                on_topic: true,
                ms: u64::try_from(ALL_ENGINES_LIMIT.as_millis()).unwrap_or(u64::MAX),
                cached: false,
                shortened: None,
                dropped: 0,
            })
        })
        .collect()
}

async fn execute(client: &reqwest::Client, p: &Plan, runtime: &SearchRuntime) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    if p.mode == SearchMode::All && p.front.len() > 1 {
        outcomes = fan_out(client, p, &p.front, runtime).await;
    } else {
        for t in &p.front {
            let outcome = ask_engine(client, p, t, runtime).await;
            let enough = outcome.usable();
            outcomes.push(outcome);
            if enough {
                break;
            }
        }
    }
    // Codado's own server when that gave nothing to use: the engines failed, found nothing, or are not set up.
    if !outcomes.iter().any(Outcome::usable) {
        for t in &p.backup {
            outcomes.push(ask_engine(client, p, t, runtime).await);
        }
    }
    // The scrapers only when nothing above could answer. An API that found nothing did answer.
    if outcomes.iter().all(Outcome::failed) {
        for t in &p.last_resort {
            let outcome = ask_engine(client, p, t, runtime).await;
            let enough = outcome.usable();
            outcomes.push(outcome);
            if enough {
                break;
            }
        }
    }
    outcomes
}

/// A rest's length in words.
fn duration_words(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 3600 {
        format!("{:.1} h", secs as f64 / 3600.0)
    } else if secs >= 60 {
        format!("{} min", secs / 60)
    } else {
        format!("{} s", secs.max(1))
    }
}

/// Why an engine gave nothing, as a sentence fragment after its name; `None` when it simply answered.
fn why_not(o: &Outcome) -> Option<String> {
    Some(match &o.status {
        Status::Answered if o.dropped > 0 => format!("returned only pages unrelated to the query ({} dropped)", o.dropped),
        Status::Answered => return None,
        Status::Failed(failure, rest) => {
            let mut why = failure.describe();
            if let Some(rest) = rest {
                why.push_str(&format!(" and rests for {}", duration_words(*rest)));
            }
            why
        }
        Status::Resting(Rest::NeedsKey(failure)) => format!("is off until its key changes: it {}", failure.describe()),
        Status::Resting(Rest::Until(until, why)) => {
            format!("is resting for {} ({why})", duration_words(until.saturating_duration_since(Instant::now())))
        }
        Status::TooSlow => "did not answer in time".to_owned(),
    })
}

fn status_id(o: &Outcome) -> &'static str {
    match &o.status {
        Status::Answered if o.dropped > 0 => "off_topic",
        Status::Answered if o.hits.is_empty() => "empty",
        Status::Answered => "ok",
        Status::Failed(..) => "failed",
        Status::Resting(_) => "resting",
        Status::TooSlow => "too_slow",
    }
}

fn engines_metadata(outcomes: &[Outcome]) -> Value {
    Value::Array(
        outcomes
            .iter()
            .map(|o| {
                json!({
                    "id": o.engine.id(),
                    "label": o.engine.label(),
                    "status": status_id(o),
                    "count": o.hits.len(),
                    "ms": o.ms,
                    "cached": o.cached,
                    "sent_query": o.shortened,
                    "detail": why_not(o),
                })
            })
            .collect(),
    )
}

fn and_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

/// What to do when nothing came back, from what actually went wrong.
fn failure_advice(p: &Plan, outcomes: &[Outcome]) -> String {
    let key_trouble = outcomes.iter().any(|o| {
        matches!(&o.status, Status::Failed(Failure::BadKey | Failure::OutOfCredit, _) | Status::Resting(Rest::NeedsKey(_)))
    });
    let refused = outcomes.iter().any(|o| matches!(&o.status, Status::Failed(Failure::Refused(_) | Failure::RateLimited(_), _) | Status::Resting(Rest::Until(..))));
    let no_api = p.named.is_none() && p.front.is_empty();
    let mut advice = Vec::new();
    if key_trouble {
        advice.push(format!("Tell the user: {SETTINGS_HINT}."));
    }
    if no_api {
        advice.push(format!("No search API is set up; {SETTINGS_HINT} (Serper gives 2,500 free searches without a card)."));
    }
    if p.named.is_some() {
        advice.push("Search without naming an engine to use the others.".to_owned());
    } else if refused {
        advice.push("Repeating the search now will not help.".to_owned());
    } else if !key_trouble && !no_api {
        advice.push("Retry once, or rephrase the query.".to_owned());
    }
    advice.join(" ")
}

fn format_outcomes(p: &Plan, outcomes: &[Outcome], cap: usize) -> ToolOutput {
    let engine_field = p.named.map_or("auto", Engine::id);
    // In one-at-a-time mode an engine that looked off the mark gave way to the one that answered.
    let any_usable = outcomes.iter().any(Outcome::usable);
    let sources: Vec<Source<'_>> = outcomes
        .iter()
        .filter(|o| !o.hits.is_empty() && (p.mode == SearchMode::All || !any_usable || o.on_topic))
        .map(|o| Source { engine: o.engine, hits: &o.hits, on_topic: o.on_topic })
        .collect();
    let merged = merge::merge(&p.query, &sources, p.max_results);
    let labels: Vec<&str> = sources.iter().map(|s| s.engine.label()).collect();
    let troubles: Vec<String> = outcomes.iter().filter_map(|o| why_not(o).map(|w| format!("{} {w}", o.engine.label()))).collect();

    if merged.is_empty() {
        // The user's engines answered that there is nothing: the backup failing after them changes nothing.
        let own_answered = outcomes.iter().any(|o| !o.failed() && o.engine.tier() == Tier::Api);
        let counted: Vec<&Outcome> = outcomes.iter().filter(|o| !(own_answered && o.failed() && o.engine.tier() == Tier::Backup)).collect();
        let asked: Vec<&str> = counted.iter().map(|o| o.engine.label()).collect();
        let answered_nothing = counted.iter().all(|o| !o.failed() && o.dropped == 0);
        if answered_nothing {
            return ToolOutput::ok(format!("{} found no results for \"{}\". Try fewer or more distinctive words.", and_list(&asked), p.query)).with_metadata(json!({
                "query": p.query,
                "engine": engine_field,
                "engines": engines_metadata(outcomes),
                "count": 0,
                "results": [],
            }));
        }
        let reasons = troubles.join(". ");
        return ToolOutput::error(format!("Error: the search failed. {reasons}. Nothing was found. {}", failure_advice(p, outcomes))).with_metadata(json!({
            "query": p.query,
            "engine": engine_field,
            "engines": engines_metadata(outcomes),
            "error": reasons,
        }));
    }

    let several = sources.len() > 1;
    let noun = if merged.len() == 1 { "result" } else { "results" };
    let mut text = format!("{} {noun} for \"{}\" ({}", merged.len(), p.query, labels.join(", "));
    if !troubles.is_empty() {
        text.push_str(&format!("; {}", troubles.join("; ")));
    }
    text.push_str("):\n");
    for o in outcomes {
        if let (Some(q), false) = (&o.shortened, o.hits.is_empty()) {
            text.push_str(&format!("(shortened for {}: \"{q}\")\n", o.engine.label()));
        }
    }
    if !any_usable {
        text.push_str("(these results may not match the query; try more distinctive keywords)\n");
    }
    if p.named.is_none() && sources.iter().all(|s| s.engine.tier() == Tier::LastResort) && p.front.is_empty() {
        text.push_str(&format!("(no search API is set up, and scraped results are unreliable; {SETTINGS_HINT}. Serper gives 2,500 free searches without a card)\n"));
    }
    text.push('\n');
    for (i, r) in merged.iter().enumerate() {
        text.push_str(&format!("{}. {}", i + 1, r.title));
        if several {
            let tags: Vec<&str> = r.engines.iter().map(|e| e.label()).collect();
            text.push_str(&format!(" [{}]", tags.join(", ")));
        }
        text.push_str(&format!("\n   {}\n", r.url));
        if !r.snippet.is_empty() {
            text.push_str(&format!("   {}\n", r.snippet));
        }
        text.push('\n');
    }
    let (content, truncated) = truncate_middle(text.trim_end(), cap.max(1000), "ask for fewer results");
    let mut out = ToolOutput::ok(content).with_metadata(json!({
        "query": p.query,
        "engine": engine_field,
        "engines": engines_metadata(outcomes),
        "count": merged.len(),
        "results": merged.iter().map(result_json).collect::<Vec<_>>(),
    }));
    out.truncated = truncated;
    out
}

fn result_json(r: &Merged) -> Value {
    let engines: Vec<&str> = r.engines.iter().map(|e| e.id()).collect();
    json!({"title": r.title, "url": r.url, "snippet": r.snippet, "engines": engines})
}

/// One real search on one engine, for the Test button in Settings: past any rest and any cache, so it
/// answers the question being asked. A success clears the engine's rest; a failure sets one, as in a
/// search. Spends one search on engines that charge.
pub async fn test_engine(engine: Engine, endpoints: &SearchEndpoints, policy: &ToolPolicy) -> TestSearchEngineResult {
    let failed = |error: String| TestSearchEngineResult { ok: false, latency_ms: None, results: None, error: Some(error) };
    let runtime = &policy.search;
    let settings = runtime.settings();
    if !runtime.has_requirements(engine, &settings) {
        return failed(match engine.key_var() {
            Some(_) => format!("{} has no API key yet.", engine.label()),
            None => format!("{} has no server address yet.", engine.label()),
        });
    }
    let Some(raw) = endpoints.base(engine, &settings.searxng_url) else {
        return failed(format!("{} has no address.", engine.label()));
    };
    let base = match Url::parse(raw) {
        Ok(u) => u,
        Err(e) => return failed(format!("The {} address is not a URL: {e}", engine.label())),
    };
    let webfetch = search_policy(policy, &settings.searxng_url);
    if let Some(why) = refusal(&base, &webfetch) {
        return failed(format!("Cannot reach {}: {why}", engine.label()));
    }
    let client = match client_for(&webfetch) {
        Ok(c) => c,
        Err(e) => return failed(format!("Could not build the HTTP client: {e}")),
    };
    let key = runtime.key(engine);
    let a = Ask { engine, base: &base, key: key.as_deref(), query: TEST_QUERY, original: None, count: 5, page: 0 };
    let started = Instant::now();
    let answer = runtime.take_turn(engine, engines::ask(&client, &a)).await;
    let latency = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    match answer {
        Ok(hits) if merge::on_topic(TEST_QUERY, &hits) => {
            runtime.note_success(engine);
            TestSearchEngineResult { ok: true, latency_ms: Some(latency), results: Some(u32::try_from(hits.len()).unwrap_or(u32::MAX)), error: None }
        }
        Ok(_) => failed(format!("{} answered, but with pages unrelated to the query.", engine.label())),
        Err(failure) => {
            runtime.note_failure(engine, &failure, Instant::now());
            failed(format!("{} {}.", engine.label(), failure.describe()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn policy() -> Arc<ToolPolicy> {
        Arc::new(ToolPolicy::default().with_search(SearchRuntime::default().without_env()))
    }

    fn args(q: &str, engine: Option<&str>) -> SearchArgs {
        SearchArgs { query: q.to_owned(), max_results: None, engine: engine.map(str::to_owned) }
    }

    #[test]
    fn engine_choice_and_query_limits() {
        assert_eq!(choose_engine(None).unwrap(), Choice::Auto);
        assert_eq!(choose_engine(Some("auto")).unwrap(), Choice::Auto);
        assert_eq!(choose_engine(Some("ALL")).unwrap(), Choice::All);
        assert_eq!(choose_engine(Some("DDG")).unwrap(), Choice::Named(Engine::DuckDuckGo));
        assert_eq!(choose_engine(Some("google")).unwrap(), Choice::Named(Engine::Serper));
        assert!(choose_engine(Some("altavista")).unwrap_err().contains("unknown search engine"));
        assert_eq!(clean_query("rust\nasync   traits").unwrap(), "rust async traits");
        assert!(clean_query("   ").is_err());
        assert!(clean_query(&"a".repeat(MAX_QUERY_CHARS + 1)).unwrap_err().contains("characters long"));
        assert!(clean_query(&"a".repeat(MAX_QUERY_CHARS)).is_ok());
    }

    #[test]
    fn what_is_sent_is_what_is_shown() {
        // Tag characters render as nothing, so a prompt would show only "rust async".
        let hidden: String = "my secret".chars().map(|c| char::from_u32(0xE0000 + c as u32).unwrap()).collect();
        assert_eq!(clean_query(&format!("rust{hidden} async")).unwrap(), "rust async");
        assert_eq!(clean_query("a\u{200B}b\u{FE0F}\u{E0101}c\u{202E}").unwrap(), "abc");
        // Accents and other scripts are text, not hiding places.
        assert_eq!(clean_query("configuração 错误码").unwrap(), "configuração 错误码");
        assert!(clean_query("\u{200B}\u{E0001}").is_err(), "nothing visible, nothing to search");
    }

    #[test]
    fn only_a_server_the_policy_would_refuse_is_allowed_through() {
        let policy = ToolPolicy::default();
        assert!(search_policy(&policy, "").allow_private_hosts.is_empty());
        assert!(search_policy(&policy, "https://searx.example.org").allow_private_hosts.is_empty(), "a public name stays public-only");
        assert_eq!(search_policy(&policy, "http://127.0.0.1:8080").allow_private_hosts, vec!["127.0.0.1".to_owned()]);
        assert_eq!(search_policy(&policy, "http://localhost:8080").allow_private_hosts, vec!["localhost".to_owned()]);
        // Allowed through the name check, a metadata address is still refused.
        let metadata = search_policy(&policy, "http://169.254.169.254/");
        assert!(refusal(&Url::parse("http://169.254.169.254/").unwrap(), &metadata).is_some());
    }

    #[test]
    fn a_bad_address_stops_that_engine_and_shows_no_password() {
        let policy = policy();
        let set = |url: &str| {
            let settings = policy.search.settings();
            policy.search.set_settings(codado_core::config::SearchConfig { searxng_url: url.to_owned(), ..settings });
        };
        let endpoints = SearchEndpoints::default();
        for bad in ["not a url at all", "https://me:hunter2@searx.example/", "https://searx.example/?token=hunter2", "https://searx.example/#hunter2"] {
            set(bad);
            let p = plan(&args("x", None), &endpoints, &policy).unwrap();
            assert_eq!(p.last_resort.len(), 1, "{bad}: the search goes on");
            assert_eq!(p.refused.len(), 1, "{bad}");
            let shown = format!("{} {} {}", p.refused[0].shown, p.refused[0].host, p.refused[0].why);
            assert!(!shown.contains("hunter2") && !shown.contains("not a url at all"), "{shown}");
        }
        let tool = WebSearchTool::with_endpoints(endpoints);
        let mut env_policy = ToolPolicy::default().with_search(policy.search.clone());
        env_policy.webfetch.enabled = true;
        let mut ctx = crate::testing::test_ctx(std::path::Path::new("."));
        ctx.policy = Arc::new(env_policy);
        set("https://me:hunter2@searx.example/");
        let named = json!({"query": "x", "engine": "searxng"});
        let info = tool.permission(&named, &ctx);
        assert!(!format!("{info:?}").contains("hunter2"), "{info:?}");
        let target = tool.network_target(&named, &ctx).unwrap();
        assert!(target.blocked.is_some() && !format!("{target:?}").contains("hunter2"), "{target:?}");
    }

    #[test]
    fn a_named_engine_needs_to_be_on_and_ready() {
        let policy = policy();
        let endpoints = SearchEndpoints::default();
        let err = plan(&args("x", Some("brave")), &endpoints, &policy).err().unwrap();
        assert!(err.contains("BRAVE_API_KEY") && err.contains("Settings"), "{err}");
        let err = plan(&args("x", Some("duckduckgo")), &endpoints, &policy).err().unwrap();
        assert!(err.contains("turned off"), "{err}");
        let p = plan(&args("x", Some("bing")), &endpoints, &policy).unwrap();
        assert_eq!(p.front.len(), 1);
        assert_eq!(p.named, Some(Engine::Bing));
        assert!(p.last_resort.is_empty());
    }

    #[test]
    fn without_keys_bing_is_the_last_resort_and_with_keys_the_apis_lead() {
        let policy = policy();
        let endpoints = SearchEndpoints::default();
        let p = plan(&args("x", None), &endpoints, &policy).unwrap();
        assert!(p.front.is_empty());
        assert_eq!(p.backup.iter().map(|t| t.engine).collect::<Vec<_>>(), vec![Engine::Codado]);
        assert_eq!(p.hosts(), "search.proxycore.io www.bing.com");
        policy.search.set_key(Engine::DeepSeek, SearchKey::Set("deepseek-key-1".into()));
        policy.search.set_key(Engine::Serper, SearchKey::Set("serper-key-1".into()));
        let p = plan(&args("x", None), &endpoints, &policy).unwrap();
        assert_eq!(p.front.iter().map(|t| t.engine).collect::<Vec<_>>(), vec![Engine::Serper, Engine::DeepSeek]);
        assert_eq!(p.last_resort.iter().map(|t| t.engine).collect::<Vec<_>>(), vec![Engine::Bing]);
        assert_eq!(p.hosts(), "google.serper.dev api.deepseek.com search.proxycore.io www.bing.com");
        assert_eq!(p.mode, SearchMode::All);
    }

    #[test]
    fn nothing_available_says_where_to_fix_it() {
        let policy = policy();
        let mut settings = policy.search.settings();
        settings.disabled = Engine::ALL.iter().map(|e| e.id().to_owned()).collect();
        policy.search.set_settings(settings);
        let err = plan(&args("x", None), &SearchEndpoints::default(), &policy).err().unwrap();
        assert!(err.contains("Settings → Web search"), "{err}");
    }

    #[test]
    fn each_engine_is_asked_for_its_share_and_a_full_page_at_least() {
        let policy = policy();
        policy.search.set_key(Engine::DeepSeek, SearchKey::Set("deepseek-key-1".into()));
        policy.search.set_key(Engine::Serper, SearchKey::Set("serper-key-1".into()));
        let mut a = args("x", None);
        let endpoints = SearchEndpoints::default();
        assert_eq!(plan(&a, &endpoints, &policy).unwrap().want(), 10);
        a.max_results = Some(30);
        assert_eq!(plan(&a, &endpoints, &policy).unwrap().want(), 15);
        a.engine = Some("serper".into());
        assert_eq!(plan(&a, &endpoints, &policy).unwrap().want(), 30);
    }

    #[test]
    fn durations_read_well() {
        assert_eq!(duration_words(Duration::from_secs(30)), "30 s");
        assert_eq!(duration_words(Duration::from_secs(1800)), "30 min");
        assert_eq!(duration_words(Duration::from_secs(5400)), "1.5 h");
        assert_eq!(and_list(&["A", "B", "C"]), "A, B and C");
    }
}
