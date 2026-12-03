//! One policy for every model provider URL.
//!
//! Provider creation and chat preflight used to validate endpoints with two
//! separate copies of the same idea, so a URL accepted at creation could still
//! be refused at request time with a different reason. This module is the
//! single decision point: remote providers must be HTTPS on an allowlisted
//! host, local model servers must be HTTP on an allowlisted host, and no URL
//! may smuggle credentials, a query, a fragment or a non-standard HTTPS port.

use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    Malformed,
    MissingHost,
    UnsupportedScheme,
    HostNotAllowlisted,
    EmbeddedCredentials,
    QueryOrFragment,
    NonStandardPort,
}

impl Violation {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Malformed => "malformed_url",
            Self::MissingHost => "missing_host",
            Self::UnsupportedScheme => "unsupported_scheme",
            Self::HostNotAllowlisted => "host_not_allowlisted",
            Self::EmbeddedCredentials => "embedded_credentials",
            Self::QueryOrFragment => "query_or_fragment",
            Self::NonStandardPort => "non_standard_port",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Malformed => "Enter a valid provider URL.",
            Self::MissingHost => "The provider URL has no host.",
            Self::UnsupportedScheme => {
                "Use HTTPS with MODEL_PROVIDER_ALLOWED_HOSTS for remote providers, or HTTP with LOCAL_MODEL_ALLOWED_HOSTS for local model servers."
            }
            Self::HostNotAllowlisted => {
                "The provider host is not in MODEL_PROVIDER_ALLOWED_HOSTS or LOCAL_MODEL_ALLOWED_HOSTS."
            }
            Self::EmbeddedCredentials => {
                "The provider URL must not embed a username or password; use credential_ref."
            }
            Self::QueryOrFragment => {
                "The provider URL must not contain a query string or fragment."
            }
            Self::NonStandardPort => {
                "Remote HTTPS providers must use port 443 or omit the port."
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verdict {
    pub local_http: bool,
}

pub fn allowed_hosts(value: &str) -> HashSet<String> {
    value
        .split(',')
        .map(|entry| entry.trim().to_ascii_lowercase())
        .filter(|entry| !entry.is_empty())
        .collect()
}

/// Validate a provider base URL against the two allowlists. `remote` is the raw
/// `MODEL_PROVIDER_ALLOWED_HOSTS` value and `local` the raw
/// `LOCAL_MODEL_ALLOWED_HOSTS` value so callers cannot drift on parsing.
pub fn validate(base_url: &str, remote: &str, local: &str) -> Result<Verdict, Violation> {
    let parsed = url::Url::parse(base_url).map_err(|_| Violation::Malformed)?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err(Violation::UnsupportedScheme);
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host.is_empty() {
        return Err(Violation::MissingHost);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Violation::EmbeddedCredentials);
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(Violation::QueryOrFragment);
    }
    let local_http = match parsed.scheme() {
        "https" => {
            if !allowed_hosts(remote).contains(&host) {
                return Err(Violation::HostNotAllowlisted);
            }
            if parsed.port().is_some() && parsed.port() != Some(443) {
                return Err(Violation::NonStandardPort);
            }
            false
        }
        "http" => {
            if !allowed_hosts(local).contains(&host) {
                return Err(Violation::HostNotAllowlisted);
            }
            true
        }
        _ => return Err(Violation::UnsupportedScheme),
    };
    Ok(Verdict { local_http })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_endpoints_need_https_and_an_allowlisted_host() {
        assert!(validate("https://api.example.com/v1", "api.example.com", "").is_ok());
        assert_eq!(
            validate("https://internal.example.com/v1", "api.example.com", ""),
            Err(Violation::HostNotAllowlisted)
        );
        assert_eq!(
            validate("http://api.example.com/v1", "api.example.com", ""),
            Err(Violation::HostNotAllowlisted)
        );
    }

    #[test]
    fn local_endpoints_need_http_and_a_local_allowlist() {
        let verdict = validate("http://127.0.0.1:11434/v1", "", "127.0.0.1").unwrap();
        assert!(verdict.local_http);
        assert_eq!(
            validate("https://127.0.0.1:11434/v1", "127.0.0.1", "127.0.0.1"),
            Err(Violation::NonStandardPort)
        );
        assert_eq!(
            validate("http://169.254.169.254/latest/meta-data", "", ""),
            Err(Violation::HostNotAllowlisted)
        );
    }

    #[test]
    fn metadata_and_malformed_endpoints_never_pass() {
        assert_eq!(
            validate("https://169.254.169.254/latest/meta-data", "", ""),
            Err(Violation::HostNotAllowlisted)
        );
        assert_eq!(validate("not a url", "", ""), Err(Violation::Malformed));
        assert_eq!(
            validate("file:///etc/passwd", "", ""),
            Err(Violation::UnsupportedScheme)
        );
    }

    #[test]
    fn urls_may_not_embed_credentials_a_query_or_a_fragment() {
        assert_eq!(
            validate(
                "https://user:secret@api.example.com/v1",
                "api.example.com",
                ""
            ),
            Err(Violation::EmbeddedCredentials)
        );
        assert_eq!(
            validate("https://api.example.com/v1?token=x", "api.example.com", ""),
            Err(Violation::QueryOrFragment)
        );
        assert_eq!(
            validate("https://api.example.com/v1#frag", "api.example.com", ""),
            Err(Violation::QueryOrFragment)
        );
    }

    #[test]
    fn https_must_not_use_a_non_standard_port() {
        assert_eq!(
            validate("https://api.example.com:8443/v1", "api.example.com", ""),
            Err(Violation::NonStandardPort)
        );
        assert!(validate("https://api.example.com:443/v1", "api.example.com", "").is_ok());
    }
}
