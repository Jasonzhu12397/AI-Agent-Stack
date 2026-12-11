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
            !(value.is_private()
                || value.is_loopback()
                || value.is_link_local()
                || value.is_broadcast()
                || value.is_unspecified()
                || value.is_multicast()
                || (value.octets()[0] == 100 && (64..=127).contains(&value.octets()[1])))
        }
        IpAddr::V6(value) => {
            !(value.is_loopback()
                || value.is_unspecified()
                || value.is_multicast()
                || value.is_unique_local()
                || value.is_unicast_link_local())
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
    if let Ok(address) = host.parse::<IpAddr>() {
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
        let target = validate_public_https("https://203.0.113.10/agent")
            .await
            .unwrap();
        assert!(target.literal_ip);
        assert!(target.addresses.is_empty());
        assert_eq!(target.host, "203.0.113.10");
    }

    #[test]
    fn private_and_metadata_addresses_are_not_usable() {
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
        assert!(usable_ip("203.0.113.10".parse().unwrap()));
    }
}
