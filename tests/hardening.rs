use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use flexible_social_dl::api::state::AppState;
use flexible_social_dl::config::AppConfig;
use flexible_social_dl::core::error::AppError;
use flexible_social_dl::core::manager::CreateJobInput;
use flexible_social_dl::core::manager::JobEvent;
use flexible_social_dl::core::manager::cleanup_temp_artifacts;
use flexible_social_dl::core::models::DirectMediaItem;
use flexible_social_dl::core::models::JobStatus;
use flexible_social_dl::storage::SqliteStore;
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

fn make_state(download_dir: PathBuf, ytdlp_path: String) -> AppState {
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        api_token: "hardening-test-token".to_string(),
        download_dir,
        db_path: PathBuf::from(":memory:"),
        ytdlp_path,
        gallery_dl_path: "definitely-missing-gallery-dl".to_string(),
        ffmpeg_path: "definitely-missing-ffmpeg".to_string(),
        deno_path: "definitely-missing-deno".to_string(),
        allowed_origins: Vec::new(),
        file_ttl_hours: 24,
        max_storage_mb: 20480,
    };
    let store = SqliteStore::open_in_memory().expect("in-memory sqlite");
    AppState::new(config, store).expect("app state")
}

fn create_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dir");
    }
    std::fs::write(path, content).expect("write file");
}

fn has_temp_files(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if has_temp_files(&path) {
                return true;
            }
        } else {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".part")
                || name.contains(".remuxing.")
                || (name.starts_with('.') && (name.contains("_v.") || name.contains("_a.")))
            {
                return true;
            }
        }
    }
    false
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

    let router =
        Router::new().route(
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
fn app_config_from_lookup_enforces_strong_api_token_and_vps_defaults() {
    for bad in [None, Some(""), Some("   "), Some("change-me-local-token")] {
        let err = AppConfig::from_lookup(|key| match key {
            "API_TOKEN" => bad.map(str::to_owned),
            _ => None,
        })
        .expect_err("weak or missing API_TOKEN must be rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
        assert!(
            err.to_string()
                .contains("API_TOKEN env var must be set to a strong secret")
        );
    }

    let cfg = AppConfig::from_lookup(|key| match key {
        "API_TOKEN" => Some("super-strong-secret-token-2026".to_owned()),
        _ => None,
    })
    .expect("valid token should succeed");

    assert_eq!(cfg.host, "0.0.0.0");
    assert_eq!(cfg.port, 8787);
    assert_eq!(cfg.api_token, "super-strong-secret-token-2026");
    assert_eq!(cfg.download_dir, PathBuf::from("/data/downloads"));
    assert_eq!(cfg.db_path, PathBuf::from("/data/flexible_social_dl.db"));
    assert_eq!(cfg.ytdlp_path, "/app/bin/yt-dlp");
    assert_eq!(cfg.gallery_dl_path, "/app/bin/gallery-dl");
    assert_eq!(cfg.ffmpeg_path, "ffmpeg");
    assert_eq!(cfg.deno_path, "deno");
    assert_eq!(cfg.file_ttl_hours, 24);
    assert_eq!(cfg.max_storage_mb, 20480);
    assert!(cfg.allowed_origins.is_empty());
}

#[tokio::test]
async fn cleanup_temp_artifacts_removes_only_temp_files() {
    let root = TempDir::new("fsdl-cleanup-test");
    let fb_dir = root.path().join("facebook");

    let keep_video = root.path().join("video.mp4");
    let keep_photo = fb_dir.join("photo.jpg");
    let temp_part = root.path().join("video.mp4.part");
    let temp_remux = root.path().join("video.remuxing.mp4");
    let temp_v = fb_dir.join(".abcd1234_0_v.mp4");
    let temp_a = fb_dir.join(".abcd1234_0_a.m4a");

    create_file(&keep_video, b"video");
    create_file(&keep_photo, b"photo");
    create_file(&temp_part, b"part");
    create_file(&temp_remux, b"remux");
    create_file(&temp_v, b"v");
    create_file(&temp_a, b"a");

    let removed = cleanup_temp_artifacts(root.path()).await;
    assert_eq!(removed, 4);

    assert!(keep_video.is_file());
    assert!(keep_photo.is_file());
    assert!(fb_dir.is_dir());
    assert!(!temp_part.exists());
    assert!(!temp_remux.exists());
    assert!(!temp_v.exists());
    assert!(!temp_a.exists());
}

#[tokio::test]
async fn cleanup_temp_artifacts_missing_dir_returns_zero() {
    let missing = std::env::temp_dir().join(format!("fsdl-missing-{}", Uuid::new_v4()));
    assert_eq!(cleanup_temp_artifacts(&missing).await, 0);
}

#[tokio::test]
async fn shutdown_cancels_inflight_download_and_cleans_part_files() {
    let dir = TempDir::new("fsdl-shutdown-test");
    let download_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&download_dir).expect("create download dir");

    let (base_url, server_handle) = start_slow_server().await;
    let state = make_state(download_dir.clone(), "missing-yt-dlp".to_string());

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
                media_kind: flexible_social_dl::core::models::MediaKind::Video,
            }]),
            cookies: None,
        })
        .await
        .expect("submit slow job");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if has_temp_files(&download_dir) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for in-flight .part file"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    state.manager.shutdown().await;
    server_handle.abort();

    assert!(
        !has_temp_files(&download_dir),
        "expected no leftover .part or temp files after shutdown"
    );

    let after = state.manager.get_job(job.id).await.expect("get job");
    assert_eq!(after.status, JobStatus::Canceled);
}

#[cfg(unix)]
#[tokio::test]
async fn rapid_cancel_and_retry_prevents_stale_overwrite() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("fsdl-cancel-retry-test");
    let download_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&download_dir).expect("create download dir");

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

    let state = make_state(download_dir, script_path.to_string_lossy().into_owned());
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
}
