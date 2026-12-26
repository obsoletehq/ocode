//! The web app: embedded by default, or read from a directory during development.

use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use axum::http::header::{self, HeaderMap, HeaderValue};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

use crate::error::ApiError;

/// The web app compiled into the binary.
#[derive(RustEmbed)]
#[folder = "assets/"]
pub struct Assets;

/// Content of an embedded file, by its path below `assets/`.
pub fn embedded_asset(path: &str) -> Option<Cow<'static, [u8]>> {
    Assets::get(path).map(|file| file.data)
}

async fn load(directory: Option<&Path>, path: &str) -> Option<Cow<'static, [u8]>> {
    let Some(directory) = directory else {
        return embedded_asset(path);
    };
    let relative = Path::new(path);
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    let root = tokio::fs::canonicalize(directory).await.ok()?;
    let file: PathBuf = tokio::fs::canonicalize(root.join(relative)).await.ok()?;
    // A symlink must not lead out of the directory.
    if !file.starts_with(&root) {
        return None;
    }
    tokio::fs::read(file).await.ok().map(Cow::Owned)
}

pub(crate) async fn respond(
    directory: Option<&Path>,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response {
    let path = uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return ApiError::not_found("no such endpoint").into_response();
    }
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let requested = path.trim_start_matches('/');
    let requested = if requested.is_empty() {
        "index.html"
    } else {
        requested
    };
    let (name, data) = match load(directory, requested).await {
        Some(data) => (requested, data),
        // Client side routes have no extension; a missing file stays missing.
        None if Path::new(requested).extension().is_none() => {
            match load(directory, "index.html").await {
                Some(data) => ("index.html", data),
                None => return StatusCode::NOT_FOUND.into_response(),
            }
        }
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    let etag = format!("\"{}\"", &blake3::hash(&data).to_hex()[..32]);
    let cache = if directory.is_none() && is_fingerprinted(name) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let unchanged = headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|value| value.as_bytes() == etag.as_bytes());
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut response = data.into_owned().into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(content_type(name)),
        );
        response
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if let Ok(etag) = HeaderValue::from_str(&etag) {
        response.headers_mut().insert(header::ETAG, etag);
    }
    response
}

/// `name-<hash>.ext` or `name.<hash>.ext`, as bundlers write them: safe to cache forever.
fn is_fingerprinted(path: &str) -> bool {
    let Some(stem) = Path::new(path).file_stem().and_then(|stem| stem.to_str()) else {
        return false;
    };
    stem.rsplit_once(['-', '.']).is_some_and(|(_, hash)| {
        hash.len() >= 8
            && hash
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            && hash.chars().any(|ch| ch.is_ascii_digit())
    })
}

fn content_type(path: &str) -> &'static str {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_web_app_is_embedded() {
        assert!(embedded_asset("index.html").is_some());
    }

    #[test]
    fn only_hashed_names_are_immutable() {
        assert!(is_fingerprinted("assets/index-Bx3k9aQz.js"));
        assert!(is_fingerprinted("main.1a2b3c4d.css"));
        assert!(!is_fingerprinted("index.html"));
        assert!(!is_fingerprinted("apple-touch-icon.png"));
        assert!(!is_fingerprinted("service-worker.js"));
    }
}
