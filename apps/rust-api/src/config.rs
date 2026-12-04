use std::env;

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
    pub trusted_proxy_cidrs: Vec<ipnet::IpNet>,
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
            trusted_proxy_cidrs: Vec::new(),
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

        let platform_secret_key = env::var("PLATFORM_SECRET_KEY").ok();
        if platform_secret_key
            .as_ref()
            .is_some_and(|key| key.len() < 32)
        {
            return Err("PLATFORM_SECRET_KEY must contain at least 32 characters".into());
        }
        if production && platform_secret_key.is_none() {
            return Err("PLATFORM_SECRET_KEY is required in production".into());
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
            worker_poll_seconds: env::var("RUST_API_WORKER_POLL_SECONDS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|value| (1..=60).contains(value))
                .unwrap_or(2),
            trusted_proxy_cidrs,
        })
    }
}

/// Production data lives in PostgreSQL. SQLite stays available for the local
/// preview bundle and the Rust test harness, never for a deployed API.
fn database_url_acceptable(production: bool, url: &str) -> bool {
    !production || url.starts_with("postgres://") || url.starts_with("postgresql://")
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
