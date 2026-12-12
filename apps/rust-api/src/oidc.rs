#![allow(clippy::result_large_err)]

//! OpenID Connect authorization-code login with PKCE.
//!
//! Password login and SSO share the same session issuer. A login starts by
//! storing a single-use state row keyed by a hash, sets a browser-bound state
//! cookie, then exchanges the code at the discovered token endpoint. The ID
//! token is verified against the provider JWKS before any account is linked.
//! Accounts are linked only to an existing active platform user with the same
//! verified email; this endpoint never self-provisions an account.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rsa::pkcs1v15::{Signature, VerifyingKey};
use rsa::sha2::Sha256 as RsaSha256;
use rsa::signature::Verifier;
use rsa::BoxedUint;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{AnyPool, Row};

use crate::audit::{record_auth_event, AuthAudit};
use crate::config::OidcConfig;
use crate::proxy::AppState;

const STATE_COOKIE: &str = "oidc_state";
const STATE_TTL_SECONDS: i64 = 600;
const DISCOVERY_TTL_SECONDS: u64 = 600;
const MAX_JSON_BYTES: usize = 512 * 1024;
const MAX_TOKEN_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug)]
struct Provider {
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    token_auth_methods: Vec<String>,
}

#[derive(Clone)]
struct CachedProvider {
    fetched_at: u64,
    provider: Provider,
}

static PROVIDER_CACHE: OnceLock<Mutex<HashMap<String, CachedProvider>>> = OnceLock::new();

#[derive(Deserialize)]
pub struct StartQuery {
    next: Option<String>,
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or(0)
}

fn oidc_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "detail": message }))).into_response()
}

fn sha256_hex(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn random_token(bytes: usize) -> String {
    // UUIDv4 supplies 122 random bits; two values give a 244-bit verifier and
    // a 122-bit state/nonce, which is sufficient for a short-lived flow.
    let mut output = String::with_capacity(bytes * 2);
    while output.len() < bytes {
        output.push_str(&uuid::Uuid::new_v4().simple().to_string());
    }
    output.truncate(bytes);
    output
}

fn secure_cookie(value: &str, secure: bool) -> String {
    format!(
        "{STATE_COOKIE}={value}; Path=/api/v1/auth/oidc/; HttpOnly; SameSite=Lax; Max-Age={STATE_TTL_SECONDS}{}",
        if secure { "; Secure" } else { "" }
    )
}

fn clear_state_cookie(secure: bool) -> String {
    format!(
        "{STATE_COOKIE}=; Path=/api/v1/auth/oidc/; HttpOnly; SameSite=Lax; Max-Age=0{}",
        if secure { "; Secure" } else { "" }
    )
}

fn valid_return_to(value: Option<&str>) -> String {
    value
        .filter(|value| {
            value.starts_with('/')
                && !value.starts_with("//")
                && !value.contains('\\')
                && value.is_ascii()
                && !value.chars().any(char::is_whitespace)
                && !value.chars().any(char::is_control)
                && value.len() <= 512
        })
        .unwrap_or("/")
        .to_string()
}

fn provider_config(state: &AppState) -> Result<OidcConfig, Response> {
    state
        .config
        .oidc
        .clone()
        .ok_or_else(|| oidc_error(StatusCode::NOT_FOUND, "OpenID Connect is not configured."))
}

fn loopback_http_allowed(value: &str, allow_http: bool) -> bool {
    if !allow_http {
        return false;
    }
    let Ok(parsed) = url::Url::parse(value) else {
        return false;
    };
    parsed.scheme() == "http"
        && parsed
            .host_str()
            .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|address| address.is_loopback())
}

async fn endpoint_client(value: &str, allow_http: bool) -> Result<reqwest::Client, String> {
    if value.starts_with("https://") {
        let target = crate::safe_http::validate_public_https(value)
            .await
            .map_err(|code| format!("OIDC endpoint rejected: {code}"))?;
        return target
            .client(Duration::from_secs(10))
            .map_err(|error| error.to_string());
    }
    if loopback_http_allowed(value, allow_http) {
        return reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|error| error.to_string());
    }
    Err("OIDC endpoint must use public HTTPS".to_string())
}

async fn fetch_json(value: &str, allow_http: bool, limit: usize) -> Result<Value, String> {
    let client = endpoint_client(value, allow_http).await?;
    let response = client
        .get(value)
        .header(header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("OIDC endpoint returned HTTP {}", response.status()));
    }
    let body = crate::safe_http::read_response_limited(response, limit)
        .await
        .map_err(|error| match error {
            crate::safe_http::BodyLimitError::TooLarge => "OIDC response is too large".to_string(),
            crate::safe_http::BodyLimitError::Read(message) => message,
        })?;
    serde_json::from_slice(&body).map_err(|error| format!("OIDC response is not JSON: {error}"))
}

async fn discover(config: &OidcConfig) -> Result<Provider, String> {
    let now = unix_now() as u64;
    if let Ok(cache) = PROVIDER_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
    {
        if let Some(entry) = cache.get(&config.issuer) {
            if now.saturating_sub(entry.fetched_at) < DISCOVERY_TTL_SECONDS {
                return Ok(entry.provider.clone());
            }
        }
    }
    let url = format!(
        "{}/.well-known/openid-configuration",
        config.issuer.trim_end_matches('/')
    );
    let document = fetch_json(&url, config.allow_http, MAX_JSON_BYTES).await?;
    let issuer = document
        .get("issuer")
        .and_then(Value::as_str)
        .ok_or("OIDC discovery has no issuer")?;
    if issuer.trim_end_matches('/') != config.issuer {
        return Err("OIDC discovery issuer does not match OIDC_ISSUER".to_string());
    }
    let authorization_endpoint =
        required_endpoint(&document, "authorization_endpoint", config.allow_http)?;
    let token_endpoint = required_endpoint(&document, "token_endpoint", config.allow_http)?;
    let jwks_uri = required_endpoint(&document, "jwks_uri", config.allow_http)?;
    let token_auth_methods = document
        .get("token_endpoint_auth_methods_supported")
        .and_then(Value::as_array)
        .map(|methods| {
            methods
                .iter()
                .filter_map(Value::as_str)
                .filter(|method| {
                    *method == "client_secret_basic" || *method == "client_secret_post"
                })
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let provider = Provider {
        authorization_endpoint,
        token_endpoint,
        jwks_uri,
        token_auth_methods,
    };
    if let Ok(mut cache) = PROVIDER_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
    {
        cache.insert(
            config.issuer.clone(),
            CachedProvider {
                fetched_at: now,
                provider: provider.clone(),
            },
        );
    }
    Ok(provider)
}

fn required_endpoint(document: &Value, field: &str, allow_http: bool) -> Result<String, String> {
    let value = document
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("OIDC discovery has no {field}"))?;
    let parsed = url::Url::parse(value).map_err(|_| format!("OIDC {field} is not a URL"))?;
    if parsed.username() != "" || parsed.password().is_some() || parsed.fragment().is_some() {
        return Err(format!("OIDC {field} contains credentials or a fragment"));
    }
    if parsed.scheme() != "https" && !loopback_http_allowed(value, allow_http) {
        return Err(format!("OIDC {field} must use HTTPS"));
    }
    Ok(value.to_string())
}

fn random_state() -> String {
    random_token(32)
}

fn random_verifier() -> String {
    random_token(64)
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn authorized_url(
    provider: &Provider,
    config: &OidcConfig,
    state: &str,
    nonce: &str,
    verifier: &str,
) -> Result<String, String> {
    let mut url = url::Url::parse(&provider.authorization_endpoint)
        .map_err(|error| format!("OIDC authorization endpoint is invalid: {error}"))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &config.client_id)
        .append_pair("redirect_uri", &config.redirect_uri)
        .append_pair("scope", &config.scopes)
        .append_pair("state", state)
        .append_pair("nonce", nonce)
        .append_pair("code_challenge", &pkce_challenge(verifier))
        .append_pair("code_challenge_method", "S256");
    Ok(url.into())
}

async fn audit_denied(
    state: &AppState,
    pool: &AnyPool,
    headers: &HeaderMap,
    client_ip: IpAddr,
    reason: &str,
    actor_id: Option<i64>,
) {
    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(256)
        .collect::<String>();
    let remote = client_ip.to_string();
    let user_agent = headers
        .get("user-agent")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(256)
        .collect::<String>();
    let audit = AuthAudit {
        event_type: "auth.login.denied",
        outcome: "denied",
        reason,
        actor_id,
        request_id: &request_id,
        remote_addr: Some(&remote),
        user_agent: &user_agent,
    };
    let database_url = state.config.database_url.as_deref().unwrap_or_default();
    if let Err(error) = record_auth_event(pool, database_url, audit).await {
        tracing::error!(%error, "rust oidc could not append a denied login event");
    }
}

pub async fn status(State(state): State<AppState>) -> Response {
    let configured = state.config.oidc.is_some();
    Json(json!({
        "enabled": configured,
        "start": "/api/v1/auth/oidc/start/",
    }))
    .into_response()
}

pub async fn start(
    State(state): State<AppState>,
    _headers: HeaderMap,
    Query(query): Query<StartQuery>,
) -> Response {
    let config = match provider_config(&state) {
        Ok(config) => config,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return oidc_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The identity store is not configured.",
        );
    };
    let provider = match discover(&config).await {
        Ok(provider) => provider,
        Err(error) => {
            tracing::error!(%error, "rust oidc discovery failed");
            return oidc_error(
                StatusCode::BAD_GATEWAY,
                "The identity provider could not be reached.",
            );
        }
    };
    let state_value = random_state();
    let nonce = random_token(32);
    let verifier = random_verifier();
    let return_to = valid_return_to(query.next.as_deref());
    let now = unix_now();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let insert = sqlx::query(
        "INSERT INTO platform_oidc_login (id, state_hash, nonce, verifier, return_to, created_at, expires_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(sha256_hex(&state_value))
    .bind(&nonce)
    .bind(&verifier)
    .bind(&return_to)
    .bind(now)
    .bind(now + STATE_TTL_SECONDS)
    .execute(pool)
    .await;
    if let Err(error) = insert {
        tracing::error!(%error, "rust oidc could not store login state");
        return oidc_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The login state could not be stored.",
        );
    }
    let _ = sqlx::query("DELETE FROM platform_oidc_login WHERE expires_at < ?")
        .bind(now)
        .execute(pool)
        .await;
    let target = match authorized_url(&provider, &config, &state_value, &nonce, &verifier) {
        Ok(target) => target,
        Err(error) => {
            tracing::error!(%error, "rust oidc could not build the authorization URL");
            return oidc_error(StatusCode::BAD_GATEWAY, "The login redirect is invalid.");
        }
    };
    let mut response = Redirect::temporary(&target).into_response();
    if let Ok(cookie) =
        HeaderValue::from_str(&secure_cookie(&state_value, state.config.secure_cookies))
    {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

async fn consume_state(
    pool: &AnyPool,
    state_value: &str,
) -> Result<(String, String, String), String> {
    let now = unix_now();
    let hash = sha256_hex(state_value);
    let mut transaction = pool.begin().await.map_err(|error| error.to_string())?;
    let row = sqlx::query(
        "SELECT id, nonce, verifier, return_to FROM platform_oidc_login \
         WHERE state_hash = ? AND expires_at >= ?",
    )
    .bind(&hash)
    .bind(now)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| error.to_string())?
    .ok_or("OIDC_STATE_INVALID")?;
    let id: String = row.try_get("id").map_err(|error| error.to_string())?;
    let nonce: String = row.try_get("nonce").map_err(|error| error.to_string())?;
    let verifier: String = row.try_get("verifier").map_err(|error| error.to_string())?;
    let return_to: String = row
        .try_get("return_to")
        .map_err(|error| error.to_string())?;
    let deleted = sqlx::query("DELETE FROM platform_oidc_login WHERE id = ? AND state_hash = ?")
        .bind(&id)
        .bind(&hash)
        .execute(&mut *transaction)
        .await
        .map_err(|error| error.to_string())?;
    if deleted.rows_affected() != 1 {
        return Err("OIDC_STATE_ALREADY_USED".to_string());
    }
    transaction
        .commit()
        .await
        .map_err(|error| error.to_string())?;
    Ok((nonce, verifier, return_to))
}

async fn exchange_code(
    config: &OidcConfig,
    provider: &Provider,
    code: &str,
    verifier: &str,
) -> Result<Value, String> {
    let client = endpoint_client(&provider.token_endpoint, config.allow_http).await?;
    let basic = provider
        .token_auth_methods
        .iter()
        .any(|method| method == "client_secret_basic");
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", config.redirect_uri.as_str()),
        ("client_id", config.client_id.as_str()),
        ("code_verifier", verifier),
    ];
    if !basic {
        form.push(("client_secret", config.client_secret.as_str()));
    }
    let mut request = client
        .post(&provider.token_endpoint)
        .header(header::ACCEPT, "application/json");
    if basic {
        request = request.basic_auth(&config.client_id, Some(&config.client_secret));
    }
    let response = request
        .form(&form)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let body = crate::safe_http::read_response_limited(response, MAX_TOKEN_BYTES)
        .await
        .map_err(|error| match error {
            crate::safe_http::BodyLimitError::TooLarge => {
                "OIDC token response is too large".to_string()
            }
            crate::safe_http::BodyLimitError::Read(message) => message,
        })?;
    let document: Value = serde_json::from_slice(&body)
        .map_err(|error| format!("OIDC token response is not JSON: {error}"))?;
    if !status.is_success() {
        if let Some(error) = document.get("error").and_then(Value::as_str) {
            return Err(format!("OIDC token endpoint refused the code: {error}"));
        }
        return Err(format!("OIDC token endpoint returned HTTP {status}"));
    }
    Ok(document)
}

struct IdTokenClaims {
    subject: String,
    email: String,
}

fn decode_segment(value: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| "OIDC token segment is not base64url".to_string())
}

fn jwk_public_key(key: &Value) -> Result<VerifyingKey<RsaSha256>, String> {
    if key.get("kty").and_then(Value::as_str) != Some("RSA") {
        return Err("OIDC JWKS key is not RSA".to_string());
    }
    let modulus = key
        .get("n")
        .and_then(Value::as_str)
        .ok_or("OIDC JWK has no modulus")?;
    let exponent = key
        .get("e")
        .and_then(Value::as_str)
        .ok_or("OIDC JWK has no exponent")?;
    let n = decode_segment(modulus)?;
    let e = decode_segment(exponent)?;
    if n.len() < 128 || n.len() > 1024 || e.is_empty() {
        return Err("OIDC JWK key size is not acceptable".to_string());
    }
    let n = BoxedUint::from_be_slice(&n, (n.len() * 8) as u32)
        .map_err(|error| format!("OIDC JWK modulus is invalid: {error}"))?;
    let e = BoxedUint::from_be_slice(&e, (e.len() * 8) as u32)
        .map_err(|error| format!("OIDC JWK exponent is invalid: {error}"))?;
    let public =
        rsa::PublicKey::new(n, e).map_err(|error| format!("OIDC JWK is invalid: {error}"))?;
    Ok(VerifyingKey::new(public))
}

async fn verify_id_token(
    config: &OidcConfig,
    provider: &Provider,
    token: &str,
    nonce: &str,
) -> Result<IdTokenClaims, String> {
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err("OIDC ID token is malformed".to_string());
    };
    if parts.next().is_some() {
        return Err("OIDC ID token has too many segments".to_string());
    }
    let header: Value = serde_json::from_slice(&decode_segment(header)?)
        .map_err(|_| "OIDC ID token header is not JSON".to_string())?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err("OIDC ID token does not use RS256".to_string());
    }
    let key_id = header
        .get("kid")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or("OIDC ID token has no key id")?;
    let jwks = fetch_json(&provider.jwks_uri, config.allow_http, MAX_JSON_BYTES).await?;
    let keys = jwks
        .get("keys")
        .and_then(Value::as_array)
        .ok_or("OIDC JWKS has no keys")?;
    let key = keys
        .iter()
        .find(|key| key.get("kid").and_then(Value::as_str) == Some(key_id))
        .ok_or("OIDC ID token key is not published")?;
    let verifying = jwk_public_key(key)?;
    let signed = format!("{header}.{payload}");
    let signature_bytes = decode_segment(signature)?;
    let signature = Signature::try_from(signature_bytes.as_slice())
        .map_err(|_| "OIDC ID token signature is invalid".to_string())?;
    verifying
        .verify(signed.as_bytes(), &signature)
        .map_err(|_| "OIDC ID token signature does not verify".to_string())?;
    let claims: Value = serde_json::from_slice(&decode_segment(payload)?)
        .map_err(|_| "OIDC ID token payload is not JSON".to_string())?;
    validate_claims(&claims, config, nonce)
}

fn validate_claims(
    claims: &Value,
    config: &OidcConfig,
    nonce: &str,
) -> Result<IdTokenClaims, String> {
    let issuer = claims
        .get("iss")
        .and_then(Value::as_str)
        .ok_or("OIDC ID token has no issuer")?;
    if issuer.trim_end_matches('/') != config.issuer {
        return Err("OIDC ID token issuer is not configured".to_string());
    }
    let audience_matches = match claims.get("aud") {
        Some(Value::String(value)) => value == &config.client_id,
        Some(Value::Array(values)) => values
            .iter()
            .any(|value| value.as_str() == Some(config.client_id.as_str())),
        _ => false,
    };
    if !audience_matches {
        return Err("OIDC ID token audience is not this client".to_string());
    }
    if let Some(azp) = claims.get("azp").and_then(Value::as_str) {
        if azp != config.client_id {
            return Err("OIDC ID token azp is not this client".to_string());
        }
    }
    let now = unix_now();
    let expires = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or("OIDC ID token has no expiry")?;
    if expires <= now - 60 {
        return Err("OIDC ID token is expired".to_string());
    }
    if expires > now + 86400 {
        return Err("OIDC ID token expiry is unreasonably far in the future".to_string());
    }
    if let Some(issued) = claims.get("iat").and_then(Value::as_i64) {
        if issued > now + 60 {
            return Err("OIDC ID token was issued in the future".to_string());
        }
    }
    let token_nonce = claims
        .get("nonce")
        .and_then(Value::as_str)
        .ok_or("OIDC ID token has no nonce")?;
    if token_nonce != nonce {
        return Err("OIDC ID token nonce does not match".to_string());
    }
    let subject = claims
        .get("sub")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 255)
        .ok_or("OIDC ID token has no subject")?;
    let email = claims
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 254 && value.contains('@'))
        .ok_or("OIDC ID token has no verified email")?;
    if claims.get("email_verified").and_then(Value::as_bool) != Some(true) {
        return Err("OIDC email is not verified".to_string());
    }
    Ok(IdTokenClaims {
        subject: subject.to_string(),
        email: email.to_ascii_lowercase(),
    })
}

fn database_url(state: &AppState) -> &str {
    state.config.database_url.as_deref().unwrap_or_default()
}

async fn resolve_identity(
    pool: &AnyPool,
    config: &OidcConfig,
    claims: &IdTokenClaims,
) -> Result<(i64, String, String), String> {
    let existing: Option<(i64, String, String)> = sqlx::query_as(
        "SELECT u.id, u.username, u.email FROM platform_oidc_identity i \
         JOIN platform_users u ON u.id = i.user_id \
         WHERE i.issuer = ? AND i.subject = ? AND u.is_active",
    )
    .bind(&config.issuer)
    .bind(&claims.subject)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    if let Some(user) = existing {
        return Ok(user);
    }
    let candidates: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT id, username, email FROM platform_users \
         WHERE LOWER(email) = ? AND is_active ORDER BY id LIMIT 2",
    )
    .bind(&claims.email)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    match candidates.len() {
        0 => return Err("OIDC_ACCOUNT_NOT_PROVISIONED".to_string()),
        1 => {}
        _ => return Err("OIDC_EMAIL_AMBIGUOUS".to_string()),
    }
    let user = candidates
        .into_iter()
        .next()
        .ok_or("OIDC_ACCOUNT_NOT_PROVISIONED")?;
    let inserted = sqlx::query(
        "INSERT INTO platform_oidc_identity (issuer, subject, user_id, email, linked_at) \
         VALUES (?, ?, ?, ?, ?) ON CONFLICT(issuer, subject) DO NOTHING",
    )
    .bind(&config.issuer)
    .bind(&claims.subject)
    .bind(user.0)
    .bind(&claims.email)
    .bind(unix_now())
    .execute(pool)
    .await;
    if let Err(error) = inserted {
        return Err(format!("OIDC link could not be stored: {error}"));
    }
    let existing: Option<(i64, String, String)> = sqlx::query_as(
        "SELECT u.id, u.username, u.email FROM platform_oidc_identity i \
         JOIN platform_users u ON u.id = i.user_id \
         WHERE i.issuer = ? AND i.subject = ? AND u.is_active",
    )
    .bind(&config.issuer)
    .bind(&claims.subject)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    existing.ok_or_else(|| "OIDC identity could not be linked".to_string())
}

pub async fn callback(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Response {
    let config = match provider_config(&state) {
        Ok(config) => config,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return oidc_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The identity store is not configured.",
        );
    };
    let client_ip = crate::auth::client_ip(&state, peer, &headers);
    let state_cookie = crate::auth::cookie_value(&headers, STATE_COOKIE);
    let state_param = query.state.as_deref().unwrap_or("");
    if state_param.is_empty()
        || state_cookie.as_deref() != Some(state_param)
        || !state_param.chars().all(|value| value.is_ascii_hexdigit())
    {
        audit_denied(
            &state,
            pool,
            &headers,
            client_ip,
            "oidc_state_mismatch",
            None,
        )
        .await;
        return oidc_error(
            StatusCode::BAD_REQUEST,
            "The sign-in state is missing or invalid.",
        );
    }
    if let Some(error) = query.error.as_deref() {
        tracing::warn!(
            error,
            description = query.error_description.as_deref().unwrap_or(""),
            "rust oidc provider returned an error"
        );
        audit_denied(
            &state,
            pool,
            &headers,
            client_ip,
            "oidc_provider_error",
            None,
        )
        .await;
        return oidc_error(
            StatusCode::BAD_REQUEST,
            "The identity provider rejected the sign-in.",
        );
    }
    let Some(code) = query.code.as_deref().filter(|value| !value.is_empty()) else {
        audit_denied(&state, pool, &headers, client_ip, "oidc_code_missing", None).await;
        return oidc_error(
            StatusCode::BAD_REQUEST,
            "The identity provider returned no code.",
        );
    };
    let (nonce, verifier, return_to) = match consume_state(pool, state_param).await {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(%error, "rust oidc could not consume login state");
            audit_denied(
                &state,
                pool,
                &headers,
                client_ip,
                "oidc_state_invalid",
                None,
            )
            .await;
            return oidc_error(
                StatusCode::BAD_REQUEST,
                "The sign-in state expired or was already used.",
            );
        }
    };
    let provider = match discover(&config).await {
        Ok(provider) => provider,
        Err(error) => {
            tracing::error!(%error, "rust oidc discovery failed");
            return oidc_error(
                StatusCode::BAD_GATEWAY,
                "The identity provider could not be reached.",
            );
        }
    };
    let token = match exchange_code(&config, &provider, code, &verifier).await {
        Ok(token) => token,
        Err(error) => {
            tracing::warn!(%error, "rust oidc token exchange failed");
            audit_denied(
                &state,
                pool,
                &headers,
                client_ip,
                "oidc_token_exchange_failed",
                None,
            )
            .await;
            return oidc_error(
                StatusCode::BAD_GATEWAY,
                "The identity provider did not issue a token.",
            );
        }
    };
    let Some(id_token) = token.get("id_token").and_then(Value::as_str) else {
        audit_denied(
            &state,
            pool,
            &headers,
            client_ip,
            "oidc_id_token_missing",
            None,
        )
        .await;
        return oidc_error(
            StatusCode::BAD_GATEWAY,
            "The identity provider returned no ID token.",
        );
    };
    let claims = match verify_id_token(&config, &provider, id_token, &nonce).await {
        Ok(claims) => claims,
        Err(error) => {
            tracing::warn!(%error, "rust oidc id token verification failed");
            audit_denied(
                &state,
                pool,
                &headers,
                client_ip,
                "oidc_id_token_invalid",
                None,
            )
            .await;
            return oidc_error(
                StatusCode::UNAUTHORIZED,
                "The identity token could not be verified.",
            );
        }
    };
    let (user_id, _username, _email) = match resolve_identity(pool, &config, &claims).await {
        Ok(user) => user,
        Err(error) if error == "OIDC_ACCOUNT_NOT_PROVISIONED" => {
            audit_denied(
                &state,
                pool,
                &headers,
                client_ip,
                "oidc_account_not_provisioned",
                None,
            )
            .await;
            return oidc_error(
                StatusCode::FORBIDDEN,
                "No active platform account matches this verified email.",
            );
        }
        Err(error) if error == "OIDC_EMAIL_AMBIGUOUS" => {
            audit_denied(
                &state,
                pool,
                &headers,
                client_ip,
                "oidc_email_ambiguous",
                None,
            )
            .await;
            return oidc_error(
                StatusCode::FORBIDDEN,
                "More than one platform account uses this email; an administrator must resolve it.",
            );
        }
        Err(error) => {
            tracing::error!(%error, "rust oidc identity resolution failed");
            audit_denied(
                &state,
                pool,
                &headers,
                client_ip,
                "oidc_identity_error",
                None,
            )
            .await;
            return oidc_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "The account could not be linked.",
            );
        }
    };
    let session_key = match crate::auth::issue_session(
        &state,
        pool,
        user_id,
        &headers,
        client_ip,
        "auth.login.succeeded",
        "oidc",
    )
    .await
    {
        Ok(session_key) => session_key,
        Err(message) => {
            tracing::error!(error = %message, database = database_url(&state), "rust oidc session issuance failed");
            return oidc_error(StatusCode::SERVICE_UNAVAILABLE, &message);
        }
    };
    let mut response = Redirect::to(&return_to).into_response();
    if let Ok(cookie) = HeaderValue::from_str(&crate::auth::session_cookie(
        &session_key,
        state.config.secure_cookies,
    )) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    if let Ok(cookie) = HeaderValue::from_str(&clear_state_cookie(state.config.secure_cookies)) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs1v15::SigningKey;
    use rsa::signature::{SignatureEncoding, Signer};

    fn config() -> OidcConfig {
        OidcConfig {
            issuer: "https://id.example.com".to_string(),
            client_id: "client-1".to_string(),
            client_secret: "secret".to_string(),
            redirect_uri: "https://app.example.com/api/v1/auth/oidc/callback/".to_string(),
            scopes: "openid email".to_string(),
            allow_http: false,
        }
    }

    async fn test_pool() -> AnyPool {
        sqlx::any::install_default_drivers();
        let path = std::env::temp_dir().join(format!(
            "oidc-test-{}.sqlite",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::File::create(&path).unwrap();
        let pool = AnyPool::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE platform_users (id BIGINT PRIMARY KEY, username VARCHAR(150), \
             email VARCHAR(254), is_active BOOLEAN)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(include_str!("../migrations/0037_oidc_login.sql"))
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    #[tokio::test]
    async fn login_state_is_single_use_and_linking_reuses_one_account() {
        let pool = test_pool().await;
        let now = unix_now();
        let state = "0123456789abcdef0123456789abcdef";
        sqlx::query(
            "INSERT INTO platform_oidc_login (id, state_hash, nonce, verifier, return_to, created_at, expires_at) \
             VALUES ('login-1', ?, 'nonce-1', 'verifier-1', '/', ?, ?)",
        )
        .bind(sha256_hex(state))
        .bind(now)
        .bind(now + STATE_TTL_SECONDS)
        .execute(&pool)
        .await
        .unwrap();
        let (nonce, verifier, return_to) = consume_state(&pool, state).await.unwrap();
        assert_eq!(nonce, "nonce-1");
        assert_eq!(verifier, "verifier-1");
        assert_eq!(return_to, "/");
        assert!(consume_state(&pool, state).await.is_err());

        sqlx::query(
            "INSERT INTO platform_users (id, username, email, is_active) \
             VALUES (1, 'alice', 'Alice@example.com', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let claims = IdTokenClaims {
            subject: "subject-1".to_string(),
            email: "alice@example.com".to_string(),
        };
        let (user_id, username, _) = resolve_identity(&pool, &config(), &claims).await.unwrap();
        assert_eq!(user_id, 1);
        assert_eq!(username, "alice");
        let again = resolve_identity(&pool, &config(), &claims).await.unwrap();
        assert_eq!(again.0, 1);
        let unknown = IdTokenClaims {
            subject: "subject-2".to_string(),
            email: "nobody@example.com".to_string(),
        };
        assert_eq!(
            resolve_identity(&pool, &config(), &unknown)
                .await
                .unwrap_err(),
            "OIDC_ACCOUNT_NOT_PROVISIONED"
        );
    }

    #[test]
    fn claims_require_matching_nonce_and_verified_email() {
        let claims = json!({
            "iss": "https://id.example.com",
            "aud": "client-1",
            "exp": unix_now() + 300,
            "iat": unix_now(),
            "nonce": "n-1",
            "sub": "user-1",
            "email": "USER@example.com",
            "email_verified": true
        });
        let verified = validate_claims(&claims, &config(), "n-1").unwrap();
        assert_eq!(verified.email, "user@example.com");
        assert!(validate_claims(&claims, &config(), "other").is_err());
        let mut unverified = claims.clone();
        unverified["email_verified"] = json!(false);
        assert!(validate_claims(&unverified, &config(), "n-1").is_err());
        let mut wrong_aud = claims;
        wrong_aud["aud"] = json!("other-client");
        assert!(validate_claims(&wrong_aud, &config(), "n-1").is_err());
    }

    #[test]
    fn post_login_redirect_stays_on_this_origin() {
        assert_eq!(valid_return_to(Some("/work")), "/work");
        assert_eq!(
            valid_return_to(Some("/work?tab=agents")),
            "/work?tab=agents"
        );
        assert_eq!(valid_return_to(Some("//evil.example")), "/");
        assert_eq!(valid_return_to(Some("https://evil.example")), "/");
        assert_eq!(valid_return_to(Some("/work\r\nLocation: x")), "/");
    }

    #[test]
    fn jwk_parser_accepts_an_rsa_modulus_and_exponent() {
        let key = json!({
            "kty": "RSA",
            "kid": "fixture",
            "n": "qwBc56ob029g8XqvhUu9U3Vk6SMZdahgVzKq8G2PxS0dP7yiRhQT3T8rroH5-uLzBBsArAYlj1LhuW_iEWLMX_Sf7IXXdV3FwkIa6yicbj1FPyqydNsQAPjHvlUi3fIAXp6Jt1_b-tNkRxYZjucewcearBbUh8S_SPBR2BJYh-E",
            "e": "AQAB"
        });
        assert!(jwk_public_key(&key).is_ok());
        let mut wrong = key;
        wrong["kty"] = json!("EC");
        assert!(jwk_public_key(&wrong).is_err());
    }

    #[test]
    fn an_rs256_signature_verifies_and_a_tampered_payload_does_not() {
        let key = rsa::PrivateKey::new(&mut rand::rngs::SysRng, 2048).unwrap();
        let signing = SigningKey::<RsaSha256>::new(key);
        let verifying = VerifyingKey::<RsaSha256>::new(signing.as_ref().to_public_key());
        let header = URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&json!({"alg": "RS256", "kid": "test-key"})).unwrap());
        let payload = URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&json!({"sub": "user-1", "nonce": "n-1"})).unwrap());
        let signed = format!("{header}.{payload}");
        let signature = signing.sign(signed.as_bytes());
        let signature_bytes = signature.to_vec();
        let parsed = Signature::try_from(signature_bytes.as_slice()).unwrap();
        assert!(verifying.verify(signed.as_bytes(), &parsed).is_ok());
        let tampered = format!(
            "{header}.{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"sub":"other"})).unwrap())
        );
        assert!(verifying.verify(tampered.as_bytes(), &parsed).is_err());
    }
}
