//! Destination checks for `webfetch`: where a model-chosen URL may lead.
//!
//! The checks run on the first URL, on the addresses its name resolves to (the resolver below
//! drops every address that is not public, so the connection goes to an address that was vetted
//! and no second lookup can swap it) and on every redirect hop. Loopback, private (RFC 1918),
//! shared (CGNAT), link-local, unique-local, multicast, documentation and similar reserved ranges
//! are refused, together with the spellings that hide an IPv4 address inside an IPv6 one. Link-local
//! and cloud-metadata addresses are refused even for hosts the user listed as allowed.

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use url::{Host, Url};

/// Hosts and address ranges the user allowed although they are on a private network
/// (`[webfetch] allow_private_hosts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HostAllow {
    names: Vec<String>,
    nets: Vec<(IpAddr, u8)>,
}

impl HostAllow {
    pub(crate) fn from_config(entries: &[String]) -> Self {
        let mut allow = Self::default();
        for raw in entries {
            let e = raw.trim().trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
            if e.is_empty() {
                continue;
            }
            if let Some((ip, len)) = e.split_once('/') {
                if let (Ok(ip), Ok(len)) = (ip.parse::<IpAddr>(), len.parse::<u8>())
                    && len <= if ip.is_ipv4() { 32 } else { 128 }
                {
                    allow.nets.push((ip, len));
                }
            } else if let Ok(ip) = e.parse::<IpAddr>() {
                allow.nets.push((ip, if ip.is_ipv4() { 32 } else { 128 }));
            } else {
                allow.names.push(e);
            }
        }
        allow
    }

    /// A stable text form, used to share one HTTP client between calls with the same settings.
    pub(crate) fn key(&self) -> String {
        let mut parts: Vec<String> = self.names.clone();
        parts.extend(self.nets.iter().map(|(ip, len)| format!("{ip}/{len}")));
        parts.sort();
        parts.join(",")
    }

    pub(crate) fn allows_name(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.names.contains(&host)
    }

    pub(crate) fn allows_ip(&self, ip: IpAddr) -> bool {
        let ip = embedded_v4(ip).map_or(ip, IpAddr::V4);
        self.nets.iter().any(|(net, len)| same_prefix(*net, ip, *len))
    }
}

fn same_prefix(a: IpAddr, b: IpAddr, len: u8) -> bool {
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => prefix_eq(&a.octets(), &b.octets(), len),
        (IpAddr::V6(a), IpAddr::V6(b)) => prefix_eq(&a.octets(), &b.octets(), len),
        _ => false,
    }
}

fn prefix_eq(a: &[u8], b: &[u8], len: u8) -> bool {
    let full = usize::from(len / 8);
    if a[..full] != b[..full] {
        return false;
    }
    let rem = len % 8;
    rem == 0 || (a[full] ^ b[full]) >> (8 - rem) == 0
}

/// The IPv4 address an IPv6 address stands for (IPv4-mapped, IPv4-compatible, NAT64 and 6to4
/// spellings), or the IPv4 address itself.
fn embedded_v4(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let o = v6.octets();
            let v4 = |a: usize| Ipv4Addr::new(o[a], o[a + 1], o[a + 2], o[a + 3]);
            if s[..5] == [0, 0, 0, 0, 0] && (s[5] == 0xffff || (s[5] == 0 && (s[6] != 0 || s[7] > 1))) {
                // ::ffff:a.b.c.d and the deprecated ::a.b.c.d (but not :: and ::1).
                Some(v4(12))
            } else if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
                // 64:ff9b::/96 (NAT64).
                Some(v4(12))
            } else if s[0] == 0x2002 {
                // 6to4: the IPv4 address follows the 2002::/16 prefix.
                Some(v4(2))
            } else {
                None
            }
        }
    }
}

/// Addresses that are refused whatever the user configured: link-local (this is where cloud
/// metadata services live) and the well-known metadata addresses.
pub(crate) fn hard_blocked(ip: IpAddr) -> bool {
    if let IpAddr::V6(v6) = ip {
        let s = v6.segments();
        if s[0] & 0xffc0 == 0xfe80 || v6 == Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254) {
            return true;
        }
    }
    match embedded_v4(ip) {
        Some(v4) => {
            let o = v4.octets();
            o[0] == 169 && o[1] == 254
                || v4 == Ipv4Addr::new(100, 100, 100, 200)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || o[0] == 0
        }
        None => false,
    }
}

/// Whether `ip` is a globally routable unicast address that is not reserved for any special use.
pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    if let Some(v4) = embedded_v4(ip) {
        // Embedded forms are judged by the IPv4 address inside them.
        return is_public_v4(v4) && !matches!(ip, IpAddr::V6(v6) if is_special_v6(v6));
    }
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || (a == 100 && (64..=127).contains(&b))
        || a == 127
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224)
}

fn is_special_v6(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    // Teredo and other IETF protocol assignments (2001::/23), documentation (2001:db8::/32 and
    // 3fff::/20).
    (s[0] == 0x2001 && s[1] < 0x0200) || (s[0] == 0x2001 && s[1] == 0x0db8) || (s[0] == 0x3fff && s[1] < 0x1000)
}

fn is_public_v6(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    // Only global unicast (2000::/3) can be public; the rest of the space is loopback, unspecified,
    // unique-local (fc00::/7), link-local, site-local, multicast or unassigned.
    s[0] & 0xe000 == 0x2000 && !is_special_v6(v6) && s[0] != 0x2002
}

/// Names that refer to this machine or a private network by convention.
fn local_name(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    !host.contains('.')
        || host == "localhost"
        || [".localhost", ".local", ".localdomain", ".internal", ".home.arpa", ".lan", ".intranet", ".corp", ".private"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
}

/// Refusal text for a destination outside the public internet. One message for every kind of
/// refusal, so the model learns nothing about what lives on the machine's networks.
pub(crate) fn refusal(host: &str) -> String {
    format!(
        "Error: webfetch does not fetch {host}: addresses on this machine or on private, link-local or other \
         reserved networks are blocked. Only public internet hosts can be fetched."
    )
}

/// Checks a URL before it is requested: userinfo, scheme and host. Literal addresses (including
/// alternative spellings such as `2130706433` or `[::ffff:127.0.0.1]`, which the URL parser
/// normalizes) are judged by value; names are checked here and again at connect time by
/// [`GuardResolver`].
pub(crate) fn validate_url(url: &Url, allow: &HostAllow) -> Result<(), String> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Error: URLs with a user name or password are not fetched (credentials in a URL leak into logs and servers). Remove them.".to_owned());
    }
    match url.host() {
        None => Err("Error: the URL has no host.".to_owned()),
        Some(Host::Ipv4(ip)) => check_ip(IpAddr::V4(ip), allow, &ip.to_string()),
        Some(Host::Ipv6(ip)) => check_ip(IpAddr::V6(ip), allow, &format!("[{ip}]")),
        Some(Host::Domain(name)) => {
            if allow.allows_name(name) {
                return Ok(());
            }
            if local_name(name) { Err(refusal(name)) } else { Ok(()) }
        }
    }
}

fn check_ip(ip: IpAddr, allow: &HostAllow, shown: &str) -> Result<(), String> {
    if hard_blocked(ip) {
        return Err(refusal(shown));
    }
    if is_public_ip(ip) || allow.allows_ip(ip) {
        return Ok(());
    }
    Err(refusal(shown))
}

/// Whether following a redirect from `from` to `to` keeps the request on the same server: the
/// same host and port, or the same host upgraded from http to https. Anything else is handed
/// back to the model, which has to ask for it again (and the user approves the new host).
pub(crate) fn same_server(from: &Url, to: &Url) -> bool {
    let host = |u: &Url| u.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase());
    if host(from) != host(to) {
        return false;
    }
    let (fp, tp) = (from.port_or_known_default(), to.port_or_known_default());
    fp == tp || (from.scheme() == "http" && to.scheme() == "https" && fp == Some(80) && tp == Some(443))
}

/// Resolves names the usual way, then drops every address that is not allowed, so a name that
/// points at a private address (or rebinds to one) cannot be connected to.
pub(crate) struct GuardResolver {
    pub(crate) allow: Arc<HostAllow>,
}

impl Resolve for GuardResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let allow = self.allow.clone();
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let named = allow.allows_name(&host);
            let usable: Vec<SocketAddr> = found
                .into_iter()
                .filter(|a| {
                    let ip = a.ip();
                    !hard_blocked(ip) && (is_public_ip(ip) || named || allow.allows_ip(ip))
                })
                .collect();
            if usable.is_empty() {
                let err: Box<dyn std::error::Error + Send + Sync> =
                    Box::new(std::io::Error::new(std::io::ErrorKind::PermissionDenied, refusal(&host)));
                return Err(err);
            }
            Ok(Box::new(usable.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn check(url: &str) -> Result<(), String> {
        validate_url(&Url::parse(url).unwrap(), &HostAllow::default())
    }

    #[test]
    fn public_and_reserved_addresses() {
        for public in ["8.8.8.8", "1.1.1.1", "93.184.216.34", "2606:4700:4700::1111", "2a00:1450:4001:81b::200e"] {
            assert!(is_public_ip(ip(public)), "{public}");
        }
        for reserved in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.5",
            "192.168.1.1",
            "198.18.0.1",
            "198.51.100.7",
            "203.0.113.9",
            "224.0.0.1",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::",
            "2002:a9fe:a9fe::1",
            "2001:db8::1",
            "2001::1",
            "3fff::1",
        ] {
            assert!(!is_public_ip(ip(reserved)), "{reserved} must not be public");
        }
        // Boundaries of the ranges.
        assert!(is_public_ip(ip("172.15.255.255")) && is_public_ip(ip("172.32.0.0")));
        assert!(is_public_ip(ip("100.63.255.255")) && is_public_ip(ip("100.128.0.0")));
        assert!(is_public_ip(ip("::ffff:8.8.8.8")), "an IPv4-mapped public address is public");
    }

    #[test]
    fn metadata_and_link_local_are_hard_blocked() {
        for blocked in ["169.254.169.254", "169.254.1.1", "fe80::1", "fd00:ec2::254", "::ffff:169.254.169.254", "100.100.100.200"] {
            assert!(hard_blocked(ip(blocked)), "{blocked}");
        }
        assert!(!hard_blocked(ip("127.0.0.1")) && !hard_blocked(ip("10.0.0.1")) && !hard_blocked(ip("8.8.8.8")));
        // Even a user-listed host cannot reach them.
        let allow = HostAllow::from_config(&["169.254.169.254".into(), "metadata.internal".into(), "10.0.0.0/8".into()]);
        assert!(validate_url(&Url::parse("http://169.254.169.254/").unwrap(), &allow).is_err());
        assert!(validate_url(&Url::parse("http://10.2.3.4/").unwrap(), &allow).is_ok());
        assert!(validate_url(&Url::parse("http://11.2.3.4/").unwrap(), &allow).is_ok(), "public anyway");
    }

    #[test]
    fn urls_are_judged_by_value() {
        for url in [
            "http://127.0.0.1/",
            "http://localhost/",
            "http://LOCALHOST:8080/x",
            "http://foo.localhost/",
            "http://2130706433/",
            "http://0x7f.1/",
            "http://017700000001/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:7f00:1]/",
            "http://10.0.0.1/",
            "http://192.168.0.10:3000/",
            "http://169.254.169.254/latest/meta-data/",
            "http://metadata.google.internal/",
            "http://printer.local/",
            "http://router.home.arpa/",
            "http://intranet/",
            "http://localhost./",
            "http://0.0.0.0:9/",
            "http://[fe80::1]/",
            "http://[fd00:ec2::254]/",
        ] {
            assert!(check(url).is_err(), "{url} must be refused");
        }
        for url in ["https://example.com/", "http://93.184.216.34/", "https://docs.rs/reqwest", "http://[2606:4700:4700::1111]/"] {
            assert!(check(url).is_ok(), "{url} must be accepted: {:?}", check(url));
        }
        assert!(check("https://user:pass@example.com/").unwrap_err().contains("user name or password"));
        assert!(check("https://user@example.com/").is_err());
    }

    #[test]
    fn allow_list_admits_private_names_and_ranges() {
        let allow = HostAllow::from_config(&[" Docs.Lan ".into(), "192.168.1.0/24".into(), "[::1]".into(), "localhost".into()]);
        assert!(validate_url(&Url::parse("http://docs.lan/x").unwrap(), &allow).is_ok());
        assert!(validate_url(&Url::parse("http://192.168.1.77/").unwrap(), &allow).is_ok());
        assert!(validate_url(&Url::parse("http://192.168.2.77/").unwrap(), &allow).is_err());
        assert!(validate_url(&Url::parse("http://[::1]/").unwrap(), &allow).is_ok());
        assert!(validate_url(&Url::parse("http://localhost:3000/").unwrap(), &allow).is_ok());
        assert!(validate_url(&Url::parse("http://other.lan/").unwrap(), &allow).is_err());
        assert_eq!(allow.key(), HostAllow::from_config(&["localhost".into(), "docs.lan".into(), "192.168.1.0/24".into(), "::1".into()]).key());
    }

    #[test]
    fn redirects_stay_on_the_same_server() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(same_server(&u("http://example.com/a"), &u("http://example.com/b")));
        assert!(same_server(&u("http://Example.com/a"), &u("https://example.com/b")));
        assert!(same_server(&u("https://example.com:8443/a"), &u("https://example.com:8443/b")));
        assert!(!same_server(&u("https://example.com/a"), &u("https://evil.example.net/b")));
        assert!(!same_server(&u("https://example.com/a"), &u("https://example.com:8443/b")));
        assert!(!same_server(&u("https://example.com/a"), &u("http://example.com/b")));
        assert!(!same_server(&u("http://example.com:8080/a"), &u("https://example.com/b")));
    }

    #[tokio::test]
    async fn resolver_refuses_loopback_names_and_keeps_literals_out() {
        let resolver = GuardResolver { allow: Arc::new(HostAllow::default()) };
        let name: Name = "localhost".parse().unwrap();
        assert!(resolver.resolve(name).await.is_err(), "localhost resolves to loopback and must be refused");
        let allowing = GuardResolver { allow: Arc::new(HostAllow::from_config(&["localhost".into()])) };
        let name: Name = "localhost".parse().unwrap();
        let addrs: Vec<SocketAddr> = allowing.resolve(name).await.expect("an allowed name resolves").collect();
        assert!(addrs.iter().all(|a| a.ip().is_loopback()));
    }
}
