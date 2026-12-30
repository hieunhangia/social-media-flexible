use std::path::PathBuf;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::Method;
use axum::http::Request;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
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
use social_media_flexible::storage::SqliteStore;
use http_body_util::BodyExt;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tower::ServiceExt;
use uuid::Uuid;

const TEST_TOKEN: &str = "jobs-api-test-token";

struct TestEnv {
    dir: PathBuf,
    state: AppState,
    app: Router,
}

impl TestEnv {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("smf-jobs-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let download_dir = dir.join("downloads");
        std::fs::create_dir_all(&download_dir).expect("create download dir");

        let config = AppConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            api_token: TEST_TOKEN.to_string(),
            download_dir,
            db_path: PathBuf::from(":memory:"),
            ytdlp_path: "definitely-missing-yt-dlp-binary".to_string(),
            gallery_dl_path: "definitely-missing-gallery-dl-binary".to_string(),
            ffmpeg_path: "definitely-missing-ffmpeg-binary".to_string(),
            deno_path: "definitely-missing-deno-binary".to_string(),
            allowed_origins: Vec::new(),
            file_ttl_hours: 24,
            max_storage_mb: 20480,
        };
        let store = SqliteStore::open_in_memory().expect("in-memory sqlite");
        let state = AppState::new(config, store).expect("app state");
        let app = social_media_flexible::build_router(state.clone());
        Self { dir, state, app }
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
async fn direct_single_and_album_download_with_collision_safe_naming() {
    let img1 = b"FAKE_JPEG_ONE_1234567890".to_vec();
    let img2 = b"FAKE_JPEG_TWO_0987654321".to_vec();
    let (base_url, _server) = start_mock_media_server(img1.clone(), img2.clone()).await;
    let env = TestEnv::new();

    let mut rx = env.state.manager.subscribe();

    // 1. Single direct image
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
    assert_eq!(completed.output_paths.len(), 1);
    let first_path = PathBuf::from(&completed.output_paths[0]);
    assert_eq!(
        first_path.file_name().and_then(|s| s.to_str()),
        Some("photo.jpg")
    );
    assert_eq!(std::fs::read(&first_path).expect("read first"), img1);

    // 2. Duplicate identical job -> collision-safe _2 name
    let (status, json) = send_json(&env.app, Method::POST, "/api/jobs", Some(payload)).await;
    assert_eq!(status, StatusCode::CREATED);
    let dup_created: Job = serde_json::from_value(json).expect("dup created");
    let dup_completed = poll_until_terminal(&env.app, dup_created.id).await;
    assert_eq!(dup_completed.status, JobStatus::Completed);
    assert_eq!(dup_completed.output_paths.len(), 1);
    let second_path = PathBuf::from(&dup_completed.output_paths[0]);
    assert_eq!(
        second_path.file_name().and_then(|s| s.to_str()),
        Some("photo_2.jpg")
    );
    assert_eq!(std::fs::read(&second_path).expect("read second"), img1);

    // 3. Album job (2 items)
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
    assert_eq!(album_done.output_paths.len(), 2);
    assert_eq!(
        std::fs::read(&album_done.output_paths[0]).expect("read album 1"),
        img1
    );
    assert_eq!(
        std::fs::read(&album_done.output_paths[1]).expect("read album 2"),
        img2
    );

    // Verify broadcast stream received JobCreated and JobUpdated(Completed)
    let mut saw_created = false;
    let mut saw_completed = false;
    while let Ok(evt) = rx.try_recv() {
        match evt {
            JobEvent::JobCreated { job } if job.id == created.id => saw_created = true,
            JobEvent::JobUpdated { job }
                if job.id == created.id && job.status == JobStatus::Completed =>
            {
                saw_completed = true
            }
            _ => {}
        }
    }
    assert!(saw_created, "expected JobCreated event");
    assert!(saw_completed, "expected JobUpdated(Completed) event");

    // Verify list endpoint
    let (status, json) =
        send_json(&env.app, Method::GET, "/api/jobs?limit=10&offset=0", None).await;
    assert_eq!(status, StatusCode::OK);
    let listed: Vec<Job> = serde_json::from_value(json["jobs"].clone()).expect("jobs array");
    assert_eq!(listed.len(), 3);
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
    assert!(
        jobs.is_empty(),
        "expected zero rows after validation errors"
    );
}

#[tokio::test]
async fn cancel_slow_download_and_idempotent_cancel_completed() {
    let (base_url, _server) = start_slow_server().await;
    let env = TestEnv::new();

    // Slow download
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

    // Give worker task time to unwind and ensure it stays Canceled and removes .part
    tokio::time::sleep(Duration::from_millis(250)).await;
    let after = env
        .state
        .manager
        .get_job(created.id)
        .await
        .expect("get after");
    assert_eq!(after.status, JobStatus::Canceled);
    let part_path = env
        .state
        .config
        .download_dir
        .join("tiktok")
        .join("slow.mp4.part");
    assert!(!part_path.exists(), ".part file should be cleaned up");

    // Canceling a Completed job is idempotent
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
async fn retry_validation_for_direct_and_failed_ytdlp_jobs() {
    let env = TestEnv::new();

    // Direct failed job -> retry returns 400
    let direct_id = Uuid::new_v4();
    env.state
        .store
        .insert_job(NewJobRecord {
            id: direct_id,
            source_url: "https://www.instagram.com/p/direct/".to_string(),
            platform: Platform::Instagram,
            lane: JobLane::Direct,
            media_kind: MediaKind::Image,
            title: None,
        })
        .await
        .expect("insert direct");
    env.state
        .store
        .update_job(
            direct_id,
            JobPatch {
                status: Some(JobStatus::Failed),
                error_message: Some(Some("boom".to_string())),
                ..JobPatch::default()
            },
        )
        .await
        .expect("mark direct failed");

    let (status, json) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/jobs/{direct_id}/retry"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["code"], "bad_request");

    // Ytdlp job (missing binary) -> fails, retry returns 200 and fails cleanly again
    let (status, json) = send_json(
        &env.app,
        Method::POST,
        "/api/jobs",
        Some(json!({ "source_url": "https://www.facebook.com/watch/?v=42" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let server_job: Job = serde_json::from_value(json).expect("server job");
    assert_eq!(server_job.lane, JobLane::Server);

    let first_fail = poll_until_terminal(&env.app, server_job.id).await;
    assert_eq!(first_fail.status, JobStatus::Failed);
    assert!(first_fail.error_message.is_some());

    let (retry_status, retry_json) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/jobs/{}/retry", server_job.id),
        None,
    )
    .await;
    assert_eq!(retry_status, StatusCode::OK);
    let retried: Job = serde_json::from_value(retry_json).expect("retried job");
    assert_eq!(retried.status, JobStatus::Queued);
    assert_eq!(retried.progress_percent, 0.0);

    let second_fail = poll_until_terminal(&env.app, server_job.id).await;
    assert_eq!(second_fail.status, JobStatus::Failed);
}

#[tokio::test]
async fn delete_job_removes_inside_files_and_protects_outside_files() {
    let env = TestEnv::new();
    let inside_dir = env.state.config.download_dir.join("facebook");
    std::fs::create_dir_all(&inside_dir).expect("create inside dir");
    let inside_file = inside_dir.join("inside.mp4");
    std::fs::write(&inside_file, b"inside").expect("write inside");

    let outside_file = env.dir.join("outside.txt");
    std::fs::write(&outside_file, b"keep-me").expect("write outside");

    let id = Uuid::new_v4();
    env.state
        .store
        .insert_job(NewJobRecord {
            id,
            source_url: "https://www.facebook.com/watch/?v=1".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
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
                output_paths: Some(vec![
                    inside_file.to_string_lossy().into_owned(),
                    outside_file.to_string_lossy().into_owned(),
                ]),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update job");

    let (status, json) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/api/jobs/{id}?delete_files=true"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["deleted"], true);
    assert!(!inside_file.exists(), "inside file must be deleted");
    assert!(outside_file.exists(), "outside file must NOT be deleted");
    assert!(env.state.store.get_job(id).await.expect("get").is_none());
}

#[tokio::test]
async fn ws_rejects_missing_token_and_upgrades_with_valid_token() {
    let env = TestEnv::new();

    // Missing token -> 401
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

    // Real TCP server upgrade handshake with ?token=...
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
    assert!(
        response_text.starts_with("HTTP/1.1 101"),
        "expected 101 Switching Protocols, got: {response_text}"
    );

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
async fn download_job_file_streams_bytes_ranges_and_blocks_traversal() {
    let env = TestEnv::new();
    let fb_dir = env.state.config.download_dir.join("facebook");
    std::fs::create_dir_all(&fb_dir).expect("create fb dir");
    let media_bytes = b"0123456789ABCDEF".to_vec();
    let inside_file = fb_dir.join("Video_tiếng_Việt.mp4");
    std::fs::write(&inside_file, &media_bytes).expect("write inside file");

    let missing_file = fb_dir.join("deleted.mp4");
    let outside_file = env.dir.join("secret.txt");
    std::fs::write(&outside_file, b"TOP_SECRET").expect("write outside file");

    let id = Uuid::new_v4();
    env.state
        .store
        .insert_job(NewJobRecord {
            id,
            source_url: "https://www.facebook.com/watch/?v=77".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("Download Test".to_string()),
        })
        .await
        .expect("insert job");
    env.state
        .store
        .update_job(
            id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_paths: Some(vec![
                    inside_file.to_string_lossy().into_owned(),
                    outside_file.to_string_lossy().into_owned(),
                    missing_file.to_string_lossy().into_owned(),
                ]),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update job");

    // 1. Valid Bearer auth -> 200 OK, exact bytes, attachment + nosniff
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{id}/files/0"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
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
    assert!(
        disp.starts_with("attachment; filename=\""),
        "unexpected content-disposition: {disp}"
    );
    assert!(
        disp.contains("filename*=UTF-8''Video_ti%E1%BA%BFng_Vi%E1%BB%87t.mp4"),
        "missing RFC 5987 UTF-8 filename in: {disp}"
    );
    assert_eq!(
        res.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let body = res.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(&body[..], &media_bytes[..]);

    // 2. Range request -> 206 Partial Content with 4-byte slice
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{id}/files/0"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
                .header(header::RANGE, "bytes=0-3")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
    let body = res.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(&body[..], b"0123");

    // 3. Query param token -> 200 OK
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{id}/files/0?token={TEST_TOKEN}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::OK);

    // 4. Missing token -> 401 Unauthorized
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{id}/files/0"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // 5. Out-of-range index -> 404 Not Found
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{id}/files/99"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // 6. Path outside download_dir -> 404 Not Found
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{id}/files/1"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // 7. Deleted/missing file inside download_dir -> 404 Not Found
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{id}/files/2"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn direct_job_forwards_domain_matched_cookie_header() {
    use axum::http::HeaderMap;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    let seen_cookie: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let seen_cookie_route = Arc::clone(&seen_cookie);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = Router::new().route(
        "/secure/photo.jpg",
        get(move |headers: HeaderMap| {
            let slot = Arc::clone(&seen_cookie_route);
            async move {
                let value = headers
                    .get(header::COOKIE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                *slot.lock().await = value;
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "image/jpeg")],
                    b"COOKIE_OK".to_vec(),
                )
                    .into_response()
            }
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let env = TestEnv::new();
    let payload = json!({
        "source_url": "https://www.instagram.com/p/cookie-test/",
        "title": "Cookie Photo",
        "direct_items": [{
            "url": format!("http://{addr}/secure/photo.jpg"),
            "audio_url": null,
            "filename_hint": "cookie.jpg",
            "media_kind": "image",
            "headers": {}
        }],
        "cookies": [
            {
                "domain": "127.0.0.1",
                "name": "matched",
                "value": "yes123",
                "path": "/secure",
                "secure": false,
                "expires": 4102444800i64
            },
            {
                "domain": "other.example",
                "name": "wrong_domain",
                "value": "nope",
                "path": "/",
                "secure": false,
                "expires": 4102444800i64
            },
            {
                "domain": "127.0.0.1",
                "name": "secure_only",
                "value": "nope",
                "path": "/",
                "secure": true,
                "expires": 4102444800i64
            }
        ]
    });

    let (status, json) = send_json(&env.app, Method::POST, "/api/jobs", Some(payload)).await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(json).expect("created");
    let done = poll_until_terminal(&env.app, created.id).await;
    assert_eq!(done.status, JobStatus::Completed);
    assert_eq!(seen_cookie.lock().await.as_deref(), Some("matched=yes123"));

    server.abort();
}

#[tokio::test]
async fn server_lane_falls_back_from_ytdlp_to_gallery_dl() {
    use std::os::unix::fs::PermissionsExt;

    let (base_url, server) = start_mock_media_server(b"GALLERY_DL_IMG".to_vec(), Vec::new()).await;
    let dir = std::env::temp_dir().join(format!("smf-gdl-fallback-{}", Uuid::new_v4()));
    let download_dir = dir.join("downloads");
    std::fs::create_dir_all(&download_dir).expect("create download dir");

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

    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        api_token: TEST_TOKEN.to_string(),
        download_dir,
        db_path: PathBuf::from(":memory:"),
        ytdlp_path: ytdlp_script.to_string_lossy().into_owned(),
        gallery_dl_path: gdl_script.to_string_lossy().into_owned(),
        ffmpeg_path: "definitely-missing-ffmpeg".to_string(),
        deno_path: "definitely-missing-deno".to_string(),
        allowed_origins: Vec::new(),
        file_ttl_hours: 24,
        max_storage_mb: 20480,
    };
    let store = SqliteStore::open_in_memory().expect("in-memory sqlite");
    let state = AppState::new(config, store).expect("app state");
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
    assert_eq!(created.lane, JobLane::Server);

    let done = poll_until_terminal(&app, created.id).await;
    assert_eq!(done.status, JobStatus::Completed);
    assert_eq!(done.media_kind, MediaKind::Image);
    assert_eq!(done.output_paths.len(), 1);
    assert_eq!(
        std::fs::read(&done.output_paths[0]).expect("read downloaded"),
        b"GALLERY_DL_IMG"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn download_job_archive_streams_valid_zip_with_dedup_utf8_and_bounds() {
    use social_media_flexible::core::zip_store::crc32_ieee;

    assert_eq!(crc32_ieee(b"123456789", 0), 0xCBF4_3926);
    let partial = crc32_ieee(b"1234", 0);
    assert_eq!(crc32_ieee(b"56789", partial), 0xCBF4_3926);

    let env = TestEnv::new();
    let fb_dir = env.state.config.download_dir.join("facebook");
    let ig_dir = env.state.config.download_dir.join("instagram");
    std::fs::create_dir_all(&fb_dir).expect("create fb dir");
    std::fs::create_dir_all(&ig_dir).expect("create ig dir");

    let file1 = fb_dir.join("photo.jpg");
    let data1 = b"FACEBOOK_PHOTO_BYTES_11111".to_vec();
    std::fs::write(&file1, &data1).expect("write file1");

    let file2 = ig_dir.join("photo.jpg");
    let data2 = b"INSTAGRAM_PHOTO_BYTES_22222222".to_vec();
    std::fs::write(&file2, &data2).expect("write file2");

    let file3 = fb_dir.join("ảnh_đẹp.jpg");
    let data3 = b"VIETNAMESE_UTF8_FILE_333".to_vec();
    std::fs::write(&file3, &data3).expect("write file3");

    let outside_file = env.dir.join("secret.txt");
    std::fs::write(&outside_file, b"TOP_SECRET").expect("write outside");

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
                output_paths: Some(vec![
                    file1.to_string_lossy().into_owned(),
                    file2.to_string_lossy().into_owned(),
                    file3.to_string_lossy().into_owned(),
                    outside_file.to_string_lossy().into_owned(),
                ]),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update album");

    // 1. Missing token -> 401
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{album_id}/archive"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // 2. Valid request -> 200 OK with valid ZIP binary
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{album_id}/archive?token={TEST_TOKEN}"))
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
    assert_eq!(
        res.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let disp = res
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .expect("content-disposition");
    assert!(disp.starts_with("attachment; filename=\""));
    assert!(disp.contains(".zip"));

    let declared_len: usize = res
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .expect("content-length")
        .parse()
        .expect("parse content-length");

    let zip = res.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(zip.len(), declared_len);

    // Parse Local File Headers & payloads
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
        assert_eq!(read_u32(cursor), 0x0403_4b50, "local header sig");
        assert_eq!(read_u16(cursor + 4), 20);
        assert_eq!(read_u16(cursor + 6), 0x0800, "utf8 flag");
        assert_eq!(read_u16(cursor + 8), 0, "store method");
        let crc = read_u32(cursor + 14);
        let comp_size = read_u32(cursor + 18) as usize;
        let uncomp_size = read_u32(cursor + 22) as usize;
        let name_len = read_u16(cursor + 26) as usize;
        let extra_len = read_u16(cursor + 28) as usize;
        let name = std::str::from_utf8(&zip[cursor + 30..cursor + 30 + name_len])
            .expect("utf8 entry name");
        let payload_start = cursor + 30 + name_len + extra_len;
        let payload = &zip[payload_start..payload_start + comp_size];

        assert_eq!(name, exp_name);
        assert_eq!(comp_size, exp_bytes.len());
        assert_eq!(uncomp_size, exp_bytes.len());
        assert_eq!(payload, exp_bytes);
        assert_eq!(crc, crc32_ieee(exp_bytes, 0));

        local_offsets.push(cursor as u32);
        cursor = payload_start + comp_size;
    }

    // Parse Central Directory Headers
    let cd_start = cursor;
    for (idx, (exp_name, exp_bytes)) in expected.iter().enumerate() {
        assert_eq!(read_u32(cursor), 0x0201_4b50, "central dir sig");
        assert_eq!(read_u16(cursor + 8), 0x0800, "cd utf8 flag");
        assert_eq!(read_u16(cursor + 10), 0, "cd store method");
        assert_eq!(read_u32(cursor + 16), crc32_ieee(exp_bytes, 0));
        assert_eq!(read_u32(cursor + 20) as usize, exp_bytes.len());
        assert_eq!(read_u32(cursor + 24) as usize, exp_bytes.len());
        let name_len = read_u16(cursor + 28) as usize;
        let local_off = read_u32(cursor + 42);
        let name =
            std::str::from_utf8(&zip[cursor + 46..cursor + 46 + name_len]).expect("utf8 cd name");
        assert_eq!(name, *exp_name);
        assert_eq!(local_off, local_offsets[idx]);
        cursor += 46 + name_len;
    }
    let cd_size = cursor - cd_start;

    // Parse End of Central Directory
    assert_eq!(read_u32(cursor), 0x0605_4b50, "eocd sig");
    assert_eq!(read_u16(cursor + 8), expected.len() as u16);
    assert_eq!(read_u16(cursor + 10), expected.len() as u16);
    assert_eq!(read_u32(cursor + 12) as usize, cd_size);
    assert_eq!(read_u32(cursor + 16) as usize, cd_start);
    assert_eq!(read_u16(cursor + 20), 0);
    assert_eq!(cursor + 22, zip.len());

    // 3. Empty outputs -> 404
    let empty_id = Uuid::new_v4();
    env.state
        .store
        .insert_job(NewJobRecord {
            id: empty_id,
            source_url: "https://www.facebook.com/media/set/empty".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Album,
            title: None,
        })
        .await
        .expect("insert empty");
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{empty_id}/archive"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // 4. Only outside files -> 404
    let outside_only_id = Uuid::new_v4();
    env.state
        .store
        .insert_job(NewJobRecord {
            id: outside_only_id,
            source_url: "https://www.facebook.com/media/set/outside".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Album,
            title: None,
        })
        .await
        .expect("insert outside only");
    env.state
        .store
        .update_job(
            outside_only_id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_paths: Some(vec![outside_file.to_string_lossy().into_owned()]),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update outside only");
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{outside_only_id}/archive"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}
