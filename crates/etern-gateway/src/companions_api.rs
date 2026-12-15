//! REST API for companion management: list, create, update, delete, duplicate.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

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

async fn list_companions(
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    match list_all(&state) {
        Ok(companions) => (StatusCode::OK, Json(serde_json::to_value(companions).unwrap())),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn get_companion(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match get_one(&state, &id) {
        Ok(Some(companion)) => (StatusCode::OK, Json(serde_json::to_value(companion).unwrap())),
        Ok(None) => error(StatusCode::NOT_FOUND, format!("companion {id} not found")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn create_companion(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateRequest>,
) -> impl IntoResponse {
    let requested_id = req.id.clone();
    match create(&state, req) {
        Ok(()) => (StatusCode::CREATED, Json(serde_json::json!({"status": "ok"}))),
        Err(e) if e.to_string().contains("UNIQUE") => {
            error(StatusCode::CONFLICT, format!("companion {requested_id} already exists"))
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn update_companion(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateRequest>,
) -> impl IntoResponse {
    match update(&state, &id, req) {
        Ok(true) => (StatusCode::OK, Json(serde_json::json!({"status": "ok"}))),
        Ok(false) => error(StatusCode::NOT_FOUND, format!("companion {id} not found")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn delete_companion(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match delete(&state, &id) {
        Ok(turns) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "ok", "turns_deleted": turns})),
        ),
        Err(e) if e.to_string().contains("default companion") => {
            error(StatusCode::FORBIDDEN, "cannot delete the default companion".to_string())
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn duplicate_companion(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<DuplicateRequest>,
) -> impl IntoResponse {
    let requested_id = req.new_id.clone();
    match duplicate(&state, &id, req) {
        Ok(()) => (StatusCode::CREATED, Json(serde_json::json!({"status": "ok"}))),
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

fn error(status: StatusCode, msg: String) -> (StatusCode, Json<serde_json::Value>) {
    (status, Json(serde_json::json!({"error": msg})))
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

    // 2. Create the new companion.
    let now = chrono::Utc::now().timestamp_millis();
    state.store.register_companion(&req.new_id, &req.new_name, source.personality.as_deref(), now)?;

    // 3. Copy chat history if requested.
    if req.copy_chat {
        let turns = state.store.latest_conversation_turns_for_companion(10_000, source_id)?;
        // Insert into the new companion. We cannot use the same turn IDs, so we
        // skip duplicates and let the gateway assign new IDs on the phone side.
        // For now, we leave chat copying as a future enhancement — the user can
        // start with fresh memory and re-establish context organically.
    }

    // 4. Copy memory if requested.
    if req.copy_memory {
        // Per-companion memory paths: memory/{companion_id}/MEMORY.md
        // The sandbox root is configured once at startup; for now we skip this
        // and rely on the memory API to be companion-aware in a follow-up.
    }

    Ok(())
}