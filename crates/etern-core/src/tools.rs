//! Tool runtime shared by both models (PLAN §6, §7).
//!
//! One implementation of the tool contract so the desktop gateway and the
//! Android app cannot silently diverge on what a tool call means. Three
//! concerns live here:
//!
//! * [`Sandbox`] — a path-allowlist jail for the file tools. It is the security
//!   boundary, so it is deliberately paranoid: absolute paths, drive letters,
//!   UNC shares and `..` are rejected by *shape* before anything touches the
//!   filesystem, and the resolved path is canonicalised (which collapses
//!   symlinks) and re-checked against the allowlist.
//! * [`validate`] — a small JSON-Schema validator. 4B tool-calling is flaky, so
//!   every call is checked against its schema before execution; a failure is
//!   reported as a *retryable* [`ToolError`] the harness feeds back to the model
//!   for one automatic retry (PLAN §6).
//! * [`MemoryStore`] — the append-only `MEMORY.md` behind `remember`, with the
//!   three guardrails from PLAN §12 baked in (append-only, stamped, capped).
//!
//! [`ToolRuntime`] ties the pieces together and dispatches a validated call.

use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::budget::{CharDivFour, TokenCounter};
use crate::error::{CoreError, CoreResult};
use crate::tier::DeviceProfile;

/// Tool names, so callers never hand-type a string that the registry does not
/// know about.
pub mod tool {
    pub const READ_FILE: &str = "read_file";
    pub const WRITE_FILE: &str = "write_file";
    pub const LIST_DIR: &str = "list_dir";
    pub const WEB_SEARCH: &str = "web_search";
    pub const REMEMBER: &str = "remember";
    pub const RECALL: &str = "recall";
    pub const GREP: &str = "grep";
    pub const FETCH_PAGE: &str = "fetch_page";
    pub const GENERATE_IMAGE: &str = "generate_image";
}

/// How many times the harness may re-prompt the model after a *retryable*
/// tool-call failure. PLAN §6 fixes this at one.
pub const MAX_TOOL_RETRIES: u32 = 1;

// ---------------------------------------------------------------------------
// Sandbox
// ---------------------------------------------------------------------------

/// A path-allowlist jail. Every file-tool path is resolved *relative to*
/// `root`, and the canonical result must fall under one of `allowed`.
///
/// Construction creates `root` and each allowed directory so that
/// canonicalisation (which requires the path to exist) works on a fresh setup.
#[derive(Debug, Clone)]
pub struct Sandbox {
    root: PathBuf,
    allowed: Vec<PathBuf>,
}

impl Sandbox {
    /// Builds a sandbox rooted at `root` exposing the given `allowed`
    /// sub-directories (relative to `root`). The special entry `"."` allows the
    /// whole root (the phone's app-scoped storage).
    pub fn new(root: impl AsRef<Path>, allowed: &[&str]) -> CoreResult<Self> {
        let root = root.as_ref();
        std::fs::create_dir_all(root).map_err(|e| CoreError::io(root.display().to_string(), e))?;
        let root = std::fs::canonicalize(root)
            .map_err(|e| CoreError::io(root.display().to_string(), e))?;

        let mut dirs = Vec::with_capacity(allowed.len());
        for name in allowed {
            let dir = if *name == "." {
                root.clone()
            } else {
                let joined = root.join(name);
                std::fs::create_dir_all(&joined)
                    .map_err(|e| CoreError::io(joined.display().to_string(), e))?;
                std::fs::canonicalize(&joined)
                    .map_err(|e| CoreError::io(joined.display().to_string(), e))?
            };
            // An allowed dir must itself live under the root; refuse a config
            // that tries to whitelist the world.
            if !dir.starts_with(&root) {
                return Err(CoreError::Budget(format!(
                    "allowed directory {} escapes sandbox root {}",
                    dir.display(),
                    root.display()
                )));
            }
            dirs.push(dir);
        }
        if dirs.is_empty() {
            return Err(CoreError::Budget("sandbox has no allowed directories".into()));
        }
        Ok(Sandbox { root, allowed: dirs })
    }

    /// The desktop jail: `Journal/`, `memory/`, `inbox/`, `images/` under the
    /// working dir. `images/` is where `generate_image` writes, and is exposed
    /// so `list_dir` can see what has been made.
    pub fn desktop(root: impl AsRef<Path>) -> CoreResult<Self> {
        Sandbox::new(root, &["Journal", "memory", "inbox", "images"])
    }

    /// The phone jail: the app-scoped directory in its entirety. The root is
    /// already private to the app, so everything under it is fair game — but
    /// `..`/absolute escapes are still refused.
    pub fn edge(root: impl AsRef<Path>) -> CoreResult<Self> {
        Sandbox::new(root, &["."])
    }

    /// Canonical sandbox root (used by [`MemoryStore`] to locate `MEMORY.md`).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolves a model-supplied path to a canonical absolute path, or a
    /// [`SandboxViolation`] describing why it was refused.
    ///
    /// The checks, in order:
    /// 1. Reject empty paths.
    /// 2. Reject by *shape*: absolute paths, drive/UNC prefixes, and any `..`
    ///    component. This stops escapes before the filesystem is consulted.
    /// 3. Join onto `root`, canonicalise the deepest existing ancestor (so a
    ///    not-yet-created file still resolves), then re-append the remainder.
    /// 4. Require the result to sit under an allowed directory. Canonicalising
    ///    collapses symlinks, so a link that points outside the jail is caught
    ///    here rather than followed.
    pub fn resolve(&self, requested: &str) -> Result<PathBuf, SandboxViolation> {
        let trimmed = requested.trim();
        if trimmed.is_empty() {
            return Err(SandboxViolation::Empty);
        }

        let candidate = Path::new(trimmed);

        // (2) Shape-based rejection. `components()` normalises away `.` and
        // separators, leaving only meaningful parts.
        for comp in candidate.components() {
            match comp {
                Component::Prefix(_) | Component::RootDir => {
                    return Err(SandboxViolation::Absolute(trimmed.to_string()))
                }
                Component::ParentDir => return Err(SandboxViolation::Traversal),
                // `Component::CurDir` (`.`) is harmless; `Normal` is a name.
                _ => {}
            }
        }

        // (3) Join and canonicalise the existing prefix.
        let joined = self.root.join(candidate);
        let resolved = canonicalize_existing(&joined)?;

        // (4) Allowlist containment.
        if self.allowed.iter().any(|dir| resolved.starts_with(dir)) {
            Ok(resolved)
        } else {
            Err(SandboxViolation::OutsideSandbox)
        }
    }
}

/// Canonicalises the deepest existing ancestor of `path` and re-appends the
/// still-missing tail. This lets `write_file` target a file that does not exist
/// yet while still resolving any symlinks in the directories that *do* exist.
fn canonicalize_existing(path: &Path) -> Result<PathBuf, SandboxViolation> {
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path;
    loop {
        match std::fs::canonicalize(cursor) {
            Ok(mut canonical) => {
                for name in missing.iter().rev() {
                    canonical.push(name);
                }
                return Ok(canonical);
            }
            Err(_) => match (cursor.parent(), cursor.file_name()) {
                (Some(parent), Some(name)) => {
                    missing.push(name.to_os_string());
                    cursor = parent;
                }
                _ => return Err(SandboxViolation::Unresolvable),
            },
        }
    }
}

/// Resolves a model-supplied tail under an alias directory with the same
/// shape rules as [`Sandbox::resolve`], minus the allowlist containment (the
/// alias is trusted by construction — it was derived from a companion root).
/// Missing leaf components are tolerated exactly like [`canonicalize_existing`].
fn resolve_under(alias: &Path, rest: &str) -> Result<PathBuf, SandboxViolation> {
    let candidate = Path::new(rest);
    for comp in candidate.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                return Err(SandboxViolation::Absolute(rest.to_string()))
            }
            Component::ParentDir => return Err(SandboxViolation::Traversal),
            _ => {}
        }
    }
    canonicalize_existing(&alias.join(candidate))
}

/// Why a path was refused. Serialized back to the model so it can correct
/// itself; every variant is a policy refusal, not a server fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxViolation {
    Empty,
    Traversal,
    Absolute(String),
    OutsideSandbox,
    Unresolvable,
}

impl SandboxViolation {
    pub fn message(&self) -> String {
        match self {
            SandboxViolation::Empty => "empty path".to_string(),
            SandboxViolation::Traversal => "'..' is not allowed; paths are relative to the sandbox root".to_string(),
            SandboxViolation::Absolute(p) => {
                format!("absolute paths, drive letters and UNC shares are not allowed (got {p:?})")
            }
            SandboxViolation::OutsideSandbox => {
                "path resolves outside the permitted directories".to_string()
            }
            SandboxViolation::Unresolvable => "path cannot be resolved".to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Tool specs (the OpenAI-style function schemas)
// ---------------------------------------------------------------------------

/// One tool's declaration: name, human description, and a JSON-Schema object
/// describing its arguments.
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

/// The full desktop tool set.
pub fn desktop_tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: tool::READ_FILE,
            description: "Read a UTF-8 text file from a permitted directory, or a line range of it \
                          (start_line/end_line). Use `grep` first to find which lines matter, then \
                          read just those lines instead of the whole file when it is large.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path relative to the sandbox root, e.g. 'Journal/2026-01-15.txt'."},
                    "start_line": {"type": "integer", "minimum": 1, "description": "First line to read, 1-based (inclusive). Omit to read from the beginning."},
                    "end_line": {"type": "integer", "minimum": 1, "description": "Last line to read, 1-based (inclusive). Omit or 0 to read to the end of the file."}
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: tool::WRITE_FILE,
            description: "Write (or append to) a UTF-8 text file in a permitted directory. Cannot modify MEMORY.md.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path relative to the sandbox root."},
                    "content": {"type": "string", "description": "Full text to write."},
                    "append": {"type": "boolean", "description": "Append instead of overwrite (default false)."}
                },
                "required": ["path", "content"]
            }),
        },
        ToolSpec {
            name: tool::LIST_DIR,
            description: "List the entries of a permitted directory.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Directory relative to the sandbox root; empty lists the root."}
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: tool::WEB_SEARCH,
            description: "Search the web. Returns an explicit no_network result when offline rather than a guess.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Search query."},
                    "max_results": {"type": "integer", "minimum": 1, "maximum": 10, "description": "Results to return (default 5)."}
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: tool::REMEMBER,
            description: "Append a durable fact to MEMORY.md. Append-only; cannot delete or \
                          rewrite existing memory. Use `recall` to query memory later.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "fact": {"type": "string", "description": "A single durable fact to remember."},
                    "category": {"type": "string", "enum": MEMORY_FACT_CATEGORIES, "description": "What kind of fact this is. Pick the closest match."},
                    "tags": {"type": "array", "items": {"type": "string", "minLength": 1}, "description": "Lowercase keywords, e.g. \"family\", \"work\". Used by `recall` for targeted queries; keep to 1-4."}
                },
                "required": ["fact"]
            }),
        },
        ToolSpec {
            name: tool::RECALL,
            description: "Query MEMORY.md instead of reading the whole file: by category, by tag, \
                          by keyword, or facts saved within a recent window. Returns full lines \
                          (with date and provenance) and a relevance score, best first. Scoring is \
                          deterministic: durable categories (user_fact, relationship, \
                          user_preference) never fade; other categories and untagged lines lose \
                          ranking weight with age but are never deleted. Keeps at most `limit` \
                          results. Omit all filters to list the strongest facts.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "category": {"type": "string", "enum": MEMORY_FACT_CATEGORIES, "description": "Only facts saved with this category."},
                    "tag": {"type": "string", "description": "Only facts carrying this tag (case-insensitive)."},
                    "pattern": {"type": "string", "minLength": 1, "description": "Case-insensitive keyword the fact must contain."},
                    "recent": {"type": "boolean", "description": "Only facts saved within the last `recency_days` days."},
                    "recency_days": {"type": "integer", "minimum": 1, "maximum": 3650, "description": "Window for `recent` (default 7)."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Max facts to return (default 25)."}
                },
                "required": []
            }),
        },
        ToolSpec {
            name: tool::GREP,
            description: "Search file contents for a plain-text pattern inside the allowed directory. \
                          Returns matching lines with file path and line number. Use an empty path to \
                          search the whole allowed directory. Follow up with `read_file` using \
                          start_line/end_line around a hit to read the surrounding context.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "File or directory to search, relative to the allowed directory (empty = the whole directory)."},
                    "pattern": {"type": "string", "minLength": 1, "description": "Plain-text pattern to look for (not a regex)."},
                    "case_sensitive": {"type": "boolean", "description": "Match case exactly (default false)."},
                    "max_results": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Stop after this many matches (default 50)."}
                },
                "required": ["pattern"]
            }),
        },
        ToolSpec {
            name: tool::FETCH_PAGE,
            description: "Fetch a web page and return its readable text content (HTML stripped). \
                          Use after web_search to read a result in full. http/https only.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "minLength": 8, "description": "Absolute http:// or https:// URL."},
                    "max_chars": {"type": "integer", "minimum": 200, "maximum": 20000, "description": "Truncate the extracted text to this many characters (default 8000)."}
                },
                "required": ["url"]
            }),
        },
        ToolSpec {
            name: tool::GENERATE_IMAGE,
            description: "Generate an image from a text description using the local Stable Diffusion \
                          server, and save it under images/ in the workspace. Only available while the \
                          desktop image server is reachable. Returns the saved path, which the user can \
                          open; describe what you made rather than claiming to see it. User gateway \
                          settings may override steps, cfg_scale, sampler, and scheduler, and may \
                          append text to the prompt.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string", "minLength": 1, "description": "What to draw, in as much visual detail as you can."},
                    "negative_prompt": {"type": "string", "description": "What to avoid (e.g. \"text, watermark, extra fingers\")."},
                    "width": {"type": "integer", "minimum": 64, "maximum": 2048, "description": "Width in pixels (default 512). Smaller is less likely to run out of VRAM."},
                    "height": {"type": "integer", "minimum": 64, "maximum": 2048, "description": "Height in pixels (default 512)."},
                    "steps": {"type": "integer", "minimum": 1, "maximum": 150, "description": "Sampling steps (default 20)."},
                    "cfg_scale": {"type": "number", "minimum": 0, "maximum": 30, "description": "Classifier-free guidance scale (default 7)."},
                    "seed": {"type": "integer", "minimum": -1, "description": "Seed; -1 or omitted picks a new one each time."}
                },
                "required": ["prompt"]
            }),
        },
    ]
}

/// The reduced edge tool set (PLAN §6): fewer schemas, better compliance, and
/// it saves the ~400 tokens of schema overhead. `web_search` is dropped because
/// the SearXNG instance lives on the desktop — if it were reachable the phone
/// would be using the high-power model anyway. The local read-only tools
/// (`grep`, `list_dir`) stay: they work entirely inside the phone sandbox.
pub fn edge_tools() -> Vec<ToolSpec> {
    desktop_tools()
        .into_iter()
        .filter(|s| is_edge_tool(s.name))
        .collect()
}

/// True for the tools a phone can honour itself. `web_search` is excluded
/// because the SearXNG instance lives on the desktop, `fetch_page` for the
/// same reason, and `generate_image` because the image server does too — all
/// three are reachable exactly when the phone would be using the high-power
/// model anyway. The local tools (`grep`, `list_dir`, file IO, `remember`)
/// all run inside the phone's own sandbox and stay available.
pub fn is_edge_tool(name: &str) -> bool {
    matches!(
        name,
        tool::READ_FILE | tool::WRITE_FILE | tool::REMEMBER | tool::RECALL | tool::GREP | tool::LIST_DIR
    )
}

/// The tool set for a device profile.
pub fn tools_for(profile: DeviceProfile) -> Vec<ToolSpec> {
    match profile {
        DeviceProfile::Desktop => desktop_tools(),
        DeviceProfile::Edge => edge_tools(),
    }
}

/// Serialises specs into the OpenAI `tools` array shape.
fn serialize_specs(specs: &[ToolSpec]) -> Value {
    Value::Array(
        specs
            .iter()
            .map(|s| {
                json!({
                    "type": "function",
                    "function": {
                        "name": s.name,
                        "description": s.description,
                        "parameters": s.parameters
                    }
                })
            })
            .collect(),
    )
}

/// The OpenAI `tools` array a client for `profile` should advertise.
///
/// Exists so the gateway can hand a phone the *reduced* edge set: the phone
/// executes those tools itself, in its own sandbox, so it must never be told
/// about `web_search` or `fetch_page`, which it cannot honour.
pub fn definitions_for(profile: DeviceProfile) -> Value {
    serialize_specs(&tools_for(profile))
}

// ---------------------------------------------------------------------------
// JSON-Schema-subset validation
// ---------------------------------------------------------------------------

/// Validates `value` against a JSON-Schema-subset `schema`, returning the first
/// violation as a human-readable string.
///
/// Supported keywords: `type` (object/array/string/integer/number/boolean/
/// null), `required`, `properties`, `items`, `enum`, `minLength`, `minimum`,
/// `maximum`. That is the whole vocabulary the tool schemas above use; keeping
/// the validator tiny means it is auditable and identical on both devices.
pub fn validate(schema: &Value, value: &Value) -> Result<(), String> {
    if let Some(types) = schema.get("type") {
        let ok = match types {
            Value::Array(list) => list.iter().any(|t| type_matches(t, value)),
            single => type_matches(single, value),
        };
        if !ok {
            return Err(format!("expected type {types}, found {}", json_type(value)));
        }
    }

    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        if !allowed.iter().any(|a| a == value) {
            return Err(format!("{value} is not one of {allowed:?}"));
        }
    }

    if let Some(min) = schema.get("minLength").and_then(Value::as_u64) {
        if let Some(s) = value.as_str() {
            if (s.chars().count() as u64) < min {
                return Err(format!("must be at least {min} characters"));
            }
        }
    }

    if let Some(max) = schema.get("maximum").and_then(Value::as_i64) {
        if let Some(n) = value.as_i64() {
            if n > max {
                return Err(format!("must be <= {max}"));
            }
        }
    }
    if let Some(min) = schema.get("minimum").and_then(Value::as_i64) {
        if let Some(n) = value.as_i64() {
            if n < min {
                return Err(format!("must be >= {min}"));
            }
        }
    }

    if let Some(obj) = value.as_object() {
        for req in schema.get("required").and_then(Value::as_array).map(|a| a.as_slice()).unwrap_or(&[]) {
            let key = req.as_str().unwrap_or_default();
            if !obj.contains_key(key) {
                return Err(format!("missing required property '{key}'"));
            }
        }
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            for (key, sub) in props {
                if let Some(child) = obj.get(key) {
                    validate(sub, child).map_err(|e| format!("property '{key}': {e}"))?;
                }
            }
        }
    }

    if let Some(items) = schema.get("items") {
        if let Some(arr) = value.as_array() {
            for (i, elem) in arr.iter().enumerate() {
                validate(items, elem).map_err(|e| format!("item {i}: {e}"))?;
            }
        }
    }

    Ok(())
}

fn type_matches(ty: &Value, value: &Value) -> bool {
    match ty.as_str() {
        Some("object") => value.is_object(),
        Some("array") => value.is_array(),
        Some("string") => value.is_string(),
        Some("integer") => value.is_i64() || value.is_u64(),
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        Some("null") => value.is_null(),
        _ => true,
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "integer"
            } else {
                "number"
            }
        }
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

// ---------------------------------------------------------------------------
// Errors and results
// ---------------------------------------------------------------------------

/// Why a tool call failed. `retryable` marks the failures the harness should
/// feed back to the model for one automatic retry (PLAN §6): a malformed call
/// or a wrong-but-fixable path is the model's mistake to correct, whereas an IO
/// fault or an offline search is not something re-prompting can fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    pub kind: ToolErrorKind,
    pub message: String,
    pub retryable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolErrorKind {
    /// Arguments failed schema validation (or were not a JSON object).
    Validation,
    /// The path was refused by the sandbox.
    Sandbox,
    /// The named tool does not exist in this profile's set.
    UnknownTool,
    /// The operation reached the filesystem/network and failed.
    Execution,
}

impl ToolError {
    fn validation(message: impl Into<String>) -> Self {
        ToolError { kind: ToolErrorKind::Validation, message: message.into(), retryable: true }
    }
    fn sandbox(v: SandboxViolation) -> Self {
        ToolError { kind: ToolErrorKind::Sandbox, message: v.message(), retryable: true }
    }
    fn unknown(name: &str) -> Self {
        ToolError {
            kind: ToolErrorKind::UnknownTool,
            message: format!("unknown tool '{name}'"),
            retryable: true,
        }
    }
    fn execution(message: impl Into<String>) -> Self {
        ToolError { kind: ToolErrorKind::Execution, message: message.into(), retryable: false }
    }

    /// The JSON body handed back to the model as the tool result.
    pub fn to_result_value(&self) -> Value {
        json!({
            "error": {
                "kind": format!("{:?}", self.kind).to_lowercase(),
                "message": self.message,
                "retryable": self.retryable
            }
        })
    }
}

/// A successful tool result. `content` is structured; the harness serialises it
/// into the tool message fed back to the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub content: Value,
}

impl ToolResult {
    fn new(content: Value) -> Self {
        ToolResult { content }
    }
}

// ---------------------------------------------------------------------------
// Web search
// ---------------------------------------------------------------------------

/// One search hit.
#[derive(Debug, Clone, PartialEq)]
pub struct WebResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// The outcome of a web search. `NoNetwork` is a *successful* tool call with an
/// explicit offline status — never an error — so the model reports "offline"
/// instead of improvising an answer (PLAN §6).
#[derive(Debug, Clone, PartialEq)]
pub enum WebSearchOutcome {
    Results(Vec<WebResult>),
    NoNetwork,
    Error(String),
}

/// Web-search backend. Implemented in the gateway against SearXNG; the core
/// ships [`UnavailableSearcher`] for tests and for a phone with no backend.
pub trait WebSearcher: Send + Sync {
    fn search(&self, query: &str, max_results: usize) -> WebSearchOutcome;
}

/// A searcher that always reports offline. Used when no SearXNG instance is
/// configured, so `web_search` degrades to an explicit `no_network` result.
pub struct UnavailableSearcher;

impl WebSearcher for UnavailableSearcher {
    fn search(&self, _query: &str, _max_results: usize) -> WebSearchOutcome {
        WebSearchOutcome::NoNetwork
    }
}

// ---------------------------------------------------------------------------
// Page fetch
// ---------------------------------------------------------------------------

/// The outcome of a page fetch. `NoNetwork` is a *successful* tool call with an
/// explicit offline status — never an error — mirroring `web_search` (PLAN §6).
#[derive(Debug, Clone, PartialEq)]
pub enum PageFetchOutcome {
    /// Readable text extracted from the page (HTML stripped).
    Text(String),
    /// The network is unreachable; the model should say so, not guess.
    NoNetwork,
    /// The page was reachable but could not be fetched/read.
    Error(String),
}

/// Page-fetch backend. Implemented in the gateway with a real HTTP client; the
/// core ships [`UnavailableFetcher`] for tests and offline builds.
pub trait PageFetcher: Send + Sync {
    fn fetch(&self, url: &str) -> PageFetchOutcome;
}

/// A fetcher that always reports offline.
pub struct UnavailableFetcher;

impl PageFetcher for UnavailableFetcher {
    fn fetch(&self, _url: &str) -> PageFetchOutcome {
        PageFetchOutcome::NoNetwork
    }
}

// ---------------------------------------------------------------------------
// Image generation
// ---------------------------------------------------------------------------

/// Parameters for one generation request, already validated and clamped.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageRequest {
    pub prompt: String,
    pub negative_prompt: String,
    pub width: u32,
    pub height: u32,
    pub steps: u32,
    pub cfg_scale: f32,
    /// `-1` means "pick one", which the backend resolves so the result can
    /// report what actually produced the picture.
    pub seed: i64,
    /// SD sampler name ("Euler a", "DPM++ 2M", …); empty means leave the
    /// server's own setting alone.
    pub sampler: String,
    /// SD scheduler id ("karras", "exponential", …); empty means automatic.
    pub scheduler: String,
}

/// The outcome of an image generation. `Unavailable` is a *successful* tool
/// call with an explicit reason — the image server being down, out of VRAM, or
/// not configured is the normal case when the user is away or the GPU is busy,
/// and the model must report that rather than describe a picture it did not
/// receive.
#[derive(Debug, Clone, PartialEq)]
pub enum ImageGenOutcome {
    /// PNG bytes as the server produced them.
    Generated {
        image: Vec<u8>,
        width: u32,
        height: u32,
        seed: i64,
        model: String,
    },
    /// The server cannot serve this request right now — not configured, not
    /// reachable, or out of VRAM.
    Unavailable(String),
    /// The request was accepted but failed.
    Error(String),
}

/// Image-generation backend. Implemented in the gateway against a Stable
/// Diffusion web UI; the core ships [`UnavailableImageGenerator`].
pub trait ImageGenerator: Send + Sync {
    fn generate(&self, req: &ImageRequest) -> ImageGenOutcome;
}

/// A generator used when no image server is configured.
pub struct UnavailableImageGenerator;

impl ImageGenerator for UnavailableImageGenerator {
    fn generate(&self, _req: &ImageRequest) -> ImageGenOutcome {
        ImageGenOutcome::Unavailable("no image server is configured on this desktop".into())
    }
}

// ---------------------------------------------------------------------------
// MEMORY.md (the `remember` target)
// ---------------------------------------------------------------------------

/// Valid categories for structured facts, used by `remember` and `recall` and
/// in their schemas.
pub const MEMORY_FACT_CATEGORIES: [&str; 6] = [
    "user_preference",
    "user_fact",
    "relationship",
    "project",
    "event",
    "pattern",
];

/// One parsed MEMORY.md line: stamp, provenance, optional `cat:`/`tag:`/`tags:`
/// metadata, and the fact text itself. Lines that predate the structured
/// format parse as plain facts; a malformed stamp fails gracefully into an
/// empty [`MemoryFact::fact`] so recall degrades instead of crashing.
#[derive(Debug, Clone)]
pub struct MemoryFact {
    pub line: String,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub fact: String,
    pub saved_ms: Option<i64>,
    pub model: Option<String>,
    pub turn: Option<String>,
}

/// Parses one stamped MEMORY.md line.
///
/// Expected shapes are
/// `- [YYYY-MM-DD HH:MM:SS] (model turn=id) fact` or
/// `- [YYYY-MM-DD HH:MM:SS] (model turn=id cat:x tag:y tags:a,b) fact`.
pub fn parse_memory_line(line: &str) -> Option<MemoryFact> {
    use chrono::{Local, TimeZone};
    let rest = line.strip_prefix("- [")?;
    let stamp_end = rest.find("] ")?;
    let stamp = &rest[..stamp_end];
    let saved_ms = chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S")
        .ok()
        .and_then(|dt| Local.from_local_datetime(&dt).single().map(|v| v.timestamp_millis()));
    let mut after = &rest[stamp_end + 2..];

    let mut category = None;
    let mut tags = Vec::new();
    let mut model = None;
    let mut turn = None;

    if let Some(inner) = strip_parens(after) {
        let parts: Vec<&str> = inner.split_whitespace().collect();
        let mut rest = parts.as_slice();
        if let Some(first) = rest.first() {
            if !is_meta_field(first) {
                model = Some((*first).to_string());
                rest = &rest[1..];
            }
        }
        for part in rest {
            if let Some(v) = part.strip_prefix("turn=") {
                turn = Some(v.to_string());
            } else if let Some(v) = part.strip_prefix("cat:") {
                category = Some(v.to_lowercase());
            } else if *part == "tag:" || *part == "tags:" {
                // Malformed (empty value); skip.
            } else if let Some(v) = part.strip_prefix("tag:") {
                tags.push(normalise_tag(v));
            } else if let Some(v) = part.strip_prefix("tags:") {
                tags.extend(v.split(',').map(|t| normalise_tag(t)).filter(|t| !t.is_empty()));
            }
        }
        after = &after[inner.len() + 2..]; // past ")" and the space after it
    }

    let fact = after.trim().to_string();
    if fact.is_empty() {
        return None;
    }
    Some(MemoryFact {
        line: line.to_string(),
        category,
        tags,
        fact,
        saved_ms,
        model,
        turn,
    })
}

/// If `s` begins with `(...)`, returns the inner text. Requires a real
/// closing paren; returns `None` otherwise.
fn strip_parens(s: &str) -> Option<&str> {
    let inner = s.strip_prefix('(')?;
    let end = inner.find(')')?;
    if let Some(after_close) = inner[end + 1..].chars().next() {
        if !after_close.is_whitespace() {
            return None;
        }
    }
    Some(&inner[..end])
}

/// True when a parenthesised group starts with `cat:`, `tags:`, `tag:`, or `turn=`.
fn is_meta_field(s: &str) -> bool {
    s.starts_with("cat:") || s.starts_with("tag:") || s.starts_with("tags:") || s.starts_with("turn=")
}

/// Sanitises one tag: lowercase, whitespace collapsed to dashes, and
/// punctuation/commas replaced with dashes so it can never break the
/// whitespace-delimited tag list.
fn normalise_tag(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.extend(ch.to_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Categories that never fade in the recall ranking: durable facts about the
/// user and the user's life. Events, patterns, project updates — and legacy
/// untagged lines — instead decay softly along a recency curve, in ranking
/// only: storage is append-only and nothing is ever hard-deleted.
const PERMANENT_MEMORY_CATEGORIES: [&str; 3] = ["user_fact", "relationship", "user_preference"];

/// A fading fact loses half of its recency bonus after this many elapsed days.
const MEMORY_DECAY_HALF_LIFE_DAYS: f64 = 14.0;

/// Deterministic recall ranking score in (1.0, 2.0]:
/// * permanent categories score exactly 2.0, always;
/// * everything else scores `1.0 + 0.5 ** (age_days / half_life)`, so a fresh
///   fact ties with permanent ones and a very old one approaches 1.0 without
///   ever dropping out of results.
///
/// Deliberately policy-only: no model-issued confidence or embeddings.
fn memory_relevance_score(category: Option<&str>, saved_ms: Option<i64>, now_ms: i64) -> f64 {
    let permanent = matches!(category, Some(c) if PERMANENT_MEMORY_CATEGORIES.contains(&c));
    if permanent {
        return 2.0;
    }
    let age_days = saved_ms
        .filter(|ts| *ts <= now_ms)
        .map(|ts| (now_ms - ts) as f64 / 86_400_000.0)
        .unwrap_or(0.0);
    1.0 + 0.5f64.powf((age_days / MEMORY_DECAY_HALF_LIFE_DAYS).max(0.0))
}

impl MemoryFact {
    /// The structured line a `remember` call produces. All metadata lives
    /// inside the one parenthesised group so [`parse_memory_line`] finds it.
    fn structured_line(&self, stamp: &str, model: &str, turn_id: &str) -> String {
        let mut meta = vec![model.to_string(), format!("turn={turn_id}")];
        if let Some(cat) = &self.category {
            meta.push(format!("cat:{cat}"));
        }
        if !self.tags.is_empty() {
            meta.push(format!("tags:{}", self.tags.join(",")));
        }
        format!("- [{stamp}] ({}) {}\n", meta.join(" "), self.fact)
    }
}

/// Append-only durable memory. `remember` can add a stamped line but never
/// delete or rewrite; the file may grow without bound — models read it via
/// `recall` or `read_file` line ranges rather than loading all of it into
/// context. The consolidation primitive ([`MemoryStore::consolidate`]) is what
/// rewrites, and it always keeps a dated `.bak` first.
#[derive(Debug, Clone)]
pub struct MemoryStore {
    dir: PathBuf,
    path: PathBuf,
}

impl MemoryStore {
    /// Memory lives at `<root>/memory/MEMORY.md`.
    pub fn new(root: &Path) -> CoreResult<Self> {
        let dir = root.join("memory");
        std::fs::create_dir_all(&dir).map_err(|e| CoreError::io(dir.display().to_string(), e))?;
        let path = dir.join("MEMORY.md");
        Ok(MemoryStore { dir, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Current memory text; empty string when nothing has been remembered.
    pub fn read(&self) -> CoreResult<String> {
        match std::fs::read_to_string(&self.path) {
            Ok(s) => Ok(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(CoreError::io(self.path.display().to_string(), e)),
        }
    }

    /// Merges newline-delimited facts from another device without replacing
    /// existing memory. Exact duplicate lines are ignored. No cap: the file
    /// may grow as needed.
    pub fn merge(&self, incoming: &str) -> CoreResult<String> {
        let current = self.read()?;
        let mut seen: HashSet<String> = current
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        let additions: Vec<&str> = incoming
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && seen.insert(line.to_string()))
            .collect();

        if additions.is_empty() {
            return Ok(current);
        }

        let mut merged = current.clone();
        if !merged.is_empty() && !merged.ends_with('\n') {
            merged.push('\n');
        }
        for line in &additions {
            merged.push_str(line);
            merged.push('\n');
        }

        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| CoreError::io(self.path.display().to_string(), e))?;
        if !current.is_empty() && !current.ends_with('\n') {
            file.write_all(b"\n")
                .map_err(|e| CoreError::io(self.path.display().to_string(), e))?;
        }
        for line in additions {
            writeln!(file, "{line}").map_err(|e| CoreError::io(self.path.display().to_string(), e))?;
        }
        Ok(merged)
    }

    pub fn token_count(&self) -> CoreResult<usize> {
        Ok(CharDivFour.count(&self.read()?))
    }

    /// Appends one stamped fact. Returns [`AppendOutcome::Empty`] for empty
    /// facts, otherwise [`AppendOutcome::Appended`]. The file may grow without
    /// bound.
    pub fn append(
        &self,
        fact: &MemoryFact,
        model: &str,
        turn_id: &str,
        now_ms: i64,
    ) -> CoreResult<AppendOutcome> {
        if fact.fact.trim().is_empty() {
            return Ok(AppendOutcome::Empty);
        }
        let stamp = format_stamp(now_ms);
        let line = fact.structured_line(&stamp, model, turn_id);
        let current = self.read()?;
        let prospective = CharDivFour.count(&(current.clone() + &line));
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| CoreError::io(self.path.display().to_string(), e))?;
        file.write_all(line.as_bytes())
            .map_err(|e| CoreError::io(self.path.display().to_string(), e))?;
        Ok(AppendOutcome::Appended { line, tokens: prospective })
    }

    /// Copies the current `MEMORY.md` to a dated `.bak` in the memory dir.
    /// Returns `None` when there is nothing to back up. Callers rewriting memory
    /// must call this first (PLAN §12 guardrail 3).
    pub fn backup_dated(&self, now_ms: i64) -> CoreResult<Option<PathBuf>> {
        if !self.path.exists() {
            return Ok(None);
        }
        let stamp = format_stamp(now_ms).replace([' ', ':'], "-");
        let bak = self.dir.join(format!("MEMORY-{stamp}.md.bak"));
        std::fs::copy(&self.path, &bak)
            .map_err(|e| CoreError::io(bak.display().to_string(), e))?;
        Ok(Some(bak))
    }

    /// Replaces memory wholesale with a consolidated text — the *only* path that
    /// rewrites `MEMORY.md`. Always backs up first. Not exposed to the model via
    /// `remember`; the desktop app drives it (M5).
    pub fn consolidate(&self, new_text: &str, now_ms: i64) -> CoreResult<PathBuf> {
        let bak = self.backup_dated(now_ms)?;
        std::fs::write(&self.path, new_text)
            .map_err(|e| CoreError::io(self.path.display().to_string(), e))?;
        Ok(bak.unwrap_or_else(|| self.path.clone()))
    }
}

/// Result of a `remember` append.
#[derive(Debug, Clone, PartialEq)]
pub enum AppendOutcome {
    Appended { line: String, tokens: usize },
    Empty,
}

/// Formats `{date} {time}` from epoch milliseconds, in local time, matching the
/// journal's timeline convention.
fn format_stamp(now_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_millis_opt(now_ms).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => format!("epoch:{now_ms}"),
    }
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

/// Dispatches validated tool calls against a device's sandbox, memory and
/// search backend.
pub struct ToolRuntime {
    specs: Vec<ToolSpec>,
    sandbox: Sandbox,
    memory: MemoryStore,
    /// When set, file tools treat `memory/` as this directory instead of the
    /// shared sandbox's `memory/`: a companion-scoped runtime must never show
    /// one companion the memory file of another. `None` on unscoped runtimes.
    memory_alias: Option<PathBuf>,
    searcher: Arc<dyn WebSearcher>,
    fetcher: Arc<dyn PageFetcher>,
    generator: Arc<dyn ImageGenerator>,
}

impl ToolRuntime {
    pub fn new(
        profile: DeviceProfile,
        sandbox: Sandbox,
        searcher: Arc<dyn WebSearcher>,
    ) -> CoreResult<Self> {
        let memory = MemoryStore::new(sandbox.root())?;
        Ok(ToolRuntime {
            specs: tools_for(profile),
            sandbox,
            memory,
            memory_alias: None,
            searcher,
            fetcher: Arc::new(UnavailableFetcher),
            generator: Arc::new(UnavailableImageGenerator),
        })
    }

    /// Attach a real page-fetch backend (the gateway does this at startup).
    pub fn with_fetcher(mut self, fetcher: Arc<dyn PageFetcher>) -> Self {
        self.fetcher = fetcher;
        self
    }

    /// Attach a real image-generation backend (the gateway does this at
    /// startup when `--sd` is configured).
    pub fn with_generator(mut self, generator: Arc<dyn ImageGenerator>) -> Self {
        self.generator = generator;
        self
    }

    /// A copy of this runtime scoped to one companion whose data lives under
    /// `root`: `remember`/`recall` land in `<root>/memory/MEMORY.md`, and the
    /// file tools' `memory/` directory resolves there too, so the companion
    /// never sees the shared memory. Everything else (sandbox, journal,
    /// images) and all backends stay shared.
    pub fn with_memory_root(&self, root: &std::path::Path) -> CoreResult<Self> {
        Ok(ToolRuntime {
            specs: self.specs.clone(),
            sandbox: self.sandbox.clone(),
            memory: MemoryStore::new(root)?,
            // Canonicalised so `display_scoped`'s prefix test matches the
            // canonical paths `resolve_under` produces (the sandbox root is
            // canonical the same way).
            memory_alias: Some(
                std::fs::canonicalize(root.join("memory"))
                    .unwrap_or_else(|_| root.join("memory")),
            ),
            searcher: self.searcher.clone(),
            fetcher: self.fetcher.clone(),
            generator: self.generator.clone(),
        })
    }

    /// Resolves a model-supplied path: `memory` and `memory/...` go to the
    /// companion's own memory directory when this runtime is companion-scoped;
    /// everything else uses the shared sandbox.
    fn resolve_scoped(&self, requested: &str) -> Result<PathBuf, SandboxViolation> {
        let trimmed = requested.trim().trim_start_matches("./");
        if let Some(alias) = self.memory_alias.as_ref() {
            match trimmed.strip_prefix("memory") {
                Some(rest) if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') => {
                    return resolve_under(alias, rest.trim_start_matches(['/', '\\']));
                }
                _ => {}
            }
        }
        self.sandbox.resolve(requested)
    }

    /// The path to echo back for [resolve_scoped] results: companion memory
    /// files keep the `memory/` prefix the model used.
    fn display_scoped(&self, path: &Path) -> String {
        if let Some(alias) = self.memory_alias.as_ref() {
            if path == alias {
                return "memory".to_string();
            }
            if let Ok(rest) = path.strip_prefix(alias) {
                return format!("memory/{}", rest.to_string_lossy().replace('\\', "/"));
            }
        }
        display_rel(&self.sandbox, path)
    }

    /// Removes a tool from the advertised set, so `validate_call` refuses it
    /// too. Used when a backend the tool depends on is switched off — a model
    /// that is never told about `generate_image` cannot waste a round trying it.
    pub fn disable_tool(mut self, name: &str) -> Self {
        self.specs.retain(|s| s.name != name);
        self
    }

    /// The tool declarations to advertise to the model for this profile.
    pub fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    /// Definitions to advertise for `profile`, derived from *this* runtime
    /// rather than the static list: a tool whose backend is switched off is
    /// absent from `specs`, and the edge profile is additionally reduced to
    /// what a phone can execute itself.
    pub fn definitions_for_profile(&self, profile: DeviceProfile) -> Value {
        let specs: Vec<ToolSpec> = match profile {
            DeviceProfile::Desktop => self.specs.clone(),
            DeviceProfile::Edge => self
                .specs
                .iter()
                .filter(|s| is_edge_tool(s.name))
                .cloned()
                .collect(),
        };
        serialize_specs(&specs)
    }

    /// Serialises the specs into the OpenAI `tools` array shape.
    pub fn tool_definitions(&self) -> Value {
        serialize_specs(&self.specs)
    }

    /// Validates `args` against the named tool's schema without executing it.
    /// A failure is retryable so the harness can feed it back for one retry.
    pub fn validate_call(&self, name: &str, args: &Value) -> Result<(), ToolError> {
        let spec = self.specs.iter().find(|s| s.name == name).ok_or_else(|| ToolError::unknown(name))?;
        if !args.is_object() {
            return Err(ToolError::validation("arguments must be a JSON object"));
        }
        validate(&spec.parameters, args).map_err(ToolError::validation)
    }

    /// Validates then executes a call. On validation failure nothing runs and a
    /// retryable error is returned; the harness decides whether to retry.
    pub fn execute(
        &self,
        name: &str,
        args: &Value,
        model: &str,
        turn_id: &str,
        now_ms: i64,
    ) -> Result<ToolResult, ToolError> {
        self.validate_call(name, args)?;
        match name {
            tool::READ_FILE => self.read_file(args),
            tool::WRITE_FILE => self.write_file(args),
            tool::LIST_DIR => self.list_dir(args),
            tool::WEB_SEARCH => self.web_search(args),
            tool::REMEMBER => self.remember(args, model, turn_id, now_ms),
            tool::RECALL => self.recall(args, now_ms),
            tool::GREP => self.grep(args),
            tool::FETCH_PAGE => self.fetch_page(args),
            tool::GENERATE_IMAGE => self.generate_image(args, now_ms),
            other => Err(ToolError::unknown(other)),
        }
    }

    fn read_file(&self, args: &Value) -> Result<ToolResult, ToolError> {
        let start_line = arg_u64(args, "start_line");
        let end_line = arg_u64(args, "end_line");
        let path = self.resolve_scoped(arg_str(args, "path"))
            .map_err(ToolError::sandbox)?;
        let bytes = std::fs::read(&path).map_err(|e| ToolError::execution(format!("{}: {e}", path.display())))?;
        let len = bytes.len() as u64;
        let full = String::from_utf8(bytes)
            .map_err(|_| ToolError::execution("file is not valid UTF-8 text"))?;
        let total_lines = full.lines().count();

        let (content, meta) = match (start_line, end_line) {
            (None, None) | (None, Some(0)) | (Some(0), _) => {
                const MAX_BYTES: u64 = 256 * 1024;
                if len > MAX_BYTES {
                    return Err(ToolError::execution(format!(
                        "file is {len} bytes ({total_lines} lines), over the {} byte whole-file \
                         read limit. Pass start_line and end_line to read a slice of it instead.",
                        MAX_BYTES
                    )));
                }
                (full.clone(), json!({ "lines_returned": total_lines, "total_lines": total_lines }))
            }
            _ => {
                let start = start_line.unwrap_or(1).max(1) as usize;
                let end = if end_line.unwrap_or(0) == 0 {
                    total_lines
                } else {
                    end_line.unwrap() as usize
                };
                if start > total_lines {
                    return Err(ToolError::execution(format!(
                        "start_line {start} is past the end of the file ({total_lines} lines)"
                    )));
                }
                let end = end.max(start).min(total_lines);
                let slice = full
                    .lines()
                    .skip(start - 1)
                    .take(end - start + 1)
                    .collect::<Vec<&str>>()
                    .join("\n");
                (slice, json!({ "lines_returned": end - start + 1, "start_line": start, "end_line": end, "total_lines": total_lines }))
            }
        };

        let mut out = json!({ "path": self.display_scoped(&path), "content": content });
        out.as_object_mut()
            .expect("json object")
            .extend(meta.as_object().expect("json object").clone());
        Ok(ToolResult::new(out))
    }

    fn write_file(&self, args: &Value) -> Result<ToolResult, ToolError> {
        let path = self.resolve_scoped(arg_str(args, "path"))
            .map_err(ToolError::sandbox)?;
        // Guardrail: `write_file` must not rewrite MEMORY.md — only `remember`
        // (append) and the consolidation primitive may touch it.
        if path.file_name().map(|n| n == "MEMORY.md").unwrap_or(false) {
            return Err(ToolError::sandbox(SandboxViolation::OutsideSandbox));
        }
        let content = arg_str(args, "content");
        let append = args.get("append").and_then(Value::as_bool).unwrap_or(false);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| ToolError::execution(format!("{}: {e}", parent.display())))?;
        }
        let result = if append {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .and_then(|mut f| f.write_all(content.as_bytes()))
        } else {
            std::fs::write(&path, content)
        };
        result.map_err(|e| ToolError::execution(format!("{}: {e}", path.display())))?;
        Ok(ToolResult::new(json!({
            "path": self.display_scoped(&path),
            "bytes_written": content.len(),
            "append": append
        })))
    }

    fn list_dir(&self, args: &Value) -> Result<ToolResult, ToolError> {
        let requested = arg_str(args, "path").trim();
        if requested.is_empty() || requested == "." {
            let items = self.list_root_entries()?;
            return Ok(ToolResult::new(json!({ "path": ".", "entries": items })));
        }

        let path = self.resolve_scoped(requested).map_err(ToolError::sandbox)?;
        let items = self.list_entries(&path)?;
        Ok(ToolResult::new(json!({ "path": self.display_scoped(&path), "entries": items })))
    }

    fn list_root_entries(&self) -> Result<Vec<Value>, ToolError> {
        if self.sandbox.allowed.iter().any(|dir| dir == &self.sandbox.root) {
            return self.list_entries(&self.sandbox.root);
        }

        // The desktop root itself is not readable: expose only the first path
        // component of each allowlisted directory, never unrelated root files.
        let mut entries = BTreeMap::new();
        for allowed in &self.sandbox.allowed {
            let relative = allowed
                .strip_prefix(&self.sandbox.root)
                .map_err(|e| ToolError::execution(e.to_string()))?;
            if let Some(component) = relative.components().next() {
                entries.insert(component.as_os_str().to_string_lossy().into_owned(), true);
            }
        }
        Ok(entries
            .into_iter()
            .map(|(name, is_dir)| json!({ "name": name, "is_dir": is_dir }))
            .collect())
    }

    fn list_entries(&self, path: &Path) -> Result<Vec<Value>, ToolError> {
        let entries = std::fs::read_dir(path)
            .map_err(|e| ToolError::execution(format!("{}: {e}", path.display())))?;
        let mut items = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| ToolError::execution(e.to_string()))?;
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            items.push(json!({ "name": entry.file_name().to_string_lossy(), "is_dir": is_dir }));
        }
        items.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        Ok(items)
    }

    fn web_search(&self, args: &Value) -> Result<ToolResult, ToolError> {
        let query = arg_str(args, "query");
        let max = args.get("max_results").and_then(Value::as_u64).unwrap_or(5) as usize;
        match self.searcher.search(query, max) {
            WebSearchOutcome::Results(results) => {
                let list: Vec<_> = results
                    .into_iter()
                    .map(|r| json!({ "title": r.title, "url": r.url, "snippet": r.snippet }))
                    .collect();
                Ok(ToolResult::new(json!({ "status": "ok", "query": query, "results": list })))
            }
            WebSearchOutcome::NoNetwork => Ok(ToolResult::new(json!({
                "status": "no_network",
                "query": query,
                "note": "No internet connection. Do not answer from memory as if you searched; tell the user you are offline."
            }))),
            WebSearchOutcome::Error(e) => Err(ToolError::execution(format!("search failed: {e}"))),
        }
    }

    fn grep(&self, args: &Value) -> Result<ToolResult, ToolError> {
        let pattern = arg_str(args, "pattern");
        let case_sensitive = args.get("case_sensitive").and_then(Value::as_bool).unwrap_or(false);
        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .unwrap_or(50) as usize;
        let requested = arg_str(args, "path").trim();

        // Collect the search roots: the requested file/dir, or every allowed
        // directory when the path is empty.
        let mut roots: Vec<PathBuf> = Vec::new();
        if requested.is_empty() || requested == "." {
            roots = self.sandbox.allowed.clone();
            // On a companion-scoped runtime an unscoped walk must not sweep
            // the shared memory alongside the companion's.
            if let Some(alias) = self.memory_alias.as_ref() {
                if let Some(pos) = roots
                    .iter()
                    .position(|d| d == &self.sandbox.root.join("memory"))
                {
                    roots[pos] = alias.clone();
                }
            }
        } else {
            let path = self.resolve_scoped(requested).map_err(ToolError::sandbox)?;
            roots.push(path);
        }

        let needle = if case_sensitive {
            pattern.to_string()
        } else {
            pattern.to_lowercase()
        };

        let mut matches: Vec<Value> = Vec::new();
        let mut files_scanned = 0usize;
        let mut truncated = false;
        'outer: for root in &roots {
            let walker = walk_files(root);
            for file in walker {
                if truncated {
                    break;
                }
                files_scanned += 1;
                let Ok(bytes) = std::fs::read(&file) else {
                    continue;
                };
                const MAX_FILE_BYTES: usize = 512 * 1024;
                if bytes.len() > MAX_FILE_BYTES || bytes.contains(&0) {
                    continue; // skip oversized and binary files
                }
                let Ok(text) = String::from_utf8(bytes) else {
                    continue;
                };
                for (idx, line) in text.lines().enumerate() {
                    let lowered = if case_sensitive {
                        None
                    } else {
                        // Lowercase per line; cheap enough for text files.
                        Some(line.to_lowercase())
                    };
                    let haystack = lowered.as_deref().unwrap_or(line);
                    if haystack.contains(&needle) {
                        matches.push(json!({
                            "path": self.display_scoped(&file),
                            "line": idx + 1,
                            "text": line.trim_end()
                        }));
                        if matches.len() >= max_results {
                            truncated = true;
                            break 'outer;
                        }
                    }
                }
            }
        }

        Ok(ToolResult::new(json!({
            "pattern": pattern,
            "matches": matches,
            "match_count": matches.len(),
            "files_scanned": files_scanned,
            "truncated": truncated
        })))
    }

    fn fetch_page(&self, args: &Value) -> Result<ToolResult, ToolError> {
        let url = arg_str(args, "url").trim();
        let max_chars = args
            .get("max_chars")
            .and_then(Value::as_u64)
            .unwrap_or(8000) as usize;
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(ToolError::validation(
                "url must be an absolute http:// or https:// URL",
            ));
        }
        match self.fetcher.fetch(url) {
            PageFetchOutcome::Text(text) => {
                let truncated = text.chars().count() > max_chars;
                let text: String = text.chars().take(max_chars).collect();
                Ok(ToolResult::new(json!({
                    "status": "ok",
                    "url": url,
                    "chars": text.chars().count(),
                    "truncated": truncated,
                    "text": text
                })))
            }
            PageFetchOutcome::NoNetwork => Ok(ToolResult::new(json!({
                "status": "no_network",
                "url": url,
                "note": "No internet connection. Do not answer as if you read the page; tell the user you are offline."
            }))),
            PageFetchOutcome::Error(e) => Err(ToolError::execution(format!("fetch failed: {e}"))),
        }
    }

    /// Generates a picture and saves it under `images/` in the sandbox.
    ///
    /// The bytes are written to disk and only the *path* is returned: a PNG is
    /// far too large to put in a transcript, and the transcript must stay
    /// replayable and syncable as text. When the server is unreachable or the
    /// GPU is busy this is a successful call carrying `unavailable`, so the
    /// model tells the user rather than inventing a description of an image
    /// that was never made.
    fn generate_image(&self, args: &Value, now_ms: i64) -> Result<ToolResult, ToolError> {
       let prompt = arg_str(args, "prompt").trim();
       if prompt.is_empty() {
           return Err(ToolError::validation("prompt must not be empty"));
       }
       let req = ImageRequest {
           prompt: prompt.to_string(),
           negative_prompt: arg_str(args, "negative_prompt").trim().to_string(),
           width: args.get("width").and_then(Value::as_u64).unwrap_or(512) as u32,
           height: args.get("height").and_then(Value::as_u64).unwrap_or(512) as u32,
           steps: args.get("steps").and_then(Value::as_u64).unwrap_or(20) as u32,
           cfg_scale: args.get("cfg_scale").and_then(Value::as_f64).unwrap_or(7.0) as f32,
           seed: args.get("seed").and_then(Value::as_i64).unwrap_or(-1),
           sampler: arg_str(args, "sampler").trim().to_string(),
           scheduler: arg_str(args, "scheduler").trim().to_string(),
       };

       match self.generator.generate(&req) {
           ImageGenOutcome::Generated { image, width, height, seed, model } => {
               let dir = self.sandbox.root().join("images");
               std::fs::create_dir_all(&dir)
                   .map_err(|e| ToolError::execution(format!("{}: {e}", dir.display())))?;
               let name = format!("{}-{}.png", stamp_filename(now_ms), slug(prompt));
               let path = dir.join(&name);
               std::fs::write(&path, &image)
                   .map_err(|e| ToolError::execution(format!("{}: {e}", path.display())))?;
               Ok(ToolResult::new(json!({
                   "status": "ok",
                   "path": format!("images/{name}"),
                   "bytes": image.len(),
                   "width": width,
                   "height": height,
                   "seed": seed,
                   "model": model,
                   "prompt": req.prompt,
                   "note": "Saved to the path above. The user can open it; you have not seen it."
               })))
           }
           ImageGenOutcome::Unavailable(reason) => Ok(ToolResult::new(json!({
               "status": "unavailable",
               "reason": reason,
               "note": "No image was generated. Tell the user why and do not describe an \
                        image you did not receive."
           }))),
           ImageGenOutcome::Error(e) => Err(ToolError::execution(format!("image generation failed: {e}"))),
       }
    }

    fn remember(
        &self,
        args: &Value,
        model: &str,
        turn_id: &str,
        now_ms: i64,
    ) -> Result<ToolResult, ToolError> {
        let fact = arg_str(args, "fact");
        let category = arg_str(args, "category").trim().to_string();
        if !category.is_empty() && !MEMORY_FACT_CATEGORIES.contains(&category.as_str()) {
            return Err(ToolError::validation(format!(
                "category must be one of: {}",
                MEMORY_FACT_CATEGORIES.join(", ")
            )));
        }
        let mut tags: Vec<String> = Vec::new();
        if let Some(items) = args.get("tags").and_then(Value::as_array) {
            for item in items {
                if let Some(s) = item.as_str() {
                    let t = normalise_tag(s);
                    if !t.is_empty() {
                        tags.push(t);
                    }
                }
            }
        }
        let entry = MemoryFact {
            line: String::new(),
            category: if category.is_empty() { None } else { Some(category) },
            tags,
            fact: fact.to_string(),
            saved_ms: None,
            model: None,
            turn: None,
        };
        match self.memory.append(&entry, model, turn_id, now_ms) {
            Ok(AppendOutcome::Appended { line, tokens }) => Ok(ToolResult::new(json!({
                "status": "remembered",
                "line": line,
                "memory_tokens": tokens
            }))),
            Ok(AppendOutcome::Empty) => Err(ToolError::validation("fact is empty")),
            Err(e) => Err(ToolError::execution(e.to_string())),
        }
    }

    fn recall(&self, args: &Value, now_ms: i64) -> Result<ToolResult, ToolError> {
        let category = arg_str(args, "category").trim().to_string();
        if !category.is_empty() && !MEMORY_FACT_CATEGORIES.contains(&category.as_str()) {
            return Err(ToolError::validation(format!(
                "category must be one of: {}",
                MEMORY_FACT_CATEGORIES.join(", ")
            )));
        }
        let tag = arg_str(args, "tag").trim().to_lowercase();
        let pattern = arg_str(args, "pattern").trim().to_lowercase();
        let recent = args.get("recent").and_then(Value::as_bool).unwrap_or(false);
        let recency_days = args
            .get("recency_days")
            .and_then(Value::as_u64)
            .filter(|d| *d > 0)
            .unwrap_or(7)
            .min(3650);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .filter(|l| *l > 0)
            .unwrap_or(25)
            .min(100) as usize;

        let text = self.memory.read().map_err(|e| ToolError::execution(e.to_string()))?;
        let cutoff_ms = if recent {
            Some(now_ms.saturating_sub((recency_days as i64) * 86_400_000))
        } else {
            None
        };

        // Collect matches, then rank by relevance so the `limit` cap keeps
        // the strongest facts rather than simply the newest ones.
        let mut matched: Vec<(f64, i64, Value)> = Vec::new();
        for line in text.lines() {
            let line = line.trim_end();
            if line.is_empty() {
                continue;
            }
            let parsed = match parse_memory_line(line) {
                Some(f) => f,
                None => continue,
            };
            if !category.is_empty() && parsed.category.as_deref() != Some(category.as_str()) {
                continue;
            }
            if !tag.is_empty() && !parsed.tags.iter().any(|t| t == &tag) {
                continue;
            }
            if !pattern.is_empty() && !parsed.fact.to_lowercase().contains(&pattern) {
                continue;
            }
            if let Some(cutoff) = cutoff_ms {
                match parsed.saved_ms {
                    Some(ts) if ts >= cutoff => {}
                    _ => continue,
                }
            }
            let score = memory_relevance_score(parsed.category.as_deref(), parsed.saved_ms, now_ms);
            matched.push((
                score,
                parsed.saved_ms.unwrap_or(i64::MIN),
                json!({
                    "line": parsed.line.clone(),
                    "fact": parsed.fact.clone(),
                    "score": (score * 100.0).round() / 100.0,
                }),
            ));
        }

        let total_matched = matched.len();
        // Best score first; ties break newest-first; a non-positive now_ms
        // (no clock in the harness) degrades to pure chronology.
        matched.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.1.cmp(&a.1))
        });
        if now_ms <= 0 {
            matched.sort_by_key(|m| m.1);
            matched.reverse();
        }
        let returned: Vec<Value> =
            matched.into_iter().take(limit).map(|(_, _, v)| v).collect();

        Ok(ToolResult::new(json!({
            "status": "ok",
            "count": returned.len(),
            "total_matched": total_matched,
            "truncated": total_matched > returned.len(),
            "facts": returned
        })))
    }
}

fn arg_str<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Reads an optional positive integer argument; 0 and invalid types read as
/// absent so callers can treat `0`/missing the same way.
fn arg_u64(args: &Value, key: &str) -> Option<u64> {
    match args.get(key).and_then(Value::as_u64) {
        Some(0) | None => None,
        Some(n) => Some(n),
    }
}

/// `YYYYMMDD-HHMMSS` in local time, for generated filenames that sort
/// chronologically and cannot collide with a journal name.
fn stamp_filename(now_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_millis_opt(now_ms).single() {
        Some(dt) => dt.format("%Y%m%d-%H%M%S").to_string(),
        None => format!("epoch{now_ms}"),
    }
}

/// Short filesystem-safe handle derived from a prompt, used to make generated
/// filenames recognisable. Falls back to `image` when nothing usable remains.
fn slug(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out: String = out.chars().take(32).collect();
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "image".to_string()
    } else {
        out
    }
}

/// Depth-first walk yielding regular files under `dir`. Skips hidden entries
/// so a grep of the whole sandbox stays fast.
fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                out.push(path);
            }
        }
    }
    out
}

/// Renders a canonical path back relative to the sandbox root for the model, so
/// it never sees (or learns to target) absolute host paths.
fn display_rel(sandbox: &Sandbox, path: &Path) -> String {
    path.strip_prefix(sandbox.root())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

// ---------------------------------------------------------------------------
// Tests — the M4 "verify by" criterion is adversarial path tests, so the
// sandbox gets the heaviest coverage, plus schema validation, memory
// guardrails, and the reduced edge tool set.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn desktop_sandbox(dir: &Path) -> Sandbox {
        Sandbox::desktop(dir).expect("desktop sandbox")
    }

    fn runtime(dir: &Path, profile: DeviceProfile) -> ToolRuntime {
        let sandbox = match profile {
            DeviceProfile::Desktop => Sandbox::desktop(dir).unwrap(),
            DeviceProfile::Edge => Sandbox::edge(dir).unwrap(),
        };
        ToolRuntime::new(profile, sandbox, Arc::new(UnavailableSearcher)).unwrap()
    }

    // -- Sandbox: shape-based escapes --------------------------------------

    #[test]
    fn rejects_parent_traversal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sb = desktop_sandbox(tmp.path());
        assert_eq!(sb.resolve("../secret.txt"), Err(SandboxViolation::Traversal));
        assert_eq!(sb.resolve("Journal/../../secret.txt"), Err(SandboxViolation::Traversal));
        assert_eq!(sb.resolve(".."), Err(SandboxViolation::Traversal));
    }

    #[test]
    fn rejects_absolute_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sb = desktop_sandbox(tmp.path());
        // Feed the (guaranteed-absolute) root back in as a request.
        let abs = tmp.path().canonicalize().unwrap().display().to_string();
        let err = sb.resolve(&abs).unwrap_err();
        assert!(matches!(err, SandboxViolation::Absolute(_)), "got {err:?}");
    }

    #[cfg(windows)]
    #[test]
    fn rejects_drive_letter_and_unc() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sb = desktop_sandbox(tmp.path());
        assert!(matches!(sb.resolve(r"C:\Windows\x.txt"), Err(SandboxViolation::Absolute(_))));
        assert!(matches!(sb.resolve(r"\\server\share\x.txt"), Err(SandboxViolation::Absolute(_))));
        assert!(matches!(sb.resolve("C:/foo"), Err(SandboxViolation::Absolute(_))));
    }

    #[test]
    fn rejects_empty_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sb = desktop_sandbox(tmp.path());
        assert_eq!(sb.resolve("   "), Err(SandboxViolation::Empty));
    }

    #[test]
    fn rejects_path_outside_allowlist() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sb = desktop_sandbox(tmp.path());
        // `notes/` is under the root but not one of Journal/memory/inbox.
        std::fs::create_dir_all(tmp.path().join("notes")).unwrap();
        std::fs::write(tmp.path().join("notes/x.txt"), b"nope").unwrap();
        assert_eq!(sb.resolve("notes/x.txt"), Err(SandboxViolation::OutsideSandbox));
    }

    #[test]
    fn allows_paths_inside_allowlist() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sb = desktop_sandbox(tmp.path());
        assert!(sb.resolve("Journal/2026-01-15.txt").is_ok());
        assert!(sb.resolve("memory/notes.txt").is_ok());
        assert!(sb.resolve("inbox/a/b/c.txt").is_ok());
        // A `.` component is harmless.
        assert!(sb.resolve("Journal/./today.txt").is_ok());
    }

    // -- companion scoping: `memory/` follows the companion, not the root ----

    #[test]
    fn companion_runtime_reads_and_writes_only_its_own_memory() {
        let root = tempfile::TempDir::new().unwrap();
        let shared = runtime(root.path(), DeviceProfile::Desktop);
        let comp_root = root.path().join("companions").join("aria");
        let companion = shared.with_memory_root(&comp_root).unwrap();

        std::fs::write(root.path().join("memory").join("MEMORY.md"), b"shared fact\n").unwrap();
        std::fs::write(comp_root.join("memory").join("MEMORY.md"), b"aria fact\n").unwrap();

        // The companion sees its own memory through the standard path.
        let read = companion
            .execute(
                tool::READ_FILE,
                &json!({"path": "memory/MEMORY.md"}),
                "m",
                "t",
                0,
            )
            .unwrap();
        assert_eq!(read.content["content"].as_str().unwrap().trim(), "aria fact");
        assert_eq!(read.content["path"].as_str().unwrap(), "memory/MEMORY.md");

        // The unscoped runtime still sees the default memory.
        let read_default = shared
            .execute(
                tool::READ_FILE,
                &json!({"path": "memory/MEMORY.md"}),
                "m",
                "t",
                0,
            )
            .unwrap();
        assert_eq!(read_default.content["content"].as_str().unwrap().trim(), "shared fact");

        // A write through the companion lands in the companion's directory.
        companion
            .execute(
                tool::WRITE_FILE,
                &json!({"path": "memory/notes.txt", "content": "aria note"}),
                "m",
                "t",
                0,
            )
            .unwrap();
        assert!(comp_root.join("memory").join("notes.txt").exists());
        assert!(!root.path().join("memory").join("notes.txt").exists());
    }

    #[test]
    fn edge_sandbox_allows_whole_root_but_not_escapes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let sb = Sandbox::edge(tmp.path()).unwrap();
        assert!(sb.resolve("anything/here.txt").is_ok());
        assert_eq!(sb.resolve("../out.txt"), Err(SandboxViolation::Traversal));
    }

    #[test]
    fn symlink_escape_is_refused() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("secret.txt"), b"top secret").unwrap();

        let sb = desktop_sandbox(tmp.path());
        let link = sb.root().join("Journal").join("escape");
        if !try_symlink_dir(outside.path(), &link) {
            // Symlink creation needs privileges on Windows; skip rather than
            // produce a false failure on a machine without developer mode.
            eprintln!("skipping symlink test: could not create symlink");
            return;
        }
        // Following the link lands outside the jail, so it must be refused.
        let err = sb.resolve("Journal/escape/secret.txt").unwrap_err();
        assert!(
            matches!(err, SandboxViolation::OutsideSandbox),
            "symlink escape should be OutsideSandbox, got {err:?}"
        );
    }

    fn try_symlink_dir(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(target, link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (target, link);
            false
        }
    }

    // -- JSON-Schema validation --------------------------------------------

    #[test]
    fn validate_missing_required() {
        let schema = desktop_tools()
            .into_iter()
            .find(|s| s.name == tool::READ_FILE)
            .unwrap()
            .parameters;
        let err = validate(&schema, &json!({})).unwrap_err();
        assert!(err.contains("path"), "err was {err}");
    }

    #[test]
    fn validate_wrong_type() {
        let schema = desktop_tools()
            .into_iter()
            .find(|s| s.name == tool::READ_FILE)
            .unwrap()
            .parameters;
        let err = validate(&schema, &json!({ "path": 42 })).unwrap_err();
        assert!(err.contains("string"), "err was {err}");
    }

    #[test]
    fn validate_numeric_bounds() {
        let schema = json!({"type": "integer", "minimum": 1, "maximum": 10});
        assert!(validate(&schema, &json!(0)).is_err());
        assert!(validate(&schema, &json!(11)).is_err());
        assert!(validate(&schema, &json!(5)).is_ok());
    }

    #[test]
    fn validate_enum_and_min_length() {
        let schema = json!({"type": "string", "enum": ["a", "b"], "minLength": 1});
        assert!(validate(&schema, &json!("c")).is_err());
        assert!(validate(&schema, &json!("a")).is_ok());
        let min = json!({"type": "string", "minLength": 3});
        assert!(validate(&min, &json!("ab")).is_err());
    }

    #[test]
    fn validate_nested_and_items() {
        let schema = json!({
            "type": "object",
            "properties": { "nums": {"type": "array", "items": {"type": "integer"}} },
            "required": ["nums"]
        });
        assert!(validate(&schema, &json!({"nums": [1, 2, 3]})).is_ok());
        assert!(validate(&schema, &json!({"nums": [1, "two"]})).is_err());
    }

    // -- Tool set selection -------------------------------------------------

    #[test]
    fn desktop_has_all_tools_edge_is_reduced() {
        let desktop: Vec<_> = desktop_tools().into_iter().map(|s| s.name).collect();
        assert_eq!(desktop.len(), 9);
        assert!(desktop.contains(&tool::WEB_SEARCH));
        assert!(desktop.contains(&tool::LIST_DIR));
        assert!(desktop.contains(&tool::GREP));
        assert!(desktop.contains(&tool::FETCH_PAGE));
        assert!(desktop.contains(&tool::GENERATE_IMAGE));

        let edge: Vec<_> = edge_tools().into_iter().map(|s| s.name).collect();
        assert_eq!(
            edge,
            vec![
                tool::READ_FILE,
                tool::WRITE_FILE,
                tool::LIST_DIR,
                tool::REMEMBER,
                tool::RECALL,
                tool::GREP,
            ]
        );
        assert!(!edge.contains(&tool::WEB_SEARCH));
        assert!(!edge.contains(&tool::FETCH_PAGE));
        // The image server lives on the desktop, so the phone must not be told
        // about a tool it cannot honour offline.
        assert!(!edge.contains(&tool::GENERATE_IMAGE));
    }

    #[test]
    fn tool_definitions_have_openai_shape() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let defs = rt.tool_definitions();
        let arr = defs.as_array().unwrap();
        assert_eq!(arr.len(), 9);
        for entry in arr {
            assert_eq!(entry["type"], "function");
            assert!(entry["function"]["name"].is_string());
            assert!(entry["function"]["parameters"].is_object());
        }
    }

    /// A switched-off backend must remove the tool from *both* the advertised
    /// set and validation, so a model can never spend a round on it.
    #[test]
    fn disabling_a_tool_removes_it_from_specs_and_validation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop)
            .disable_tool(tool::GENERATE_IMAGE);
        let names: Vec<_> = rt.specs().iter().map(|s| s.name).collect();
        assert!(!names.contains(&tool::GENERATE_IMAGE));
        assert_eq!(rt.specs().len(), 8);
        let err = rt
            .validate_call(tool::GENERATE_IMAGE, &json!({"prompt": "a cat"}))
            .unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::UnknownTool);
        assert!(err.retryable, "the model should get its one automatic retry");
        // The edge projection follows the runtime, not the static list.
        let edge = rt.definitions_for_profile(DeviceProfile::Edge);
        assert_eq!(edge.as_array().unwrap().len(), 6);
    }

    #[test]
    fn unknown_tool_is_retryable_validation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let err = rt.validate_call("no_such_tool", &json!({})).unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::UnknownTool);
        assert!(err.retryable);
    }

    #[test]
    fn non_object_args_rejected() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let err = rt.validate_call(tool::READ_FILE, &json!("Journal/x")).unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Validation);
    }

    // -- File tools round trip ---------------------------------------------

    #[test]
    fn write_then_read_round_trip() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let now = 1_700_000_000_000i64;
        rt.execute(
            tool::WRITE_FILE,
            &json!({"path": "Journal/a.txt", "content": "hello world"}),
            "test-model",
            "turn-1",
            now,
        )
        .unwrap();
        let out = rt.execute(tool::READ_FILE, &json!({"path": "Journal/a.txt"}), "m", "t", now).unwrap();
        assert_eq!(out.content["content"], "hello world");
        assert_eq!(out.content["path"], "Journal/a.txt");
    }

    #[test]
    fn read_file_line_range_returns_slice_and_metadata() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let now = 1_700_000_000_000i64;
        rt.execute(
            tool::WRITE_FILE,
            &json!({"path": "Journal/a.txt", "content": "one\ntwo\nthree\nfour\n"}),
            "test-model",
            "turn-1",
            now,
        )
        .unwrap();

        let out = rt
            .execute(tool::READ_FILE, &json!({"path": "Journal/a.txt", "start_line": 2, "end_line": 3}), "m", "t", now)
            .unwrap();
        assert_eq!(out.content["content"], "two\nthree");
        assert_eq!(out.content["start_line"], 2);
        assert_eq!(out.content["end_line"], 3);
        assert_eq!(out.content["total_lines"], 4);
        assert_eq!(out.content["lines_returned"], 2);

        // end_line past EOF clamps; start_line-only reads to the end.
        let out = rt
            .execute(tool::READ_FILE, &json!({"path": "Journal/a.txt", "start_line": 4, "end_line": 99}), "m", "t", now)
            .unwrap();
        assert_eq!(out.content["content"], "four");
        assert_eq!(out.content["end_line"], 4);

        let out = rt
            .execute(tool::READ_FILE, &json!({"path": "Journal/a.txt", "start_line": 3}), "m", "t", now)
            .unwrap();
        assert_eq!(out.content["content"], "three\nfour");
    }

    #[test]
    fn read_file_range_beyond_eof_is_error_and_start_past_eof_is_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let now = 1_700_000_000_000i64;
        rt.execute(
            tool::WRITE_FILE,
            &json!({"path": "Journal/a.txt", "content": "one\ntwo\n"}),
            "test-model",
            "turn-1",
            now,
        )
        .unwrap();
        let err = rt
            .execute(tool::READ_FILE, &json!({"path": "Journal/a.txt", "start_line": 5}), "m", "t", now)
            .unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Execution);
        assert!(err.message.contains("past the end"), "err was {}", err.message);
    }

    #[test]
    fn write_file_refuses_memory_md() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let err = rt
            .execute(tool::WRITE_FILE, &json!({"path": "memory/MEMORY.md", "content": "x"}), "m", "t", 0)
            .unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Sandbox);
    }

    #[test]
    fn write_outside_allowlist_is_sandbox_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let err = rt
            .execute(tool::WRITE_FILE, &json!({"path": "../evil.txt", "content": "x"}), "m", "t", 0)
            .unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Sandbox);
        assert!(err.retryable);
    }

    #[test]
    fn list_dir_sorted() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        std::fs::write(tmp.path().join("Journal/b.txt"), b"b").unwrap();
        std::fs::write(tmp.path().join("Journal/a.txt"), b"a").unwrap();
        let out = rt.execute(tool::LIST_DIR, &json!({"path": "Journal"}), "m", "t", 0).unwrap();
        let names: Vec<_> = out.content["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names, vec!["a.txt", "b.txt"]);
    }

    #[test]
    fn list_dir_root_shows_only_permitted_desktop_directories() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        std::fs::write(tmp.path().join("private.txt"), b"not exposed").unwrap();

        let out = rt.execute(tool::LIST_DIR, &json!({"path": ""}), "m", "t", 0).unwrap();
        let names: Vec<_> = out.content["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_string())
            .collect();

        assert_eq!(out.content["path"], ".");
        assert_eq!(names, vec!["Journal", "images", "inbox", "memory"]);
    }

    // -- web_search ---------------------------------------------------------

    #[test]
    fn web_search_reports_no_network_as_success() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let out = rt.execute(tool::WEB_SEARCH, &json!({"query": "rust"}), "m", "t", 0).unwrap();
        assert_eq!(out.content["status"], "no_network");
    }

    #[test]
    fn web_search_unavailable_on_edge() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Edge);
        let err = rt.validate_call(tool::WEB_SEARCH, &json!({"query": "x"})).unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::UnknownTool);
    }

    // -- grep ---------------------------------------------------------------

    #[test]
    fn grep_finds_matches_across_allowed_dirs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        std::fs::write(tmp.path().join("Journal/2026-01-01.txt"), "alpha\nbeta\n").unwrap();
        std::fs::write(tmp.path().join("memory/MEMORY.md"), "ALPHA fact\n").unwrap();
        std::fs::write(tmp.path().join("inbox/notes.txt"), "nothing here\n").unwrap();

        let out = rt
            .execute(tool::GREP, &json!({"pattern": "alpha"}), "m", "t", 0)
            .unwrap();
        assert_eq!(out.content["match_count"], 2);
        let paths: Vec<&str> = out.content["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["path"].as_str().unwrap())
            .collect();
        assert!(paths.iter().any(|p| p.contains("Journal")));
        assert!(paths.iter().any(|p| p.contains("memory")));
        // Case-insensitive by default.
        assert!(out.content["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["text"].as_str() == Some("ALPHA fact")));
    }

    #[test]
    fn grep_case_sensitive_and_bounded() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        std::fs::write(tmp.path().join("Journal/a.txt"), "x\nx\nx\nx\nx\n").unwrap();

        let out = rt
            .execute(
                tool::GREP,
                &json!({"pattern": "x", "max_results": 2}),
                "m", "t", 0,
            )
            .unwrap();
        assert_eq!(out.content["match_count"], 2);
        assert_eq!(out.content["truncated"], true);

        let out = rt
            .execute(
                tool::GREP,
                &json!({"pattern": "X", "case_sensitive": true}),
                "m", "t", 0,
            )
            .unwrap();
        assert_eq!(out.content["match_count"], 0);
    }

    #[test]
    fn grep_requires_pattern_and_respects_sandbox() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let err = rt.validate_call(tool::GREP, &json!({})).unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Validation);

        let err = rt
            .execute(tool::GREP, &json!({"pattern": "x", "path": "../outside"}), "m", "t", 0)
            .unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Sandbox);
    }

    #[test]
    fn grep_works_on_edge() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Edge);
        std::fs::write(tmp.path().join("notes.txt"), "alpha\nbeta\n").unwrap();
        let out = rt
            .execute(tool::GREP, &json!({"pattern": "alpha"}), "m", "t", 0)
            .unwrap();
        let content = out.content.to_string();
        assert!(content.contains("notes.txt"), "expected the match line: {content}");
    }

    // -- fetch_page ---------------------------------------------------------

    #[test]
    fn fetch_page_reports_no_network_as_success() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let out = rt
            .execute(tool::FETCH_PAGE, &json!({"url": "https://example.com"}), "m", "t", 0)
            .unwrap();
        assert_eq!(out.content["status"], "no_network");
    }

    #[test]
    fn fetch_page_rejects_non_http_urls() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let err = rt
            .execute(tool::FETCH_PAGE, &json!({"url": "file:///etc/passwd"}), "m", "t", 0)
            .unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Validation);
    }

    #[test]
    fn fetch_page_truncates_to_max_chars() {
        struct FixedFetcher;
        impl PageFetcher for FixedFetcher {
            fn fetch(&self, _url: &str) -> PageFetchOutcome {
                PageFetchOutcome::Text("ab".repeat(5000))
            }
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop).with_fetcher(Arc::new(FixedFetcher));
        let out = rt
            .execute(
                tool::FETCH_PAGE,
                &json!({"url": "https://example.com", "max_chars": 1000}),
                "m", "t", 0,
            )
            .unwrap();
        assert_eq!(out.content["status"], "ok");
        assert_eq!(out.content["chars"], 1000);
        assert_eq!(out.content["truncated"], true);
    }

    #[test]
    fn fetch_page_unavailable_on_edge() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Edge);
        let err = rt
            .validate_call(tool::FETCH_PAGE, &json!({"url": "https://example.com"}))
            .unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::UnknownTool);
    }

    // -- MEMORY.md guardrails ----------------------------------------------

    #[test]
    fn remember_appends_stamped_line() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let now = 1_700_000_000_000i64;
        let out = rt
            .execute(tool::REMEMBER, &json!({"fact": "user prefers metric units"}), "big-model", "turn-9", now)
            .unwrap();
        assert_eq!(out.content["status"], "remembered");
        let line = out.content["line"].as_str().unwrap();
        assert!(line.starts_with("- ["), "line: {line}");
        assert!(line.contains("big-model"));
        assert!(line.contains("turn=turn-9"));
        assert!(line.contains("user prefers metric units"));

        let text = std::fs::read_to_string(rt.memory.path()).unwrap();
        assert!(text.contains("user prefers metric units"));
    }

    #[test]
    fn remember_stores_category_and_tags_structured() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let now = 1_700_000_000_000i64;
        rt.execute(
            tool::REMEMBER,
            &json!({"fact": "sister moved to Austin", "category": "relationship", "tags": ["Family", "home town"]}),
            "m",
            "t1",
            now,
        )
        .unwrap();

        let line = std::fs::read_to_string(rt.memory.path()).unwrap();
        assert!(line.contains("cat:relationship"), "line: {line}");
        assert!(line.contains("tags:family,home-town"), "line: {line}");

        let parsed = parse_memory_line(line.trim_end()).unwrap();
        assert_eq!(parsed.category.as_deref(), Some("relationship"));
        assert_eq!(parsed.tags, vec!["family".to_string(), "home-town".to_string()]);
        assert_eq!(parsed.fact, "sister moved to Austin");
        assert!(parsed.saved_ms.is_some());
    }

    #[test]
    fn remember_rejects_unknown_category() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let err = rt
            .execute(
                tool::REMEMBER,
                &json!({"fact": "x", "category": "not_a_category"}),
                "m",
                "t",
                0,
            )
            .unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Validation);
    }

    #[test]
    fn parse_memory_line_handles_legacy_and_malformed_lines() {
        // Old format without category metadata.
        let legacy = parse_memory_line("- [2026-12-01 10:00:00] (edge turn=abc) plain fact");
        assert!(legacy.is_some());
        let f = legacy.unwrap();
        assert_eq!(f.fact, "plain fact");
        assert_eq!(f.model.as_deref(), Some("edge"));
        assert_eq!(f.turn.as_deref(), Some("abc"));
        assert!(f.saved_ms.is_some());
        assert!(f.category.is_none());

        // Not a stamped line at all.
        assert!(parse_memory_line("just some text").is_none());
        // Stamped but empty fact.
        assert!(parse_memory_line("- [2026-12-01 10:00:00] (m turn=t)").is_none());
    }

    #[test]
    fn recall_filters_by_category_tag_pattern_and_recency() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let now = 1_700_000_000_000i64;
        let ages_days = [5i64, 3, 0];
        for (i, (fact, cat, tags)) in [
            ("sister lives in Austin", "relationship", json!(["family"])),
            ("prefers concise answers", "user_preference", json!(["style"])),
            ("sister called about dad", "relationship", json!(["family", "phone"])),
        ]
        .into_iter()
        .enumerate()
        {
            rt.execute(
                tool::REMEMBER,
                &json!({"fact": fact, "category": cat, "tags": tags}),
                "m",
                "t",
                now - ages_days[i] * 86_400_000,
            )
            .unwrap();
        }

        let out = rt.execute(tool::RECALL, &json!({"category": "relationship"}), "m", "t", now).unwrap();
        assert_eq!(out.content["count"], 2);

        let out = rt.execute(tool::RECALL, &json!({"tag": "phone"}), "m", "t", now).unwrap();
        assert_eq!(out.content["count"], 1);
        assert!(out.content["facts"][0]["fact"].as_str().unwrap().contains("sister called"));

        let out = rt.execute(tool::RECALL, &json!({"pattern": "SISTER"}), "m", "t", now).unwrap();
        assert_eq!(out.content["count"], 2);

        // Recent window: 1 day back keeps only today's fact.
        let out = rt
            .execute(tool::RECALL, &json!({"recent": true, "recency_days": 1}), "m", "t", now)
            .unwrap();
        assert_eq!(out.content["count"], 1);
        assert!(out.content["facts"][0]["fact"].as_str().unwrap().contains("sister called"));

        // 4 days back keeps the 3-day and 0-day facts, drops the 5-day one.
        let out = rt
            .execute(tool::RECALL, &json!({"recent": true, "recency_days": 4}), "m", "t", now)
            .unwrap();
        assert_eq!(out.content["count"], 2);
        let facts: Vec<&str> = out.content["facts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["fact"].as_str().unwrap())
            .collect();
        assert!(facts.iter().any(|f| f.contains("concise")));
        assert!(!facts.iter().any(|f| f.contains("lives in Austin")));

        // 10 days back keeps everything.
        let out = rt
            .execute(tool::RECALL, &json!({"recent": true, "recency_days": 10}), "m", "t", now)
            .unwrap();
        assert_eq!(out.content["count"], 3);

        // No filters: the strongest `limit` entries win. All three facts are
        // permanent-category here, so recency still breaks the tie.
        let out = rt.execute(tool::RECALL, &json!({"limit": 2}), "m", "t", now).unwrap();
        assert_eq!(out.content["total_matched"], 3);
        assert_eq!(out.content["count"], 2);
        assert_eq!(out.content["truncated"], true);
        assert!(out.content["facts"][0]["fact"]
            .as_str()
            .unwrap()
            .contains("sister called"));
    }

    #[test]
    fn recall_ranks_by_soft_decay_and_keeps_old_facts() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let now = 1_700_000_000_000i64;

        // A very old fading fact and a very fresh fading fact.
        rt.execute(
            tool::REMEMBER,
            &json!({"fact": "old event fact", "category": "event"}),
            "m",
            "t",
            now - 400 * 86_400_000,
        )
        .unwrap();
        rt.execute(
            tool::REMEMBER,
            &json!({"fact": "fresh event fact", "category": "event"}),
            "m",
            "t",
            now - 86_400_000,
        )
        .unwrap();

        // An ancient permanent fact: still present, never decayed.
        rt.execute(
            tool::REMEMBER,
            &json!({"fact": "ancient user fact", "category": "user_fact"}),
            "m",
            "t",
            now - 400 * 86_400_000,
        )
        .unwrap();

        // Legacy line written straight to storage (untagged).
        std::fs::write(
            tmp.path().join("memory/MEMORY.md"),
            std::fs::read_to_string(tmp.path().join("memory/MEMORY.md")).unwrap()
                + "- [2020-01-01 00:00:00] (m turn=old) legacy untagged fact\n",
        )
        .unwrap();

        let out = rt.execute(tool::RECALL, &json!({}), "m", "t", now).unwrap();
        let facts: Vec<(String, f64)> = out.content["facts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                (
                    f["fact"].as_str().unwrap().to_string(),
                    f["score"].as_f64().unwrap(),
                )
            })
            .collect();
        assert_eq!(facts.len(), 4, "nothing is ever dropped from storage");

        let find = |needle: &str| {
            facts
                .iter()
                .position(|(f, _)| f.contains(needle))
                .unwrap_or_else(|| panic!("{needle} missing from {facts:?}"))
        };
        // Permanent facts score a flat 2.0, so an ancient one still leads a
        // fresh fading fact (which is just below the curve ceiling).
        assert!(
            find("ancient user") < find("fresh event"),
            "a permanent fact never decays: {facts:?}"
        );
        assert!(
            find("ancient user") < find("old event"),
            "an old permanent fact still beats a faded event: {facts:?}"
        );
        assert!(
            find("old event") <= find("legacy"),
            "the legacy fact survives: {facts:?}"
        );
        // The 400-day-old fading facts sit at the published 1.0 floor but are
        // never removed from results.
        assert!(facts.iter().all(|(_, s)| *s >= 1.0));
    }

    #[test]
    fn recall_fresh_facts_beat_equally_old_fading_ones() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let now = 1_700_000_000_000i64;

        // Two fading facts of equal age: the newer one must rank higher.
        rt.execute(
            tool::REMEMBER,
            &json!({"fact": "mid event a", "category": "event"}),
            "m",
            "t",
            now - 30 * 86_400_000,
        )
        .unwrap();
        rt.execute(
            tool::REMEMBER,
            &json!({"fact": "mid event b", "category": "event"}),
            "m",
            "t",
            now - 14 * 86_400_000,
        )
        .unwrap();

        let out = rt.execute(tool::RECALL, &json!({}), "m", "t", now).unwrap();
        let facts: Vec<String> = out.content["facts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["fact"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(facts[0], "mid event b", "recency breaks equal-category ties: {facts:?}");
    }

    #[test]
    fn recall_is_available_on_edge() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Edge);
        let out = rt.execute(tool::RECALL, &json!({}), "m", "t", 0).unwrap();
        assert_eq!(out.content["status"], "ok");
    }

    #[test]
    fn remember_empty_fact_is_validation_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let err = rt.execute(tool::REMEMBER, &json!({"fact": "   "}), "m", "t", 0).unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Validation);
    }

    #[test]
    fn memory_append_never_refuses() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = MemoryStore::new(tmp.path()).unwrap();
        for i in 0..50 {
            let fact = MemoryFact {
                line: String::new(),
                category: None,
                tags: Vec::new(),
                fact: format!("fact number {i} that keeps going and going"),
                saved_ms: None,
                model: None,
                turn: None,
            };
            let out = store.append(&fact, "m", "t", 0).unwrap();
            assert!(matches!(out, AppendOutcome::Appended { .. }), "got {out:?}");
        }
        assert!(store.read().unwrap().contains("fact number 49"));
    }

    #[test]
    fn consolidate_backs_up_then_rewrites() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = MemoryStore::new(tmp.path()).unwrap();
        let old = MemoryFact {
            line: String::new(),
            category: None,
            tags: Vec::new(),
            fact: "old fact".into(),
            saved_ms: None,
            model: None,
            turn: None,
        };
        store.append(&old, "m", "t1", 0).unwrap();
        let bak = store.consolidate("consolidated memory\n", 1_700_000_000_000).unwrap();
        assert!(bak.exists(), "backup should exist at {}", bak.display());
        assert_eq!(store.read().unwrap(), "consolidated memory\n");
    }

    #[test]
    fn read_memory_when_missing_is_empty() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = MemoryStore::new(tmp.path()).unwrap();
        assert_eq!(store.read().unwrap(), "");
        assert_eq!(store.token_count().unwrap(), 0);
    }

    #[test]
    fn memory_merge_is_union_and_idempotent() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = MemoryStore::new(tmp.path()).unwrap();
        store.merge("- phone fact\n- shared fact\n").unwrap();

        let merged = store.merge("- shared fact\n- desktop fact\n").unwrap();
        assert_eq!(merged, "- phone fact\n- shared fact\n- desktop fact\n");
        assert_eq!(store.merge("- phone fact\n- desktop fact\n").unwrap(), merged);
    }

    #[test]
    fn memory_merge_growth_is_unbounded() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = MemoryStore::new(tmp.path()).unwrap();
        store.merge("- existing fact\n").unwrap();
        let big = format!("- {}\n", "x".repeat(4_000));
        let merged = store.merge(&big).unwrap();
        assert!(merged.contains("existing fact"));
        assert!(store.read().unwrap().contains(&"x".repeat(4_000)));
    }

    // -- generate_image -----------------------------------------------------

    struct FixedGenerator(ImageGenOutcome);

    impl ImageGenerator for FixedGenerator {
        fn generate(&self, _req: &ImageRequest) -> ImageGenOutcome {
            self.0.clone()
        }
    }

    struct RecordingGenerator(std::sync::Mutex<Option<ImageRequest>>);

    impl ImageGenerator for RecordingGenerator {
        fn generate(&self, req: &ImageRequest) -> ImageGenOutcome {
            *self.0.lock().unwrap() = Some(req.clone());
            ImageGenOutcome::Unavailable("test".into())
        }
    }

    fn png_runtime(dir: &Path, outcome: ImageGenOutcome) -> ToolRuntime {
        let sandbox = Sandbox::desktop(dir).unwrap();
        ToolRuntime::new(DeviceProfile::Desktop, sandbox, Arc::new(UnavailableSearcher))
            .unwrap()
            .with_generator(Arc::new(FixedGenerator(outcome)))
    }

    fn generated() -> ImageGenOutcome {
        ImageGenOutcome::Generated {
            image: vec![0x89, b'P', b'N', b'G', 0, 1, 2, 3],
            width: 512,
            height: 384,
            seed: 4242,
            model: "test-model".into(),
        }
    }

    #[test]
    fn generate_image_writes_the_png_under_images_and_returns_only_the_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = png_runtime(tmp.path(), generated());
        let out = rt
            .execute(
                tool::GENERATE_IMAGE,
                &json!({"prompt": "a red fox, sitting", "width": 512, "height": 384}),
                "m",
                "t",
                1_700_000_000_000,
            )
            .unwrap();

        let path = out.content["path"].as_str().unwrap().to_string();
        assert!(path.starts_with("images/"), "{path}");
        assert!(path.ends_with(".png"), "{path}");
        assert!(path.contains("a-red-fox-sitting"), "{path}");
        assert_eq!(out.content["status"], "ok");
        assert_eq!(out.content["seed"], 4242);
        assert_eq!(out.content["model"], "test-model");

        let on_disk = tmp.path().join(&path);
        assert_eq!(std::fs::read(&on_disk).unwrap(), vec![0x89, b'P', b'N', b'G', 0, 1, 2, 3]);
        // The bytes must never be echoed into the transcript.
        assert!(out.content.get("image").is_none());
        assert!(out.content.get("image_base64").is_none());
    }

    #[test]
    fn generate_image_passes_cfg_scale_and_steps_to_the_backend() {
        let tmp = tempfile::TempDir::new().unwrap();
        let generator = Arc::new(RecordingGenerator(std::sync::Mutex::new(None)));
        let sandbox = Sandbox::desktop(tmp.path()).unwrap();
        let runtime = ToolRuntime::new(
            DeviceProfile::Desktop,
            sandbox,
            Arc::new(UnavailableSearcher),
        )
        .unwrap()
        .with_generator(generator.clone());

        runtime
            .execute(
                tool::GENERATE_IMAGE,
                &json!({"prompt": "a red fox", "steps": 34, "cfg_scale": 6.5}),
                "m",
                "t",
                0,
            )
            .unwrap();

        let request = generator.0.lock().unwrap().clone().unwrap();
        assert_eq!(request.steps, 34);
        assert_eq!(request.cfg_scale, 6.5);
        // Absent sampler/scheduler stay empty so the server default wins.
        assert_eq!(request.sampler, "");
        assert_eq!(request.scheduler, "");
    }

    #[test]
    fn generate_image_passes_sampler_and_scheduler_to_the_backend() {
        let tmp = tempfile::TempDir::new().unwrap();
        let generator = Arc::new(RecordingGenerator(std::sync::Mutex::new(None)));
        let sandbox = Sandbox::desktop(tmp.path()).unwrap();
        let runtime = ToolRuntime::new(
            DeviceProfile::Desktop,
            sandbox,
            Arc::new(UnavailableSearcher),
        )
        .unwrap()
        .with_generator(generator.clone());

        runtime
            .execute(
                tool::GENERATE_IMAGE,
                &json!({"prompt": "a fox", "sampler": "DPM++ 2M", "scheduler": "karras"}),
                "m",
                "t",
                0,
            )
            .unwrap();

        let request = generator.0.lock().unwrap().clone().unwrap();
        assert_eq!(request.sampler, "DPM++ 2M");
        assert_eq!(request.scheduler, "karras");
    }

    #[test]
    fn an_unreachable_image_server_is_a_successful_unavailable_result() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = png_runtime(
            tmp.path(),
            ImageGenOutcome::Unavailable("image server at http://x is not reachable".into()),
        );
        let out = rt
            .execute(tool::GENERATE_IMAGE, &json!({"prompt": "a cat"}), "m", "t", 0)
            .unwrap();
        assert_eq!(out.content["status"], "unavailable");
        assert!(out.content["reason"].as_str().unwrap().contains("not reachable"));
        assert!(!tmp.path().join("images").join("nope.png").exists());
    }

    #[test]
    fn a_generation_failure_is_an_execution_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = png_runtime(tmp.path(), ImageGenOutcome::Error("server returned no images".into()));
        let err = rt
            .execute(tool::GENERATE_IMAGE, &json!({"prompt": "a cat"}), "m", "t", 0)
            .unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Execution);
        // Matching `fetch_page`: a malformed response is not worth a retry, and
        // the transient cases (unreachable, out of VRAM) arrive as `unavailable`.
        assert!(!err.retryable);
    }

    #[test]
    fn with_no_backend_configured_generate_image_reports_unavailable() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let out = rt
            .execute(tool::GENERATE_IMAGE, &json!({"prompt": "a cat"}), "m", "t", 0)
            .unwrap();
        assert_eq!(out.content["status"], "unavailable");
        assert!(out.content["reason"].as_str().unwrap().contains("no image server"));
    }

    #[test]
    fn generate_image_defaults_are_sane_and_prompt_is_required() {
        let tmp = tempfile::TempDir::new().unwrap();
        let rt = runtime(tmp.path(), DeviceProfile::Desktop);
        let err = rt
            .execute(tool::GENERATE_IMAGE, &json!({"prompt": "   "}), "m", "t", 0)
            .unwrap_err();
        assert_eq!(err.kind, ToolErrorKind::Validation);

        // Schema bounds: an absurd resolution is refused before any request.
        assert!(rt
            .validate_call(tool::GENERATE_IMAGE, &json!({"prompt": "x", "width": 4096}))
            .is_err());
        assert!(rt
            .validate_call(tool::GENERATE_IMAGE, &json!({"prompt": "x", "steps": 500}))
            .is_err());
        assert!(rt
            .validate_call(tool::GENERATE_IMAGE, &json!({"prompt": "x", "cfg_scale": 31}))
            .is_err());
        assert!(rt
            .validate_call(tool::GENERATE_IMAGE, &json!({"prompt": "x", "cfg_scale": 6.5}))
            .is_ok());
        assert!(rt.validate_call(tool::GENERATE_IMAGE, &json!({"prompt": "x"})).is_ok());
    }

    #[test]
    fn slug_produces_a_safe_short_handle() {
        assert_eq!(slug("A Red Fox!! Sitting"), "a-red-fox-sitting");
        assert_eq!(slug("日本語のプロンプト"), "image");
        assert_eq!(slug("///"), "image");
        assert!(slug(&"word ".repeat(40)).len() <= 32);
        assert!(!slug("has spaces and -- dashes").contains(" "));
    }
}
