//! The URL policy for browser navigation: schemes, credentials, host lists and
//! private addresses. It is a guard for the model's own choices, not a hard
//! boundary; see the crate README.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

use crate::error::BrowserError;

/// Which addresses the browser may open.
#[derive(Debug, Clone, Default)]
pub(crate) struct UrlPolicy {
    allow: Vec<String>,
    deny: Vec<String>,
}

impl UrlPolicy {
    pub(crate) fn new(allow: Vec<String>, deny: Vec<String>) -> Self {
        Self {
            allow: allow.into_iter().map(normalize).collect(),
            deny: deny.into_iter().map(normalize).collect(),
        }
    }

    /// Parses `raw` and checks it. The error names the reason, never the address.
    pub(crate) fn check(&self, raw: &str) -> Result<Url, BrowserError> {
        let refuse = |reason: &str| BrowserError::UrlNotAllowed(reason.to_owned());
        let url = Url::parse(raw).map_err(|_| refuse("not an absolute URL"))?;
        match url.scheme() {
            "http" | "https" => {}
            _ => return Err(refuse("only http and https are allowed")),
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(refuse("the URL contains credentials"));
        }
        let host = match url.host() {
            None => return Err(refuse("the URL has no host")),
            Some(Host::Domain(domain)) => {
                let domain = normalize(domain.to_owned());
                if domain == "localhost" || domain.ends_with(".localhost") {
                    return Err(refuse("localhost is not allowed"));
                }
                domain
            }
            Some(Host::Ipv4(ip)) => {
                if blocked_range(IpAddr::V4(ip)).is_some() {
                    return Err(refuse("the address is in a blocked range"));
                }
                ip.to_string()
            }
            Some(Host::Ipv6(ip)) => {
                if blocked_range(IpAddr::V6(ip)).is_some() {
                    return Err(refuse("the address is in a blocked range"));
                }
                ip.to_string()
            }
        };
        if self.deny.iter().any(|pattern| matches(&host, pattern)) {
            return Err(refuse("the host is on the deny list"));
        }
        if !self.allow.is_empty() && !self.allow.iter().any(|pattern| matches(&host, pattern)) {
            return Err(refuse("the host is not on the allow list"));
        }
        Ok(url)
    }
}

/// Lower case, with a trailing dot removed.
fn normalize(host: String) -> String {
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// `example.com` matches that host only. `.example.com` matches its subdomains only.
fn matches(host: &str, pattern: &str) -> bool {
    if pattern.starts_with('.') {
        host.ends_with(pattern)
    } else {
        host == pattern
    }
}

/// A range of addresses the policy refuses. Ported from the classification in
/// `rig-web`'s guard, so both crates refuse the same addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockedRange {
    /// `0.0.0.0/8` and `::`.
    Unspecified,
    /// `127.0.0.0/8` and `::1`.
    Loopback,
    /// `10/8`, `172.16/12`, `192.168/16`, and `fc00::/7` (unique local).
    Private,
    /// `169.254.0.0/16` (including the cloud metadata address) and `fe80::/10`.
    LinkLocal,
    /// `100.64.0.0/10` (carrier-grade NAT).
    SharedCgnat,
    /// `255.255.255.255`.
    Broadcast,
    /// `224.0.0.0/4` and `ff00::/8`.
    Multicast,
    /// `192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`, `2001:db8::/32`.
    Documentation,
    /// `198.18.0.0/15` and `2001:2::/48`.
    Benchmarking,
    /// `192.0.0.0/24`, `240.0.0.0/4`, `100::/64`, `fec0::/10`, `2001::/32`
    /// (Teredo) and `64:ff9b:1::/48` (NAT64 local use).
    Reserved,
    /// An IPv4 address carried inside an IPv6 address (`::ffff:0:0/96`,
    /// `::a.b.c.d`, `64:ff9b::/96`, `2002::/16`) whose IPv4 address is blocked.
    Embedded,
}

/// The blocked range `ip` falls in, or `None` when the address is allowed.
///
/// IPv4-mapped, IPv4-compatible, NAT64 and 6to4 addresses are judged by the
/// IPv4 address they carry.
pub(crate) fn blocked_range(ip: IpAddr) -> Option<BlockedRange> {
    match ip {
        IpAddr::V4(v4) => blocked_v4(v4),
        IpAddr::V6(v6) => blocked_v6(v6),
    }
}

fn blocked_v4(ip: Ipv4Addr) -> Option<BlockedRange> {
    let [a, b, c, _] = ip.octets();
    let range = match (a, b, c) {
        (0, _, _) => BlockedRange::Unspecified,
        (127, _, _) => BlockedRange::Loopback,
        (10, _, _) => BlockedRange::Private,
        (172, 16..=31, _) => BlockedRange::Private,
        (192, 168, _) => BlockedRange::Private,
        (169, 254, _) => BlockedRange::LinkLocal,
        (100, 64..=127, _) => BlockedRange::SharedCgnat,
        (192, 0, 0) => BlockedRange::Reserved,
        (192, 0, 2) | (198, 51, 100) | (203, 0, 113) => BlockedRange::Documentation,
        (198, 18..=19, _) => BlockedRange::Benchmarking,
        (224..=239, _, _) => BlockedRange::Multicast,
        (240..=255, _, _) if ip == Ipv4Addr::BROADCAST => BlockedRange::Broadcast,
        (240..=255, _, _) => BlockedRange::Reserved,
        _ => return None,
    };
    Some(range)
}

fn blocked_v6(ip: Ipv6Addr) -> Option<BlockedRange> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return embedded(v4);
    }
    let [s0, s1, s2, s3, s4, s5, s6, s7] = ip.segments();
    let tail = v4_from_tail(s6, s7);
    // IPv4-compatible ::a.b.c.d (deprecated), but not :: or ::1.
    if [s0, s1, s2, s3, s4, s5] == [0; 6]
        && ip != Ipv6Addr::UNSPECIFIED
        && ip != Ipv6Addr::LOCALHOST
    {
        return embedded(tail);
    }
    if [s0, s1, s2, s3, s4, s5] == [0, 0, 0, 0, 0, 0xffff] {
        return embedded(tail);
    }
    if s0 == 0x64 && s1 == 0xff9b && [s2, s3, s4, s5] == [0; 4] {
        return embedded(tail);
    }
    if s0 == 0x2002 {
        return embedded(v4_from_tail(s1, s2));
    }
    if ip == Ipv6Addr::UNSPECIFIED {
        return Some(BlockedRange::Unspecified);
    }
    if ip == Ipv6Addr::LOCALHOST {
        return Some(BlockedRange::Loopback);
    }
    if (s0 & 0xfe00) == 0xfc00 {
        // fc00::/7 holds fd00:ec2::254 (the AWS IPv6 metadata address) too.
        return Some(BlockedRange::Private);
    }
    if (s0 & 0xffc0) == 0xfe80 {
        return Some(BlockedRange::LinkLocal);
    }
    if (s0 & 0xffc0) == 0xfec0 {
        return Some(BlockedRange::Reserved);
    }
    if (s0 & 0xff00) == 0xff00 {
        return Some(BlockedRange::Multicast);
    }
    if s0 == 0x2001 && s1 == 0x0db8 {
        return Some(BlockedRange::Documentation);
    }
    if s0 == 0x2001 && s1 == 0x0002 && s2 == 0 {
        return Some(BlockedRange::Benchmarking);
    }
    if s0 == 0x0100 && [s1, s2, s3] == [0; 3] {
        return Some(BlockedRange::Reserved);
    }
    // Teredo tunnels (2001::/32) and the NAT64 local-use prefix (64:ff9b:1::/48).
    if (s0 == 0x2001 && s1 == 0) || (s0 == 0x64 && s1 == 0xff9b && s2 == 1) {
        return Some(BlockedRange::Reserved);
    }
    None
}

/// The IPv4 address held in two 16-bit segments.
fn v4_from_tail(hi: u16, lo: u16) -> Ipv4Addr {
    let [a, b] = hi.to_be_bytes();
    let [c, d] = lo.to_be_bytes();
    Ipv4Addr::new(a, b, c, d)
}

/// An embedded IPv4 address is blocked when it is blocked as IPv4.
fn embedded(v4: Ipv4Addr) -> Option<BlockedRange> {
    blocked_v4(v4).map(|_| BlockedRange::Embedded)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::{BlockedRange, UrlPolicy, blocked_range};

    fn allowed(policy: &UrlPolicy, url: &str) -> bool {
        policy.check(url).is_ok()
    }

    #[test]
    fn only_http_and_https_with_a_public_host_pass() {
        let policy = UrlPolicy::default();
        assert!(allowed(&policy, "https://example.com/a?b=1"));
        assert!(allowed(&policy, "http://example.com"));
        for url in [
            "file:///etc/passwd",
            "data:text/html,hi",
            "javascript:alert(1)",
            "about:blank",
            "chrome://settings",
            "ftp://example.com/",
            "not a url",
        ] {
            assert!(!allowed(&policy, url), "{url} should be refused");
        }
    }

    #[test]
    fn credentials_are_refused() {
        assert!(!allowed(
            &UrlPolicy::default(),
            "https://user:pw@example.com/"
        ));
        assert!(!allowed(&UrlPolicy::default(), "https://user@example.com/"));
    }

    #[test]
    fn private_and_special_addresses_are_refused() {
        let policy = UrlPolicy::default();
        for url in [
            "http://127.0.0.1/",
            "http://10.1.2.3/",
            "http://192.168.1.1/",
            "http://172.16.0.9/",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://224.0.0.1/",
            "http://[::1]/",
            "http://[fd00:ec2::254]/",
            "http://[fe80::1]/",
            "http://[::ffff:10.0.0.1]/",
            "http://localhost:8080/",
            "http://app.localhost/",
        ] {
            assert!(!allowed(&policy, url), "{url} should be refused");
        }
        assert!(allowed(&policy, "http://[2606:4700::1111]/"));
        assert!(allowed(&policy, "http://8.8.8.8/"));
    }

    #[test]
    fn ipv4_compatible_and_reserved_ranges_are_refused() {
        let policy = UrlPolicy::default();
        for url in [
            "http://[::169.254.169.254]/",
            "http://[::127.0.0.1]/",
            "http://192.0.0.8/",
            "http://198.18.0.1/",
            "http://198.19.255.1/",
        ] {
            assert!(!allowed(&policy, url), "{url} should be refused");
        }
        assert!(allowed(&policy, "http://198.20.0.1/"));
    }

    fn range(s: &str) -> Option<BlockedRange> {
        blocked_range(s.parse().expect("test address"))
    }

    #[test]
    fn blocked_ranges_table() {
        // The same table as rig-web's guard.
        let cases: &[(&str, Option<BlockedRange>)] = &[
            ("0.0.0.0", Some(BlockedRange::Unspecified)),
            ("0.1.2.3", Some(BlockedRange::Unspecified)),
            ("::", Some(BlockedRange::Unspecified)),
            ("127.0.0.1", Some(BlockedRange::Loopback)),
            ("127.255.255.254", Some(BlockedRange::Loopback)),
            ("::1", Some(BlockedRange::Loopback)),
            ("10.0.0.1", Some(BlockedRange::Private)),
            ("172.16.0.1", Some(BlockedRange::Private)),
            ("172.31.255.255", Some(BlockedRange::Private)),
            ("192.168.1.1", Some(BlockedRange::Private)),
            ("fc00::1", Some(BlockedRange::Private)),
            ("fd12:3456::1", Some(BlockedRange::Private)),
            ("169.254.0.1", Some(BlockedRange::LinkLocal)),
            ("169.254.169.254", Some(BlockedRange::LinkLocal)),
            ("fe80::1", Some(BlockedRange::LinkLocal)),
            ("febf::1", Some(BlockedRange::LinkLocal)),
            ("fd00:ec2::254", Some(BlockedRange::Private)),
            ("100.64.0.1", Some(BlockedRange::SharedCgnat)),
            ("100.127.255.255", Some(BlockedRange::SharedCgnat)),
            ("255.255.255.255", Some(BlockedRange::Broadcast)),
            ("224.0.0.1", Some(BlockedRange::Multicast)),
            ("239.255.255.255", Some(BlockedRange::Multicast)),
            ("ff02::1", Some(BlockedRange::Multicast)),
            ("240.0.0.1", Some(BlockedRange::Reserved)),
            ("192.0.0.8", Some(BlockedRange::Reserved)),
            ("100::1", Some(BlockedRange::Reserved)),
            ("fec0::1", Some(BlockedRange::Reserved)),
            ("192.0.2.1", Some(BlockedRange::Documentation)),
            ("198.51.100.7", Some(BlockedRange::Documentation)),
            ("203.0.113.9", Some(BlockedRange::Documentation)),
            ("2001:db8::1", Some(BlockedRange::Documentation)),
            ("198.18.0.1", Some(BlockedRange::Benchmarking)),
            ("198.19.255.255", Some(BlockedRange::Benchmarking)),
            ("2001:2::1", Some(BlockedRange::Benchmarking)),
            ("::ffff:0.0.0.0", Some(BlockedRange::Embedded)),
            ("::ffff:127.0.0.1", Some(BlockedRange::Embedded)),
            ("::ffff:10.1.2.3", Some(BlockedRange::Embedded)),
            ("::ffff:172.20.0.1", Some(BlockedRange::Embedded)),
            ("::ffff:192.168.0.1", Some(BlockedRange::Embedded)),
            ("::ffff:169.254.169.254", Some(BlockedRange::Embedded)),
            ("::ffff:100.64.0.1", Some(BlockedRange::Embedded)),
            ("::ffff:255.255.255.255", Some(BlockedRange::Embedded)),
            ("::ffff:224.0.0.1", Some(BlockedRange::Embedded)),
            ("::ffff:192.0.2.1", Some(BlockedRange::Embedded)),
            ("::ffff:198.18.0.1", Some(BlockedRange::Embedded)),
            ("::ffff:240.0.0.1", Some(BlockedRange::Embedded)),
            ("::127.0.0.1", Some(BlockedRange::Embedded)),
            ("64:ff9b::a9fe:a9fe", Some(BlockedRange::Embedded)),
            ("2002:7f00:1::", Some(BlockedRange::Embedded)),
            ("2002:a9fe:a9fe::1", Some(BlockedRange::Embedded)),
            ("8.8.8.8", None),
            ("1.1.1.1", None),
            ("93.184.216.34", None),
            ("100.63.255.255", None),
            ("100.128.0.0", None),
            ("172.15.255.255", None),
            ("172.32.0.0", None),
            ("198.17.255.255", None),
            ("198.20.0.1", None),
            ("2606:4700:4700::1111", None),
            ("2001:4860:4860::8888", None),
            ("::ffff:8.8.8.8", None),
            ("64:ff9b::808:808", None),
            ("2002:5db8:d822::1", None),
        ];
        for (ip, expected) in cases {
            assert_eq!(range(ip), *expected, "address {ip}");
        }
    }

    #[test]
    fn teredo_and_nat64_local_use_are_reserved() {
        assert_eq!(range("2001::1"), Some(BlockedRange::Reserved));
        assert_eq!(range("2001:0:4136:e378::1"), Some(BlockedRange::Reserved));
        assert_eq!(range("64:ff9b:1::1"), Some(BlockedRange::Reserved));
        assert_eq!(range("2001:4860::1"), None);
    }

    #[test]
    fn nat64_and_six_to_four_addresses_with_blocked_ipv4_are_refused() {
        let policy = UrlPolicy::default();
        assert!(!allowed(&policy, "http://[64:ff9b::a9fe:a9fe]/"));
        assert!(!allowed(&policy, "http://[2002:a9fe:a9fe::]/"));
        assert!(!allowed(&policy, "http://[2001::1]/"));
        assert!(allowed(&policy, "http://[64:ff9b::808:808]/"));
    }

    #[test]
    fn deny_and_allow_lists_match_hosts_and_suffixes() {
        let policy = UrlPolicy::new(vec![], vec!["example.org".into(), ".evil.test".into()]);
        assert!(!allowed(&policy, "https://example.org/"));
        assert!(!allowed(&policy, "https://a.evil.test/"));
        // The bare domain of a suffix pattern is not matched.
        assert!(allowed(&policy, "https://evil.test/"));
        assert!(allowed(&policy, "https://sub.example.org/"));
        assert!(allowed(&policy, "https://example.com/"));

        let policy = UrlPolicy::new(
            vec!["example.com".into(), ".docs.example.com".into()],
            vec![],
        );
        assert!(allowed(&policy, "https://example.com/"));
        assert!(allowed(&policy, "https://a.docs.example.com/"));
        assert!(!allowed(&policy, "https://other.com/"));
        assert!(!allowed(&policy, "https://sub.example.com/"));
    }
}
