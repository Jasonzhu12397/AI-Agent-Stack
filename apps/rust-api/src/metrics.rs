//! Minimal Prometheus metrics for the Rust API.
//!
//! Labels stay low-cardinality on purpose: method, status class and route
//! family would be useful, but the raw path contains tenant and object ids and
//! would explode series count. The scrape endpoint is unauthenticated so a
//! cluster-local Prometheus can pull it without a platform session.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Instant;

use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);
static REQUESTS: AtomicU64 = AtomicU64::new(0);
static IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
static SERVER_ERRORS: AtomicU64 = AtomicU64::new(0);
static CLIENT_ERRORS: AtomicU64 = AtomicU64::new(0);
static LATENCY_MICROS: AtomicU64 = AtomicU64::new(0);

pub async fn track(request: Request, next: Next) -> Response {
    REQUESTS.fetch_add(1, Ordering::Relaxed);
    IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
    let started = Instant::now();
    let response = next.run(request).await;
    let elapsed = started.elapsed().as_micros() as u64;
    LATENCY_MICROS.fetch_add(elapsed, Ordering::Relaxed);
    IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    if response.status().is_server_error() {
        SERVER_ERRORS.fetch_add(1, Ordering::Relaxed);
    } else if response.status().is_client_error() {
        CLIENT_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
    response
}

pub async fn scrape() -> Response {
    let requests = REQUESTS.load(Ordering::Relaxed);
    let uptime = STARTED.elapsed().as_secs();
    let latency = LATENCY_MICROS.load(Ordering::Relaxed);
    let average = if requests == 0 {
        0.0
    } else {
        latency as f64 / requests as f64 / 1000.0
    };
    let body = format!(
        "# HELP ai_agent_stack_uptime_seconds Seconds since the process started.\n\
         # TYPE ai_agent_stack_uptime_seconds gauge\n\
         ai_agent_stack_uptime_seconds {uptime}\n\
         # HELP ai_agent_stack_http_requests_total HTTP requests served.\n\
         # TYPE ai_agent_stack_http_requests_total counter\n\
         ai_agent_stack_http_requests_total {requests}\n\
         # HELP ai_agent_stack_http_requests_in_flight Requests currently executing.\n\
         # TYPE ai_agent_stack_http_requests_in_flight gauge\n\
         ai_agent_stack_http_requests_in_flight {in_flight}\n\
         # HELP ai_agent_stack_http_server_errors_total Responses with status 5xx.\n\
         # TYPE ai_agent_stack_http_server_errors_total counter\n\
         ai_agent_stack_http_server_errors_total {errors}\n\
         # HELP ai_agent_stack_http_client_errors_total Responses with status 4xx.\n\
         # TYPE ai_agent_stack_http_client_errors_total counter\n\
         ai_agent_stack_http_client_errors_total {client_errors}\n\
         # HELP ai_agent_stack_http_request_duration_milliseconds_mean Average request duration.\n\
         # TYPE ai_agent_stack_http_request_duration_milliseconds_mean gauge\n\
         ai_agent_stack_http_request_duration_milliseconds_mean {average:.3}\n",
        in_flight = IN_FLIGHT.load(Ordering::Relaxed),
        errors = SERVER_ERRORS.load(Ordering::Relaxed),
        client_errors = CLIENT_ERRORS.load(Ordering::Relaxed),
    );
    (
        StatusCode::OK,
        [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scrape_reports_the_standard_metrics() {
        let response = scrape().await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("ai_agent_stack_http_requests_total"));
        assert!(text.contains("ai_agent_stack_uptime_seconds"));
    }
}
