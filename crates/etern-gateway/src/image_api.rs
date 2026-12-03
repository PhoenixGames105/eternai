//! Image storage endpoints.
//!
//! Images never live in the transcript. A message keeps a text reference
//! (`[[images/20260101-090000-photo.png]]`) and the bytes live in the tool
//! sandbox, which keeps the canonical store, the sync protocol and the journal
//! plain text — the property that lets an 8k edge model replay a desktop
//! transcript at all. A client that wants the engine to *see* the picture
//! expands the reference into a multimodal `content` array at request time;
//! the gateway itself still forwards inference bodies byte-for-byte.
//!
//!   * `POST /etern/images` — `{ "data": "<base64>", "name": "photo.png" }` →
//!     `{ "path": "images/…png", "bytes": 12345 }`. The body is validated by
//!     magic bytes, so the sandbox cannot be used to stash arbitrary files.
//!   * `GET /etern/images/*path` — serves a stored image back, so a phone can
//!     display a picture `generate_image` made on the desktop.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use etern_core::Sandbox;
use serde::Deserialize;
use serde_json::json;

use crate::auth;
use crate::AppState;

/// Ceiling on an uploaded image, measured on the *base64* body. ~18 MB of
/// picture, which is far beyond what a phone camera or a txt2img run produces,
/// while still bounding what one request can make the gateway buffer.
const MAX_IMAGE_BODY_BYTES: usize = 24 * 1024 * 1024;

/// Directory (relative to the tool sandbox root) that holds images.
pub const IMAGE_DIR: &str = "images";

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/etern/images",
            post(handle_upload).layer(axum::extract::DefaultBodyLimit::max(MAX_IMAGE_BODY_BYTES)),
        )
        .route("/etern/images/{*path}", get(handle_fetch))
}

fn error(status: StatusCode, message: impl std::fmt::Display) -> Response {
    (status, Json(json!({"error": {"message": message.to_string()}}))).into_response()
}

#[derive(Debug, Deserialize)]
pub struct UploadRequest {
    /// Base64 of the raw image bytes. A leading `data:image/png;base64,` prefix
    /// is tolerated because that is the shape a web composer produces.
    pub data: String,
    /// Original filename, used only to pick an extension hint.
    #[serde(default)]
    pub name: Option<String>,
}

/// Stores an uploaded image under `images/` and returns its sandbox-relative
/// path. The caller puts that path in the message as `[[path]]`.
async fn handle_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Json<UploadRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }

    let Json(req) = match body {
        Ok(b) => b,
        Err(_) => return error(StatusCode::BAD_REQUEST, "expected {\"data\": \"<base64>\"}"),
    };

    let encoded = req.data.trim();
    let encoded = match encoded.find("base64,") {
        Some(at) => &encoded[at + "base64,".len()..],
        None => encoded,
    };
    if encoded.is_empty() {
        return error(StatusCode::BAD_REQUEST, "data is empty");
    }

    let bytes = match base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded) {
        Ok(b) => b,
        // A phone that truncated a long field or double-encoded it lands here;
        // that is a bad request, not a server fault.
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("data is not valid base64: {e}")),
    };

    let Some(ext) = image_extension(&bytes) else {
        return error(
            StatusCode::BAD_REQUEST,
            "unsupported image type; send PNG, JPEG, WebP, GIF or BMP",
        );
    };

    let sandbox = match image_sandbox(&state) {
        Ok(s) => s,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let dir = sandbox.root().join(IMAGE_DIR);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{}: {e}", dir.display()));
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    // Nanoseconds plus the process id make a name nobody can guess-and-overwrite
    // and that never collides across a restart.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let name = format!(
        "{}-{:x}-{:x}.{}",
        stamp(now_ms),
        std::process::id(),
        unique,
        ext
    );
    let path = dir.join(&name);
    if let Err(e) = std::fs::write(&path, &bytes) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{}: {e}", path.display()));
    }

    let relative = format!("{IMAGE_DIR}/{name}");
    tracing::info!(
        path = %relative,
        bytes = bytes.len(),
        original = req.name.as_deref().unwrap_or("-"),
        "image stored"
    );
    (
        StatusCode::CREATED,
        Json(json!({
            "path": relative,
            "bytes": bytes.len(),
            "mime": mime_for(ext),
        })),
    )
        .into_response()
}

/// Serves one stored image. The sandbox resolver is the whole access-control
/// story: `..`, absolute paths and symlinks out of the jail are refused, and
/// only `images/` is readable here regardless of what else the sandbox allows.
async fn handle_fetch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(raw): AxumPath<String>,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }

    let sandbox = match image_sandbox(&state) {
        Ok(s) => s,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let requested = raw.trim_start_matches('/');
    if !requested.starts_with(IMAGE_DIR) {
        return error(StatusCode::NOT_FOUND, "no such image");
    }
    let path = match sandbox.resolve(requested) {
        Ok(p) => p,
        Err(_) => return error(StatusCode::NOT_FOUND, "no such image"),
    };

    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            (
                StatusCode::OK,
                [
                    (
                        axum::http::header::CONTENT_TYPE,
                        mime_for(&ext).to_string(),
                    ),
                    // Generated images are immutable by name, so a client may
                    // cache them forever.
                    (
                        axum::http::header::CACHE_CONTROL,
                        "private, max-age=31536000, immutable".to_string(),
                    ),
                ],
                Bytes::from(bytes),
            )
                .into_response()
        }
        Err(_) => error(StatusCode::NOT_FOUND, "no such image"),
    }
}

/// The tool sandbox, restricted to `images/` only. Rooting at `tool_root` means
/// the caller's `images/...` path resolves unchanged, and restricting the
/// allowlist means this endpoint cannot read `memory/` or the journal even
/// though the tool sandbox can.
fn image_sandbox(state: &Arc<AppState>) -> Result<Sandbox, String> {
    Sandbox::new(&state.cfg.tool_root, &[IMAGE_DIR]).map_err(|e| format!("image directory unavailable: {e}"))
}

fn stamp(now_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_millis_opt(now_ms).single() {
        Some(dt) => dt.format("%Y%m%d-%H%M%S").to_string(),
        None => format!("epoch{now_ms}"),
    }
}

/// Identifies a supported image from its magic bytes, returning the extension
/// to store it under. Content sniffing rather than trusting the client's
/// declared type is what keeps the sandbox from holding arbitrary files.
pub fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    let has = |sig: &[u8]| bytes.starts_with(sig);
    if has(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("png");
    }
    if has(&[0xff, 0xd8, 0xff]) {
        return Some("jpg");
    }
    if has(b"GIF87a") || has(b"GIF89a") {
        return Some("gif");
    }
    if has(b"BM") {
        return Some("bmp");
    }
    if bytes.len() >= 12 && has(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

fn mime_for(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> Vec<u8> {
        vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3]
    }

    #[test]
    fn png_jpeg_webp_are_recognised() {
        assert_eq!(image_extension(&png()), Some("png"));
        assert_eq!(image_extension(&[0xff, 0xd8, 0xff, 0xe0]), Some("jpg"));
        let mut webp = b"RIFF\x10\x00\x00\x00".to_vec();
        webp.extend_from_slice(b"WEBPVP8 ");
        assert_eq!(image_extension(&webp), Some("webp"));
        assert_eq!(image_extension(b"GIF89a"), Some("gif"));
    }

    #[test]
    fn anything_that_is_not_an_image_is_refused() {
        assert_eq!(image_extension(b"%PDF-1.7"), None);
        assert_eq!(image_extension(b"<html>"), None);
        assert_eq!(image_extension(b""), None);
        // A truncated PNG signature must not pass.
        assert_eq!(image_extension(&[0x89, b'P', b'N', b'G']), None);
    }

    #[test]
    fn a_short_webp_marker_does_not_panic() {
        assert_eq!(image_extension(b"RIFFWEBP"), None);
    }

    #[test]
    fn mime_types_match_the_stored_extension() {
        assert_eq!(mime_for("png"), "image/png");
        assert_eq!(mime_for("jpg"), "image/jpeg");
        assert_eq!(mime_for("txt"), "application/octet-stream");
    }
}
