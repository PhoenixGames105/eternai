//! REST API for companion management: list, create, update, delete, duplicate.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::auth;
use crate::AppState;
use etern_core::store::Companion;

#[derive(Serialize, Deserialize)]
pub struct CreateRequest {
    pub id: String,
    pub name: String,
    pub personality: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct UpdateRequest {
    pub name: Option<String>,
    pub personality: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct DuplicateRequest {
    pub new_id: String,
    pub new_name: String,
    /// Copy the source companion's MEMORY.md to the new companion's path.
    pub copy_memory: bool,
    /// Copy the source companion's chat history to the new companion.
    pub copy_chat: bool,
}

/// Companion management carries someone's memories and journal: every route
/// takes the usual gateway auth (owner token or a paired device). A paired
/// phone also needs to read the list (its companion sheet pulls from here), so
/// reads and writes use [`auth::check_any`].
async fn list_companions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    match list_all(&state) {
        Ok(companions) => (StatusCode::OK, Json(serde_json::to_value(companions).unwrap())).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn get_companion(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> axum::response::Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    match get_one(&state, &id) {
        Ok(Some(companion)) => (StatusCode::OK, Json(serde_json::to_value(companion).unwrap())).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, format!("companion {id} not found")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn create_companion(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateRequest>,
) -> axum::response::Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    let requested_id = req.id.clone();
    match create(&state, req) {
        Ok(()) => (StatusCode::CREATED, Json(serde_json::json!({"status": "ok"}))).into_response(),
        Err(e) if e.to_string().contains("UNIQUE") => {
            error(StatusCode::CONFLICT, format!("companion {requested_id} already exists"))
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn update_companion(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateRequest>,
) -> axum::response::Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    match update(&state, &id, req) {
        Ok(true) => (StatusCode::OK, Json(serde_json::json!({"status": "ok"}))).into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, format!("companion {id} not found")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn delete_companion(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> axum::response::Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    match delete(&state, &id) {
        Ok(turns) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "ok", "turns_deleted": turns})),
        )
            .into_response(),
        Err(e) if e.to_string().contains("default companion") => {
            error(StatusCode::FORBIDDEN, "cannot delete the default companion".to_string())
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn duplicate_companion(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<DuplicateRequest>,
) -> axum::response::Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    let requested_id = req.new_id.clone();
    match duplicate(&state, &id, req) {
        Ok(()) => (StatusCode::CREATED, Json(serde_json::json!({"status": "ok"}))).into_response(),
        Err(e) if e.to_string().contains("not found") => {
            error(StatusCode::NOT_FOUND, format!("source companion {id} not found"))
        }
        Err(e) if e.to_string().contains("UNIQUE") => {
            error(StatusCode::CONFLICT, format!("companion {requested_id} already exists"))
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/etern/companions", get(list_companions).post(create_companion))
        .route("/etern/companions/{id}", get(get_companion).put(update_companion).delete(delete_companion))
        .route("/etern/companions/{id}/duplicate", post(duplicate_companion))
}

fn error(status: StatusCode, msg: String) -> axum::response::Response {
    (status, Json(serde_json::json!({"error": msg}))).into_response()
}

fn list_all(state: &Arc<AppState>) -> Result<Vec<Companion>, Box<dyn std::error::Error + Send + Sync>> {
    let companions = state.store.list_companions()?;
    Ok(companions)
}

fn get_one(state: &Arc<AppState>, id: &str) -> Result<Option<Companion>, Box<dyn std::error::Error + Send + Sync>> {
    let companion = state.store.companion_by_id(id)?;
    Ok(companion)
}

fn create(state: &Arc<AppState>, req: CreateRequest) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let now = chrono::Utc::now().timestamp_millis();
    state.store.register_companion(&req.id, &req.name, req.personality.as_deref(), now)?;
    Ok(())
}

fn update(
    state: &Arc<AppState>,
    id: &str,
    req: UpdateRequest,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let updated = state.store.update_companion(id, req.name.as_deref(), req.personality.as_deref())?;
    Ok(updated)
}

fn delete(state: &Arc<AppState>, id: &str) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
    let turns = state.store.delete_companion(id)?;
    // Drop the companion's personality slot and duplicate marker too, or the
    // next client that touches the id would resurrect stale data.
    let persona_key = if id == etern_core::DEFAULT_COMPANION_ID {
        None
    } else {
        Some(format!("shared_personality:{id}"))
    };
    for key in persona_key.into_iter().chain([format!("duplicated_from:{id}")]) {
        let _ = state.store.delete_meta(&key);
    }
    Ok(turns)
}

fn duplicate(
    state: &Arc<AppState>,
    source_id: &str,
    req: DuplicateRequest,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // 1. Verify source exists.
    let source = state
        .store
        .companion_by_id(source_id)?
        .ok_or_else(|| format!("companion {source_id} not found"))?;

    // 2. Create the new companion, or repair one that already exists (e.g. a
    // phone that published the id with an empty personality before asking for
    // the duplicate — refusing there would silently skip the copy entirely).
    // Personality usually lives in the meta store (each companion's
    // `shared_personality:<id>` slot written by the personality sync), not
    // the companion row, so read it from both places.
    let now = chrono::Utc::now().timestamp_millis();
    let personality = personality_setting(state, source_id)
        .or_else(|| source.personality.clone())
        .unwrap_or_default();
    let existing = state.store.companion_by_id(&req.new_id)?;
    match existing {
        Some(_) => {
            // Adopt the requested name and backfill the personality.
            state.store.update_companion(&req.new_id, Some(&req.new_name), Some(&personality))?;
        }
        None => {
            state
                .store
                .register_companion(&req.new_id, &req.new_name, Some(&personality), now)?;
        }
    }
    copy_personality(state, source_id, &req.new_id, now);

    // A marker so a repeated duplicate of the same id does not stack copies
    // of the transcript (the copied turns carry fresh ids, so nothing else
    // can tell them apart afterwards).
    let marker = format!("duplicated_from:{}", req.new_id);
    let already = state.store.get_meta(&marker).ok().flatten().is_some();

    // 3. Copy chat history if requested. Turns keep their timestamps, device,
    // and sequence, but get fresh ids under the new companion: the old ids
    // stay bound to the source (a phone replaying them must not land here),
    // and sequence uniqueness is per (device, companion), so the copies cannot
    // collide with anything either companion already has.
    if req.copy_chat && !already {
        let turns = state.store.latest_conversation_turns_for_companion(10_000, source_id)?;
        for turn in turns {
            let copy = etern_core::Turn {
                id: etern_core::TurnId::now_v7(),
                ts: turn.ts,
                kind: turn.kind,
                engine: turn.engine,
                model: turn.model,
                device_id: turn.device_id,
                seq: turn.seq,
                companion_id: req.new_id.clone(),
                messages: turn.messages,
            };
            state.store.insert_turn(&copy)?;
        }
        let _ = state.store.set_meta(&marker, &source_id.to_string());
    }

    // 4. Copy memory if requested. Memory lives at `<root>/memory/MEMORY.md`;
    // per-companion roots are resolved by memory_api::memory_root. A missing
    // source file is not an error: there was nothing to copy.
    if req.copy_memory {
        let source_root = crate::memory_api::memory_root(&state.cfg.tool_root, Some(source_id));
        let source_file = etern_core::MemoryStore::new(&source_root)?.read()?;
        if !source_file.trim().is_empty() {
            let target_root = crate::memory_api::memory_root(&state.cfg.tool_root, Some(&req.new_id));
            let store = etern_core::MemoryStore::new(&target_root)?;
            store.consolidate(&source_file, now)?;
        }
    }

    Ok(())
}

/// The source companion's personality as one editable string. The value the
/// user edits lives in the meta slot `shared_personality:<id>` (the default
/// companion keeps the historical bare key), stored as a JSON
/// `PersonalitySetting`; the companion row's column is a fallback. `None`
/// when the source set nothing.
fn personality_setting(state: &Arc<AppState>, companion_id: &str) -> Option<String> {
    let key = if companion_id == etern_core::DEFAULT_COMPANION_ID {
        "shared_personality".to_string()
    } else {
        format!("shared_personality:{companion_id}")
    };
    let raw = state.store.get_meta(&key).ok()??;
    let setting: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let value = setting.get("value")?.as_str()?.to_string();
    (!value.is_empty()).then_some(value)
}

/// Copies the source companion's personality meta slot onto the duplicate,
/// stamped with [now] so the copy wins over anything stale the clients may
/// still be holding.
fn copy_personality(
    state: &Arc<AppState>,
    source_id: &str,
    new_id: &str,
    now: i64,
) -> Option<()> {
    let value = personality_setting(state, source_id)?;
    let key = format!("shared_personality:{new_id}");
    let encoded = serde_json::json!({ "value": value, "updated_at": now }).to_string();
    match state.store.set_meta(&key, &encoded) {
        Ok(()) => Some(()),
        Err(e) => {
            tracing::warn!(error = %e, "could not copy personality meta to the duplicate");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::GatewayConfig;
    use axum::body::Body;
    use axum::http::Request;
    use etern_core::{EngineKind, Journal, Message, Turn, TurnId, TurnKind};
    use serde_json::Value;
    use std::path::PathBuf;
    use tower::ServiceExt;

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("etern-companions-{}-{}-{}", tag, std::process::id(), n));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn state(token: Option<&str>, root: &std::path::Path) -> Arc<AppState> {
        let cfg = GatewayConfig {
            token: token.map(str::to_string),
            tool_root: root.to_path_buf(),
            engine_base: "http://127.0.0.1:9".into(),
            ..GatewayConfig::default()
        };
        let sandbox = etern_core::Sandbox::desktop(root).expect("sandbox");
        let tools = Arc::new(
            etern_core::ToolRuntime::new(
                etern_core::DeviceProfile::Desktop,
                sandbox,
                Arc::new(etern_core::UnavailableSearcher),
            )
            .expect("tools"),
        );
        Arc::new(AppState {
            engine: crate::engine::Engine::new(&cfg),
            health: Arc::new(crate::health::Health::new(cfg.load_grace, 1)),
            props: crate::props::PropsCache::new(cfg.props_ttl),
            status: std::sync::RwLock::new(crate::props::EngineStatus::default()),
            store: etern_core::Store::open_in_memory().expect("store"),
            journal: Arc::new(
                Journal::new(root.join("journal"), etern_core::Store::open_in_memory().expect("store"))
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

    async fn post(app: axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
        let resp = app
            .oneshot(
                Request::post(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn seed_companion(state: &Arc<AppState>, id: &str) {
        let now = chrono::Utc::now().timestamp_millis();
        state.store.register_companion(id, id, None, now).unwrap();
    }

    #[tokio::test]
    async fn duplicate_copies_chat_turns_under_the_new_companion() {
        let dir = temp_dir("dup-chat");
        let state = state(None, &dir);
        seed_companion(&state, "old");

        let source = Turn {
            id: TurnId::now_v7(),
            ts: 1_737_000_000_000,
            kind: TurnKind::Chat,
            engine: EngineKind::Llama,
            model: "big".into(),
            device_id: "desktop".into(),
            seq: 1,
            companion_id: "old".into(),
            messages: vec![Message::user("the ferry leaves at noon")],
        };
        state.store.insert_turn(&source).unwrap();

        let (status, _) = post(
            crate::companions_api::routes().with_state(state.clone()),
            "/etern/companions/old/duplicate",
            serde_json::json!({
                "new_id": "new", "new_name": "New", "copy_memory": false, "copy_chat": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);

        let all = state.store.all_turns().unwrap();
        assert_eq!(all.len(), 2, "the copy plus the original");
        let copy = all.iter().find(|t| t.id != source.id).expect("a copied turn");
        assert_eq!(copy.companion_id, "new");
        assert_eq!(copy.ts, source.ts);
        assert_eq!(copy.messages, source.messages);
        assert_eq!(copy.kind, TurnKind::Chat);

        // The source companion's own window is untouched.
        let old = state.store.latest_conversation_turns_for_companion(10, "old").unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].id, source.id);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn duplicate_copies_memory_without_touching_default() {
        let dir = temp_dir("dup-memory");
        let state = state(None, &dir);
        seed_companion(&state, "old");

        let old_root = crate::memory_api::memory_root(&state.cfg.tool_root, Some("old"));
        etern_core::MemoryStore::new(&old_root)
            .unwrap()
            .consolidate("- the old ferry fact\n", chrono::Utc::now().timestamp_millis())
            .unwrap();

        let (status, _) = post(
            crate::companions_api::routes().with_state(state.clone()),
            "/etern/companions/old/duplicate",
            serde_json::json!({
                "new_id": "new", "new_name": "New", "copy_memory": true, "copy_chat": false
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);

        let new_root = crate::memory_api::memory_root(&state.cfg.tool_root, Some("new"));
        let copied = etern_core::MemoryStore::new(&new_root).unwrap().read().unwrap();
        assert_eq!(copied, "- the old ferry fact\n");

        // The default companion's memory (the shared legacy file) is untouched.
        let default_root = crate::memory_api::memory_root(&state.cfg.tool_root, None);
        let default_memory = etern_core::MemoryStore::new(&default_root).unwrap().read().unwrap();
        assert_eq!(default_memory, "");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn duplicate_copies_the_personality_meta_slot() {
        let dir = temp_dir("dup-personality");
        let state = state(None, &dir);
        seed_companion(&state, "old");
        // personality sync for a non-default companion lands in the meta slot
        let stored = serde_json::json!({ "value": "playful and fierce", "updated_at": 1737000000000i64 }).to_string();
        state.store.set_meta("shared_personality:old", &stored).unwrap();

        let (status, _) = post(
            crate::companions_api::routes().with_state(state.clone()),
            "/etern/companions/old/duplicate",
            serde_json::json!({
                "new_id": "new", "new_name": "New", "copy_memory": false, "copy_chat": false
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);

        let copied = state.store.get_meta("shared_personality:new").unwrap().expect("meta copied");
        let setting: serde_json::Value = serde_json::from_str(&copied).unwrap();
        assert_eq!(setting["value"], "playful and fierce");
        // The stamp must beat anything stale the clients hold.
        assert!(setting["updated_at"].as_i64().unwrap() >= 1737000000000);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn duplicate_repairs_an_existing_target_instead_of_refusing() {
        let dir = temp_dir("dup-repair");
        let state = state(None, &dir);
        seed_companion(&state, "old");
        let stored = serde_json::json!({ "value": "playful", "updated_at": 1i64 }).to_string();
        state.store.set_meta("shared_personality:old", &stored).unwrap();
        // A turn under the source for the transcript copy to carry over.
        let source = Turn {
            id: TurnId::now_v7(),
            ts: 1_737_000_000_000,
            kind: TurnKind::Chat,
            engine: EngineKind::Llama,
            model: "big".into(),
            device_id: "desktop".into(),
            seq: 1,
            companion_id: "old".into(),
            messages: vec![Message::user("a memory of yours")],
        };
        state.store.insert_turn(&source).unwrap();
        // The phone published an empty "new" row before asking to duplicate.
        state.store.register_companion("new", "placeholder", None, 0).unwrap();

        let (status, _) = post(
            crate::companions_api::routes().with_state(state.clone()),
            "/etern/companions/old/duplicate",
            serde_json::json!({
                "new_id": "new", "new_name": "New", "copy_memory": false, "copy_chat": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);

        let turns = state.store.all_turns().unwrap();
        assert_eq!(turns.len(), 2, "the copy plus the original");
        let copied = state.store.latest_conversation_turns_for_companion(10, "new").unwrap();
        assert_eq!(copied.len(), 1);
        let setting: serde_json::Value =
            serde_json::from_str(&state.store.get_meta("shared_personality:new").unwrap().unwrap()).unwrap();
        assert_eq!(setting["value"], "playful");

        // A second duplicate of the same id must not stack another transcript.
        let (status, _) = post(
            crate::companions_api::routes().with_state(state.clone()),
            "/etern/companions/old/duplicate",
            serde_json::json!({
                "new_id": "new", "new_name": "New", "copy_memory": false, "copy_chat": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let turns = state.store.all_turns().unwrap();
        assert_eq!(turns.len(), 2, "no stacked transcript copies");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn endpoints_require_the_owner_token() {
        let dir = temp_dir("dup-auth");
        let state = state(Some("s3cret"), &dir);
        let (status, _) = post(
            crate::companions_api::routes().with_state(state.clone()),
            "/etern/companions",
            serde_json::json!({"id": "nope", "name": "Nope"}),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let _ = std::fs::remove_dir_all(&dir);
    }
}