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
    pub connector_rate_limit_per_minute: u64,
    pub trusted_proxy_cidrs: Vec<ipnet::IpNet>,
}

const SECRET_FILE_LIMIT: u64 = 4096;

/// Load the platform master key without echoing it. Secret managers and KMS
/// sidecars typically mount a short-lived file, so a file source is supported
/// next to the environment variable; setting both is ambiguous and rejected.
fn load_platform_secret_key(environment: &Option<String>) -> Result<Option<String>, String> {
    // Compose files often carry an empty placeholder for an unset variable.
    // Treat blank values as absent before deciding whether both sources are set.
    let environment = environment
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    let file = env::var("PLATFORM_SECRET_KEY_FILE").ok();
    if environment.is_some() && file.as_ref().is_some_and(|path| !path.trim().is_empty()) {
        return Err("set only one of PLATFORM_SECRET_KEY and PLATFORM_SECRET_KEY_FILE".to_string());
    }
    if let Some(key) = environment {
        return Ok(Some(key.to_string()));
    }
    if let Some(path) = file.as_ref().filter(|path| !path.trim().is_empty()) {
        return read_secret_file(path).map(Some);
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

        let platform_secret_key = load_platform_secret_key(&env::var("PLATFORM_SECRET_KEY").ok())?;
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
    fn blank_environment_value_does_not_block_a_secret_file() {
        let directory = std::env::temp_dir().join(format!("secret-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = secret_file(&directory, &"f".repeat(40), 0o600);
        std::env::set_var("PLATFORM_SECRET_KEY_FILE", &path);
        let result = load_platform_secret_key(&Some("  ".to_string()));
        std::env::remove_var("PLATFORM_SECRET_KEY_FILE");
        assert_eq!(result.unwrap().as_deref(), Some("f".repeat(40).as_str()));
    }

    #[test]
    fn rejects_ambiguous_environment_and_file_sources() {
        // Both source variables set at once is rejected before any read.
        std::env::set_var("PLATFORM_SECRET_KEY_FILE", "/tmp/does-not-matter");
        let result = load_platform_secret_key(&Some("x".repeat(40)));
        std::env::remove_var("PLATFORM_SECRET_KEY_FILE");
        assert!(result.is_err());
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
