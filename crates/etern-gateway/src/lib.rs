//! Etern gateway.
//!
//! A thin, engine-agnostic HTTP layer between clients (desktop UI, Android app)
//! and whatever llama.cpp-compatible server currently owns the engine port. It
//! exists because `ModelSwitcher.ps1` can replace the model behind `:8080` at
//! any time, and because a phone needs one unauthenticated URL it can poll to
//! learn whether it is at home.
//!
//! Routes
//!   GET  /health                 unauthenticated reachability + engine state
//!   GET  /props                  cached engine properties + fingerprint
//!   GET  /v1/models              proxied
//!   POST /v1/chat/completions    proxied, streaming passed through
//!   POST /tokenize               proxied when the engine has it, else 501
//!   GET  /etern/engine-token-count  live prompt-token count of the last
//!                                   generation, for calibration
//!   POST /etern/edge-window      proposes the 8k window for the edge model
//!   POST /etern/sync/push        edge device replays its offline outbox
//!   GET  /etern/sync/window      proposes the edge window from desktop state
//!   GET  /etern/sync/transcript  returns a device-scoped chat transcript
//!   POST /etern/memory/sync      merges the edge and desktop MEMORY.md files
//!   GET  /etern/memory           reads MEMORY.md and its token count
//!   PUT  /etern/memory           rewrites MEMORY.md (backs up first)
//!   POST /etern/personality/sync reconciles the shared model style preference
//!   GET  /etern/search           full-text search over stored conversation
//!   GET  /etern/tools            tool definitions for this device profile
//!   POST /etern/tools/execute    validate + run a batch of tool calls
//!   GET  /etern/journal          list journal digest files
//!   POST /etern/pairings         mint a one-time pair code (owner only)
//!   POST /etern/pair             redeem a pair code for a device token
//!   GET  /etern/devices          device registry (owner only)
//!   POST /etern/devices/{id}/revoke  kill a device token (owner only)
//!   GET  /etern/journal/{name}   read one journal digest file
//!   DELETE /etern/journal/{name} delete one journal digest file
//!
//! Everything except `/health` requires a bearer token when one is configured.

mod auth;
pub mod companions_api;
pub mod config;
mod engine;
mod fetch;
mod health;
mod image_api;
mod imagegen;
mod image_settings;
mod settings_api;
mod journal;
mod journal_api;
pub mod memory_api;
mod props;
mod proxy;
mod pairing_api;
mod sync_api;
mod tls;
mod tool_servers;
mod turns_api;
mod websearch;
mod window;

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use etern_core::{
    DeviceProfile, Journal, Store, Summarizer, ToolRuntime, UnavailableSearcher,
};
use serde_json::{json, Value};

use crate::config::GatewayConfig;
use crate::engine::Engine;
use crate::health::Health;
use crate::image_settings::{ImageGenerationSettings, ImageSettingsStore};
use crate::props::{EngineStatus, PropsCache, TokenSource};
use crate::tool_servers::{ToolServerConfig, ToolServerRegistry};
use crate::websearch::SearxngSearcher;

pub struct AppState {
    pub cfg: GatewayConfig,
    pub engine: Engine,
    pub health: Arc<Health>,
    pub props: PropsCache,
    /// Volatile engine state (loaded / sleeping / prompt-token usage). Kept out
    /// of the fingerprint so a model napping does not invalidate prompt-cache
    /// prefixes built against an identical template.
    pub status: std::sync::RwLock<EngineStatus>,
    /// Canonical conversation store. The source of truth the journal projects
    /// from; empty until M5/M6 populate it, which is expected.
    pub store: Store,
    /// Daily/sync journal over `store`. Shared with the background jobs.
    pub journal: Arc<Journal>,
    /// Shared tool runtime (sandboxed file I/O, `remember`, `web_search`). The
    /// gateway is the desktop, so it always runs the full desktop tool set.
    pub tools: Arc<ToolRuntime>,
    /// Persistent settings shared by desktop and paired-phone image requests.
    pub image_settings: ImageSettingsStore,
    /// Extra tool servers the owner registered through the desktop settings.
    /// Their tools are advertised with the desktop set and executed by proxy.
    pub tool_servers: Arc<ToolServerRegistry>,
    /// `base64(SHA-256(DER))` of the self-signed certificate, when TLS is on.
    /// Published on `/health` so a device can pin before it has paired.
    pub tls_pin: Option<String>,
    /// Gateway's LAN-reachable IPv4, used for local Wi-Fi pairing.
    pub lan_ip: Option<String>,
    /// Gateway's Tailscale IPv4, used for tailnet pairing when available.
    pub tailscale_ip: Option<String>,
}

/// A running gateway: the shared state plus the shutdown handles for both
/// listeners, so an embedder (the desktop app) can stop it cleanly.
pub struct Running {
    pub state: Arc<AppState>,
    tls_slot: Arc<std::sync::Mutex<Option<axum_server::Handle<std::net::SocketAddr>>>>,
    shutdown_bus: tokio::sync::broadcast::Sender<()>,
}

impl Running {
    /// Stops both listeners gracefully. Safe to call twice: the second call
    /// finds the TLS handle already taken and only re-signals the shutdown.
    pub fn shutdown(&self) {
        if let Some(h) = self.tls_slot.lock().unwrap().take() {
            h.graceful_shutdown(None);
        }
        let _ = self.shutdown_bus.send(());
    }

    /// The self-signed cert pin phones pair against, when TLS is enabled.
    pub fn tls_pin(&self) -> Option<&str> {
        self.state.tls_pin.as_deref()
    }
}

/// Boots the gateway exactly as the standalone binary does — config, store,
/// journal catch-up, engine probe, prober, plain and TLS listeners — and
/// returns once both are bound. The caller owns the returned handle and the
/// process stays alive for the gateway's lifetime through it.
pub async fn run(
    cfg: GatewayConfig,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<Running, String> {
    if cfg.token.is_none() && cfg.listen.ip().is_unspecified() {
        tracing::warn!(
            "no token configured on a LAN-reachable listener; \
             set ETERN_TOKEN before leaving the house"
        );
    }

    let store = Store::open(&cfg.store_path)
        .map_err(|e| format!("cannot open store {}: {e}", cfg.store_path.display()))?;
    let journal_instance = Journal::new(cfg.journal_dir.clone(), store.clone())
        .map_err(|e| format!("cannot open journal {}: {e}", cfg.journal_dir.display()))?;

    // Build the desktop tool runtime. `web_search` reaches SearXNG only when a
    // base URL is configured; otherwise it degrades to an explicit `no_network`
    // result (PLAN §6), which is the correct behaviour before Docker is set up.
    let tools = build_tool_runtime(&cfg)?;
    let image_settings = ImageSettingsStore::open(&cfg.tool_root)
        .map_err(|e| format!("cannot open image generation settings: {e}"))?;
    let tool_servers = Arc::new(
        ToolServerRegistry::open(&cfg.tool_root)
            .map_err(|e| format!("cannot open tool servers: {e}"))?,
    );

    // TLS material for the LAN listener, when enabled. A failure here is
    // logged but not fatal: the plain listener still serves loopback, and the
    // operator sees the error and fixes the disk/permissions.
    let tls_dir = cfg
        .tls_dir
        .clone()
        .unwrap_or_else(|| tls::tls_dir_for(&cfg.store_path));
    let lan_address = cfg.tls_listen.and_then(|_| tls::local_ip());
    let tailscale_address = cfg.tls_listen.and_then(|_| tls::tailscale_ip());
    let extra_ips: Vec<std::net::IpAddr> =
        [lan_address, tailscale_address].into_iter().flatten().collect();
    let tls_material: Option<tls::TlsMaterial> = cfg.tls_listen.and_then(|_| {
        match tls::load_or_generate(&tls_dir, extra_ips) {
            Ok(material) => Some(material),
            Err(e) => {
                tracing::error!(error = %e, dir = %tls_dir.display(), "TLS disabled: cannot prepare cert");
                None
            }
        }
    });
    let lan_ip = lan_address.map(|ip| ip.to_string());
    let tailscale_ip = tailscale_address.map(|ip| ip.to_string());

    // The TLS handle lives in a shared cell: the shutdown watcher takes it
    // out to stop the listener; `Running` keeps the cell for `shutdown()`.
    let tls_slot: Arc<std::sync::Mutex<Option<axum_server::Handle<std::net::SocketAddr>>>> =
        Arc::new(std::sync::Mutex::new(None));

    let state = Arc::new(AppState {
        engine: Engine::new(&cfg),
        health: Arc::new(Health::new(cfg.load_grace, 1)),
        props: PropsCache::new(cfg.props_ttl),
        status: std::sync::RwLock::new(EngineStatus::default()),
        store,
        journal: Arc::new(journal_instance),
        tools,
        image_settings,
        tool_servers,
        tls_pin: tls_material.as_ref().map(|m| m.pin.clone()),
        lan_ip,
        tailscale_ip,
        cfg,
    });

    // Discover the engine before binding, so the first client never reads an
    // empty fingerprint and concludes the desktop is offline. An OpenAI-only
    // engine gets the synthetic path instead of a 404-spammed native one.
    {
        let tool_servers = state.tool_servers.clone();
        tokio::spawn(async move { tool_servers.refresh_all().await });
    }
    if state.engine.native_discovery().await {
        if let Some(snap) = state.engine.snapshot().await {
            apply_snapshot(&state, snap);
        }
    } else if let Some(snap) = state.engine.openai_snapshot().await {
        apply_snapshot(&state, snap);
    }
    let mut probe = state.engine.probe_health().await;
    // Same mapping as the prober: an OpenAI-only engine 404s `/health` but
    // serves inference, and any HTTP answer proves a listener is up.
    if probe == health::Probe::Unexpected && state.engine.alive_recently() {
        probe = health::Probe::Healthy;
    }
    state.health.record(probe);

    tokio::spawn(prober(state.clone()));

    // Journal triggers (PLAN §5): recover any closed-but-unwritten days now,
    // then close each day as its 4 a.m. boundary passes. Both run off the
    // request path and fall back to an extractive digest if the engine is busy.
    let summarizer: Arc<dyn Summarizer + Send + Sync> =
        Arc::new(journal::EngineSummarizer::new(&state.cfg.engine_base));
    journal::spawn_catch_up(state.journal.clone(), summarizer.clone());
    journal::spawn_daily_scheduler(state.journal.clone(), summarizer);

    let app = build_router(state.clone());
    // The TLS serve task below also moves `state`; keep a clone for the handle.
    let running_state = state.clone();

    let listener = tokio::net::TcpListener::bind(state.cfg.listen)
        .await
        .map_err(|e| format!("cannot bind {}: {e}", state.cfg.listen))?;
    tracing::info!(
        listen = %state.cfg.listen,
        engine = %state.cfg.engine_base,
        auth = state.cfg.token.is_some(),
        "gateway up"
    );

    // TLS listener (PLAN §8): same router, second port, self-signed cert the
    // phone pins. It supplements the plain listener rather than replacing it
    // so loopback development keeps working without a cert handshake.
    if let (Some(addr), Some(material)) = (state.cfg.tls_listen, tls_material.as_ref()) {
        let cert_path = tls_dir.join("cert.pem");
        let key_path = tls_dir.join("key.pem");
        let pin = material.pin.clone();
        let tls_handle = axum_server::Handle::new();
        let shutdown_tls = tls_handle.clone();
        tokio::spawn(async move {
            let config = match axum_server::tls_rustls::RustlsConfig::from_pem_file(&cert_path, &key_path).await {
                Ok(config) => config,
                Err(e) => {
                    tracing::error!(error = %e, "TLS listener disabled: cannot load cert");
                    return;
                }
            };
            tracing::info!(
                listen = %addr,
                cert_pin = %pin,
                "TLS listener up - devices must pin this hash"
            );
            if let Err(e) = axum_server::bind_rustls(addr, config)
                .handle(shutdown_tls)
                .serve(build_router(state.clone()).into_make_service())
                .await
            {
                tracing::error!(error = %e, "TLS listener stopped");
            }
        });
        // The watcher below takes the handle out of the cell to stop the TLS
        // listener; `Running` keeps the cell so `shutdown()` can do the same.
        *tls_slot.lock().unwrap() = Some(tls_handle);
    }

    // Shutdown has two triggers: the host dropping its watch sender (the
    // desktop app exiting) or, in the standalone binary, Ctrl+C. Both funnel
    // into the same oneshot the server watches.
    // One broadcast feeds the server's graceful shutdown; the watcher and
    // `Running::shutdown` both send on it, and the server stops on the first.
    let (shutdown_bus, mut shutdown_sub) = tokio::sync::broadcast::channel::<()>(2);
    let watcher_bus = shutdown_bus.clone();
    let watcher_slot = tls_slot.clone();
    let mut watch = shutdown;
    tokio::spawn(async move {
        tokio::select! {
            _ = watch.changed() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        let _ = watcher_bus.send(());
        if let Some(h) = watcher_slot.lock().unwrap().take() {
            h.graceful_shutdown(None);
        }
    });

    let server_shutdown = async move {
        // A closed channel (all senders dropped) also means shutdown.
        let _ = shutdown_sub.recv().await;
    };

    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app)
            .with_graceful_shutdown(server_shutdown)
            .await
        {
            tracing::error!(error = %e, "server stopped");
        }
    });

    Ok(Running {
        state: running_state,
        tls_slot,
        shutdown_bus,
    })
}

/// The full route table, shared by the plain and TLS listeners.
fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(handle_health))
        .route("/props", get(handle_props))
        .route("/v1/models", get(proxy::handle_models))
        // A prompt aimed at the full desktop window is far bigger than axum's
        // 2 MB default: 200k tokens of JSON easily exceeds it, and the phone now
        // sends the whole transcript rather than an 8k slice. The engine itself
        // bounds how much of it is usable.
        .route(
            "/v1/chat/completions",
            post(proxy::handle_chat_completions)
                .layer(DefaultBodyLimit::max(MAX_CHAT_BODY_BYTES)),
        )
        .route("/tokenize", post(handle_tokenize))
        .route("/etern/edge-window", post(handle_edge_window))
        .route("/etern/engine-token-count", get(handle_engine_token_count))
        .route("/etern/search", get(handle_search))
        .route("/etern/tools", get(handle_tools))
        .route("/etern/tools/execute", post(handle_tools_execute))
        .route(
            "/etern/tool-servers",
            get(handle_tool_servers).put(handle_set_tool_servers),
        )
        .route("/etern/tool-servers/refresh", post(handle_refresh_tool_servers))
        .route(
            "/etern/image-settings",
            get(handle_image_settings).put(handle_set_image_settings),
        )
        .merge(journal_api::routes())
        .merge(memory_api::routes())
        .merge(sync_api::routes())
        .merge(turns_api::routes())
        .merge(pairing_api::routes())
        .merge(image_api::routes())
        .merge(companions_api::routes())
        .merge(settings_api::routes())
        .with_state(state)
}

/// Stores one discovery pass and republishes everything derived from it.
fn apply_snapshot(state: &Arc<AppState>, snap: engine::Snapshot) {
    let outcome = state.props.store_full(
        snap.props,
        snap.health.as_ref(),
        snap.slots.as_ref(),
        snap.has_tokenize,
    );
    if let Some(slots) = outcome.status.slots {
        state.health.set_capacity(slots);
    }
    if outcome.changed {
        tracing::info!(
            model = %outcome.fingerprint.model,
            template_sha = %outcome.fingerprint.template_sha,
            n_ctx = ?outcome.fingerprint.n_ctx,
            token_source = outcome.fingerprint.token_source.as_str(),
            tools = outcome.fingerprint.supports_tools,
            vision = outcome.fingerprint.supports_vision,
            "engine identity changed - prompt-cache prefixes are invalid"
        );
    }
    *state.status.write().expect("status lock") = outcome.status;
}

/// Polls the engine and keeps `/health` honest. Also refreshes `/props` when it
/// goes stale, and drops the cache when the engine's identity changes.
async fn prober(state: Arc<AppState>) {
    let mut ticker = tokio::time::interval(state.cfg.probe_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;

        let mut probe = state.engine.probe_health().await;
        // An OpenAI-only engine serves inference but answers nothing
        // llama.cpp-shaped: its `/health` 404 classifies as `Unexpected`,
        // which would park the state machine on `Loading` forever even while
        // the port plainly serves. If the engine answered HTTP at all this
        // tick, that is the health signal that matters.
        if probe == health::Probe::Unexpected && state.engine.alive_recently() {
            probe = health::Probe::Healthy;
        }
        let was = state.health.state();
        let now = state.health.record(probe);
        if was != now {
            match now {
                // The distinction that prevents a transcript fork: `loading`
                // means "hold your prompt", `down` means "go to the edge model".
                health::EngineState::Loading => tracing::warn!(
                    grace_secs = state.cfg.load_grace.as_secs(),
                    "engine unavailable - treating as a model swap, not an outage"
                ),
                health::EngineState::Down => tracing::error!(
                    "engine unreachable past the load grace window; \
                     edge devices should fail over now"
                ),
                other => tracing::info!(state = other.as_str(), "engine state"),
            }
        }

        // Props are only worth fetching once there is a model behind the port.
        if now.is_serving() && !state.props.is_fresh(std::time::Instant::now()) {
            // OpenAI-only engines 404 `/props`, `/slots`, `/tokenize`; skip the
            // native discovery pass entirely (the capability cache in `Engine`
            // keeps that to one probe per cooldown window) and synthesise what
            // clients need from `/v1/models`.
            if state.engine.native_discovery().await {
                match state.engine.snapshot().await {
                    Some(snap) => apply_snapshot(&state, snap),
                    None => {
                        // The engine answered the health probe but not `/props`:
                        // it is mid-swap. Keep the old fingerprint rather than
                        // publishing a hole.
                        tracing::debug!("props unavailable while engine is serving");
                    }
                }
            } else if let Some(snap) = state.engine.openai_snapshot().await {
                apply_snapshot(&state, snap);
            }
        }
    }
}

/// Desktop-side reachability. Unauthenticated on purpose: this body *is* the
/// routing decision, and a phone that has not paired yet still has to be able
/// to ask it.
async fn handle_health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let snapshot = state.health.snapshot();
    let fingerprint = state.props.fingerprint();
    let status = state.status.read().expect("status lock").clone();
    let token_source = fingerprint
        .as_ref()
        .map(|f| f.token_source)
        .unwrap_or(TokenSource::Estimated);

    json!({
        "gateway_reachable": snapshot.gateway_reachable,
        "engine_ready": snapshot.engine_ready,
        "engine_ready_s": snapshot.engine_ready_s,
        // Only `down` means "use the edge model". `loading` means "wait".
        "fail_over": !snapshot.engine_ready_s,
        // A sleeping model still serves; the first token is just slow.
        "waking": status.sleeping,
        "in_flight": snapshot.in_flight,
        "swaps": snapshot.swaps,
        "model": fingerprint.as_ref().map(|f| f.model.clone()),
        "template_sha": fingerprint.as_ref().map(|f| f.template_sha.clone()),
        "n_ctx": fingerprint.as_ref().and_then(|f| f.n_ctx).or(status.max_context),
        "token_source": token_source.as_str(),
        // The margin the edge-window proposal actually applies. This is the
        // conservative estimate margin regardless of `token_source`, because the
        // desktop count is always an estimate of the edge window (see
        // `window::applied_margin`).
        "safety_margin": window::applied_margin(),
        "supports_tools": fingerprint.as_ref().map(|f| f.supports_tools),
        "supports_vision": fingerprint.as_ref().map(|f| f.supports_vision),
        "engine_loaded": status.loaded,
        "prompt_tokens": status.last_prompt_tokens,
        // Present only when the TLS listener is on. A device pins this value
        // at pairing time; a changed pin means the cert was replaced.
        "cert_pin": state.tls_pin,
        // Where a phone should actually connect. The QR payload is
        // {host, port, cert_pin, code}; the LAN and Tailscale addresses are
        // discovered locally so the app can pair over either network.
        "lan_ip": state.lan_ip,
        "tailscale_ip": state.tailscale_ip,
        "tls_port": state.cfg.tls_listen.map(|a| a.port() as u64),
    })
    .into()
}

/// What the engine actually is, so a client can cache the matching template.
async fn handle_props(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    match (state.props.props(), state.props.fingerprint()) {
        (Some(props), Some(fingerprint)) => {
            let template_sha = fingerprint.template_sha.clone();
            let mut body = match props {
                Value::Object(map) => map,
                other => json!({ "props": other }).as_object().cloned().unwrap_or_default(),
            };
            body.insert("etern_template_sha".to_string(), json!(template_sha));
            body.insert("etern_model".to_string(), json!(fingerprint.model));
            body.insert(
                "etern_token_source".to_string(),
                json!(fingerprint.token_source.as_str()),
            );
            (StatusCode::OK, Json(Value::Object(body))).into_response()
        }
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": { "message": "engine properties not available yet" } })),
        )
            .into_response(),
    }
}

/// Proposes the edge model's 8k window from desktop-side turns.
async fn handle_edge_window(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Json<window::WindowRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }

    let fingerprint = state.props.fingerprint();
    let template_sha = fingerprint
        .as_ref()
        .map(|f| f.template_sha.clone())
        .unwrap_or_default();
    let token_source = fingerprint
        .as_ref()
        .map(|f| f.token_source)
        .unwrap_or(TokenSource::Estimated);

    window::handle(body, template_sha, token_source).await
}

/// Live engine token counter for calibration.
///
/// `/health` only carries the slot's prompt-token figure as of the last props
/// refresh, which can be a whole request stale. A caller that just finished a
/// turn needs the count of *that* request, so this reads `/slots` at request
/// time instead. `prompt_tokens: null` when the engine is not serving or no
/// request has used the slot yet.
async fn handle_engine_token_count(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    // An OpenAI-only engine has no `/slots`; asking anyway would 404 in its
    // log once per turn. The capability cache answers this for free.
    let tokens = if state.engine.native_discovery().await {
        state.engine.last_prompt_tokens().await
    } else {
        None
    };
    Json(json!({ "prompt_tokens": tokens })).into_response()
}

/// llama.cpp exposes `/tokenize`; some builds (e.g. the Strata service) 404 it.
/// Proxy when the engine has it, otherwise answer the question the caller is
/// really asking: how are tokens being counted here?
async fn handle_tokenize(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let token_source = state
        .props
        .fingerprint()
        .map(|f| f.token_source)
        .unwrap_or(TokenSource::Estimated);

    if token_source == TokenSource::Engine {
        return proxy::handle_tokenize(State(state), headers, body).await;
    }

    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "error": {
                "message": "this engine exposes no /tokenize route; token counts are \
                            estimated. Use POST /etern/edge-window, which applies the \
                            estimated safety margin, or count with the device's own tokenizer.",
                "type": "unsupported_endpoint",
                "code": "tokenize_unavailable"
            },
            "token_source": TokenSource::Estimated.as_str(),
            "safety_margin": TokenSource::Estimated.safety_margin()
        })),
    )
        .into_response()
}

/// Query parameters for `/etern/search`.
#[derive(Debug, serde::Deserialize)]
pub struct SearchParams {
    /// FTS5 query string (bare words, phrases in quotes, `AND`/`OR`/`NOT`).
    pub q: String,
    /// Maximum hits to return; clamped to `MAX_SEARCH_LIMIT`.
    pub limit: Option<usize>,
}

/// Cap so a client cannot ask the store for the whole corpus in one shot.
const MAX_SEARCH_LIMIT: usize = 100;
const DEFAULT_SEARCH_LIMIT: usize = 20;

/// Body ceiling for `/v1/chat/completions`.
///
/// Sized for a full-context prompt: 262k tokens at a pessimistic ~40 bytes of JSON per
/// token (escaping inflates code and markdown) is ~10 MB, so 32 MB leaves room for a
/// 200k-token conversation with heavy tool payloads without letting a client make the
/// gateway buffer unbounded data.
const MAX_CHAT_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Full-text search over the canonical store (FTS5 sidecar). The store is the
/// source of truth; the index is a rebuildable projection, so a hit always
/// carries the `turn_id` to fetch the authoritative turn.
async fn handle_search(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    params: Result<axum::extract::Query<SearchParams>, axum::extract::rejection::QueryRejection>,
) -> Response {
    use axum::extract::Query;

    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }

    let Query(sp) = match params {
        Ok(q) => q,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": "missing ?q= search query"}})),
            )
                .into_response()
        }
    };

    let query = sp.q.trim();
    if query.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": "empty search query"}})),
        )
            .into_response();
    }

    let limit = sp.limit.unwrap_or(DEFAULT_SEARCH_LIMIT).clamp(1, MAX_SEARCH_LIMIT);

    // SQLite is synchronous and the connection is mutex-guarded; keep it off
    // the async worker with a short blocking hop.
    let store = state.store.clone();
    let text = query.to_string();
    let hits = match tokio::task::spawn_blocking(move || store.search(&text, limit)).await {
        Ok(Ok(hits)) => hits,
        Ok(Err(e)) => {
            // A malformed FTS5 expression (unbalanced quotes, stray operator)
            // surfaces here — report it as a bad query, not a server fault.
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": format!("invalid search query: {e}")}})),
            )
                .into_response()
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": {"message": format!("search task failed: {e}")}})),
            )
                .into_response()
        }
    };

    let results: Vec<_> = hits
        .into_iter()
        .map(|h| json!({ "turn_id": h.turn_id, "snippet": h.snippet }))
        .collect();
    Json(json!({ "query": query, "count": results.len(), "results": results })).into_response()
}

/// Builds the desktop tool runtime from config: the sandbox is rooted at
/// `tool_root` (exposing `Journal/`, `memory/`, `inbox/`, `images/`),
/// `web_search` is backed by SearXNG when configured, else always reports
/// `no_network`, and `generate_image` is backed by the Stable Diffusion web UI
/// at `--sd` (defaulted), or removed from the tool set when disabled.
fn build_tool_runtime(cfg: &GatewayConfig) -> Result<Arc<ToolRuntime>, String> {
    let sandbox = etern_core::Sandbox::desktop(&cfg.tool_root)
        .map_err(|e| format!("cannot open tool sandbox {}: {e}", cfg.tool_root.display()))?;
    let searcher = match cfg.searxng_url.as_deref() {
        Some(base) => {
            tracing::info!(searxng = %base, "web_search enabled");
            Arc::new(SearxngSearcher::new(base)) as Arc<dyn etern_core::WebSearcher>
        }
        None => {
            tracing::info!("no SearXNG configured; web_search will report no_network");
            Arc::new(UnavailableSearcher) as Arc<dyn etern_core::WebSearcher>
        }
    };
    let runtime = ToolRuntime::new(DeviceProfile::Desktop, sandbox, searcher)
        .map_err(|e| format!("cannot init tool runtime: {e}"))?
        .with_fetcher(Arc::new(fetch::HttpFetcher::new()));
    let runtime = match cfg.sd_url.as_deref() {
        Some(base) => {
            tracing::info!(sd = %base, "generate_image enabled");
            runtime.with_generator(Arc::new(imagegen::SdImageGenerator::new(base)))
        }
        None => {
            tracing::info!("image server disabled; generate_image is not advertised");
            runtime.disable_tool(etern_core::tool::GENERATE_IMAGE)
        }
    };
    Ok(Arc::new(runtime))
}

/// Advertise tool definitions (the OpenAI `tools` array) so a client can pass
/// them straight to `/v1/chat/completions`.
///
/// `?profile=edge` returns the reduced phone set. A phone executes those tools
/// itself in its own sandbox, so it must not be told about tools it cannot
/// honour (`web_search`, `list_dir`). Execution always goes through the
/// desktop's full runtime regardless of who was advertised what.
async fn handle_tools(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<ToolsQuery>,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    let profile = match q.profile.as_deref() {
        None | Some("desktop") => DeviceProfile::Desktop,
        Some("edge") => DeviceProfile::Edge,
        Some(other) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": format!("unknown profile {other:?}")}})),
            )
                .into_response();
        }
    };
    let mut definitions = state.tools.definitions_for_profile(profile);
    if profile == DeviceProfile::Desktop {
        // External tools live behind the desktop; a phone executes what it is
        // told in its own sandbox and cannot reach the owner's servers.
        if let (Value::Array(items), external) = (&mut definitions, state.tool_servers.definitions()) {
            items.extend(external);
        }
    }
    Json(definitions).into_response()
}

/// Lists the registered external tool servers with their live status.
async fn handle_tool_servers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    Json(json!({"servers": state.tool_servers.status_list()})).into_response()
}

/// Replaces the full server set. The body is `{"servers":[...]}`; every
/// entry is validated before anything touches the disk, and enabled servers
/// are refreshed immediately so the settings UI sees a live result.
async fn handle_set_tool_servers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Json<serde_json::Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    let Json(body) = match body {
        Ok(body) => body,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": "invalid JSON body; expected {\"servers\": [...]}"}})),
            )
                .into_response()
        }
    };
    let servers: Vec<ToolServerConfig> = match serde_json::from_value(
        body.get("servers").cloned().unwrap_or_else(|| json!([])),
    ) {
        Ok(servers) => servers,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": format!("invalid server entry: {e}")}})),
            )
                .into_response()
        }
    };
    if let Err(message) = state.tool_servers.set_all(servers) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": message}})),
        )
            .into_response();
    }
    state.tool_servers.refresh_all().await;
    Json(json!({"servers": state.tool_servers.status_list()})).into_response()
}

/// Re-runs discovery for the registered servers without replacing them.
async fn handle_refresh_tool_servers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    state.tool_servers.refresh_all().await;
    Json(json!({"servers": state.tool_servers.status_list()})).into_response()
}

async fn handle_image_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    match state.image_settings.get() {
        Ok(settings) => Json(settings).into_response(),
        Err(message) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": {"message": message}})),
        )
            .into_response(),
    }
}

async fn handle_set_image_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Json<ImageGenerationSettings>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }
    let Json(settings) = match body {
        Ok(settings) => settings,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": "invalid image settings body"}})),
            )
                .into_response()
        }
    };
    if let Err(message) = settings.validate() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": message}})),
        )
            .into_response();
    }
    if let Err(message) = state.image_settings.set(settings.clone()) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": {"message": message}})),
        )
            .into_response();
    }
    Json(settings).into_response()
}

/// Query parameters of `GET /etern/tools`.
#[derive(Debug, serde::Deserialize)]
pub struct ToolsQuery {
    /// `"desktop"` (default) or `"edge"`.
    #[serde(default)]
    pub profile: Option<String>,
}

/// One tool call in an `/etern/tools/execute` batch.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ToolCall {
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
    /// Optional client-supplied id echoed back so the caller can match results
    /// to calls (mirrors the OpenAI `tool_call_id`).
    #[serde(default)]
    pub id: Option<String>,
}

/// The `/etern/tools/execute` request body.
#[derive(Debug, serde::Deserialize)]
pub struct ToolExecuteRequest {
    /// Model that issued the calls; stamped into `remember` lines.
    #[serde(default)]
    pub model: Option<String>,
    /// Turn id for provenance; defaults to `"unknown"`.
    #[serde(default)]
    pub turn_id: Option<String>,
    /// Which companion the calls belong to. `remember`/`recall` land in that
    /// companion's memory file; everything else uses the shared sandbox.
    /// Omitted or `"default"` means the shared desktop memory.
    #[serde(default)]
    pub companion_id: Option<String>,
    pub calls: Vec<ToolCall>,
}

/// Upper bound on calls per request so one turn cannot fan out unbounded.
const MAX_TOOL_CALLS: usize = 16;

/// Validates and executes a batch of tool calls. Each call is answered
/// independently: a validation failure returns a retryable error object for
/// that call (HTTP stays 200 so the harness can feed every result back to the
/// model for its one automatic retry, PLAN §6). Only a malformed *request* is a
/// 4xx.
async fn handle_tools_execute(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Result<Json<ToolExecuteRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Err(err) = auth::check_any(&state.cfg, &state.store, &headers) {
        return err.into();
    }

    let Json(req) = match body {
        Ok(b) => b,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": "invalid JSON body; expected {\"calls\": [...]}"}})),
            )
                .into_response()
        }
    };

    if req.calls.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": "no tool calls provided"}})),
        )
            .into_response();
    }
    if req.calls.len() > MAX_TOOL_CALLS {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": format!("too many calls (max {MAX_TOOL_CALLS})")}})),
        )
            .into_response();
    }

    let model = req.model.unwrap_or_else(|| "unknown".to_string());
    let turn_id = req.turn_id.unwrap_or_else(|| "unknown".to_string());
    let now_ms = chrono::Utc::now().timestamp_millis();
    let image_settings = if req
        .calls
        .iter()
        .any(|call| call.name == etern_core::tool::GENERATE_IMAGE)
    {
        match state.image_settings.get() {
            Ok(settings) => Some(settings),
            Err(message) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": {"message": message}})),
                )
                    .into_response();
            }
        }
    } else {
        None
    };

    // External tool calls travel back out to their registered server; the
    // built-ins go through the normal runtime. Both run concurrently and the
    // results are stitched back into the original call order.
    let registry = state.tool_servers.clone();
    let mut internal_idx: Vec<usize> = Vec::new();
    let mut internal_calls: Vec<ToolCall> = Vec::new();
    let mut external_tasks = Vec::new();
    for (i, call) in req.calls.iter().enumerate() {
        if registry.has_tool(&call.name) {
            let registry = registry.clone();
            let call = call.clone();
            external_tasks.push(tokio::spawn(async move {
                let (retryable, outcome) = registry.call(&call.name, &call.arguments).await;
                let mut obj = match outcome {
                    Ok(content) => json!({ "ok": true, "content": content }),
                    Err(message) => json!({ "ok": false, "retryable": retryable, "error": message }),
                };
                if let Some(id) = &call.id {
                    obj["id"] = json!(id);
                }
                obj["name"] = json!(call.name);
                (i, obj)
            }));
        } else {
            internal_idx.push(i);
            internal_calls.push(call.clone());
        }
    }

    // File I/O and the blocking SearXNG client must not run on an async worker.
    // The default companion shares the global runtime; a named one gets a
    // copy with its memory re-anchored (memory tools AND `memory/` file
    // access) so a companion never reads another one's memory.
    let runtime = state.tools.clone();
    let runtime = match crate::memory_api::companion_or_default(req.companion_id.as_deref()) {
        companion if companion != etern_core::DEFAULT_COMPANION_ID => {
            let root = crate::memory_api::memory_root(&state.cfg.tool_root, Some(&companion));
            match runtime.with_memory_root(&root) {
                Ok(scoped) => Arc::new(scoped),
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": {"message": format!("companion memory unavailable: {e}")}})),
                    )
                        .into_response();
                }
            }
        }
        _ => runtime,
    };
    let internal_results = tokio::task::spawn_blocking(move || {
        internal_calls
            .into_iter()
            .zip(internal_idx)
            .map(|(call, i)| {
                let arguments = if call.name == etern_core::tool::GENERATE_IMAGE {
                    image_settings
                        .as_ref()
                        .expect("settings loaded when an image call is present")
                        .apply(&call.arguments)
                } else {
                    call.arguments.clone()
                };
                let outcome = runtime.execute(&call.name, &arguments, &model, &turn_id, now_ms);
                let mut obj = match outcome {
                    Ok(res) => json!({ "ok": true, "content": res.content }),
                    Err(err) => json!({ "ok": false, "retryable": err.retryable, "error": err.to_result_value()["error"] }),
                };
                if let Some(id) = &call.id {
                    obj["id"] = json!(id);
                }
                obj["name"] = json!(call.name);
                (i, obj)
            })
            .collect::<Vec<_>>()
    })
    .await;

    let mut results: Vec<Value> = vec![Value::Null; req.calls.len()];
    for handle in external_tasks {
        match handle.await {
            Ok((i, obj)) => results[i] = obj,
            Err(e) => tracing::error!(error = %e, "external tool task panicked"),
        }
    }
    match internal_results {
        Ok(pairs) => {
            for (i, obj) in pairs {
                results[i] = obj;
            }
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": {"message": format!("tool task failed: {e}")}})),
            )
                .into_response();
        }
    }
    // A slot only stays empty if its task panicked; answer it like any other
    // failure so the model still gets one result per call.
    for slot in &mut results {
        if slot.is_null() {
            *slot = json!({ "ok": false, "retryable": false, "error": "tool call failed" });
        }
    }

    Json(json!({ "results": results })).into_response()
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;
    use std::path::Path;

    /// Builds an `AppState` whose journal points at `journal_dir`, for tests
    /// that exercise the on-disk journal API.
    pub(crate) fn test_state_with_journal(
        token: Option<&str>,
        journal_dir: &Path,
    ) -> Arc<AppState> {
        let cfg = GatewayConfig {
            token: token.map(str::to_string),
            ..GatewayConfig::default()
        };
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tools_dir =
            std::env::temp_dir().join(format!("etern-tools-sup-{}-{}", std::process::id(), n));
        let sandbox = etern_core::Sandbox::desktop(&tools_dir).expect("test sandbox");
        let tools = Arc::new(
            ToolRuntime::new(DeviceProfile::Desktop, sandbox, Arc::new(UnavailableSearcher))
                .expect("test tool runtime"),
        );
        Arc::new(AppState {
            engine: Engine::new(&cfg),
            health: Arc::new(Health::new(cfg.load_grace, 1)),
            props: PropsCache::new(cfg.props_ttl),
            status: std::sync::RwLock::new(EngineStatus::default()),
            store: Store::open_in_memory().expect("in-memory store"),
            journal: Arc::new(
                Journal::new(journal_dir.to_path_buf(), Store::open_in_memory().expect("store"))
                    .expect("journal"),
            ),
            tools,
            image_settings: ImageSettingsStore::open(&tools_dir).expect("image settings"),
            tool_servers: Arc::new(ToolServerRegistry::open(&tools_dir).expect("tool servers")),
            tls_pin: None,
            lan_ip: None,
            tailscale_ip: None,
            cfg,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use etern_core::{Message, Turn, TurnKind};
    use tower::ServiceExt;

    fn test_state(token: Option<&str>) -> Arc<AppState> {
        // A throwaway sandbox per test keeps `remember`/`write_file` off the
        // real working directory. `tool_root` follows it so companion-scoped
        // memory (rooted at `tool_root/companions/<id>`) is disposable too.
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("etern-tools-test-{}-{}", std::process::id(), n));
        let mut cfg = GatewayConfig {
            token: token.map(str::to_string),
            ..GatewayConfig::default()
        };
        cfg.tool_root = dir.clone();
        let sandbox = etern_core::Sandbox::desktop(&dir).expect("test sandbox");
        let tools = Arc::new(
            ToolRuntime::new(DeviceProfile::Desktop, sandbox, Arc::new(UnavailableSearcher))
                .expect("test tool runtime"),
        );
        Arc::new(AppState {
            engine: Engine::new(&cfg),
            health: Arc::new(Health::new(cfg.load_grace, 1)),
            props: PropsCache::new(cfg.props_ttl),
            status: std::sync::RwLock::new(EngineStatus::default()),
            store: Store::open_in_memory().expect("in-memory store"),
            journal: Arc::new(
                Journal::new(std::env::temp_dir(), Store::open_in_memory().expect("in-memory store"))
                    .expect("journal"),
            ),
            tools,
            image_settings: ImageSettingsStore::open(&dir).expect("image settings"),
            tool_servers: Arc::new(ToolServerRegistry::open(&dir).expect("tool servers")),
            tls_pin: None,
            lan_ip: None,
            tailscale_ip: None,
            cfg,
        })
    }

    fn app(state: Arc<AppState>) -> Router {
        Router::new()
            .route("/etern/search", get(handle_search))
            .route("/etern/tools", get(handle_tools))
            .route("/etern/tools/execute", post(handle_tools_execute))
            .route(
                "/etern/tool-servers",
                get(handle_tool_servers).put(handle_set_tool_servers),
            )
            .route("/etern/tool-servers/refresh", post(handle_refresh_tool_servers))
            .route(
                "/etern/image-settings",
                get(handle_image_settings).put(handle_set_image_settings),
            )
            .route("/etern/settings", axum::routing::get(crate::settings_api::get_shared).put(crate::settings_api::put_shared))
            .with_state(state)
    }

    #[tokio::test]
    async fn health_publishes_cert_pin_when_tls_is_on() {
        let state = test_state(None);
        let router = Router::new().route("/health", get(handle_health)).with_state(state);
        let resp = router
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        // TLS is off in the default test state, so the pin is null.
        assert!(body["cert_pin"].is_null());
    }

    #[tokio::test]
    async fn health_includes_a_configured_cert_pin() {
        let mut state = Arc::try_unwrap(test_state(Some("tok"))).ok().expect("unique");
        state.tls_pin = Some("abcd1234".to_string());
        let router = Router::new()
            .route("/health", get(handle_health))
            .with_state(Arc::new(state));
        let resp = router
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["cert_pin"].as_str(), Some("abcd1234"));
    }

    #[tokio::test]
    async fn health_includes_a_configured_tailscale_address() {
        let mut state = Arc::try_unwrap(test_state(Some("tok"))).ok().expect("unique");
        state.tailscale_ip = Some("100.77.211.47".to_string());
        let router = Router::new()
            .route("/health", get(handle_health))
            .with_state(Arc::new(state));
        let resp = router
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["tailscale_ip"].as_str(), Some("100.77.211.47"));
    }

    #[tokio::test]
    async fn search_finds_a_stored_turn() {
        let state = test_state(None);
        let turn = Turn::new(TurnKind::Chat, "", 0, vec![Message::user("my plant is a monstera")]);
        state.store.insert_turn(&turn).unwrap();

        let resp = app(state)
            .oneshot(Request::get("/etern/search?q=monstera").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["count"].as_u64(), Some(1));
        assert_eq!(body["results"][0]["turn_id"].as_str(), Some(turn.id.to_string().as_str()));
    }

    #[tokio::test]
    async fn search_requires_a_query() {
        let state = test_state(None);
        let resp = app(state)
            .oneshot(Request::get("/etern/search").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn search_rejects_a_blank_query() {
        let state = test_state(None);
        let resp = app(state)
            .oneshot(Request::get("/etern/search?q=%20%20").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn search_survives_a_malformed_fts_expression() {
        // An unbalanced quote is a client error, not a 500.
        let state = test_state(None);
        let resp = app(state)
            .oneshot(Request::get("/etern/search?q=%22unbalanced").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn search_requires_the_token_when_one_is_configured() {
        let state = test_state(Some("s3cret"));
        let resp = app(state)
            .oneshot(Request::get("/etern/search?q=anything").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // -- /etern/tools -------------------------------------------------------

    #[tokio::test]
    async fn tools_endpoint_lists_desktop_definitions() {
        let state = test_state(None);
        let resp = app(state)
            .oneshot(Request::get("/etern/tools").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let names: Vec<_> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.contains(&"read_file".to_string()));
        assert!(names.contains(&"web_search".to_string()));
        assert!(names.contains(&"remember".to_string()));
    }

    #[tokio::test]
    async fn tools_endpoint_serves_the_reduced_set_for_phones() {
        let state = test_state(None);
        let resp = app(state)
            .oneshot(
                Request::get("/etern/tools?profile=edge")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let names: Vec<_> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_string())
            .collect();
        // A phone runs these itself in its own sandbox, so it must not be told
        // about tools it cannot honour.
        assert_eq!(
            names,
            vec!["read_file", "write_file", "list_dir", "remember", "recall", "grep"]
        );
    }

    #[tokio::test]
    async fn tools_endpoint_rejects_an_unknown_profile() {
        let state = test_state(None);
        let resp = app(state)
            .oneshot(
                Request::get("/etern/tools?profile=tablet")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn tools_endpoint_requires_token() {
        let state = test_state(Some("s3cret"));
        let resp = app(state)
            .oneshot(Request::get("/etern/tools").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // -- /etern/tools/execute ----------------------------------------------

    async fn post_json(app: Router, path: &str, body: Value) -> (StatusCode, Value) {
        let resp = app
            .oneshot(
                Request::post(path)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn execute_writes_then_reads_a_file() {
        let state = test_state(None);
        let (status, body) = post_json(
            app(state),
            "/etern/tools/execute",
            json!({
                "model": "big",
                "turn_id": "t1",
                "calls": [
                    {"id": "c1", "name": "write_file", "arguments": {"path": "inbox/note.txt", "content": "hi there"}},
                    {"id": "c2", "name": "read_file", "arguments": {"path": "inbox/note.txt"}}
                ]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let results = body["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["id"], "c1");
        assert_eq!(results[0]["ok"], true);
        assert_eq!(results[1]["ok"], true);
        assert_eq!(results[1]["content"]["content"], "hi there");
    }

    #[tokio::test]
    async fn execute_scopes_remember_and_recall_to_the_companion() {
        let state = test_state(None);
        // A remember for "aria" lands in that companion's memory file...
        let (status, _) = post_json(
            app(state.clone()),
            "/etern/tools/execute",
            json!({
                "model": "big",
                "turn_id": "t1",
                "companion_id": "aria",
                "calls": [
                    {"id": "c1", "name": "remember", "arguments": {"fact": "likes oolong tea", "category": "user_preference"}}
                ]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let file = state.cfg.tool_root.join("companions").join("aria").join("memory").join("MEMORY.md");
        let text = std::fs::read_to_string(&file).expect("aria memory file exists");
        assert!(text.contains("oolong"), "unexpected memory content: {text}");

        // ...and recall without the companion never sees it.
        let (status, body) = post_json(
            app(state.clone()),
            "/etern/tools/execute",
            json!({
                "calls": [{"id": "c2", "name": "recall", "arguments": {}}]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["results"][0]["ok"], true);
        assert!(
            !body["results"][0]["content"]["facts"].to_string().contains("oolong"),
            "default recall leaked a companion fact: {body}"
        );

        // ...while recall scoped to aria does.
        let (_status, body) = post_json(
            app(state),
            "/etern/tools/execute",
            json!({
                "companion_id": "aria",
                "calls": [{"id": "c3", "name": "recall", "arguments": {}}]
            }),
        )
        .await;
        assert_eq!(body["results"][0]["ok"], true);
        assert!(
            body["results"][0]["content"]["facts"].to_string().contains("oolong"),
            "aria recall missed its own fact: {body}"
        );
    }

    #[tokio::test]
    async fn execute_reports_retryable_validation_error() {
        let state = test_state(None);
        let (status, body) = post_json(
            app(state),
            "/etern/tools/execute",
            json!({"calls": [{"name": "read_file", "arguments": {}}]}),
        )
        .await;
        // HTTP stays 200 so the harness can feed the error back for a retry.
        assert_eq!(status, StatusCode::OK);
        let call = &body["results"][0];
        assert_eq!(call["ok"], false);
        assert_eq!(call["retryable"], true);
        assert_eq!(call["error"]["kind"], "validation");
    }

    #[tokio::test]
    async fn execute_blocks_sandbox_escape() {
        let state = test_state(None);
        let (status, body) = post_json(
            app(state),
            "/etern/tools/execute",
            json!({"calls": [{"name": "read_file", "arguments": {"path": "../../Windows/win.ini"}}]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let call = &body["results"][0];
        assert_eq!(call["ok"], false);
        assert_eq!(call["error"]["kind"], "sandbox");
    }

    #[tokio::test]
    async fn execute_web_search_reports_no_network() {
        let state = test_state(None);
        let (_status, body) = post_json(
            app(state),
            "/etern/tools/execute",
            json!({"calls": [{"name": "web_search", "arguments": {"query": "rust lang"}}]}),
        )
        .await;
        let call = &body["results"][0];
        assert_eq!(call["ok"], true);
        assert_eq!(call["content"]["status"], "no_network");
    }

    #[tokio::test]
    async fn execute_rejects_empty_and_malformed_batches() {
        let state = test_state(None);
        let (status, _) =
            post_json(app(state.clone()), "/etern/tools/execute", json!({"calls": []})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let resp = app(state)
            .oneshot(
                Request::post("/etern/tools/execute")
                    .header("content-type", "application/json")
                    .body(Body::from("not json"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn execute_requires_token() {
        let state = test_state(Some("s3cret"));
        let resp = app(state)
            .oneshot(
                Request::post("/etern/tools/execute")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"calls": [{"name": "read_file", "arguments": {"path": "x"}}]}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn shared_settings_round_trip_through_the_api() {
        let state = test_state(None);
        let want = json!({
            "context_cap": 131072,
            "thinking": "on",
            "effort": "high"
        });
        let response = app(state.clone())
            .oneshot(
                Request::put("/etern/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(want.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app(state)
            .oneshot(Request::get("/etern/settings").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1_000_000)
            .await
            .unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), want);
    }

    #[tokio::test]
    async fn shared_settings_reject_out_of_range_values() {
        let state = test_state(Some("s3cret"));
        let response = app(state)
            .oneshot(
                Request::put("/etern/settings")
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer s3cret")
                    .body(Body::from(json!({"context_cap": 999999}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    // -- external tool servers ----------------------------------------------

    /// Serves a tiny HTTP tool server on an ephemeral port and returns its
    /// base URL plus the join handle to keep it alive.
    async fn spawn_mock_tool_server() -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = Router::new().route(
            "/tools",
            get(|| async {
                Json(json!({"tools": [
                    {"name": "add_numbers", "description": "Adds two numbers.",
                     "parameters": {"type": "object", "properties": {"a": {"type": "number"}, "b": {"type": "number"}}, "required": ["a", "b"]}},
                    {"name": "echo", "description": "Echoes its input.",
                     "parameters": {"type": "object", "properties": {"text": {"type": "string"}}}},
                    {"name": "fail_tool", "description": "Always fails.",
                     "parameters": {"type": "object", "properties": {}}}
                ]}))
            })
            .post(|Json(req): Json<Value>| async move {
                match req["name"].as_str() {
                    Some("add_numbers") => {
                        let a = req["arguments"]["a"].as_i64().unwrap_or(0);
                        let b = req["arguments"]["b"].as_i64().unwrap_or(0);
                        Json(json!({"content": (a + b).to_string()}))
                    }
                    Some("echo") => Json(json!({"content": req["arguments"]["text"]})),
                    _ => Json(json!({"ok": false, "error": "the mock server refused", "retryable": true})),
                }
            }),
        );
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{addr}/tools"), handle)
    }

    async fn put_json(app: Router, path: &str, body: Value) -> (StatusCode, Value) {
        let resp = app
            .oneshot(
                Request::put(path)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn register_mock_server(state: &Arc<AppState>, url: &str) {
        let (status, body) = put_json(
            app(state.clone()),
            "/etern/tool-servers",
            json!({"servers": [{
                "id": "mock",
                "name": "Mock",
                "kind": "http",
                "url": url,
                "enabled": true
            }]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "registration failed: {body}");
        assert_eq!(body["servers"][0]["online"], true, "mock server did not come online: {body}");
        assert_eq!(body["servers"][0]["tools"].as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn external_tools_are_advertised_routed_and_executed() {
        let (url, _server) = spawn_mock_tool_server().await;
        let state = test_state(None);
        register_mock_server(&state, &url).await;

        // The namespaced tool joins the desktop definition set...
        let resp = app(state.clone())
            .oneshot(Request::get("/etern/tools").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let names: Vec<_> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.contains(&"mock_add_numbers".to_string()));
        assert!(names.contains(&"read_file".to_string()));

        // ...and does not join the phone's set.
        let resp = app(state.clone())
            .oneshot(
                Request::get("/etern/tools?profile=edge")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), 1_000_000).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!body
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"].as_str().unwrap().starts_with("mock_")));

        // A mixed batch keeps call order across internal and external lanes.
        let (status, body) = post_json(
            app(state.clone()),
            "/etern/tools/execute",
            json!({"calls": [
                {"name": "mock_echo", "id": "c1", "arguments": {"text": "hello"}},
                {"name": "mock_add_numbers", "id": "c2", "arguments": {"a": 2, "b": 40}},
                {"name": "mock_fail_tool", "id": "c3", "arguments": {}}
            ]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let results = body["results"].as_array().unwrap();
        assert_eq!(results.len(), 3);
        assert_eq!(results[0]["name"], "mock_echo");
        assert_eq!(results[0]["ok"], true);
        assert_eq!(results[0]["content"], "hello");
        assert_eq!(results[1]["id"], "c2");
        assert_eq!(results[1]["content"], "42");
        assert_eq!(results[2]["ok"], false);
        assert_eq!(results[2]["retryable"], true);
        assert!(results[2]["error"].as_str().unwrap().contains("refused"));
    }

    #[tokio::test]
    async fn external_tool_registration_round_trips_through_the_api() {
        let (url, _server) = spawn_mock_tool_server().await;
        let state = test_state(None);
        register_mock_server(&state, &url).await;

        // The registry persisted to the tool root; a fresh copy sees it and
        // re-discovers the tools on refresh.
        let reloaded = ToolServerRegistry::open(&state.cfg.tool_root).unwrap();
        assert_eq!(reloaded.status_list().len(), 1);
        reloaded.refresh("mock").await;
        assert!(reloaded.has_tool("mock_echo"));

        // A malformed entry is rejected before anything is persisted.
        let (status, body) = put_json(
            app(state.clone()),
            "/etern/tool-servers",
            json!({"servers": [{"id": "Bad Id!", "name": "x", "kind": "http", "url": url}]}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"]["message"].is_string());
    }

    #[tokio::test]
    async fn image_settings_are_readable_and_persisted_through_the_api() {
        let state = test_state(None);
        let settings = json!({
            "model_decides": false,
            "steps": 36,
            "cfg_scale": 5.5,
            "appended_text": "<lora:portrait:0.8>",
            "sampler": "DPM++ 2M",
            "scheduler": "karras"
        });
        let response = app(state.clone())
            .oneshot(
                Request::put("/etern/image-settings")
                    .header("content-type", "application/json")
                    .body(Body::from(settings.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app(state)
            .oneshot(Request::get("/etern/image-settings").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1_000_000)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, settings);
    }

    #[tokio::test]
    async fn image_settings_reject_invalid_values_and_require_auth() {
        let state = test_state(Some("s3cret"));
        let unauthorized = app(state.clone())
            .oneshot(
                Request::get("/etern/image-settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let invalid = app(state)
            .oneshot(
                Request::put("/etern/image-settings")
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer s3cret")
                    .body(Body::from(json!({
                        "model_decides": false,
                        "steps": 999,
                        "cfg_scale": 7.0,
                        "appended_text": ""
                    }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    }
}
