//! Read-only workbench widgets: current weather and a place lookup.
//!
//! The dashboard calls these endpoints instead of receiving a provider key in
//! the browser. Both widgets use the same built-in connectors the plugin
//! marketplace exposes, so their behaviour stays identical to agent tool calls.

use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::proxy::AppState;

const DEFAULT_PLACE: &str = "Xi'an";

#[derive(Debug, Deserialize)]
pub struct WeatherQuery {
    #[serde(default)]
    place: String,
    #[serde(default)]
    days: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct PlaceQuery {
    #[serde(default)]
    query: String,
    #[serde(default)]
    city: String,
}

fn requested_place(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_PLACE.to_string()
    } else {
        trimmed.to_string()
    }
}

fn connector_error(error: crate::open_data::ConnectorError) -> Response {
    (
        axum::http::StatusCode::from_u16(error.status)
            .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
        Json(json!({"detail": error.message, "code": error.code})),
    )
        .into_response()
}

pub async fn weather(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<WeatherQuery>,
) -> Response {
    if let Err(response) = crate::billing_api::require_user(&state, &headers).await {
        return response;
    }
    let place = requested_place(&query.place);
    let days = query.days.unwrap_or(3).clamp(1, 7);
    let current = match crate::open_data::invoke("weather.current", &json!({"place": place})).await
    {
        Ok(value) => value,
        Err(error) => return connector_error(error),
    };
    let forecast = match crate::open_data::invoke(
        "weather.forecast",
        &json!({"place": place, "days": days}),
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return connector_error(error),
    };
    Json(json!({
        "place": current.get("place").cloned().unwrap_or_else(|| json!({"name": place})),
        "current": current,
        "days": forecast.get("days").cloned().unwrap_or_else(|| json!([])),
    }))
    .into_response()
}

pub async fn place(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PlaceQuery>,
) -> Response {
    if let Err(response) = crate::billing_api::require_user(&state, &headers).await {
        return response;
    }
    let text = requested_place(&query.query);
    let mut arguments = json!({"query": text, "limit": 1});
    if !query.city.trim().is_empty() {
        arguments["city"] = Value::String(query.city.trim().to_string());
    }
    match crate::open_data::invoke("map.place.search", &arguments).await {
        Ok(value) => {
            let first = value
                .get("places")
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .cloned();
            Json(json!({"ok": true, "query": text, "place": first, "places": value.get("places")}))
                .into_response()
        }
        Err(error) => connector_error(error),
    }
}

#[derive(Debug, Deserialize)]
pub struct StaticMapQuery {
    longitude: f64,
    latitude: f64,
    #[serde(default)]
    zoom: Option<u8>,
}

/// Proxy the Amap static map so the browser never receives the service key.
pub async fn static_map(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<StaticMapQuery>,
) -> Response {
    if let Err(response) = crate::billing_api::require_user(&state, &headers).await {
        return response;
    }
    let key = std::env::var("AMAP_API_KEY").unwrap_or_default();
    if key.trim().is_empty() {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "AMAP_API_KEY is not configured."})),
        )
            .into_response();
    }
    let zoom = query.zoom.unwrap_or(16).clamp(3, 18);
    let location = format!("{:.6},{:.6}", query.longitude, query.latitude);
    let url = format!(
        "https://restapi.amap.com/v3/staticmap?location={}&zoom={}&size=640*360&scale=2&markers=mid,0x0A7F58,A:{}&key={}",
        location, zoom, location, key.trim()
    );
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            tracing::error!(%error, "could not build the static map client");
            return axum::http::StatusCode::BAD_GATEWAY.into_response();
        }
    };
    match client.get(&url).send().await {
        Ok(response) if response.status().is_success() => {
            match response.bytes().await {
                Ok(bytes) => Response::builder()
                    .header(axum::http::header::CONTENT_TYPE, "image/png")
                    .header(
                        axum::http::header::CACHE_CONTROL,
                        "private, max-age=300",
                    )
                    .body(axum::body::Body::from(bytes))
                    .unwrap_or_else(|_| axum::http::StatusCode::BAD_GATEWAY.into_response()),
                Err(error) => {
                    tracing::error!(%error, "could not read the static map image");
                    axum::http::StatusCode::BAD_GATEWAY.into_response()
                }
            }
        }
        Ok(response) => {
            let status = response.status();
            tracing::error!(%status, "Amap rejected the static map request");
            (
                axum::http::StatusCode::BAD_GATEWAY,
                Json(json!({"detail": "The map provider rejected the request."})),
            )
                .into_response()
        }
        Err(error) => {
            tracing::error!(%error, "could not reach the static map provider");
            (
                axum::http::StatusCode::BAD_GATEWAY,
                Json(json!({"detail": "The map provider is unreachable."})),
            )
                .into_response()
        }
    }
}
