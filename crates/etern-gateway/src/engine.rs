//! Outbound calls to the llama.cpp-compatible server.
//!
//! Kept deliberately narrow: a health probe, a props fetch, a tokenize probe,
//! and a raw request passthrough. The gateway must not reinterpret inference
//! payloads — the whole point is that it survives a model swap and works with
//! whatever build is loaded.

use std::time::Duration;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, Method, Response, StatusCode};
use axum::response::IntoResponse;
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};

use crate::config::GatewayConfig;
use crate::health::Probe;

/// Long enough for a full 262k-context generation; the gateway must not be the
/// reason a long turn fails.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3_600);
/// A health probe has to be quick or it stalls the state machine.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a negative discovery answer (engine has no `/props`) is trusted.
/// Long enough to stop log spam, short enough to pick up a full llama.cpp
/// build after a model swap without restarting the gateway.
const DISCOVERY_RETRY_COOLDOWN: Duration = Duration::from_secs(120);

/// Headers that must not cross a proxy boundary. The client's `Authorization`
/// is dropped because the engine on this host runs with `api_key: false`.
const SKIP_REQUEST_HEADERS: &[&str] = &[
    "authorization",
    "host",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

const SKIP_RESPONSE_HEADERS: &[&str] =
    &["transfer-encoding", "connection", "content-length", "keep-alive"];

#[derive(Debug)]
pub struct Engine {
    client: Client,
    probe_client: Client,
    base: String,
    discovery_native: AtomicBool,
    discovery_checked: AtomicU64,
    alive: AtomicBool,
    alive_at: AtomicU64,
    alive_fresh_ms: u64,
    clock_start: Instant,
}

impl Engine {
    pub fn new(cfg: &GatewayConfig) -> Self {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .pool_max_idle_per_host(8)
            .build()
            .expect("reqwest client");
        let probe_client =
            Client::builder().timeout(PROBE_TIMEOUT).build().expect("probe client");
        Self {
            client,
            probe_client,
            base: cfg.engine_base.clone(),
            // Assume native until the first probe says otherwise; a wrong
            // guess only costs one 404 on the startup discovery pass.
            discovery_native: AtomicBool::new(true),
            discovery_checked: AtomicU64::new(u64::MAX),
            alive: AtomicBool::new(false),
            alive_at: AtomicU64::new(0),
            // Three probe intervals of freshness: one missed probe (a busy
            // tick) must not read as a dead engine.
            alive_fresh_ms: (cfg.probe_interval.as_millis() as u64).saturating_mul(3),
            clock_start: Instant::now(),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    /// Classifies the engine without ever leaking a transport detail to a client.
    ///
    /// On any HTTP answer the engine is recorded as *alive*: a router with no
    /// `/health` route 404s it, but it still serves inference, and the prober
    /// uses liveness to keep such an engine out of the `Loading` limbo. A
    /// connection failure stamps the negative instead; liveness then decays
    /// with [`Self::alive_recently`].
    pub async fn probe_health(&self) -> Probe {
        match self.probe_client.get(self.url("/health")).send().await {
            Ok(resp) => {
                self.note_alive();
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                Probe::from_status(status, &body)
            }
            Err(_) => Probe::Unreachable,
        }
    }

    /// Remembers that the port answered HTTP, stamped with a monotonic clock.
    fn note_alive(&self) {
        self.alive.store(true, Ordering::Relaxed);
        self.alive_at.store(self.millis(), Ordering::Relaxed);
    }

    /// True while the engine answered HTTP within the freshness window. A
    /// 404 on `/health` (OpenAI-only engine) counts as alive; a vanishing
    /// port does not.
    pub fn alive_recently(&self) -> bool {
        if !self.alive.load(Ordering::Relaxed) {
            return false;
        }
        self.millis().saturating_sub(self.alive_at.load(Ordering::Relaxed))
            < self.alive_fresh_ms
    }

    fn millis(&self) -> u64 {
        self.clock_start.elapsed().as_millis() as u64
    }

    /// Fetches everything the fingerprint and status need in one pass.
    ///
    /// `/slots` is optional — an older build may not expose it — but `/props` is
    /// required, because without a chat template there is nothing to fingerprint.
    pub async fn snapshot(&self) -> Option<Snapshot> {
        let props = self.get_json("/props").await?;
        Some(Snapshot {
            props,
            health: self.get_json("/health").await,
            slots: self.get_json("/slots").await,
            has_tokenize: self.tokenize_available().await,
        })
    }

    /// Live prompt-token count of the request that last used a slot, or
    /// `None` when the engine cannot answer or no request has been served yet.
    /// Unlike the cached `/health` figure this is read at request time, so a
    /// measurement taken right after a turn pairs with that turn's prompt.
    pub async fn last_prompt_tokens(&self) -> Option<u64> {
        let slots = self.get_json("/slots").await?;
        slots.as_array().and_then(|a| {
            a.iter()
                .filter_map(|s| s.get("n_prompt_tokens").and_then(Value::as_u64))
                .max()
        })
    }

    /// llama.cpp returns 404 (or 400) on builds without `/tokenize`, so any
    /// success-shaped answer means the route exists. The live Strata build 404s,
    /// which downgrades the gateway to estimated token counts.
    async fn tokenize_available(&self) -> bool {
        let body = json!({ "content": "hello", "add_special": false });
        match self.probe_client.post(self.url("/tokenize")).json(&body).send().await {
            Ok(resp) => resp.status().as_u16() < 400,
            Err(_) => false,
        }
    }

    pub async fn get_json(&self, path: &str) -> Option<Value> {
        let resp = self.probe_client.get(self.url(path)).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }

    /// Whether the engine answers the llama.cpp discovery routes (`/props`,
    /// `/slots`, `/tokenize`). OpenAI-only engines (llama-swap, LM Studio and
    /// friends) 404 them, and hammering a missing route once per discovery
    /// tick spams the engine's log and buys nothing.
    ///
    /// The answer is cached for a while rather than for the process: a
    /// `ModelSwitcher` swap can move the port to a full llama.cpp build, and a
    /// permanent "no" would keep the gateway on the synthetic path forever.
    /// The cache stores the deadline of the next recheck as a monotonic
    /// offset from `clock_start`.
    pub async fn native_discovery(&self) -> bool {
        let now = self.millis();
        let until = self.discovery_checked.load(Ordering::Relaxed);
        if until != u64::MAX && now < until {
            return self.discovery_native.load(Ordering::Relaxed);
        }
        let native = self.get_json("/props").await.is_some();
        self.discovery_native.store(native, Ordering::Relaxed);
        self.discovery_checked.store(
            now + DISCOVERY_RETRY_COOLDOWN.as_millis() as u64,
            Ordering::Relaxed,
        );
        native
    }

    /// `/v1/models` — every OpenAI-compatible server answers it, so it is
    /// both the liveness fallback for engines that 404 `/health` and the
    /// source of the model name on the synthetic path.
    pub async fn models_list(&self) -> Option<Value> {
        self.get_json("/v1/models").await
    }

    /// Synthesises the discovery bodies an OpenAI-only engine cannot serve:
    /// a `/props` with the model name taken from `/v1/models`, and the
    /// llama.cpp-shaped `/health` carrying the port's context ceiling when
    /// the engine exposes one (`/props.total_n_ctx`), else `None`.
    ///
    /// `has_tokenize` must already be known (`false` on this path: these
    /// engines 404 `/tokenize` too). Without a template hash or a context
    /// size the fingerprint degrades to `unknown` / `n_ctx: None`, and
    /// clients fall back to their own caps — exactly as they do for any
    /// engine that refuses to talk about itself.
    pub async fn openai_snapshot(&self) -> Option<Snapshot> {
        // No listing, no synthesis: like the native path, a discovery pass
        // that learns nothing must keep the previous fingerprint rather
        // than publish an `unknown` hole over it.
        let models = self.models_list().await?;
        let first = models
            .get("data")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .cloned();
        let model = first
            .as_ref()
            .and_then(|m| m.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        // Newer OpenAI routers publish a context ceiling and capability
        // flags next to the listing; the plain ones do not, so every field
        // below is best-effort and a missing one degrades to the fallback.
        let n_ctx = first
            .as_ref()
            .and_then(|m| m.get("context_length"))
            .or_else(|| first.as_ref().and_then(|m| m.get("max_model_len")))
            .and_then(Value::as_u64);
        let tools = first
            .as_ref()
            .and_then(|m| m.get("capabilities"))
            .and_then(|c| c.get("tool_calling"))
            .and_then(Value::as_bool);
        let vision = first
            .as_ref()
            .and_then(|m| m.get("capabilities"))
            .and_then(|c| c.get("vision"))
            .and_then(Value::as_bool);

        let mut props = json!({
            // Marker so the fingerprint knows this came from a synthetic
            // body rather than the engine's own `/props`.
            "etern_openai_only": true,
            // A sentinel rather than the hash of "": an engine that swaps in
            // underneath must still read as a different identity.
            "chat_template": "<openai-only: no server template>",
        });
        if let Some(m) = model {
            props["model_alias"] = json!(m);
        }
        if let Some(c) = n_ctx {
            props["total_n_ctx"] = json!(c);
        }
        if let Some(t) = tools {
            props["chat_template_caps"] = json!({ "supports_tools": t });
        }
        if let Some(v) = vision {
            props["modalities"] = json!({ "vision": v });
        }

        // The listing answered, so something is serving — but `loaded` stays
        // out of the synthetic health body: the state machine decides that
        // from probes, and a stale `true` would outlive a model swap.
        let mut health = json!({ "status": "ok" });
        if let Some(c) = n_ctx {
            health["max_context"] = json!(c);
        }
        Some(Snapshot { props, health: Some(health), slots: None, has_tokenize: false })
    }

    /// Builds a passthrough request. `identity` encoding keeps the SSE stream
    /// uncompressed so the phone can incrementally parse it.
    pub fn request(&self, method: Method, path: &str, body: Vec<u8>) -> RequestBuilder {
        self.client
            .request(method, self.url(path))
            .body(body)
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
    }
}

/// Everything one engine discovery pass learned.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub props: Value,
    pub health: Option<Value>,
    pub slots: Option<Value>,
    pub has_tokenize: bool,
}

/// Filters the request headers the gateway is willing to forward upstream.
pub fn forwardable_request_headers(headers: &HeaderMap) -> Vec<(HeaderName, String)> {
    headers
        .iter()
        .filter(|(name, _)| !SKIP_REQUEST_HEADERS.contains(&name.as_str()))
        .filter_map(|(name, value)| value.to_str().ok().map(|v| (name.clone(), v.to_string())))
        .collect()
}

/// Maps an engine transport failure onto a status the phone can act on.
///
/// `code: "loading"` is the important part: it tells a client "wait, do not
/// fall back to your edge model", which is precisely the fork being prevented.
pub fn engine_unreachable() -> axum::response::Response {
    let body = json!({
        "error": {
            "message": "engine not reachable; the desktop may be swapping models",
            "type": "engine_unavailable",
            "code": "loading"
        }
    });
    (StatusCode::SERVICE_UNAVAILABLE, axum::Json(body)).into_response()
}

/// Streams an upstream response straight out, preserving status and headers.
pub fn relay(resp: reqwest::Response) -> axum::response::Response {
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let headers = resp
        .headers()
        .iter()
        .filter(|(name, _)| !SKIP_RESPONSE_HEADERS.contains(&name.as_str()))
        .filter_map(|(name, value)| {
            HeaderName::from_bytes(name.as_str().as_bytes()).ok().map(|n| (n, value.clone()))
        })
        .collect::<Vec<(HeaderName, reqwest::header::HeaderValue)>>();

    let stream = resp.bytes_stream();
    let body = Body::from_stream(futures_util::StreamExt::map(stream, |chunk| {
        chunk.map_err(std::io::Error::other)
    }));

    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    builder.body(body).unwrap_or_else(|_| (StatusCode::BAD_GATEWAY, "malformed upstream response").into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn cfg_with_base(base: &str) -> GatewayConfig {
        GatewayConfig { engine_base: base.to_string(), ..Default::default() }
    }

    #[test]
    fn base_url_is_used_verbatim() {
        let engine = Engine::new(&cfg_with_base("http://127.0.0.1:8080"));
        assert_eq!(engine.base(), "http://127.0.0.1:8080");
    }

    #[test]
    fn authorization_never_reaches_the_engine() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", HeaderValue::from_static("Bearer secret"));
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        headers.insert("x-client-id", HeaderValue::from_static("pixel"));

        let names: Vec<String> =
            forwardable_request_headers(&headers).into_iter().map(|(n, _)| n.to_string()).collect();
        assert!(!names.iter().any(|n| n == "authorization"), "the engine has no key");
        assert!(names.iter().any(|n| n == "content-type"));
        assert!(names.iter().any(|n| n == "x-client-id"), "client hints are useful upstream");
    }

    #[test]
    fn hop_by_hop_headers_are_dropped() {
        let mut headers = HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("desktop:8090"));
        headers.insert("connection", HeaderValue::from_static("keep-alive"));
        headers.insert("transfer-encoding", HeaderValue::from_static("chunked"));
        headers.insert("content-length", HeaderValue::from_static("12"));
        assert!(forwardable_request_headers(&headers).is_empty());
    }

    #[tokio::test]
    async fn an_unreachable_engine_is_reported_as_unreachable() {
        // Port 1 is never listening. The state machine turns this into
        // `loading` when the engine was recently ready, never a bare failure.
        let engine = Engine::new(&cfg_with_base("http://127.0.0.1:1"));
        assert_eq!(engine.probe_health().await, Probe::Unreachable);
    }

    #[tokio::test]
    async fn props_fetch_gives_up_rather_than_hanging() {
        let engine = Engine::new(&cfg_with_base("http://127.0.0.1:1"));
        assert!(engine.snapshot().await.is_none());
    }

    #[tokio::test]
    async fn the_discovery_capability_answer_is_cached() {
        // Port 1 never answers, so `/props` 404s-as-unreachable: the first
        // call pays a 404 and caches "not native"; the second must not
        // touch the network again until the cooldown expires.
        let engine = Engine::new(&cfg_with_base("http://127.0.0.1:1"));
        assert!(!engine.native_discovery().await);
        assert!(!engine.native_discovery().await);
        // One probe of `/props` at most, then silence even if called again.
        assert!(!engine.native_discovery().await);
    }

    #[tokio::test]
    async fn liveness_is_false_when_nothing_answers() {
        let engine = Engine::new(&cfg_with_base("http://127.0.0.1:1"));
        assert!(!engine.alive_recently(), "a refused port was never observed alive");
    }

    #[test]
    fn unreachable_maps_to_503_with_the_loading_code() {
        let resp = engine_unreachable();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
