//! The SSRF guard: which addresses and URLs a fetch may reach.
//!
//! The guard runs in three places:
//!
//! - before a request, on the URL the caller gave (scheme, credentials, host
//!   lists, and the address when the host is an IP literal);
//! - during DNS resolution, where every resolved address is checked and only
//!   the allowed ones are handed to the connector, so the connection cannot be
//!   moved to another address after the check;
//! - on every redirect hop, which repeats the first two checks.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use url::{Host, Url};

use crate::error::WebError;

/// A range of addresses the guard refuses.
///
/// The variant names match the table in the crate README.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BlockedRange {
    /// `0.0.0.0/8` and `::`: "this network" and unspecified addresses.
    Unspecified,
    /// `127.0.0.0/8` and `::1`.
    Loopback,
    /// `10/8`, `172.16/12`, `192.168/16`, and `fc00::/7` (unique local). The
    /// last one includes `fd00:ec2::254`, the AWS IPv6 metadata address.
    Private,
    /// `169.254.0.0/16` (including the cloud metadata address
    /// `169.254.169.254`) and `fe80::/10`.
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
    /// `192.0.0.0/24` (IETF protocol assignments), `240.0.0.0/4` (reserved),
    /// `100::/64` (discard), `fec0::/10` (deprecated site-local), `2001::/32`
    /// (Teredo) and `64:ff9b:1::/48` (NAT64 local use).
    Reserved,
    /// An IPv4 address carried inside an IPv6 address (`::ffff:0:0/96`,
    /// `::a.b.c.d`, `64:ff9b::/96`, `2002::/16`) whose embedded IPv4 address
    /// falls in one of the ranges above.
    Embedded,
}

impl BlockedRange {
    /// A short name for error messages.
    pub fn name(self) -> &'static str {
        match self {
            Self::Unspecified => "unspecified",
            Self::Loopback => "loopback",
            Self::Private => "private",
            Self::LinkLocal => "link-local or metadata",
            Self::SharedCgnat => "shared (CGNAT)",
            Self::Broadcast => "broadcast",
            Self::Multicast => "multicast",
            Self::Documentation => "documentation",
            Self::Benchmarking => "benchmarking",
            Self::Reserved => "reserved",
            Self::Embedded => "embedded IPv4",
        }
    }
}

/// Returns the blocked range that `ip` falls in, or `None` when the address
/// is allowed.
///
/// IPv4-mapped (`::ffff:a.b.c.d`), IPv4-compatible (`::a.b.c.d`), NAT64
/// (`64:ff9b::/96`) and 6to4 (`2002::/16`) addresses are checked through the
/// IPv4 address they carry.
pub fn blocked_range(ip: IpAddr) -> Option<BlockedRange> {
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
    Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8)
}

/// An embedded IPv4 address is blocked when it is blocked as IPv4, and then it
/// is reported as [`BlockedRange::Embedded`] so the caller sees why.
fn embedded(v4: Ipv4Addr) -> Option<BlockedRange> {
    blocked_v4(v4).map(|_| BlockedRange::Embedded)
}

/// Checks a URL the caller gave, or a redirect target, before any request.
///
/// Refuses other schemes, user names and passwords, `localhost` names, host
/// lists that do not match, and IP-literal hosts in a blocked range.
pub(crate) fn check_url(url: &Url, policy: &Policy) -> Result<(), WebError> {
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(WebError::Scheme(other.to_owned())),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(WebError::Credentials);
    }
    let host = url
        .host()
        .ok_or_else(|| WebError::InvalidUrl("the URL has no host".to_owned()))?;
    match host {
        Host::Domain(name) => {
            // `example.com.` and `example.com` name the same host; a trailing
            // dot must not slip past the host lists or the localhost check.
            let lower = name.to_ascii_lowercase();
            let lower = lower.trim_end_matches('.');
            if !policy.allow_private && (lower == "localhost" || lower.ends_with(".localhost")) {
                return Err(WebError::Blocked {
                    host: lower.to_owned(),
                    range: BlockedRange::Loopback,
                });
            }
            policy.check_host(lower)?;
        }
        Host::Ipv4(v4) => {
            policy.check_host(&v4.to_string())?;
            policy.check_literal(IpAddr::V4(v4))?;
        }
        Host::Ipv6(v6) => {
            policy.check_host(&v6.to_string())?;
            policy.check_literal(IpAddr::V6(v6))?;
        }
    }
    Ok(())
}

/// Resolved-address vetting: drops nothing silently. If any address is blocked
/// the whole host is refused, so one bad record cannot be used as a fallback.
pub(crate) fn vet_addrs(
    host: &str,
    addrs: Vec<SocketAddr>,
    allow_private: bool,
) -> Result<Vec<SocketAddr>, WebError> {
    if addrs.is_empty() {
        return Err(WebError::Dns(host.to_owned()));
    }
    if allow_private {
        return Ok(addrs);
    }
    for addr in &addrs {
        if let Some(range) = blocked_range(addr.ip()) {
            return Err(WebError::Blocked {
                host: host.to_owned(),
                range,
            });
        }
    }
    Ok(addrs)
}

/// Host lists and the private-network switch.
#[derive(Debug, Clone, Default)]
pub(crate) struct Policy {
    pub(crate) allow_private: bool,
    pub(crate) allow_hosts: Option<Vec<String>>,
    pub(crate) deny_hosts: Vec<String>,
}

impl Policy {
    /// A host matches an entry when it equals the entry or ends with `.entry`.
    fn matches(host: &str, entry: &str) -> bool {
        host == entry || host.ends_with(&format!(".{entry}"))
    }

    fn check_host(&self, host: &str) -> Result<(), WebError> {
        if self
            .deny_hosts
            .iter()
            .any(|entry| Self::matches(host, entry))
        {
            return Err(WebError::HostDenied(host.to_owned()));
        }
        if let Some(allow) = &self.allow_hosts
            && !allow.iter().any(|entry| Self::matches(host, entry))
        {
            return Err(WebError::HostDenied(host.to_owned()));
        }
        Ok(())
    }

    fn check_literal(&self, ip: IpAddr) -> Result<(), WebError> {
        if self.allow_private {
            return Ok(());
        }
        match blocked_range(ip) {
            Some(range) => Err(WebError::Blocked {
                host: ip.to_string(),
                range,
            }),
            None => Ok(()),
        }
    }
}

/// A fixed answer for one host name, for tests: the address, and whether the
/// guard still vets it.
pub(crate) type Override = (SocketAddr, bool);

/// DNS resolver for reqwest: resolves the name, vets every address, and returns
/// only the allowed ones. reqwest connects to these addresses and no others.
#[derive(Debug, Clone)]
pub(crate) struct GuardedResolver {
    pub(crate) allow_private: bool,
    pub(crate) overrides: std::collections::HashMap<String, Override>,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let allow_private = self.allow_private;
        let host = name.as_str().to_owned();
        let fixed = self.overrides.get(&host).copied();
        Box::pin(async move {
            if let Some((addr, vetted)) = fixed {
                let addrs = if vetted {
                    vet_addrs(&host, vec![addr], allow_private)?
                } else {
                    vec![addr]
                };
                let addrs: Addrs = Box::new(addrs.into_iter());
                return Ok(addrs);
            }
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let vetted = vet_addrs(&host, found, allow_private)?;
            let addrs: Addrs = Box::new(vetted.into_iter());
            Ok(addrs)
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn range(s: &str) -> Option<BlockedRange> {
        blocked_range(s.parse().expect("test address"))
    }

    #[test]
    fn blocked_ranges_table() {
        let cases: &[(&str, Option<BlockedRange>)] = &[
            // Unspecified and "this network".
            ("0.0.0.0", Some(BlockedRange::Unspecified)),
            ("0.1.2.3", Some(BlockedRange::Unspecified)),
            ("::", Some(BlockedRange::Unspecified)),
            // Loopback.
            ("127.0.0.1", Some(BlockedRange::Loopback)),
            ("127.255.255.254", Some(BlockedRange::Loopback)),
            ("::1", Some(BlockedRange::Loopback)),
            // Private.
            ("10.0.0.1", Some(BlockedRange::Private)),
            ("172.16.0.1", Some(BlockedRange::Private)),
            ("172.31.255.255", Some(BlockedRange::Private)),
            ("192.168.1.1", Some(BlockedRange::Private)),
            ("fc00::1", Some(BlockedRange::Private)),
            ("fd12:3456::1", Some(BlockedRange::Private)),
            // Link-local and metadata.
            ("169.254.0.1", Some(BlockedRange::LinkLocal)),
            ("169.254.169.254", Some(BlockedRange::LinkLocal)),
            ("fe80::1", Some(BlockedRange::LinkLocal)),
            ("febf::1", Some(BlockedRange::LinkLocal)),
            ("fd00:ec2::254", Some(BlockedRange::Private)),
            // CGNAT.
            ("100.64.0.1", Some(BlockedRange::SharedCgnat)),
            ("100.127.255.255", Some(BlockedRange::SharedCgnat)),
            // Broadcast, multicast, reserved.
            ("255.255.255.255", Some(BlockedRange::Broadcast)),
            ("224.0.0.1", Some(BlockedRange::Multicast)),
            ("239.255.255.255", Some(BlockedRange::Multicast)),
            ("ff02::1", Some(BlockedRange::Multicast)),
            ("240.0.0.1", Some(BlockedRange::Reserved)),
            ("192.0.0.8", Some(BlockedRange::Reserved)),
            ("100::1", Some(BlockedRange::Reserved)),
            ("fec0::1", Some(BlockedRange::Reserved)),
            // Documentation and benchmarking.
            ("192.0.2.1", Some(BlockedRange::Documentation)),
            ("198.51.100.7", Some(BlockedRange::Documentation)),
            ("203.0.113.9", Some(BlockedRange::Documentation)),
            ("2001:db8::1", Some(BlockedRange::Documentation)),
            ("198.18.0.1", Some(BlockedRange::Benchmarking)),
            ("198.19.255.255", Some(BlockedRange::Benchmarking)),
            ("2001:2::1", Some(BlockedRange::Benchmarking)),
            // IPv4-mapped IPv6 of every blocked IPv4 range.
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
            // IPv4-compatible, NAT64 and 6to4 forms of blocked addresses.
            ("::127.0.0.1", Some(BlockedRange::Embedded)),
            ("64:ff9b::a9fe:a9fe", Some(BlockedRange::Embedded)),
            ("2002:7f00:1::", Some(BlockedRange::Embedded)),
            ("2002:a9fe:a9fe::1", Some(BlockedRange::Embedded)),
            // Public addresses stay allowed.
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
    fn vetting_refuses_when_any_address_is_blocked() {
        let public: SocketAddr = "93.184.216.34:0".parse().expect("addr");
        let loopback: SocketAddr = "127.0.0.1:0".parse().expect("addr");
        assert!(vet_addrs("ok.example", vec![public], false).is_ok());
        assert!(vet_addrs("mixed.example", vec![public, loopback], false).is_err());
        assert!(vet_addrs("mixed.example", vec![public, loopback], true).is_ok());
        assert!(vet_addrs("empty.example", vec![], false).is_err());
    }

    #[test]
    fn teredo_and_nat64_local_use_are_reserved() {
        assert_eq!(range("2001::1"), Some(BlockedRange::Reserved));
        assert_eq!(range("2001:0:4136:e378::1"), Some(BlockedRange::Reserved));
        assert_eq!(range("64:ff9b:1::1"), Some(BlockedRange::Reserved));
        assert_eq!(range("2001:4860::1"), None);
    }

    #[test]
    fn vet_addrs_refuses_a_name_that_resolves_to_loopback() {
        let loopback: SocketAddr = "127.0.0.1:0".parse().expect("addr");
        let err = vet_addrs("rebind.example", vec![loopback], false).err();
        assert!(matches!(err, Some(WebError::Blocked { .. })));
    }

    #[test]
    fn trailing_dot_names_are_checked_like_the_bare_name() {
        let deny = Policy {
            deny_hosts: vec!["example.com".to_owned()],
            ..Policy::default()
        };
        let url = Url::parse("https://docs.example.com./").expect("url");
        assert!(matches!(
            check_url(&url, &deny),
            Err(WebError::HostDenied(_))
        ));

        let url = Url::parse("http://localhost./").expect("url");
        assert!(matches!(
            check_url(&url, &Policy::default()),
            Err(WebError::Blocked { .. })
        ));

        let allow = Policy {
            allow_hosts: Some(vec!["docs.rs".to_owned()]),
            ..Policy::default()
        };
        let url = Url::parse("https://docs.rs./").expect("url");
        assert!(check_url(&url, &allow).is_ok());
        let url = Url::parse("https://example.org./").expect("url");
        assert!(matches!(
            check_url(&url, &allow),
            Err(WebError::HostDenied(_))
        ));
    }
}
