//! The standalone gateway binary: parse flags, boot the library, wait for
//! Ctrl+C. All behaviour lives in the library so the desktop app can embed
//! the exact same server.

#[tokio::main]
async fn main() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "etern_gateway=info,tower_http=warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).init();

    let cfg = etern_gateway::config::GatewayConfig::build(
        std::env::args().skip(1),
        |k| std::env::var(k).ok(),
    );

    // The library spawns its own Ctrl+C watcher AND watches this channel, so
    // a drop of the sender here would kill it instantly; keep one alive and
    // park instead.
    let (_tx, rx) = tokio::sync::watch::channel(false);
    match etern_gateway::run(cfg, rx).await {
        Ok(_running) => {
            std::future::pending::<()>().await;
        }
        Err(e) => {
            eprintln!("gateway failed to start: {e}");
            std::process::exit(1);
        }
    }
}