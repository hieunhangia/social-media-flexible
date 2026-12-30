use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::Method;
use axum::http::Request;
use axum::http::StatusCode;
use axum::http::header;
use http_body_util::BodyExt;
use serde_json::Value;
use social_media_flexible::api::auth::constant_time_eq;
use social_media_flexible::api::state::AppState;
use social_media_flexible::api::system::probe_binary;
use social_media_flexible::config::AppConfig;
use social_media_flexible::core::error::AppError;
use social_media_flexible::core::models::JobLane;
use social_media_flexible::core::models::JobPatch;
use social_media_flexible::core::models::JobStatus;
use social_media_flexible::core::models::MediaKind;
use social_media_flexible::core::models::NewJobRecord;
use social_media_flexible::core::models::Platform;
use social_media_flexible::core::models::StoredFile;
use social_media_flexible::core::models::detect_platform;
use social_media_flexible::storage::InMemoryObjectStorage;
use social_media_flexible::storage::SqliteStore;
use tower::ServiceExt;
use uuid::Uuid;

fn test_state(token: &str) -> AppState {
    test_state_with_origins(token, Vec::new())
}

fn test_config(token: &str, allowed_origins: Vec<String>) -> AppConfig {
    AppConfig {
        host: "127.0.0.1".to_string(),
        port: 8787,
        api_token: token.to_string(),
        temp_dir: PathBuf::from("/tmp/smf-test-work"),
        db_path: PathBuf::from(":memory:"),
        ytdlp_path: "definitely-missing-yt-dlp-binary".to_string(),
        gallery_dl_path: "definitely-missing-gallery-dl-binary".to_string(),
        ffmpeg_path: "definitely-missing-ffmpeg-binary".to_string(),
        deno_path: "definitely-missing-deno-binary".to_string(),
        allowed_origins,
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
    }
}

fn test_state_with_origins(token: &str, allowed_origins: Vec<String>) -> AppState {
    let storage = Arc::new(InMemoryObjectStorage::new("smf-temp-downloads"));
    AppState::new(
        test_config(token, allowed_origins),
        SqliteStore::open_in_memory().expect("in-memory sqlite"),
        storage,
    )
    .expect("app state")
}

fn new_job(url: &str) -> NewJobRecord {
    NewJobRecord {
        id: Uuid::new_v4(),
        source_url: url.to_string(),
        platform: detect_platform(url),
        lane: JobLane::Direct,
        media_kind: MediaKind::Video,
        title: Some("Sample".to_string()),
    }
}

fn sample_stored_file(key: &str, filename: &str) -> StoredFile {
    StoredFile {
        object_key: key.to_string(),
        filename: filename.to_string(),
        content_type: "video/mp4".to_string(),
        size_bytes: 1024,
        crc32: 0x1234_5678,
    }
}

#[test]
fn detect_platform_handles_valid_and_spoofed_urls() {
    assert_eq!(
        detect_platform("https://www.facebook.com/watch?v=123"),
        Platform::Facebook
    );
    assert_eq!(
        detect_platform("https://www.FB.watch/xyz/"),
        Platform::Facebook
    );
    assert_eq!(detect_platform("https://fb.com/abc"), Platform::Facebook);
    assert_eq!(
        detect_platform("https://www.instagram.com/reel/abc/"),
        Platform::Instagram
    );
    assert_eq!(
        detect_platform("http://instagr.am:8080/p/xyz"),
        Platform::Instagram
    );
    assert_eq!(
        detect_platform("https://m.tiktok.com/@user/video/1"),
        Platform::Tiktok
    );
    assert_eq!(
        detect_platform("https://evilfacebook.com/a"),
        Platform::Unknown
    );
    assert_eq!(
        detect_platform("https://notinstagram.com/a"),
        Platform::Unknown
    );
    assert_eq!(
        detect_platform("https://tiktok.com.evil.com"),
        Platform::Unknown
    );
    assert_eq!(detect_platform("not a url"), Platform::Unknown);
    assert_eq!(detect_platform(""), Platform::Unknown);
}

#[test]
fn constant_time_eq_compares_bytes() {
    assert!(constant_time_eq(b"secret", b"secret"));
    assert!(!constant_time_eq(b"secret", b"secreu"));
    assert!(!constant_time_eq(b"secret", b"secret2"));
    assert!(constant_time_eq(b"", b""));
}

#[tokio::test]
async fn sqlite_crud_and_clamping() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let rec1 = new_job("https://www.facebook.com/video/1");
    let inserted1 = store.insert_job(rec1.clone()).await.expect("insert 1");
    assert_eq!(inserted1.status, JobStatus::Queued);
    assert_eq!(inserted1.progress_percent, 0.0);
    assert!(inserted1.output_files.is_empty());
    assert!(inserted1.expires_at_ms.is_none());

    tokio::time::sleep(Duration::from_millis(5)).await;
    let rec2 = new_job("https://www.instagram.com/reel/2");
    let inserted2 = store.insert_job(rec2.clone()).await.expect("insert 2");

    let fetched = store.get_job(rec1.id).await.expect("get").expect("present");
    assert_eq!(fetched.id, inserted1.id);
    assert_eq!(fetched.platform, Platform::Facebook);

    let ordered = store.list_jobs(10, 0).await.expect("list");
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[0].id, inserted2.id);
    assert_eq!(ordered[1].id, inserted1.id);

    let clamped_min = store.list_jobs(0, 0).await.expect("list min");
    assert_eq!(clamped_min.len(), 1);

    let sf = sample_stored_file("jobs/1/000_out.mp4", "out.mp4");
    let patched = store
        .update_job(
            rec1.id,
            JobPatch {
                status: Some(JobStatus::Uploading),
                progress_percent: Some(150.0),
                downloaded_bytes: Some(512),
                total_bytes: Some(Some(1024)),
                speed_bps: Some(256),
                output_files: Some(vec![sf.clone()]),
                expires_at_ms: Some(Some(1_900_000_000_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update high");
    assert_eq!(patched.status, JobStatus::Uploading);
    assert_eq!(patched.progress_percent, 100.0);
    assert_eq!(patched.title.as_deref(), Some("Sample"));
    assert_eq!(patched.downloaded_bytes, 512);
    assert_eq!(patched.total_bytes, Some(1024));
    assert_eq!(patched.speed_bps, 256);
    assert_eq!(patched.output_files, vec![sf]);
    assert_eq!(patched.expires_at_ms, Some(1_900_000_000_000));
    assert!(patched.updated_at_ms >= inserted1.updated_at_ms);

    let patched_low = store
        .update_job(
            rec1.id,
            JobPatch {
                title: Some(None),
                progress_percent: Some(-5.0),
                total_bytes: Some(None),
                expires_at_ms: Some(None),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update low");
    assert_eq!(patched_low.progress_percent, 0.0);
    assert_eq!(patched_low.title, None);
    assert_eq!(patched_low.total_bytes, None);
    assert_eq!(patched_low.expires_at_ms, None);
    assert_eq!(patched_low.status, JobStatus::Uploading);

    let missing = store
        .update_job(Uuid::new_v4(), JobPatch::default())
        .await
        .expect_err("missing job");
    assert!(matches!(missing, AppError::NotFound(_)));

    assert!(store.delete_job(rec1.id).await.expect("delete existing"));
    assert!(!store.delete_job(rec1.id).await.expect("delete again"));
    assert!(store.get_job(rec1.id).await.expect("get deleted").is_none());
}

#[tokio::test]
async fn sqlite_list_clamps_max_limit_to_200() {
    let store = SqliteStore::open_in_memory().expect("open store");
    for i in 0..205 {
        let rec = new_job(&format!("https://tiktok.com/@u/video/{i}"));
        store.insert_job(rec).await.expect("insert");
    }

    let rows = store.list_jobs(9999, 0).await.expect("list clamped max");
    assert_eq!(rows.len(), 200);
}

#[tokio::test]
async fn sqlite_mark_interrupted_jobs_failed_preserves_terminal_states() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let active_statuses = [
        JobStatus::Queued,
        JobStatus::Extracting,
        JobStatus::Downloading,
        JobStatus::Remuxing,
        JobStatus::Uploading,
    ];
    let terminal_statuses = [JobStatus::Completed, JobStatus::Failed, JobStatus::Canceled];

    let mut active_ids = Vec::new();
    for status in active_statuses {
        let rec = new_job("https://www.facebook.com/a");
        store.insert_job(rec.clone()).await.expect("insert active");
        store
            .update_job(
                rec.id,
                JobPatch {
                    status: Some(status),
                    ..JobPatch::default()
                },
            )
            .await
            .expect("set active status");
        active_ids.push(rec.id);
    }

    let mut terminal_ids = Vec::new();
    for status in terminal_statuses {
        let rec = new_job("https://www.facebook.com/b");
        store
            .insert_job(rec.clone())
            .await
            .expect("insert terminal");
        store
            .update_job(
                rec.id,
                JobPatch {
                    status: Some(status),
                    error_message: Some(Some("original".to_string())),
                    ..JobPatch::default()
                },
            )
            .await
            .expect("set terminal status");
        terminal_ids.push((rec.id, status));
    }

    let count = store.mark_interrupted_jobs_failed().await.expect("recover");
    assert_eq!(count, 5);

    for id in active_ids {
        let job = store.get_job(id).await.expect("get").expect("present");
        assert_eq!(job.status, JobStatus::Failed);
        assert_eq!(
            job.error_message.as_deref(),
            Some("Interrupted by server restart")
        );
    }

    for (id, expected_status) in terminal_ids {
        let job = store.get_job(id).await.expect("get").expect("present");
        assert_eq!(job.status, expected_status);
        assert_eq!(job.error_message.as_deref(), Some("original"));
    }
}

#[tokio::test]
async fn sqlite_corrupted_output_files_returns_storage_error() {
    let temp_dir = std::env::temp_dir().join(format!("smf-test-{}", Uuid::new_v4()));
    let db_path = temp_dir.join("test.db");
    let store = SqliteStore::open(&db_path).expect("open file store");
    let rec = new_job("https://www.tiktok.com/@a/video/1");
    store.insert_job(rec.clone()).await.expect("insert");

    let conn = rusqlite::Connection::open(&db_path).expect("open raw conn");
    conn.execute(
        "UPDATE jobs SET output_files_json = '{bad json' WHERE id = ?1",
        [rec.id.to_string()],
    )
    .expect("corrupt row");
    drop(conn);

    let err = store
        .get_job(rec.id)
        .await
        .expect_err("expected storage err");
    assert!(matches!(err, AppError::Storage(_)));

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn auth_middleware_enforces_token_on_system_status() {
    let token = "local-secret-token";
    let app = social_media_flexible::build_router(test_state(token));

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/system/status")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let body = res.into_body().collect().await.expect("body").to_bytes();
    let json: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["error"]["code"], "unauthorized");

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/system/status")
                .header(header::AUTHORIZATION, "Bearer wrong")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/system/status")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.expect("body").to_bytes();
    let json: Value = serde_json::from_slice(&body).expect("json");
    assert!(json.get("download_dir").is_none());
    assert_eq!(json["binaries"]["yt_dlp"]["available"], false);
    assert_eq!(json["binaries"]["gallery_dl"]["available"], false);
    assert_eq!(json["binaries"]["ffmpeg"]["available"], false);
    assert_eq!(json["binaries"]["deno"]["available"], false);
    assert_eq!(json["storage"]["provider"], "memory");
    assert_eq!(json["storage"]["bucket"], "smf-temp-downloads");
    assert_eq!(json["storage"]["healthy"], true);
    assert_eq!(json["storage"]["object_count"], 0);
    assert_eq!(json["storage"]["used_bytes"], 0);
    assert_eq!(json["storage"]["max_storage_mb"], 20480);
    assert_eq!(json["storage"]["file_ttl_seconds"], 3600);
    assert!(json["storage"].get("access_key_id").is_none());
    assert!(json["storage"].get("secret_access_key").is_none());

    let res = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/system/status?token={token}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn cors_allows_extensions_and_denies_loopback_by_default() {
    let app = social_media_flexible::build_router(test_state("tok"));

    for origin in ["chrome-extension://abcdef", "moz-extension://12345"] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/api/system/status")
                    .header(header::ORIGIN, origin)
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                    .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "authorization")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        let allow = res
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok());
        assert_eq!(
            allow,
            Some(origin),
            "expected origin {origin} to be allowed"
        );
    }

    for origin in [
        "http://127.0.0.1:8787",
        "http://127.0.0.1",
        "http://localhost:3000",
        "http://localhost",
        "https://evil.example",
        "http://localhost.evil.com",
        "http://127.0.0.1.evil.com",
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/api/system/status")
                    .header(header::ORIGIN, origin)
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert!(
            res.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .is_none(),
            "expected origin {origin} to be denied"
        );
    }
}

#[tokio::test]
async fn cors_allows_configured_allowed_origins_and_denies_others() {
    let app = social_media_flexible::build_router(test_state_with_origins(
        "tok",
        vec![
            " https://dl.example.com/ ".to_string(),
            "HTTPS://APP.EXAMPLE.COM///".to_string(),
            "   ".to_string(),
        ],
    ));

    for origin in ["https://dl.example.com", "https://app.example.com"] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/api/jobs")
                    .header(header::ORIGIN, origin)
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                    .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "range")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        let allow = res
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok());
        assert_eq!(
            allow,
            Some(origin),
            "expected configured origin {origin} to be allowed"
        );
    }

    let denied = app
        .oneshot(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/api/jobs")
                .header(header::ORIGIN, "https://evil.example")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert!(
        denied
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none(),
        "expected unconfigured origin to be denied"
    );
}

#[tokio::test]
async fn probe_binary_reports_unavailable_for_missing_program() {
    let status = probe_binary("definitely-missing-executable-12345", "--version").await;
    assert!(!status.available);
    assert_eq!(status.path, "definitely-missing-executable-12345");
    assert_eq!(status.version, None);
}
