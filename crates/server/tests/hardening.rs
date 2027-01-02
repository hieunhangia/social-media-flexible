use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use smf_core::core::error::AppError;
use smf_core::core::manager::CreateJobInput;
use smf_core::core::manager::JobEvent;
use smf_core::core::manager::cleanup_temp_dir;
use smf_core::core::models::JobLane;
use smf_core::core::models::JobPatch;
use smf_core::core::models::JobStatus;
use smf_core::core::models::MediaKind;
use smf_core::core::models::NewJobRecord;
use smf_core::core::models::Platform;
use smf_core::core::models::StoredFile;
use smf_core::core::models::now_epoch_ms;
use smf_core::core::retention::calculate_storage_usage;
use smf_core::core::retention::prune_storage;
use smf_core::storage::BoxFuture;
use smf_core::storage::FileStorage;
use smf_core::storage::LocalFileStorage;
use smf_core::storage::OpenedFile;
use smf_core::storage::StorageInfo;
use smf_core::storage::StoredFileSummary;
use smf_server::api::state::AppState;
use smf_server::db::MemoryServerStore;
use smf_server::db::ServerStore;
use smf_core::storage::JobStore;
use smf_server::config::AppConfig;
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

#[derive(Clone)]
struct FaultInjectStorage {
    inner: LocalFileStorage,
    fail_deletes: Arc<AtomicBool>,
}

impl FaultInjectStorage {
    fn new(root_dir: PathBuf) -> Self {
        Self {
            inner: LocalFileStorage::new(root_dir),
            fail_deletes: Arc::new(AtomicBool::new(false)),
        }
    }

    fn set_fail_deletes(&self, fail: bool) {
        self.fail_deletes.store(fail, Ordering::Relaxed);
    }

    fn write_raw(&self, key: &str, bytes: &[u8], age_ms: u64) {
        let dest = self.inner.resolve_key(key).expect("resolve key");
        std::fs::create_dir_all(dest.parent().expect("parent")).expect("create parent");
        std::fs::write(&dest, bytes).expect("write raw file");
        let modified = std::time::SystemTime::now() - Duration::from_millis(age_ms);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&dest)
            .expect("open for mtime");
        file.set_modified(modified).expect("set mtime");
    }

    fn contains_key(&self, key: &str) -> bool {
        self.inner.resolve_key(key).is_ok_and(|p| p.exists())
    }
}

impl FileStorage for FaultInjectStorage {
    fn init(&self) -> BoxFuture<'_, Result<(), AppError>> {
        self.inner.init()
    }

    fn health_check(&self) -> BoxFuture<'_, StorageInfo> {
        self.inner.health_check()
    }

    fn commit_file(&self, key: &str, source_path: &Path) -> BoxFuture<'_, Result<u64, AppError>> {
        self.inner.commit_file(key, source_path)
    }

    fn commit_file_unique(
        &self,
        preferred_key: &str,
        source_path: &Path,
    ) -> BoxFuture<'_, Result<(String, u64), AppError>> {
        self.inner.commit_file_unique(preferred_key, source_path)
    }

    fn open_file(
        &self,
        key: &str,
        range: Option<&str>,
    ) -> BoxFuture<'_, Result<OpenedFile, AppError>> {
        self.inner.open_file(key, range)
    }

    fn delete_files(&self, keys: &[String]) -> BoxFuture<'_, Result<usize, AppError>> {
        if self.fail_deletes.load(Ordering::Relaxed) {
            return Box::pin(async { Err(AppError::Storage("simulated delete failure".to_owned())) });
        }
        self.inner.delete_files(keys)
    }

    fn list_files(&self) -> BoxFuture<'_, Result<Vec<StoredFileSummary>, AppError>> {
        self.inner.list_files()
    }

    fn compute_crc32(&self, key: &str) -> BoxFuture<'_, Result<u32, AppError>> {
        self.inner.compute_crc32(key)
    }
}

fn make_state(
    temp_dir: PathBuf,
    storage_dir: PathBuf,
    ytdlp_path: String,
) -> (AppState, Arc<FaultInjectStorage>) {
    std::fs::create_dir_all(&storage_dir).expect("create storage dir");
    let storage = Arc::new(FaultInjectStorage::new(storage_dir.clone()));
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: "hardening-test-session-secret-012345".to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir,
        storage_dir,
        ytdlp_path,
        gallery_dl_path: "definitely-missing-gallery-dl".to_string(),
        ffmpeg_path: "definitely-missing-ffmpeg".to_string(),
        deno_path: "definitely-missing-deno".to_string(),
        ytdlp: Default::default(),
        allowed_origins: Vec::new(),
        public_base_url: None,
        file_ttl_seconds: 3600,
        cleanup_interval_seconds: 60,
        tool_update_interval_seconds: 0,
        max_storage_mb: 20480,
    };
    let state = AppState::new(config, Arc::new(MemoryServerStore::new()) as Arc<dyn ServerStore>, storage.clone()).expect("app state");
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
fn app_config_from_lookup_derives_data_dir_and_rejects_overlapping_paths() {
    let base = |key: &str| match key {
        "SESSION_SECRET" => Some("super-strong-secret-token-2026".to_owned()),
        "GOOGLE_CLIENT_ID" => Some("google-cid".to_owned()),
        "GOOGLE_CLIENT_SECRET" => Some("google-csecret".to_owned()),
        _ => None,
    };

    for bad in [None, Some(""), Some("   "), Some("short"), Some("change-me-session-secret")] {
        let err = AppConfig::from_lookup(|key| {
            if key == "SESSION_SECRET" {
                bad.map(str::to_owned)
            } else {
                base(key)
            }
        })
        .expect_err("weak or missing SESSION_SECRET must be rejected");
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
    assert_eq!(cfg.session_secret, "super-strong-secret-token-2026");
    assert_eq!(cfg.temp_dir, PathBuf::from("/data/work"));
    assert_eq!(cfg.storage_dir, PathBuf::from("/data/files"));
    assert_eq!(cfg.file_ttl_seconds, 3600);
    assert_eq!(cfg.cleanup_interval_seconds, 60);
    assert_eq!(cfg.max_storage_mb, 20480);
    assert!(cfg.allowed_origins.is_empty());

    // Custom DATA_DIR propagates to derived paths
    let custom = AppConfig::from_lookup(|key| match key {
        "DATA_DIR" => Some("/srv/smf".to_owned()),
        _ => base(key),
    })
    .expect("custom data dir");
    assert_eq!(custom.temp_dir, PathBuf::from("/srv/smf/work"));
    assert_eq!(custom.storage_dir, PathBuf::from("/srv/smf/files"));

    // Reject equal or nested TEMP_DIR / STORAGE_DIR
    let invalid_cases = [
        ("/data/same", "/data/same"),
        ("/data/work", "/data/work/files"),
        ("/data/files/work", "/data/files"),
        ("/data/a/../work", "/data/work"),
    ];
    for (temp, storage) in invalid_cases {
        let err = AppConfig::from_lookup(|key| match key {
            "TEMP_DIR" => Some(temp.to_owned()),
            "STORAGE_DIR" => Some(storage.to_owned()),
            _ => base(key),
        })
        .expect_err("overlapping paths must be rejected");
        assert!(
            matches!(err, AppError::BadRequest(_)),
            "expected BadRequest for temp={temp} storage={storage}"
        );
    }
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
    let storage_dir = dir.path().join("files");
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");

    let (base_url, server_handle) = start_slow_server().await;
    let (state, storage) = make_state(temp_dir.clone(), storage_dir, "missing-yt-dlp".to_string());

    let job = state
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: format!("{base_url}/slow.mp4"),
            title: Some("slow_shutdown".to_string()),
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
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
        storage.list_files().await.expect("list").is_empty(),
        "expected no committed files after canceled shutdown"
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
    let storage_dir = dir.path().join("files");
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

    let (state, storage) = make_state(
        temp_dir.clone(),
        storage_dir,
        script_path.to_string_lossy().into_owned(),
    );
    let mut rx = state.manager.subscribe();

    let job = state
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: "https://www.tiktok.com/@user/video/42".to_string(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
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
    let retried = state.manager.retry_job(job.id, None).await.expect("retry job");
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
    assert!(storage.contains_key(&stored.output_files[0].storage_key));
    assert!(is_dir_empty(&temp_dir));
}

#[tokio::test]
async fn prune_storage_handles_1h_ttl_quota_orphans_active_and_outage_resilience() {
    let dir = TempDir::new("smf-retention-test");
    let temp_dir = dir.path().join("work");
    let storage_dir = dir.path().join("files");
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");

    let (state, storage) = make_state(
        temp_dir.clone(),
        storage_dir.clone(),
        "definitely-missing-yt-dlp".to_string(),
    );
    let store: Arc<dyn JobStore> = state.db.clone();
    let mut rx = state.manager.subscribe();
    let now = now_epoch_ms();

    // 1. Expired completed job (expired 5m ago)
    let expired_key = "expired/000_expired.mp4";
    storage.write_raw(expired_key, &vec![1u8; 100 * 1024], 4_000_000);
    let expired_id = Uuid::new_v4();
    store
        .insert_job(NewJobRecord {
            owner_id: None,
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
                    storage_key: expired_key.to_string(),
                    filename: "expired.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: 100 * 1024,
                    crc32: None,
                }]),
                expires_at_ms: Some(Some(expired_at)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update expired");

    // 2. Active (remuxing) job -> NEVER pruned
    let active_key = "active/000_active.mp4";
    storage.write_raw(active_key, &vec![2u8; 50 * 1024], 7_200_000);
    let active_id = Uuid::new_v4();
    store
        .insert_job(NewJobRecord {
            owner_id: None,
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
                status: Some(JobStatus::Remuxing),
                output_files: Some(vec![StoredFile {
                    storage_key: active_key.to_string(),
                    filename: "active.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: 50 * 1024,
                    crc32: None,
                }]),
                expires_at_ms: Some(Some(now - 3_600_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update active");

    // 3. Old unexpired job (700 KiB, expires in 10m) & new unexpired job (700 KiB, expires in 55m)
    let quota_old_key = "old/000_old.mp4";
    storage.write_raw(quota_old_key, &vec![3u8; 700 * 1024], 3_000_000);
    let quota_old_id = Uuid::new_v4();
    store
        .insert_job(NewJobRecord {
            owner_id: None,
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
                    storage_key: quota_old_key.to_string(),
                    filename: "old.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: 700 * 1024,
                    crc32: None,
                }]),
                expires_at_ms: Some(Some(now + 600_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update quota old");

    let quota_new_key = "new/000_new.mp4";
    storage.write_raw(quota_new_key, &vec![4u8; 700 * 1024], 60_000);
    let quota_new_id = Uuid::new_v4();
    store
        .insert_job(NewJobRecord {
            owner_id: None,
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
                    storage_key: quota_new_key.to_string(),
                    filename: "new.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: 700 * 1024,
                    crc32: None,
                }]),
                expires_at_ms: Some(Some(now + 3_300_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update quota new");

    // 4. Orphan file older than 1h (should be swept) & fresh orphan file (should stay)
    let orphan_old_key = "orphan/old.mp4";
    storage.write_raw(orphan_old_key, &vec![5u8; 10 * 1024], 3_700_000);
    let orphan_fresh_key = "orphan/fresh.mp4";
    storage.write_raw(orphan_fresh_key, &vec![6u8; 10 * 1024], 10_000);

    // 5. Fresh failed job (kept) & stale failed job with checkpoint dir (evicted)
    let fresh_failed_id = Uuid::new_v4();
    store
        .insert_job(NewJobRecord {
            owner_id: None,
            id: fresh_failed_id,
            source_url: "https://www.youtube.com/watch?v=freshfail".to_string(),
            platform: Platform::Youtube,
            lane: JobLane::Server,
            media_kind: MediaKind::Video,
            title: Some("Fresh Failed".to_string()),
        })
        .await
        .expect("insert fresh failed");
    store
        .update_job(
            fresh_failed_id,
            JobPatch {
                status: Some(JobStatus::Failed),
                error_message: Some(Some("temporary error".to_string())),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update fresh failed");

    let stale_failed_id = Uuid::new_v4();
    let stale_short: String = stale_failed_id
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect();
    let stale_work_dir = temp_dir.join(format!("job_{stale_short}"));
    std::fs::create_dir_all(&stale_work_dir).expect("create stale checkpoint dir");
    std::fs::write(stale_work_dir.join("part.tmp"), b"checkpoint").expect("write checkpoint");
    store
        .insert_job(NewJobRecord {
            owner_id: None,
            id: stale_failed_id,
            source_url: "https://www.youtube.com/watch?v=stalefail".to_string(),
            platform: Platform::Youtube,
            lane: JobLane::Server,
            media_kind: MediaKind::Video,
            title: Some("Stale Failed".to_string()),
        })
        .await
        .expect("insert stale failed");
    store
        .update_job(
            stale_failed_id,
            JobPatch {
                status: Some(JobStatus::Failed),
                error_message: Some(Some("old error".to_string())),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update stale failed");

    // Hidden temp files are ignored by list_files
    storage.write_raw(".tmp_in_progress", b"hidden", 3_700_000);

    let (bytes_before, count_before) = calculate_storage_usage(storage.as_ref())
        .await
        .expect("usage");
    assert_eq!(count_before, 6);
    assert_eq!(bytes_before, (100 + 50 + 700 + 700 + 10 + 10) * 1024);

    // Delete failure resilience: store entry must NOT be evicted
    storage.set_fail_deletes(true);
    let failed_sweep = prune_storage(&state.manager, storage.as_ref(), 3600, 1)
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
    let report = prune_storage(&state.manager, storage.as_ref(), 3600, 1)
        .await
        .expect("prune storage");
    assert_eq!(report.expired_files_removed, 1);
    assert_eq!(report.quota_files_removed, 1);
    assert_eq!(report.orphan_files_removed, 1);
    assert_eq!(report.jobs_pruned, 2);
    assert_eq!(report.remaining_files, 3);
    assert_eq!(report.remaining_bytes, (50 + 700 + 10) * 1024);

    assert!(!storage.contains_key(expired_key));
    assert!(!storage_dir.join("expired").exists()); // empty parent pruned
    assert!(!storage.contains_key(quota_old_key));
    assert!(!storage_dir.join("old").exists());
    assert!(!storage.contains_key(orphan_old_key));
    assert!(storage.contains_key(quota_new_key));
    assert!(storage.contains_key(active_key));
    assert!(storage.contains_key(orphan_fresh_key));

    // Expired & quota-evicted jobs preserve history rows with output_files cleared
    let expired_after = store
        .get_job(expired_id)
        .await
        .expect("get expired")
        .expect("expired history row must be preserved");
    assert!(expired_after.output_files.is_empty());
    let quota_old_after = store
        .get_job(quota_old_id)
        .await
        .expect("get quota old")
        .expect("quota evicted history row must be preserved");
    assert!(quota_old_after.output_files.is_empty());
    assert!(
        store
            .get_job(fresh_failed_id)
            .await
            .expect("get fresh failed")
            .is_some()
    );
    assert!(store.get_job(active_id).await.expect("get active").is_some());

    // Zero-TTL pass cleans stale scratch/checkpoint dirs while preserving DB history rows
    let _report_stale = prune_storage(&state.manager, storage.as_ref(), 0, 0)
        .await
        .expect("prune stale terminal");
    assert!(
        store
            .get_job(stale_failed_id)
            .await
            .expect("get stale failed")
            .is_some()
    );
    assert!(
        !stale_work_dir.exists(),
        "expected stale failed checkpoint dir to be cleaned up"
    );
    assert!(
        store
            .get_job(active_id)
            .await
            .expect("get active after stale sweep")
            .is_some()
    );

    let mut updated_jobs = Vec::new();
    while let Ok(evt) = rx.try_recv() {
        if let JobEvent::JobUpdated { job } = evt {
            updated_jobs.push(job);
        }
    }
    let expired_evt = updated_jobs
        .iter()
        .find(|j| j.id == expired_id)
        .expect("expired JobUpdated event");
    assert!(expired_evt.output_files.is_empty());
    assert_eq!(expired_evt.expires_at_ms, Some(expired_at));
    assert!(updated_jobs.iter().any(|j| j.id == quota_old_id && j.output_files.is_empty()));
}

#[test]
fn app_config_parses_and_validates_youtube_env_vars() {
    let cfg = AppConfig::from_lookup(|key| match key {
        "SESSION_SECRET" => Some("super-strong-secret-key-2026".to_owned()),
        "GOOGLE_CLIENT_ID" => Some("cid".to_owned()),
        "GOOGLE_CLIENT_SECRET" => Some("csecret".to_owned()),
        "YOUTUBE_PLAYER_CLIENTS" => Some("tv_downgraded,web".to_owned()),
        _ => None,
    })
    .expect("valid youtube env vars");

    assert_eq!(cfg.ytdlp.cookies, None);
    assert_eq!(
        cfg.ytdlp.pot_provider_url.as_deref(),
        Some("http://bgutil-provider:4416")
    );
    assert_eq!(
        cfg.ytdlp.youtube_player_clients.as_deref(),
        Some("tv_downgraded,web")
    );
    assert_eq!(cfg.to_engine_config().ytdlp, cfg.ytdlp);
}

#[cfg(unix)]
#[tokio::test]
async fn youtube_job_waits_for_available_at_and_falls_back_on_403_and_skips_gallery_dl() {
    use std::os::unix::fs::PermissionsExt;

    async fn wait_terminal(manager: &smf_core::JobManager, id: Uuid) -> smf_core::core::models::Job {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let job = manager.get_job(id).await.expect("get job");
            if matches!(
                job.status,
                JobStatus::Completed | JobStatus::Failed | JobStatus::Canceled
            ) {
                return job;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for job {id} (status={:?})",
                job.status
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    // 1. available_at wait + Tier-1 success
    let dir = TempDir::new("smf-yt-e2e");
    let temp_dir = dir.path().join("work");
    let storage_dir = dir.path().join("files");
    std::fs::create_dir_all(&temp_dir).expect("temp");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = Router::new()
        .route(
            "/ok.mp4",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "video/mp4")],
                    b"YT_TIER1_BYTES".to_vec(),
                )
                    .into_response()
            }),
        )
        .route(
            "/forbid.mp4",
            get(|| async { StatusCode::FORBIDDEN.into_response() }),
        );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let avail_ts = (now_epoch_ms() / 1000) + 1;
    let ytdlp_ok = dir.path().join("yt-ok.sh");
    std::fs::write(
        &ytdlp_ok,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '{{\"title\":\"YT Wait\",\"ext\":\"mp4\",\"url\":\"http://{addr}/ok.mp4\",\"available_at\":{avail_ts}}}'\n"
        ),
    )
    .expect("write ok");
    let mut perms = std::fs::metadata(&ytdlp_ok).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&ytdlp_ok, perms).expect("chmod");

    let (state1, storage1) = make_state(
        temp_dir.clone(),
        storage_dir.clone(),
        ytdlp_ok.to_string_lossy().into_owned(),
    );
    let started = std::time::Instant::now();
    let job1 = state1
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: "https://www.youtube.com/watch?v=wait1".to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit wait job");
    let done1 = wait_terminal(&state1.manager, job1.id).await;
    assert_eq!(done1.status, JobStatus::Completed);
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "expected available_at wait before Tier-1 fetch"
    );
    assert_eq!(done1.output_files.len(), 1);
    assert!(storage1.contains_key(&done1.output_files[0].storage_key));

    // 2. Tier-1 returns 403 -> automatic Tier-2 native yt-dlp fallback succeeds
    let ytdlp_fb = dir.path().join("yt-fb.sh");
    std::fs::write(
        &ytdlp_fb,
        format!(
            "#!/usr/bin/env bash\n\
             set -eu\n\
             if [[ \"$*\" == *\"--dump-single-json\"* ]]; then\n\
               printf '%s' '{{\"title\":\"YT Fallback\",\"ext\":\"mp4\",\"url\":\"http://{addr}/forbid.mp4\"}}'\n\
               exit 0\n\
             fi\n\
             out_tmpl=\"\"\n\
             prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"-o\" ]; then out_tmpl=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             out_file=\"$(dirname \"$out_tmpl\")/media.mkv\"\n\
             mkdir -p \"$(dirname \"$out_file\")\"\n\
             printf 'YT_TIER2_BYTES' > \"$out_file\"\n\
             echo \"SMF_FILE|$out_file\"\n"
        ),
    )
    .expect("write fb");
    let mut fperms = std::fs::metadata(&ytdlp_fb).expect("meta").permissions();
    fperms.set_mode(0o755);
    std::fs::set_permissions(&ytdlp_fb, fperms).expect("chmod");

    let (state2, storage2) = make_state(
        dir.path().join("work2"),
        dir.path().join("files2"),
        ytdlp_fb.to_string_lossy().into_owned(),
    );
    let job2 = state2
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: "https://youtu.be/fb403".to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit fb job");
    let done2 = wait_terminal(&state2.manager, job2.id).await;
    assert_eq!(done2.status, JobStatus::Completed, "err={:?}", done2.error_message);
    assert_eq!(done2.output_files.len(), 1);
    assert_eq!(done2.output_files[0].filename, "YT_Fallback.mkv");
    assert!(storage2.contains_key(&done2.output_files[0].storage_key));

    // 3. YouTube bot-check failure skips gallery-dl completely
    let gdl_marker = dir.path().join("gdl_called");
    let ytdlp_bot = dir.path().join("yt-bot.sh");
    let gdl_spy = dir.path().join("gdl-spy.sh");
    std::fs::write(
        &ytdlp_bot,
        "#!/usr/bin/env bash\necho \"ERROR: [youtube] Sign in to confirm you're not a bot\" >&2\nexit 1\n",
    )
    .expect("write bot");
    std::fs::write(
        &gdl_spy,
        format!("#!/usr/bin/env bash\ntouch '{}'\nexit 1\n", gdl_marker.display()),
    )
    .expect("write spy");
    for p in [&ytdlp_bot, &gdl_spy] {
        let mut mp = std::fs::metadata(p).expect("meta").permissions();
        mp.set_mode(0o755);
        std::fs::set_permissions(p, mp).expect("chmod");
    }

    let storage3 = Arc::new(FaultInjectStorage::new(dir.path().join("files3")));
    std::fs::create_dir_all(dir.path().join("files3")).expect("files3");
    let cfg3 = AppConfig {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: "hardening-test-session-secret-012345".to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir: dir.path().join("work3"),
        storage_dir: dir.path().join("files3"),
        ytdlp_path: ytdlp_bot.to_string_lossy().into_owned(),
        gallery_dl_path: gdl_spy.to_string_lossy().into_owned(),
        ffmpeg_path: "missing-ffmpeg".to_owned(),
        deno_path: "missing-deno".to_owned(),
        ytdlp: Default::default(),
        allowed_origins: Vec::new(),
        public_base_url: None,
        file_ttl_seconds: 3600,
        cleanup_interval_seconds: 60,
        tool_update_interval_seconds: 0,
        max_storage_mb: 20480,
    };
    let state3 = AppState::new(cfg3, Arc::new(MemoryServerStore::new()) as Arc<dyn ServerStore>, storage3).expect("state3");
    let job3 = state3
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: "https://www.youtube.com/watch?v=bot".to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit bot job");
    let done3 = wait_terminal(&state3.manager, job3.id).await;
    assert_eq!(done3.status, JobStatus::Failed);
    assert!(!gdl_marker.exists(), "gallery-dl must not be invoked for YouTube");
    let err_msg = done3.error_message.unwrap_or_default();
    assert!(err_msg.contains("not a bot"));
    assert!(!err_msg.contains("gallery-dl"));

    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn tiktok_job_sends_decoded_cookies_falls_back_on_403_recovers_direct_and_upgrades_slideshow()
{
    use std::os::unix::fs::PermissionsExt;

    async fn wait_terminal(manager: &smf_core::JobManager, id: Uuid) -> smf_core::core::models::Job {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let job = manager.get_job(id).await.expect("get job");
            if matches!(
                job.status,
                JobStatus::Completed | JobStatus::Failed | JobStatus::Canceled
            ) {
                return job;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for job {id} (status={:?})",
                job.status
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    let dir = TempDir::new("smf-tt-e2e");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = Router::new()
        .route(
            "/cookie-gated.mp4",
            get(|headers: axum::http::HeaderMap| async move {
                let ok = headers
                    .get(header::COOKIE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|c| c.contains("tt_chain_token=abc+def=="));
                if ok {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "video/mp4")],
                        b"TT_COOKIE_OK_BYTES".to_vec(),
                    )
                        .into_response()
                } else {
                    StatusCode::FORBIDDEN.into_response()
                }
            }),
        )
        .route(
            "/forbid.mp4",
            get(|| async { StatusCode::FORBIDDEN.into_response() }),
        )
        .route(
            "/slide1.jpg",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "image/jpeg")],
                    b"SLIDE1_BYTES".to_vec(),
                )
                    .into_response()
            }),
        )
        .route(
            "/slide2.jpg",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "image/jpeg")],
                    b"SLIDE2_BYTES".to_vec(),
                )
                    .into_response()
            }),
        );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // 1. Server-lane TikTok sends unquoted Cookie header -> Tier-1 succeeds
    let tt_cookie_str =
        r#"tt_chain_token=\"abc+def==\"; Domain=127.0.0.1; Path=/; Expires=4102444800"#;
    let yt_cookie = dir.path().join("tt-cookie.sh");
    std::fs::write(
        &yt_cookie,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '{{\"title\":\"TT Cookie\",\"ext\":\"mp4\",\"url\":\"http://{addr}/cookie-gated.mp4\",\"cookies\":\"{tt_cookie_str}\"}}'\n"
        ),
    )
    .expect("write tt-cookie");
    let mut cperms = std::fs::metadata(&yt_cookie).expect("meta").permissions();
    cperms.set_mode(0o755);
    std::fs::set_permissions(&yt_cookie, cperms).expect("chmod");

    let (state1, storage1) = make_state(
        dir.path().join("work1"),
        dir.path().join("files1"),
        yt_cookie.to_string_lossy().into_owned(),
    );
    let job1 = state1
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: "https://www.tiktok.com/@u/video/111".to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit tt cookie job");
    let done1 = wait_terminal(&state1.manager, job1.id).await;
    assert_eq!(done1.status, JobStatus::Completed, "err={:?}", done1.error_message);
    assert_eq!(done1.output_files.len(), 1);
    assert!(storage1.contains_key(&done1.output_files[0].storage_key));

    // 2. Server-lane TikTok Tier-1 returns 403 -> automatic Tier-2 native yt-dlp fallback succeeds
    let yt_fb = dir.path().join("tt-fb.sh");
    std::fs::write(
        &yt_fb,
        format!(
            "#!/usr/bin/env bash\n\
             set -eu\n\
             if [[ \"$*\" == *\"--dump-single-json\"* ]]; then\n\
               printf '%s' '{{\"title\":\"TT Fallback\",\"ext\":\"mp4\",\"url\":\"http://{addr}/forbid.mp4\"}}'\n\
               exit 0\n\
             fi\n\
             out_tmpl=\"\"\n\
             prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"-o\" ]; then out_tmpl=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             out_file=\"$(dirname \"$out_tmpl\")/media.mp4\"\n\
             mkdir -p \"$(dirname \"$out_file\")\"\n\
             printf 'TT_TIER2_BYTES' > \"$out_file\"\n\
             echo \"SMF_FILE|$out_file\"\n"
        ),
    )
    .expect("write tt-fb");
    let mut fperms = std::fs::metadata(&yt_fb).expect("meta").permissions();
    fperms.set_mode(0o755);
    std::fs::set_permissions(&yt_fb, fperms).expect("chmod");

    let (state2, storage2) = make_state(
        dir.path().join("work2"),
        dir.path().join("files2"),
        yt_fb.to_string_lossy().into_owned(),
    );
    let job2 = state2
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: "https://www.tiktok.com/@u/video/222".to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit tt fb job");
    let done2 = wait_terminal(&state2.manager, job2.id).await;
    assert_eq!(done2.status, JobStatus::Completed, "err={:?}", done2.error_message);
    assert_eq!(done2.output_files.len(), 1);
    assert_eq!(done2.output_files[0].filename, "TT_Fallback.mp4");
    assert!(storage2.contains_key(&done2.output_files[0].storage_key));

    // 3. TikTok /video/ slideshow audio-only -> opportunistic gallery-dl upgrade to image album
    let yt_audio = dir.path().join("tt-audio.sh");
    let gdl_slides = dir.path().join("gdl-slides.sh");
    std::fs::write(
        &yt_audio,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '{{\"title\":\"TT Audio Only\",\"ext\":\"mp3\",\"vcodec\":\"none\",\"acodec\":\"mp3\",\"url\":\"http://{addr}/forbid.mp4\"}}'\n"
        ),
    )
    .expect("write tt-audio");
    std::fs::write(
        &gdl_slides,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '[[2,{{\"title\":\"TT Slideshow\"}}],[3,\"http://{addr}/slide1.jpg\",{{\"extension\":\"jpg\"}}],[3,\"http://{addr}/slide2.jpg\",{{\"extension\":\"jpg\"}}]]'\n"
        ),
    )
    .expect("write gdl-slides");
    for p in [&yt_audio, &gdl_slides] {
        let mut mp = std::fs::metadata(p).expect("meta").permissions();
        mp.set_mode(0o755);
        std::fs::set_permissions(p, mp).expect("chmod");
    }

    let storage4 = Arc::new(FaultInjectStorage::new(dir.path().join("files4")));
    std::fs::create_dir_all(dir.path().join("files4")).expect("files4");
    let cfg4 = AppConfig {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: "hardening-test-session-secret-012345".to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir: dir.path().join("work4"),
        storage_dir: dir.path().join("files4"),
        ytdlp_path: yt_audio.to_string_lossy().into_owned(),
        gallery_dl_path: gdl_slides.to_string_lossy().into_owned(),
        ffmpeg_path: "missing-ffmpeg".to_owned(),
        deno_path: "missing-deno".to_owned(),
        ytdlp: Default::default(),
        allowed_origins: Vec::new(),
        public_base_url: None,
        file_ttl_seconds: 3600,
        cleanup_interval_seconds: 60,
        tool_update_interval_seconds: 0,
        max_storage_mb: 20480,
    };
    let state4 = AppState::new(cfg4, Arc::new(MemoryServerStore::new()) as Arc<dyn ServerStore>, storage4.clone()).expect("state4");
    let job4 = state4
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: "https://www.tiktok.com/@u/video/444".to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit slideshow job");
    let done4 = wait_terminal(&state4.manager, job4.id).await;
    assert_eq!(done4.status, JobStatus::Completed, "err={:?}", done4.error_message);
    assert_eq!(done4.media_kind, MediaKind::Album);
    assert_eq!(done4.output_files.len(), 2);
    for f in &done4.output_files {
        assert!(storage4.contains_key(&f.storage_key));
    }

    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn inspect_cache_and_routing_for_tiktok_slideshow_ig_post_and_fb_mixed_post() {
    use std::os::unix::fs::PermissionsExt as _;
    use smf_core::core::manager::InspectInput;

    async fn wait_terminal(manager: &smf_core::JobManager, id: Uuid) -> smf_core::core::models::Job {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let job = manager.get_job(id).await.expect("get job");
            if matches!(
                job.status,
                JobStatus::Completed | JobStatus::Failed | JobStatus::Canceled
            ) {
                return job;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for job {id} (status={:?})",
                job.status
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    let dir = TempDir::new("smf-routing-matrix");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = Router::new()
        .route(
            "/slide1.jpg",
            get(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], b"JPG1".to_vec()) }),
        )
        .route(
            "/slide2.jpg",
            get(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], b"JPG2".to_vec()) }),
        )
        .route(
            "/vid.mp4",
            get(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "video/mp4")], b"MP4V".to_vec()) }),
        )
        .route(
            "/audio.m4a",
            get(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "audio/mp4")], b"M4AA".to_vec()) }),
        );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let chmod = |p: &Path| {
        let mut perms = std::fs::metadata(p).expect("stat").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(p, perms).expect("chmod");
    };

    // 1. Inspect then submit TikTok slideshow must NOT poison inspect_cache with audio-only JSON
    let tt_yt = dir.path().join("tt-yt.sh");
    let tt_gdl = dir.path().join("tt-gdl.sh");
    std::fs::write(
        &tt_yt,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '{{\"title\":\"TT Audio\",\"ext\":\"m4a\",\"format_id\":\"a1\",\"vcodec\":\"none\",\"acodec\":\"aac\",\"url\":\"http://{addr}/audio.m4a\"}}'\n"
        ),
    )
    .expect("write tt-yt");
    std::fs::write(
        &tt_gdl,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '[[2,{{\"title\":\"TT Slides\"}}],[3,\"http://{addr}/slide1.jpg\",{{\"extension\":\"jpg\"}}],[3,\"http://{addr}/slide2.jpg\",{{\"extension\":\"jpg\"}}]]'\n"
        ),
    )
    .expect("write tt-gdl");
    chmod(&tt_yt);
    chmod(&tt_gdl);

    let storage1 = Arc::new(FaultInjectStorage::new(dir.path().join("files1")));
    std::fs::create_dir_all(dir.path().join("files1")).expect("files1");
    let state1 = AppState::new(AppConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: "hardening-test-session-secret-012345".to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
            temp_dir: dir.path().join("work1"),
            storage_dir: dir.path().join("files1"),
            ytdlp_path: tt_yt.to_string_lossy().into_owned(),
            gallery_dl_path: tt_gdl.to_string_lossy().into_owned(),
            ffmpeg_path: "missing-ffmpeg".to_owned(),
            deno_path: "missing-deno".to_owned(),
            ytdlp: Default::default(),
            allowed_origins: Vec::new(),
            public_base_url: None,
            file_ttl_seconds: 3600,
            cleanup_interval_seconds: 60,
            tool_update_interval_seconds: 0,
            max_storage_mb: 20480,
        }, Arc::new(MemoryServerStore::new()) as Arc<dyn ServerStore>, storage1.clone())
    .expect("state1");

    let tt_url = "https://www.tiktok.com/@u/video/9001";
    let inspected_tt = state1
        .manager
        .inspect_url(InspectInput {
            source_url: tt_url.to_owned(),
            cookies: None,
            referer: None,
            origin: None,
        })
        .await
        .expect("inspect tt");
    assert_eq!(inspected_tt.media_kind, MediaKind::Album);
    assert_eq!(inspected_tt.item_count, 2);
    assert!(inspected_tt.audio_options.is_empty());
    assert!(inspected_tt.default_audio_id.is_none());

    let tt_job = state1
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: tt_url.to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit tt");
    let tt_done = wait_terminal(&state1.manager, tt_job.id).await;
    assert_eq!(tt_done.status, JobStatus::Completed, "err={:?}", tt_done.error_message);
    assert_eq!(tt_done.media_kind, MediaKind::Album);
    assert_eq!(tt_done.output_files.len(), 2);

    // 2. Instagram /p/ mixed carousel calls gallery-dl FIRST (yt-dlp must not be invoked)
    let ig_yt_marker = dir.path().join("ig_yt_called");
    let ig_yt = dir.path().join("ig-yt.sh");
    let ig_gdl = dir.path().join("ig-gdl.sh");
    std::fs::write(
        &ig_yt,
        format!("#!/usr/bin/env bash\ntouch '{}'\nexit 1\n", ig_yt_marker.display()),
    )
    .expect("write ig-yt");
    std::fs::write(
        &ig_gdl,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '[[2,{{\"title\":\"IG Mix\"}}],[3,\"http://{addr}/slide1.jpg\",{{\"extension\":\"jpg\"}}],[3,\"http://{addr}/vid.mp4\",{{\"extension\":\"mp4\"}}]]'\n"
        ),
    )
    .expect("write ig-gdl");
    chmod(&ig_yt);
    chmod(&ig_gdl);

    let storage2 = Arc::new(FaultInjectStorage::new(dir.path().join("files2")));
    std::fs::create_dir_all(dir.path().join("files2")).expect("files2");
    let state2 = AppState::new(AppConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: "hardening-test-session-secret-012345".to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
            temp_dir: dir.path().join("work2"),
            storage_dir: dir.path().join("files2"),
            ytdlp_path: ig_yt.to_string_lossy().into_owned(),
            gallery_dl_path: ig_gdl.to_string_lossy().into_owned(),
            ffmpeg_path: "missing-ffmpeg".to_owned(),
            deno_path: "missing-deno".to_owned(),
            ytdlp: Default::default(),
            allowed_origins: Vec::new(),
            public_base_url: None,
            file_ttl_seconds: 3600,
            cleanup_interval_seconds: 60,
            tool_update_interval_seconds: 0,
            max_storage_mb: 20480,
        }, Arc::new(MemoryServerStore::new()) as Arc<dyn ServerStore>, storage2.clone())
    .expect("state2");

    let ig_url = "https://www.instagram.com/p/C8mixed123/";
    let inspected_ig = state2
        .manager
        .inspect_url(InspectInput {
            source_url: ig_url.to_owned(),
            cookies: None,
            referer: None,
            origin: None,
        })
        .await
        .expect("inspect ig");
    assert_eq!(inspected_ig.media_kind, MediaKind::Album);
    assert_eq!(inspected_ig.item_count, 2);

    let ig_job = state2
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: ig_url.to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit ig");
    let ig_done = wait_terminal(&state2.manager, ig_job.id).await;
    assert_eq!(ig_done.status, JobStatus::Completed, "err={:?}", ig_done.error_message);
    assert_eq!(ig_done.media_kind, MediaKind::Album);
    assert_eq!(ig_done.output_files.len(), 2);
    assert!(!ig_yt_marker.exists(), "yt-dlp must not run for IG /p/ when gallery-dl succeeds");

    // 3. Facebook /posts/ mixed post merges gallery-dl images with yt-dlp video
    let fb_yt = dir.path().join("fb-yt.sh");
    let fb_gdl = dir.path().join("fb-gdl.sh");
    std::fs::write(
        &fb_yt,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '{{\"title\":\"FB Video\",\"ext\":\"mp4\",\"format_id\":\"hd\",\"vcodec\":\"h264\",\"acodec\":\"aac\",\"url\":\"http://{addr}/vid.mp4\"}}'\n"
        ),
    )
    .expect("write fb-yt");
    std::fs::write(
        &fb_gdl,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '[[2,{{\"title\":\"FB Post\"}}],[3,\"http://{addr}/slide1.jpg\",{{\"extension\":\"jpg\"}}],[3,\"http://{addr}/slide2.jpg\",{{\"extension\":\"jpg\"}}]]'\n"
        ),
    )
    .expect("write fb-gdl");
    chmod(&fb_yt);
    chmod(&fb_gdl);

    let storage3 = Arc::new(FaultInjectStorage::new(dir.path().join("files3")));
    std::fs::create_dir_all(dir.path().join("files3")).expect("files3");
    let state3 = AppState::new(AppConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: "hardening-test-session-secret-012345".to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
            temp_dir: dir.path().join("work3"),
            storage_dir: dir.path().join("files3"),
            ytdlp_path: fb_yt.to_string_lossy().into_owned(),
            gallery_dl_path: fb_gdl.to_string_lossy().into_owned(),
            ffmpeg_path: "missing-ffmpeg".to_owned(),
            deno_path: "missing-deno".to_owned(),
            ytdlp: Default::default(),
            allowed_origins: Vec::new(),
            public_base_url: None,
            file_ttl_seconds: 3600,
            cleanup_interval_seconds: 60,
            tool_update_interval_seconds: 0,
            max_storage_mb: 20480,
        }, Arc::new(MemoryServerStore::new()) as Arc<dyn ServerStore>, storage3.clone())
    .expect("state3");

    let fb_url = "https://www.facebook.com/mypage/posts/123456";
    let inspected_fb = state3
        .manager
        .inspect_url(InspectInput {
            source_url: fb_url.to_owned(),
            cookies: None,
            referer: None,
            origin: None,
        })
        .await
        .expect("inspect fb");
    assert_eq!(inspected_fb.media_kind, MediaKind::Album);
    assert_eq!(inspected_fb.item_count, 3);
    assert!(inspected_fb.video_options.is_empty());
    assert!(inspected_fb.audio_options.is_empty());
    assert!(inspected_fb.default_video_id.is_none());
    assert!(inspected_fb.default_audio_id.is_none());

    let fb_job = state3
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: fb_url.to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit fb");
    let fb_done = wait_terminal(&state3.manager, fb_job.id).await;
    assert_eq!(fb_done.status, JobStatus::Completed, "err={:?}", fb_done.error_message);
    assert_eq!(fb_done.media_kind, MediaKind::Album);
    assert_eq!(fb_done.output_files.len(), 3);
    assert!(fb_done.output_files[0].filename.ends_with(".jpg"));
    assert!(fb_done.output_files[1].filename.ends_with(".jpg"));
    assert!(fb_done.output_files[2].filename.ends_with(".mp4"));

    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn inspect_cache_hit_with_audio_only_mode_without_format_id_succeeds() {
    use std::os::unix::fs::PermissionsExt as _;
    use smf_core::core::manager::InspectInput;
    use smf_core::core::models::DownloadMode;

    async fn wait_terminal(manager: &smf_core::JobManager, id: Uuid) -> smf_core::core::models::Job {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let job = manager.get_job(id).await.expect("get job");
            if matches!(
                job.status,
                JobStatus::Completed | JobStatus::Failed | JobStatus::Canceled
            ) {
                return job;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for job {id} (status={:?})",
                job.status
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    let dir = TempDir::new("smf-cache-audio-only");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = Router::new().route(
        "/track.mp3",
        get(|| async {
            (StatusCode::OK, [(header::CONTENT_TYPE, "audio/mpeg")], b"MP3BYTES".to_vec())
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let calls_file = dir.path().join("yt_calls.log");
    let yt_script = dir.path().join("yt.sh");
    std::fs::write(
        &yt_script,
        format!(
            "#!/usr/bin/env bash\n\
             echo call >> '{}'\n\
             printf '%s' '{{\"title\":\"Split Video\",\"requested_formats\":[{{\"format_id\":\"v1\",\"url\":\"http://{addr}/video.mp4\",\"ext\":\"mp4\",\"vcodec\":\"h264\",\"acodec\":\"none\"}},{{\"format_id\":\"a1\",\"url\":\"http://{addr}/track.mp3\",\"ext\":\"mp3\",\"vcodec\":\"none\",\"acodec\":\"mp3\"}}]}}'\n",
            calls_file.display()
        ),
    )
    .expect("write yt.sh");
    let mut perms = std::fs::metadata(&yt_script).expect("stat").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&yt_script, perms).expect("chmod");

    let (state, storage) = make_state(
        dir.path().join("work"),
        dir.path().join("files"),
        yt_script.to_string_lossy().into_owned(),
    );

    let url = "https://www.instagram.com/reel/C8cacheAudio/";
    let inspected = state
        .manager
        .inspect_url(InspectInput {
            source_url: url.to_owned(),
            cookies: None,
            referer: None,
            origin: None,
        })
        .await
        .expect("inspect reel");
    assert_eq!(inspected.source_url, url);

    let job = state
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: url.to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: Some(DownloadMode::AudioOnly),
        })
        .await
        .expect("submit audio_only without format id");
    let done = wait_terminal(&state.manager, job.id).await;
    assert_eq!(done.status, JobStatus::Completed, "err={:?}", done.error_message);
    assert_eq!(done.media_kind, MediaKind::Audio);
    assert_eq!(done.output_files.len(), 1);
    assert!(done.output_files[0].filename.ends_with(".mp3"));
    assert!(storage.contains_key(&done.output_files[0].storage_key));

    let call_count = std::fs::read_to_string(&calls_file)
        .expect("read calls")
        .lines()
        .count();
    assert_eq!(call_count, 1, "submit_job should have hit inspect_cache");

    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn instagram_avatar_uses_gallery_dl_only_on_success_and_429_failure() {
    use std::os::unix::fs::PermissionsExt as _;
    use smf_core::core::manager::InspectInput;
    use smf_core::core::user_error::ClientSurface;
    use smf_core::core::user_error::UserErrorKind;
    use smf_core::core::user_error::format_app_error;
    use smf_core::core::user_error::format_job_error;

    async fn wait_terminal(manager: &smf_core::JobManager, id: Uuid) -> smf_core::core::models::Job {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let job = manager.get_job(id).await.expect("get job");
            if matches!(
                job.status,
                JobStatus::Completed | JobStatus::Failed | JobStatus::Canceled
            ) {
                return job;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for job {id} (status={:?})",
                job.status
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    let chmod = |path: &Path| {
        let mut perms = std::fs::metadata(path).expect("stat").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("chmod");
    };

    let dir = TempDir::new("smf-ig-avatar");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = Router::new().route(
        "/avatar.jpg",
        get(|| async {
            (StatusCode::OK, [(header::CONTENT_TYPE, "image/jpeg")], b"AVATARJPG".to_vec())
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // 1. Success path: inspect_url and submit_job both invoke gallery-dl with normalized /avatar/ URL
    let yt_marker = dir.path().join("yt_called");
    let gdl_args_log = dir.path().join("gdl_args.log");
    let yt_script = dir.path().join("yt.sh");
    let gdl_script = dir.path().join("gdl.sh");
    std::fs::write(
        &yt_script,
        format!("#!/usr/bin/env bash\ntouch '{}'\nexit 1\n", yt_marker.display()),
    )
    .expect("write yt.sh");
    std::fs::write(
        &gdl_script,
        format!(
            "#!/usr/bin/env bash\n\
             echo \"$*\" >> '{}'\n\
             printf '%s' '[[2,{{\"category\":\"instagram\",\"subcategory\":\"avatar\",\"username\":\"nasa\"}}],[3,\"http://{addr}/avatar.jpg\",{{\"category\":\"instagram\",\"subcategory\":\"avatar\",\"username\":\"nasa\",\"filename\":\"12345_n\",\"extension\":\"jpg\"}}]]'\n",
            gdl_args_log.display()
        ),
    )
    .expect("write gdl.sh");
    chmod(&yt_script);
    chmod(&gdl_script);

    let storage1 = Arc::new(FaultInjectStorage::new(dir.path().join("files1")));
    std::fs::create_dir_all(dir.path().join("files1")).expect("files1");
    let state1 = AppState::new(AppConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: "hardening-test-session-secret-012345".to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
            temp_dir: dir.path().join("work1"),
            storage_dir: dir.path().join("files1"),
            ytdlp_path: yt_script.to_string_lossy().into_owned(),
            gallery_dl_path: gdl_script.to_string_lossy().into_owned(),
            ffmpeg_path: "missing-ffmpeg".to_owned(),
            deno_path: "missing-deno".to_owned(),
            ytdlp: Default::default(),
            allowed_origins: Vec::new(),
            public_base_url: None,
            file_ttl_seconds: 3600,
            cleanup_interval_seconds: 60,
            tool_update_interval_seconds: 0,
            max_storage_mb: 20480,
        }, Arc::new(MemoryServerStore::new()) as Arc<dyn ServerStore>, storage1.clone())
    .expect("state1");

    let profile_url = "https://www.instagram.com/nasa/?igsh=1";
    let inspected = state1
        .manager
        .inspect_url(InspectInput {
            source_url: profile_url.to_owned(),
            cookies: None,
            referer: None,
            origin: None,
        })
        .await
        .expect("inspect avatar");
    assert_eq!(inspected.media_kind, MediaKind::Image);
    assert_eq!(inspected.item_count, 1);

    let job = state1
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: profile_url.to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit avatar");
    let done = wait_terminal(&state1.manager, job.id).await;
    assert_eq!(done.status, JobStatus::Completed, "err={:?}", done.error_message);
    assert_eq!(done.media_kind, MediaKind::Image);
    assert_eq!(done.output_files.len(), 1);
    assert_eq!(done.output_files[0].filename, "nasa_avatar.jpg");
    assert!(storage1.contains_key(&done.output_files[0].storage_key));
    assert!(!yt_marker.exists(), "yt-dlp must never be called for IG avatar");

    let gdl_log = std::fs::read_to_string(&gdl_args_log).expect("read gdl log");
    let gdl_lines: Vec<&str> = gdl_log.lines().collect();
    assert_eq!(gdl_lines.len(), 2, "expected inspect + submit calls: {gdl_lines:?}");
    for line in gdl_lines {
        assert!(
            line.ends_with(" -- https://www.instagram.com/nasa/avatar/"),
            "expected normalized avatar url in args, got: {line}"
        );
    }

    // 2. Failure path: gallery-dl HTTP 429 / login error must NOT fall back to yt-dlp
    let yt_fail_marker = dir.path().join("yt_fail_called");
    let gdl_fail_log = dir.path().join("gdl_fail.log");
    let yt_fail = dir.path().join("yt-fail.sh");
    let gdl_fail = dir.path().join("gdl-fail.sh");
    std::fs::write(
        &yt_fail,
        format!("#!/usr/bin/env bash\ntouch '{}'\nexit 1\n", yt_fail_marker.display()),
    )
    .expect("write yt-fail.sh");
    std::fs::write(
        &gdl_fail,
        format!(
            "#!/usr/bin/env bash\n\
             echo \"$*\" >> '{}'\n\
             echo 'ERROR: HTTP 429 Too Many Requests: login required' >&2\n\
             exit 1\n",
            gdl_fail_log.display()
        ),
    )
    .expect("write gdl-fail.sh");
    chmod(&yt_fail);
    chmod(&gdl_fail);

    let storage2 = Arc::new(FaultInjectStorage::new(dir.path().join("files2")));
    std::fs::create_dir_all(dir.path().join("files2")).expect("files2");
    let state2 = AppState::new(AppConfig {
            host: "127.0.0.1".to_owned(),
            port: 0,
            database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: "hardening-test-session-secret-012345".to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
            temp_dir: dir.path().join("work2"),
            storage_dir: dir.path().join("files2"),
            ytdlp_path: yt_fail.to_string_lossy().into_owned(),
            gallery_dl_path: gdl_fail.to_string_lossy().into_owned(),
            ffmpeg_path: "missing-ffmpeg".to_owned(),
            deno_path: "missing-deno".to_owned(),
            ytdlp: Default::default(),
            allowed_origins: Vec::new(),
            public_base_url: None,
            file_ttl_seconds: 3600,
            cleanup_interval_seconds: 60,
            tool_update_interval_seconds: 0,
            max_storage_mb: 20480,
        }, Arc::new(MemoryServerStore::new()) as Arc<dyn ServerStore>, storage2)
    .expect("state2");

    let inspect_err = state2
        .manager
        .inspect_url(InspectInput {
            source_url: profile_url.to_owned(),
            cookies: None,
            referer: None,
            origin: None,
        })
        .await
        .expect_err("inspect should return gallery-dl error");
    let inspect_user_err = format_app_error(&inspect_err, Some(Platform::Instagram), ClientSurface::Web);
    assert_eq!(inspect_user_err.kind, UserErrorKind::InstagramLoginOrRateLimit);

    let fail_job = state2
        .manager
        .submit_job(CreateJobInput {
            owner_id: None,
            source_url: profile_url.to_owned(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit failing avatar job");
    let failed = wait_terminal(&state2.manager, fail_job.id).await;
    assert_eq!(failed.status, JobStatus::Failed);
    let job_user_err = format_job_error(
        Platform::Instagram,
        failed.error_message.as_deref(),
        ClientSurface::Web,
    );
    assert_eq!(job_user_err.kind, UserErrorKind::InstagramLoginOrRateLimit);
    assert!(!yt_fail_marker.exists(), "yt-dlp must never be called when gallery-dl fails on IG avatar");

    let gdl_fail_lines = std::fs::read_to_string(&gdl_fail_log).expect("read fail log");
    for line in gdl_fail_lines.lines() {
        assert!(
            line.ends_with(" -- https://www.instagram.com/nasa/avatar/"),
            "expected normalized avatar url in fail args, got: {line}"
        );
    }

    server.abort();
}
