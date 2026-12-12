//! Public-HTTPS target validation and bounded response reading.
//!
//! Validation and connection must agree on the same address, otherwise a
//! rebinding DNS answer between the check and `reqwest` could route a request
//! to a private network. `PublicTarget` keeps the addresses it validated and
//! builds clients with `ClientBuilder::resolve`, which pins the hostname while
//! preserving the Host header and TLS SNI.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use reqwest::{Client, ClientBuilder, Url};

#[derive(Debug, Clone)]
pub struct PublicTarget {
    pub url: Url,
    pub host: String,
    pub addresses: Vec<SocketAddr>,
    pub literal_ip: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BodyLimitError {
    TooLarge,
    Read(String),
}

pub fn usable_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(value) => {
            let octets = value.octets();
            !(value.is_private()
                || value.is_loopback()
                || value.is_link_local()
                || value.is_broadcast()
                || value.is_unspecified()
                || value.is_multicast()
                || value.is_documentation()
                || octets[0] == 0
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
                || (octets[0] == 198 && (18..=19).contains(&octets[1]))
                || octets[0] >= 240)
        }
        IpAddr::V6(value) => {
            // A dual-stack resolver can return ::ffff:169.254.169.254. The
            // IPv6 predicates do not treat that as link-local, so unwrap the
            // mapped IPv4 address and apply the same checks.
            if let Some(mapped) = value.to_ipv4_mapped() {
                return usable_ip(IpAddr::V4(mapped));
            }
            let segments = value.segments();
            // RFC 6052 well-known NAT64 prefix embeds an IPv4 destination in
            // the last 32 bits. On an IPv6-only network a translator would turn
            // 64:ff9b::10.0.0.1 into a private IPv4 connection, so unwrap it too.
            if segments[0] == 0x0064 && segments[1] == 0xff9b && segments[2] == 0 {
                let embedded = std::net::Ipv4Addr::new(
                    (segments[6] >> 8) as u8,
                    segments[6] as u8,
                    (segments[7] >> 8) as u8,
                    segments[7] as u8,
                );
                return usable_ip(IpAddr::V4(embedded));
            }
            !(value.is_loopback()
                || value.is_unspecified()
                || value.is_multicast()
                || value.is_unique_local()
                || value.is_unicast_link_local()
                || (segments[0] & 0xffc0) == 0xfec0
                // Documentation space, discard space and the deprecated
                // site-local prefix are never legitimate public targets.
                || (segments[0] == 0x2001 && segments[1] == 0x0db8)
                || (segments[0] == 0x0100 && segments[1] == 0))
        }
    }
}

/// Parse and resolve an HTTPS URL, rejecting credentials, fragments and any
/// address that could reach loopback, a private network or cloud metadata.
pub async fn validate_public_https(raw: &str) -> Result<PublicTarget, &'static str> {
    let url = Url::parse(raw).map_err(|_| "EXTERNAL_AGENT_URL_INVALID")?;
    if url.scheme() != "https" {
        return Err("EXTERNAL_AGENT_URL_NOT_HTTPS");
    }
    if url.username() != "" || url.password().is_some() || url.fragment().is_some() {
        return Err("EXTERNAL_AGENT_URL_INVALID");
    }
    let host = url
        .host_str()
        .ok_or("EXTERNAL_AGENT_URL_INVALID")?
        .to_string();
    let bare_host = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host.as_str());
    if let Ok(address) = bare_host.parse::<IpAddr>() {
        if !usable_ip(address) {
            return Err("EXTERNAL_AGENT_URL_PRIVATE_ADDRESS");
        }
        return Ok(PublicTarget {
            url,
            host,
            addresses: Vec::new(),
            literal_ip: true,
        });
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let lookup = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| "EXTERNAL_AGENT_URL_UNRESOLVED")?;
    let mut addresses = Vec::new();
    for address in lookup {
        if !usable_ip(address.ip()) {
            return Err("EXTERNAL_AGENT_URL_PRIVATE_ADDRESS");
        }
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    if addresses.is_empty() {
        return Err("EXTERNAL_AGENT_URL_UNRESOLVED");
    }
    Ok(PublicTarget {
        url,
        host,
        addresses,
        literal_ip: false,
    })
}

impl PublicTarget {
    /// Build a client that can only connect to the validated addresses for this
    /// host. Redirects are refused so a 30x cannot escape the pin.
    pub fn client(&self, timeout: Duration) -> Result<Client, reqwest::Error> {
        let mut builder = ClientBuilder::new()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        if !self.literal_ip {
            builder = builder.resolve_to_addrs(&self.host, &self.addresses);
        }
        builder.build()
    }
}

/// Read a response body while enforcing the byte limit on every chunk. The
/// limit is checked before appending, so an absent or forged Content-Length
/// cannot make an oversized stream fully buffered.
pub async fn read_limited<S>(stream: S, limit: usize) -> Result<Bytes, BodyLimitError>
where
    S: Stream<Item = reqwest::Result<Bytes>>,
{
    let mut stream = Box::pin(stream);
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|cause| BodyLimitError::Read(cause.to_string()))?;
        if body.len().saturating_add(chunk.len()) > limit {
            return Err(BodyLimitError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(body))
}

pub async fn read_response_limited(
    response: reqwest::Response,
    limit: usize,
) -> Result<Bytes, BodyLimitError> {
    read_limited(response.bytes_stream(), limit).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    #[tokio::test]
    async fn a_chunked_body_over_the_limit_is_rejected_before_buffering_it_all() {
        let chunks = vec![
            Ok(Bytes::from_static(b"1234")),
            Ok(Bytes::from_static(b"5678")),
            Ok(Bytes::from_static(b"9")),
        ];
        let error = read_limited(stream::iter(chunks), 8).await.unwrap_err();
        assert_eq!(error, BodyLimitError::TooLarge);
    }

    #[tokio::test]
    async fn a_body_at_the_limit_is_accepted() {
        let chunks = vec![
            Ok(Bytes::from_static(b"1234")),
            Ok(Bytes::from_static(b"5678")),
        ];
        let body = read_limited(stream::iter(chunks), 8).await.unwrap();
        assert_eq!(body.as_ref(), b"12345678");
    }

    #[tokio::test]
    async fn a_private_or_non_https_target_is_rejected_before_any_connection() {
        assert_eq!(
            validate_public_https("https://127.0.0.1/agent")
                .await
                .unwrap_err(),
            "EXTERNAL_AGENT_URL_PRIVATE_ADDRESS"
        );
        assert_eq!(
            validate_public_https("http://example.com/agent")
                .await
                .unwrap_err(),
            "EXTERNAL_AGENT_URL_NOT_HTTPS"
        );
        assert_eq!(
            validate_public_https("https://user:pass@example.com/agent")
                .await
                .unwrap_err(),
            "EXTERNAL_AGENT_URL_INVALID"
        );
    }

    #[tokio::test]
    async fn a_public_ip_literal_is_accepted_without_dns() {
        let target = validate_public_https("https://8.8.8.8/agent")
            .await
            .unwrap();
        assert!(target.literal_ip);
        assert!(target.addresses.is_empty());
        assert_eq!(target.host, "8.8.8.8");
    }

    #[test]
    fn private_and_metadata_addresses_are_not_usable() {
        assert!(!usable_ip("::ffff:169.254.169.254".parse().unwrap()));
        assert!(!usable_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!usable_ip("::ffff:10.0.0.1".parse().unwrap()));
        assert!(!usable_ip("0.0.0.1".parse().unwrap()));
        assert!(!usable_ip("198.18.0.1".parse().unwrap()));
        assert!(!usable_ip("240.0.0.1".parse().unwrap()));
        assert!(!usable_ip("fec0::1".parse().unwrap()));
        assert!(!usable_ip("64:ff9b::a00:1".parse().unwrap()));
        assert!(!usable_ip("64:ff9b::7f00:1".parse().unwrap()));
        assert!(!usable_ip("203.0.113.10".parse().unwrap()));
        assert!(!usable_ip("192.0.2.1".parse().unwrap()));
        assert!(!usable_ip("198.51.100.1".parse().unwrap()));
        assert!(!usable_ip("2001:db8::1".parse().unwrap()));
        assert!(!usable_ip("100::1".parse().unwrap()));
        assert!(usable_ip("64:ff9b::808:808".parse().unwrap()));
        assert!(usable_ip("8.8.8.8".parse().unwrap()));
        assert!(usable_ip("2606:4700:4700::1111".parse().unwrap()));
        for address in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "::1",
            "fc00::1",
        ] {
            assert!(!usable_ip(address.parse().unwrap()), "{address}");
        }
    }
}
