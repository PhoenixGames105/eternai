//! Memory editor API: read and rewrite `memory/MEMORY.md` (PLAN §12).
//!
//! Both the desktop app and the phone get the same two operations so a fact can
//! be added from whichever device is at hand. A user rewrite goes through
//! [`MemoryStore::consolidate`], which keeps the append-only guardrail intact
//! for a human edit: the previous file is backed up as a dated `.md.bak`
//! before the new text lands.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::auth;
use crate::AppState;
use etern_core::{CoreError, MemoryStore};

/// Query for `GET /etern/memory`: which companion's memory to read.
#[derive(Debug, Deserialize)]
pub struct MemoryQuery {
    /// Defaults to the default companion (the historical layout).
    #[serde(default)]
    pub companion_id: Option<String>,
}

/// Resolves the memory root for a companion — the directory [`MemoryStore`]
/// hangs `memory/MEMORY.md` off. The default companion keeps the historical
/// `tool_root` layout so existing installs migrate invisibly; other
/// companions live under `tool_root/companions/<id>/`.
pub fn memory_root(tool_root: &Path, companion_id: Option<&str>) -> PathBuf {
    let id = companion_id
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .unwrap_or(etern_core::DEFAULT_COMPANION_ID);
    if id == etern_core::DEFAULT_COMPANION_ID {
        tool_root.to_path_buf()
    } else {
        tool_root.join("companions").join(id)
    }
}

/// Normalises a request's companion hint to a non-empty id.
pub fn companion_or_default(companion_id: Option<&str>) -> String {
    companion_id
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .unwrap_or(etern_core::DEFAULT_COMPANION_ID)
        .to_string()
}

/// Body of `PUT /etern/memory`.
#[derive(Debug, Deserialize)]
struct MemoryWriteRequest {
    content: String,
    /// Which companion's memory to rewrite; absent means default.
    #[serde(default)]
    companion_id: Option<String>,
}

/// Returns `memory/MEMORY.md` and its token count.
async fn read(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<MemoryQuery>,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }

    let root = memory_root(&state.cfg.tool_root, q.companion_id.as_deref());
    let read = tokio::task::spawn_blocking(move || {
        let store = MemoryStore::new(&root)?;
        Ok::<_, CoreError>((store.read()?, store.token_count()?))
    })
    .await;

    match read {
        Ok(Ok((content, tokens))) => Json(json!({ "content": content, "tokens": tokens })).into_response(),
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": {"message": err.to_string(), "type": "memory_read_failed"}})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": {"message": format!("memory read task failed: {e}")}})),
        )
            .into_response(),
    }
}

/// Replaces `memory/MEMORY.md` with user-authored text, backing up the old
/// file first.
async fn write(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Json<MemoryWriteRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }

    let axum::Json(request) = match body {
        Ok(body) => body,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": err.body_text(), "type": "bad_request"}})),
            )
                .into_response()
        }
    };

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let companion = companion_or_default(request.companion_id.as_deref());
    if companion != etern_core::DEFAULT_COMPANION_ID {
        state.store.ensure_companion(&companion, &companion, None).ok();
    }
    let root = memory_root(&state.cfg.tool_root, Some(&companion));
    let content = request.content;
    let result = tokio::task::spawn_blocking(move || {
        let store = MemoryStore::new(&root)?;
        let backup = store.consolidate(&content, now)?;
        Ok::<_, CoreError>((store.read()?, store.token_count()?, backup))
    })
    .await;

    match result {
        Ok(Ok((content, tokens, backup))) => Json(json!({
            "content": content,
            "tokens": tokens,
            "backup": backup.file_name().and_then(|n| n.to_str()).unwrap_or(""),
        }))
        .into_response(),
        Ok(Err(err)) => {
            let status = if matches!(&err, CoreError::Budget(_)) {
                StatusCode::CONFLICT
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (
                status,
                Json(json!({"error": {"message": err.to_string(), "type": "memory_write_failed"}})),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": {"message": format!("memory write task failed: {e}")}})),
        )
            .into_response(),
    }
}

pub fn routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/etern/memory", axum::routing::get(read).put(write))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use serde_json::Value;
    use std::path::Path;
    use tower::ServiceExt;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "etern-memory-api-{}-{}-{}-{}",
            tag,
            std::process::id(),
            n,
            format!("{:?}", std::thread::current().id()).replace(['(', ')'], "")
        ))
    }

    fn app_with(state: Arc<AppState>) -> axum::Router {
        routes().with_state(state)
    }

    /// Same as [`crate::tests_support::test_state_with_journal`], but with
    /// `tool_root` pointed at a throwaway directory — the default is `.`, and
    /// a memory test against it would write into the crate directory.
    fn state_with_root(token: Option<&str>, journal_dir: &Path, root: &Path) -> Arc<AppState> {
        let cfg = crate::config::GatewayConfig {
            token: token.map(str::to_string),
            tool_root: root.to_path_buf(),
            ..crate::config::GatewayConfig::default()
        };
        let sandbox = etern_core::Sandbox::desktop(root).expect("test sandbox");
        let tools = Arc::new(
            etern_core::ToolRuntime::new(
                etern_core::DeviceProfile::Desktop,
                sandbox,
                Arc::new(etern_core::UnavailableSearcher),
            )
            .expect("test tool runtime"),
        );
        Arc::new(AppState {
            engine: crate::engine::Engine::new(&cfg),
            health: Arc::new(crate::health::Health::new(cfg.load_grace, 1)),
            props: crate::props::PropsCache::new(cfg.props_ttl),
            status: std::sync::RwLock::new(crate::props::EngineStatus::default()),
            store: etern_core::Store::open_in_memory().expect("in-memory store"),
            journal: Arc::new(
                etern_core::Journal::new(
                    journal_dir.to_path_buf(),
                    etern_core::Store::open_in_memory().expect("store"),
                )
                .expect("journal"),
            ),
            tools,
            image_settings: crate::image_settings::ImageSettingsStore::open(root)
                .expect("image settings"),
            tool_servers: Arc::new(crate::tool_servers::ToolServerRegistry::open(root)
                .expect("tool servers")),
            tls_pin: None,
            lan_ip: None,
            tailscale_ip: None,
            cfg,
        })
    }

    async fn body_of(resp: axum::response::Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn get(app: axum::Router) -> (StatusCode, Value) {
        body_of(app.oneshot(Request::get("/etern/memory").body(Body::empty()).unwrap()).await.unwrap()).await
    }

    async fn put(app: axum::Router, content: &str) -> (StatusCode, Value) {
        let req = Request::put("/etern/memory")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::json!({"content": content}).to_string()))
            .unwrap();
        body_of(app.oneshot(req).await.unwrap()).await
    }

    #[tokio::test]
    async fn reads_empty_memory_without_a_file() {
        let dir = temp_dir("read");
        let root = dir.join("root");
        let state = state_with_root(None, &dir, &root);
        let (status, body) = get(app_with(state)).await;
        assert_eq!(status, StatusCode::OK, "unexpected body: {body}");
        assert_eq!(body["content"], "");
        assert_eq!(body["tokens"], 0);
    }

    #[tokio::test]
    async fn write_replaces_memory_and_backs_up() {
        let dir = temp_dir("write");
        let root = dir.join("root");
        let state = state_with_root(None, &dir, &root);
        std::fs::create_dir_all(state.cfg.tool_root.join("memory")).unwrap();

        let (status, body) = put(app_with(state.clone()), "- first fact\n").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["content"], "- first fact\n");
        // Nothing existed yet, so the write reports no backup.
        assert_eq!(body["backup"], "MEMORY.md");

        let (status, body) = put(app_with(state.clone()), "- second fact\n").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body["backup"].as_str().unwrap().ends_with(".md.bak"),
            "a rewrite must back up: {body}"
        );

        let (status, body) = get(app_with(state)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["content"], "- second fact\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_accepts_memory_past_the_old_cap() {
        let dir = temp_dir("cap");
        let root = dir.join("root");
        let state = state_with_root(None, &dir, &root);
        std::fs::create_dir_all(state.cfg.tool_root.join("memory")).unwrap();
        // Far past the old 2k-token cap; rewrites are no longer size-limited.
        let huge = format!("{}\n", "word ".repeat(3_000));

        let (status, _) = put(app_with(state), &huge).await;
        assert_eq!(status, StatusCode::OK);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn companion_memory_is_isolated_from_default() {
        let dir = temp_dir("companion");
        let root = dir.join("root");
        let state = state_with_root(None, &dir, &root);

        let req = Request::put("/etern/memory")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({"content": "- aria fact\n", "companion_id": "aria"}).to_string(),
            ))
            .unwrap();
        let (status, body) = body_of(app_with(state.clone()).oneshot(req).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK, "unexpected body: {body}");

        // The companion's file lives under its own root; default is untouched.
        let aria_root = memory_root(&state.cfg.tool_root, Some("aria"));
        let aria_file = aria_root.join("memory").join("MEMORY.md");
        assert_eq!(std::fs::read_to_string(&aria_file).unwrap(), "- aria fact\n");
        let default_file = state.cfg.tool_root.join("memory").join("MEMORY.md");
        assert!(!default_file.exists(), "default memory must not receive companion facts");

        // Reads resolve the same way, defaulting to the historical file.
        let (status, body) = get_query(app_with(state.clone()), "/etern/memory?companion_id=aria").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["content"], "- aria fact\n");
        let (status, body) = get_query(app_with(state), "/etern/memory").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["content"], "");

        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn get_query(app: axum::Router, uri: &str) -> (StatusCode, Value) {
        body_of(app.oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap()).await
    }

    #[tokio::test]
    async fn requires_the_token_when_configured() {
        let dir = temp_dir("auth");
        let root = dir.join("root");
        let state = state_with_root(Some("s3cret"), &dir, &root);
        let (status, _) = get(app_with(state.clone())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = put(app_with(state), "- fact\n").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let _ = std::fs::remove_dir_all(&dir);
    }
}