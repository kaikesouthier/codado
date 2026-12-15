//! Paid captcha solving: 2Captcha and CapMonster Cloud behind one interface (their APIs are both
//! the createTask / getTaskResult / getBalance JSON shape). Proxyless tasks only: the service gets
//! the page address, the site key, the challenge parameters and the browser's user agent, never
//! the user's cookies or IP. Off unless the user picked a service and gave it a key in Settings.
//!
//! Prices are each service's list price per solve (read 2026-12-13, docs/research/captcha-
//! services.md). The prompt quotes the most a solve can cost; 2Captcha reports the real cost of
//! each task, CapMonster does not (its list price is recorded).

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    TwoCaptcha,
    CapMonster,
}

pub const SERVICES: [Service; 2] = [Service::TwoCaptcha, Service::CapMonster];

impl Service {
    pub fn id(self) -> &'static str {
        match self {
            Service::TwoCaptcha => "2captcha",
            Service::CapMonster => "capmonster",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace([' ', '-', '_'], "").as_str() {
            "2captcha" | "twocaptcha" => Some(Service::TwoCaptcha),
            "capmonster" | "capmonstercloud" => Some(Service::CapMonster),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Service::TwoCaptcha => "2Captcha",
            Service::CapMonster => "CapMonster Cloud",
        }
    }

    /// The environment variable (and `.env` entry) holding its key.
    pub fn key_var(self) -> &'static str {
        match self {
            Service::TwoCaptcha => "TWOCAPTCHA_API_KEY",
            Service::CapMonster => "CAPMONSTER_API_KEY",
        }
    }

    pub fn key_url(self) -> &'static str {
        match self {
            Service::TwoCaptcha => "https://2captcha.com/enterpage",
            Service::CapMonster => "https://capmonster.cloud/en/",
        }
    }

    pub fn note(self) -> &'static str {
        match self {
            Service::TwoCaptcha => "reCAPTCHA v2/v3/Enterprise $1–2.99 and Turnstile $1.45 per 1,000; reports each task's cost.",
            Service::CapMonster => "reCAPTCHA v2 $0.60, v3 $0.90 and Turnstile $1.30 per 1,000.",
        }
    }

    fn default_base(self) -> &'static str {
        match self {
            Service::TwoCaptcha => "https://api.2captcha.com",
            Service::CapMonster => "https://api.capmonster.cloud",
        }
    }

    /// Seconds between result polls (2Captcha asks for at least 5, CapMonster for at least 2).
    fn poll_every(self) -> Duration {
        match self {
            Service::TwoCaptcha => Duration::from_secs(5),
            Service::CapMonster => Duration::from_secs(3),
        }
    }
}

/// What kind of challenge a task is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    RecaptchaV2 { invisible: bool, enterprise: bool },
    RecaptchaV3 { enterprise: bool },
    Turnstile,
    /// The Cloudflare "Just a moment" interstitial (a Turnstile in challenge mode). Reported and
    /// handed to the user; no service solves it.
    CloudflareChallenge,
    HCaptcha,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::RecaptchaV2 { enterprise: true, .. } => "reCAPTCHA Enterprise",
            Kind::RecaptchaV2 { invisible: true, .. } => "invisible reCAPTCHA v2",
            Kind::RecaptchaV2 { .. } => "reCAPTCHA v2",
            Kind::RecaptchaV3 { enterprise: true } => "reCAPTCHA v3 Enterprise",
            Kind::RecaptchaV3 { .. } => "reCAPTCHA v3",
            Kind::Turnstile => "Cloudflare Turnstile",
            Kind::CloudflareChallenge => "Cloudflare \"Just a moment\" check",
            Kind::HCaptcha => "hCaptcha",
        }
    }

    /// The `metadata.captcha.kind` value.
    pub fn id(self) -> &'static str {
        match self {
            Kind::RecaptchaV2 { .. } => "recaptcha_v2",
            Kind::RecaptchaV3 { .. } => "recaptcha_v3",
            Kind::Turnstile => "turnstile",
            Kind::CloudflareChallenge => "cloudflare_challenge",
            Kind::HCaptcha => "hcaptcha",
        }
    }
}

/// The most one solve of `kind` costs at `service`, in USD; `None` when codado sends no such task
/// to it (hCaptcha: no mainstream service; the Cloudflare check page: hand-off only).
pub fn max_price(service: Service, kind: Kind) -> Option<f64> {
    match (service, kind) {
        (_, Kind::HCaptcha | Kind::CloudflareChallenge) => None,
        (Service::TwoCaptcha, Kind::Turnstile) => Some(0.00145),
        (Service::TwoCaptcha, _) => Some(0.00299),
        (Service::CapMonster, Kind::RecaptchaV2 { enterprise: true, .. }) => Some(0.0010),
        (Service::CapMonster, Kind::RecaptchaV2 { .. }) => Some(0.0006),
        (Service::CapMonster, Kind::RecaptchaV3 { enterprise: true }) => Some(0.0015),
        (Service::CapMonster, Kind::RecaptchaV3 { .. }) => Some(0.0009),
        (Service::CapMonster, Kind::Turnstile) => Some(0.0013),
    }
}

/// Why `service` cannot solve `kind`, for the model.
pub fn unsupported(service: Service, kind: Kind) -> String {
    match kind {
        Kind::HCaptcha => "No mainstream solving service offers hCaptcha any more: use `captcha` with method \"handoff\" so the user solves it.".to_owned(),
        Kind::CloudflareChallenge => "codado sends the Cloudflare \"Just a moment\" page to no solving service: use `captcha` with method \"handoff\" so the user passes it (they press Take over in the page, or pop the window out of the app).".to_owned(),
        _ => format!("{} cannot solve a {}.", service.label(), kind.label()),
    }
}

/// One challenge to solve.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub kind: Kind,
    pub page_url: String,
    pub site_key: String,
    /// The browser's own user agent (sent with Turnstile tasks).
    pub user_agent: String,
    /// reCAPTCHA v3 / Turnstile `action`.
    pub action: Option<String>,
    /// reCAPTCHA Enterprise `s` value.
    pub enterprise_s: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Solved {
    pub token: String,
    /// What the solve cost: the service's own figure, else its list price.
    pub cost_usd: f64,
    /// Whether `cost_usd` came from the service.
    pub reported: bool,
}

/// A solve that failed: why, and whether the service had a task by then (one it may charge for).
#[derive(Clone, Debug, PartialEq)]
pub struct Failed {
    pub message: String,
    pub created: bool,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The page address a service is told: its origin and path, never its query or fragment (they
/// can carry tokens; the service checks the site key against the host).
pub fn page_address(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut u) => {
            u.set_query(None);
            u.set_fragment(None);
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.to_string()
        }
        Err(_) => String::new(),
    }
}

/// A service's key as the daemon set it (the search keys' pattern).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Key {
    Set(String),
    /// Removed in Settings, whatever the environment holds.
    Removed,
    /// Whatever the service's variable holds.
    #[default]
    FromEnv,
}

/// Keys and endpoints, shared by every session; the daemon updates the keys from Settings.
#[derive(Clone, Debug, Default)]
pub struct SolverRuntime(Arc<RwLock<Inner>>);

#[derive(Debug, Default)]
struct Inner {
    two_captcha: Key,
    capmonster: Key,
    /// Test endpoints instead of the services' own.
    bases: Vec<(Service, String)>,
    poll_override: Option<Duration>,
}

impl SolverRuntime {
    pub fn set_key(&self, service: Service, key: Key) {
        let mut g = self.0.write().unwrap_or_else(|e| e.into_inner());
        match service {
            Service::TwoCaptcha => g.two_captcha = key,
            Service::CapMonster => g.capmonster = key,
        }
    }

    /// The key in effect, if any.
    pub fn key(&self, service: Service) -> Option<String> {
        let g = self.0.read().unwrap_or_else(|e| e.into_inner());
        let k = match service {
            Service::TwoCaptcha => &g.two_captcha,
            Service::CapMonster => &g.capmonster,
        };
        match k {
            Key::Set(s) => Some(s.clone()).filter(|s| !s.trim().is_empty()),
            Key::Removed => None,
            Key::FromEnv => std::env::var(service.key_var()).ok().filter(|s| !s.trim().is_empty()),
        }
    }

    /// Tests: talk to `base` instead of the service, and poll every `poll`.
    pub fn with_endpoint(self, service: Service, base: impl Into<String>, poll: Duration) -> Self {
        {
            let mut g = self.0.write().unwrap_or_else(|e| e.into_inner());
            g.bases.retain(|(s, _)| *s != service);
            g.bases.push((service, base.into()));
            g.poll_override = Some(poll);
        }
        self
    }

    fn base(&self, service: Service) -> String {
        let g = self.0.read().unwrap_or_else(|e| e.into_inner());
        g.bases.iter().find(|(s, _)| *s == service).map_or_else(|| service.default_base().to_owned(), |(_, b)| b.trim_end_matches('/').to_owned())
    }

    fn poll(&self, service: Service) -> Duration {
        self.0.read().unwrap_or_else(|e| e.into_inner()).poll_override.unwrap_or_else(|| service.poll_every())
    }
}

/// The createTask body's `task` for `t` at `service`.
pub(crate) fn task_json(service: Service, t: &Task) -> Result<Value, String> {
    if max_price(service, t.kind).is_none() {
        return Err(unsupported(service, t.kind));
    }
    let mut task = match (service, t.kind) {
        (Service::TwoCaptcha, Kind::RecaptchaV2 { enterprise: true, invisible }) => {
            json!({"type": "RecaptchaV2EnterpriseTaskProxyless", "websiteURL": t.page_url, "websiteKey": t.site_key, "isInvisible": invisible})
        }
        (Service::TwoCaptcha, Kind::RecaptchaV2 { invisible, .. }) => {
            json!({"type": "RecaptchaV2TaskProxyless", "websiteURL": t.page_url, "websiteKey": t.site_key, "isInvisible": invisible})
        }
        (Service::TwoCaptcha, Kind::RecaptchaV3 { enterprise }) => json!({
            "type": "RecaptchaV3TaskProxyless", "websiteURL": t.page_url, "websiteKey": t.site_key,
            // 2Captcha requires one of 0.3, 0.7, 0.9; 0.3 is the cheap tier and what most sites accept.
            "minScore": 0.3, "isEnterprise": enterprise,
        }),
        (Service::TwoCaptcha, Kind::Turnstile) => json!({"type": "TurnstileTaskProxyless", "websiteURL": t.page_url, "websiteKey": t.site_key, "userAgent": t.user_agent}),
        (Service::CapMonster, Kind::RecaptchaV2 { enterprise: true, .. }) => json!({"type": "RecaptchaV2EnterpriseTask", "websiteURL": t.page_url, "websiteKey": t.site_key}),
        (Service::CapMonster, Kind::RecaptchaV2 { invisible, .. }) => {
            json!({"type": "RecaptchaV2Task", "websiteURL": t.page_url, "websiteKey": t.site_key, "isInvisible": invisible})
        }
        (Service::CapMonster, Kind::RecaptchaV3 { enterprise: true }) => json!({"type": "RecaptchaV3EnterpriseTask", "websiteURL": t.page_url, "websiteKey": t.site_key, "minScore": 0.3}),
        (Service::CapMonster, Kind::RecaptchaV3 { .. }) => json!({"type": "RecaptchaV3TaskProxyless", "websiteURL": t.page_url, "websiteKey": t.site_key, "minScore": 0.3}),
        (Service::CapMonster, Kind::Turnstile) => json!({"type": "TurnstileTask", "websiteURL": t.page_url, "websiteKey": t.site_key, "userAgent": t.user_agent}),
        (_, Kind::HCaptcha | Kind::CloudflareChallenge) => return Err(unsupported(service, t.kind)),
    };
    if let Some(a) = t.action.as_deref().filter(|a| !a.is_empty()) {
        let key = match (service, t.kind) {
            (_, Kind::RecaptchaV3 { .. }) | (Service::CapMonster, _) => "pageAction",
            (Service::TwoCaptcha, _) => "action",
        };
        task[key] = json!(a);
    }
    if let Some(s) = t.enterprise_s.as_deref().filter(|s| !s.is_empty()) {
        task["enterprisePayload"] = json!({"s": s});
    }
    Ok(task)
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().timeout(Duration::from_secs(30)).build().map_err(|e| format!("could not start the HTTP client: {e}"))
}

/// The service's error, if the reply is one. Never includes the key.
fn api_error(service: Service, v: &Value) -> Option<String> {
    let id = v.get("errorId").and_then(Value::as_i64).unwrap_or(0);
    if id == 0 {
        return None;
    }
    let code = v.get("errorCode").and_then(Value::as_str).unwrap_or("ERROR");
    let what = match code {
        "ERROR_KEY_DOES_NOT_EXIST" | "ERROR_KEY_DENIED_ACCESS" | "ERROR_WRONG_USER_KEY" => "the API key is wrong (Settings › Browser)".to_owned(),
        "ERROR_ZERO_BALANCE" => "the account has no balance left: top it up on the service's site".to_owned(),
        "ERROR_CAPTCHA_UNSOLVABLE" => "the service could not solve it".to_owned(),
        "ERROR_NO_SLOT_AVAILABLE" | "ERROR_TOO_MUCH_REQUESTS" => "the service is busy; try again in a minute".to_owned(),
        "ERROR_RECAPTCHA_INVALID_SITEKEY" | "ERROR_RECAPTCHA_INVALID_DOMAIN" => "the service says the site key does not belong to this page".to_owned(),
        _ => {
            let desc = v.get("errorDescription").and_then(Value::as_str).unwrap_or("");
            format!("{code}{}{}", if desc.is_empty() { "" } else { ": " }, super::args::short(desc, 160))
        }
    };
    Some(format!("{}: {what}", service.label()))
}

async fn post(c: &reqwest::Client, url: &str, body: &Value, cancel: &CancellationToken) -> Result<Value, String> {
    let send = c.post(url).json(body).send();
    let resp = tokio::select! {
        r = send => r.map_err(|e| format!("could not reach the solving service: {}", without_url(&e)))?,
        _ = cancel.cancelled() => return Err("cancelled".into()),
    };
    let status = resp.status();
    let text = resp.text().await.map_err(|e| format!("could not read the solving service's answer: {}", without_url(&e)))?;
    serde_json::from_str(&text).map_err(|_| format!("the solving service answered HTTP {status} with something that is not JSON"))
}

fn without_url(e: &reqwest::Error) -> String {
    // reqwest errors carry the URL; the key is in the body, not the URL, but keep messages short.
    let s = e.to_string();
    s.split(" for url").next().unwrap_or(&s).to_owned()
}

/// Solves `task` at `service`. Returns once the token is there, or with the service's reason.
pub async fn solve(rt: &SolverRuntime, service: Service, task: &Task, cancel: &CancellationToken) -> Result<Solved, Failed> {
    let before = |message: String| Failed { message, created: false };
    let key = rt.key(service).ok_or_else(|| before(format!("no {} key is set (Settings › Browser › Captcha solving)", service.label())))?;
    let task_body = task_json(service, task).map_err(before)?;
    let base = rt.base(service);
    let c = client().map_err(before)?;
    // A request that went out may have made a task even when its answer did not come back.
    let created = post(&c, &format!("{base}/createTask"), &json!({"clientKey": key, "task": task_body}), cancel).await.map_err(|message| Failed { message, created: true })?;
    if let Some(e) = api_error(service, &created) {
        return Err(before(e));
    }
    let id = created.get("taskId").cloned().filter(|v| !v.is_null()).ok_or_else(|| before(format!("{}: no task id in the answer", service.label())))?;
    let after = |message: String| Failed { message, created: true };
    let result = poll_result(&c, &base, &key, &id, rt.poll(service), service, task, cancel).await;
    result.map_err(after)
}

#[allow(clippy::too_many_arguments)]
async fn poll_result(c: &reqwest::Client, base: &str, key: &str, id: &Value, every: Duration, service: Service, task: &Task, cancel: &CancellationToken) -> Result<Solved, String> {
    // At most 120 polls (CapMonster locks accounts that ask more) and three minutes.
    let max_polls = (Duration::from_secs(180).as_millis() / every.as_millis().max(1)).clamp(1, 120) as usize;
    for _ in 0..max_polls {
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            _ = cancel.cancelled() => return Err("cancelled".into()),
        }
        let r = post(c, &format!("{base}/getTaskResult"), &json!({"clientKey": key, "taskId": id}), cancel).await?;
        if r.get("errorCode").and_then(Value::as_str) == Some("CAPTCHA_NOT_READY") {
            continue;
        }
        if let Some(e) = api_error(service, &r) {
            return Err(e);
        }
        if r.get("status").and_then(Value::as_str) != Some("ready") {
            continue;
        }
        let sol = r.get("solution").cloned().unwrap_or(Value::Null);
        let token = ["gRecaptchaResponse", "token"].iter().find_map(|k| sol.get(*k).and_then(Value::as_str)).unwrap_or("").to_owned();
        if token.is_empty() {
            return Err(format!("{}: the answer had no token", service.label()));
        }
        let reported = r.get("cost").and_then(|c| c.as_f64().or_else(|| c.as_str().and_then(|s| s.parse().ok())));
        let list = max_price(service, task.kind).unwrap_or(0.0);
        return Ok(Solved { token, cost_usd: reported.unwrap_or(list), reported: reported.is_some() });
    }
    Err(format!("{}: no answer within three minutes", service.label()))
}

/// The account balance in USD (Settings' "Test" button).
pub async fn balance(rt: &SolverRuntime, service: Service, key_override: Option<&str>) -> Result<f64, String> {
    let key = match key_override {
        Some(k) => k.to_owned(),
        None => rt.key(service).ok_or_else(|| format!("no {} key is set", service.label()))?,
    };
    let c = client()?;
    let r = post(&c, &format!("{}/getBalance", rt.base(service)), &json!({"clientKey": key}), &CancellationToken::new()).await?;
    if let Some(e) = api_error(service, &r) {
        return Err(e);
    }
    r.get("balance").and_then(Value::as_f64).ok_or_else(|| format!("{}: no balance in the answer", service.label()))
}

/// What was spent on solving, per UTC day, in `<data>/browser/spend.json`.
#[derive(Clone, Debug)]
pub struct Spend {
    path: PathBuf,
}

static SPEND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Today's date (UTC) as `YYYY-MM-DD`.
pub(crate) fn utc_day(now: std::time::SystemTime) -> String {
    let days = now.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86_400) as i64;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

impl Spend {
    pub fn new(data_dir: &Path) -> Self {
        Self { path: data_dir.join("browser").join("spend.json") }
    }

    /// USD spent today (UTC).
    pub fn today(&self) -> f64 {
        let today = utc_day(std::time::SystemTime::now());
        std::fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .filter(|v| v.get("day").and_then(Value::as_str) == Some(today.as_str()))
            .and_then(|v| v.get("usd").and_then(Value::as_f64))
            .unwrap_or(0.0)
    }

    pub fn add(&self, usd: f64) {
        let _g = SPEND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.write(self.today() + usd.max(0.0));
    }

    /// Sets aside `usd` of today's `cap` for a solve about to be paid for, or says what is spent
    /// already when that would pass the cap. Checked and counted under one lock, so two sessions
    /// solving at once cannot both pass the cap.
    pub fn reserve(&self, usd: f64, cap: f64) -> Result<(), f64> {
        let _g = SPEND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let spent = self.today();
        if spent + usd > cap + 1e-9 {
            return Err(spent);
        }
        self.write(spent + usd.max(0.0));
        Ok(())
    }

    /// Replaces a reservation of `reserved` by what the solve cost (`0` for one the service never
    /// got).
    pub fn settle(&self, reserved: f64, cost: f64) {
        let _g = SPEND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.write((self.today() - reserved.max(0.0)).max(0.0) + cost.max(0.0));
    }

    /// Writes today's total: to a file beside it first, then moved over it, so a crash leaves the
    /// old total or the new one, never half a file.
    fn write(&self, total: f64) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let body = json!({"day": utc_day(std::time::SystemTime::now()), "usd": (total * 1e6).round() / 1e6});
        let tmp = self.path.with_extension(format!("json.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, body.to_string()).is_ok() && std::fs::rename(&tmp, &self.path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(kind: Kind) -> Task {
        Task {
            kind,
            page_url: "https://a.test/signup".into(),
            site_key: "0x4AAAAAAA".into(),
            user_agent: "Mozilla/5.0 Chrome/159".into(),
            action: Some("login".into()),
            enterprise_s: None,
        }
    }

    #[test]
    fn task_shapes_per_service() {
        let t = task_json(Service::TwoCaptcha, &task(Kind::Turnstile)).unwrap();
        assert_eq!(t["type"], "TurnstileTaskProxyless");
        assert_eq!((t["action"].as_str(), t["userAgent"].as_str()), (Some("login"), Some("Mozilla/5.0 Chrome/159")));
        let t = task_json(Service::CapMonster, &task(Kind::Turnstile)).unwrap();
        assert_eq!((t["type"].as_str(), t["pageAction"].as_str(), t["userAgent"].as_str()), (Some("TurnstileTask"), Some("login"), Some("Mozilla/5.0 Chrome/159")));
        assert!(t.get("proxyType").is_none() && t.get("cloudflareTaskType").is_none(), "never a proxy, never the check page: {t}");
        let t = task_json(Service::TwoCaptcha, &task(Kind::RecaptchaV3 { enterprise: false })).unwrap();
        assert_eq!((t["minScore"].as_f64(), t["pageAction"].as_str()), (Some(0.3), Some("login")));
        let t = task_json(Service::CapMonster, &task(Kind::RecaptchaV2 { invisible: true, enterprise: false })).unwrap();
        assert_eq!((t["type"].as_str(), t["isInvisible"].as_bool()), (Some("RecaptchaV2Task"), Some(true)));
        assert!(t.get("userAgent").is_none(), "the user agent only on Turnstile tasks");
        // The Cloudflare check page goes to no service: it is the user's (a hand-off).
        for service in SERVICES {
            assert_eq!(max_price(service, Kind::CloudflareChallenge), None);
            assert!(task_json(service, &task(Kind::CloudflareChallenge)).unwrap_err().contains("handoff"));
        }
        assert!(task_json(Service::CapMonster, &task(Kind::HCaptcha)).unwrap_err().contains("handoff"));
        assert_eq!(max_price(Service::CapMonster, Kind::RecaptchaV2 { invisible: false, enterprise: false }), Some(0.0006));
        assert_eq!(Service::parse("CapMonster Cloud"), Some(Service::CapMonster));
        assert_eq!(Service::parse("2Captcha"), Some(Service::TwoCaptcha));
    }

    #[test]
    fn errors_never_show_the_key() {
        let e = api_error(Service::CapMonster, &json!({"errorId": 1, "errorCode": "ERROR_ZERO_BALANCE"})).unwrap();
        assert!(e.contains("no balance"));
        assert_eq!(api_error(Service::TwoCaptcha, &json!({"errorId": 0, "taskId": 1})), None);
    }

    #[test]
    fn days_and_spend() {
        assert_eq!(utc_day(std::time::UNIX_EPOCH), "1970-01-01");
        assert_eq!(utc_day(std::time::UNIX_EPOCH + Duration::from_secs(1_765_670_400)), "2025-12-14");
        let dir = tempfile::tempdir().unwrap();
        let s = Spend::new(dir.path());
        assert_eq!(s.today(), 0.0);
        s.add(0.0013);
        s.add(0.00299);
        assert!((s.today() - 0.00429).abs() < 1e-9);
        // Reservations: checked and counted at once; a cap that would be passed refuses.
        assert_eq!(s.reserve(0.003, 0.01), Ok(()));
        assert!((s.today() - 0.00729).abs() < 1e-9);
        assert!(s.reserve(0.003, 0.01).is_err_and(|spent| (spent - 0.00729).abs() < 1e-9));
        s.settle(0.003, 0.00145);
        assert!((s.today() - 0.00574).abs() < 1e-9, "the solve's own cost replaces the reservation");
        s.settle(0.0, 0.0);
        assert!(std::fs::read_dir(dir.path().join("browser")).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")), "no temporary file is left");
        // Many at once: never past the cap.
        let cap = s.today() + 0.01;
        let ok = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..8).map(|_| sc.spawn(|| Spend::new(dir.path()).reserve(0.003, cap).is_ok())).collect();
            hs.into_iter().map(|h| h.join().unwrap()).filter(|ok| *ok).count()
        });
        assert_eq!(ok, 3, "0.01 holds three reservations of 0.003");
        assert!(s.today() <= cap + 1e-9);
        assert_eq!(page_address("https://a.test/cb/x?code=1&token=2#frag"), "https://a.test/cb/x");
        assert_eq!(page_address("https://u:p@a.test:8443/"), "https://a.test:8443/");
    }

    #[test]
    fn keys() {
        let rt = SolverRuntime::default();
        rt.set_key(Service::TwoCaptcha, Key::Set("abc".into()));
        assert_eq!(rt.key(Service::TwoCaptcha).as_deref(), Some("abc"));
        rt.set_key(Service::TwoCaptcha, Key::Removed);
        assert_eq!(rt.key(Service::TwoCaptcha), None);
    }
}
