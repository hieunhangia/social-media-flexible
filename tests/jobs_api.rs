use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::Method;
use axum::http::Request;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use http_body_util::BodyExt;
use serde_json::Value;
use serde_json::json;
use social_media_flexible::api::state::AppState;
use social_media_flexible::config::AppConfig;
use social_media_flexible::core::manager::JobEvent;
use social_media_flexible::core::models::Job;
use social_media_flexible::core::models::JobLane;
use social_media_flexible::core::models::JobPatch;
use social_media_flexible::core::models::JobStatus;
use social_media_flexible::core::models::MediaKind;
use social_media_flexible::core::models::NewJobRecord;
use social_media_flexible::core::models::Platform;
use social_media_flexible::core::models::StoredFile;
use social_media_flexible::core::models::now_epoch_ms;
use social_media_flexible::core::zip_store::crc32_ieee;
use social_media_flexible::storage::InMemoryObjectStorage;
use social_media_flexible::storage::SqliteStore;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tower::ServiceExt;
use uuid::Uuid;

const TEST_TOKEN: &str = "jobs-api-test-token";

struct TestEnv {
    dir: PathBuf,
    storage: Arc<InMemoryObjectStorage>,
    state: AppState,
    app: Router,
}

impl TestEnv {
    fn new() -> Self {
        Self::with_storage(Arc::new(InMemoryObjectStorage::new("smf-temp-downloads")))
    }

    fn with_public_s3(public_endpoint: &str) -> Self {
        let storage = Arc::new(
            InMemoryObjectStorage::new("smf-temp-downloads")
                .with_public_endpoint(public_endpoint),
        );
        Self::with_storage(storage)
    }

    fn with_storage(storage: Arc<InMemoryObjectStorage>) -> Self {
        let dir = std::env::temp_dir().join(format!("smf-jobs-test-{}", Uuid::new_v4()));
        let temp_dir = dir.join("work");
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");

        let config = AppConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            api_token: TEST_TOKEN.to_string(),
            temp_dir,
            db_path: PathBuf::from(":memory:"),
            ytdlp_path: "definitely-missing-yt-dlp-binary".to_string(),
            gallery_dl_path: "definitely-missing-gallery-dl-binary".to_string(),
            ffmpeg_path: "definitely-missing-ffmpeg-binary".to_string(),
            deno_path: "definitely-missing-deno-binary".to_string(),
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
        let app = social_media_flexible::build_router(state.clone());
        Self {
            dir,
            storage,
            state,
            app,
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn start_mock_media_server(
    img1: Vec<u8>,
    img2: Vec<u8>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("mock addr");

    let img1_route = img1.clone();
    let img2_route = img2.clone();
    let router = Router::new()
        .route(
            "/photo.jpg",
            get(move || {
                let bytes = img1_route.clone();
                async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "image/jpeg")],
                        bytes,
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/photo2.jpg",
            get(move || {
                let bytes = img2_route.clone();
                async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "image/jpeg")],
                        bytes,
                    )
                        .into_response()
                }
            }),
        );

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    (format!("http://{addr}"), handle)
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

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"));
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).expect("serialize body"))
        }
        None => Body::empty(),
    };
    let req = builder.body(body).expect("build request");
    let res = app.clone().oneshot(req).await.expect("send request");
    let status = res.status();
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let json = serde_json::from_slice(&bytes).expect("parse json response");
    (status, json)
}

async fn poll_until_terminal(app: &Router, id: Uuid) -> Job {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (status, json) = send_json(app, Method::GET, &format!("/api/jobs/{id}"), None).await;
        assert_eq!(status, StatusCode::OK);
        let job: Job = serde_json::from_value(json).expect("deserialize job");
        if matches!(
            job.status,
            JobStatus::Completed | JobStatus::Failed | JobStatus::Canceled
        ) {
            return job;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for job {id} (last status: {:?})",
            job.status
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn direct_single_and_album_upload_to_object_storage_and_cleanup_temp_dir() {
    let img1 = b"FAKE_JPEG_ONE_1234567890".to_vec();
    let img2 = b"FAKE_JPEG_TWO_0987654321".to_vec();
    let (base_url, _server) = start_mock_media_server(img1.clone(), img2.clone()).await;
    let env = TestEnv::new();
    let mut rx = env.state.manager.subscribe();

    let payload = json!({
        "source_url": "https://www.instagram.com/p/abc/",
        "title": "Single Photo",
        "direct_items": [{
            "url": format!("{base_url}/photo.jpg"),
            "audio_url": null,
            "filename_hint": "photo.jpg",
            "media_kind": "image",
            "headers": {}
        }]
    });

    let (status, json) =
        send_json(&env.app, Method::POST, "/api/jobs", Some(payload.clone())).await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(json).expect("created job");
    assert_eq!(created.lane, JobLane::Direct);
    assert_eq!(created.platform, Platform::Instagram);

    let completed = poll_until_terminal(&env.app, created.id).await;
    assert_eq!(completed.status, JobStatus::Completed);
    assert_eq!(completed.progress_percent, 100.0);
    assert_eq!(completed.output_files.len(), 1);
    let file = &completed.output_files[0];
    assert_eq!(file.filename, "photo.jpg");
    assert_eq!(file.size_bytes, img1.len() as u64);
    assert_eq!(file.crc32, crc32_ieee(&img1, 0));
    assert_eq!(env.storage.get_bytes(&file.object_key), Some(img1.clone()));
    let exp = completed.expires_at_ms.expect("expires_at_ms set");
    let expected_exp = now_epoch_ms() + 3_600_000;
    assert!((exp - expected_exp).abs() < 15_000);

    // Scratch dir must be completely empty after upload.
    assert!(
        std::fs::read_dir(&env.state.config.temp_dir)
            .expect("read temp_dir")
            .next()
            .is_none()
    );

    // Album job (2 items)
    let album_payload = json!({
        "source_url": "https://www.facebook.com/media/set/123",
        "title": "My Album",
        "direct_items": [
            {
                "url": format!("{base_url}/photo.jpg"),
                "audio_url": null,
                "filename_hint": null,
                "media_kind": "image",
                "headers": {}
            },
            {
                "url": format!("{base_url}/photo2.jpg"),
                "audio_url": null,
                "filename_hint": null,
                "media_kind": "image",
                "headers": {}
            }
        ]
    });
    let (status, json) = send_json(&env.app, Method::POST, "/api/jobs", Some(album_payload)).await;
    assert_eq!(status, StatusCode::CREATED);
    let album_created: Job = serde_json::from_value(json).expect("album created");
    assert_eq!(album_created.media_kind, MediaKind::Album);
    let album_done = poll_until_terminal(&env.app, album_created.id).await;
    assert_eq!(album_done.status, JobStatus::Completed);
    assert_eq!(album_done.output_files.len(), 2);
    assert_eq!(
        env.storage.get_bytes(&album_done.output_files[0].object_key),
        Some(img1)
    );
    assert_eq!(
        env.storage.get_bytes(&album_done.output_files[1].object_key),
        Some(img2)
    );

    // Verify broadcast events included Uploading & Completed
    let mut saw_created = false;
    let mut saw_uploading = false;
    let mut saw_completed = false;
    while let Ok(evt) = rx.try_recv() {
        match evt {
            JobEvent::JobCreated { job } if job.id == created.id => saw_created = true,
            JobEvent::JobUpdated { job }
                if job.id == created.id && job.status == JobStatus::Uploading =>
            {
                saw_uploading = true
            }
            JobEvent::JobUpdated { job }
                if job.id == created.id && job.status == JobStatus::Completed =>
            {
                saw_completed = true
            }
            _ => {}
        }
    }
    assert!(saw_created);
    assert!(saw_uploading);
    assert!(saw_completed);
}

#[tokio::test]
async fn partial_upload_failure_rolls_back_object_storage_and_temp_dir() {
    let img1 = b"UPLOAD_ROLLBACK_TEST".to_vec();
    let (base_url, _server) = start_mock_media_server(img1.clone(), img1).await;
    let env = TestEnv::new();
    env.storage.set_fail_uploads(true);

    let payload = json!({
        "source_url": "https://www.instagram.com/p/fail/",
        "title": "Rollback",
        "direct_items": [{
            "url": format!("{base_url}/photo.jpg"),
            "audio_url": null,
            "filename_hint": "photo.jpg",
            "media_kind": "image",
            "headers": {}
        }]
    });

    let (status, json) = send_json(&env.app, Method::POST, "/api/jobs", Some(payload)).await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(json).expect("created");
    let done = poll_until_terminal(&env.app, created.id).await;
    assert_eq!(done.status, JobStatus::Failed);
    assert!(env.storage.keys().is_empty());
    assert!(
        std::fs::read_dir(&env.state.config.temp_dir)
            .expect("read temp_dir")
            .next()
            .is_none()
    );
}

#[tokio::test]
async fn signed_links_support_ranges_tamper_rejection_and_expiry_410() {
    let env = TestEnv::new();
    let media_bytes = b"0123456789ABCDEF".to_vec();
    let key = "jobs/test/000_video.mp4";
    env.storage
        .put_raw(key, media_bytes.clone(), "video/mp4", now_epoch_ms());

    let id = Uuid::new_v4();
    env.state
        .store
        .insert_job(NewJobRecord {
            id,
            source_url: "https://www.facebook.com/watch/?v=77".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("Signed Link Test".to_string()),
        })
        .await
        .expect("insert job");
    env.state
        .store
        .update_job(
            id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![StoredFile {
                    object_key: key.to_string(),
                    filename: "Video_tiếng_Việt.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: media_bytes.len() as u64,
                    crc32: crc32_ieee(&media_bytes, 0),
                }]),
                expires_at_ms: Some(Some(now_epoch_ms() + 3_600_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update job");

    // Request temporary signed link
    let (status, link_json) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/jobs/{id}/files/0/link"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(link_json["mode"], "signed_proxy");
    let link_url = link_json["url"].as_str().expect("url string");
    assert!(link_url.starts_with(&format!("/dl/file/{id}/0?exp=")));
    assert!(!link_url.contains(TEST_TOKEN));

    // Fetch public signed link WITHOUT API_TOKEN -> 200 OK
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(link_url)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::OK);
    let disp = res
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .expect("content-disposition");
    assert!(disp.contains("filename*=UTF-8''Video_ti%E1%BA%BFng_Vi%E1%BB%87t.mp4"));
    assert_eq!(
        res.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let body = res.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(&body[..], &media_bytes[..]);

    // Range request on signed link -> 206 Partial Content
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(link_url)
                .header(header::RANGE, "bytes=0-3")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
    let body = res.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(&body[..], b"0123");

    // Tampered signature -> 401
    let tampered = format!("{link_url}0");
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&tampered)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // Expire the job -> both /link and /dl/file return 410 Gone
    env.state
        .store
        .update_job(
            id,
            JobPatch {
                expires_at_ms: Some(Some(now_epoch_ms() - 5_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("expire job");

    let (status, err_json) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/jobs/{id}/files/0/link"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(err_json["error"]["code"], "gone");

    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(link_url)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::GONE);
}

#[tokio::test]
async fn presigned_s3_mode_returns_direct_url_and_legacy_routes_404() {
    let env = TestEnv::with_public_s3("https://s3.example.com");
    let media_bytes = b"PRESIGNED_BYTES".to_vec();
    let key = "jobs/pre/000_clip.mp4";
    env.storage
        .put_raw(key, media_bytes.clone(), "video/mp4", now_epoch_ms());

    let id = Uuid::new_v4();
    env.state
        .store
        .insert_job(NewJobRecord {
            id,
            source_url: "https://www.tiktok.com/@u/video/1".to_string(),
            platform: Platform::Tiktok,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("Presigned".to_string()),
        })
        .await
        .expect("insert");
    env.state
        .store
        .update_job(
            id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![StoredFile {
                    object_key: key.to_string(),
                    filename: "clip.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: media_bytes.len() as u64,
                    crc32: crc32_ieee(&media_bytes, 0),
                }]),
                expires_at_ms: Some(Some(now_epoch_ms() + 1_800_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update");

    let (status, link_json) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/jobs/{id}/files/0/link"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(link_json["mode"], "presigned_s3");
    let url = link_json["url"].as_str().expect("presigned url");
    assert!(url.starts_with("https://s3.example.com/smf-temp-downloads/jobs/pre/000_clip.mp4?"));
    let exp_in = link_json["expires_in_seconds"].as_u64().expect("expires_in");
    assert!((1790..=1800).contains(&exp_in));

    for removed_route in [
        format!("/api/jobs/{id}/files/0"),
        format!("/api/jobs/{id}/archive"),
    ] {
        let res = env
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(&removed_route)
                    .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "expected removed legacy route {removed_route} to return 404"
        );
    }
}

#[tokio::test]
async fn create_job_validation_errors_do_not_insert_rows() {
    let env = TestEnv::new();

    for payload in [
        json!({ "source_url": "" }),
        json!({ "source_url": "ftp://example.com/file.mp4" }),
        json!({
            "source_url": "https://www.instagram.com/p/bad/",
            "direct_items": [{
                "url": "javascript:alert(1)",
                "audio_url": null,
                "filename_hint": "bad.jpg",
                "media_kind": "image",
                "headers": {}
            }]
        }),
    ] {
        let (status, json) = send_json(&env.app, Method::POST, "/api/jobs", Some(payload)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json["error"]["code"], "bad_request");
    }

    let jobs = env.state.store.list_jobs(10, 0).await.expect("list jobs");
    assert!(jobs.is_empty());
}

#[tokio::test]
async fn cancel_slow_download_and_idempotent_cancel_completed() {
    let (base_url, _server) = start_slow_server().await;
    let env = TestEnv::new();

    let slow_payload = json!({
        "source_url": "https://www.tiktok.com/@u/video/999",
        "title": "Slow File",
        "direct_items": [{
            "url": format!("{base_url}/slow.bin"),
            "audio_url": null,
            "filename_hint": "slow.mp4",
            "media_kind": "video",
            "headers": {}
        }]
    });
    let (status, json) = send_json(&env.app, Method::POST, "/api/jobs", Some(slow_payload)).await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(json).expect("created slow");

    tokio::time::sleep(Duration::from_millis(180)).await;
    let (cancel_status, cancel_json) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/jobs/{}/cancel", created.id),
        None,
    )
    .await;
    assert_eq!(cancel_status, StatusCode::OK);
    let canceled: Job = serde_json::from_value(cancel_json).expect("canceled job");
    assert_eq!(canceled.status, JobStatus::Canceled);

    tokio::time::sleep(Duration::from_millis(250)).await;
    let after = env
        .state
        .manager
        .get_job(created.id)
        .await
        .expect("get after");
    assert_eq!(after.status, JobStatus::Canceled);
    assert!(env.storage.keys().is_empty());

    let done_id = Uuid::new_v4();
    env.state
        .store
        .insert_job(NewJobRecord {
            id: done_id,
            source_url: "https://www.facebook.com/video/1".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("Done".to_string()),
        })
        .await
        .expect("insert done");
    env.state
        .store
        .update_job(
            done_id,
            JobPatch {
                status: Some(JobStatus::Completed),
                progress_percent: Some(100.0),
                ..JobPatch::default()
            },
        )
        .await
        .expect("mark done");

    let (status, json) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/jobs/{done_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let still_done: Job = serde_json::from_value(json).expect("still done");
    assert_eq!(still_done.status, JobStatus::Completed);
}

#[tokio::test]
async fn delete_job_always_removes_objects_from_storage() {
    let env = TestEnv::new();
    let key1 = "jobs/del/000_a.mp4";
    let key2 = "jobs/del/001_b.mp4";
    env.storage.put_raw(key1, b"AAA".to_vec(), "video/mp4", now_epoch_ms());
    env.storage.put_raw(key2, b"BBB".to_vec(), "video/mp4", now_epoch_ms());

    let id = Uuid::new_v4();
    env.state
        .store
        .insert_job(NewJobRecord {
            id,
            source_url: "https://www.facebook.com/watch/?v=1".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Album,
            title: Some("Delete Test".to_string()),
        })
        .await
        .expect("insert job");
    env.state
        .store
        .update_job(
            id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![
                    StoredFile {
                        object_key: key1.to_string(),
                        filename: "a.mp4".to_string(),
                        content_type: "video/mp4".to_string(),
                        size_bytes: 3,
                        crc32: crc32_ieee(b"AAA", 0),
                    },
                    StoredFile {
                        object_key: key2.to_string(),
                        filename: "b.mp4".to_string(),
                        content_type: "video/mp4".to_string(),
                        size_bytes: 3,
                        crc32: crc32_ieee(b"BBB", 0),
                    },
                ]),
                expires_at_ms: Some(Some(now_epoch_ms() + 3_600_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update job");

    let (status, json) = send_json(&env.app, Method::DELETE, &format!("/api/jobs/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["deleted"], true);
    assert!(!env.storage.contains_key(key1));
    assert!(!env.storage.contains_key(key2));
    assert!(env.state.store.get_job(id).await.expect("get").is_none());
}

#[tokio::test]
async fn ws_rejects_missing_token_and_upgrades_with_valid_token() {
    let env = TestEnv::new();

    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/ws")
                .header(header::CONNECTION, "upgrade")
                .header(header::UPGRADE, "websocket")
                .header(header::SEC_WEBSOCKET_VERSION, "13")
                .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = env.app.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let upgrade_req = format!(
        "GET /api/ws?token={TEST_TOKEN} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream
        .write_all(upgrade_req.as_bytes())
        .await
        .expect("write upgrade");

    let mut buf = vec![0u8; 1024];
    let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
        .await
        .expect("read timeout")
        .expect("read bytes");
    let response_text = String::from_utf8_lossy(&buf[..n]);
    assert!(response_text.starts_with("HTTP/1.1 101"));

    server.abort();
}

#[tokio::test]
async fn update_ytdlp_missing_binary_returns_502() {
    let env = TestEnv::new();
    let (status, json) = send_json(&env.app, Method::POST, "/api/system/update-ytdlp", None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(json["error"]["code"], "external_tool");
}

#[tokio::test]
async fn download_job_archive_streams_valid_zip_from_object_storage() {
    assert_eq!(crc32_ieee(b"123456789", 0), 0xCBF4_3926);

    let env = TestEnv::new();
    let data1 = b"FACEBOOK_PHOTO_BYTES_11111".to_vec();
    let data2 = b"INSTAGRAM_PHOTO_BYTES_22222222".to_vec();
    let data3 = b"VIETNAMESE_UTF8_FILE_333".to_vec();

    let key1 = "jobs/alb/000_photo.jpg";
    let key2 = "jobs/alb/001_photo.jpg";
    let key3 = "jobs/alb/002_anh_dep.jpg";
    env.storage.put_raw(key1, data1.clone(), "image/jpeg", now_epoch_ms());
    env.storage.put_raw(key2, data2.clone(), "image/jpeg", now_epoch_ms());
    env.storage.put_raw(key3, data3.clone(), "image/jpeg", now_epoch_ms());

    let album_id = Uuid::new_v4();
    env.state
        .store
        .insert_job(NewJobRecord {
            id: album_id,
            source_url: "https://www.facebook.com/media/set/1".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Album,
            title: Some("Bộ sưu tập: 2026".to_string()),
        })
        .await
        .expect("insert album");
    env.state
        .store
        .update_job(
            album_id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![
                    StoredFile {
                        object_key: key1.to_string(),
                        filename: "photo.jpg".to_string(),
                        content_type: "image/jpeg".to_string(),
                        size_bytes: data1.len() as u64,
                        crc32: crc32_ieee(&data1, 0),
                    },
                    StoredFile {
                        object_key: key2.to_string(),
                        filename: "photo.jpg".to_string(),
                        content_type: "image/jpeg".to_string(),
                        size_bytes: data2.len() as u64,
                        crc32: crc32_ieee(&data2, 0),
                    },
                    StoredFile {
                        object_key: key3.to_string(),
                        filename: "ảnh_đẹp.jpg".to_string(),
                        content_type: "image/jpeg".to_string(),
                        size_bytes: data3.len() as u64,
                        crc32: crc32_ieee(&data3, 0),
                    },
                ]),
                expires_at_ms: Some(Some(now_epoch_ms() + 3_600_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update album");

    // Get signed archive link
    let (status, link_json) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/jobs/{album_id}/archive/link"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let archive_url = link_json["url"].as_str().expect("archive url");
    assert!(archive_url.starts_with(&format!("/dl/archive/{album_id}?exp=")));
    assert!(!archive_url.contains(TEST_TOKEN));

    // Fetch public signed archive URL without API_TOKEN
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(archive_url)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );
    let declared_len: usize = res
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .expect("content-length")
        .parse()
        .expect("parse content-length");

    let zip = res.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(zip.len(), declared_len);

    let expected = [
        ("photo.jpg", data1.as_slice()),
        ("photo_2.jpg", data2.as_slice()),
        ("ảnh_đẹp.jpg", data3.as_slice()),
    ];
    let read_u16 = |off: usize| u16::from_le_bytes([zip[off], zip[off + 1]]);
    let read_u32 =
        |off: usize| u32::from_le_bytes([zip[off], zip[off + 1], zip[off + 2], zip[off + 3]]);

    let mut cursor = 0usize;
    let mut local_offsets = Vec::new();
    for (exp_name, exp_bytes) in expected {
        assert_eq!(read_u32(cursor), 0x0403_4b50);
        assert_eq!(read_u16(cursor + 6), 0x0800);
        assert_eq!(read_u16(cursor + 8), 0);
        let crc = read_u32(cursor + 14);
        let comp_size = read_u32(cursor + 18) as usize;
        let name_len = read_u16(cursor + 26) as usize;
        let name = std::str::from_utf8(&zip[cursor + 30..cursor + 30 + name_len])
            .expect("utf8 entry name");
        let payload_start = cursor + 30 + name_len;
        let payload = &zip[payload_start..payload_start + comp_size];

        assert_eq!(name, exp_name);
        assert_eq!(payload, exp_bytes);
        assert_eq!(crc, crc32_ieee(exp_bytes, 0));

        local_offsets.push(cursor as u32);
        cursor = payload_start + comp_size;
    }

    let cd_start = cursor;
    for (idx, (exp_name, _)) in expected.iter().enumerate() {
        assert_eq!(read_u32(cursor), 0x0201_4b50);
        let name_len = read_u16(cursor + 28) as usize;
        assert_eq!(read_u32(cursor + 42), local_offsets[idx]);
        let name = std::str::from_utf8(&zip[cursor + 46..cursor + 46 + name_len])
            .expect("utf8 cd name");
        assert_eq!(name, *exp_name);
        cursor += 46 + name_len;
    }
    let cd_size = cursor - cd_start;
    assert_eq!(read_u32(cursor), 0x0605_4b50);
    assert_eq!(read_u32(cursor + 12) as usize, cd_size);
    assert_eq!(read_u32(cursor + 16) as usize, cd_start);
    assert_eq!(cursor + 22, zip.len());

    // Expired album -> 410 Gone
    env.state
        .store
        .update_job(
            album_id,
            JobPatch {
                expires_at_ms: Some(Some(now_epoch_ms() - 1000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("expire");
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(archive_url)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::GONE);
}

#[cfg(unix)]
#[tokio::test]
async fn server_lane_falls_back_from_ytdlp_to_gallery_dl_and_uploads() {
    use std::os::unix::fs::PermissionsExt;

    let (base_url, server) = start_mock_media_server(b"GALLERY_DL_IMG".to_vec(), Vec::new()).await;
    let dir = std::env::temp_dir().join(format!("smf-gdl-fallback-{}", Uuid::new_v4()));
    let temp_dir = dir.join("work");
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");

    let ytdlp_script = dir.join("mock-ytdlp-fail.sh");
    std::fs::write(
        &ytdlp_script,
        "#!/usr/bin/env bash\necho 'no video' >&2\nexit 1\n",
    )
    .expect("write ytdlp script");
    let mut yperms = std::fs::metadata(&ytdlp_script)
        .expect("meta")
        .permissions();
    yperms.set_mode(0o755);
    std::fs::set_permissions(&ytdlp_script, yperms).expect("chmod");

    let gdl_script = dir.join("mock-gallery-dl.sh");
    let gdl_body = format!(
        "#!/usr/bin/env bash\nprintf '%s' '[[2,{{\"title\":\"gdl_fallback\"}}],[3,\"{base_url}/photo.jpg\",{{\"extension\":\"jpg\"}}]]'\n"
    );
    std::fs::write(&gdl_script, gdl_body).expect("write gdl script");
    let mut gperms = std::fs::metadata(&gdl_script).expect("meta").permissions();
    gperms.set_mode(0o755);
    std::fs::set_permissions(&gdl_script, gperms).expect("chmod");

    let storage = Arc::new(InMemoryObjectStorage::new("smf-temp-downloads"));
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        api_token: TEST_TOKEN.to_string(),
        temp_dir: temp_dir.clone(),
        db_path: PathBuf::from(":memory:"),
        ytdlp_path: ytdlp_script.to_string_lossy().into_owned(),
        gallery_dl_path: gdl_script.to_string_lossy().into_owned(),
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
    let app = social_media_flexible::build_router(state);

    let (status, json) = send_json(
        &app,
        Method::POST,
        "/api/jobs",
        Some(json!({ "source_url": "https://www.instagram.com/p/fallback/" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(json).expect("created");
    let done = poll_until_terminal(&app, created.id).await;
    assert_eq!(done.status, JobStatus::Completed);
    assert_eq!(done.output_files.len(), 1);
    assert_eq!(
        storage.get_bytes(&done.output_files[0].object_key),
        Some(b"GALLERY_DL_IMG".to_vec())
    );
    assert!(std::fs::read_dir(&temp_dir).expect("read").next().is_none());

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
