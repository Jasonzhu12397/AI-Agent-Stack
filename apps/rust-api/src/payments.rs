//! Native WeChat Pay APIv3 and Alipay adapters.
//!
//! Merchant credentials are `env://NAME` references or operator-entered values
//! sealed in `core_paymentchannelsecret`; every call resolves the slots it
//! needs and refuses to invent a trade when a channel is not configured.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::{Signature, SigningKey, VerifyingKey};
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey};
use rsa::sha2::Sha256;
use rsa::signature::{SignatureEncoding, Signer, Verifier};
use rsa::{RsaPrivateKey, RsaPublicKey};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256 as DigestSha256};

use crate::proxy::AppState;

const PAYMENT_SCOPE: &[u8] = b"payment-channel-secret";

const WECHAT_SLOTS: &[&str] = &[
    "appid",
    "mchid",
    "api_v3_key",
    "serial_no",
    "private_key",
    "platform_cert",
    "notify_url",
    "base_url",
];
const WECHAT_REQUIRED: &[&str] = &[
    "appid",
    "mchid",
    "api_v3_key",
    "serial_no",
    "private_key",
    "platform_cert",
    "notify_url",
];
const ALIPAY_SLOTS: &[&str] = &[
    "app_id",
    "private_key",
    "public_key",
    "notify_url",
    "gateway",
];
const ALIPAY_REQUIRED: &[&str] = &["app_id", "private_key", "public_key", "notify_url"];

#[derive(Debug, Clone)]
pub struct ProviderError {
    pub code: &'static str,
    pub message: String,
    pub upstream_code: String,
}

impl ProviderError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            upstream_code: String::new(),
        }
    }

    fn upstream(message: impl Into<String>) -> Self {
        Self::new("PAYMENT_PROVIDER_UPSTREAM_ERROR", message)
    }

    fn unavailable(message: impl Into<String>) -> Self {
        Self::new("PAYMENT_PROVIDER_UNAVAILABLE", message)
    }

    fn untrusted(message: impl Into<String>) -> Self {
        Self::new("PAYMENT_PROVIDER_RESPONSE_UNTRUSTED", message)
    }
}

#[derive(Debug, Clone)]
pub struct OrderContext {
    pub id: String,
    pub amount_cents: i64,
    pub currency: String,
    pub plan_code: String,
}

#[derive(Debug, Clone)]
pub struct ProviderOrderState {
    pub status: String,
    pub amount_cents: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct CreatedPayment {
    pub provider: String,
    pub trade_no: String,
    pub instructions: Value,
}

#[derive(Debug, Clone, Default)]
pub struct CallbackOutcome {
    pub ok: bool,
    pub status: String,
    pub order_reference: Option<String>,
    pub amount_cents: Option<i64>,
    pub refund_reference: Option<String>,
    pub raw: Value,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct RefundReceipt {
    pub provider: String,
    pub refund_id: String,
    pub status: String,
    pub out_refund_no: String,
}

struct Credentials {
    slots: std::collections::BTreeMap<String, String>,
}

impl Credentials {
    fn get(&self, slot: &str) -> &str {
        self.slots.get(slot).map(String::as_str).unwrap_or("")
    }
}

fn channel_refs(channel: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match channel {
        "wechat" => Some((WECHAT_SLOTS, WECHAT_REQUIRED)),
        "alipay" => Some((ALIPAY_SLOTS, ALIPAY_REQUIRED)),
        _ => None,
    }
}

fn env_ref(channel: &str, slot: &str) -> String {
    let name = match (channel, slot) {
        ("wechat", "appid") => "WECHATPAY_APPID",
        ("wechat", "mchid") => "WECHATPAY_MCHID",
        ("wechat", "api_v3_key") => "WECHATPAY_API_V3_KEY",
        ("wechat", "serial_no") => "WECHATPAY_CERT_SERIAL_NO",
        ("wechat", "private_key") => "WECHATPAY_PRIVATE_KEY",
        ("wechat", "platform_cert") => "WECHATPAY_PLATFORM_CERT",
        ("wechat", "notify_url") => "WECHATPAY_NOTIFY_URL",
        ("wechat", "base_url") => "WECHATPAY_BASE_URL",
        ("alipay", "app_id") => "ALIPAY_APP_ID",
        ("alipay", "private_key") => "ALIPAY_PRIVATE_KEY",
        ("alipay", "public_key") => "ALIPAY_PUBLIC_KEY",
        ("alipay", "notify_url") => "ALIPAY_NOTIFY_URL",
        ("alipay", "gateway") => "ALIPAY_GATEWAY",
        _ => return String::new(),
    };
    format!("env://{name}")
}

fn payment_secret_key(state: &AppState) -> Option<String> {
    state.config.platform_secret_key.clone()
}

fn open_sealed(secret_key: &str, blob: &str) -> Option<String> {
    let key = DigestSha256::digest(format!("payment-channel-secret:{secret_key}").as_bytes());
    let cipher = Aes256Gcm::new_from_slice(&key).ok()?;
    let bytes = base64::engine::general_purpose::URL_SAFE
        .decode(blob)
        .ok()?;
    if bytes.len() < 12 {
        return None;
    }
    let (nonce_bytes, ciphertext) = bytes.split_at(12);
    let nonce = Nonce::from_slice(nonce_bytes);
    let plaintext = cipher
        .decrypt(
            nonce,
            Payload {
                msg: ciphertext,
                aad: PAYMENT_SCOPE,
            },
        )
        .ok()?;
    String::from_utf8(plaintext).ok()
}

async fn stored_secret(
    state: &AppState,
    channel: &str,
    slot: &str,
    secret_key: &str,
) -> Option<String> {
    let pool = state.identity_pool.as_ref()?;
    let sealed = sqlx::query_scalar::<_, String>(
        "SELECT sealed_value FROM core_paymentchannelsecret WHERE channel = ? AND slot = ? LIMIT 1",
    )
    .bind(channel)
    .bind(slot)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()?;
    open_sealed(secret_key, &sealed)
}

async fn credentials(state: &AppState, channel: &str) -> Result<Credentials, ProviderError> {
    let Some((slots, required)) = channel_refs(channel) else {
        return Err(ProviderError::new(
            "PAYMENT_CHANNEL_NOT_SUPPORTED",
            "Unsupported payment channel.",
        ));
    };
    let secret_key = payment_secret_key(state);
    let mut resolved = std::collections::BTreeMap::new();
    for slot in slots {
        let reference = env_ref(channel, slot);
        let env_value = reference
            .strip_prefix("env://")
            .and_then(|name| std::env::var(name).ok())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let value = match env_value {
            Some(value) => Some(value),
            None => match secret_key.as_deref() {
                Some(key) => stored_secret(state, channel, slot, key).await,
                None => None,
            },
        };
        if let Some(value) = value {
            resolved.insert(slot.to_string(), value);
        }
    }
    let missing: Vec<&str> = required
        .iter()
        .filter(|slot| !resolved.contains_key(**slot))
        .copied()
        .collect();
    if !missing.is_empty() {
        return Err(ProviderError::new(
            "PAYMENT_PROVIDER_NOT_CONFIGURED",
            format!(
                "Payment channel {channel} is missing credentials: {}.",
                missing.join(", ")
            ),
        ));
    }
    Ok(Credentials { slots: resolved })
}

pub async fn is_configured(state: &AppState, channel: &str) -> bool {
    credentials(state, channel).await.is_ok()
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or(0)
}

fn pem_body(pem: &str) -> String {
    pem.lines()
        .filter(|line| !line.trim_start().starts_with("-----"))
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("")
}

fn parse_private_key(pem: &str) -> Result<RsaPrivateKey, ProviderError> {
    let normalized = if pem.contains("BEGIN") {
        pem.trim().to_string()
    } else {
        format!("-----BEGIN PRIVATE KEY-----\n{pem}\n-----END PRIVATE KEY-----")
    };
    RsaPrivateKey::from_pkcs8_pem(&normalized)
        .or_else(|_| RsaPrivateKey::from_pkcs1_pem(&normalized))
        .map_err(|_| {
            ProviderError::new(
                "PAYMENT_PROVIDER_NOT_CONFIGURED",
                "Invalid merchant private key.",
            )
        })
}

fn parse_public_key(pem: &str) -> Result<RsaPublicKey, ProviderError> {
    let normalized = if pem.contains("BEGIN") {
        pem.trim().to_string()
    } else {
        format!("-----BEGIN PUBLIC KEY-----\n{pem}\n-----END PUBLIC KEY-----")
    };
    RsaPublicKey::from_public_key_pem(&normalized)
        .map_err(|_| ProviderError::new("PAYMENT_PROVIDER_NOT_CONFIGURED", "Invalid public key."))
}

fn sign_sha256(key: &RsaPrivateKey, message: &[u8]) -> Result<Vec<u8>, ProviderError> {
    let signing_key = SigningKey::<Sha256>::new(key.clone());
    signing_key
        .try_sign(message)
        .map(|signature| signature.to_bytes().to_vec())
        .map_err(|_| {
            ProviderError::new(
                "PAYMENT_PROVIDER_NOT_CONFIGURED",
                "Could not sign the payment request.",
            )
        })
}

fn verify_sha256(key: &RsaPublicKey, message: &[u8], signature: &[u8]) -> bool {
    let verifying_key = VerifyingKey::<Sha256>::new(key.clone());
    Signature::try_from(signature)
        .ok()
        .is_some_and(|signature| verifying_key.verify(message, &signature).is_ok())
}

// ---------------------------------------------------------------- X.509 DER

fn der_length(bytes: &[u8], index: usize) -> Option<(usize, usize)> {
    let first = *bytes.get(index)? as usize;
    if first < 0x80 {
        return Some((first, index + 1));
    }
    let count = first & 0x7f;
    if count == 0 || count > 4 {
        return None;
    }
    let mut length = 0usize;
    for offset in 0..count {
        length = (length << 8) | *bytes.get(index + 1 + offset)? as usize;
    }
    Some((length, index + 1 + count))
}

fn der_elements(bytes: &[u8]) -> Option<Vec<(u8, Vec<u8>)>> {
    let mut elements = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        let tag = *bytes.get(index)?;
        let (length, content_start) = der_length(bytes, index + 1)?;
        let end = content_start.checked_add(length)?;
        if end > bytes.len() {
            return None;
        }
        elements.push((tag, bytes[content_start..end].to_vec()));
        index = end;
    }
    Some(elements)
}

fn der_wrap(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let length = content.len();
    if length < 0x80 {
        out.push(length as u8);
    } else {
        let bytes = length.to_be_bytes();
        let first = bytes
            .iter()
            .position(|byte| *byte != 0)
            .unwrap_or(bytes.len() - 1);
        let count = bytes.len() - first;
        out.push(0x80 | count as u8);
        out.extend_from_slice(&bytes[first..]);
    }
    out.extend_from_slice(content);
    out
}

struct PlatformCertificate {
    serial_hex: String,
    public_key_pem: String,
}

fn parse_platform_certificate(pem: &str) -> Result<PlatformCertificate, ProviderError> {
    let der = base64::engine::general_purpose::STANDARD
        .decode(pem_body(pem))
        .map_err(|_| {
            ProviderError::new(
                "PAYMENT_PROVIDER_NOT_CONFIGURED",
                "Invalid platform certificate PEM.",
            )
        })?;
    let outer = der_elements(&der).ok_or_else(|| {
        ProviderError::new(
            "PAYMENT_PROVIDER_NOT_CONFIGURED",
            "Invalid platform certificate DER.",
        )
    })?;
    let tbs = outer
        .first()
        .filter(|(tag, _)| *tag == 0x30)
        .map(|(_, content)| content.as_slice())
        .ok_or_else(|| {
            ProviderError::new("PAYMENT_PROVIDER_NOT_CONFIGURED", "Certificate has no TBS.")
        })?;
    let fields = der_elements(tbs).ok_or_else(|| {
        ProviderError::new(
            "PAYMENT_PROVIDER_NOT_CONFIGURED",
            "Invalid certificate TBS.",
        )
    })?;
    let mut index = 0usize;
    if fields.first().is_some_and(|(tag, _)| *tag == 0xa0) {
        index = 1;
    }
    let (tag, serial) = fields.get(index).ok_or_else(|| {
        ProviderError::new(
            "PAYMENT_PROVIDER_NOT_CONFIGURED",
            "Certificate has no serial.",
        )
    })?;
    if *tag != 0x02 {
        return Err(ProviderError::new(
            "PAYMENT_PROVIDER_NOT_CONFIGURED",
            "Certificate serial is not an integer.",
        ));
    }
    let serial_hex = serial
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<String>()
        .trim_start_matches('0')
        .to_string();
    let spki = fields
        .iter()
        .skip(index + 1)
        .find(|(tag, _)| *tag == 0x30)
        .map(|(_, content)| content)
        .ok_or_else(|| {
            ProviderError::new(
                "PAYMENT_PROVIDER_NOT_CONFIGURED",
                "Certificate has no public key.",
            )
        })?;
    let spki_der = der_wrap(0x30, spki);
    let body = base64::engine::general_purpose::STANDARD.encode(spki_der);
    let mut lines = String::new();
    for chunk in body.as_bytes().chunks(64) {
        lines.push_str(&String::from_utf8_lossy(chunk));
        lines.push('\n');
    }
    let public_key_pem = format!("-----BEGIN PUBLIC KEY-----\n{lines}-----END PUBLIC KEY-----\n");
    // Fail early when the extracted key is not usable.
    parse_public_key(&public_key_pem)?;
    Ok(PlatformCertificate {
        serial_hex,
        public_key_pem,
    })
}

// ------------------------------------------------------------- HTTP helpers

fn http_client() -> Result<reqwest::Client, ProviderError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .https_only(false)
        .build()
        .map_err(|error| ProviderError::unavailable(error.to_string()))
}

async fn send_with_retry(
    request: impl Fn() -> reqwest::RequestBuilder,
) -> Result<reqwest::Response, ProviderError> {
    let client = http_client()?;
    let mut last: Option<String> = None;
    for attempt in 0..3 {
        let response = request().send().await;
        match response {
            Ok(response)
                if response.status().as_u16() < 500 && response.status().as_u16() != 429 =>
            {
                return Ok(response)
            }
            Ok(response) => {
                last = Some(format!("HTTP {}", response.status()));
            }
            Err(error) => {
                if error.is_timeout() {
                    last = Some("timeout".to_string());
                } else {
                    last = Some(error.to_string());
                }
            }
        }
        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    }
    let _ = client;
    Err(ProviderError::unavailable(format!(
        "Payment provider is unreachable: {}.",
        last.unwrap_or_default()
    )))
}

// --------------------------------------------------------------- WeChat Pay

fn wechat_trade_state(value: &str) -> &'static str {
    match value {
        "SUCCESS" => "paid",
        "PAYERROR" => "failed",
        "CLOSED" => "closed",
        "REVOKED" => "refunded",
        _ => "unknown",
    }
}

fn wechat_refund_state(value: &str) -> &'static str {
    match value {
        "SUCCESS" => "refunded",
        "PROCESSING" => "pending",
        "ABNORMAL" | "CLOSED" => "refund_abnormal",
        _ => "unknown",
    }
}

fn wechat_platform_key(creds: &Credentials) -> Result<PlatformCertificate, ProviderError> {
    parse_platform_certificate(creds.get("platform_cert"))
}

fn wechat_verify_response(
    creds: &Credentials,
    headers: &reqwest::header::HeaderMap,
    body: &[u8],
) -> Result<(), ProviderError> {
    if body.is_empty() {
        return Ok(());
    }
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let timestamp = header("Wechatpay-Timestamp");
    let nonce = header("Wechatpay-Nonce");
    let signature = header("Wechatpay-Signature");
    let serial = header("Wechatpay-Serial");
    if timestamp.is_empty() || nonce.is_empty() || signature.is_empty() || serial.is_empty() {
        return Err(ProviderError::untrusted(
            "WeChat Pay response is missing its signature headers.",
        ));
    }
    let certificate = wechat_platform_key(creds)?;
    if serial.to_uppercase() != certificate.serial_hex.to_uppercase() {
        return Err(ProviderError::untrusted(
            "WeChat Pay signed the response with an unknown certificate.",
        ));
    }
    let signed_at = timestamp.parse::<i64>().map_err(|_| {
        ProviderError::untrusted("WeChat Pay response timestamp is not an integer.")
    })?;
    if (unix_now() - signed_at).abs() > 300 {
        return Err(ProviderError::untrusted(
            "WeChat Pay response signature is outside the accepted window.",
        ));
    }
    let body_text = std::str::from_utf8(body)
        .map_err(|_| ProviderError::untrusted("WeChat Pay response body is not UTF-8."))?;
    let message = format!("{timestamp}\n{nonce}\n{body_text}\n");
    let signature_bytes = base64::engine::general_purpose::STANDARD
        .decode(signature)
        .map_err(|_| ProviderError::untrusted("WeChat Pay signature is not base64."))?;
    let public_key = parse_public_key(&certificate.public_key_pem)?;
    if !verify_sha256(&public_key, message.as_bytes(), &signature_bytes) {
        return Err(ProviderError::untrusted(
            "WeChat Pay response signature does not verify.",
        ));
    }
    Ok(())
}

async fn wechat_request(
    creds: &Credentials,
    method: &str,
    path: &str,
    query: &str,
    body: Option<&Value>,
) -> Result<Value, ProviderError> {
    let private_key = parse_private_key(creds.get("private_key"))?;
    let body_text = body
        .map(|value| serde_json::to_string(value).unwrap_or_default())
        .unwrap_or_default();
    let timestamp = unix_now().to_string();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let target = if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{query}")
    };
    let message = format!("{method}\n{target}\n{timestamp}\n{nonce}\n{body_text}\n");
    let signature = base64::engine::general_purpose::STANDARD
        .encode(sign_sha256(&private_key, message.as_bytes())?);
    let authorization = format!(
        "WECHATPAY2-SHA256-RSA2048 mchid=\"{}\",nonce_str=\"{}\",timestamp=\"{}\",serial_no=\"{}\",signature=\"{}\"",
        creds.get("mchid"),
        nonce,
        timestamp,
        creds.get("serial_no"),
        signature
    );
    let base_url = {
        let configured = creds.get("base_url").trim_end_matches('/');
        if configured.is_empty() {
            "https://api.mch.weixin.qq.com"
        } else {
            configured
        }
    };
    let url = format!("{base_url}{target}");
    let response = send_with_retry(|| {
        let mut builder = match method {
            "POST" => reqwest::Client::new().post(&url),
            _ => reqwest::Client::new().get(&url),
        };
        builder = builder
            .header("Accept", "application/json")
            .header("Authorization", &authorization);
        if !body_text.is_empty() {
            builder = builder
                .header("Content-Type", "application/json")
                .body(body_text.clone());
        }
        builder
    })
    .await?;
    let status = response.status();
    let response_headers = response.headers().clone();
    let bytes = response
        .bytes()
        .await
        .map_err(|error| ProviderError::unavailable(error.to_string()))?;
    if !status.is_success() {
        let upstream_code = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("code")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let mut error = ProviderError::upstream(format!("WeChat Pay returned HTTP {status}."));
        error.upstream_code = upstream_code;
        return Err(error);
    }
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    wechat_verify_response(creds, &response_headers, &bytes)?;
    serde_json::from_slice(&bytes)
        .map_err(|_| ProviderError::upstream("WeChat Pay returned an unparsable response."))
}

async fn wechat_create(
    creds: &Credentials,
    order: &OrderContext,
) -> Result<CreatedPayment, ProviderError> {
    let payload = json!({
        "appid": creds.get("appid"),
        "mchid": creds.get("mchid"),
        "description": format!("Order {} - {}", order.id, order.plan_code),
        "out_trade_no": order.id,
        "notify_url": creds.get("notify_url"),
        "amount": {"total": order.amount_cents, "currency": order.currency},
    });
    let data = wechat_request(
        creds,
        "POST",
        "/v3/pay/transactions/native",
        "",
        Some(&payload),
    )
    .await?;
    Ok(CreatedPayment {
        provider: "wechat_v3".to_string(),
        trade_no: order.id.clone(),
        instructions: json!({
            "provider": "wechat_v3",
            "trade_no": order.id,
            "prepay_id": data.get("prepay_id").cloned().unwrap_or(json!("")),
            "code_url": data.get("code_url").cloned().unwrap_or(json!("")),
        }),
    })
}

async fn wechat_query(
    creds: &Credentials,
    order: &OrderContext,
) -> Result<ProviderOrderState, ProviderError> {
    let query = format!("mchid={}", creds.get("mchid"));
    let data = wechat_request(
        creds,
        "GET",
        &format!("/v3/pay/transactions/out-trade-no/{}", order.id),
        &query,
        None,
    )
    .await?;
    Ok(ProviderOrderState {
        status: wechat_trade_state(
            data.get("trade_state")
                .and_then(Value::as_str)
                .unwrap_or(""),
        )
        .to_string(),
        amount_cents: data
            .get("amount")
            .and_then(|amount| amount.get("total"))
            .and_then(Value::as_i64),
    })
}

async fn wechat_close(creds: &Credentials, order: &OrderContext) -> Result<(), ProviderError> {
    let payload = json!({"mchid": creds.get("mchid")});
    match wechat_request(
        creds,
        "POST",
        &format!("/v3/pay/transactions/out-trade-no/{}/close", order.id),
        "",
        Some(&payload),
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(error)
            if matches!(
                error.upstream_code.as_str(),
                "ORDER_CLOSED" | "ORDER_NOT_EXIST"
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

async fn wechat_refund(
    creds: &Credentials,
    order: &OrderContext,
    reason: &str,
    cents: i64,
    reference: &str,
) -> Result<RefundReceipt, ProviderError> {
    let payload = json!({
        "out_trade_no": order.id,
        "out_refund_no": reference,
        "reason": reason.chars().take(200).collect::<String>(),
        "amount": {"refund": cents, "total": order.amount_cents, "currency": order.currency},
    });
    let data = wechat_request(
        creds,
        "POST",
        "/v3/refund/domestic/refunds",
        "",
        Some(&payload),
    )
    .await?;
    Ok(RefundReceipt {
        provider: "wechat_v3".to_string(),
        refund_id: data
            .get("refund_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        status: data
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        out_refund_no: reference.to_string(),
    })
}

fn wechat_decrypt_resource(resource: &Value, key: &str) -> Result<Value, ProviderError> {
    let ciphertext = resource
        .get("ciphertext")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ProviderError::new("PAYMENT_SIGNATURE_INVALID", "Missing callback ciphertext.")
        })?;
    let nonce = resource
        .get("nonce")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ProviderError::new("PAYMENT_SIGNATURE_INVALID", "Missing callback nonce.")
        })?;
    let associated = resource
        .get("associated_data")
        .and_then(Value::as_str)
        .unwrap_or("");
    let key_bytes = key.as_bytes();
    if key_bytes.len() != 32 || nonce.len() != 12 {
        return Err(ProviderError::new(
            "PAYMENT_PROVIDER_NOT_CONFIGURED",
            "The WeChat api_v3 key or callback nonce has the wrong length.",
        ));
    }
    let cipher = Aes256Gcm::new_from_slice(key_bytes).map_err(|_| {
        ProviderError::new("PAYMENT_PROVIDER_NOT_CONFIGURED", "Invalid api_v3 key.")
    })?;
    let ciphertext = base64::engine::general_purpose::STANDARD
        .decode(ciphertext)
        .map_err(|_| {
            ProviderError::new("PAYMENT_SIGNATURE_INVALID", "Invalid callback ciphertext.")
        })?;
    let aad = associated.as_bytes();
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(nonce.as_bytes()),
            Payload {
                msg: &ciphertext,
                aad,
            },
        )
        .map_err(|_| {
            ProviderError::new("PAYMENT_SIGNATURE_INVALID", "Callback decryption failed.")
        })?;
    serde_json::from_slice(&plaintext).map_err(|_| {
        ProviderError::new(
            "PAYMENT_SIGNATURE_INVALID",
            "Callback plaintext is not JSON.",
        )
    })
}

fn wechat_verify_callback(
    creds: &Credentials,
    headers: &axum::http::HeaderMap,
    body: &[u8],
) -> CallbackOutcome {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let timestamp = header("wechatpay-timestamp");
    let nonce = header("wechatpay-nonce");
    let serial = header("wechatpay-serial");
    let signature = header("wechatpay-signature");
    let missing = [
        ("timestamp", &timestamp),
        ("nonce", &nonce),
        ("serial", &serial),
        ("signature", &signature),
    ]
    .iter()
    .filter(|(_, value)| value.is_empty())
    .map(|(name, _)| *name)
    .collect::<Vec<_>>();
    if !missing.is_empty() {
        return CallbackOutcome {
            ok: false,
            message: format!("missing headers: {}", missing.join(", ")),
            ..Default::default()
        };
    }
    let certificate = match parse_platform_certificate(creds.get("platform_cert")) {
        Ok(certificate) => certificate,
        Err(error) => {
            return CallbackOutcome {
                ok: false,
                message: error.message,
                ..Default::default()
            }
        }
    };
    if serial.to_lowercase() != certificate.serial_hex.to_lowercase() {
        return CallbackOutcome {
            ok: false,
            message: "untrusted platform certificate serial".to_string(),
            ..Default::default()
        };
    }
    let signature = match base64::engine::general_purpose::STANDARD.decode(&signature) {
        Ok(signature) => signature,
        Err(_) => {
            return CallbackOutcome {
                ok: false,
                message: "signature decode failed".to_string(),
                ..Default::default()
            }
        }
    };
    let message = format!("{timestamp}\n{nonce}\n");
    let mut signed = message.into_bytes();
    signed.extend_from_slice(body);
    signed.push(b'\n');
    let public_key = match parse_public_key(&certificate.public_key_pem) {
        Ok(key) => key,
        Err(error) => {
            return CallbackOutcome {
                ok: false,
                message: error.message,
                ..Default::default()
            }
        }
    };
    if !verify_sha256(&public_key, &signed, &signature) {
        return CallbackOutcome {
            ok: false,
            message: "signature invalid".to_string(),
            ..Default::default()
        };
    }
    let envelope: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => {
            return CallbackOutcome {
                ok: false,
                message: "callback body is not JSON".to_string(),
                ..Default::default()
            }
        }
    };
    let resource = envelope.get("resource").cloned().unwrap_or(json!({}));
    let plaintext = match wechat_decrypt_resource(&resource, creds.get("api_v3_key")) {
        Ok(value) => value,
        Err(error) => {
            return CallbackOutcome {
                ok: false,
                message: error.message,
                ..Default::default()
            }
        }
    };
    let event_type = envelope
        .get("event_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    if event_type.starts_with("REFUND.") {
        let amount = plaintext
            .get("amount")
            .and_then(|amount| amount.get("refund"))
            .and_then(Value::as_i64);
        let refund_reference = plaintext
            .get("out_refund_no")
            .and_then(Value::as_str)
            .or_else(|| plaintext.get("refund_id").and_then(Value::as_str))
            .map(str::to_string);
        return CallbackOutcome {
            ok: true,
            status: wechat_refund_state(
                plaintext
                    .get("refund_status")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            )
            .to_string(),
            order_reference: plaintext
                .get("out_trade_no")
                .and_then(Value::as_str)
                .map(str::to_string),
            amount_cents: amount,
            refund_reference,
            raw: plaintext,
            message: String::new(),
        };
    }
    CallbackOutcome {
        ok: true,
        status: wechat_trade_state(
            plaintext
                .get("trade_state")
                .and_then(Value::as_str)
                .unwrap_or(""),
        )
        .to_string(),
        order_reference: plaintext
            .get("out_trade_no")
            .and_then(Value::as_str)
            .map(str::to_string),
        amount_cents: plaintext
            .get("amount")
            .and_then(|amount| amount.get("total"))
            .and_then(Value::as_i64),
        raw: plaintext,
        message: String::new(),
        refund_reference: None,
    }
}

// ------------------------------------------------------------------- Alipay

fn alipay_trade_state(value: &str) -> &'static str {
    match value {
        "TRADE_SUCCESS" | "TRADE_FINISHED" => "paid",
        "TRADE_CLOSED" => "closed",
        "WAIT_BUYER_PAY" => "pending",
        _ => "unknown",
    }
}

fn alipay_signed_content(params: &Map<String, Value>) -> String {
    let mut items: Vec<(&String, &Value)> = params
        .iter()
        .filter(|(key, _)| key.as_str() != "sign" && key.as_str() != "sign_type")
        .filter(|(_, value)| !value.as_str().map(str::is_empty).unwrap_or(false))
        .collect();
    items.sort_by(|left, right| left.0.cmp(right.0));
    items
        .into_iter()
        .map(|(key, value)| format!("{key}={}", value.as_str().unwrap_or("")))
        .collect::<Vec<_>>()
        .join("&")
}

fn alipay_key_text(value: &str, private: bool) -> String {
    if value.contains("BEGIN") {
        return value.trim().to_string();
    }
    let header = if private { "PRIVATE KEY" } else { "PUBLIC KEY" };
    format!("-----BEGIN {header}-----\n{value}\n-----END {header}-----\n")
}

fn alipay_public_key(creds: &Credentials) -> Result<RsaPublicKey, ProviderError> {
    parse_public_key(&alipay_key_text(creds.get("public_key"), false))
}

fn alipay_sign(creds: &Credentials, params: &Map<String, Value>) -> Result<String, ProviderError> {
    let key = parse_private_key(&alipay_key_text(creds.get("private_key"), true))?;
    let content = alipay_signed_content(params);
    Ok(base64::engine::general_purpose::STANDARD.encode(sign_sha256(&key, content.as_bytes())?))
}

fn alipay_node_text(payload: &str, node_key: &str) -> String {
    let marker = format!("\"{node_key}\"");
    let Some(marker_index) = payload.find(&marker) else {
        return String::new();
    };
    let Some(start_offset) = payload[marker_index + marker.len()..].find('{') else {
        return String::new();
    };
    let start = marker_index + marker.len() + start_offset;
    let mut depth = 0i64;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, ch) in payload[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return payload[start..start + offset + 1].to_string();
                }
            }
            _ => {}
        }
    }
    String::new()
}

async fn alipay_request(
    creds: &Credentials,
    method: &str,
    biz: Value,
) -> Result<Value, ProviderError> {
    let mut params = Map::new();
    params.insert("app_id".into(), json!(creds.get("app_id")));
    params.insert("method".into(), json!(method));
    params.insert("charset".into(), json!("utf-8"));
    params.insert("sign_type".into(), json!("RSA2"));
    params.insert(
        "timestamp".into(),
        json!(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
    );
    params.insert("version".into(), json!("1.0"));
    params.insert("notify_url".into(), json!(creds.get("notify_url")));
    params.insert(
        "biz_content".into(),
        json!(serde_json::to_string(&biz).unwrap_or_default()),
    );
    let signature = alipay_sign(creds, &params)?;
    params.insert("sign".into(), json!(signature));
    let gateway = {
        let configured = creds.get("gateway").trim_end_matches('/');
        if configured.is_empty() {
            "https://openapi.alipay.com/gateway.do"
        } else {
            configured
        }
    };
    let form = params
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                key,
                url::form_urlencoded::byte_serialize(value.as_str().unwrap_or("").as_bytes())
                    .collect::<String>()
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    let response = send_with_retry(|| {
        reqwest::Client::new()
            .post(gateway)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form.clone())
    })
    .await?;
    let status = response.status();
    let payload = response
        .text()
        .await
        .map_err(|error| ProviderError::unavailable(error.to_string()))?;
    if !status.is_success() {
        return Err(ProviderError::upstream(format!(
            "Alipay returned HTTP {status}."
        )));
    }
    let envelope: Value = serde_json::from_str(&payload)
        .map_err(|_| ProviderError::upstream("Alipay returned an unparsable response."))?;
    let node_key = format!("{}_response", method.replace('.', "_"));
    let node_text = alipay_node_text(&payload, &node_key);
    if node_text.is_empty() {
        return Err(ProviderError::untrusted(
            "Alipay response node could not be isolated for verification.",
        ));
    }
    let signature = envelope.get("sign").and_then(Value::as_str).unwrap_or("");
    if signature.is_empty() {
        return Err(ProviderError::untrusted(
            "Alipay response is missing its signature.",
        ));
    }
    let signature_bytes = base64::engine::general_purpose::STANDARD
        .decode(signature)
        .map_err(|_| ProviderError::untrusted("Alipay signature is not base64."))?;
    let public_key = alipay_public_key(creds)?;
    if !verify_sha256(&public_key, node_text.as_bytes(), &signature_bytes) {
        return Err(ProviderError::untrusted(
            "Alipay response signature does not verify.",
        ));
    }
    let node = envelope.get(&node_key).cloned().unwrap_or(json!({}));
    if node.get("code").and_then(Value::as_str) != Some("10000") {
        let reason = node
            .get("sub_code")
            .and_then(Value::as_str)
            .or_else(|| node.get("msg").and_then(Value::as_str))
            .unwrap_or("unknown");
        let mut error = ProviderError::upstream(format!("Alipay declined the request: {reason}."));
        error.upstream_code = node
            .get("sub_code")
            .and_then(Value::as_str)
            .or_else(|| node.get("code").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        return Err(error);
    }
    Ok(node)
}

fn yuan_to_cents(value: &str) -> Option<i64> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .map(|amount| (amount * 100.0).round() as i64)
}

fn cents_to_yuan(cents: i64) -> String {
    format!("{:.2}", cents as f64 / 100.0)
}

async fn alipay_create(
    creds: &Credentials,
    order: &OrderContext,
) -> Result<CreatedPayment, ProviderError> {
    let biz = json!({
        "out_trade_no": order.id,
        "total_amount": cents_to_yuan(order.amount_cents),
        "subject": format!("Order {} - {}", order.id, order.plan_code),
        "product_code": "QRCODE_OFFLINE",
    });
    let node = alipay_request(creds, "alipay.trade.precreate", biz).await?;
    Ok(CreatedPayment {
        provider: "alipay".to_string(),
        trade_no: order.id.clone(),
        instructions: json!({
            "provider": "alipay",
            "trade_no": order.id,
            "qr_code": node.get("qr_code").cloned().unwrap_or(json!("")),
        }),
    })
}

async fn alipay_query(
    creds: &Credentials,
    order: &OrderContext,
) -> Result<ProviderOrderState, ProviderError> {
    let node = alipay_request(
        creds,
        "alipay.trade.query",
        json!({"out_trade_no": order.id}),
    )
    .await?;
    Ok(ProviderOrderState {
        status: alipay_trade_state(
            node.get("trade_status")
                .and_then(Value::as_str)
                .unwrap_or(""),
        )
        .to_string(),
        amount_cents: node
            .get("total_amount")
            .and_then(Value::as_str)
            .and_then(yuan_to_cents),
    })
}

async fn alipay_close(creds: &Credentials, order: &OrderContext) -> Result<(), ProviderError> {
    match alipay_request(
        creds,
        "alipay.trade.close",
        json!({"out_trade_no": order.id}),
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(error) => {
            // Alipay reports these as sub codes when the trade is already gone.
            if matches!(
                error.upstream_code.as_str(),
                "ACQ.TRADE_NOT_EXIST" | "ACQ.TRADE_STATUS_ERROR"
            ) {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

async fn alipay_refund(
    creds: &Credentials,
    order: &OrderContext,
    reason: &str,
    cents: i64,
    reference: &str,
) -> Result<RefundReceipt, ProviderError> {
    let node = alipay_request(
        creds,
        "alipay.trade.refund",
        json!({
            "out_trade_no": order.id,
            "out_request_no": reference,
            "refund_amount": cents_to_yuan(cents),
            "refund_reason": reason.chars().take(200).collect::<String>(),
        }),
    )
    .await?;
    let settled = matches!(
        node.get("fund_change").and_then(Value::as_str),
        Some("Y") | Some("y")
    );
    Ok(RefundReceipt {
        provider: "alipay".to_string(),
        refund_id: node
            .get("trade_no")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        status: if settled { "SUCCESS" } else { "PENDING" }.to_string(),
        out_refund_no: reference.to_string(),
    })
}

fn decode_form(body: &[u8]) -> Map<String, Value> {
    url::form_urlencoded::parse(body)
        .into_owned()
        .map(|(key, value)| (key, json!(value)))
        .collect()
}

fn alipay_verify_callback(creds: &Credentials, body: &[u8]) -> CallbackOutcome {
    let mut params = decode_form(body);
    let signature = match params
        .remove("sign")
        .and_then(|value| value.as_str().map(str::to_string))
    {
        Some(value) if !value.is_empty() => value,
        _ => {
            return CallbackOutcome {
                ok: false,
                message: "missing sign".to_string(),
                ..Default::default()
            }
        }
    };
    params.remove("sign_type");
    let content = alipay_signed_content(&params);
    let signature_bytes = match base64::engine::general_purpose::STANDARD.decode(&signature) {
        Ok(bytes) => bytes,
        Err(_) => {
            return CallbackOutcome {
                ok: false,
                message: "signature decode failed".to_string(),
                ..Default::default()
            }
        }
    };
    let public_key = match alipay_public_key(creds) {
        Ok(key) => key,
        Err(error) => {
            return CallbackOutcome {
                ok: false,
                message: error.message,
                ..Default::default()
            }
        }
    };
    if !verify_sha256(&public_key, content.as_bytes(), &signature_bytes) {
        return CallbackOutcome {
            ok: false,
            message: "signature invalid".to_string(),
            ..Default::default()
        };
    }
    let raw: Value = params
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<Map<String, Value>>()
        .into();
    let status = alipay_trade_state(
        params
            .get("trade_status")
            .and_then(Value::as_str)
            .unwrap_or(""),
    )
    .to_string();
    CallbackOutcome {
        ok: true,
        status,
        order_reference: params
            .get("out_trade_no")
            .and_then(Value::as_str)
            .map(str::to_string),
        amount_cents: params
            .get("total_amount")
            .and_then(Value::as_str)
            .and_then(yuan_to_cents),
        raw,
        message: String::new(),
        refund_reference: params
            .get("out_biz_no")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

// ------------------------------------------------------------ public surface

pub async fn create_payment(
    state: &AppState,
    channel: &str,
    order: &OrderContext,
) -> Result<CreatedPayment, ProviderError> {
    let creds = credentials(state, channel).await?;
    match channel {
        "wechat" => wechat_create(&creds, order).await,
        "alipay" => alipay_create(&creds, order).await,
        _ => Err(ProviderError::new(
            "PAYMENT_CHANNEL_NOT_SUPPORTED",
            "Unsupported payment channel.",
        )),
    }
}

pub async fn query_order(
    state: &AppState,
    channel: &str,
    order: &OrderContext,
) -> Result<ProviderOrderState, ProviderError> {
    let creds = credentials(state, channel).await?;
    match channel {
        "wechat" => wechat_query(&creds, order).await,
        "alipay" => alipay_query(&creds, order).await,
        _ => Err(ProviderError::new(
            "PAYMENT_CHANNEL_NOT_SUPPORTED",
            "Unsupported payment channel.",
        )),
    }
}

pub async fn close_payment(
    state: &AppState,
    channel: &str,
    order: &OrderContext,
) -> Result<(), ProviderError> {
    let creds = credentials(state, channel).await?;
    match channel {
        "wechat" => wechat_close(&creds, order).await,
        "alipay" => alipay_close(&creds, order).await,
        _ => Err(ProviderError::new(
            "PAYMENT_CHANNEL_NOT_SUPPORTED",
            "Unsupported payment channel.",
        )),
    }
}

pub async fn refund_payment(
    state: &AppState,
    channel: &str,
    order: &OrderContext,
    reason: &str,
    cents: i64,
    reference: &str,
) -> Result<RefundReceipt, ProviderError> {
    let creds = credentials(state, channel).await?;
    match channel {
        "wechat" => wechat_refund(&creds, order, reason, cents, reference).await,
        "alipay" => alipay_refund(&creds, order, reason, cents, reference).await,
        _ => Err(ProviderError::new(
            "PAYMENT_CHANNEL_NOT_SUPPORTED",
            "Unsupported payment channel.",
        )),
    }
}

/// Validate the stored provider configuration without contacting the provider.
///
/// Real end-to-end payments still need merchant credentials and a public
/// callback URL, but this catches malformed keys, certificates, and URLs before
/// an operator discovers them during checkout.
/// Confirm that the provider accepts these merchant credentials.
///
/// The probe queries a random trade number: a signed request that reaches the
/// provider returns "not found" for both WeChat Pay v3 and Alipay, which proves
/// the key, serial number and platform certificate were accepted without
/// creating or charging anything.
pub async fn probe_channel(state: &AppState, channel: &str) -> Result<(), ProviderError> {
    let order = OrderContext {
        id: format!("probe-{}", uuid::Uuid::new_v4()),
        amount_cents: 1,
        currency: "CNY".to_string(),
        plan_code: "probe".to_string(),
    };
    let creds = credentials(state, channel).await?;
    let result = match channel {
        "wechat" => wechat_query(&creds, &order).await,
        "alipay" => alipay_query(&creds, &order).await,
        _ => {
            return Err(ProviderError::new(
                "PAYMENT_CHANNEL_NOT_SUPPORTED",
                "Unsupported payment channel.",
            ))
        }
    };
    match result {
        Ok(_) => Ok(()),
        Err(error) if probe_code_is_expected(&error.upstream_code) => Ok(()),
        Err(error) => Err(error),
    }
}

fn probe_code_is_expected(code: &str) -> bool {
    matches!(code, "ORDER_NOT_EXIST" | "ACQ.TRADE_NOT_EXIST")
}

pub async fn validate_configuration(
    state: &AppState,
    channel: &str,
) -> Result<Vec<String>, ProviderError> {
    let creds = credentials(state, channel).await?;
    let mut issues = Vec::new();
    match channel {
        "wechat" => {
            if creds.get("api_v3_key").len() != 32 {
                issues.push("api_v3_key must be exactly 32 bytes.".to_string());
            }
            if creds.get("serial_no").trim().is_empty() {
                issues.push("serial_no is missing.".to_string());
            }
            if let Err(error) = parse_private_key(creds.get("private_key")) {
                issues.push(format!("private_key: {}", error.message));
            }
            match parse_platform_certificate(creds.get("platform_cert")) {
                Ok(certificate) => {
                    let declared = creds
                        .get("serial_no")
                        .chars()
                        .filter(|ch| ch.is_ascii_hexdigit())
                        .collect::<String>()
                        .to_ascii_uppercase();
                    let actual = certificate.serial_hex.to_ascii_uppercase();
                    if !declared.is_empty() && declared != actual {
                        issues.push(format!(
                            "serial_no {declared} does not match the platform certificate serial {actual}."
                        ));
                    }
                }
                Err(error) => issues.push(format!("platform_cert: {}", error.message)),
            }
            for slot in ["notify_url", "base_url"] {
                let value = creds.get(slot).trim();
                if !value.is_empty() && !value.starts_with("https://") {
                    issues.push(format!("{slot} must use https."));
                }
            }
        }
        "alipay" => {
            if let Err(error) = parse_private_key(creds.get("private_key")) {
                issues.push(format!("private_key: {}", error.message));
            }
            if let Err(error) = alipay_public_key(&creds) {
                issues.push(format!("public_key: {}", error.message));
            }
            let notify = creds.get("notify_url").trim();
            if !notify.is_empty() && !notify.starts_with("https://") {
                issues.push("notify_url must use https.".to_string());
            }
            let gateway = creds.get("gateway").trim();
            if !gateway.is_empty() && !gateway.starts_with("https://") {
                issues.push("gateway must use https.".to_string());
            }
        }
        _ => {
            return Err(ProviderError::new(
                "PAYMENT_CHANNEL_NOT_SUPPORTED",
                "Unsupported payment channel.",
            ))
        }
    }
    Ok(issues)
}

pub async fn verify_callback(
    state: &AppState,
    channel: &str,
    headers: &axum::http::HeaderMap,
    body: &[u8],
) -> Result<CallbackOutcome, ProviderError> {
    let creds = credentials(state, channel).await?;
    Ok(match channel {
        "wechat" => wechat_verify_callback(&creds, headers, body),
        "alipay" => alipay_verify_callback(&creds, body),
        _ => {
            return Err(ProviderError::new(
                "PAYMENT_CHANNEL_NOT_SUPPORTED",
                "Unsupported payment channel.",
            ))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_accepts_only_not_found_responses() {
        assert!(probe_code_is_expected("ORDER_NOT_EXIST"));
        assert!(probe_code_is_expected("ACQ.TRADE_NOT_EXIST"));
        assert!(!probe_code_is_expected("SIGN_ERROR"));
        assert!(!probe_code_is_expected(""));
    }

    #[test]
    fn alipay_signing_content_sorts_and_skips_signature_fields() {
        let mut params = Map::new();
        params.insert("b".into(), json!("2"));
        params.insert("a".into(), json!("1"));
        params.insert("sign".into(), json!("x"));
        params.insert("sign_type".into(), json!("RSA2"));
        params.insert("empty".into(), json!(""));
        assert_eq!(alipay_signed_content(&params), "a=1&b=2");
    }

    #[test]
    fn alipay_node_text_isolates_the_signed_subtree() {
        let payload =
            r#"{"alipay_trade_query_response":{"code":"10000","nested":{"a":1}},"sign":"s"}"#;
        assert_eq!(
            alipay_node_text(payload, "alipay_trade_query_response"),
            r#"{"code":"10000","nested":{"a":1}}"#
        );
    }

    #[test]
    fn amounts_round_trip_between_cents_and_yuan() {
        assert_eq!(cents_to_yuan(9900), "99.00");
        assert_eq!(yuan_to_cents("99.00"), Some(9900));
    }

    #[test]
    fn der_parser_reads_a_generated_rsa_public_key() {
        let key = RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 1024).unwrap();
        let der = rsa::pkcs8::EncodePublicKey::to_public_key_der(&key.to_public_key())
            .unwrap()
            .as_bytes()
            .to_vec();
        assert!(der_elements(&der).is_some());
    }
}
