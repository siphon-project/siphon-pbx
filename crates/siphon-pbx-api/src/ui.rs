//! The web UI, built from `web/` by Vite and embedded in the binary.
//!
//! A release build embeds `web/dist` at compile time; a debug build reads it from disk, so a UI
//! rebuild shows up without recompiling. Any path that is not a file is the single-page app's
//! `index.html`, which routes in the browser. Vite names bundled assets by content hash, so those
//! are cached for good; `index.html` is always revalidated.
//!
//! A binary built before `web/dist` existed has no UI. It still runs (the API is complete without
//! it), says so at startup, and answers UI paths with a page explaining how to build it.

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
#[allow_missing = true]
struct Assets;

const INDEX: &str = "index.html";

/// Whether this binary carries the UI.
pub fn ui_is_built() -> bool {
    Assets::get(INDEX).is_some()
}

fn file(path: &str) -> Option<Response> {
    let asset = Assets::get(path)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let content_type = HeaderValue::from_str(mime.as_ref())
        .unwrap_or(HeaderValue::from_static("application/octet-stream"));
    Some(
        (
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
            ],
            Body::from(asset.data.into_owned()),
        )
            .into_response(),
    )
}

const NOT_BUILT: &str = "<!doctype html><meta charset=utf-8><title>siphon-pbx</title>\
<body style=\"font:15px system-ui;margin:3rem;max-width:40rem;color:#101828\">\
<h1 style=\"font-size:20px\">The web UI is not built into this binary</h1>\
<p>Build it with <code>npm ci &amp;&amp; npm run build</code> in <code>web/</code>, then build \
siphon-pbx again. The API under <code>/api/v1</code> works without it.</p>";

/// Serve a UI file, or the app for any other path.
pub async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if let Some(response) = file(path) {
        return response;
    }
    // Missing bundled assets are real 404s: answering them with the app would hide a stale page.
    if path.starts_with("assets/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match file(INDEX) {
        Some(response) => response,
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            )],
            NOT_BUILT,
        )
            .into_response(),
    }
}
