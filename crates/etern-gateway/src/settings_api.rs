//! Shared client settings: the high-power context cap and the reasoning
//! (`thinking` mode and effort) knobs.
//!
//! Both live on the desktop as local UI preferences and on the phone as
//! per-device prefs, which silently split: a change on one side never reached
//! the other. This module makes them one shared value stored in the gateway's
//! store (`meta` table), readable and writable by the desktop and by any paired
//! device, so each tier follows the same setting regardless of which screen
//! last changed it.
//!
//! Personality is deliberately absent: it is per-companion and already synced
//! through `shared_personality` in {@link crate::sync_api}.

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json, Router,
};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

use crate::auth;
use crate::AppState;

/// Meta-table keys for the two shared values.
const CTX_CAP_META_KEY: &str = "settings.context_cap";
const THINKING_META_KEY: &str = "settings.thinking";

/// Allowed reasoning modes; empty means "engine default, send nothing".
const THINKING_MODES: [&str; 3] = ["", "on", "off"];
/// Allowed `reasoning_effort` values; empty means the template default.
/// Matches the desktop slider and the phone's picker; "high" is tolerated so
/// a client using the engine's own label is not rejected.
const EFFORTS: [&str; 5] = ["", "xhigh", "medium", "low", "high"];

/// The shared knobs in one object. Unknown fields in both directions are
/// ignored, so a newer client can add a field without breaking an older peer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SharedSettings {
    /// Cap on the conversation window sent to the high-power model, in tokens.
    /// 0 means "follow the engine's own `n_ctx`".
    pub context_cap: u32,
    /// Desktop-model reasoning: "" (engine default), "on", or "off".
    pub thinking: String,
    /// `reasoning_effort` label; "" keeps the template default. Only meaningful
    /// while `thinking` is not "off".
    pub effort: String,
}

impl SharedSettings {
    fn validate(&self) -> Result<(), String> {
        // The desktop slider tops out at 256k; a larger value would exceed any
        // engine this gateway fronts, and 0 remains the "follow n_ctx" value.
        if self.context_cap > 262_144 {
            return Err("context_cap must be 0 (engine default) or at most 262144".into());
        }
        if !THINKING_MODES.contains(&self.thinking.as_str()) {
            return Err(format!(
                "thinking must be one of \"\", \"on\", \"off\" (got {:?})",
                self.thinking
            ));
        }
        if !EFFORTS.contains(&self.effort.as_str()) {
            return Err(format!(
                "effort must be one of \"\", \"low\", \"medium\", \"high\" (got {:?})",
                self.effort
            ));
        }
        Ok(())
    }

    /// Rebuilds the settings from the stored meta rows, falling back to the
    /// engine-default empty state for anything missing or malformed. A
    /// half-written pair (one key present) still resolves deterministically.
    fn from_store(store: &etern_core::Store) -> Self {
        let cap = store
            .get_meta(CTX_CAP_META_KEY)
            .ok()
            .flatten()
            .and_then(|raw| raw.parse::<u32>().ok())
            .unwrap_or(0);
        let thinking = store
            .get_meta(THINKING_META_KEY)
            .ok()
            .flatten()
            .and_then(|raw| {
                let parsed: ThinkingRow = serde_json::from_str(&raw).ok()?;
                Some(parsed)
            })
            .unwrap_or_default();
        Self {
            context_cap: cap,
            thinking: thinking.thinking,
            effort: thinking.effort,
        }
    }

    fn to_store(&self, store: &etern_core::Store) -> Result<(), String> {
        store
            .set_meta(CTX_CAP_META_KEY, &self.context_cap.to_string())
            .map_err(|e| format!("could not persist context cap: {e}"))?;
        let row = ThinkingRow {
            thinking: self.thinking.clone(),
            effort: self.effort.clone(),
        };
        let encoded = serde_json::to_string(&row).map_err(|e| e.to_string())?;
        store
            .set_meta(THINKING_META_KEY, &encoded)
            .map_err(|e| format!("could not persist thinking settings: {e}"))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ThinkingRow {
    thinking: String,
    #[serde(default)]
    effort: String,
}

/// Reads the shared settings. A gateway that has never stored them reports the
/// default rather than 404, so a client can treat every reply as authoritative.
pub async fn get_shared(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    (StatusCode::OK, Json(SharedSettings::from_store(&state.store))).into_response()
}

/// Replaces the shared settings. Any paired device or the owner may write,
/// matching the companions API: these are preferences for one shared model,
/// not secrets, and a last-write-wins policy is fine.
pub async fn put_shared(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Json<SharedSettings>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    let settings = match body {
        Ok(Json(settings)) => settings,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": "invalid settings body"}})),
            )
                .into_response();
        }
    };
    if let Err(message) = settings.validate() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": message}})),
        )
            .into_response();
    }
    if let Err(message) = settings.to_store(&state.store) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": {"message": message}})),
        )
            .into_response();
    }
    Json(settings).into_response()
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/etern/settings", axum::routing::get(get_shared).put(put_shared))
}

#[cfg(test)]
mod tests {
    use super::*;
    use etern_core::Store;

    #[test]
    fn defaults_round_trip_through_the_store() {
        let store = Store::open_in_memory().unwrap();
        let settings = SharedSettings::default();
        settings.to_store(&store).unwrap();
        assert_eq!(SharedSettings::from_store(&store), settings);
    }

    #[test]
    fn values_round_trip_through_the_store() {
        let store = Store::open_in_memory().unwrap();
        let settings = SharedSettings {
            context_cap: 131_072,
            thinking: "on".into(),
            effort: "high".into(),
        };
        settings.to_store(&store).unwrap();
        assert_eq!(SharedSettings::from_store(&store), settings);
    }

    #[test]
    fn malformed_rows_fall_back_to_defaults() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(CTX_CAP_META_KEY, "not-a-number").unwrap();
        store.set_meta(THINKING_META_KEY, "{broken").unwrap();
        assert_eq!(SharedSettings::from_store(&store), SharedSettings::default());
    }

    #[test]
    fn validation_rejects_out_of_range_values() {
        let mut s = SharedSettings::default();
        s.context_cap = 262_145;
        assert!(s.validate().is_err());
        s.context_cap = 262_144;
        assert!(s.validate().is_ok());
        s.context_cap = 0;
        assert!(s.validate().is_ok());
        s.thinking = "maybe".into();
        assert!(s.validate().is_err());
        s.thinking = "on".into();
        s.effort = "ultra".into();
        assert!(s.validate().is_err());
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let parsed: SharedSettings =
            serde_json::from_str(r#"{"context_cap":8192,"future_knob":{"a":1}}"#).unwrap();
        assert_eq!(parsed.context_cap, 8192);
    }
}