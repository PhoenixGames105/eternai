//! The embedded gateway host.
//!
//! The desktop app used to require a separately launched `etern-gateway`
//! process. It now boots the same gateway in-process, on the same ports and
//! with the same data files, so one installer is the whole host. The Android
//! side is untouched: it pairs against the same TLS listener with the same
//! cert pin.
//!
//! Two connection sources are supported because the app has always let the
//! user point it at any gateway:
//!  * an explicit base URL in the settings — used as-is, no embedded gateway
//!    (this keeps "connect to another machine" working), and
//!  * no base URL — the embedded gateway, with the settings defaulting to
//!    its loopback address.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use etern_gateway::config::GatewayConfig;

/// The embedded gateway's loopback address. The frontend uses this verbatim
/// when no other gateway is configured.
pub const EMBEDDED_BASE: &str = "http://127.0.0.1:8090";

/// The TLS port the phone pairs against. Same default as the standalone
/// binary, so an existing pairing survives the merge.
pub const EMBEDDED_TLS_PORT: u16 = 8443;

/// Where the embedded gateway's data lives unless the user moved it: the
/// same directory the standalone gateway used to run from.
fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("ETERN_DATA_DIR") {
        return PathBuf::from(dir);
    }
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// Optional SearXNG / Stable Diffusion endpoints, taken from the environment
/// so an existing `start-eternai.bat` habit keeps working.
fn optional_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// The state the UI reads to describe the embedded gateway.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Status {
    /// False when the embedded gateway could not start (port taken, etc).
    pub running: bool,
    /// Human-readable reason when it is not running.
    pub error: Option<String>,
    /// Base URL the frontend should talk to.
    pub base: String,
    /// TLS port, when TLS listeners are up.
    pub tls_port: Option<u16>,
    /// The phone-facing cert pin, when TLS is up.
    pub cert_pin: Option<String>,
    /// Directory holding `etern.db`, `Journal/`, `memory/`, `images/`.
    pub data_dir: String,
}

/// Owns the gateway for the app's lifetime. Dropping it stops the listeners.
pub struct Gateway(Arc<etern_gateway::Running>);

impl Gateway {
    /// Stops the gateway's listeners gracefully. Idempotent.
    pub fn shutdown(&self) {
        self.0.shutdown();
    }
    pub fn status(&self) -> Status {
        Status {
            running: true,
            error: None,
            base: EMBEDDED_BASE.to_string(),
            tls_port: self.0.state.cfg.tls_listen.map(|a| a.port()),
            cert_pin: self.0.tls_pin().map(str::to_string),
            data_dir: self.0.state.cfg.tool_root.display().to_string(),
        }
    }
}

/// Result of the boot attempt: either a running gateway or the reason it did
/// not start, which the UI surfaces rather than failing silently.
pub enum Boot {
    Running(Gateway),
    Failed(String),
}

/// Builds the config the embedded gateway runs with. Flags are passed as the
/// standalone binary takes them, so `--engine=`, `--token=` and friends mean
/// the same thing here.
pub fn config() -> GatewayConfig {
    let mut cfg = GatewayConfig::build(Vec::<String>::new(), |key| {
        std::env::var(key).ok()
    });

    let dir = data_dir();
    // The store, journal and sandbox are all rooted at one directory, exactly
    // as when the binary was launched from it.
    cfg.store_path = dir.join("etern.db");
    cfg.journal_dir = dir.join("Journal");
    cfg.tool_root = dir.clone();
    cfg.tls_dir = Some(dir.join("tls"));
    cfg.tls_listen = Some(format!("0.0.0.0:{EMBEDDED_TLS_PORT}").parse().expect("static"));
    if optional_env("ETERN_SEARXNG").is_none() {
        cfg.searxng_url = Some("http://127.0.0.1:5678".to_string());
    }
    cfg
}

/// Boots the embedded gateway. Must be called once, from a non-async context
/// (the Tauri setup hook); it blocks until both listeners are bound.
pub fn boot() -> Boot {
    let cfg = config();
    let (tx, rx) = tokio::sync::watch::channel(false);
    // Keep the sender alive: dropping it would signal shutdown immediately.
    std::mem::forget(tx);

    let handle = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("etern-gateway")
        .build()
    {
        Ok(h) => h,
        Err(e) => return Boot::Failed(format!("cannot start the gateway runtime: {e}")),
    };

    match handle.block_on(etern_gateway::run(cfg, rx)) {
        Ok(running) => {
            // Leak the runtime: the listeners live for the process lifetime,
            // and Tauri's own event loop outlives this call.
            std::mem::forget(handle);
            Boot::Running(Gateway(Arc::new(running)))
        }
        Err(e) => Boot::Failed(e),
    }
}

/// Convenience for tests and the status command: a gateway that was never
/// started reports as not running rather than panicking.
pub fn stopped_status(error: String) -> Status {
    Status {
        running: false,
        error: Some(error),
        base: EMBEDDED_BASE.to_string(),
        tls_port: None,
        cert_pin: None,
        data_dir: data_dir().display().to_string(),
    }
}

/// Guards against booting twice (the setup hook runs once, but a reload would
/// otherwise collide on the port).
static BOOTED: AtomicBool = AtomicBool::new(false);

/// Boots unless already booted. Returns the previous failure if a retry is
/// attempted while one is already recorded.
pub fn boot_once() -> Boot {
    if BOOTED.swap(true, Ordering::SeqCst) {
        return Boot::Failed("the embedded gateway is already booted".into());
    }
    boot()
}