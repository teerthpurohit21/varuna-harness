//! The check before every web request: a plain http(s) address, resolved here and pinned, so DNS
//! cannot redirect it inward.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use reqwest::{Url, redirect};

use crate::permissions::without_final_dot;
use crate::{Error, Result};

/// Why a request did not happen.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stopped {
    /// Final as worded: the address is not allowed, or no client could be built.
    Refused(String),
    /// A direct connection failed. A caller that knows of a proxy can say so.
    Unreachable(String),
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19)))
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => {
            let s = ip.segments();
            let embedded =
                |hi: u16, lo: u16| public_v4(Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo)));
            if let Some(v4) = ip.to_ipv4_mapped() {
                public_v4(v4)
            } else if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                embedded(s[6], s[7])
            } else if s[0] == 0x2002 {
                embedded(s[1], s[2])
            } else {
                // Global unicast only, minus Teredo and documentation.
                (s[0] & 0xe000) == 0x2000 && !(s[0] == 0x2001 && (s[1] == 0 || s[1] == 0xdb8))
            }
        }
    }
}

/// This machine and private networks are fine: the operator named the address. Link-local is not,
/// because that is where a cloud keeps its credentials.
fn is_operator_reachable(ip: IpAddr) -> bool {
    let v4 = |ip: Ipv4Addr| {
        !(ip.is_link_local() || ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast())
    };
    match ip {
        IpAddr::V4(ip) => v4(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => v4(mapped),
            None => {
                let link_local = (ip.segments()[0] & 0xffc0) == 0xfe80;
                !(link_local || ip.is_unspecified() || ip.is_multicast())
            }
        },
    }
}

pub(crate) fn parse(url: &str) -> Result<Url> {
    let url = Url::parse(url).map_err(|e| Error::tool(format!("Bad URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(Error::tool("Only http and https URLs can be fetched."));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::tool("Remove the credentials from the URL."));
    }
    Ok(without_final_dot(url))
}

#[derive(Clone, Copy)]
pub(crate) struct Preflight {
    /// Which addresses may be contacted.
    allow: fn(IpAddr) -> bool,
}

impl Default for Preflight {
    fn default() -> Self {
        Self { allow: is_public }
    }
}

impl Preflight {
    /// For a service the operator configured, such as their own search instance.
    pub(crate) fn operator_endpoint() -> Self {
        Self {
            allow: is_operator_reachable,
        }
    }

    /// For tests, which need a server on this machine.
    #[cfg(test)]
    pub(crate) fn allowing(allow: fn(IpAddr) -> bool) -> Self {
        Self { allow }
    }

    /// All or nothing: one inward address among public ones is how a name is turned around later.
    fn vetted(
        self,
        host: &str,
        resolved: Vec<SocketAddr>,
    ) -> std::result::Result<Vec<SocketAddr>, Stopped> {
        if resolved.is_empty() || !resolved.iter().all(|address| (self.allow)(address.ip())) {
            return Err(Stopped::Refused(format!(
                "{host} resolves to a local or private address. Only public sites can be fetched."
            )));
        }
        Ok(resolved)
    }

    /// One request to a vetted, pinned address. A redirect comes back to the caller, who decides.
    pub(crate) async fn get(self, url: &Url) -> std::result::Result<reqwest::Response, Stopped> {
        let host = url.host_str().unwrap_or_default();
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let port = url.port_or_known_default().unwrap_or(80);
        let resolved = tokio::net::lookup_host((bare, port))
            .await
            .map_err(|e| Stopped::Unreachable(format!("Cannot resolve {host}: {e}.")))?
            .collect();
        let addresses = self.vetted(host, resolved)?;
        reqwest::Client::builder()
            .redirect(redirect::Policy::none())
            // A proxy would resolve the name itself and skip the check above.
            .no_proxy()
            .resolve_to_addrs(host, &addresses)
            .user_agent("varuna")
            .build()
            .map_err(|e| Stopped::Refused(format!("HTTP client failed: {e}")))?
            .get(url.clone())
            .send()
            .await
            .map_err(|e| Stopped::Unreachable(format!("Request failed: {}.", e.without_url())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ip: &str) -> SocketAddr {
        SocketAddr::new(ip.parse().unwrap(), 443)
    }

    #[test]
    fn only_public_addresses() {
        for bad in [
            "127.0.0.1",
            "10.1.1.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::1",
            "::127.0.0.1",
        ] {
            assert!(!is_public(bad.parse().unwrap()), "{bad}");
        }
        for good in ["8.8.8.8", "93.184.216.34", "2606:4700::1111"] {
            assert!(is_public(good.parse().unwrap()), "{good}");
        }
    }

    #[test]
    fn an_operator_endpoint_may_be_local_but_never_link_local() {
        for local in [
            "127.0.0.1",
            "10.1.1.1",
            "192.168.1.5",
            "::1",
            "fc00::1",
            "8.8.8.8",
        ] {
            assert!(is_operator_reachable(local.parse().unwrap()), "{local}");
        }
        for never in [
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "fe80::1",
            "0.0.0.0",
            "::",
            "224.0.0.1",
            "255.255.255.255",
            "ff02::1",
        ] {
            assert!(!is_operator_reachable(never.parse().unwrap()), "{never}");
        }
    }

    #[test]
    fn a_name_with_one_private_address_among_public_ones_is_refused() {
        let mixed = vec![at("93.184.216.34"), at("169.254.169.254")];
        let stopped = Preflight::default()
            .vetted("rebind.example", mixed)
            .unwrap_err();
        assert!(matches!(stopped, Stopped::Refused(why) if why.contains("rebind.example")));
    }

    #[test]
    fn a_name_without_an_address_is_refused() {
        let stopped = Preflight::default().vetted("empty.example", Vec::new());
        assert!(matches!(stopped, Err(Stopped::Refused(_))));
    }

    #[test]
    fn public_addresses_are_all_pinned() {
        let public = vec![at("93.184.216.34"), at("2606:4700::1111")];
        assert_eq!(
            Preflight::default().vetted("example.com", public.clone()),
            Ok(public)
        );
    }

    #[test]
    fn only_plain_http_addresses_parse() {
        for bad in [
            "file:///etc/passwd",
            "ftp://example.com/",
            "http://user:pw@example.com/",
            "http://example.com@evil.example/",
            "javascript:alert(1)",
            "not a url",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse("https://Example.com./a").unwrap().as_str(),
            "https://example.com/a"
        );
    }
}
