//! The URL policy for browser navigation: schemes, credentials, host lists and
//! private addresses. It is a guard for the model's own choices, not a hard
//! boundary; see the crate README.

use std::net::{Ipv4Addr, Ipv6Addr};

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
                if is_private_v4(ip) {
                    return Err(refuse("the address is private, loopback or link-local"));
                }
                ip.to_string()
            }
            Some(Host::Ipv6(ip)) => {
                if is_private_v6(ip) {
                    return Err(refuse("the address is private, loopback or link-local"));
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

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_unspecified()
        || ip.is_broadcast()
        // Carrier-grade NAT, 100.64.0.0/10.
        || (a == 100 && (b & 0xc0) == 64)
        // IETF protocol assignments, 192.0.0.0/24.
        || (a == 192 && b == 0 && c == 0)
        // Benchmarking, 198.18.0.0/15.
        || (a == 198 && (b & 0xfe) == 18)
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    // ::1 and :: are not IPv4 addresses for to_ipv4, so they are checked first.
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    // IPv4-mapped (::ffff:a.b.c.d) and IPv4-compatible (::a.b.c.d) addresses are
    // judged by their IPv4 address.
    if let Some(v4) = ip.to_ipv4() {
        return is_private_v4(v4);
    }
    let [first, ..] = ip.segments();
    ip.is_multicast()
        // Unique local, fc00::/7 (AWS's fd00:ec2::254 is inside it).
        || (first & 0xfe00) == 0xfc00
        // Link-local, fe80::/10.
        || (first & 0xffc0) == 0xfe80
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::UrlPolicy;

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
