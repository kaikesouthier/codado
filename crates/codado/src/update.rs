//! `codado update [--check] [--json]`: is a newer codado released? (docs/UPDATES_PLAN.md)
//!
//! One GET of GitHub's `releases/latest` for the public repository (drafts and pre-releases never
//! show there), or of `CODADO_UPDATE_URL` (a mirror, or the tests' local fake server), compared
//! with this binary's version. It installs nothing: the desktop app downloads, verifies and
//! installs a release on the user's click, and hands the daemon over itself. The request carries a
//! `codado/<version>` User-Agent and nothing else about the user.

use crate::cli::UpdateArgs;
use anyhow::{Context, bail};
use reqwest::Url;
use serde::Deserialize;
use std::cmp::Ordering;
use std::process::ExitCode;
use std::time::Duration;

/// Where releases are listed (the newest published one).
pub const DEFAULT_URL: &str = "https://api.github.com/repos/kaikesouthier/codado/releases/latest";
/// Where release pages are: `releases/tag/<tag>` below it.
const RELEASES_PAGE: &str = "https://github.com/kaikesouthier/codado/";
/// Replaces [`DEFAULT_URL`] (tests, mirrors). `http://` only for loopback hosts.
pub const URL_ENV: &str = "CODADO_UPDATE_URL";
/// A release's JSON is a few KB (notes included); anything this big is not one.
const MAX_BODY: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

pub async fn run(args: &UpdateArgs) -> anyhow::Result<ExitCode> {
    let url = feed_url(std::env::var(URL_ENV).ok().as_deref())?;
    let release = fetch_latest(&url).await?;
    let current = codado_core::VERSION;
    let report = Report::new(current, &release)?;
    if args.json {
        println!("{}", report.json());
    } else {
        println!("{}", report.text());
    }
    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------------------------
// The address

/// The release address to ask: `override_` (from [`URL_ENV`]) when set, else [`DEFAULT_URL`].
pub fn feed_url(override_: Option<&str>) -> anyhow::Result<Url> {
    let raw = override_.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(DEFAULT_URL);
    let url = Url::parse(raw).with_context(|| format!("{URL_ENV} is not a URL: {raw}"))?;
    check_allowed(&url)?;
    Ok(url)
}

/// `https://`, or `http://` to this computer (a test server); nothing else is ever asked.
pub fn check_allowed(url: &Url) -> anyhow::Result<()> {
    match url.scheme() {
        "https" => Ok(()),
        "http" if is_loopback(url) => Ok(()),
        "http" => bail!("refusing {url}: releases are only fetched over https (http only from this computer)"),
        other => bail!("refusing {url}: unsupported scheme {other}"),
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

// ---------------------------------------------------------------------------------------------
// The release

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub tag: String,
    /// The release page on GitHub, built from the tag (never the feed's `html_url`, which a
    /// changed feed could point anywhere).
    pub page: Option<Url>,
    /// `YYYY-MM-DD` of `published_at`, when it says.
    pub published: Option<String>,
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub size: Option<u64>,
    pub url: Option<Url>,
}

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    browser_download_url: Option<String>,
}

/// A GitHub release object (`GET /repos/{owner}/{repo}/releases/latest`).
pub fn parse_release(json: &str) -> anyhow::Result<Release> {
    let raw: RawRelease = serde_json::from_str(json).context("the release list answered something that is not a release")?;
    if raw.draft || raw.prerelease {
        bail!("the release list named a draft or pre-release ({})", raw.tag_name);
    }
    let version = Version::parse(&raw.tag_name).with_context(|| format!("the latest release's tag is not a version: {:?}", raw.tag_name))?;
    let allowed = |s: &str| Url::parse(s).ok().filter(|u| check_allowed(u).is_ok());
    let published = raw.published_at.as_deref().and_then(|t| {
        let day = t.get(..10)?;
        let ok = day.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
        ok.then(|| day.to_owned())
    });
    let page = Url::parse(RELEASES_PAGE).and_then(|base| base.join(&format!("releases/tag/{}", raw.tag_name))).ok();
    Ok(Release {
        version,
        tag: raw.tag_name,
        page,
        published,
        assets: raw
            .assets
            .into_iter()
            .map(|a| Asset { url: a.browser_download_url.as_deref().and_then(allowed), name: a.name, size: a.size })
            .collect(),
    })
}

/// GET `url` (redirects only to allowed addresses, a size cap, no proxy for loopback).
pub async fn fetch_latest(url: &Url) -> anyhow::Result<Release> {
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("codado/{}", codado_core::VERSION))
        .timeout(TIMEOUT)
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if check_allowed(attempt.url()).is_err() {
                attempt.error("redirected to a non-https address")
            } else {
                attempt.follow()
            }
        }));
    if is_loopback(url) {
        builder = builder.no_proxy();
    }
    let client = builder.build().context("cannot set up the HTTP client")?;
    let mut res = client
        .get(url.clone())
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .with_context(|| format!("cannot reach {}", origin(url)))?;
    let status = res.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        bail!("no codado release is published at {} yet", origin(url));
    }
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        bail!("{} refused the check (HTTP {}; GitHub allows 60 checks an hour per address): try again later", origin(url), status.as_u16());
    }
    if !status.is_success() {
        bail!("{} answered HTTP {}", origin(url), status.as_u16());
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.context("reading the release list")? {
        if body.len() + chunk.len() > MAX_BODY {
            bail!("the release list from {} is too large", origin(url));
        }
        body.extend_from_slice(&chunk);
    }
    parse_release(&String::from_utf8_lossy(&body))
}

/// `https://api.github.com` from a URL, for messages (never a path or query).
fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

// ---------------------------------------------------------------------------------------------
// Versions

/// A semantic version (`MAJOR.MINOR.PATCH[-PRE][+BUILD]`, a leading `v` allowed), ordered by
/// semver's precedence rules: a pre-release sorts before its release, build metadata is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let core_pre = s.split('+').next()?;
        let (core, pre) = match core_pre.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (core_pre, None),
        };
        let mut nums = core.split('.');
        let num = |p: Option<&str>| -> Option<u64> {
            let p = p?;
            (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && (p == "0" || !p.starts_with('0'))).then(|| p.parse().ok())?
        };
        let (major, minor, patch) = (num(nums.next())?, num(nums.next())?, num(nums.next())?);
        if nums.next().is_some() {
            return None;
        }
        let pre = match pre {
            Some(p) => {
                let ids: Vec<String> = p.split('.').map(str::to_owned).collect();
                if ids.iter().any(|i| i.is_empty() || !i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')) {
                    return None;
                }
                ids
            }
            None => Vec::new(),
        };
        Some(Version { major, minor, patch, pre })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)).then_with(|| {
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(&other.pre) {
                        let ord = match (a.parse::<u64>(), b.parse::<u64>()) {
                            (Ok(x), Ok(y)) => x.cmp(&y),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => a.cmp(b),
                        };
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// ---------------------------------------------------------------------------------------------
// The answer

pub struct Report<'a> {
    current: Version,
    release: &'a Release,
}

impl<'a> Report<'a> {
    pub fn new(current: &str, release: &'a Release) -> anyhow::Result<Report<'a>> {
        let current = Version::parse(current).with_context(|| format!("this codado's own version is not a version: {current}"))?;
        Ok(Report { current, release })
    }

    pub fn update_available(&self) -> bool {
        self.release.version > self.current
    }

    pub fn text(&self) -> String {
        let latest = &self.release.version;
        let when = self.release.published.as_deref().map(|d| format!(", released {d}")).unwrap_or_default();
        let page = self.release.page.as_ref().map(|u| format!("\n  {u}")).unwrap_or_default();
        match latest.cmp(&self.current) {
            Ordering::Greater => format!(
                "codado {latest} is available (this is {}){when}{page}\n  The desktop app installs it: Settings › Daemon & about › Updates, or the file for this computer is on the release page.",
                self.current
            ),
            Ordering::Equal => format!("codado {} is up to date (the latest release{when})", self.current),
            Ordering::Less => format!("codado {} is newer than the latest release, {latest}{when}", self.current),
        }
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "current": self.current.to_string(),
            "latest": self.release.version.to_string(),
            "tag": self.release.tag,
            "update_available": self.update_available(),
            "url": self.release.page.as_ref().map(Url::as_str),
            "published_at": self.release.published,
            "assets": self.release.assets.iter().map(|a| serde_json::json!({
                "name": a.name,
                "size": a.size,
                "url": a.url.as_ref().map(Url::as_str),
            })).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap_or_else(|| panic!("{s} parses"))
    }

    #[test]
    fn versions_parse_and_order_like_semver() {
        assert_eq!(v("v0.5.1"), Version { major: 0, minor: 5, patch: 1, pre: vec![] });
        assert_eq!(v("1.2.3-rc.1+build.5").pre, vec!["rc", "1"]);
        for bad in ["", "1.2", "1.2.3.4", "01.2.3", "1.2.x", "1.2.3-", "1.2.3-a..b", "v", "1.2.3-ä"] {
            assert!(Version::parse(bad).is_none(), "{bad:?} must not parse");
        }
        // semver.org §11, in ascending order.
        let order = ["1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2", "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0", "1.0.1", "1.1.0", "2.0.0", "10.0.0"];
        for pair in order.windows(2) {
            assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
        }
        assert_eq!(v("1.0.0+a").cmp(&v("v1.0.0+b")), Ordering::Equal, "build metadata does not count");
        assert!(v("0.10.0") > v("0.9.9"), "numeric, not lexical");
        assert_eq!(v("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
    }

    const RELEASE: &str = r#"{
        "tag_name": "v0.6.0", "name": "codado 0.6.0", "draft": false, "prerelease": false,
        "html_url": "https://github.com/kaikesouthier/codado/releases/tag/v0.6.0",
        "published_at": "2026-12-14T10:00:00Z", "body": "notes",
        "assets": [
            {"name": "codado-0.6.0-win-x64.exe", "size": 104857600, "browser_download_url": "https://github.com/kaikesouthier/codado/releases/download/v0.6.0/codado-0.6.0-win-x64.exe"},
            {"name": "SHA256SUMS.txt", "size": 300, "browser_download_url": "http://evil.example/SHA256SUMS.txt"}
        ]
    }"#;

    #[test]
    fn a_github_release_parses() {
        let r = parse_release(RELEASE).unwrap();
        assert_eq!(r.version, v("0.6.0"));
        assert_eq!(r.published.as_deref(), Some("2026-12-14"));
        assert_eq!(r.page.as_ref().map(Url::as_str), Some("https://github.com/kaikesouthier/codado/releases/tag/v0.6.0"));
        assert_eq!(r.assets.len(), 2);
        assert_eq!(r.assets[0].size, Some(104_857_600));
        assert!(r.assets[0].url.is_some());
        assert!(r.assets[1].url.is_none(), "a plain-http address off this computer is dropped");
        assert!(parse_release(r#"{"tag_name":"v0.6.0","draft":true}"#).is_err());
        assert!(parse_release(r#"{"tag_name":"v0.6.0","prerelease":true}"#).is_err());
        assert!(parse_release(r#"{"tag_name":"nightly"}"#).is_err());
        assert!(parse_release("<html>").is_err());
        let bare = parse_release(r#"{"tag_name":"0.6.0","published_at":"yesterday"}"#).unwrap();
        assert_eq!((bare.published, bare.assets.len()), (None, 0));
        assert_eq!(bare.page.as_ref().map(Url::as_str), Some("https://github.com/kaikesouthier/codado/releases/tag/0.6.0"), "built from the tag");
    }

    #[test]
    fn only_https_or_loopback_http_is_asked() {
        assert_eq!(feed_url(None).unwrap().as_str(), DEFAULT_URL);
        assert_eq!(feed_url(Some("  ")).unwrap().as_str(), DEFAULT_URL);
        for ok in ["https://mirror.example/latest", "http://127.0.0.1:8080/latest", "http://localhost/x", "http://[::1]:9/x"] {
            assert!(feed_url(Some(ok)).is_ok(), "{ok}");
        }
        for bad in ["http://example.com/latest", "http://10.0.0.1/x", "file:///etc/passwd", "ftp://x/y", "not a url"] {
            assert!(feed_url(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_report_says_what_to_do() {
        let r = parse_release(RELEASE).unwrap();
        let older = Report::new("0.5.1", &r).unwrap();
        assert!(older.update_available());
        let t = older.text();
        assert!(t.starts_with("codado 0.6.0 is available (this is 0.5.1), released 2026-12-14"), "{t}");
        assert!(t.contains("releases/tag/v0.6.0") && t.contains("Settings › Daemon & about › Updates"), "{t}");
        let j = older.json();
        assert_eq!(j["update_available"], true);
        assert_eq!(j["current"], "0.5.1");
        assert_eq!(j["latest"], "0.6.0");
        assert_eq!(j["assets"][0]["name"], "codado-0.6.0-win-x64.exe");
        assert_eq!(j["assets"][1]["url"], serde_json::Value::Null);

        let same = Report::new("0.6.0", &r).unwrap();
        assert!(!same.update_available());
        assert_eq!(same.text(), "codado 0.6.0 is up to date (the latest release, released 2026-12-14)");
        let newer = Report::new("0.7.0-dev", &r).unwrap();
        assert!(!newer.update_available());
        assert!(newer.text().starts_with("codado 0.7.0-dev is newer than the latest release, 0.6.0"));
        assert!(Report::new("0.6.0-rc.2", &r).unwrap().update_available(), "a pre-release is older than its release");
    }
}
