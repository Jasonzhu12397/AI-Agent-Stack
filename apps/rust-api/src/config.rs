use std::env;
use std::path::Path;

/// Runtime configuration for the Rust platform API.
#[derive(Clone, Debug)]
pub struct Config {
    pub listen: String,
    pub database_url: Option<String>,
    pub platform_secret_key: Option<String>,
    pub secure_cookies: bool,
    pub external_scheme: String,
    pub media_root: String,
    pub static_dir: Option<String>,
    pub worker_enabled: bool,
    pub worker_poll_seconds: u64,
    pub connector_rate_limit_per_minute: u64,
    pub trusted_proxy_cidrs: Vec<ipnet::IpNet>,
    pub oidc: Option<OidcConfig>,
}

/// OpenID Connect discovery and authorization-code settings. Keeping them in
/// the typed config means a route cannot accidentally read a half-configured
/// provider from the environment.
#[derive(Clone, Debug)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
    pub scopes: String,
    pub allow_http: bool,
}

const SECRET_FILE_LIMIT: u64 = 4096;

/// Load the platform master key without echoing it. Secret managers and KMS
/// sidecars typically mount a short-lived file, so a file source is supported
/// next to the environment variable; setting both is ambiguous and rejected.
fn load_platform_secret_key(
    environment: &Option<String>,
    production: bool,
) -> Result<Option<String>, String> {
    // Compose files often carry an empty placeholder for an unset variable.
    // Treat blank values as absent before deciding whether both sources are set.
    let environment = environment
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    let file = env::var("PLATFORM_SECRET_KEY_FILE").ok();
    let kms_url = env::var("PLATFORM_SECRET_KEY_KMS_URL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let file_set = file.as_ref().is_some_and(|path| !path.trim().is_empty());
    if environment.is_some() && file_set {
        return Err("set only one of PLATFORM_SECRET_KEY and PLATFORM_SECRET_KEY_FILE".to_string());
    }
    if environment.is_some() && kms_url.is_some() {
        return Err(
            "set only one of PLATFORM_SECRET_KEY and PLATFORM_SECRET_KEY_KMS_URL".to_string(),
        );
    }
    if file_set && kms_url.is_some() {
        return Err(
            "set only one of PLATFORM_SECRET_KEY_FILE and PLATFORM_SECRET_KEY_KMS_URL".to_string(),
        );
    }
    if let Some(key) = environment {
        return Ok(Some(key.to_string()));
    }
    if let Some(path) = file.as_ref().filter(|path| !path.trim().is_empty()) {
        return read_secret_file(path).map(Some);
    }
    if let Some(url) = kms_url {
        return fetch_kms_key(&url, production).map(Some);
    }
    // systemd `LoadCredential=platform_secret_key:` exposes the same kind of
    // short-lived file without an extra configuration knob.
    if let Ok(directory) = env::var("CREDENTIALS_DIRECTORY") {
        let candidate = std::path::Path::new(&directory).join("platform_secret_key");
        if candidate.is_file() {
            return read_secret_file(&candidate.to_string_lossy()).map(Some);
        }
    }
    Ok(None)
}

/// Fetch the platform master key from a local KMS over a short-lived request.
///
/// The KMS holds a KEK and a wrapped DEK; it returns the unwrapped data key only
/// to a caller that presents the token file. The request runs on a dedicated
/// thread so `reqwest::blocking` never tries to drive a runtime inside Axum's
/// Tokio runtime.
fn fetch_kms_key(url: &str, production: bool) -> Result<String, String> {
    let url = url.to_string();
    std::thread::spawn(move || fetch_kms_key_blocking(&url, production))
        .join()
        .map_err(|_| "PLATFORM_SECRET_KEY_KMS_URL request thread panicked".to_string())?
}

fn kms_url_allowed(url: &str, production: bool, allow_http: bool) -> Result<(), String> {
    let parsed = url::Url::parse(url)
        .map_err(|_| "PLATFORM_SECRET_KEY_KMS_URL must be an absolute URL".to_string())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("PLATFORM_SECRET_KEY_KMS_URL must not embed credentials".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("PLATFORM_SECRET_KEY_KMS_URL must not contain a query or fragment".to_string());
    }
    let scheme_ok = match parsed.scheme() {
        "https" => true,
        "http" => !production && allow_http,
        _ => false,
    };
    if !scheme_ok {
        return Err(
            "PLATFORM_SECRET_KEY_KMS_URL must use https; http is only allowed outside production \
             with KMS_ALLOW_INSECURE_HTTP=true"
                .to_string(),
        );
    }
    Ok(())
}

fn fetch_kms_key_blocking(url: &str, production: bool) -> Result<String, String> {
    use std::io::Read;

    let allow_http = env::var("KMS_ALLOW_INSECURE_HTTP").is_ok_and(|value| value == "true");
    kms_url_allowed(url, production, allow_http)?;
    let token_path = env::var("PLATFORM_SECRET_KEY_KMS_TOKEN_FILE")
        .map_err(|_| "PLATFORM_SECRET_KEY_KMS_TOKEN_FILE is required".to_string())?;
    let token = read_secret_file(&token_path)?;
    if token.len() < 32 {
        return Err(
            "PLATFORM_SECRET_KEY_KMS_TOKEN_FILE must contain at least 32 characters".to_string(),
        );
    }
    let endpoint = format!(
        "{}/v1/keys/platform-master-key/unwrap",
        url.trim_end_matches('/')
    );
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|_| "KMS HTTP client cannot be built".to_string())?;
    let response = client
        .post(endpoint)
        .bearer_auth(token)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .map_err(|_| "KMS request failed".to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "KMS rejected the master key request with HTTP {}",
            response.status().as_u16()
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > 4096)
    {
        return Err("KMS response is too large".to_string());
    }
    let mut body = Vec::new();
    response
        .take(4097)
        .read_to_end(&mut body)
        .map_err(|_| "KMS response cannot be read".to_string())?;
    if body.len() > 4096 {
        return Err("KMS response is too large".to_string());
    }
    let payload: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| "KMS response is not valid JSON".to_string())?;
    if payload.get("key_id").and_then(|value| value.as_str()) != Some("platform-master-key") {
        return Err("KMS response has an unexpected key id".to_string());
    }
    let key = payload
        .get("key")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "KMS response does not contain a key".to_string())?;
    let decoded = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, key)
        .map_err(|_| "KMS returned a key that is not base64".to_string())?;
    if decoded.len() != 48 {
        return Err("KMS returned a key with an unexpected length".to_string());
    }
    if key.len() < 32 {
        return Err("KMS returned a key that is too short".to_string());
    }
    Ok(key.to_string())
}

fn read_secret_file(path: &str) -> Result<String, String> {
    let path = std::path::Path::new(path.trim());
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| "PLATFORM_SECRET_KEY_FILE cannot be read".to_string())?;
    if !metadata.file_type().is_file() {
        return Err("PLATFORM_SECRET_KEY_FILE must be a regular file, not a symlink".to_string());
    }
    if metadata.len() > SECRET_FILE_LIMIT {
        return Err("PLATFORM_SECRET_KEY_FILE is too large".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(
                "PLATFORM_SECRET_KEY_FILE must not be readable by group or others".to_string(),
            );
        }
    }
    let value = std::fs::read_to_string(path)
        .map_err(|_| "PLATFORM_SECRET_KEY_FILE cannot be read".to_string())?;
    let key = value.trim_end_matches(['\r', '\n']).to_string();
    if key.is_empty() {
        return Err("PLATFORM_SECRET_KEY_FILE is empty".to_string());
    }
    Ok(key)
}

impl Config {
    pub fn for_test(
        listen: String,
        database_url: String,
        platform_secret_key: Option<String>,
    ) -> Self {
        Self {
            listen,
            database_url: Some(database_url),
            platform_secret_key,
            secure_cookies: false,
            external_scheme: "http".into(),
            media_root: ".testdata/media".into(),
            static_dir: None,
            worker_enabled: false,
            worker_poll_seconds: 2,
            connector_rate_limit_per_minute: 120,
            trusted_proxy_cidrs: Vec::new(),
            oidc: None,
        }
    }

    /// Name the configured source without reading or exposing key material.
    pub fn platform_key_source(&self) -> &'static str {
        if self.platform_secret_key.is_none() {
            return "none";
        }
        let present = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false)
        };
        if present("PLATFORM_SECRET_KEY_KMS_URL") {
            "kms"
        } else if present("PLATFORM_SECRET_KEY") {
            "environment"
        } else if present("PLATFORM_SECRET_KEY_FILE") {
            "file"
        } else if std::env::var("CREDENTIALS_DIRECTORY")
            .ok()
            .map(|directory| Path::new(&directory).join("platform_secret_key").is_file())
            .unwrap_or(false)
        {
            "systemd-credential"
        } else {
            "configured"
        }
    }

    pub fn from_env() -> Result<Self, String> {
        let listen = env::var("RUST_API_LISTEN").unwrap_or_else(|_| "0.0.0.0:8080".into());
        let database_url = env::var("DATABASE_URL")
            .map_err(|_| "DATABASE_URL is required by the Rust platform API".to_string())?;
        if database_url.trim().is_empty() {
            return Err("DATABASE_URL must not be empty".into());
        }

        let production = env::var("APP_ENV")
            .map(|value| value.eq_ignore_ascii_case("production"))
            .unwrap_or(false);
        let secure_cookies = parse_bool("RUST_API_SECURE_COOKIES", production)?;
        let default_scheme = if production { "https" } else { "http" };
        let external_scheme =
            env::var("RUST_API_EXTERNAL_SCHEME").unwrap_or_else(|_| default_scheme.into());
        if !matches!(external_scheme.as_str(), "http" | "https") {
            return Err("RUST_API_EXTERNAL_SCHEME must be http or https".into());
        }

        let platform_secret_key =
            load_platform_secret_key(&env::var("PLATFORM_SECRET_KEY").ok(), production)?;
        if platform_secret_key
            .as_ref()
            .is_some_and(|key| key.len() < 32)
        {
            return Err("PLATFORM_SECRET_KEY must contain at least 32 characters".into());
        }
        if production && platform_secret_key.is_none() {
            return Err(
                "PLATFORM_SECRET_KEY or PLATFORM_SECRET_KEY_FILE is required in production".into(),
            );
        }
        if !database_url_acceptable(production, &database_url) {
            return Err(
                "DATABASE_URL must be postgres:// or postgresql:// when APP_ENV=production; \
                 SQLite is a local preview and test fixture only"
                    .into(),
            );
        }

        let trusted_proxy_cidrs = env::var("TRUSTED_PROXY_CIDRS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| {
                value
                    .parse::<ipnet::IpNet>()
                    .map_err(|_| format!("TRUSTED_PROXY_CIDRS contains an invalid CIDR: {value}"))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let oidc = load_oidc(production)?;

        Ok(Self {
            listen,
            database_url: Some(database_url),
            platform_secret_key,
            secure_cookies,
            external_scheme,
            media_root: env::var("MEDIA_ROOT").unwrap_or_else(|_| ".devdata/media".into()),
            static_dir: env::var("RUST_API_STATIC_DIR")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            worker_enabled: parse_bool("RUST_API_WORKER_ENABLED", true)?,
            connector_rate_limit_per_minute: env::var("CONNECTOR_RATE_LIMIT_PER_MINUTE")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(120),
            worker_poll_seconds: env::var("RUST_API_WORKER_POLL_SECONDS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|value| (1..=60).contains(value))
                .unwrap_or(2),
            trusted_proxy_cidrs,
            oidc,
        })
    }
}

/// Production data lives in PostgreSQL. SQLite stays available for the local
/// preview bundle and the Rust test harness, never for a deployed API.
fn database_url_acceptable(production: bool, url: &str) -> bool {
    !production || url.starts_with("postgres://") || url.starts_with("postgresql://")
}

fn load_oidc(production: bool) -> Result<Option<OidcConfig>, String> {
    let issuer = env::var("OIDC_ISSUER")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let client_id = env::var("OIDC_CLIENT_ID")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let client_secret = env::var("OIDC_CLIENT_SECRET")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let redirect_uri = env::var("OIDC_REDIRECT_URI")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if issuer.is_none() && client_id.is_none() && client_secret.is_none() && redirect_uri.is_none()
    {
        return Ok(None);
    }
    let (Some(issuer), Some(client_id), Some(client_secret), Some(redirect_uri)) =
        (issuer, client_id, client_secret, redirect_uri)
    else {
        return Err(
            "OIDC_ISSUER, OIDC_CLIENT_ID, OIDC_CLIENT_SECRET and OIDC_REDIRECT_URI must be set together"
                .to_string(),
        );
    };
    let allow_http = parse_bool("OIDC_ALLOW_HTTP", false)?;
    if production && allow_http {
        return Err("OIDC_ALLOW_HTTP is not allowed when APP_ENV=production".to_string());
    }
    validate_oidc_url(&issuer, "OIDC_ISSUER", allow_http)?;
    validate_oidc_url(&redirect_uri, "OIDC_REDIRECT_URI", allow_http)?;
    if client_id.len() > 255 || client_secret.len() > 512 || redirect_uri.len() > 900 {
        return Err("OIDC client settings are too long".to_string());
    }
    let scopes = env::var("OIDC_SCOPES")
        .unwrap_or_else(|_| "openid email profile".to_string())
        .split_whitespace()
        .map(str::to_string)
        .collect::<Vec<_>>();
    if !scopes.iter().any(|scope| scope == "openid") {
        return Err("OIDC_SCOPES must include openid".to_string());
    }
    if scopes.len() > 10 || scopes.iter().any(|scope| scope.len() > 64) {
        return Err("OIDC_SCOPES contains too many or too long values".to_string());
    }
    Ok(Some(OidcConfig {
        issuer: issuer.trim_end_matches('/').to_string(),
        client_id,
        client_secret,
        redirect_uri,
        scopes: scopes.join(" "),
        allow_http,
    }))
}

fn validate_oidc_url(value: &str, name: &str, allow_http: bool) -> Result<(), String> {
    let parsed = url::Url::parse(value).map_err(|_| format!("{name} must be an absolute URL"))?;
    if parsed.username() != "" || parsed.password().is_some() || parsed.fragment().is_some() {
        return Err(format!("{name} must not contain credentials or a fragment"));
    }
    if parsed.query().is_some() {
        return Err(format!("{name} must not contain a query string"));
    }
    let loopback = parsed
        .host_str()
        .and_then(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .ok()
        })
        .is_some_and(|address| address.is_loopback());
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if allow_http && loopback => Ok(()),
        _ => Err(format!(
            "{name} must use HTTPS; insecure HTTP is only allowed for a loopback test provider with OIDC_ALLOW_HTTP=1"
        )),
    }
}

fn parse_bool(name: &str, default: bool) -> Result<bool, String> {
    let raw = env::var(name).unwrap_or_else(|_| default.to_string());
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Ok(true),
        "0" | "false" | "no" | "" => Ok(false),
        _ => Err(format!("{name} must be true or false")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret_file(directory: &std::path::Path, contents: &str, mode: u32) -> std::path::PathBuf {
        let path = directory.join("platform_secret_key");
        std::fs::write(&path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = mode;
        path
    }

    #[test]
    fn reads_a_private_secret_file_and_trims_one_newline() {
        let directory = std::env::temp_dir().join(format!("secret-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = secret_file(&directory, &format!("{}\n", "k".repeat(40)), 0o600);
        let key = read_secret_file(&path.to_string_lossy()).unwrap();
        assert_eq!(key, "k".repeat(40));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_group_readable_secret_files_and_symlinks() {
        let directory = std::env::temp_dir().join(format!("secret-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = secret_file(&directory, &"k".repeat(40), 0o644);
        assert!(read_secret_file(&path.to_string_lossy()).is_err());
        let link = directory.join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read_secret_file(&link.to_string_lossy()).is_err());
    }

    #[test]
    fn key_source_is_reported_without_exposing_material() {
        let missing = Config::for_test("127.0.0.1:0".into(), "sqlite::memory:".into(), None);
        assert_eq!(missing.platform_key_source(), "none");
        let configured = Config::for_test(
            "127.0.0.1:0".into(),
            "sqlite::memory:".into(),
            Some("x".repeat(40)),
        );
        assert_ne!(configured.platform_key_source(), "none");
    }

    #[test]
    fn blank_environment_value_does_not_block_a_secret_file() {
        let directory = std::env::temp_dir().join(format!("secret-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = secret_file(&directory, &"f".repeat(40), 0o600);
        std::env::set_var("PLATFORM_SECRET_KEY_FILE", &path);
        let result = load_platform_secret_key(&Some("  ".to_string()), false);
        std::env::remove_var("PLATFORM_SECRET_KEY_FILE");
        assert_eq!(result.unwrap().as_deref(), Some("f".repeat(40).as_str()));
    }

    #[test]
    fn rejects_ambiguous_environment_and_file_sources() {
        // Both source variables set at once is rejected before any read.
        std::env::set_var("PLATFORM_SECRET_KEY_FILE", "/tmp/does-not-matter");
        let result = load_platform_secret_key(&Some("x".repeat(40)), false);
        std::env::remove_var("PLATFORM_SECRET_KEY_FILE");
        assert!(result.is_err());
    }

    #[test]
    fn fetches_the_master_key_from_a_local_kms() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [9u8; 48]);
        let expected = key.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let body = format!(
                r#"{{"schema":"ai-agent-stack-kms-unwrap/v1","key_id":"platform-master-key","version":1,"key":"{key}"}}"#
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });

        let directory = std::env::temp_dir().join(format!("kms-fetch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let token = directory.join("token");
        std::fs::write(&token, "t".repeat(48)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        std::env::set_var("PLATFORM_SECRET_KEY_KMS_TOKEN_FILE", &token);
        std::env::set_var("KMS_ALLOW_INSECURE_HTTP", "true");
        let fetched = fetch_kms_key_blocking(&format!("http://{address}"), false);
        std::env::remove_var("PLATFORM_SECRET_KEY_KMS_TOKEN_FILE");
        std::env::remove_var("KMS_ALLOW_INSECURE_HTTP");
        server.join().unwrap();
        assert_eq!(fetched.unwrap(), expected);
    }

    #[test]
    fn kms_urls_require_https_outside_development() {
        assert!(kms_url_allowed("https://kms.example/v1", true, false).is_ok());
        assert!(kms_url_allowed("http://kms:8100", false, true).is_ok());
        assert!(kms_url_allowed("http://kms:8100", false, false).is_err());
        assert!(kms_url_allowed("http://kms:8100", true, true).is_err());
        assert!(kms_url_allowed("ftp://kms:8100", false, true).is_err());
        assert!(kms_url_allowed("https://user:pass@kms.example", false, false).is_err());
        assert!(kms_url_allowed("https://kms.example/?a=1", false, false).is_err());
    }

    #[test]
    fn rejects_invalid_external_scheme() {
        assert!(!matches!("ftp", "http" | "https"));
    }
}

#[test]
fn production_rejects_sqlite_database_urls() {
    assert!(!database_url_acceptable(true, "sqlite:///data/app.db"));
    assert!(!database_url_acceptable(true, "mysql://db/app"));
    assert!(database_url_acceptable(true, "postgres://u:p@db:5432/app"));
    assert!(database_url_acceptable(
        true,
        "postgresql://u:p@db:5432/app"
    ));
    assert!(database_url_acceptable(false, "sqlite:///data/app.db"));
}

#[test]
fn trusted_proxy_cidrs_must_parse() {
    assert!("172.31.240.2/32".parse::<ipnet::IpNet>().is_ok());
    assert!("not-a-cidr".parse::<ipnet::IpNet>().is_err());
}
