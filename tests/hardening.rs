use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use social_media_flexible::api::state::AppState;
use social_media_flexible::config::AppConfig;
use social_media_flexible::core::error::AppError;
use social_media_flexible::core::manager::CreateJobInput;
use social_media_flexible::core::manager::JobEvent;
use social_media_flexible::core::manager::cleanup_temp_dir;
use social_media_flexible::core::models::DirectMediaItem;
use social_media_flexible::core::models::JobLane;
use social_media_flexible::core::models::JobPatch;
use social_media_flexible::core::models::JobStatus;
use social_media_flexible::core::models::MediaKind;
use social_media_flexible::core::models::NewJobRecord;
use social_media_flexible::core::models::Platform;
use social_media_flexible::core::models::StoredFile;
use social_media_flexible::core::models::now_epoch_ms;
use social_media_flexible::core::retention::calculate_storage_usage;
use social_media_flexible::core::retention::prune_storage;
use social_media_flexible::storage::InMemoryObjectStorage;
use social_media_flexible::storage::SqliteStore;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use uuid::Uuid;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn make_state(temp_dir: PathBuf, ytdlp_path: String) -> (AppState, Arc<InMemoryObjectStorage>) {
    let storage = Arc::new(InMemoryObjectStorage::new("smf-temp-downloads"));
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        api_token: "hardening-test-token".to_string(),
        temp_dir,
        db_path: PathBuf::from(":memory:"),
        ytdlp_path,
        gallery_dl_path: "definitely-missing-gallery-dl".to_string(),
        ffmpeg_path: "definitely-missing-ffmpeg".to_string(),
        deno_path: "definitely-missing-deno".to_string(),
        allowed_origins: Vec::new(),
        public_base_url: None,
        file_ttl_seconds: 3600,
        cleanup_interval_seconds: 60,
        max_storage_mb: 20480,
        s3_endpoint: "http://memory.local:8333".to_string(),
        s3_public_endpoint: None,
        s3_bucket: "smf-temp-downloads".to_string(),
        s3_region: "us-east-1".to_string(),
        s3_access_key_id: "test-access-key".to_string(),
        s3_secret_access_key: "test-secret-key".to_string(),
        s3_force_path_style: true,
        s3_key_prefix: "jobs".to_string(),
    };
    let store = SqliteStore::open_in_memory().expect("in-memory sqlite");
    let state = AppState::new(config, store, storage.clone()).expect("app state");
    (state, storage)
}

fn is_dir_empty(root: &Path) -> bool {
    let Ok(mut entries) = std::fs::read_dir(root) else {
        return true;
    };
    entries.next().is_none()
}

async fn start_slow_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind slow");
    let addr = listener.local_addr().expect("slow addr");

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut req_buf = [0u8; 2048];
                let Ok(n) = socket.read(&mut req_buf).await else {
                    return;
                };
                let req = String::from_utf8_lossy(&req_buf[..n]);
                if req.starts_with("HEAD ") {
                    let resp = "HTTP/1.1 200 OK\r\nContent-Length: 40960\r\nAccept-Ranges: none\r\nConnection: close\r\n\r\n";
                    let _ = socket.write_all(resp.as_bytes()).await;
                    return;
                }
                let header = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 40960\r\nConnection: close\r\n\r\n";
                if socket.write_all(header.as_bytes()).await.is_err() {
                    return;
                }
                let chunk = vec![b'x'; 1024];
                for _ in 0..40 {
                    if socket.write_all(&chunk).await.is_err() {
                        break;
                    }
                    let _ = socket.flush().await;
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
            });
        }
    });

    (format!("http://{addr}"), handle)
}

#[cfg(unix)]
async fn start_fast_media_server(payload: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fast");
    let addr = listener.local_addr().expect("fast addr");

    let router = Router::new().route(
        "/clip.mp4",
        get(move || {
            let bytes = payload.clone();
            async move {
                (StatusCode::OK, [(header::CONTENT_TYPE, "video/mp4")], bytes).into_response()
            }
        }),
    );

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    (format!("http://{addr}"), handle)
}

#[test]
fn app_config_from_lookup_enforces_token_s3_and_ttl_defaults() {
    let base = |key: &str| match key {
        "API_TOKEN" => Some("super-strong-secret-token-2026".to_owned()),
        "S3_ENDPOINT" => Some("http://seaweedfs:8333/".to_owned()),
        "S3_ACCESS_KEY_ID" => Some("my-access-key".to_owned()),
        "S3_SECRET_ACCESS_KEY" => Some("my-secret-key".to_owned()),
        _ => None,
    };

    for bad in [None, Some(""), Some("   "), Some("change-me-local-token")] {
        let err = AppConfig::from_lookup(|key| {
            if key == "API_TOKEN" {
                bad.map(str::to_owned)
            } else {
                base(key)
            }
        })
        .expect_err("weak or missing API_TOKEN must be rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    for missing in ["S3_ENDPOINT", "S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY"] {
        let err = AppConfig::from_lookup(|key| if key == missing { None } else { base(key) })
            .expect_err("missing S3 env var must be rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    for bad_ttl in ["0", "59", "604801", "not-a-number"] {
        let err = AppConfig::from_lookup(|key| {
            if key == "FILE_TTL_SECONDS" {
                Some(bad_ttl.to_owned())
            } else {
                base(key)
            }
        })
        .expect_err("out-of-range FILE_TTL_SECONDS must be rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    let cfg = AppConfig::from_lookup(base).expect("valid config should succeed");
    assert_eq!(cfg.host, "0.0.0.0");
    assert_eq!(cfg.port, 8787);
    assert_eq!(cfg.api_token, "super-strong-secret-token-2026");
    assert_eq!(cfg.temp_dir, PathBuf::from("/tmp/smf-work"));
    assert_eq!(cfg.db_path, PathBuf::from("/data/social_media_flexible.db"));
    assert_eq!(cfg.s3_endpoint, "http://seaweedfs:8333");
    assert_eq!(cfg.s3_public_endpoint, None);
    assert_eq!(cfg.s3_bucket, "smf-temp-downloads");
    assert_eq!(cfg.s3_region, "us-east-1");
    assert!(cfg.s3_force_path_style);
    assert_eq!(cfg.s3_key_prefix, "jobs");
    assert_eq!(cfg.file_ttl_seconds, 3600);
    assert_eq!(cfg.cleanup_interval_seconds, 60);
    assert_eq!(cfg.max_storage_mb, 20480);
    assert!(cfg.allowed_origins.is_empty());
}

#[tokio::test]
async fn cleanup_temp_dir_removes_all_leftover_entries() {
    let root = TempDir::new("smf-cleanup-test");
    let sub = root.path().join("run_1234_5678");
    std::fs::create_dir_all(&sub).expect("create sub");
    std::fs::write(sub.join("video.mp4.part"), b"part").expect("write part");
    std::fs::write(root.path().join("stray.tmp"), b"tmp").expect("write stray");

    let removed = cleanup_temp_dir(root.path()).await;
    assert_eq!(removed, 2);
    assert!(is_dir_empty(root.path()));
}

#[tokio::test]
async fn shutdown_cancels_inflight_download_and_cleans_temp_dir() {
    let dir = TempDir::new("smf-shutdown-test");
    let temp_dir = dir.path().join("work");
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");

    let (base_url, server_handle) = start_slow_server().await;
    let (state, storage) = make_state(temp_dir.clone(), "missing-yt-dlp".to_string());

    let job = state
        .manager
        .submit_job(CreateJobInput {
            source_url: "https://www.facebook.com/watch/?v=123".to_string(),
            title: Some("slow_shutdown".to_string()),
            direct_items: Some(vec![DirectMediaItem {
                url: format!("{base_url}/slow.mp4"),
                audio_url: None,
                headers: std::collections::HashMap::new(),
                filename_hint: Some("slow.mp4".to_string()),
                media_kind: MediaKind::Video,
                delivery: social_media_flexible::core::models::TrackDelivery::DirectHttp,
            }]),
            cookies: None,
        })
        .await
        .expect("submit slow job");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if !is_dir_empty(&temp_dir) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for active scratch dir"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    state.manager.shutdown().await;
    server_handle.abort();

    assert!(
        is_dir_empty(&temp_dir),
        "expected empty scratch dir after shutdown"
    );
    assert!(
        storage.keys().is_empty(),
        "expected no uploaded objects after canceled shutdown"
    );

    let after = state.manager.get_job(job.id).await.expect("get job");
    assert_eq!(after.status, JobStatus::Canceled);
}

#[cfg(unix)]
#[tokio::test]
async fn rapid_cancel_and_retry_prevents_stale_overwrite() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("smf-cancel-retry-test");
    let temp_dir = dir.path().join("work");
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");

    let (base_url, server_handle) = start_fast_media_server(b"fake-mp4-bytes".to_vec()).await;
    let marker = dir.path().join("first_run_marker");
    let script_path = dir.path().join("mock-yt-dlp.sh");
    let script = format!(
        "#!/usr/bin/env bash\n\
         if [ ! -f '{marker}' ]; then\n\
           touch '{marker}'\n\
           sleep 0.5\n\
           exit 1\n\
         fi\n\
         sleep 0.15\n\
         printf '%s' '{{\"title\":\"retried_clip\",\"ext\":\"mp4\",\"url\":\"{base_url}/clip.mp4\"}}'\n",
        marker = marker.display(),
        base_url = base_url,
    );
    std::fs::write(&script_path, script).expect("write mock yt-dlp");
    let mut perms = std::fs::metadata(&script_path)
        .expect("script meta")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).expect("chmod mock yt-dlp");

    let (state, storage) = make_state(temp_dir.clone(), script_path.to_string_lossy().into_owned());
    let mut rx = state.manager.subscribe();

    let job = state
        .manager
        .submit_job(CreateJobInput {
            source_url: "https://www.tiktok.com/@user/video/42".to_string(),
            title: None,
            direct_items: None,
            cookies: None,
        })
        .await
        .expect("submit ytdlp job");

    let start_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !marker.exists() {
        assert!(
            tokio::time::Instant::now() < start_deadline,
            "timed out waiting for first yt-dlp run to start"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let canceled = state.manager.cancel_job(job.id).await.expect("cancel job");
    assert_eq!(canceled.status, JobStatus::Canceled);
    let retried = state.manager.retry_job(job.id).await.expect("retry job");
    assert_eq!(retried.status, JobStatus::Queued);

    let mut saw_retry_queued = false;
    let mut saw_stale_canceled = false;
    let final_status = loop {
        let evt = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for job event")
            .expect("broadcast recv");
        if let JobEvent::JobUpdated { job: updated } = evt
            && updated.id == job.id
        {
            if updated.status == JobStatus::Queued {
                saw_retry_queued = true;
            } else if saw_retry_queued && updated.status == JobStatus::Canceled {
                saw_stale_canceled = true;
            } else if saw_retry_queued
                && matches!(updated.status, JobStatus::Completed | JobStatus::Failed)
            {
                break updated.status;
            }
        }
    };

    tokio::time::sleep(Duration::from_millis(150)).await;
    server_handle.abort();

    assert!(saw_retry_queued);
    assert!(
        !saw_stale_canceled,
        "stale canceled worker must not overwrite retried job"
    );
    assert_eq!(final_status, JobStatus::Completed);

    let stored = state.manager.get_job(job.id).await.expect("get final job");
    assert_eq!(stored.status, JobStatus::Completed);
    assert_eq!(stored.output_files.len(), 1);
    assert!(storage.contains_key(&stored.output_files[0].object_key));
    assert!(is_dir_empty(&temp_dir));
}

#[tokio::test]
async fn prune_storage_handles_1h_ttl_quota_orphans_active_and_outage_resilience() {
    let dir = TempDir::new("smf-retention-test");
    let temp_dir = dir.path().join("work");
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");

    let (state, storage) = make_state(temp_dir, "definitely-missing-yt-dlp".to_string());
    let store = state.store.clone();
    let mut rx = state.manager.subscribe();
    let now = now_epoch_ms();

    // 1. Expired completed job (expired 5m ago)
    let expired_key = "jobs/expired/000_expired.mp4";
    storage.put_raw(expired_key, vec![1u8; 100 * 1024], "video/mp4", now - 4_000_000);
    let expired_id = Uuid::new_v4();
    store
        .insert_job(NewJobRecord {
            id: expired_id,
            source_url: "https://www.facebook.com/watch/?v=expired".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("Expired".to_string()),
        })
        .await
        .expect("insert expired");
    let expired_at = now - 300_000;
    store
        .update_job(
            expired_id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![StoredFile {
                    object_key: expired_key.to_string(),
                    filename: "expired.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: 100 * 1024,
                    crc32: 1,
                }]),
                expires_at_ms: Some(Some(expired_at)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update expired");

    // 2. Active (uploading) job -> NEVER pruned
    let active_key = "jobs/active/000_active.mp4";
    storage.put_raw(active_key, vec![2u8; 50 * 1024], "video/mp4", now - 7_200_000);
    let active_id = Uuid::new_v4();
    store
        .insert_job(NewJobRecord {
            id: active_id,
            source_url: "https://www.facebook.com/watch/?v=active".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("Active".to_string()),
        })
        .await
        .expect("insert active");
    store
        .update_job(
            active_id,
            JobPatch {
                status: Some(JobStatus::Uploading),
                output_files: Some(vec![StoredFile {
                    object_key: active_key.to_string(),
                    filename: "active.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: 50 * 1024,
                    crc32: 2,
                }]),
                expires_at_ms: Some(Some(now - 3_600_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update active");

    // 3. Old unexpired job (700 KiB, expires in 10m) & new unexpired job (700 KiB, expires in 55m)
    let quota_old_key = "jobs/old/000_old.mp4";
    storage.put_raw(quota_old_key, vec![3u8; 700 * 1024], "video/mp4", now - 3_000_000);
    let quota_old_id = Uuid::new_v4();
    store
        .insert_job(NewJobRecord {
            id: quota_old_id,
            source_url: "https://www.facebook.com/watch/?v=old".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("Old".to_string()),
        })
        .await
        .expect("insert quota old");
    store
        .update_job(
            quota_old_id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![StoredFile {
                    object_key: quota_old_key.to_string(),
                    filename: "old.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: 700 * 1024,
                    crc32: 3,
                }]),
                expires_at_ms: Some(Some(now + 600_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update quota old");

    let quota_new_key = "jobs/new/000_new.mp4";
    storage.put_raw(quota_new_key, vec![4u8; 700 * 1024], "video/mp4", now - 60_000);
    let quota_new_id = Uuid::new_v4();
    store
        .insert_job(NewJobRecord {
            id: quota_new_id,
            source_url: "https://www.facebook.com/watch/?v=new".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("New".to_string()),
        })
        .await
        .expect("insert quota new");
    store
        .update_job(
            quota_new_id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![StoredFile {
                    object_key: quota_new_key.to_string(),
                    filename: "new.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: 700 * 1024,
                    crc32: 4,
                }]),
                expires_at_ms: Some(Some(now + 3_300_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update quota new");

    // 4. Orphan object older than 1h (should be swept) & fresh orphan object (should stay)
    let orphan_old_key = "jobs/orphan/old.mp4";
    storage.put_raw(orphan_old_key, vec![5u8; 10 * 1024], "video/mp4", now - 3_700_000);
    let orphan_fresh_key = "jobs/orphan/fresh.mp4";
    storage.put_raw(orphan_fresh_key, vec![6u8; 10 * 1024], "video/mp4", now - 10_000);

    // 5. Object outside prefix must be untouched
    let outside_key = "other/keep.txt";
    storage.put_raw(outside_key, b"KEEP".to_vec(), "text/plain", now - 99_999_000);

    let (bytes_before, count_before) = calculate_storage_usage(storage.as_ref(), "jobs")
        .await
        .expect("usage");
    assert_eq!(count_before, 6);
    assert_eq!(bytes_before, (100 + 50 + 700 + 700 + 10 + 10) * 1024);

    // S3 outage resilience: if deletes fail, SQLite output_files must NOT be cleared
    storage.set_fail_deletes(true);
    let failed_sweep = prune_storage(&state.manager, storage.as_ref(), "jobs", 3600, 1)
        .await
        .expect("sweep should tolerate delete failures");
    assert_eq!(failed_sweep.jobs_pruned, 0);
    assert_eq!(
        store
            .get_job(expired_id)
            .await
            .expect("get")
            .expect("present")
            .output_files
            .len(),
        1
    );
    storage.set_fail_deletes(false);

    // Real retention sweep (3600s TTL, 1 MiB quota)
    let report = prune_storage(&state.manager, storage.as_ref(), "jobs", 3600, 1)
        .await
        .expect("prune storage");
    assert_eq!(report.expired_objects_removed, 1);
    assert_eq!(report.quota_objects_removed, 1);
    assert_eq!(report.orphan_objects_removed, 1);
    assert_eq!(report.jobs_pruned, 2);
    assert_eq!(report.remaining_objects, 3);
    assert_eq!(report.remaining_bytes, (50 + 700 + 10) * 1024);

    assert!(!storage.contains_key(expired_key));
    assert!(!storage.contains_key(quota_old_key));
    assert!(!storage.contains_key(orphan_old_key));
    assert!(storage.contains_key(quota_new_key));
    assert!(storage.contains_key(active_key));
    assert!(storage.contains_key(orphan_fresh_key));
    assert!(storage.contains_key(outside_key));

    // Expired job cleared output_files while preserving expires_at_ms for UI notice
    let expired_after = store
        .get_job(expired_id)
        .await
        .expect("get expired")
        .expect("present");
    assert!(expired_after.output_files.is_empty());
    assert_eq!(expired_after.expires_at_ms, Some(expired_at));

    let mut updated_ids = Vec::new();
    while let Ok(evt) = rx.try_recv() {
        if let JobEvent::JobUpdated { job } = evt {
            updated_ids.push(job.id);
        }
    }
    assert!(updated_ids.contains(&expired_id));
    assert!(updated_ids.contains(&quota_old_id));
}
