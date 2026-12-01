//! Turning what several engines answered into one list.
//!
//! Measured on real queries, the top ten of two engines share almost no URLs (overlap 0.01), so the
//! fusion below mostly interleaves: the gain of asking several engines is breadth and resilience,
//! not agreement. A page two engines did find still rises.

use super::engines::{Engine, Hit};
use super::query::{is_cjk, significant_terms};
use std::collections::HashMap;
use url::Url;

/// Reciprocal rank fusion constant: the usual 60, which keeps one engine's first result from
/// drowning out everyone else's second.
const RRF_K: f64 = 60.0;
/// How much an engine's results count when they do not look like they are about the query.
const OFF_TOPIC_WEIGHT: f64 = 0.25;

/// One entry of the merged list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Merged {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub engines: Vec<Engine>,
}

/// One engine's contribution to a merge.
pub(super) struct Source<'a> {
    pub engine: Engine,
    pub hits: &'a [Hit],
    pub on_topic: bool,
}

/// What makes two URLs the same page: the host without `www.`, no fragment, no tracking parameters,
/// no trailing slash. `https` and `http` count as one. Only for comparing, never shown.
pub(super) fn canonical(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else { return raw.to_owned() };
    url.set_fragment(None);
    let kept: Vec<(String, String)> = url.query_pairs().filter(|(k, _)| !is_tracking(k)).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(kept);
    }
    let host = url.host_str().unwrap_or_default().trim_end_matches('.').to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_owned();
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = without_locale(url.path()).trim_end_matches('/').to_owned();
    match url.query() {
        Some(q) => format!("{host}{port}{path}?{q}"),
        None => format!("{host}{port}{path}"),
    }
}

/// The first path segment when it names a language (`de`, `pt-BR`, `zh-tw`) and more path follows: a
/// translation of the same page, which merits no slot of its own in the list.
fn locale_of(path: &str) -> Option<&str> {
    let (first, rest) = path.strip_prefix('/')?.split_once('/')?;
    if rest.is_empty() {
        return None;
    }
    let mut parts = first.split('-');
    let lang = parts.next()?;
    let region = parts.next();
    let is_lang = lang.len() == 2 && lang.chars().all(|c| c.is_ascii_lowercase());
    let is_region = region.is_none_or(|r| matches!(r.len(), 2 | 4) && r.chars().all(|c| c.is_ascii_alphabetic()));
    (is_lang && is_region && parts.next().is_none()).then_some(first)
}

fn without_locale(path: &str) -> &str {
    match locale_of(path) {
        Some(locale) => &path[locale.len() + 1..],
        None => path,
    }
}

/// Whether a result's page is a translation (anything but English, or no language in its address).
fn translated(raw: &str) -> bool {
    Url::parse(raw).ok().is_some_and(|u| locale_of(u.path()).is_some_and(|l| !l.to_ascii_lowercase().starts_with("en")))
}

fn is_tracking(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.starts_with("utm_") || matches!(key.as_str(), "gclid" | "fbclid" | "msclkid" | "yclid" | "mc_cid" | "mc_eid" | "ref_src")
}

/// A URL as it is shown: a bare `#1` or `#2#2` some engines append to chunks of a page is dropped, a
/// real fragment (`#fix-3-configure`) stays.
pub(super) fn display_url(raw: &str) -> String {
    match raw.split_once('#') {
        Some((head, frag)) if frag.chars().all(|c| c.is_ascii_digit() || c == '#') => head.to_owned(),
        _ => raw.to_owned(),
    }
}

fn host_of(raw: &str) -> String {
    Url::parse(raw).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_ascii_lowercase())).unwrap_or_default()
}

/// Whether the results look like they are about `query`: one of the first five contains a quarter
/// of its significant words (at most three are needed, so a long query is not held to a long list).
///
/// On the measured queries this flags 33 of 44 of Bing's answers to a script, the one Serper answer
/// that was really junk, and none of DeepSeek's.
pub(super) fn on_topic(query: &str, hits: &[Hit]) -> bool {
    let terms = significant_terms(query);
    if terms.is_empty() || hits.is_empty() {
        return true;
    }
    let need = terms.len().min(12).div_ceil(4).max(1);
    hits.iter().take(5).any(|h| {
        let text = format!("{} {} {}", h.title, h.url, h.snippet).to_lowercase();
        terms.iter().filter(|t| text.contains(t.as_str())).count() >= need
    })
}

/// A page in a script the query is not in: DeepSeek's top ten were 12% Chinese or Japanese on English
/// queries. A title is enough; for a snippet one stray character is not.
fn foreign(query_is_cjk: bool, h: &Hit) -> bool {
    if query_is_cjk {
        return false;
    }
    if h.title.chars().any(is_cjk) {
        return true;
    }
    let total = h.snippet.chars().count();
    total > 0 && h.snippet.chars().filter(|c| is_cjk(*c)).count() * 10 > total
}

/// The merged list: at most `limit` entries, best first, stable for the same input.
pub(super) fn merge(query: &str, sources: &[Source<'_>], limit: usize) -> Vec<Merged> {
    struct Entry {
        merged: Merged,
        score: f64,
        first_seen: usize,
    }
    let query_is_cjk = query.chars().any(is_cjk);
    let mut by_url: HashMap<String, Entry> = HashMap::new();
    let mut seen = 0usize;
    for source in sources {
        let weight = if source.on_topic { 1.0 } else { OFF_TOPIC_WEIGHT };
        let mut rank = 0usize;
        for hit in source.hits {
            if foreign(query_is_cjk, hit) {
                continue;
            }
            rank += 1;
            let score = weight / (RRF_K + rank as f64);
            let key = canonical(&hit.url);
            seen += 1;
            match by_url.get_mut(&key) {
                Some(e) => {
                    if !e.merged.engines.contains(&source.engine) {
                        e.score += score;
                        e.merged.engines.push(source.engine);
                    }
                    if hit.snippet.chars().count() > e.merged.snippet.chars().count() {
                        e.merged.snippet.clone_from(&hit.snippet);
                    }
                    // Of a page and its translation, the original is the one to link to.
                    if translated(&e.merged.url) && !translated(&hit.url) {
                        e.merged.url = display_url(&hit.url);
                        e.merged.title.clone_from(&hit.title);
                    }
                }
                None => {
                    let merged = Merged { title: hit.title.clone(), url: display_url(&hit.url), snippet: hit.snippet.clone(), engines: vec![source.engine] };
                    by_url.insert(key, Entry { merged, score, first_seen: seen });
                }
            }
        }
    }
    let mut all: Vec<Entry> = by_url.into_values().collect();
    all.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.first_seen.cmp(&b.first_seen)));
    // A query that names a site asked for that site; otherwise no host fills the list alone.
    let per_host = if query.contains("site:") { usize::MAX } else { (limit / 3).max(3) };
    let mut hosts: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::with_capacity(limit.min(all.len()));
    for e in all {
        if out.len() >= limit {
            break;
        }
        let n = hosts.entry(host_of(&e.merged.url)).or_default();
        if *n >= per_host {
            continue;
        }
        *n += 1;
        out.push(e.merged);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(title: &str, url: &str, snippet: &str) -> Hit {
        Hit { title: title.to_owned(), url: url.to_owned(), snippet: snippet.to_owned() }
    }

    fn src<'a>(engine: Engine, hits: &'a [Hit]) -> Source<'a> {
        Source { engine, hits, on_topic: true }
    }

    #[test]
    fn urls_compare_without_noise() {
        assert_eq!(canonical("https://www.Example.org/a/?utm_source=x&b=1#frag"), "example.org/a?b=1");
        assert_eq!(canonical("http://example.org/a"), canonical("https://example.org/a/"));
        assert_eq!(canonical("https://docs-rs-web-prod.infra.rust-lang.org:443/x"), "docs-rs-web-prod.infra.rust-lang.org/x");
        assert_ne!(canonical("https://example.org:8443/x"), canonical("https://example.org/x"));
        assert_ne!(canonical("https://example.org/x?id=1"), canonical("https://example.org/x?id=2"));
        assert_eq!(canonical("not a url"), "not a url");
    }

    #[test]
    fn translations_count_as_the_same_page_and_the_original_is_kept() {
        assert_eq!(canonical("https://learn.microsoft.com/de-de/lifecycle/x"), canonical("https://learn.microsoft.com/en-us/lifecycle/x"));
        assert_eq!(canonical("https://apidog.com/id/blog/free"), canonical("https://apidog.com/blog/free"));
        assert_eq!(canonical("https://site.example/zh-Hant/docs"), canonical("https://site.example/docs"));
        // Not languages: a longer segment, a bare one, a capitalized one.
        assert_ne!(canonical("https://site.example/docs/x"), canonical("https://site.example/x"));
        assert_ne!(canonical("https://go.dev/go/"), canonical("https://go.dev/"));
        assert_ne!(canonical("https://site.example/US/x"), canonical("https://site.example/x"));
        let a = [hit("Auf Deutsch", "https://site.example/de/docs", "kurz")];
        let b = [hit("In English", "https://site.example/docs", "s")];
        let out = merge("q", &[src(Engine::DeepSeek, &a), src(Engine::Serper, &b)], 10);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].url, "https://site.example/docs");
        assert_eq!(out[0].title, "In English");
    }

    #[test]
    fn numeric_fragments_go_real_ones_stay() {
        assert_eq!(display_url("https://a.org/x#2#2#2"), "https://a.org/x");
        assert_eq!(display_url("https://a.org/x#1"), "https://a.org/x");
        assert_eq!(display_url("https://a.org/x#fix-3-configure"), "https://a.org/x#fix-3-configure");
        assert_eq!(display_url("https://a.org/x"), "https://a.org/x");
    }

    #[test]
    fn two_engines_interleave_and_a_shared_page_rises() {
        let a = [hit("A1", "https://a.org/1", "s"), hit("Shared", "https://www.shared.org/p/", "short"), hit("A3", "https://a.org/3", "s")];
        let b = [hit("B1", "https://b.org/1", "s"), hit("Shared again", "https://shared.org/p#2", "a longer snippet")];
        let out = merge("q", &[src(Engine::Serper, &a), src(Engine::DeepSeek, &b)], 10);
        let urls: Vec<&str> = out.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(urls[0], "https://www.shared.org/p/", "found twice, so it leads: {urls:?}");
        assert_eq!(out[0].engines, vec![Engine::Serper, Engine::DeepSeek]);
        assert_eq!(out[0].snippet, "a longer snippet", "the better snippet is kept");
        assert_eq!(out[0].title, "Shared", "the first engine's title is kept");
        assert_eq!(urls[1], "https://a.org/1", "ties go to the engine that comes first: {urls:?}");
        assert_eq!(urls[2], "https://b.org/1", "{urls:?}");
        assert_eq!(out.len(), 4);
    }

    #[test]
    fn one_engine_listing_a_page_twice_counts_once() {
        let a = [hit("A", "https://a.org/1", "s"), hit("A again", "https://a.org/1#3", "s")];
        let out = merge("q", &[src(Engine::Serper, &a)], 10);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].engines, vec![Engine::Serper]);
    }

    #[test]
    fn no_host_fills_the_list_unless_the_query_names_a_site() {
        let a: Vec<Hit> = (0..8).map(|i| hit("T", &format!("https://pnpm.io/{i}"), "s")).collect();
        let b = [hit("Other", "https://other.org/", "s")];
        let out = merge("q", &[src(Engine::Serper, &a), src(Engine::DeepSeek, &b)], 8);
        assert_eq!(out.iter().filter(|m| m.url.contains("pnpm.io")).count(), 3);
        assert_eq!(out.len(), 4);
        let out = merge("site:pnpm.io q", &[src(Engine::Serper, &a)], 8);
        assert_eq!(out.len(), 8);
    }

    #[test]
    fn the_limit_is_kept_however_many_engines_answered() {
        let a: Vec<Hit> = (0..20).map(|i| hit("A", &format!("https://a{i}.org/"), "s")).collect();
        let b: Vec<Hit> = (0..20).map(|i| hit("B", &format!("https://b{i}.org/"), "s")).collect();
        assert_eq!(merge("q", &[src(Engine::Serper, &a), src(Engine::DeepSeek, &b)], 8).len(), 8);
    }

    #[test]
    fn pages_in_another_script_go_when_the_query_is_not_in_it() {
        let a = [hit("错误码 | pnpm", "https://pnpm.io/zh/errors", "s"), hit("Error Codes", "https://pnpm.io/errors", "one 字 in English text is fine"), hit("x", "https://x.org/", "这是一段完全是中文的摘要")];
        let out = merge("pnpm errors", &[src(Engine::DeepSeek, &a)], 10);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].title, "Error Codes");
        assert_eq!(merge("错误码 pnpm", &[src(Engine::DeepSeek, &a)], 10).len(), 2, "a query in that script keeps them (and a translation is still one page)");
    }

    #[test]
    fn off_topic_engines_sink_but_stay_when_nothing_else_answered() {
        let junk = [hit("Junk", "https://junk.org/", "s")];
        let good = [hit("Good", "https://good.org/", "s")];
        let out = merge("q", &[Source { engine: Engine::Serper, hits: &junk, on_topic: false }, src(Engine::DeepSeek, &good)], 10);
        assert_eq!(out[0].title, "Good");
        assert_eq!(merge("q", &[Source { engine: Engine::Serper, hits: &junk, on_topic: false }], 10).len(), 1);
    }

    #[test]
    fn the_on_topic_check_catches_what_bing_serves_scripts() {
        let junk = [hit("Lessons Learned From Jesus", "https://jesusanswers.org/living", "Living a life of service")];
        assert!(!on_topic("reqwest ClientBuilder dns_resolver custom Resolve example", &junk));
        let good = [hit("ClientBuilder in reqwest - Rust", "https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html", "A ClientBuilder can be used to create a Client with custom configuration")];
        assert!(on_topic("reqwest ClientBuilder dns_resolver custom Resolve example", &good));
        let trailers = [hit("Bluewater Trailers", "https://bluewatertrailers.ca/", "Trailers in Strathroy"), hit("Cargo", "https://cargo.example/", "Cargo trailers")];
        assert!(!on_topic("cargo nextest leaky test tokio junit profile", &trailers), "one word of six is not enough");
        assert!(!on_topic("JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE AssignProcessToJobObject", &[hit("Job Bank", "https://www.jobbank.gc.ca/home", "Find a job")]));
        // A long question needs three of its words, not a quarter of thirty.
        let long = "my electron app with a react renderer and a rust daemon talking over a local websocket drops the connection whenever the laptop wakes from sleep";
        assert!(on_topic(long, &[hit("WebSocket Reconnection", "https://websocket.org/guides/reconnection/", "connection drops when the laptop sleeps")]));
        assert!(on_topic("zzqq", &[]), "nothing to judge");
        assert!(on_topic("错误码", &junk), "no word count in this script");
    }
}
