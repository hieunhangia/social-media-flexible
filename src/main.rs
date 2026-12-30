use std::sync::Arc;
use std::time::Duration;

use social_media_flexible::storage::ObjectStorage;
use tracing_subscriber::EnvFilter;

const ENSURE_BUCKET_ATTEMPTS: usize = 5;
const ENSURE_BUCKET_RETRY_DELAY: Duration = Duration::from_secs(1);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cfg = social_media_flexible::config::AppConfig::from_env()?;
    let store = social_media_flexible::storage::SqliteStore::open(&cfg.db_path)?;
    let recovered = store.mark_interrupted_jobs_failed().await?;
    if recovered > 0 {
        tracing::info!("Marked {recovered} interrupted job(s) as failed");
    }

    tokio::fs::create_dir_all(&cfg.temp_dir).await?;
    let cleaned = social_media_flexible::core::manager::cleanup_temp_dir(&cfg.temp_dir).await;
    if cleaned > 0 {
        tracing::info!("Cleaned up {cleaned} leftover scratch entry(ies)");
    }

    let object_storage: Arc<dyn ObjectStorage> =
        Arc::new(social_media_flexible::storage::S3ObjectStorage::new(&cfg)?);

    let mut last_bucket_err = None;
    for attempt in 1..=ENSURE_BUCKET_ATTEMPTS {
        match object_storage.ensure_bucket().await {
            Ok(()) => {
                last_bucket_err = None;
                tracing::info!(
                    "Connected to object storage '{}' bucket '{}' (TTL: {}s)",
                    cfg.s3_endpoint,
                    cfg.s3_bucket,
                    cfg.file_ttl_seconds
                );
                break;
            }
            Err(err) => {
                tracing::warn!(
                    "Object storage bucket check failed (attempt {attempt}/{ENSURE_BUCKET_ATTEMPTS}): {err}"
                );
                last_bucket_err = Some(err);
                if attempt < ENSURE_BUCKET_ATTEMPTS {
                    tokio::time::sleep(ENSURE_BUCKET_RETRY_DELAY).await;
                }
            }
        }
    }
    if let Some(err) = last_bucket_err {
        return Err(err.into());
    }

    let state = social_media_flexible::api::state::AppState::new(
        cfg.clone(),
        store,
        Arc::clone(&object_storage),
    )?;
    let manager = state.manager.clone();

    match social_media_flexible::core::retention::prune_storage(
        &manager,
        object_storage.as_ref(),
        &cfg.s3_key_prefix,
        cfg.file_ttl_seconds,
        cfg.max_storage_mb,
    )
    .await
    {
        Ok(report)
            if report.expired_objects_removed > 0
                || report.orphan_objects_removed > 0
                || report.quota_objects_removed > 0
                || report.aborted_multipart_uploads > 0
                || report.jobs_pruned > 0 =>
        {
            tracing::info!(
                "Startup retention pruned {} job(s) ({} expired, {} orphan, {} quota object(s), {} multipart(s); {} object(s) / {} bytes remaining)",
                report.jobs_pruned,
                report.expired_objects_removed,
                report.orphan_objects_removed,
                report.quota_objects_removed,
                report.aborted_multipart_uploads,
                report.remaining_objects,
                report.remaining_bytes,
            );
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!("Startup retention sweep failed: {err}");
        }
    }

    let (retention_cancel, retention_token) = social_media_flexible::core::cancel::cancel_pair();
    let retention_manager = manager.clone();
    let retention_storage = Arc::clone(&object_storage);
    let retention_prefix = cfg.s3_key_prefix.clone();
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
                    match social_media_flexible::core::retention::prune_storage(
                        &retention_manager,
                        retention_storage.as_ref(),
                        &retention_prefix,
                        retention_ttl,
                        retention_max_mb,
                    )
                    .await
                    {
                        Ok(report)
                            if report.expired_objects_removed > 0
                                || report.orphan_objects_removed > 0
                                || report.quota_objects_removed > 0
                                || report.aborted_multipart_uploads > 0
                                || report.jobs_pruned > 0 =>
                        {
                            tracing::info!(
                                "Retention sweep pruned {} job(s) ({} expired, {} orphan, {} quota object(s), {} multipart(s); {} object(s) / {} bytes remaining)",
                                report.jobs_pruned,
                                report.expired_objects_removed,
                                report.orphan_objects_removed,
                                report.quota_objects_removed,
                                report.aborted_multipart_uploads,
                                report.remaining_objects,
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

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("Server running at http://{addr}");

    let app = social_media_flexible::build_router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    retention_cancel.cancel();
    let _ = retention_task.await;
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

    tokio::select! {
        _ = ctrl_c => {
            tracing::info!("Received Ctrl+C, shutting down...");
        }
        _ = terminate => {
            tracing::info!("Received SIGTERM, shutting down...");
        }
    }
}
