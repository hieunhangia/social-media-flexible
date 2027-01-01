use std::sync::Arc;
use std::time::Duration;

use smf_core::storage::FileStorage;
use smf_core::storage::LocalFileStorage;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cfg = smf_server::config::AppConfig::from_env()?;

    tokio::fs::create_dir_all(&cfg.temp_dir).await?;
    let cleaned = smf_core::core::manager::cleanup_temp_dir(&cfg.temp_dir).await;
    if cleaned > 0 {
        tracing::info!("Cleaned up {cleaned} leftover scratch entry(ies)");
    }

    let file_storage: Arc<dyn FileStorage> =
        Arc::new(LocalFileStorage::new(cfg.storage_dir.clone()));
    file_storage.init().await?;
    let leftover_files = file_storage.list_files().await?;
    if !leftover_files.is_empty() {
        let keys: Vec<String> = leftover_files.into_iter().map(|f| f.key).collect();
        let removed = file_storage.delete_files(&keys).await?;
        if removed > 0 {
            tracing::info!("Cleaned up {removed} leftover file(s) from previous server session");
        }
    }
    tracing::info!(
        "Initialized local storage '{}' (scratch: '{}', TTL: {}s)",
        cfg.storage_dir.display(),
        cfg.temp_dir.display(),
        cfg.file_ttl_seconds
    );

    let state = smf_server::api::state::AppState::new(cfg.clone(), Arc::clone(&file_storage))?;
    let manager = state.manager.clone();

    let (retention_cancel, retention_token) = smf_core::core::cancel::cancel_pair();
    let retention_manager = manager.clone();
    let retention_storage = Arc::clone(&file_storage);
    let retention_ttl = cfg.file_ttl_seconds;
    let retention_max_mb = cfg.max_storage_mb;
    let retention_interval = Duration::from_secs(cfg.cleanup_interval_seconds);

    let retention_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(retention_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = retention_token.cancelled() => break,
                _ = ticker.tick() => {
                    match smf_core::core::retention::prune_storage(
                        &retention_manager,
                        retention_storage.as_ref(),
                        retention_ttl,
                        retention_max_mb,
                    )
                    .await
                    {
                        Ok(report)
                            if report.expired_files_removed > 0
                                || report.orphan_files_removed > 0
                                || report.quota_files_removed > 0
                                || report.jobs_pruned > 0 =>
                        {
                            tracing::info!(
                                "Retention sweep pruned {} job(s) ({} expired, {} orphan, {} quota file(s); {} file(s) / {} bytes remaining)",
                                report.jobs_pruned,
                                report.expired_files_removed,
                                report.orphan_files_removed,
                                report.quota_files_removed,
                                report.remaining_files,
                                report.remaining_bytes,
                            );
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::warn!("Retention sweep failed: {err}");
                        }
                    }
                }
            }
        }
    });

    let tool_updater = if cfg.tool_update_interval_seconds > 0 {
        let (tool_update_cancel, tool_update_token) = smf_core::core::cancel::cancel_pair();
        let tool_update_task = smf_server::tool_updater::spawn_tool_update_task(
            cfg.ytdlp_path.clone(),
            cfg.gallery_dl_path.clone(),
            Duration::from_secs(cfg.tool_update_interval_seconds),
            tool_update_token,
        );
        tracing::info!(
            "Scheduled automatic tool updates every {}s (yt-dlp, gallery-dl)",
            cfg.tool_update_interval_seconds
        );
        Some((tool_update_cancel, tool_update_task))
    } else {
        tracing::info!("Automatic tool updates disabled (TOOL_UPDATE_INTERVAL_SECONDS=0)");
        None
    };

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("Server running at http://{addr}");

    let app = smf_server::build_router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    retention_cancel.cancel();
    let _ = retention_task.await;
    if let Some((tool_update_cancel, tool_update_task)) = tool_updater {
        tool_update_cancel.cancel();
        let _ = tool_update_task.await;
    }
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
