use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cfg = flexible_social_dl::config::AppConfig::from_env();
    if cfg.host != "127.0.0.1"
        && cfg.host != "localhost"
        && (cfg.api_token.trim().is_empty() || cfg.api_token == "change-me-local-token")
    {
        tracing::warn!(
            "Binding to non-loopback host '{}' with default or empty API_TOKEN; set a strong API_TOKEN before exposing this server",
            cfg.host
        );
    }
    let store = flexible_social_dl::storage::SqliteStore::open(&cfg.db_path)?;
    let recovered = store.mark_interrupted_jobs_failed().await?;
    if recovered > 0 {
        tracing::info!("Marked {recovered} interrupted job(s) as failed");
    }
    tokio::fs::create_dir_all(&cfg.download_dir).await?;
    let cleaned =
        flexible_social_dl::core::manager::cleanup_temp_artifacts(&cfg.download_dir).await;
    if cleaned > 0 {
        tracing::info!("Cleaned up {cleaned} leftover temp artifact(s)");
    }

    let state = flexible_social_dl::api::state::AppState::new(cfg.clone(), store)?;
    let manager = state.manager.clone();

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("Server running at http://{addr}");

    let app = flexible_social_dl::build_router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    manager.shutdown().await;
    tracing::info!("Shutdown complete");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!("Failed to install Ctrl+C handler: {err}");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                tracing::warn!("Failed to install SIGTERM handler: {err}");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {
            tracing::info!("Received Ctrl+C, shutting down...");
        }
        _ = terminate => {
            tracing::info!("Received SIGTERM, shutting down...");
        }
    }
}
