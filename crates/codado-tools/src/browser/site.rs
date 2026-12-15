//! Where the browser may go, and what a "site" is for the permission layer.
//!
//! A site is the registrable domain of a page's host (`github.com` for `gist.github.com`,
//! `example.co.uk` for `www.example.co.uk`, by the Public Suffix List), so one approval covers a
//! service's subdomains but never a neighbour on a shared suffix (`a.github.io` is not
//! `b.github.io`). Addresses on this machine are sites of their own per port (`localhost:5173`),
//! as are IP addresses.
//!
//! Navigations go only to `http` and `https` (and `about:blank`): never `file:`, `chrome:`,
//! `javascript:` or `data:`. Link-local and cloud-metadata addresses are refused always, codado's
//! own daemon port too; private-network addresses only when `[webfetch] allow_private_hosts` lists
//! them; this machine (`localhost`, `127.0.0.1`, `[::1]`) is allowed, so the agent can test a local
//! web app. Names are judged as written (the browser resolves them itself).

use crate::netguard::{HostAllow, hard_blocked, is_public_ip};
use std::net::IpAddr;
use url::{Host, Url};

#[derive(Clone, Debug, Default)]
pub(crate) struct UrlPolicy {
    pub allow: HostAllow,
    /// The daemon's own port on this machine, never opened.
    pub daemon_port: Option<u16>,
}

fn is_loopback_name(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    h == "localhost" || h.ends_with(".localhost")
}

fn is_metadata_name(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(h.as_str(), "metadata" | "metadata.google.internal" | "metadata.goog" | "instance-data" | "instance-data.ec2.internal")
}

fn refusal(shown: &str) -> String {
    format!("Error: the browser does not open {shown}: link-local, cloud-metadata and private-network addresses are blocked (a private address the user listed under [webfetch] allow_private_hosts is allowed).")
}

/// Why the browser must not open `raw`, if so.
fn verdict(raw: &str, policy: &UrlPolicy) -> Result<(), String> {
    let url = Url::parse(raw.trim()).map_err(|e| format!("Error: `{}` is not a valid address ({e}).", super::args::short(raw, 100)))?;
    if url.as_str() == "about:blank" {
        return Ok(());
    }
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(format!("Error: the browser only opens http and https addresses, not `{other}:`.")),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Error: addresses with a user name or password in them are not opened (they leak into logs and servers); use the page's sign-in form.".into());
    }
    let port = url.port_or_known_default();
    match url.host() {
        None => Err("Error: the address has no host.".into()),
        Some(Host::Domain(name)) => {
            if is_metadata_name(name) {
                return Err(refusal(name));
            }
            if is_loopback_name(name) {
                return check_own_port(port, policy, name);
            }
            Ok(())
        }
        Some(Host::Ipv4(ip)) => check_ip(IpAddr::V4(ip), port, policy, &ip.to_string()),
        Some(Host::Ipv6(ip)) => check_ip(IpAddr::V6(ip), port, policy, &format!("[{ip}]")),
    }
}

fn check_own_port(port: Option<u16>, policy: &UrlPolicy, shown: &str) -> Result<(), String> {
    if port.is_some() && port == policy.daemon_port {
        return Err(format!("Error: {shown}:{} is codado's own address; the browser never opens it.", port.unwrap_or_default()));
    }
    Ok(())
}

fn check_ip(ip: IpAddr, port: Option<u16>, policy: &UrlPolicy, shown: &str) -> Result<(), String> {
    if hard_blocked(ip) {
        return Err(refusal(shown));
    }
    if ip.is_loopback() {
        return check_own_port(port, policy, shown);
    }
    if is_public_ip(ip) || policy.allow.allows_ip(ip) {
        return Ok(());
    }
    Err(refusal(shown))
}

/// The URL as the browser will be told to open it, or why not.
pub(crate) fn checked(raw: &str, policy: &UrlPolicy) -> Result<Url, String> {
    verdict(raw, policy)?;
    Url::parse(raw.trim()).map_err(|e| format!("Error: not a valid address ({e})."))
}

/// Whether a part of a page (an image, a script, a request its scripts make) may be fetched:
/// `http` and `https` addresses by the rules pages are held to; anything else (`data:`, `blob:`)
/// is the page's own.
pub(crate) fn subresource_checked(raw: &str, policy: &UrlPolicy) -> Result<(), String> {
    match Url::parse(raw.trim()) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => verdict(raw, policy),
        _ => Ok(()),
    }
}

/// Whether a document that came from `ip` (what its host name resolved to, as the browser
/// reports it) may stay. A name that resolved to a link-local or cloud-metadata address never; to
/// a private-network address only when the user listed the name or the address under `[webfetch]
/// allow_private_hosts` (a proxy on a private address too); to this machine, never on codado's
/// own port. Addresses written as IP addresses were judged before the request.
pub(crate) fn remote_checked(raw: &str, ip: &str, port: Option<u16>, policy: &UrlPolicy) -> Result<(), String> {
    let Ok(url) = Url::parse(raw.trim()) else { return Ok(()) };
    let Some(Host::Domain(name)) = url.host() else { return Ok(()) };
    let Ok(ip) = ip.trim().trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() else { return Ok(()) };
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    };
    let shown = format!("{name} (it resolved to {ip})");
    if hard_blocked(ip) {
        return Err(refusal(&shown));
    }
    if ip.is_loopback() {
        return check_own_port(port, policy, &shown);
    }
    if is_public_ip(ip) || policy.allow.allows_ip(ip) || policy.allow.allows_name(name) {
        return Ok(());
    }
    Err(refusal(&shown))
}

/// Whether `raw` (a page address or an origin) is a local development page: this machine
/// (`localhost` and its subdomains, `127.0.0.0/8`, `[::1]`) or a private host the user listed under
/// `[webfetch] allow_private_hosts`. Only there do scripts run (`evaluate`) and the console record
/// by itself.
pub(crate) fn is_dev(raw: &str, policy: &UrlPolicy) -> bool {
    let Ok(url) = Url::parse(raw.trim()) else { return false };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(Host::Domain(name)) => is_loopback_name(name) || policy.allow.allows_name(name),
        Some(Host::Ipv4(ip)) => ip.is_loopback() || (!is_public_ip(IpAddr::V4(ip)) && policy.allow.allows_ip(IpAddr::V4(ip))),
        Some(Host::Ipv6(ip)) => ip.is_loopback() || (!is_public_ip(IpAddr::V6(ip)) && policy.allow.allows_ip(IpAddr::V6(ip))),
        None => false,
    }
}

/// The site of a page address: its registrable domain, or `host:port` for this machine and IP
/// addresses. `None` for `about:blank` and other addresses without a host.
pub fn site_of(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    let port = url.port_or_known_default();
    let with_port = |h: &str| match (url.port(), port) {
        (Some(p), _) => format!("{h}:{p}"),
        _ => h.to_owned(),
    };
    match url.host()? {
        Host::Ipv4(ip) => Some(with_port(&ip.to_string())),
        Host::Ipv6(ip) => Some(with_port(&format!("[{ip}]"))),
        Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            if is_loopback_name(&name) {
                return Some(with_port("localhost"));
            }
            Some(registrable(&name))
        }
    }
}

/// The registrable domain of a host name (itself when it has none: `intranet`, a bare suffix).
pub(crate) fn registrable(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    psl::domain_str(&host).map_or(host.clone(), str::to_owned)
}

/// A site as the user typed it in Settings (`github.com`, `https://www.github.com/login`,
/// `localhost:3000`) in the form `site_of` gives.
pub fn normalize_site(input: &str) -> Option<String> {
    let t = input.trim();
    if t.is_empty() {
        return None;
    }
    let url = if t.contains("://") { t.to_owned() } else { format!("https://{t}") };
    site_of(&url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> UrlPolicy {
        UrlPolicy { allow: HostAllow::from_config(&["10.0.0.5".to_owned()]), daemon_port: Some(49152) }
    }

    #[test]
    fn sites_are_registrable_domains() {
        assert_eq!(site_of("https://gist.github.com/x").as_deref(), Some("github.com"));
        assert_eq!(site_of("https://www.example.co.uk/a?b").as_deref(), Some("example.co.uk"));
        assert_eq!(site_of("https://a.github.io/").as_deref(), Some("a.github.io"));
        assert_eq!(site_of("http://localhost:5173/").as_deref(), Some("localhost:5173"));
        assert_eq!(site_of("http://app.localhost:3000/").as_deref(), Some("localhost:3000"));
        assert_eq!(site_of("http://127.0.0.1:8080/").as_deref(), Some("127.0.0.1:8080"));
        assert_eq!(site_of("https://93.184.215.14/").as_deref(), Some("93.184.215.14"));
        assert_eq!(site_of("about:blank"), None);
        assert_eq!(normalize_site("https://www.GitHub.com/login").as_deref(), Some("github.com"));
        assert_eq!(normalize_site("accounts.google.com").as_deref(), Some("google.com"));
        assert_eq!(normalize_site(" "), None);
    }

    #[test]
    fn what_the_browser_may_open() {
        let p = policy();
        assert!(checked("https://github.com/login", &p).is_ok());
        assert!(checked("http://localhost:5173", &p).is_ok());
        assert!(checked("http://127.0.0.1:8080/x", &p).is_ok());
        assert!(checked("about:blank", &p).is_ok());
        assert!(checked("http://10.0.0.5/", &p).is_ok(), "listed by the user");
        for bad in [
            "file:///C:/Windows/win.ini",
            "chrome://settings",
            "javascript:alert(1)",
            "data:text/html,hi",
            "http://169.254.169.254/latest/meta-data",
            "http://metadata.google.internal/",
            "http://192.168.1.1/",
            "http://localhost:49152/ws",
            "http://127.0.0.1:49152/",
            "https://user:pw@example.com/",
        ] {
            assert!(checked(bad, &p).is_err(), "{bad} must be refused");
        }
        assert_eq!(checked("http://localhost:3000/a", &p).unwrap().as_str(), "http://localhost:3000/a");
    }

    #[test]
    fn parts_of_pages_and_where_names_resolved() {
        let p = policy();
        for ok in ["https://cdn.example.com/a.js", "http://localhost:5173/src/main.ts", "http://10.0.0.5/x.png", "data:image/png;base64,AA", "blob:https://a.test/1", "about:blank"] {
            assert!(subresource_checked(ok, &p).is_ok(), "{ok}");
        }
        for bad in ["http://169.254.169.254/latest/meta-data", "http://metadata.google.internal/x", "http://192.168.1.1/x.png", "http://127.0.0.1:49152/ws", "https://u:p@a.test/x"] {
            assert!(subresource_checked(bad, &p).is_err(), "{bad}");
        }
        // A name resolving somewhere the address itself could not be opened.
        assert!(remote_checked("http://169.254.169.254.nip.io/", "169.254.169.254", Some(80), &p).is_err());
        assert!(remote_checked("http://x.test/", "::ffff:169.254.169.254", Some(80), &p).is_err());
        assert!(remote_checked("http://rebind.test/", "192.168.1.1", Some(80), &p).is_err());
        assert!(remote_checked("http://rebind.test/", "[fd12::1]", Some(80), &p).is_err());
        assert!(remote_checked("http://public.test:49152/", "127.0.0.1", Some(49152), &p).is_err(), "codado's own port");
        assert!(remote_checked("https://example.com/", "93.184.215.14", Some(443), &p).is_ok());
        assert!(remote_checked("http://public.test:8080/", "127.0.0.1", Some(8080), &p).is_ok());
        assert!(remote_checked("http://proxied.test/", "10.0.0.5", Some(3128), &p).is_ok(), "listed by the user");
        let named = UrlPolicy { allow: HostAllow::from_config(&["devbox.lan".to_owned()]), daemon_port: None };
        assert!(remote_checked("http://devbox.lan:8000/", "192.168.1.20", Some(8000), &named).is_ok());
        assert!(remote_checked("http://192.168.1.1/", "192.168.1.1", Some(80), &p).is_ok(), "an address was judged as written");
        assert!(remote_checked("https://example.com/", "", None, &p).is_ok(), "from the cache");
    }

    #[test]
    fn local_development_pages() {
        let p = UrlPolicy { allow: HostAllow::from_config(&["10.0.0.5".to_owned(), "devbox.lan".to_owned(), "8.8.8.8".to_owned()]), daemon_port: None };
        for dev in ["http://localhost:5173/", "https://app.localhost:3000", "http://127.0.0.1:8080/x", "http://127.1.2.3/", "http://[::1]:4000/", "http://10.0.0.5/", "http://devbox.lan:8000/", "http://localhost:5173"] {
            assert!(is_dev(dev, &p), "{dev}");
        }
        for not in ["https://github.com/", "http://10.0.0.6/", "http://8.8.8.8/", "about:blank", "", "file:///C:/x.html", "data:text/html,x", "http://localhost.example.com/", "null"] {
            assert!(!is_dev(not, &p), "{not}");
        }
    }
}
