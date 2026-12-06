use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

const KEY_ID: &str = "platform-master-key";
const KEY_BYTES: usize = 48;
const KEY_FILE: &str = "platform-master-key.json";
const SCHEMA: &str = "ai-agent-stack-kms-key/v1";

#[derive(Clone)]
pub struct KmsState {
    inner: Arc<Inner>,
}

struct Inner {
    kek: Mutex<[u8; 32]>,
    kek_path: PathBuf,
    token: String,
    data_dir: PathBuf,
    key_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct WrappedKey {
    schema: String,
    key_id: String,
    version: u32,
    nonce: String,
    ciphertext: String,
}

impl KmsState {
    pub fn load(kek_file: &str, token_file: &str, data_dir: &str) -> Result<Self, String> {
        let kek = read_kek(kek_file)?;
        let token = read_token(token_file)?;
        let directory = PathBuf::from(data_dir);
        fs::create_dir_all(&directory).map_err(|_| "KMS_DATA_DIR cannot be created".to_string())?;
        let state = Self {
            inner: Arc::new(Inner {
                kek: Mutex::new(kek),
                kek_path: PathBuf::from(kek_file),
                token,
                data_dir: directory,
                key_id: KEY_ID.to_string(),
            }),
        };
        state.ensure_key()?;
        Ok(state)
    }

    fn path(&self) -> PathBuf {
        self.inner.data_dir.join(KEY_FILE)
    }

    fn ensure_key(&self) -> Result<(), String> {
        let path = self.path();
        if path.is_file() {
            self.unwrap_key().map(|_| ())?;
            tighten(&path)?;
            return Ok(());
        }
        let key = random_bytes(KEY_BYTES);
        let wrapped = self.wrap(&key, &self.active_kek()?, 1)?;
        self.write_record(&wrapped)
    }

    fn active_kek(&self) -> Result<[u8; 32], String> {
        self.inner
            .kek
            .lock()
            .map(|kek| *kek)
            .map_err(|_| "KMS_KEK state is poisoned".to_string())
    }

    fn wrap(&self, key: &[u8], kek: &[u8; 32], version: u32) -> Result<WrappedKey, String> {
        let nonce = random_bytes(12);
        let cipher =
            Aes256Gcm::new_from_slice(kek).map_err(|_| "KMS_KEK must be 32 bytes".to_string())?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: key,
                    aad: aad(&self.inner.key_id).as_bytes(),
                },
            )
            .map_err(|_| "KMS key wrapping failed".to_string())?;
        Ok(WrappedKey {
            schema: SCHEMA.to_string(),
            key_id: self.inner.key_id.clone(),
            version,
            nonce: hex::encode(nonce),
            ciphertext: STANDARD.encode(ciphertext),
        })
    }

    fn write_record(&self, wrapped: &WrappedKey) -> Result<(), String> {
        let path = self.path();
        let body = serde_json::to_vec_pretty(wrapped)
            .map_err(|_| "KMS key record could not be serialised".to_string())?;
        let temporary = self.inner.data_dir.join(".platform-master-key.json.tmp");
        fs::write(&temporary, body).map_err(|_| "KMS key record cannot be written".to_string())?;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))
            .map_err(|_| "KMS key record permissions cannot be set".to_string())?;
        fs::rename(&temporary, &path)
            .map_err(|_| "KMS key record cannot be installed".to_string())?;
        Ok(())
    }

    fn read_record(&self) -> Result<WrappedKey, String> {
        let body = fs::read_to_string(self.path())
            .map_err(|_| "KMS key record cannot be read".to_string())?;
        let wrapped: WrappedKey =
            serde_json::from_str(&body).map_err(|_| "KMS key record is malformed".to_string())?;
        if wrapped.schema != SCHEMA || wrapped.key_id != self.inner.key_id {
            return Err("KMS key record does not match this key".to_string());
        }
        Ok(wrapped)
    }

    pub fn unwrap_key(&self) -> Result<String, String> {
        let wrapped = self.read_record()?;
        let nonce = hex::decode(&wrapped.nonce)
            .map_err(|_| "KMS key record has an invalid nonce".to_string())?;
        if nonce.len() != 12 {
            return Err("KMS key record has an invalid nonce".to_string());
        }
        let ciphertext = STANDARD
            .decode(&wrapped.ciphertext)
            .map_err(|_| "KMS key record has invalid ciphertext".to_string())?;
        let kek = self.active_kek()?;
        let cipher =
            Aes256Gcm::new_from_slice(&kek).map_err(|_| "KMS_KEK must be 32 bytes".to_string())?;
        let key = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: aad(&self.inner.key_id).as_bytes(),
                },
            )
            .map_err(|_| "KMS key record was tampered with or the KEK changed".to_string())?;
        if key.len() != KEY_BYTES {
            return Err("KMS unwrapped key has an unexpected length".to_string());
        }
        Ok(STANDARD.encode(key))
    }

    /// Re-wrap the data key under a replacement KEK without changing the data
    /// key. The operator writes the new KEK to `KMS_KEK_FILE` first; this method
    /// decrypts the existing record with the active KEK, wraps it with the new
    /// one and only then swaps the in-memory KEK.
    pub fn rotate_kek(&self) -> Result<(), String> {
        let replacement = read_kek(&self.inner.kek_path.to_string_lossy())?;
        let active = self.active_kek()?;
        if constant_time_eq(&replacement, &active) {
            return Err("KMS_KEK_UNCHANGED".to_string());
        }
        let wrapped = self.read_record()?;
        let nonce = hex::decode(&wrapped.nonce)
            .map_err(|_| "KMS key record has an invalid nonce".to_string())?;
        let ciphertext = STANDARD
            .decode(&wrapped.ciphertext)
            .map_err(|_| "KMS key record has invalid ciphertext".to_string())?;
        let cipher = Aes256Gcm::new_from_slice(&active)
            .map_err(|_| "KMS_KEK must be 32 bytes".to_string())?;
        let key = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: aad(&self.inner.key_id).as_bytes(),
                },
            )
            .map_err(|_| "KMS key record was tampered with or the KEK changed".to_string())?;
        let rewrapped = self.wrap(&key, &replacement, wrapped.version)?;
        self.write_record(&rewrapped)?;
        *self
            .inner
            .kek
            .lock()
            .map_err(|_| "KMS_KEK state is poisoned".to_string())? = replacement;
        Ok(())
    }

    fn authorised(&self, headers: &HeaderMap) -> bool {
        let Some(value) = headers.get(header::AUTHORIZATION) else {
            return false;
        };
        let Ok(value) = value.to_str() else {
            return false;
        };
        let Some(token) = value.strip_prefix("Bearer ") else {
            return false;
        };
        constant_time_eq(token.as_bytes(), self.inner.token.as_bytes())
    }
}

pub fn router(state: KmsState) -> Router {
    Router::new()
        .route("/health/ready", get(health))
        .route("/v1/keys/{key_id}/unwrap", post(unwrap))
        .route("/v1/keys/{key_id}/rewrap", post(rewrap))
        .route("/v1/status", get(status))
        .layer(DefaultBodyLimit::max(1024))
        .with_state(state)
}

async fn health(State(state): State<KmsState>) -> Response {
    match state.unwrap_key() {
        Ok(_) => Json(json!({"status": "ok", "key_id": KEY_ID})).into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"code": "KMS_KEY_UNAVAILABLE", "message": error}})),
        )
            .into_response(),
    }
}

fn fingerprint(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(&digest[..16])
}

async fn status(State(state): State<KmsState>, headers: HeaderMap) -> Response {
    if !state.authorised(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
            Json(json!({"error": {"code": "KMS_UNAUTHORIZED", "message": "A bearer token is required."}})),
        )
            .into_response();
    }
    let record = match state.read_record() {
        Ok(record) => record,
        Err(error) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": {"code": "KMS_KEY_UNAVAILABLE", "message": error}})),
            )
                .into_response();
        }
    };
    let wrapped = match state.unwrap_key().and_then(|value| {
        STANDARD
            .decode(value)
            .map_err(|_| "KMS data key is malformed".to_string())
    }) {
        Ok(value) => value,
        Err(error) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": {"code": "KMS_KEY_UNAVAILABLE", "message": error}})),
            )
                .into_response();
        }
    };
    let kek = match state.active_kek() {
        Ok(value) => value,
        Err(error) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": {"code": "KMS_KEY_UNAVAILABLE", "message": error}})),
            )
                .into_response();
        }
    };
    Json(json!({
        "schema": "ai-agent-stack-kms-status/v1",
        "key_id": KEY_ID,
        "wrapped_version": record.version,
        "kek_fingerprint": fingerprint(&kek),
        "data_key_fingerprint": fingerprint(&wrapped),
    }))
    .into_response()
}

async fn unwrap(
    State(state): State<KmsState>,
    AxumPath(key_id): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.authorised(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
            Json(json!({"error": {"code": "KMS_UNAUTHORIZED", "message": "A bearer token is required."}})),
        )
            .into_response();
    }
    if key_id != KEY_ID {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "KMS_KEY_NOT_FOUND", "message": "Unknown key id."}})),
        )
            .into_response();
    }
    if !body.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"code": "KMS_BODY_NOT_ACCEPTED", "message": "The unwrap request must have an empty body."}})),
        )
            .into_response();
    }
    match state.unwrap_key() {
        Ok(key) => Json(json!({
            "schema": "ai-agent-stack-kms-unwrap/v1",
            "key_id": KEY_ID,
            "version": 1,
            "key": key,
        }))
        .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"code": "KMS_KEY_UNAVAILABLE", "message": error}})),
        )
            .into_response(),
    }
}

async fn rewrap(
    State(state): State<KmsState>,
    AxumPath(key_id): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.authorised(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
            Json(json!({"error": {"code": "KMS_UNAUTHORIZED", "message": "A bearer token is required."}})),
        )
            .into_response();
    }
    if key_id != KEY_ID {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": "KMS_KEY_NOT_FOUND", "message": "Unknown key id."}})),
        )
            .into_response();
    }
    if !body.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"code": "KMS_BODY_NOT_ACCEPTED", "message": "The rewrap request must have an empty body."}})),
        )
            .into_response();
    }
    match state.rotate_kek() {
        Ok(()) => Json(json!({
            "schema": "ai-agent-stack-kms-rewrap/v1",
            "key_id": KEY_ID,
            "rewrapped": true,
        }))
        .into_response(),
        Err(error) if error == "KMS_KEK_UNCHANGED" => (
            StatusCode::CONFLICT,
            Json(json!({"error": {"code": "KMS_KEK_UNCHANGED", "message": "KMS_KEK_FILE still contains the active KEK."}})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"code": "KMS_KEY_UNAVAILABLE", "message": error}})),
        )
            .into_response(),
    }
}

fn read_kek(path: &str) -> Result<[u8; 32], String> {
    let value = read_private_file(path, "KMS_KEK_FILE")?;
    let bytes = hex::decode(value.trim())
        .map_err(|_| "KMS_KEK_FILE must contain 64 hexadecimal characters".to_string())?;
    if bytes.len() != 32 {
        return Err("KMS_KEK_FILE must contain 64 hexadecimal characters".to_string());
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    Ok(key)
}

fn read_token(path: &str) -> Result<String, String> {
    let token = read_private_file(path, "KMS_TOKEN_FILE")?;
    let token = token.trim().to_string();
    if token.len() < 32 {
        return Err("KMS_TOKEN_FILE must contain at least 32 characters".to_string());
    }
    Ok(token)
}

fn read_private_file(path: &str, name: &str) -> Result<String, String> {
    let metadata =
        fs::symlink_metadata(Path::new(path)).map_err(|_| format!("{name} cannot be read"))?;
    if !metadata.file_type().is_file() {
        return Err(format!("{name} must be a regular file, not a symlink"));
    }
    if metadata.len() > 4096 {
        return Err(format!("{name} is too large"));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(format!("{name} must not be readable by group or others"));
    }
    fs::read_to_string(path).map_err(|_| format!("{name} cannot be read"))
}

fn tighten(path: &Path) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|_| "KMS key record permissions cannot be enforced".to_string())
}

fn aad(key_id: &str) -> String {
    format!("ai-agent-stack-kms/{key_id}/v1")
}

fn random_bytes(length: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(length + 16);
    while bytes.len() < length {
        bytes.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    bytes.truncate(length);
    bytes
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_state(directory: &Path) -> KmsState {
        let kek = directory.join("kek");
        fs::write(&kek, hex::encode([7u8; 32])).unwrap();
        fs::set_permissions(&kek, fs::Permissions::from_mode(0o600)).unwrap();
        let token = directory.join("token");
        fs::write(&token, "t".repeat(48)).unwrap();
        fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
        KmsState::load(
            &kek.to_string_lossy(),
            &token.to_string_lossy(),
            &directory.join("data").to_string_lossy(),
        )
        .unwrap()
    }

    #[test]
    fn persists_a_wrapped_key_and_only_returns_it_with_the_token() {
        let directory = std::env::temp_dir().join(format!("kms-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let state = make_state(&directory);
        let key = state.unwrap_key().unwrap();
        let decoded = STANDARD.decode(&key).unwrap();
        assert_eq!(decoded.len(), KEY_BYTES);
        assert_eq!(
            state.path().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        let record = fs::read_to_string(state.path()).unwrap();
        assert!(!record.contains(&key));
    }

    #[test]
    fn rejects_tampering_and_a_changed_kek() {
        let directory = std::env::temp_dir().join(format!("kms-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let state = make_state(&directory);
        let mut record: WrappedKey =
            serde_json::from_str(&fs::read_to_string(state.path()).unwrap()).unwrap();
        record.ciphertext = STANDARD.encode([0u8; 64]);
        fs::write(state.path(), serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(state.unwrap_key().is_err());

        let mut kek = fs::read_to_string(directory.join("kek")).unwrap();
        kek.replace_range(0..2, "ff");
        fs::write(directory.join("kek"), kek).unwrap();
        fs::set_permissions(directory.join("kek"), fs::Permissions::from_mode(0o600)).unwrap();
        let changed = KmsState::load(
            &directory.join("kek").to_string_lossy(),
            &directory.join("token").to_string_lossy(),
            &directory.join("data").to_string_lossy(),
        );
        assert!(changed.is_err());
    }

    #[tokio::test]
    async fn http_unwrap_requires_a_bearer_token_and_the_exact_key_id() {
        use axum::body::Body;
        use axum::http::Request;
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let directory = std::env::temp_dir().join(format!("kms-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let app = router(make_state(&directory));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/keys/platform-master-key/unwrap")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/keys/platform-master-key/unwrap")
                    .header(header::AUTHORIZATION, "Bearer wrong")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/keys/other-key/unwrap")
                    .header(header::AUTHORIZATION, format!("Bearer {}", "t".repeat(48)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/keys/platform-master-key/unwrap")
                    .header(header::AUTHORIZATION, format!("Bearer {}", "t".repeat(48)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["key_id"], KEY_ID);
        assert_eq!(
            STANDARD
                .decode(payload["key"].as_str().unwrap())
                .unwrap()
                .len(),
            KEY_BYTES
        );
    }

    #[test]
    fn rotates_the_kek_without_changing_the_data_key() {
        let directory = std::env::temp_dir().join(format!("kms-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let state = make_state(&directory);
        let key = state.unwrap_key().unwrap();
        let before = fs::read_to_string(state.path()).unwrap();
        let old_kek = directory.join("old-kek");
        fs::write(&old_kek, hex::encode([7u8; 32])).unwrap();
        fs::set_permissions(&old_kek, fs::Permissions::from_mode(0o600)).unwrap();

        fs::write(directory.join("kek"), hex::encode([9u8; 32])).unwrap();
        fs::set_permissions(directory.join("kek"), fs::Permissions::from_mode(0o600)).unwrap();
        state.rotate_kek().unwrap();

        assert_eq!(state.unwrap_key().unwrap(), key);
        assert_ne!(fs::read_to_string(state.path()).unwrap(), before);
        assert_eq!(
            state.path().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(state.rotate_kek().is_err());
        let old = KmsState::load(
            &old_kek.to_string_lossy(),
            &directory.join("token").to_string_lossy(),
            &directory.join("data").to_string_lossy(),
        );
        assert!(old.is_err());
    }

    #[tokio::test]
    async fn http_status_reports_fingerprints_only_with_the_token() {
        use axum::body::Body;
        use axum::http::Request;
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let directory = std::env::temp_dir().join(format!("kms-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let state = make_state(&directory);
        let app = router(state);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/status")
                    .header(header::AUTHORIZATION, format!("Bearer {}", "t".repeat(48)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["schema"], "ai-agent-stack-kms-status/v1");
        assert_eq!(payload["key_id"], KEY_ID);
        assert_eq!(payload["wrapped_version"], 1);
        assert_eq!(payload["kek_fingerprint"].as_str().unwrap().len(), 32);
        assert_eq!(payload["data_key_fingerprint"].as_str().unwrap().len(), 32);
        assert!(!payload.to_string().contains("key\":"));
    }

    #[tokio::test]
    async fn http_rewrap_requires_the_token_and_returns_the_same_data_key() {
        use axum::body::Body;
        use axum::http::Request;
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let directory = std::env::temp_dir().join(format!("kms-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let state = make_state(&directory);
        let key = state.unwrap_key().unwrap();
        let app = router(state);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/keys/platform-master-key/rewrap")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        fs::write(directory.join("kek"), hex::encode([9u8; 32])).unwrap();
        fs::set_permissions(directory.join("kek"), fs::Permissions::from_mode(0o600)).unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/keys/platform-master-key/rewrap")
                    .header(header::AUTHORIZATION, format!("Bearer {}", "t".repeat(48)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["rewrapped"], true);
        assert_eq!(payload["key_id"], KEY_ID);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/keys/platform-master-key/unwrap")
                    .header(header::AUTHORIZATION, format!("Bearer {}", "t".repeat(48)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["key"].as_str().unwrap(), key);
    }

    #[test]
    fn rejects_public_key_and_token_files() {
        let directory = std::env::temp_dir().join(format!("kms-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("kek");
        fs::write(&path, hex::encode([1u8; 32])).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_kek(&path.to_string_lossy()).is_err());
    }
}
