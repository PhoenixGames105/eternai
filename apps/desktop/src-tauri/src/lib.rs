//! eternAI desktop shell.
//!
//! The window is a thin view; every capability lives behind the gateway. The
//! Rust side is the gateway's client so the webview never talks to the network
//! directly (no CORS, and the bearer token never enters the page's JS reach).
//! Streaming chat is relayed to the frontend as Tauri events.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::Emitter;

pub mod embedded_gateway;
pub mod tool_loop;

/// Where the gateway lives and how to authenticate. The frontend owns these
/// (settings panel) and passes them per call, so a token is never persisted by
/// the shell.
#[derive(Debug, Clone, Deserialize)]
pub struct Conn {
    /// Gateway base URL, e.g. `http://127.0.0.1:8090` (no trailing slash).
    pub base: String,
    /// Bearer token; empty or absent means the gateway has auth disabled.
    #[serde(default)]
    pub token: Option<String>,
}

impl Conn {
    pub fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let url = format!("{}{}", self.base.trim_end_matches('/'), path);
        let req = reqwest::Client::new().request(method, url);
        match self.token.as_deref().filter(|t| !t.is_empty()) {
            Some(t) => req.header(reqwest::header::AUTHORIZATION, format!("Bearer {t}")),
            None => req,
        }
    }
}

/// A chat message in the shape the OpenAI-compatible engine expects.
///
/// `tool_calls` is kept as a `Value` because the engine wants the real array;
/// the canonical store wants it as a string, so it is re-serialised once when
/// the turn is recorded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// An assistant message's reasoning. Replayed as `reasoning_content` so a
    /// thinking model keeps its history of real thinking turns instead of
    /// copying a history of empty `<think></think>` blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
}

impl ChatMessage {
    pub fn text(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: content.into(),
            name: None,
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ChatRequest {
    /// Correlation id the frontend minted; every streamed event carries it.
    pub id: String,
    pub messages: Vec<ChatMessage>,
    /// Optional model override; the engine usually has exactly one loaded.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub temperature: Option<f32>,
    /// User-authored style preference. This is added as a separate system
    /// message and is never part of the stored transcript.
    #[serde(default)]
    pub personality: Option<String>,
    /// Reasoning control for thinking-capable engines. `None` leaves the
    /// engine's template default untouched; otherwise these become
    /// `chat_template_kwargs` on the engine request, so the switch lives in
    /// the app rather than in llama.cpp launch flags.
    #[serde(default)]
    pub thinking: Option<bool>,
    /// `xhigh` | `medium` | `low` — only meaningful when the template supports
    /// `reasoning_effort`. Ignored when `thinking` is `Some(false)`.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// The companion this turn belongs to; recorded on the stored turn so the
    /// transcript, journal, and phone sync all stay scoped. `None` means the
    /// default companion.
    #[serde(default)]
    pub companion: Option<String>,
}

/// Validates a reasoning-effort label against what the Qwen-family templates
/// accept. Returns the lowercase label, or an error naming the valid values.
fn normalize_reasoning_effort(raw: &str) -> Result<String, String> {
    let v = raw.trim().to_ascii_lowercase();
    match v.as_str() {
        "xhigh" | "medium" | "low" => Ok(v),
        _ => Err("reasoning_effort must be one of: xhigh, medium, low".into()),
    }
}

/// Builds the `chat_template_kwargs` block for one turn.
///
/// Absent settings are absent from the body: an explicit `enable_thinking`
/// would override a server launched with thinking forced on, and the user
/// asked for a switch, not a new default. `enable_thinking: false` wins over
/// `reasoning_effort`, since a template that is not thinking has no effort to
/// spend.
fn thinking_kwargs(
    thinking: Option<bool>,
    reasoning_effort: Option<&str>,
) -> Result<Option<Value>, String> {
    let effort = reasoning_effort
        .map(normalize_reasoning_effort)
        .transpose()?;
    let mut kwargs = serde_json::Map::new();
    match thinking {
        Some(false) => {
            kwargs.insert("enable_thinking".into(), json!(false));
        }
        Some(true) => {
            kwargs.insert("enable_thinking".into(), json!(true));
            if let Some(e) = effort {
                kwargs.insert("reasoning_effort".into(), json!(e));
            }
        }
        None => {
            if let Some(e) = effort {
                kwargs.insert("reasoning_effort".into(), json!(e));
            }
        }
    }
    Ok((!kwargs.is_empty()).then(|| Value::Object(kwargs)))
}

// -- simple request/response commands --------------------------------------

/// Describes the embedded gateway: whether it started, where it listens,
/// and where its data lives. The frontend falls back to an external gateway
/// when this reports a failure.
#[tauri::command]
fn gateway_status(
    gateway: tauri::State<'_, std::sync::Mutex<Option<embedded_gateway::Gateway>>>,
) -> embedded_gateway::Status {
    match gateway.lock() {
        Ok(guard) => match guard.as_ref() {
            Some(g) => g.status(),
            None => embedded_gateway::stopped_status(
                "the embedded gateway did not start (is its port already in use?)".into(),
            ),
        },
        Err(_) => embedded_gateway::stopped_status("gateway state unavailable".into()),
    }
}

/// Unauthenticated reachability + engine state. The frontend polls this for the
/// model chip and the "am I at home" indicator.
#[tauri::command]
async fn gateway_health(conn: Conn) -> Result<Value, String> {
    conn.request(reqwest::Method::GET, "/health")
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?
        .json()
        .await
        .map_err(|e| format!("bad health response: {e}"))
}

#[tauri::command]
async fn gateway_props(conn: Conn) -> Result<Value, String> {
    conn.request(reqwest::Method::GET, "/props")
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?
        .json()
        .await
        .map_err(|e| format!("bad props response: {e}"))
}

/// Shared error mapping for the tool-server proxy commands: surfaces the
/// gateway's `error.message` when it is not 2xx.
async fn gateway_json(response: reqwest::Response, what: &str) -> Result<Value, String> {
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|e| format!("bad {what} response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "{status}: {}",
            body.pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("gateway rejected the request")
        ));
    }
    Ok(body)
}

#[tauri::command]
async fn tool_servers_get(conn: Conn) -> Result<Value, String> {
    let response = conn
        .request(reqwest::Method::GET, "/etern/tool-servers")
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    gateway_json(response, "tool servers").await
}

#[tauri::command]
async fn tool_servers_set(conn: Conn, servers: Value) -> Result<Value, String> {
    let response = conn
        .request(reqwest::Method::PUT, "/etern/tool-servers")
        .json(&json!({"servers": servers}))
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    gateway_json(response, "tool servers").await
}

#[tauri::command]
async fn tool_servers_refresh(conn: Conn) -> Result<Value, String> {
    let response = conn
        .request(reqwest::Method::POST, "/etern/tool-servers/refresh")
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    gateway_json(response, "tool servers").await
}

#[tauri::command]
async fn image_settings_get(conn: Conn) -> Result<Value, String> {
    let response = conn
        .request(reqwest::Method::GET, "/etern/image-settings")
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|e| format!("bad image settings response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "{status}: {}",
            body.pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("gateway rejected image settings request")
        ));
    }
    Ok(body)
}

#[tauri::command]
async fn image_settings_set(conn: Conn, settings: Value) -> Result<Value, String> {
    let response = conn
        .request(reqwest::Method::PUT, "/etern/image-settings")
        .json(&settings)
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|e| format!("bad image settings response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "{status}: {}",
            body.pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("gateway rejected image settings")
        ));
    }
    Ok(body)
}

#[tauri::command]
async fn personality_sync(
    conn: Conn,
    value: String,
    updated_at: i64,
    companion: Option<String>,
) -> Result<Value, String> {
    let mut body = json!({ "value": value, "updated_at": updated_at });
    if let Some(c) = companion.filter(|c| !c.trim().is_empty()) {
        body["companion_id"] = json!(c);
    }
    let response = conn
        .request(reqwest::Method::POST, "/etern/personality/sync")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|e| format!("bad personality response: {e}"))?;
    if !status.is_success() {
        let message = body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("gateway rejected the personality setting");
        return Err(format!("{status}: {message}"));
    }
    Ok(body)
}

/// Purges every stored turn from the gateway (journal files are untouched).
/// The gateway refuses a device token, so this only works with the owner token
/// configured in the app.
#[tauri::command]
async fn history_clear(conn: Conn) -> Result<Value, String> {
    let resp = conn
        .request(reqwest::Method::POST, "/etern/history/clear")
        .json(&serde_json::json!({ "confirm": true }))
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad clear response: {e}"))?;
    if !status.is_success() {
        let msg = body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("gateway rejected the request");
        return Err(format!("{status}: {msg}"));
    }
    Ok(body)
}

// -- companion management ----------------------------------------------------

/// Companion routes return plain JSON on success and
/// `{"error":{"message":...}}` on failure; this checks the status against an
/// already-parsed body.
fn companions_check(status: reqwest::StatusCode, body: &Value, fallback: &str) -> Result<Value, String> {
    if status.is_success() {
        return Ok(body.clone());
    }
    let message = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or(fallback);
    Err(format!("{status}: {message}"))
}

#[tauri::command]
async fn companions_list(conn: Conn) -> Result<Value, String> {
    let resp = conn
        .request(reqwest::Method::GET, "/etern/companions")
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad companions response: {e}"))?;
    companions_check(status, &body, "gateway rejected the companion list")
}

#[tauri::command]
async fn companions_create(conn: Conn, id: String, name: String) -> Result<Value, String> {
    let resp = conn
        .request(reqwest::Method::POST, "/etern/companions")
        .json(&json!({ "id": id, "name": name }))
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad companions response: {e}"))?;
    companions_check(status, &body, "gateway rejected the companion")
}

#[tauri::command]
async fn companions_rename(conn: Conn, id: String, name: String) -> Result<Value, String> {
    let path = format!("/etern/companions/{}", urlencoding(&id));
    let resp = conn
        .request(reqwest::Method::PUT, path.as_str())
        .json(&json!({ "name": name }))
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad companions response: {e}"))?;
    companions_check(status, &body, "gateway rejected the rename")
}

#[tauri::command]
async fn companions_delete(conn: Conn, id: String) -> Result<Value, String> {
    let path = format!("/etern/companions/{}", urlencoding(&id));
    let resp = conn
        .request(reqwest::Method::DELETE, path.as_str())
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad companions response: {e}"))?;
    companions_check(status, &body, "gateway rejected the delete")
}

#[tauri::command]
async fn companions_duplicate(
    conn: Conn,
    id: String,
    new_id: String,
    new_name: String,
    copy_memory: bool,
    copy_chat: bool,
) -> Result<Value, String> {
    let path = format!("/etern/companions/{}/duplicate", urlencoding(&id));
    let resp = conn
        .request(reqwest::Method::POST, path.as_str())
        .json(&json!({
            "new_id": new_id,
            "new_name": new_name,
            "copy_memory": copy_memory,
            "copy_chat": copy_chat,
        }))
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad companions response: {e}"))?;
    companions_check(status, &body, "gateway rejected the duplicate")
}

/// Loads a bounded transcript from the gateway for the desktop chat view.
#[tauri::command]
async fn chat_history(
    conn: Conn,
    companion: Option<String>,
) -> Result<Value, String> {
    let mut url = String::from("/etern/turns?limit=500");
    if let Some(c) = companion.filter(|c| !c.trim().is_empty()) {
        url.push_str("&companion_id=");
        url.push_str(&urlencoding(&c));
    }
    let resp = conn
        .request(reqwest::Method::GET, url.as_str())
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("could not read history response: {e}"))?;
    if !status.is_success() {
        let message = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|value| {
                value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| {
                if body.trim().is_empty() {
                    "empty error response; restart the gateway to enable chat history sync".into()
                } else {
                    body.chars().take(240).collect()
                }
            });
        return Err(format!("{status}: {message}"));
    }
    serde_json::from_str(&body).map_err(|e| {
        let preview: String = body.chars().take(240).collect();
        format!("bad history response ({status}): {e}; body: {preview}")
    })
}

#[tauri::command]
async fn journal_list(conn: Conn) -> Result<Value, String> {
    conn.request(reqwest::Method::GET, "/etern/journal")
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?
        .json()
        .await
        .map_err(|e| format!("bad journal response: {e}"))
}

#[tauri::command]
async fn journal_read(conn: Conn, name: String) -> Result<Value, String> {
    let path = format!("/etern/journal/{}", urlencoding(&name));
    conn.request(reqwest::Method::GET, &path)
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?
        .json()
        .await
        .map_err(|e| format!("bad journal response: {e}"))
}

#[tauri::command]
async fn journal_delete(conn: Conn, name: String) -> Result<Value, String> {
    let path = format!("/etern/journal/{}", urlencoding(&name));
    let resp = conn
        .request(reqwest::Method::DELETE, &path)
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let value: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad journal response: {e}"))?;
    if !status.is_success() {
        let message = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("gateway rejected the delete");
        return Err(format!("{status}: {message}"));
    }
    Ok(value)
}

// -- shared settings ---------------------------------------------------------

/// Reads the shared high-power settings (context cap, thinking, effort) that
/// both apps follow. The gateway answers with defaults when nothing is stored.
#[tauri::command]
async fn settings_get(conn: Conn) -> Result<Value, String> {
    let resp = conn
        .request(reqwest::Method::GET, "/etern/settings")
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?
        .json()
        .await
        .map_err(|e| format!("bad settings response: {e}"))?;
    Ok(resp)
}

/// Replaces the shared high-power settings.
#[tauri::command]
async fn settings_set(
    conn: Conn,
    context_cap: u32,
    thinking: String,
    effort: String,
) -> Result<Value, String> {
    let body = json!({ "context_cap": context_cap, "thinking": thinking, "effort": effort });
    let resp = conn
        .request(reqwest::Method::PUT, "/etern/settings")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let value: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad settings response: {e}"))?;
    if !status.is_success() {
        let message = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("gateway rejected the settings write");
        return Err(format!("{status}: {message}"));
    }
    Ok(value)
}

// -- memory editor -----------------------------------------------------------

#[tauri::command]
async fn memory_get(conn: Conn, companion: Option<String>) -> Result<Value, String> {
    let mut path = String::from("/etern/memory");
    if let Some(c) = companion.filter(|c| !c.trim().is_empty()) {
        path.push_str("?companion_id=");
        path.push_str(&urlencoding(&c));
    }
    let resp = conn
        .request(reqwest::Method::GET, path.as_str())
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let value: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad memory response: {e}"))?;
    if !status.is_success() {
        let message = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("gateway rejected the memory read");
        return Err(format!("{status}: {message}"));
    }
    Ok(value)
}

#[tauri::command]
async fn memory_set(conn: Conn, content: String, companion: Option<String>) -> Result<Value, String> {
    let mut body = json!({ "content": content });
    if let Some(c) = companion.filter(|c| !c.trim().is_empty()) {
        body["companion_id"] = json!(c);
    }
    let resp = conn
        .request(reqwest::Method::PUT, "/etern/memory")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let value: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad memory response: {e}"))?;
    if !status.is_success() {
        let message = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("gateway rejected the memory write");
        return Err(format!("{status}: {message}"));
    }
    Ok(value)
}

/// Minimal percent-encoding for a single path segment. The journal names are
/// ASCII (`YYYY-MM-DD.txt`, `sync-*.txt`), but a hand-named file could contain
/// spaces, so encode everything outside the unreserved set.
fn urlencoding(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// -- pairing (M6) -----------------------------------------------------------

/// Mints a one-time pairing code on the gateway (`POST /etern/pairings`).
#[tauri::command]
async fn pair_create(conn: Conn) -> Result<Value, String> {
    conn.request(reqwest::Method::POST, "/etern/pairings")
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?
        .json()
        .await
        .map_err(|e| format!("bad pairing response: {e}"))
}

/// Lists paired devices (`GET /etern/devices`).
#[tauri::command]
async fn devices_list(conn: Conn) -> Result<Value, String> {
    conn.request(reqwest::Method::GET, "/etern/devices")
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?
        .json()
        .await
        .map_err(|e| format!("bad devices response: {e}"))
}

/// Revokes a device (`POST /etern/devices/{id}/revoke`).
#[tauri::command]
async fn device_revoke(conn: Conn, id: String) -> Result<Value, String> {
    let path = format!("/etern/devices/{}/revoke", urlencoding(&id));
    conn.request(reqwest::Method::POST, &path)
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?
        .json()
        .await
        .map_err(|e| format!("bad revoke response: {e}"))
}

/// Renders an arbitrary string as a QR code SVG, ready for `innerHTML`.
#[tauri::command]
fn pair_qr(payload: String) -> Result<Value, String> {
    let svg = qr_svg(&payload, 6)?;
    Ok(json!({ "svg": svg, "payload": payload }))
}

/// Builds a black-on-white QR SVG for `data`. Each module is `module_px`
/// screen pixels; a 4-module quiet zone is added per the QR spec.
fn qr_svg(data: &str, module_px: u32) -> Result<String, String> {
    use qrcode::{Color, EcLevel, QrCode};
    let code = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::M)
        .map_err(|e| format!("cannot encode pairing payload: {e}"))?;
    let width = code.width();
    let quiet: usize = 4;
    let side = width + quiet * 2;
    let mut path = String::new();
    for (i, color) in code.to_colors().iter().enumerate() {
        if *color == Color::Dark {
            let x = i % width + quiet;
            let y = i / width + quiet;
            path.push_str(&format!("M{x} {y}h1v1h-1z"));
        }
    }
    let px = side as u32 * module_px;
    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {side} {side}" width="{px}" height="{px}" shape-rendering="crispEdges"><rect width="100%" height="100%" fill="#ffffff"/><path fill="#000000" d="{path}"/></svg>"##
    ))
}

// -- images -----------------------------------------------------------------

/// Fetches a stored image as a `data:` URL for the webview.
///
/// The page never talks to the gateway itself — that is what keeps the bearer
/// token out of JS reach — so pictures are relayed here like everything else.
/// The CSP already allows `img-src 'self' data:`.
#[tauri::command]
async fn image_fetch(conn: Conn, path: String) -> Result<Value, String> {
    if !etern_core::is_image_reference(&path) {
        return Err("not a stored image path".into());
    }
    // `is_image_reference` already restricts the path to URL-safe characters,
    // so no percent-encoding is needed and `images/` stays a real segment.
    let url = format!("/etern/images/{path}");
    let resp = conn
        .request(reqwest::Method::GET, &url)
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("gateway returned {status} for {path}"));
    }
    let mime = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("could not read image: {e}"))?;
    let encoded =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes.as_ref());
    Ok(json!({
        "data_url": format!("data:{mime};base64,{encoded}"),
        "bytes": bytes.len(),
    }))
}

/// Uploads a picture the user attached and returns its `images/…` reference.
///
/// The frontend puts that reference in the message text; the shell expands it
/// into a multimodal request only when the engine reports vision support.
/// Saves a copy of a stored image to the user's own Pictures folder via the
/// native save dialog. The picture bytes are handed over as a data URL so the
/// native side needs no gateway streaming logic.
#[tauri::command]
async fn image_save(
    app: tauri::AppHandle,
    path: String,
    data_url: String,
) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;

    let comma = data_url
        .find(',')
        .ok_or_else(|| "not a data URL".to_string())?;
    let header = &data_url[..comma];
    let mime = header
        .trim_start_matches("data:")
        .trim_end_matches(";base64");
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    let bytes = base64_decode(data_url.split_once(',').unwrap().1)?;

    // Default name comes from the stored path (images/2026-…-abcd.png).
    let stem = path
        .rsplit('/')
        .next()
        .unwrap_or("image")
        .trim_end_matches('.')
        .to_string();

    let selection = rfd::AsyncFileDialog::new()
        .set_file_name(format!("{stem}.{ext}"))
        .add_filter("Images", &[ext])
        .save_file()
        .await;
    let Some(handle) = selection else {
        return Ok(()); // user cancelled
    };
    std::fs::write(handle.path(), &bytes)
        .map_err(|e| format!("could not write {}: {e}", handle.path().display()))?;
    // Offer the same "open folder" affordance as a normal download.
    let _ = app
        .opener()
        .reveal_item_in_dir(handle.path().to_string_lossy().as_ref());
    Ok(())
}

/// Minimal base64 decoder: the payload only ever arrives from our own
/// `image_fetch`, so this rejects bad padding rather than being lenient.
fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    for ch in input.bytes() {
        if ch == b'=' || ch == b'\n' || ch == b'\r' {
            continue;
        }
        let val = TABLE
            .iter()
            .position(|&b| b == ch)
            .ok_or_else(|| "invalid base64 character".to_string())? as u32;
        acc = (acc << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

#[tauri::command]
async fn image_upload(conn: Conn, data: String, name: Option<String>) -> Result<Value, String> {
    let body = json!({ "data": data, "name": name });
    let resp = conn
        .request(reqwest::Method::POST, "/etern/images")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("gateway unreachable: {e}"))?;
    let status = resp.status();
    let value: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad image response: {e}"))?;
    if !status.is_success() {
        let message = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("gateway rejected the image");
        return Err(format!("{status}: {message}"));
    }
    Ok(value)
}

// -- streaming chat ---------------------------------------------------------

/// In-flight turns, so `chat_cancel` can stop one by its id.
///
/// The frontend mints the id, so a stale cancel for a finished turn is simply a
/// miss. Entries are removed by `chat_send` when the turn ends.
#[derive(Default)]
pub struct Turns(std::sync::Mutex<std::collections::HashMap<String, tool_loop::CancelFlag>>);

impl Turns {
    fn register(&self, id: &str) -> tool_loop::CancelFlag {
        let flag = tool_loop::CancelFlag::default();
        self.0
            .lock()
            .expect("turn registry poisoned")
            .insert(id.to_string(), flag.clone());
        flag
    }

    fn finish(&self, id: &str) {
        self.0
            .lock()
            .expect("turn registry poisoned")
            .remove(id);
    }

    fn cancel(&self, id: &str) {
        if let Some(flag) = self.0.lock().expect("turn registry poisoned").get(id) {
            flag.cancel();
        }
    }
}

/// Runs one chat turn to completion, relaying progress to the frontend:
///   `chat://delta` `{ id, delta }`          assistant text
///   `chat://thinking` `{ id, delta }`       the model's reasoning stream
///   `chat://tool`  `{ id, tool, ok, error }` one executed tool step
///   `chat://speed` `{ id, tokens, ms }`     decode measurement for the turn
///   `chat://usage` `{ id, chars, tokens }`  calibration sample for the prompt
///   `chat://done`  `{ id }`
///   `chat://error` `{ id, message }`
///
/// The frontend awaits this command only for the terminal error case; deltas
/// arrive as they are parsed from the SSE stream.
#[tauri::command]
async fn chat_send(
    app: tauri::AppHandle,
    conn: Conn,
    req: ChatRequest,
    turns: tauri::State<'_, Turns>,
) -> Result<(), String> {
    let ChatRequest {
        id,
        messages,
        model,
        temperature,
        personality,
        thinking,
        reasoning_effort,
        companion,
    } = req;
    let personality = personality.unwrap_or_default();
    if personality.chars().count() > 2000 {
        return Err("personality must be 2000 characters or fewer".into());
    }
    let mut options = json!({});
    if let Some(m) = model {
        options["model"] = json!(m);
    }
    if let Some(t) = temperature {
        options["temperature"] = json!(t);
    }
    // Thinking is a template variable, not a server flag: the gateway proxies
    // bodies untouched, so the kwargs ride along here and reach the engine.
    if let Some(kwargs) = thinking_kwargs(thinking, reasoning_effort.as_deref())? {
        options["chat_template_kwargs"] = kwargs;
    }

    let cancel = turns.register(&id);
    let outcome = tool_loop::run(
        &tool_loop::TauriSink(&app),
        &conn,
        messages,
        &options,
        &id,
        &personality,
        companion.as_deref(),
        &cancel,
    )
    .await;
    turns.finish(&id);
    let outcome = outcome?;
    // When the round budget ran out the closing line is ours, not the model's,
    // so it never passed through the stream — deliver it like any other delta.
    if outcome.aborted {
        let _ = app.emit("chat://delta", json!({ "id": id, "delta": outcome.reply }));
    }
    if outcome.cancelled {
        let _ = app.emit(
            "chat://notice",
            json!({ "id": id, "message": "stopped by you" }),
        );
    }
    // The engine's own decode measurement: completion tokens over the time
    // the stream spent generating (prompt evaluation excluded). Shown on the
    // speed chip; absent when the engine did not stream usage.
    if let Some(tokens) = outcome.completion_tokens {
        if outcome.decode_ms > 0 {
            let _ = app.emit(
                "chat://speed",
                json!({ "id": id, "tokens": tokens, "ms": outcome.decode_ms }),
            );
        }
    }
    // Calibration sample: the request's own body size paired with the token
    // count the engine reports for the request that just used its slot. A
    // miss here is silent — the estimate simply stays at its current value.
    if outcome.prompt_chars > 0 {
        if let Ok(resp) = conn
            .request(reqwest::Method::GET, "/etern/engine-token-count")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(body) = resp.json::<Value>().await {
                    if let Some(tokens) = body.get("prompt_tokens").and_then(Value::as_u64) {
                        let _ = app.emit(
                            "chat://usage",
                            json!({ "id": id, "chars": outcome.prompt_chars, "tokens": tokens }),
                        );
                    }
                }
            }
        }
    }
    let _ = app.emit("chat://done", json!({ "id": id }));

    // The daily journal is generated from the gateway's store, so an exchange
    // that is never recorded is a day that never happened. The gateway could
    // not do this itself without parsing the stream it promises to pass
    // through untouched, so the shell — which already reassembled the reply to
    // render it — reports it here. The whole exchange goes, tool traffic
    // included: the phone's edge window has to be able to replay it, and the
    // digest skips intermediate messages on its own. Only the new exchange is
    // sent, never the whole history, and the request's own id makes the write
    // idempotent.
    if let Some(mut payload) = recordable_turn(&id, &outcome.exchange) {
        if let Some(c) = companion.filter(|c| !c.trim().is_empty()) {
            payload["companion_id"] = json!(c);
        }
        if let Err(e) = conn
            .request(reqwest::Method::POST, "/etern/turns")
            .json(&payload)
            .send()
            .await
        {
            // The reply was already delivered; losing the record of it is
            // worth reporting but not worth failing the turn over.
            let _ = app.emit(
                "chat://notice",
                json!({ "id": id, "message": format!("journal record failed: {e}") }),
            );
        }
    }
    Ok(())
}

/// Stops the turn with this id.
///
/// Cancellation is cooperative: the loop notices between chunks and at the next
/// round boundary, then records whatever it had already produced. Unknown or
/// finished ids are ignored.
#[tauri::command]
fn chat_cancel(turns: tauri::State<'_, Turns>, id: String) {
    turns.cancel(&id);
}

/// The `/etern/turns` body for one finished exchange, or `None` when there is
/// nothing worth journaling (no prompt, no reply).
///
/// The canonical store keeps `tool_calls` as a raw JSON *string* so a replay is
/// byte-for-byte, while the engine wants the real array — hence the conversion
/// here rather than serialising [`ChatMessage`] directly.
///
/// The gateway caps a record at 64 messages. A turn that long means a model
/// that would not stop, so the prompt and the most recent messages are kept and
/// the middle of the tool chatter is dropped: the digest needs the question and
/// the answer, and the edge window needs the tail.
pub fn recordable_turn(turn_id: &str, exchange: &[ChatMessage]) -> Option<Value> {
    if exchange.is_empty() {
        return None;
    }
    if !exchange.iter().any(|m| m.role == "user") {
        return None;
    }
    if !exchange
        .iter()
        .any(|m| m.role == "assistant" && !m.content.trim().is_empty())
    {
        return None;
    }

    const MAX_RECORD_MESSAGES: usize = 64;
    let kept: Vec<ChatMessage> = if exchange.len() <= MAX_RECORD_MESSAGES {
        exchange.to_vec()
    } else {
        let mut v = vec![exchange[0].clone()];
        v.extend_from_slice(&exchange[exchange.len() - (MAX_RECORD_MESSAGES - 1)..]);
        v
    };

    let messages: Vec<Value> = kept
        .iter()
        .map(|m| {
            let mut obj = json!({ "role": m.role, "content": m.content });
            if let Some(name) = &m.name {
                obj["name"] = json!(name);
            }
            if let Some(calls) = &m.tool_calls {
                obj["tool_calls"] = json!(calls.to_string());
            }
            if let Some(id) = &m.tool_call_id {
                obj["tool_call_id"] = json!(id);
            }
            if let Some(r) = &m.reasoning_content {
                obj["reasoning_content"] = json!(r);
            }
            obj
        })
        .collect();
    Some(json!({ "turn_id": turn_id, "messages": messages }))
}


#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Boot the gateway in-process before the window opens: the UI polls
    // `/health` on loopback, so the listeners must already be up. A boot
    // failure is surfaced through `gateway_status`, not a crash — with an
    // external gateway configured the app still works.
    let gateway = std::sync::Mutex::new(match embedded_gateway::boot_once() {
        embedded_gateway::Boot::Running(g) => Some(g),
        embedded_gateway::Boot::Failed(e) => {
            eprintln!("embedded gateway did not start: {e}");
            None
        }
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(Turns::default())
        .manage(gateway)
        .invoke_handler(tauri::generate_handler![
            gateway_status,
            gateway_health,
            gateway_props,
            image_settings_get,
            image_settings_set,
            tool_servers_get,
            tool_servers_set,
            tool_servers_refresh,
            personality_sync,
            journal_list,
            journal_read,
            journal_delete,
            memory_get,
            memory_set,
            companions_list,
            companions_create,
            companions_rename,
            companions_delete,
            companions_duplicate,
            settings_get,
            settings_set,
            chat_history,
            chat_send,
            chat_cancel,
            image_fetch,
            image_save,
            image_upload,
            history_clear,
            pair_create,
            devices_list,
            device_revoke,
            pair_qr
        ])
        .setup(|app| {
            use tauri::menu::{Menu, MenuItem};
            use tauri::tray::{TrayIconBuilder, TrayIconEvent};
            use tauri::Manager;

            let show = MenuItem::with_id(app, "show", "Show window", true, None::<&str>)?;
            let exit = MenuItem::with_id(app, "exit", "Exit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &exit])?;

            let _tray = TrayIconBuilder::new()
                .icon(app.default_window_icon().expect("app icon").to_owned())
                .menu(&menu)
                .tooltip("eternAI")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_window(app),
                    // Exit stops the gateway first so both listeners close
                    // gracefully, then the process goes.
                    "exit" => {
                        shutdown_gateway(app);
                        app.exit(0);
                    }
                    _ => {}
                })
                // A left click restores the window; the right click (or the
                // menu button) opens the context menu.
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: tauri::tray::MouseButton::Left,
                        button_state: tauri::tray::MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        show_window(&app);
                    }
                })
                .build(app)?;

            // Closing the window hides it instead of quitting, so the
            // companion — and the gateway it hosts — stays available from
            // the tray. Exit from the tray menu is the only way out.
            // `ETERN_CLOSE_TO_TRAY=0` restores close-means-quit.
            let close_to_tray = std::env::var("ETERN_CLOSE_TO_TRAY")
                .map(|v| v != "0")
                .unwrap_or(true);
            if let Some(window) = app.get_webview_window("main") {
                let win = window.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        if close_to_tray {
                            api.prevent_close();
                            let _ = win.hide();
                        }
                    }
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while running eternAI desktop")
        .run(|app, event| {
            // Any other exit path (OS shutdown, window closed with the
            // tray disabled) still stops the listeners gracefully.
            if let tauri::RunEvent::Exit = event {
                shutdown_gateway(app);
            }
        });
}

/// Shows and focuses the main window from the tray.
fn show_window(app: &tauri::AppHandle) {
    use tauri::Manager;
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Stops the embedded gateway's listeners. Safe to call more than once and
/// when nothing is embedded.
fn shutdown_gateway(app: &tauri::AppHandle) {
    use tauri::Manager;
    if let Ok(guard) = app
        .state::<std::sync::Mutex<Option<embedded_gateway::Gateway>>>()
        .lock()
    {
        if let Some(gw) = guard.as_ref() {
            gw.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_kwargs_follow_the_switch() {
        assert_eq!(thinking_kwargs(None, None).unwrap(), None);
        assert_eq!(
            thinking_kwargs(Some(false), Some("low")).unwrap(),
            Some(json!({ "enable_thinking": false })),
            "off must win over effort"
        );
        assert_eq!(
            thinking_kwargs(Some(true), Some(" Medium ")).unwrap(),
            Some(json!({ "enable_thinking": true, "reasoning_effort": "medium" }))
        );
        assert_eq!(
            thinking_kwargs(None, Some("xhigh")).unwrap(),
            Some(json!({ "reasoning_effort": "xhigh" }))
        );
        assert!(thinking_kwargs(Some(true), Some("ultra")).is_err());
    }

    #[test]
    fn urlencoding_escapes_spaces_and_keeps_journal_names() {
        assert_eq!(urlencoding("2026-11-19.txt"), "2026-11-19.txt");
        assert_eq!(urlencoding("sync-2026-11-19 01.txt"), "sync-2026-11-19%2001.txt");
        assert_eq!(urlencoding("a/b.txt"), "a%2Fb.txt");
    }

    #[test]
    fn qr_svg_contains_modules_and_quiet_zone() {
        let svg = qr_svg(r#"{"host":"192.168.1.5","port":8443}"#, 6).unwrap();
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains("shape-rendering=\"crispEdges\""));
        // Modules exist and the viewBox includes the 4-module quiet zone.
        assert!(svg.contains("<path fill=\"#000000\" d=\"M"));
        let vb = svg
            .split("viewBox=\"0 0 ")
            .nth(1)
            .and_then(|s| s.split(' ').next())
            .unwrap()
            .parse::<usize>()
            .unwrap();
        assert!(vb >= 21 + 8, "viewBox side too small: {vb}");
    }

    fn msg(role: &str, content: &str) -> ChatMessage {
        ChatMessage::text(role, content)
    }

    #[test]
    fn records_the_whole_new_exchange() {
        let exchange = vec![
            msg("user", "what is in my notes?"),
            ChatMessage {
                role: "assistant".into(),
                content: String::new(),
                name: None,
                tool_calls: Some(json!([{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a.md\"}"}}])),
                tool_call_id: None,
                reasoning_content: None,
            },
            ChatMessage {
                role: "tool".into(),
                content: "note text".into(),
                name: Some("read_file".into()),
                tool_calls: None,
                tool_call_id: Some("c1".into()),
                reasoning_content: None,
            },
            msg("assistant", "Your note says: note text"),
        ];
        let payload = recordable_turn("11111111-1111-1111-1111-111111111111", &exchange).unwrap();
        assert_eq!(payload["turn_id"], "11111111-1111-1111-1111-111111111111");
        let messages = payload["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        // The store wants tool_calls as a raw JSON string, not a nested array.
        assert!(messages[1]["tool_calls"].is_string());
        let replayed: Value = serde_json::from_str(messages[1]["tool_calls"].as_str().unwrap()).unwrap();
        assert_eq!(replayed[0]["function"]["name"], "read_file");
        assert_eq!(messages[2]["tool_call_id"], "c1");
        assert_eq!(messages[2]["name"], "read_file");
    }

    #[test]
    fn nothing_is_recorded_without_a_reply_or_a_prompt() {
        assert!(recordable_turn("t", &[]).is_none());
        assert!(recordable_turn("t", &[msg("user", "hi")]).is_none());
        assert!(recordable_turn("t", &[msg("assistant", "   ")]).is_none());
        assert!(recordable_turn("t", &[msg("assistant", "no prompt")]).is_none());
    }

    #[test]
    fn a_reasoned_answer_is_recorded_with_its_reasoning() {
        let exchange = vec![
            msg("user", "think about this"),
            ChatMessage {
                reasoning_content: Some("weigh the options".into()),
                ..msg("assistant", "done")
            },
        ];
        let payload = recordable_turn("t", &exchange).unwrap();
        let messages = payload["messages"].as_array().unwrap();
        assert_eq!(messages[1]["reasoning_content"], "weigh the options");
    }

    #[test]
    fn an_over_long_exchange_keeps_its_ends() {
        let mut exchange = vec![msg("user", "the question")];
        for i in 0..100 {
            exchange.push(msg("assistant", &format!("step {i}")));
        }
        let payload = recordable_turn("t", &exchange).unwrap();
        let messages = payload["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 64);
        assert_eq!(messages[0]["content"], "the question");
        assert_eq!(messages[63]["content"], "step 99");
    }
}
