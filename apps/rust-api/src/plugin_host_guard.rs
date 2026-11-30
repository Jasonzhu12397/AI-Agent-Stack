//! Public-host validation for self-service plugin endpoints.
//!
//! A tenant can point a plugin at any URL, so registration must prove the URL
//! is public HTTPS and that its DNS answers with public addresses. The
//! connector re-checks the same rule at call time, which bounds DNS-rebinding
//! between registration and invocation.

use std::net::{IpAddr, SocketAddr};

/// Validate a self-service plugin URL and prove its DNS is public.
pub async fn validate_public_url(
    value: &str,
    field: &str,
) -> Result<String, (&'static str, String)> {
    validate_public_endpoint(value, field)
        .await
        .map(|(url, _)| url)
}

/// Validate a public HTTPS endpoint and return the exact addresses that were
/// checked. Callers must connect to these addresses rather than resolving the
/// hostname again, otherwise a DNS-rebinding answer can swap in a private IP
/// between validation and the outbound connection.
pub async fn validate_public_endpoint(
    value: &str,
    field: &str,
) -> Result<(String, Vec<SocketAddr>), (&'static str, String)> {
    if value.is_empty() || value.len() > 900 {
        return Err((
            "PLUGIN_URL_INVALID",
            format!("{field} must be a valid HTTPS URL."),
        ));
    }
    let parsed = url::Url::parse(value)
        .map_err(|_| ("PLUGIN_URL_INVALID", format!("{field} is malformed.")))?;
    let port = parsed.port();
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || !matches!(port, None | Some(443))
    {
        return Err((
            "PLUGIN_URL_INVALID",
            format!("{field} must use public HTTPS on the default port, without URL credentials."),
        ));
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let host = host.trim_end_matches('.').to_string();
    if !valid_public_hostname(&host) {
        return Err((
            "PLUGIN_HOST_REJECTED",
            "The hostname is not a valid public DNS name.".to_string(),
        ));
    }
    let addresses = tokio::net::lookup_host((host.as_str(), 443))
        .await
        .map_err(|_| {
            (
                "PLUGIN_HOST_UNRESOLVED",
                format!("{field} host could not be resolved."),
            )
        })?;
    let mut resolved: Vec<SocketAddr> = addresses.collect();
    resolved.sort();
    resolved.dedup();
    if resolved.is_empty() {
        return Err((
            "PLUGIN_HOST_UNRESOLVED",
            format!("{field} host has no addresses."),
        ));
    }
    if resolved.iter().any(|address| !is_global_ip(&address.ip())) {
        return Err((
            "PLUGIN_HOST_REJECTED",
            format!("{field} resolves to a non-public address; SSRF protection blocked it."),
        ));
    }
    Ok((value.trim_end_matches('/').to_string(), resolved))
}

/// Read a response body with a hard byte cap. The cap is enforced while the
/// body is still streaming, so a hostile upstream cannot force the process to
/// buffer an unbounded response before the size check runs.
pub async fn read_limited_bytes(
    response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    use futures_util::StreamExt;
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| error.to_string())?;
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("response exceeds {max_bytes} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Build an HTTP client that connects only to the addresses already validated
/// for this URL, ignores proxy configuration, and never follows redirects.
/// Callers must reuse this client for every hop of one discovery operation.
pub fn pinned_client_builder(
    value: &str,
    addresses: &[SocketAddr],
) -> Result<reqwest::ClientBuilder, String> {
    let parsed = url::Url::parse(value).map_err(|error| error.to_string())?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "validated URL has no host".to_string())?;
    if addresses.is_empty() {
        return Err("validated URL has no pinned addresses".to_string());
    }
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    for address in addresses {
        builder = builder.resolve(host, *address);
    }
    Ok(builder)
}

fn valid_public_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || !host.contains('.') {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    })
}

/// The public-address predicate of the Python guard, expressed without an
/// unstable `IpAddr::is_global`.
pub fn is_global_ip(address: &IpAddr) -> bool {
    match address {
        IpAddr::V4(value) => is_global_v4(value),
        IpAddr::V6(value) => {
            if let Some(mapped) = value.to_ipv4_mapped() {
                return is_global_v4(&mapped);
            }
            let segments = value.segments();
            if value.is_loopback() || value.is_unspecified() || value.is_multicast() {
                return false;
            }
            if segments[0] & 0xfe00 == 0xfc00 || segments[0] & 0xffc0 == 0xfe80 {
                return false;
            }
            // Documentation, discard and benchmarking space.
            if segments[0] == 0x2001 && segments[1] == 0x0db8 {
                return false;
            }
            if segments[0] == 0x0100 && segments[1] == 0 {
                return false;
            }
            true
        }
    }
}

fn is_global_v4(value: &std::net::Ipv4Addr) -> bool {
    let octets = value.octets();
    if value.is_loopback()
        || value.is_private()
        || value.is_link_local()
        || value.is_broadcast()
        || value.is_documentation()
        || value.is_unspecified()
        || value.is_multicast()
    {
        return false;
    }
    // Carrier-grade NAT, benchmarking, reserved and 0/8 space.
    if octets[0] == 0
        || octets[0] == 127
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        || octets[0] >= 240
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn rejects_private_and_reserved_addresses() {
        for address in [
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3)),
            IpAddr::V4(Ipv4Addr::new(172, 16, 5, 4)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6("fd00::1".parse().unwrap()),
            IpAddr::V6("fe80::1".parse().unwrap()),
        ] {
            assert!(!is_global_ip(&address), "{address} must be rejected");
        }
    }

    #[test]
    fn accepts_public_addresses() {
        for address in [
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
            IpAddr::V6("2606:4700::1111".parse().unwrap()),
        ] {
            assert!(is_global_ip(&address), "{address} must be accepted");
        }
    }

    #[test]
    fn rejects_non_public_urls() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                assert_eq!(
                    validate_public_url("http://example.com", "url")
                        .await
                        .unwrap_err()
                        .0,
                    "PLUGIN_URL_INVALID"
                );
                assert_eq!(
                    validate_public_url("https://user:pw@example.com", "url")
                        .await
                        .unwrap_err()
                        .0,
                    "PLUGIN_URL_INVALID"
                );
                assert_eq!(
                    validate_public_url("https://example.com:8443", "url")
                        .await
                        .unwrap_err()
                        .0,
                    "PLUGIN_URL_INVALID"
                );
                assert_eq!(
                    validate_public_url("https://127.0.0.1", "url")
                        .await
                        .unwrap_err()
                        .0,
                    "PLUGIN_HOST_REJECTED"
                );
                assert_eq!(
                    validate_public_url("https://localhost", "url")
                        .await
                        .unwrap_err()
                        .0,
                    "PLUGIN_HOST_REJECTED"
                );
            });
    }
}
