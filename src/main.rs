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
    let store = flexible_social_dl::storage::SqliteStore::open(&cfg.db_path)?;
    let recovered = store.mark_interrupted_jobs_failed().await?;
    if recovered > 0 {
        tracing::info!("Marked {recovered} interrupted job(s) as failed");
    }
    tokio::fs::create_dir_all(&cfg.download_dir).await?;

    let state = flexible_social_dl::api::state::AppState {
        config: cfg.clone(),
        store,
    };

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("Server running at http://{addr}");

    let app = flexible_social_dl::build_router(state);
    axum::serve(listener, app).await?;
    Ok(())
}
