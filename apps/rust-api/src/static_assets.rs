//! Serves the built web studio from the same listener as the API.
//!
//! A single-port deployment keeps the browser on one origin, so session cookies,
//! the CSRF cookie and CORS all behave the way they do in production without a
//! reverse proxy. `RUST_API_STATIC_DIR` points at `apps/web-studio/dist`.

use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use std::path::{Path, PathBuf};

/// Resolves a request path inside `root`, refusing anything that escapes it.
fn safe_relative_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim_start_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let mut resolved = PathBuf::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || segment.contains('\\') || segment.contains('\0') {
            return None;
        }
        resolved.push(segment);
    }
    Some(resolved)
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|value| value.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") | Some("map") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("txt") => "text/plain; charset=utf-8",
        Some("webmanifest") => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

/// Immutable for hashed build output, revalidated for the entry document.
fn cache_control(path: &Path, root: &Path) -> &'static str {
    let in_assets = path
        .strip_prefix(root)
        .ok()
        .and_then(|relative| relative.components().next())
        .map(|component| component.as_os_str() == "assets")
        .unwrap_or(false);
    if in_assets {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

async fn file_response(root: &Path, path: &Path) -> Option<Response> {
    let metadata = tokio::fs::metadata(path).await.ok()?;
    if !metadata.is_file() {
        return None;
    }
    let body = tokio::fs::read(path).await.ok()?;
    let mut response = (StatusCode::OK, Body::from(body)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(path)),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control(path, root)),
    );
    Some(response)
}

fn not_found_json() -> Response {
    (
        StatusCode::NOT_FOUND,
        axum::Json(serde_json::json!({
            "error": {
                "code": "ROUTE_NOT_IMPLEMENTED",
                "message": "This endpoint is not implemented by the Rust API.",
            }
        })),
    )
        .into_response()
}

/// True when the path belongs to the API surface, which must never fall back to
/// the SPA entry document: a mistyped endpoint should read as a 404, not as HTML.
fn api_path(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path == "/api"
        || path.starts_with("/api/")
        || path == "/admin"
        || path.starts_with("/admin/")
        || path == "/health"
        || path.starts_with("/health/")
        || path == "/metrics"
        || path.starts_with("/metrics/")
}

pub async fn serve(root: &str, uri: &Uri) -> Response {
    let root = Path::new(root);
    let request_path = uri.path();
    if api_path(request_path) {
        return not_found_json();
    }
    if let Some(relative) = safe_relative_path(request_path) {
        let candidate = root.join(&relative);
        if let Some(response) = file_response(root, &candidate).await {
            return response;
        }
    }
    // Unknown browser routes are the router's job, so hand back the entry
    // document and let the SPA decide (including its own 404 page).
    match file_response(root, &root.join("index.html")).await {
        Some(response) => response,
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({
                "error": {
                    "code": "STATIC_BUNDLE_MISSING",
                    "message": "RUST_API_STATIC_DIR does not contain index.html.",
                }
            })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_traversal_paths() {
        assert!(safe_relative_path("/../../etc/passwd").is_none());
        assert!(safe_relative_path("/assets/../../secret").is_none());
        assert!(safe_relative_path("/back\\slash").is_none());
    }

    #[test]
    fn keeps_normal_paths() {
        assert_eq!(
            safe_relative_path("/assets/index-abc123.js"),
            Some(PathBuf::from("assets/index-abc123.js"))
        );
        assert_eq!(safe_relative_path("/"), None);
    }

    #[test]
    fn api_surface_never_falls_back_to_html() {
        assert!(api_path("/api/v1/agents/"));
        assert!(api_path("/api"));
        assert!(api_path("/admin/"));
        assert!(api_path("/health/ready"));
        assert!(!api_path("/agents"));
        assert!(!api_path("/scheduled"));
    }

    #[test]
    fn asset_bundles_are_cached_hard_but_the_entry_document_is_not() {
        let root = Path::new("/srv/dist");
        assert_eq!(
            cache_control(Path::new("/srv/dist/assets/a.js"), root),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            cache_control(Path::new("/srv/dist/index.html"), root),
            "no-cache"
        );
    }

    #[test]
    fn content_types_cover_the_build_output() {
        assert_eq!(
            content_type(Path::new("a.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(content_type(Path::new("a.woff2")), "font/woff2");
        assert_eq!(content_type(Path::new("a.webp")), "image/webp");
        assert_eq!(
            content_type(Path::new("a.unknown")),
            "application/octet-stream"
        );
    }
}
