//! External tool servers: extra tools the owner registers through the
//! desktop's settings, advertised next to the built-in desktop tools and
//! executed by shipping the call back out to the owning server.
//!
//! Two kinds are supported:
//!
//! * **`http`** — a plain JSON contract any app can serve, so a tool does not
//!   have to speak MCP:
//!     * `GET {url}` returns `{"tools":[{"name","description","parameters"}]}`
//!       (a bare array is also accepted).
//!     * `POST {url}` with `{"name","arguments"}` returns `{"content": <any>}`
//!       on success, or `{"error": "...", "retryable": false}` on failure.
//!   Both calls carry the tool's *original* name; the gateway namespaces it
//!   for the model as `{server-id-slug}_{tool}`.
//! * **`mcp_stdio` / `mcp_http`** — any [Model Context Protocol] server.
//!   `command` is spawned through a shell for the stdio kind; `url` is the
//!   streamable-HTTP endpoint for the HTTP kind.
//!
//! The set of servers persists in `tool-servers.json` under the tool root
//! (same pattern as image settings). Tool discovery happens on registration,
//! on startup and on demand (`POST /etern/tool-servers/refresh`); a server
//! that is down loses its tools until the next successful refresh, which is
//! how a phone-less or closed laptop simply stops advertising its apps.
//!
//! [Model Context Protocol]: https://modelcontextprotocol.io

use std::{
    path::{Path, PathBuf},
    sync::RwLock,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// How long a tool-discovery fetch may take before the server is marked
/// offline.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a tool *call* may take. External apps (spawning processes,
/// querying hardware) are allowed to be slow; the built-in tools answer in
/// milliseconds and enforce their own budgets.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// The transport of a registered tool server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerKind {
    /// Plain JSON HTTP server implementing the contract documented above.
    Http,
    /// MCP server started as a child process (`command`, run through a shell).
    McpStdio,
    /// MCP server reached over streamable HTTP (`url`).
    McpHttp,
}

/// One registered server, as persisted in `tool-servers.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolServerConfig {
    /// Stable slug used for persistence and tool-name prefixes.
    pub id: String,
    /// Human-readable label shown in settings.
    pub name: String,
    pub kind: ServerKind,
    /// Base URL for `http` and `mcp_http` servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Shell command for `mcp_stdio` servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Extra HTTP headers sent to the server on every request, e.g. an
    /// `Authorization: Bearer ...` for a protected MCP endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

impl ToolServerConfig {
    /// Rejects malformed entries before they reach the disk or the network:
    /// a bad slug would break name routing, a missing endpoint would just
    /// fail forever, and neither is worth a silent 3 a.m. symptom.
    pub fn validate(&self) -> Result<(), String> {
        if self.id.is_empty() || self.id.len() > 32 {
            return Err("id must be 1-32 characters".into());
        }
        let first_ok = self.id[..1].bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let rest_ok = self
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !first_ok || !rest_ok {
            return Err("id must be lowercase letters, digits, '-' or '_'".into());
        }
        if self.name.trim().is_empty() {
            return Err("name must not be empty".into());
        }
        match self.kind {
            ServerKind::Http | ServerKind::McpHttp => match self.url.as_deref() {
                Some(url) if url.starts_with("http://") || url.starts_with("https://") => {}
                _ => return Err(format!("{} servers need an http(s) url", kind_name(self.kind))),
            },
            ServerKind::McpStdio => match self.command.as_deref() {
                Some(cmd) if !cmd.trim().is_empty() => {}
                _ => return Err("mcp_stdio servers need a command".into()),
            },
        }
        Ok(())
    }
}

fn kind_name(kind: ServerKind) -> &'static str {
    match kind {
        ServerKind::Http => "http",
        ServerKind::McpStdio => "mcp_stdio",
        ServerKind::McpHttp => "mcp_http",
    }
}

/// Maps every character outside `[A-Za-z0-9_-]` to `_`. Tool names arriving
/// from an MCP server may be quirky; the model-facing name must be one token.
fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect()
}

/// The namespaced model-facing tool name for a server tool.
fn wire_name(server_id: &str, tool: &str) -> String {
    format!("{}_{}", sanitize(server_id), sanitize(tool))
}

/// A tool discovered from a server, kept alongside its server for routing
/// calls back.
struct ExternalTool {
    /// Namespaced name the model sees and calls.
    wire: String,
    /// The tool's original name, sent to the server verbatim.
    raw: String,
    /// OpenAI-style definition object, built on demand from `raw`/schema.
    definition: Value,
}

/// Live per-server state: discovery result and connectivity.
struct ServerEntry {
    config: ToolServerConfig,
    online: bool,
    error: Option<String>,
    tools: Vec<ExternalTool>,
}

impl ServerEntry {
    fn new(config: ToolServerConfig) -> Self {
        Self {
            config,
            online: false,
            error: None,
            tools: Vec::new(),
        }
    }

    fn status(&self) -> Value {
        let mut obj = json!({
            "id": self.config.id,
            "name": self.config.name,
            "kind": kind_name(self.config.kind),
            "url": self.config.url,
            "command": self.config.command,
            "headers": self.config.headers,
            "enabled": self.config.enabled,
            "online": self.online,
            "error": self.error,
            "tools": self.tools.iter().map(|t| json!({
                "name": t.wire,
                "description": t.definition["function"]["description"],
            })).collect::<Vec<_>>(),
        });
        obj.as_object_mut()
            .expect("json object")
            .retain(|_, v| !v.is_null());
        obj
    }
}

/// The persisted set of external tool servers plus their live discovery
/// state. Owned by [`crate::AppState`] and shared by the API handlers.
pub struct ToolServerRegistry {
    path: PathBuf,
    http: reqwest::Client,
    entries: RwLock<Vec<ServerEntry>>,
}

impl ToolServerRegistry {
    /// Loads `tool-servers.json` from the tool root. A missing file (the
    /// normal first-run case) yields an empty registry.
    pub fn open(tool_root: &Path) -> Result<Self, String> {
        let path = tool_root.join("tool-servers.json");
        let registry = Self {
            path: path.clone(),
            http: reqwest::Client::new(),
            entries: RwLock::new(Vec::new()),
        };
        match std::fs::read_to_string(&path) {
            Ok(raw) => {
                let parsed: ParseServers = serde_json::from_str(&raw)
                    .map_err(|e| format!("cannot parse {}: {e}", path.display()))?;
                *registry.entries.write().unwrap() =
                    parsed.servers.into_iter().map(ServerEntry::new).collect();
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        }
        Ok(registry)
    }

    pub fn set_all(&self, servers: Vec<ToolServerConfig>) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for config in &servers {
            config.validate()?;
            if !seen.insert(config.id.as_str()) {
                return Err(format!("duplicate server id '{}'", config.id));
            }
        }
        let entries: Vec<ServerEntry> = servers.into_iter().map(ServerEntry::new).collect();
        let body = serde_json::to_string_pretty(&ParseServers {
            servers: entries.iter().map(|e| e.config.clone()).collect(),
        })
        .map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, body).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .map_err(|e| format!("cannot replace {}: {e}", self.path.display()))?;
        *self.entries.write().unwrap() = entries;
        Ok(())
    }

    /// Server list with live status, for the settings UI.
    pub fn status_list(&self) -> Vec<Value> {
        self.entries.read().unwrap().iter().map(ServerEntry::status).collect()
    }

    /// OpenAI `tools` entries for every tool of every online server.
    pub fn definitions(&self) -> Vec<Value> {
        self.entries
            .read()
            .unwrap()
            .iter()
            .flat_map(|entry| entry.tools.iter().map(|t| t.definition.clone()))
            .collect()
    }

    /// Whether `name` currently resolves to one of our external tools.
    pub fn has_tool(&self, name: &str) -> bool {
        self.entries
            .read()
            .unwrap()
            .iter()
            .any(|entry| entry.tools.iter().any(|t| t.wire == name))
    }

    /// Re-runs discovery for every enabled server. Called at startup and from
    /// the refresh endpoint so a server that just came back regains its tools
    /// without a gateway restart.
    pub async fn refresh_all(&self) {
        let ids: Vec<String> = self
            .entries
            .read()
            .unwrap()
            .iter()
            .map(|entry| entry.config.id.clone())
            .collect();
        for id in ids {
            self.refresh(&id).await;
        }
    }

    /// Discovers the tools of one server, updating its live state. Never
    /// fails the caller: the outcome is recorded on the entry.
    pub async fn refresh(&self, server_id: &str) {
        // Snapshot the config, then release the lock: discovery does network
        // IO and we must not hold the registry open across it.
        let config = self
            .entries
            .read()
            .unwrap()
            .iter()
            .find(|e| e.config.id == server_id)
            .map(|e| e.config.clone());
        let Some(config) = config else { return };

        let outcome = if !config.enabled {
            Ok(Vec::new())
        } else {
            match config.kind {
                ServerKind::Http => {
                    fetch_http_tools(&self.http, config.url.as_deref().unwrap(), config.headers.as_ref()).await
                }
                kind => {
                    fetch_mcp_tools(kind, config.url.as_deref(), config.command.as_deref(), config.headers.as_ref())
                        .await
                }
            }
        };

        let mut entries = self.entries.write().unwrap();
        if let Some(entry) = entries.iter_mut().find(|e| e.config.id == server_id) {
            match outcome {
                Ok(found) => {
                    entry.tools = found
                        .into_iter()
                        .filter_map(|tool| build_external_tool(&config.id, tool))
                        .collect();
                    entry.online = config.enabled;
                    entry.error = if config.enabled && entry.tools.is_empty() {
                        Some("no usable tools reported".into())
                    } else {
                        None
                    };
                }
                Err(message) => {
                    entry.online = false;
                    entry.error = Some(message);
                    entry.tools.clear();
                }
            }
        }
        tracing::info!(
            server = server_id,
            tools = entries.iter().find(|e| e.config.id == server_id).map(|e| e.tools.len()).unwrap_or(0),
            "external tool server refreshed"
        );
    }

    /// Executes a call against the server that owns the namespaced tool.
    /// Returns `(retryable, content)` mirroring [`etern_core`]'s tool result
    /// shape so the desktop harness can feed errors back to the model.
    pub async fn call(&self, wire: &str, arguments: &Value) -> (bool, Result<String, String>) {
        let found = {
            self.entries
                .read()
                .unwrap()
                .iter()
                .find_map(|entry| {
                    entry
                        .tools
                        .iter()
                        .find(|t| t.wire == wire)
                        .map(|t| (entry.config.clone(), t.raw.clone()))
                })
        };
        let Some((config, raw)) = found else {
            return (false, Err(format!("unknown tool '{wire}'")));
        };
        let outcome = match config.kind {
            ServerKind::Http => {
                call_http(&self.http, config.url.as_deref().unwrap(), &raw, arguments, config.headers.as_ref())
                    .await
            }
            kind => {
                call_mcp(kind, config.url.as_deref(), config.command.as_deref(), config.headers.as_ref(), &raw, arguments)
                    .await
            }
        };
        match outcome {
            Ok(content) => (false, Ok(content)),
            Err((retryable, message)) => (retryable, Err(message)),
        }
    }
}

/// Wire shape of `tool-servers.json` (and of the PUT body).
#[derive(Debug, Serialize, Deserialize)]
struct ParseServers {
    #[serde(default)]
    servers: Vec<ToolServerConfig>,
}

// -- discovery helpers -----------------------------------------------------

/// One tool as reported by an external server, before namespacing.
struct DiscoveredTool {
    name: String,
    description: String,
    parameters: Value,
}

fn build_external_tool(server_id: &str, tool: DiscoveredTool) -> Option<ExternalTool> {
    let raw = sanitize(&tool.name);
    if raw.trim().is_empty() || raw == "_" {
        return None;
    }
    let wire = wire_name(server_id, &raw);
    Some(ExternalTool {
        wire: wire.clone(),
        raw,
        definition: json!({
            "type": "function",
            "function": {
                "name": wire,
                "description": tool.description,
                "parameters": tool.parameters,
            }
        }),
    })
}

fn valid_schema(value: Option<&Value>) -> Value {
    match value {
        Some(v @ Value::Object(_)) => v.clone(),
        _ => json!({"type": "object", "properties": {}}),
    }
}

/// Converts the registered per-server headers into reqwest ones.
fn reqwest_headers(headers: Option<&std::collections::BTreeMap<String, String>>) -> reqwest::header::HeaderMap {
    let mut out = reqwest::header::HeaderMap::new();
    for (name, value) in headers.into_iter().flatten() {
        if let (Ok(n), Ok(v)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            out.insert(n, v);
        }
    }
    out
}

async fn fetch_http_tools(
    http: &reqwest::Client,
    url: &str,
    headers: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<Vec<DiscoveredTool>, String> {
    let response = tokio::time::timeout(
        DISCOVERY_TIMEOUT,
        http.get(url).headers(reqwest_headers(headers)).send(),
    )
    .await
    .map_err(|_| "tool server timed out".to_string())?
    .map_err(|e| format!("tool server unreachable: {e}"))?;
    let raw = response
        .text()
        .await
        .map_err(|e| format!("cannot read tool list: {e}"))?;
    let body: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("tool list is not valid JSON: {e}"))?;
    let tools = match &body {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| "tool list has no 'tools' array".to_string())?,
        _ => return Err("tool list must be an array or {\"tools\": [...]}".into()),
    };
    let mut out = Vec::new();
    for item in tools {
        let name = item["name"].as_str().unwrap_or_default().to_string();
        if name.trim().is_empty() {
            return Err("a tool in the list has no name".into());
        }
        out.push(DiscoveredTool {
            description: item["description"].as_str().unwrap_or("").to_string(),
            parameters: valid_schema(item.get("parameters")),
            name,
        });
    }
    Ok(out)
}

/// Connects to an MCP server. Every operation gets its own connection:
/// discovery and calls are rare enough that a persistent session is not
/// worth its liveness bookkeeping, and a freshly connected child process on
/// Windows dies with `kill_on_drop` if the gateway goes away mid-call.
async fn mcp_connect(
    kind: ServerKind,
    url: Option<&str>,
    command: Option<&str>,
    headers: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<rmcp::service::RunningService<rmcp::RoleClient, ()>, String> {
    use rmcp::ServiceExt;
    let service = if kind == ServerKind::McpHttp {
        let mut config =
            rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig::with_uri(
                url.unwrap_or_default(),
            );
        config.custom_headers = reqwest_headers(headers)
            .into_iter()
            .filter_map(|(n, v)| n.map(|n| (n, v)))
            .collect();
        let transport =
            rmcp::transport::streamable_http_client::StreamableHttpClientTransport::from_config(
                config,
            );
        ().serve(transport)
            .await
            .map_err(|e| format!("MCP server never answered an initialize: {e}"))?
    } else {
        let mut cmd = if cfg!(windows) {
            tokio::process::Command::new("cmd")
        } else {
            tokio::process::Command::new("/bin/sh")
        };
        cmd.arg(if cfg!(windows) { "/C" } else { "-c" })
            .arg(command.unwrap_or_default())
            .kill_on_drop(true);
        let child = rmcp::transport::child_process::TokioChildProcess::new(cmd)
            .map_err(|e| format!("cannot start tool server: {e}"))?;
        ().serve(child)
            .await
            .map_err(|e| format!("MCP server never answered an initialize: {e}"))?
    };
    Ok(service)
}

async fn fetch_mcp_tools(
    kind: ServerKind,
    url: Option<&str>,
    command: Option<&str>,
    headers: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<Vec<DiscoveredTool>, String> {
    let service = mcp_connect(kind, url, command, headers).await?;
    let tools = service.list_all_tools().await.map_err(|e| format!("MCP list failed: {e}"))?;
    drop(service);
    tools
        .iter()
        .map(|tool| {
            Ok(DiscoveredTool {
                name: tool.name.to_string(),
                description: tool.description.as_deref().unwrap_or("").to_string(),
                parameters: serde_json::to_value(&*tool.input_schema)
                    .unwrap_or_else(|_| json!({"type": "object", "properties": {}})),
            })
        })
        .collect()
}

async fn call_mcp(
    kind: ServerKind,
    url: Option<&str>,
    command: Option<&str>,
    headers: Option<&std::collections::BTreeMap<String, String>>,
    raw: &str,
    arguments: &Value,
) -> Result<String, (bool, String)> {
    let arguments_map: serde_json::Map<String, Value> = match arguments {
        Value::Object(map) => map.clone(),
        Value::Null => serde_json::Map::new(),
        other => json!({"input": other})
            .as_object()
            .cloned()
            .expect("object literal"),
    };
    let params = rmcp::model::CallToolRequestParams::new(raw.to_string())
        .with_arguments(arguments_map);

    invoke_mcp(kind, url, command, headers, params).await
}

async fn invoke_mcp(
    kind: ServerKind,
    url: Option<&str>,
    command: Option<&str>,
    headers: Option<&std::collections::BTreeMap<String, String>>,
    params: rmcp::model::CallToolRequestParams,
) -> Result<String, (bool, String)> {
    let service = mcp_connect(kind, url, command, headers)
        .await
        .map_err(|e| (false, e))?;
    let result = match tokio::time::timeout(CALL_TIMEOUT, service.call_tool(params)).await {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => return Err((true, format!("MCP call failed: {e}"))),
        Err(_) => return Err((true, "MCP call timed out".into())),
    };
    drop(service);

    let mut texts: Vec<String> = Vec::new();
    for block in &result.content {
        if let Some(text) = block.as_text() {
            texts.push(text.text.clone());
        }
    }
    if result.is_error == Some(true) {
        let message = if texts.is_empty() {
            "the tool reported an error".to_string()
        } else {
            texts.join("\n")
        };
        return Err((false, message));
    }
    if let Some(structured) = &result.structured_content {
        return Ok(structured.to_string());
    }
    if texts.is_empty() {
        return Ok(String::new());
    }
    Ok(texts.join("\n"))
}

async fn call_http(
    http: &reqwest::Client,
    url: &str,
    raw: &str,
    arguments: &Value,
    headers: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<String, (bool, String)> {
    let body = json!({"name": raw, "arguments": arguments});
    let response = match tokio::time::timeout(
        CALL_TIMEOUT,
        http.post(url).json(&body).headers(reqwest_headers(headers)).send(),
    )
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(e)) => return Err((true, format!("tool server unreachable: {e}"))),
        Err(_) => return Err((true, "tool server timed out".into())),
    };
    if !response.status().is_success() {
        let status = response.status();
        return Err((status.is_server_error(), format!("tool server answered {status}")));
    }
    let raw = response
        .text()
        .await
        .map_err(|e| (true, format!("cannot read tool result: {e}")))?;
    let parsed: Value = if raw.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&raw)
            .map_err(|e| (true, format!("tool result is not valid JSON: {e}")))?
    };
    if let Some(error) = parsed.get("error") {
        let message = match error {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let retryable = parsed
            .get("retryable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        return Err((retryable, message));
    }
    let content = parsed.get("content").cloned().unwrap_or(parsed);
    Ok(match content {
        Value::String(s) => s,
        other => other.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_validation_rejects_bad_slugs() {
        let mut config = ToolServerConfig {
            id: "Has Ups".into(),
            name: "n".into(),
            kind: ServerKind::Http,
            url: Some("http://x".into()),
            command: None,
            headers: None,
            enabled: true,
        };
        assert!(config.validate().is_err());
        config.id = "pc-control".into();
        assert!(config.validate().is_ok());
        config.kind = ServerKind::McpStdio;
        assert!(config.validate().is_err()); // needs a command
        config.command = Some("myserver".into());
        assert!(config.validate().is_ok());
        config.kind = ServerKind::McpHttp;
        config.command = None;
        assert!(config.validate().is_ok()); // url still present
    }

    #[test]
    fn sanitization_maps_odd_names_to_tokens() {
        assert_eq!(sanitize("my tool.v2"), "my_tool_v2");
        assert_eq!(sanitize("ok-name_1"), "ok-name_1");
        assert_eq!(
            wire_name("pc-control", "get battery"),
            "pc-control_get_battery"
        );
    }

    #[test]
    fn configs_round_trip_through_the_store() {
        let dir = std::env::temp_dir().join(format!(
            "etern-tool-server-store-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let registry = ToolServerRegistry::open(&dir).unwrap();
        assert!(registry.status_list().is_empty());

        registry
            .set_all(vec![ToolServerConfig {
                id: "demo".into(),
                name: "Demo".into(),
                kind: ServerKind::Http,
                url: Some("http://127.0.0.1:9/tools".into()),
                command: None,
                headers: None,
                enabled: true,
            }])
            .unwrap();

        let reloaded = ToolServerRegistry::open(&dir).unwrap();
        let list = reloaded.status_list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["id"], "demo");
        assert_eq!(list[0]["kind"], "http");
        assert_eq!(list[0]["online"], false);
        assert!(!reloaded.has_tool("demo_anything"));
        std::fs::remove_dir_all(&dir).ok();
    }
}