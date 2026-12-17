#![allow(clippy::result_large_err)]

//! Read-only view of the vendored offline deployment bundle.
//!
//! The bundle is a directory of manifests, images and notes that an offline
//! installation ships with. This endpoint never mutates it; it reports the
//! files that are actually present so the console cannot show a bundle that
//! was never vendored.

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::proxy::AppState;

const MAX_FILES: usize = 400;

fn root_dir() -> PathBuf {
    std::env::var("OFFLINE_REPO_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("deploy/offline"))
}

fn category(path: &Path) -> String {
    let mut parts = path.components();
    parts.next();
    parts
        .next()
        .map(|part| part.as_os_str().to_string_lossy().to_string())
        .unwrap_or_else(|| "root".to_string())
}

fn collect(root: &Path) -> Result<Vec<serde_json::Value>, String> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| format!("{}: {error}", directory.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if files.len() >= MAX_FILES {
                break;
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|error| error.to_string())?
                .to_string_lossy()
                .to_string();
            let bytes = std::fs::read(&path).map_err(|error| format!("{relative}: {error}"))?;
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            let sha = format!("{:x}", hasher.finalize());
            files.push(json!({
                "path": relative,
                "category": category(&path),
                "size": bytes.len(),
                "sha256": sha,
            }));
        }
    }
    files.sort_by(|left, right| {
        left["path"]
            .as_str()
            .unwrap_or("")
            .cmp(right["path"].as_str().unwrap_or(""))
    });
    Ok(files)
}

fn image_manifest(root: &Path) -> Vec<serde_json::Value> {
    let path = root.join("images.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let images = value.get("images");
    let list: Vec<serde_json::Value> = match images {
        Some(serde_json::Value::Array(items)) => items.clone(),
        Some(serde_json::Value::Object(map)) => map
            .iter()
            .map(|(name, reference)| {
                json!({
                    "name": name,
                    "reference": reference.as_str().unwrap_or(""),
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    list.into_iter()
        .map(|item| {
            json!({
                "name": item.get("name").and_then(serde_json::Value::as_str).unwrap_or(""),
                "reference": item.get("reference").or_else(|| item.get("image")).and_then(serde_json::Value::as_str).unwrap_or(""),
                "source": item.get("source").and_then(serde_json::Value::as_str).unwrap_or(""),
            })
        })
        .collect()
}

/// `GET /api/v1/offline-repo/`
pub async fn get_bundle(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = crate::billing_api::require_user(&state, &headers).await {
        return response;
    }
    let root = root_dir();
    let listing = tokio::task::spawn_blocking({
        let root = root.clone();
        move || {
            if !root.is_dir() {
                return Err(format!(
                    "Offline bundle directory {} is not present.",
                    root.display()
                ));
            }
            let files = collect(&root)?;
            Ok((files, image_manifest(&root)))
        }
    })
    .await;
    match listing {
        Ok(Ok((files, images))) => Json(json!({
            "available": true,
            "root": root.to_string_lossy(),
            "file_count": files.len(),
            "files": files,
            "images": images,
        }))
        .into_response(),
        Ok(Err(message)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"available": false, "error": message})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"available": false, "error": error.to_string()})),
        )
            .into_response(),
    }
}
