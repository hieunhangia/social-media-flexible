use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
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
use smf_core::core::error::AppError;
use smf_core::core::manager::JobEvent;
use smf_core::core::models::Job;
use smf_core::core::models::JobLane;
use smf_core::core::models::JobPatch;
use smf_core::core::models::JobStatus;
use smf_core::core::models::MediaKind;
use smf_core::core::models::NewJobRecord;
use smf_core::core::models::Platform;
use smf_core::core::models::StoredFile;
use smf_core::core::models::now_epoch_ms;
use smf_core::core::zip_store::crc32_ieee;
use smf_core::storage::BoxFuture;
use smf_core::storage::FileStorage;
use smf_core::storage::LocalFileStorage;
use smf_core::storage::OpenedFile;
use smf_core::storage::StorageInfo;
use smf_core::storage::StoredFileSummary;
use smf_server::api::auth::SESSION_COOKIE_NAME;
use smf_server::api::state::AppState;
use smf_server::crypto::sha256_hex;
use smf_server::db::MemoryServerStore;
use smf_server::db::ServerStore;
use smf_server::config::AppConfig;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tower::ServiceExt;
use uuid::Uuid;

const TEST_SESSION_SECRET: &str = "jobs-api-test-session-secret-012345";
const TEST_SESSION_TOKEN: &str = "test-session-cookie-value-alpha";
const OTHER_SESSION_TOKEN: &str = "test-session-cookie-value-beta";

#[derive(Clone)]
struct TestStorage {
    inner: LocalFileStorage,
    fail_commits: Arc<AtomicBool>,
}

impl TestStorage {
    fn new(root_dir: PathBuf) -> Self {
        Self {
            inner: LocalFileStorage::new(root_dir),
            fail_commits: Arc::new(AtomicBool::new(false)),
        }
    }

    fn set_fail_commits(&self, fail: bool) {
        self.fail_commits.store(fail, Ordering::Relaxed);
    }

    fn put_raw(&self, key: &str, bytes: &[u8]) {
        let dest = self.inner.resolve_key(key).expect("resolve key");
        std::fs::create_dir_all(dest.parent().expect("parent")).expect("create parent");
        std::fs::write(&dest, bytes).expect("write raw");
    }

    fn get_bytes(&self, key: &str) -> Option<Vec<u8>> {
        let dest = self.inner.resolve_key(key).ok()?;
        std::fs::read(dest).ok()
    }

    fn contains_key(&self, key: &str) -> bool {
        self.inner.resolve_key(key).is_ok_and(|p| p.exists())
    }
}

impl FileStorage for TestStorage {
    fn init(&self) -> BoxFuture<'_, Result<(), AppError>> {
        self.inner.init()
    }

    fn health_check(&self) -> BoxFuture<'_, StorageInfo> {
        self.inner.health_check()
    }

    fn commit_file(&self, key: &str, source_path: &Path) -> BoxFuture<'_, Result<u64, AppError>> {
        if self.fail_commits.load(Ordering::Relaxed) {
            return Box::pin(async { Err(AppError::Storage("simulated commit failure".to_owned())) });
        }
        self.inner.commit_file(key, source_path)
    }

    fn commit_file_unique(
        &self,
        preferred_key: &str,
        source_path: &Path,
    ) -> BoxFuture<'_, Result<(String, u64), AppError>> {
        if self.fail_commits.load(Ordering::Relaxed) {
            return Box::pin(async { Err(AppError::Storage("simulated commit failure".to_owned())) });
        }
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
        self.inner.delete_files(keys)
    }

    fn list_files(&self) -> BoxFuture<'_, Result<Vec<StoredFileSummary>, AppError>> {
        self.inner.list_files()
    }

    fn compute_crc32(&self, key: &str) -> BoxFuture<'_, Result<u32, AppError>> {
        self.inner.compute_crc32(key)
    }
}

fn make_state_with_auth(config: AppConfig, storage: Arc<dyn FileStorage>) -> (AppState, Uuid, Uuid) {
    let mem = Arc::new(MemoryServerStore::new());
    let exp = now_epoch_ms() + 3_600_000;
    let user_id = mem.seed_user_session_sync(
        "sub-admin",
        "admin@example.com",
        &sha256_hex(TEST_SESSION_TOKEN.as_bytes()),
        exp,
    );
    mem.add_whitelisted_email_sync("other@example.com", Some("admin@example.com"));
    let other_user_id = mem.seed_user_session_sync(
        "sub-other",
        "other@example.com",
        &sha256_hex(OTHER_SESSION_TOKEN.as_bytes()),
        exp,
    );
    let db: Arc<dyn ServerStore> = mem;
    let state = AppState::new(config, db, storage).expect("app state");
    (state, user_id, other_user_id)
}

struct TestEnv {
    dir: PathBuf,
    storage: Arc<TestStorage>,
    state: AppState,
    app: Router,
    user_id: Uuid,
    other_user_id: Uuid,
}

impl TestEnv {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("smf-jobs-test-{}", Uuid::new_v4()));
        let temp_dir = dir.join("work");
        let storage_dir = dir.join("files");
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");
        std::fs::create_dir_all(&storage_dir).expect("create storage dir");

        let storage = Arc::new(TestStorage::new(storage_dir.clone()));
        let config = AppConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
            session_secret: TEST_SESSION_SECRET.to_string(),
            google_client_id: "test-google-client-id".to_string(),
            google_client_secret: "test-google-client-secret".to_string(),
            google_redirect_uri: None,
            admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
            session_ttl_seconds: 3600,
            temp_dir,
            storage_dir,
            ytdlp_path: "definitely-missing-yt-dlp-binary".to_string(),
            gallery_dl_path: "definitely-missing-gallery-dl-binary".to_string(),
            ffmpeg_path: "definitely-missing-ffmpeg-binary".to_string(),
            deno_path: "definitely-missing-deno-binary".to_string(),
            ytdlp: Default::default(),
            allowed_origins: Vec::new(),
            public_base_url: None,
            file_ttl_seconds: 3600,
            cleanup_interval_seconds: 60,
            tool_update_interval_seconds: 0,
            max_storage_mb: 20480,
        };
        let (state, user_id, other_user_id) = make_state_with_auth(config, storage.clone());
        let app = smf_server::build_router(state.clone());
        Self {
            dir,
            storage,
            state,
            app,
            user_id,
            other_user_id,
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
        .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}"));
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
async fn local_file_storage_rejects_path_traversal_keys() {
    let env = TestEnv::new();
    let storage = LocalFileStorage::new(env.state.config.storage_dir.clone());

    for bad in [
        "",
        "/etc/passwd",
        "../escape.mp4",
        "job/../../escape.mp4",
        "job\\evil.mp4",
        "job/nul\0name.mp4",
        "./rel.mp4",
    ] {
        let err = storage
            .resolve_key(bad)
            .expect_err("traversal key must be rejected");
        assert!(matches!(err, AppError::BadRequest(_)), "bad key: {bad}");
    }
}

#[tokio::test]
async fn direct_single_skips_crc32_and_album_commits_atomically_with_lazy_zip() {
    let img1 = b"FAKE_JPEG_ONE_1234567890".to_vec();
    let img2 = b"FAKE_JPEG_TWO_0987654321".to_vec();
    let (base_url, _server) = start_mock_media_server(img1.clone(), img2.clone()).await;
    let env = TestEnv::new();
    let mut rx = env.state.manager.subscribe();

    let payload = json!({
        "source_url": format!("{base_url}/photo.jpg"),
        "title": "Single Photo"
    });

    let (status, json) = send_json(&env.app, Method::POST, "/api/jobs", Some(payload)).await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(json).expect("created job");
    assert_eq!(created.lane, JobLane::Direct);
    assert_eq!(created.media_kind, MediaKind::Image);

    let completed = poll_until_terminal(&env.app, created.id).await;
    assert_eq!(completed.status, JobStatus::Completed);
    assert_eq!(completed.progress_percent, 100.0);
    assert_eq!(completed.output_files.len(), 1);
    let file = &completed.output_files[0];
    assert_eq!(file.filename, "Single_Photo.jpg");
    assert_eq!(file.size_bytes, img1.len() as u64);
    assert_eq!(file.crc32, None, "single-file jobs must skip eager CRC32");
    assert_eq!(env.storage.get_bytes(&file.storage_key), Some(img1.clone()));
    let exp = completed.expires_at_ms.expect("expires_at_ms set");
    let expected_exp = now_epoch_ms() + 3_600_000;
    assert!((exp - expected_exp).abs() < 15_000);

    // Scratch dir must be completely empty after atomic rename commit.
    assert!(
        std::fs::read_dir(&env.state.config.temp_dir)
            .expect("read temp_dir")
            .next()
            .is_none()
    );

    // Downloading a single-file job as archive lazily computes CRC32 and produces a valid ZIP.
    let (status, link_json) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/jobs/{}/archive/link", created.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(link_json.get("mode").is_none());
    let zip_url = link_json["url"].as_str().expect("zip url");
    let zip_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(zip_url)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(zip_res.status(), StatusCode::OK);
    let zip_bytes = zip_res.into_body().collect().await.expect("body").to_bytes();
    let crc_in_zip = u32::from_le_bytes([zip_bytes[14], zip_bytes[15], zip_bytes[16], zip_bytes[17]]);
    assert_eq!(crc_in_zip, crc32_ieee(&img1, 0));

    // Server-lane album job (2 items via mock gallery-dl) eagerly computes SIMD CRC32
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("smf-album-crc-{}", Uuid::new_v4()));
        let temp_dir = dir.join("work");
        let storage_dir = dir.join("files");
        std::fs::create_dir_all(&temp_dir).expect("temp_dir");
        std::fs::create_dir_all(&storage_dir).expect("storage_dir");

        let ytdlp_script = dir.join("mock-yt-dlp.sh");
        let gdl_script = dir.join("mock-gallery-dl.sh");
        std::fs::write(&ytdlp_script, "#!/usr/bin/env bash\necho fail >&2\nexit 1\n")
            .expect("ytdlp");
        std::fs::write(
            &gdl_script,
            format!(
                "#!/usr/bin/env bash\nprintf '%s' '[[2,{{\"title\":\"My Album\"}}],[3,\"{base_url}/photo.jpg\",{{\"extension\":\"jpg\"}}],[3,\"{base_url}/photo2.jpg\",{{\"extension\":\"jpg\"}}]]'\n"
            ),
        )
        .expect("gdl");
        for p in [&ytdlp_script, &gdl_script] {
            let mut perms = std::fs::metadata(p).expect("meta").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(p, perms).expect("chmod");
        }

        let album_storage = Arc::new(TestStorage::new(storage_dir.clone()));
        let album_config = AppConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: TEST_SESSION_SECRET.to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
            temp_dir,
            storage_dir,
            ytdlp_path: ytdlp_script.to_string_lossy().into_owned(),
            gallery_dl_path: gdl_script.to_string_lossy().into_owned(),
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
        let (album_state, _, _) = make_state_with_auth(album_config, album_storage.clone());
        let album_app = smf_server::build_router(album_state);

        let album_payload = json!({
            "source_url": "https://www.facebook.com/media/set/123",
            "title": "My Album"
        });
        let (status, json) =
            send_json(&album_app, Method::POST, "/api/jobs", Some(album_payload)).await;
        assert_eq!(status, StatusCode::CREATED);
        let album_created: Job = serde_json::from_value(json).expect("album created");
        assert_eq!(album_created.lane, JobLane::Server);
        let album_done = poll_until_terminal(&album_app, album_created.id).await;
        assert_eq!(album_done.status, JobStatus::Completed);
        assert_eq!(album_done.media_kind, MediaKind::Album);
        assert_eq!(album_done.output_files.len(), 2);
        assert_eq!(album_done.output_files[0].crc32, Some(crc32_ieee(&img1, 0)));
        assert_eq!(album_done.output_files[1].crc32, Some(crc32_ieee(&img2, 0)));
        assert_eq!(
            album_storage.get_bytes(&album_done.output_files[0].storage_key),
            Some(img1)
        );
        assert_eq!(
            album_storage.get_bytes(&album_done.output_files[1].storage_key),
            Some(img2)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Broadcast events contain Created & Completed (no Uploading state)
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
    assert!(saw_created);
    assert!(saw_completed);
}

#[tokio::test]
async fn direct_job_forwards_referer_and_origin_headers_and_ignores_unsafe_referer() {
    use std::sync::Mutex;

    type SeenHeaders = Arc<Mutex<Vec<(Option<String>, Option<String>)>>>;
    let seen_headers: SeenHeaders = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen_headers);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = Router::new().route(
        "/photo.jpg",
        get(move |headers: axum::http::HeaderMap| {
            let seen = Arc::clone(&seen_srv);
            async move {
                let referer = headers
                    .get(header::REFERER)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let origin = headers
                    .get(header::ORIGIN)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                seen.lock().expect("lock").push((referer, origin));
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "image/jpeg")],
                    b"HEADER_CHECK_BYTES".to_vec(),
                )
                    .into_response()
            }
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let env = TestEnv::new();

    // Safe referer + origin are forwarded
    let (status, json) = send_json(
        &env.app,
        Method::POST,
        "/api/jobs",
        Some(json!({
            "source_url": format!("http://{addr}/photo.jpg"),
            "title": "Single Photo",
            "referer": "https://site.example/post",
            "origin": "https://site.example"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(json).expect("created");
    assert_eq!(created.lane, JobLane::Direct);
    let done = poll_until_terminal(&env.app, created.id).await;
    assert_eq!(done.status, JobStatus::Completed);
    assert_eq!(done.output_files[0].crc32, None);

    // Unsafe referer is ignored, job still completes without Referer header
    let (status, json) = send_json(
        &env.app,
        Method::POST,
        "/api/jobs",
        Some(json!({
            "source_url": format!("http://{addr}/photo.jpg"),
            "referer": "javascript:alert(1)"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created2: Job = serde_json::from_value(json).expect("created2");
    assert_eq!(created2.lane, JobLane::Direct);
    let done2 = poll_until_terminal(&env.app, created2.id).await;
    assert_eq!(done2.status, JobStatus::Completed);

    server.abort();

    let recorded = seen_headers.lock().expect("lock").clone();
    assert_eq!(recorded.len(), 2);
    assert_eq!(
        recorded[0],
        (
            Some("https://site.example/post".to_owned()),
            Some("https://site.example".to_owned())
        )
    );
    assert_eq!(recorded[1], (None, None));
}

#[tokio::test]
async fn commit_failure_cleans_up_storage_and_temp_dir() {
    let img1 = b"COMMIT_ROLLBACK_TEST".to_vec();
    let (base_url, _server) = start_mock_media_server(img1.clone(), img1).await;
    let env = TestEnv::new();
    env.storage.set_fail_commits(true);

    let payload = json!({
        "source_url": format!("{base_url}/photo.jpg"),
        "title": "Rollback"
    });

    let (status, json) = send_json(&env.app, Method::POST, "/api/jobs", Some(payload)).await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(json).expect("created");
    let done = poll_until_terminal(&env.app, created.id).await;
    assert_eq!(done.status, JobStatus::Failed);
    assert!(env.storage.list_files().await.expect("list").is_empty());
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
    let key = "test/000_video.mp4";
    env.storage.put_raw(key, &media_bytes);

    let id = Uuid::new_v4();
    env.state
        .db
        .insert_job(NewJobRecord {
            id,
            owner_id: Some(env.user_id),
            source_url: "https://www.facebook.com/watch/?v=77".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("Signed Link Test".to_string()),
        })
        .await
        .expect("insert job");
    env.state
        .db
        .update_job(
            id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![StoredFile {
                    storage_key: key.to_string(),
                    filename: "Video_tiếng_Việt.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: media_bytes.len() as u64,
                    crc32: None,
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
    assert!(link_json.get("mode").is_none());
    let link_url = link_json["url"].as_str().expect("url string");
    assert!(link_url.starts_with(&format!("/dl/file/{id}/0?exp=")));
    assert!(!link_url.contains(TEST_SESSION_SECRET));

    // Fetch public signed link WITHOUT session cookie -> 200 OK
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
    assert!(
        res.headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|e| e.starts_with('"') && e.ends_with('"')),
        "expected ETag header on /dl/file/ response"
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
    assert_eq!(
        res.headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 0-3/16")
    );
    let body = res.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(&body[..], b"0123");

    // Suffix range request -> 206 Partial Content
    let res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(link_url)
                .header(header::RANGE, "bytes=-4")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
    let body = res.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(&body[..], b"CDEF");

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
    let err_bytes = res.into_body().collect().await.expect("body").to_bytes();
    let unauth_json: Value = serde_json::from_slice(&err_bytes).expect("parse 401 json");
    assert_eq!(unauth_json["error"]["code"], "unauthorized");
    assert_eq!(unauth_json["error"]["detail_code"], "unauthorized");
    assert!(
        unauth_json["error"]["message"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        unauth_json["error"]["user_message"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && !s.is_ascii())
    );

    // Expire the job -> both /link and /dl/file return 410 Gone
    env.state
        .db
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
    assert_eq!(err_json["error"]["detail_code"], "file_expired");
    assert!(
        err_json["error"]["message"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        err_json["error"]["user_message"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && !s.is_ascii())
    );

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
async fn signed_link_response_returns_remaining_ttl_without_extra_mode() {
    let env = TestEnv::new();
    let media_bytes = b"LOCAL_FILE_BYTES".to_vec();
    let key = "pre/000_clip.mp4";
    env.storage.put_raw(key, &media_bytes);

    let id = Uuid::new_v4();
    env.state
        .db
        .insert_job(NewJobRecord {
            id,
            owner_id: Some(env.user_id),
            source_url: "https://www.tiktok.com/@u/video/1".to_string(),
            platform: Platform::Tiktok,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("Local".to_string()),
        })
        .await
        .expect("insert");
    env.state
        .db
        .update_job(
            id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![StoredFile {
                    storage_key: key.to_string(),
                    filename: "clip.mp4".to_string(),
                    content_type: "video/mp4".to_string(),
                    size_bytes: media_bytes.len() as u64,
                    crc32: None,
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
    assert!(link_json.get("mode").is_none());
    let exp_in = link_json["expires_in_seconds"].as_u64().expect("expires_in");
    assert!((1790..=1800).contains(&exp_in));
}

#[tokio::test]
async fn create_job_validation_errors_do_not_insert_rows() {
    let env = TestEnv::new();

    for payload in [
        json!({ "source_url": "" }),
        json!({ "source_url": "ftp://example.com/file.mp4" }),
        json!({ "source_url": "javascript:alert(1)" }),
    ] {
        let (status, json) = send_json(&env.app, Method::POST, "/api/jobs", Some(payload)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(json["error"]["code"], "bad_request");
        assert_eq!(json["error"]["detail_code"], "invalid_url");
        assert!(
            json["error"]["message"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert!(
            json["error"]["user_message"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && !s.is_ascii())
        );
    }

    let jobs = env.state.db.list_jobs(10, 0).await.expect("list jobs");
    assert!(jobs.is_empty());
}

#[tokio::test]
async fn cancel_slow_download_and_idempotent_cancel_completed() {
    let (base_url, _server) = start_slow_server().await;
    let env = TestEnv::new();

    let slow_payload = json!({
        "source_url": format!("{base_url}/slow.mp4"),
        "title": "Slow File"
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
    assert!(env.storage.list_files().await.expect("list").is_empty());

    let done_id = Uuid::new_v4();
    env.state
        .db
        .insert_job(NewJobRecord {
            id: done_id,
            owner_id: Some(env.user_id),
            source_url: "https://www.facebook.com/video/1".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Video,
            title: Some("Done".to_string()),
        })
        .await
        .expect("insert done");
    env.state
        .db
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
async fn delete_job_always_removes_files_from_storage() {
    let env = TestEnv::new();
    let key1 = "del/000_a.mp4";
    let key2 = "del/001_b.mp4";
    env.storage.put_raw(key1, b"AAA");
    env.storage.put_raw(key2, b"BBB");

    let id = Uuid::new_v4();
    env.state
        .db
        .insert_job(NewJobRecord {
            id,
            owner_id: Some(env.user_id),
            source_url: "https://www.facebook.com/watch/?v=1".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Album,
            title: Some("Delete Test".to_string()),
        })
        .await
        .expect("insert job");
    env.state
        .db
        .update_job(
            id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![
                    StoredFile {
                        storage_key: key1.to_string(),
                        filename: "a.mp4".to_string(),
                        content_type: "video/mp4".to_string(),
                        size_bytes: 3,
                        crc32: Some(crc32_ieee(b"AAA", 0)),
                    },
                    StoredFile {
                        storage_key: key2.to_string(),
                        filename: "b.mp4".to_string(),
                        content_type: "video/mp4".to_string(),
                        size_bytes: 3,
                        crc32: Some(crc32_ieee(b"BBB", 0)),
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
    assert!(!env.state.config.storage_dir.join("del").exists());
    assert!(env.state.db.get_job(id).await.expect("get").is_none());
}

#[tokio::test]
async fn ws_rejects_missing_session_and_upgrades_with_valid_session() {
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
        "GET /api/ws HTTP/1.1\r\n\
         Cookie: {SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}\r\n\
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
async fn update_ytdlp_endpoint_removed_returns_404() {
    let env = TestEnv::new();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/system/update-ytdlp")
        .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}"))
        .body(Body::empty())
        .expect("build request");
    let res = env.app.clone().oneshot(req).await.expect("send request");
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn failed_job_exposes_user_error_on_rest_and_ws() {
    async fn read_ws_text_frame(stream: &mut TcpStream) -> String {
        loop {
            let mut hdr = [0u8; 2];
            stream.read_exact(&mut hdr).await.expect("read ws hdr");
            let opcode = hdr[0] & 0x0f;
            let len_code = hdr[1] & 0x7f;
            let masked = (hdr[1] & 0x80) != 0;
            let len = match len_code {
                0..=125 => len_code as usize,
                126 => {
                    let mut ext = [0u8; 2];
                    stream.read_exact(&mut ext).await.expect("read ws len16");
                    u16::from_be_bytes(ext) as usize
                }
                _ => {
                    let mut ext = [0u8; 8];
                    stream.read_exact(&mut ext).await.expect("read ws len64");
                    u64::from_be_bytes(ext) as usize
                }
            };
            let mask = if masked {
                let mut m = [0u8; 4];
                stream.read_exact(&mut m).await.expect("read ws mask");
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len];
            stream.read_exact(&mut payload).await.expect("read ws payload");
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }
            if opcode == 0x01 {
                return String::from_utf8(payload).expect("ws utf8 text");
            }
        }
    }

    let env = TestEnv::new();

    let failed_id = Uuid::new_v4();
    env.state
        .db
        .insert_job(NewJobRecord {
            id: failed_id,
            owner_id: Some(env.user_id),
            source_url: "https://www.tiktok.com/@user/video/10231".to_string(),
            platform: Platform::Tiktok,
            lane: JobLane::Server,
            media_kind: MediaKind::Video,
            title: Some("TikTok Locked".to_string()),
        })
        .await
        .expect("insert failed");
    env.state
        .db
        .update_job(
            failed_id,
            JobPatch {
                status: Some(JobStatus::Failed),
                error_message: Some(Some(
                    "ERROR: [TikTok] 10231: status == 10231: Region locked".to_string(),
                )),
                ..JobPatch::default()
            },
        )
        .await
        .expect("mark failed");

    let queued_id = Uuid::new_v4();
    env.state
        .db
        .insert_job(NewJobRecord {
            id: queued_id,
            owner_id: Some(env.user_id),
            source_url: "https://www.instagram.com/p/ok/".to_string(),
            platform: Platform::Instagram,
            lane: JobLane::Direct,
            media_kind: MediaKind::Image,
            title: Some("Still Queued".to_string()),
        })
        .await
        .expect("insert queued");

    // 1. GET /api/jobs/:id for failed and non-failed jobs
    let (status, failed_json) =
        send_json(&env.app, Method::GET, &format!("/api/jobs/{failed_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(failed_json["error_code"], "tiktok_region_locked");
    assert_eq!(failed_json["requires_cookie"], false);
    let failed_user_msg = failed_json["user_error_message"]
        .as_str()
        .expect("failed user_error_message");
    assert!(!failed_user_msg.is_empty() && !failed_user_msg.is_ascii());

    let (status, queued_json) =
        send_json(&env.app, Method::GET, &format!("/api/jobs/{queued_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(queued_json["error_code"].is_null());
    assert!(queued_json["user_error_message"].is_null());
    assert_eq!(queued_json["requires_cookie"], false);

    // 2. GET /api/jobs lists only the authenticated user's jobs
    let list_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/jobs")
                .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(list_res.status(), StatusCode::OK);
    let list_json: Vec<Value> = serde_json::from_slice(
        &list_res.into_body().collect().await.expect("body").to_bytes(),
    )
    .expect("json");
    assert_eq!(list_json.len(), 2);

    // Other user cannot see or access these jobs
    let other_list_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/jobs")
                .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={OTHER_SESSION_TOKEN}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(other_list_res.status(), StatusCode::OK);
    let other_list_json: Vec<Value> = serde_json::from_slice(
        &other_list_res.into_body().collect().await.expect("body").to_bytes(),
    )
    .expect("json");
    assert!(other_list_json.is_empty());

    let other_get_res = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/jobs/{failed_id}"))
                .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={OTHER_SESSION_TOKEN}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(other_get_res.status(), StatusCode::NOT_FOUND);

    // 3. WebSocket delivers events scoped to the authenticated user only
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = env.app.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let upgrade_req = format!(
        "GET /api/ws HTTP/1.1\r\n\
         Cookie: {SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}\r\n\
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

    let mut header_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !header_buf.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).await.expect("read hdr byte");
        header_buf.push(byte[0]);
    }
    assert!(String::from_utf8_lossy(&header_buf).starts_with("HTTP/1.1 101"));

    // Job created for OTHER user must NOT leak over this user's WS
    let _ = env
        .state
        .manager
        .submit_job(smf_core::core::manager::CreateJobInput {
            owner_id: Some(env.other_user_id),
            source_url: "https://www.tiktok.com/@other/video/999".to_string(),
            title: None,
            referer: None,
            origin: None,
            cookies: None,
            video_format_id: None,
            audio_format_id: None,
            download_mode: None,
        })
        .await
        .expect("submit other user job");
    let leaked =
        tokio::time::timeout(Duration::from_millis(200), read_ws_text_frame(&mut stream)).await;
    assert!(leaked.is_err(), "other user's job events must not leak over WS");

    // Cancel own queued job -> job_updated arrives automatically
    let (status, canceled_json) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/jobs/{queued_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(canceled_json["error_code"].is_null());
    assert!(canceled_json["user_error_message"].is_null());

    let updated_raw = tokio::time::timeout(Duration::from_secs(2), read_ws_text_frame(&mut stream))
        .await
        .expect("job_updated timeout");
    let updated_evt: Value = serde_json::from_str(&updated_raw).expect("parse job_updated");
    assert_eq!(updated_evt["type"], "job_updated");
    assert_eq!(updated_evt["job"]["id"], queued_id.to_string());
    assert!(updated_evt["job"]["error_code"].is_null());
    assert!(updated_evt["job"]["user_error_message"].is_null());

    // Create own job -> job_created arrives and failed job_updated carries error_code + user_error_message
    let (status, srv_json) = send_json(
        &env.app,
        Method::POST,
        "/api/jobs",
        Some(json!({ "source_url": "https://www.tiktok.com/@u/video/missingbin" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let srv_id = srv_json["id"].as_str().expect("srv id").to_string();

    let failed_evt = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let raw = read_ws_text_frame(&mut stream).await;
            let evt: Value = serde_json::from_str(&raw).expect("parse evt");
            if evt["type"] == "job_updated"
                && evt["job"]["id"] == srv_id
                && evt["job"]["status"] == "failed"
            {
                break evt;
            }
        }
    })
    .await
    .expect("timed out waiting for failed job_updated ws event");
    assert_eq!(failed_evt["job"]["error_code"], "tool_missing");
    assert!(
        failed_evt["job"]["user_error_message"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && !s.is_ascii())
    );

    server.abort();
}

#[tokio::test]
async fn download_job_archive_streams_valid_zip_from_local_storage() {
    assert_eq!(crc32_ieee(b"123456789", 0), 0xCBF4_3926);

    let env = TestEnv::new();
    let data1 = b"FACEBOOK_PHOTO_BYTES_11111".to_vec();
    let data2 = b"INSTAGRAM_PHOTO_BYTES_22222222".to_vec();
    let data3 = b"VIETNAMESE_UTF8_FILE_333".to_vec();

    let key1 = "alb/000_photo.jpg";
    let key2 = "alb/001_photo.jpg";
    let key3 = "alb/002_anh_dep.jpg";
    env.storage.put_raw(key1, &data1);
    env.storage.put_raw(key2, &data2);
    env.storage.put_raw(key3, &data3);

    let album_id = Uuid::new_v4();
    env.state
        .db
        .insert_job(NewJobRecord {
            id: album_id,
            owner_id: Some(env.user_id),
            source_url: "https://www.facebook.com/media/set/1".to_string(),
            platform: Platform::Facebook,
            lane: JobLane::Direct,
            media_kind: MediaKind::Album,
            title: Some("Bộ sưu tập: 2026".to_string()),
        })
        .await
        .expect("insert album");
    env.state
        .db
        .update_job(
            album_id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![
                    StoredFile {
                        storage_key: key1.to_string(),
                        filename: "photo.jpg".to_string(),
                        content_type: "image/jpeg".to_string(),
                        size_bytes: data1.len() as u64,
                        crc32: Some(crc32_ieee(&data1, 0)),
                    },
                    StoredFile {
                        storage_key: key2.to_string(),
                        filename: "photo.jpg".to_string(),
                        content_type: "image/jpeg".to_string(),
                        size_bytes: data2.len() as u64,
                        crc32: None, // exercise lazy CRC32 computation in archive handler
                    },
                    StoredFile {
                        storage_key: key3.to_string(),
                        filename: "ảnh_đẹp.jpg".to_string(),
                        content_type: "image/jpeg".to_string(),
                        size_bytes: data3.len() as u64,
                        crc32: Some(crc32_ieee(&data3, 0)),
                    },
                ]),
                expires_at_ms: Some(Some(now_epoch_ms() + 3_600_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update album");

    let (status, link_json) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/jobs/{album_id}/archive/link"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(link_json.get("mode").is_none());
    let archive_url = link_json["url"].as_str().expect("archive url");
    assert!(archive_url.starts_with(&format!("/dl/archive/{album_id}?exp=")));
    assert!(!archive_url.contains(TEST_SESSION_SECRET));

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
        .db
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
async fn server_lane_falls_back_from_ytdlp_to_gallery_dl_and_commits() {
    use std::os::unix::fs::PermissionsExt;

    let (base_url, server) = start_mock_media_server(b"GALLERY_DL_IMG".to_vec(), Vec::new()).await;
    let dir = std::env::temp_dir().join(format!("smf-gdl-fallback-{}", Uuid::new_v4()));
    let temp_dir = dir.join("work");
    let storage_dir = dir.join("files");
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");
    std::fs::create_dir_all(&storage_dir).expect("create storage dir");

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

    let storage = Arc::new(TestStorage::new(storage_dir.clone()));
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: TEST_SESSION_SECRET.to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir: temp_dir.clone(),
        storage_dir,
        ytdlp_path: ytdlp_script.to_string_lossy().into_owned(),
        gallery_dl_path: gdl_script.to_string_lossy().into_owned(),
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
    let (state, _, _) = make_state_with_auth(config, storage.clone());
    let app = smf_server::build_router(state);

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
        storage.get_bytes(&done.output_files[0].storage_key),
        Some(b"GALLERY_DL_IMG".to_vec())
    );
    assert!(std::fs::read_dir(&temp_dir).expect("read").next().is_none());

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn parallel_album_downloads_concurrently_and_preserves_order() {
    use std::os::unix::fs::PermissionsExt;

    let payloads: Vec<Vec<u8>> = (0..4)
        .map(|i| vec![(i + 1) as u8 * 17; 1024])
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");

    let p_srv = Arc::new(payloads.clone());
    let router = Router::new().route(
        "/img/{idx}",
        get(move |axum::extract::Path(idx): axum::extract::Path<usize>| {
            let p = Arc::clone(&p_srv);
            async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "image/jpeg")],
                    p[idx].clone(),
                )
                    .into_response()
            }
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let dir = std::env::temp_dir().join(format!("smf-parallel-album-{}", Uuid::new_v4()));
    let temp_dir = dir.join("work");
    let storage_dir = dir.join("files");
    std::fs::create_dir_all(&temp_dir).expect("temp_dir");
    std::fs::create_dir_all(&storage_dir).expect("storage_dir");

    let ytdlp_script = dir.join("mock-yt-dlp.sh");
    let gdl_script = dir.join("mock-gallery-dl.sh");
    std::fs::write(&ytdlp_script, "#!/usr/bin/env bash\necho fail >&2\nexit 1\n").expect("ytdlp");
    let gdl_entries = (0..4)
        .map(|i| {
            format!(
                ",[3,\"http://{addr}/img/{i}\",{{\"filename\":\"pic_{i}\",\"extension\":\"jpg\"}}]"
            )
        })
        .collect::<String>();
    std::fs::write(
        &gdl_script,
        format!(
            "#!/usr/bin/env bash\nprintf '%s' '[[2,{{\"title\":\"Parallel Album\"}}]{gdl_entries}]'\n"
        ),
    )
    .expect("gdl");
    for p in [&ytdlp_script, &gdl_script] {
        let mut perms = std::fs::metadata(p).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(p, perms).expect("chmod");
    }

    let storage = Arc::new(TestStorage::new(storage_dir.clone()));
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: TEST_SESSION_SECRET.to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir,
        storage_dir,
        ytdlp_path: ytdlp_script.to_string_lossy().into_owned(),
        gallery_dl_path: gdl_script.to_string_lossy().into_owned(),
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
    let (state, _, _) = make_state_with_auth(config, storage.clone());
    let app = smf_server::build_router(state);

    let started = tokio::time::Instant::now();
    let (status, json) = send_json(
        &app,
        Method::POST,
        "/api/jobs",
        Some(json!({
            "source_url": "https://www.instagram.com/p/parallel/",
            "title": "Parallel Album"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(json).expect("created");
    let done = poll_until_terminal(&app, created.id).await;
    let elapsed = started.elapsed();
    server.abort();

    assert_eq!(done.status, JobStatus::Completed);
    assert_eq!(done.media_kind, MediaKind::Album);
    assert_eq!(done.output_files.len(), 4);
    for (i, expected) in payloads.iter().enumerate() {
        let file = &done.output_files[i];
        assert_eq!(file.filename, format!("pic_{i}_{:02}.jpg", i + 1));
        assert_eq!(file.crc32, Some(crc32_ieee(expected, 0)));
        assert_eq!(storage.get_bytes(&file.storage_key), Some(expected.clone()));
    }
    assert!(
        elapsed < Duration::from_millis(750),
        "expected 4-way parallel album download (<750ms vs >=800ms sequential), took {elapsed:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn retry_failed_server_job_resumes_from_checkpoint() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicUsize;

    let total = 512 * 1024usize;
    let payload: Arc<Vec<u8>> = Arc::new((0..total).map(|i| ((i * 29 + 7) % 251) as u8).collect());
    let fail_upper = Arc::new(AtomicBool::new(true));
    let retry_low_hits = Arc::new(AtomicUsize::new(0));
    let in_retry = Arc::new(AtomicBool::new(false));

    let p_srv = Arc::clone(&payload);
    let f_srv = Arc::clone(&fail_upper);
    let low_hits_srv = Arc::clone(&retry_low_hits);
    let in_retry_srv = Arc::clone(&in_retry);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");

    let router = Router::new().route(
        "/video.mp4",
        get(move |headers: axum::http::HeaderMap| {
            let data = Arc::clone(&p_srv);
            let fail = f_srv.load(Ordering::SeqCst);
            let retry_phase = in_retry_srv.load(Ordering::SeqCst);
            let low_hits = Arc::clone(&low_hits_srv);
            async move {
                let raw_range = headers
                    .get(header::RANGE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let spec = raw_range.strip_prefix("bytes=").unwrap_or("0-");
                let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                let start: usize = s_str.parse().unwrap_or(0);
                let end: usize = if e_str.is_empty() {
                    data.len() - 1
                } else {
                    e_str.parse::<usize>().unwrap_or(data.len() - 1).min(data.len() - 1)
                };

                // Run 1: let first 256 KiB succeed so checkpoint is durably saved, fail everything >= 256 KiB.
                if fail && start >= 256 * 1024 {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                if retry_phase && start < 256 * 1024 {
                    low_hits.fetch_add(1, Ordering::SeqCst);
                }

                let slice = data[start..=end].to_vec();
                axum::response::Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::ETAG, "\"resume-v1\"")
                    .header(
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{}", data.len()),
                    )
                    .header(header::CONTENT_LENGTH, slice.len().to_string())
                    .body(Body::from(slice))
                    .unwrap()
            }
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let dir = std::env::temp_dir().join(format!("smf-retry-resume-{}", Uuid::new_v4()));
    let temp_dir = dir.join("work");
    let storage_dir = dir.join("files");
    std::fs::create_dir_all(&temp_dir).expect("create temp");
    std::fs::create_dir_all(&storage_dir).expect("create storage");

    let counter_file = dir.join("counter.txt");
    let ytdlp_script = dir.join("mock-yt-dlp-rotate.sh");
    // Rotate query `?sig=<n>` on retry to verify strong-ETag checkpoint resume works across signed URLs!
    let script = format!(
        "#!/usr/bin/env bash\n\
         n=0\n\
         if [ -f '{counter}' ]; then n=$(cat '{counter}'); fi\n\
         n=$((n+1))\n\
         echo \"$n\" > '{counter}'\n\
         printf '%s' '{{\"title\":\"resumed\",\"ext\":\"mp4\",\"url\":\"http://{addr}/video.mp4?sig='\"$n\"'\"}}'\n",
        counter = counter_file.display(),
        addr = addr,
    );
    std::fs::write(&ytdlp_script, script).expect("write mock ytdlp");
    let mut perms = std::fs::metadata(&ytdlp_script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&ytdlp_script, perms).expect("chmod");

    let storage = Arc::new(TestStorage::new(storage_dir.clone()));
    let config = AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: TEST_SESSION_SECRET.to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir: temp_dir.clone(),
        storage_dir,
        ytdlp_path: ytdlp_script.to_string_lossy().into_owned(),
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
    let (state, _, _) = make_state_with_auth(config, storage.clone());
    let app = smf_server::build_router(state);

    let (status, json) = send_json(
        &app,
        Method::POST,
        "/api/jobs",
        Some(json!({ "source_url": "https://www.tiktok.com/@u/video/resume1" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(json).expect("created");

    let failed = poll_until_terminal(&app, created.id).await;
    assert_eq!(failed.status, JobStatus::Failed);

    let short_id: String = created.id.simple().to_string().chars().take(8).collect();
    let job_dir = temp_dir.join(format!("job_{short_id}"));
    assert!(job_dir.exists(), "expected resumable job dir to be preserved on transfer failure");

    // Flip server healthy and retry!
    fail_upper.store(false, Ordering::SeqCst);
    in_retry.store(true, Ordering::SeqCst);

    let (status, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/jobs/{}/retry", created.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let done = poll_until_terminal(&app, created.id).await;
    server.abort();

    assert_eq!(done.status, JobStatus::Completed);
    assert_eq!(done.output_files.len(), 1);
    assert_eq!(
        storage.get_bytes(&done.output_files[0].storage_key),
        Some((*payload).clone())
    );
    assert_eq!(
        retry_low_hits.load(Ordering::SeqCst),
        0,
        "expected retry to resume past already-completed first 256 KiB"
    );
    assert!(
        std::fs::read_dir(&temp_dir).expect("read temp").next().is_none(),
        "expected temp_dir to be completely cleaned after completed retry"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn inspect_endpoint_returns_options_caches_and_supports_selected_audio_job() {
    use std::os::unix::fs::PermissionsExt;

    let audio_bytes = b"AUDIO_128_BYTES".to_vec();
    let video_bytes = b"VIDEO_1080_BYTES".to_vec();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let a_bytes = audio_bytes.clone();
    let v_bytes = video_bytes.clone();
    let router = Router::new()
        .route(
            "/a128.m4a",
            get(move || {
                let b = a_bytes.clone();
                async move { (StatusCode::OK, [(header::CONTENT_TYPE, "audio/mp4")], b) }
            }),
        )
        .route(
            "/v1080.mp4",
            get(move || {
                let b = v_bytes.clone();
                async move { (StatusCode::OK, [(header::CONTENT_TYPE, "video/mp4")], b) }
            }),
        );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let dir = std::env::temp_dir().join(format!("smf-inspect-test-{}", Uuid::new_v4()));
    let temp_dir = dir.join("work");
    let storage_dir = dir.join("files");
    std::fs::create_dir_all(&temp_dir).expect("temp");
    std::fs::create_dir_all(&storage_dir).expect("storage");
    let calls_file = dir.join("calls.log");
    let script = dir.join("mock-ytdlp.sh");
    let mock_ffmpeg = dir.join("mock-ffmpeg.sh");
    std::fs::write(
        &mock_ffmpeg,
        "#!/usr/bin/env bash\n\
         set -eu\n\
         out=\"${!#}\"\n\
         printf 'CONVERTED_MP3_BYTES' > \"$out\"\n",
    )
    .expect("write mock ffmpeg");
    let mut ff_perms = std::fs::metadata(&mock_ffmpeg).expect("meta").permissions();
    ff_perms.set_mode(0o755);
    std::fs::set_permissions(&mock_ffmpeg, ff_perms).expect("chmod");

    std::fs::write(
        &script,
        format!(
            "#!/usr/bin/env bash\n\
             echo 1 >> '{calls}'\n\
             printf '%s' '{{\"title\":\"Inspect Demo\",\"duration\":42,\"formats\":[{{\"format_id\":\"v1\",\"ext\":\"mp4\",\"protocol\":\"https\",\"height\":1080,\"vcodec\":\"avc1\",\"acodec\":\"none\",\"url\":\"http://{addr}/v1080.mp4\"}},{{\"format_id\":\"a1\",\"ext\":\"m4a\",\"protocol\":\"https\",\"vcodec\":\"none\",\"acodec\":\"mp4a\",\"abr\":128,\"url\":\"http://{addr}/a128.m4a\"}}]}}'\n",
            calls = calls_file.display(),
            addr = addr,
        ),
    )
    .expect("write script");
    let mut perms = std::fs::metadata(&script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");

    let storage = Arc::new(TestStorage::new(storage_dir.clone()));
    let config = AppConfig {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: TEST_SESSION_SECRET.to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir,
        storage_dir,
        ytdlp_path: script.to_string_lossy().into_owned(),
        gallery_dl_path: "missing-gdl".to_owned(),
        ffmpeg_path: mock_ffmpeg.to_string_lossy().into_owned(),
        deno_path: "missing-deno".to_owned(),
        ytdlp: Default::default(),
        allowed_origins: Vec::new(),
        public_base_url: None,
        file_ttl_seconds: 3600,
        cleanup_interval_seconds: 60,
        tool_update_interval_seconds: 0,
        max_storage_mb: 20480,
    };
    let (state, _, _) = make_state_with_auth(config, storage.clone());
    let app = smf_server::build_router(state);

    // 1. Direct URL fast-path
    let (status, direct_res) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({ "source_url": format!("http://{addr}/v1080.mp4") })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(direct_res["video_options"].as_array().unwrap().len(), 1);

    // 2. Webpage inspect returns video & audio dropdown options (quality only, no size)
    let (status, res) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({ "source_url": "https://www.youtube.com/watch?v=demo" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(res["title"], "Inspect Demo");
    assert_eq!(res["video_options"][0]["id"], "v1");
    assert_eq!(res["video_options"][0]["label"], "1080p");
    assert_eq!(res["audio_options"][0]["id"], "a1");
    assert_eq!(res["audio_options"][0]["label"], "128 kbps");

    // 3. Submit audio_only job using selected format_id (reuses inspect cache — yt-dlp called only once, saved as mp3!)
    let (status, created_json) = send_json(
        &app,
        Method::POST,
        "/api/jobs",
        Some(json!({
            "source_url": "https://www.youtube.com/watch?v=demo",
            "audio_format_id": "a1",
            "download_mode": "audio_only"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(created_json).expect("job");
    let done = poll_until_terminal(&app, created.id).await;
    assert_eq!(done.status, JobStatus::Completed, "err={:?}", done.error_message);
    assert_eq!(done.media_kind, MediaKind::Audio);
    assert_eq!(done.output_files[0].filename, "Inspect_Demo.mp3");
    assert_eq!(
        storage.get_bytes(&done.output_files[0].storage_key),
        Some(b"CONVERTED_MP3_BYTES".to_vec())
    );

    let calls = std::fs::read_to_string(&calls_file).expect("read calls");
    assert_eq!(calls.lines().count(), 1, "expected job to reuse inspect cache");

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn server_cookie_code_is_ephemeral_validated_and_bypasses_inspect_cache() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = std::env::temp_dir().join(format!("smf-server-cookie-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let calls_file = dir.join("calls.log");
    let ytdlp_script = dir.join("fake-ytdlp.sh");
    std::fs::write(
        &ytdlp_script,
        format!(
            "#!/usr/bin/env bash\n\
             has_cookie=0\n\
             prev=\"\"\n\
             for arg in \"$@\"; do\n\
               if [[ \"$prev\" == \"--cookies\" ]] && [[ -f \"$arg\" ]]; then\n\
                 has_cookie=1\n\
               fi\n\
               prev=\"$arg\"\n\
             done\n\
             echo \"cookie=$has_cookie\" >> \"{}\"\n\
             if [[ \"$has_cookie\" == \"0\" ]]; then\n\
               echo 'ERROR: [youtube] demo: Sign in to confirm you are not a bot.' >&2\n\
               exit 1\n\
             fi\n\
             printf '%s\\n' '{{\"id\":\"demo\",\"title\":\"Auth Video\",\"formats\":[{{\"format_id\":\"v1\",\"url\":\"https://cdn.example.com/v.mp4\",\"ext\":\"mp4\",\"height\":720,\"vcodec\":\"avc1\",\"acodec\":\"mp4a\",\"protocol\":\"https\"}}]}}'\n",
            calls_file.display()
        ),
    )
    .expect("write ytdlp");
    let mut perms = std::fs::metadata(&ytdlp_script).expect("stat").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&ytdlp_script, perms).expect("chmod");

    let temp_dir = dir.join("work");
    let storage_dir = dir.join("files");
    std::fs::create_dir_all(&temp_dir).expect("mkdir temp");
    std::fs::create_dir_all(&storage_dir).expect("mkdir storage");
    let storage = Arc::new(TestStorage::new(storage_dir.clone()));
    let config = AppConfig {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: TEST_SESSION_SECRET.to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir,
        storage_dir,
        ytdlp_path: ytdlp_script.to_string_lossy().into_owned(),
        gallery_dl_path: "missing-gdl".to_owned(),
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
    let (state, _, _) = make_state_with_auth(config, storage);
    let app = smf_server::build_router(state);

    // 1. Invalid cookie_code is rejected with 400 + invalid_cookies_config
    let (status, bad_json) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({
            "source_url": "https://www.youtube.com/watch?v=demo",
            "cookie_code": "bad-cookie-string"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_json["error"]["detail_code"], "invalid_cookies_config");

    // 2. Cookieless inspect fails with youtube_bot_check
    let (status, err_json) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({
            "source_url": "https://www.youtube.com/watch?v=demo"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err_json["error"]["detail_code"], "youtube_bot_check");
    assert_eq!(err_json["error"]["requires_cookie"], true);

    // 3. Valid smfc1 cookie_code succeeds for this single session
    let valid_cookie = "smfc1:eyJ2IjoxLCJkb21haW5zIjpbInlvdXR1YmUuY29tIl0sImNvb2tpZXMiOlt7ImRvbWFpbiI6Ii55b3V0dWJlLmNvbSIsIm5hbWUiOiJTSUQiLCJ2YWx1ZSI6ImFiYzEyMyIsInBhdGgiOiIvIiwic2VjdXJlIjp0cnVlLCJleHBpcmVzIjoxOTAwMDAwMDAwLCJodHRwX29ubHkiOnRydWV9XX0";
    let (status, ok_json) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({
            "source_url": "https://www.youtube.com/watch?v=demo",
            "cookie_code": valid_cookie
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ok_json["title"], "Auth Video");

    // 4. Subsequent cookieless call MUST still fail (no cached cookie session leaked!)
    let (status, err_again) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({
            "source_url": "https://www.youtube.com/watch?v=demo"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err_again["error"]["detail_code"], "youtube_bot_check");
    assert_eq!(err_again["error"]["requires_cookie"], true);

    // 5. Repeat inspect with cookie_code hits yt-dlp again (not shared cache)
    let (status, _) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({
            "source_url": "https://www.youtube.com/watch?v=demo",
            "cookie_code": valid_cookie
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 6. Retry endpoint validates and forwards optional cookie_code
    let (status, created_json) = send_json(
        &app,
        Method::POST,
        "/api/jobs",
        Some(json!({ "source_url": "https://www.youtube.com/watch?v=demo" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created: Job = serde_json::from_value(created_json).expect("created job");
    let failed = poll_until_terminal(&app, created.id).await;
    assert_eq!(failed.status, JobStatus::Failed);

    let (status, bad_retry) = send_json(
        &app,
        Method::POST,
        &format!("/api/jobs/{}/retry", created.id),
        Some(json!({ "cookie_code": "bad-cookie-string" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_retry["error"]["detail_code"], "invalid_cookies_config");

    let (status, ok_retry) = send_json(
        &app,
        Method::POST,
        &format!("/api/jobs/{}/retry", created.id),
        Some(json!({ "cookie_code": valid_cookie })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let retried_job: Job = serde_json::from_value(ok_retry).expect("retried job");
    let _ = poll_until_terminal(&app, retried_job.id).await;

    let log = std::fs::read_to_string(&calls_file).expect("read log");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines, vec!["cookie=0", "cookie=1", "cookie=0", "cookie=1", "cookie=0", "cookie=1"]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn account_cookie_encrypted_persistence_and_history_clear_isolation() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("smf-account-cookie-{}", Uuid::new_v4()));
    let temp_dir = dir.join("work");
    let storage_dir = dir.join("files");
    std::fs::create_dir_all(&temp_dir).expect("temp_dir");
    std::fs::create_dir_all(&storage_dir).expect("storage_dir");

    let calls_file = dir.join("calls.log");
    let ytdlp_script = dir.join("mock-yt-dlp.sh");
    std::fs::write(
        &ytdlp_script,
        format!(
            "#!/usr/bin/env bash\n\
             has_cookie=0\n\
             for arg in \"$@\"; do\n\
               if [ \"$arg\" = \"--cookies\" ]; then has_cookie=1; fi\n\
             done\n\
             echo \"cookie=$has_cookie\" >> '{}'\n\
             if [ \"$has_cookie\" -eq 0 ]; then\n\
               echo \"ERROR: [youtube] demo: Sign in to confirm you're not a bot\" >&2\n\
               exit 1\n\
             fi\n\
             printf '%s' '{{\"id\":\"demo\",\"title\":\"Saved Cookie Video\",\"ext\":\"mp4\",\"formats\":[{{\"format_id\":\"18\",\"ext\":\"mp4\",\"height\":360,\"vcodec\":\"avc1\",\"acodec\":\"mp4a\",\"url\":\"https://example.com/v.mp4\"}}]}}'\n",
            calls_file.display()
        ),
    )
    .expect("write script");
    let mut perms = std::fs::metadata(&ytdlp_script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&ytdlp_script, perms).expect("chmod");

    let storage = Arc::new(TestStorage::new(storage_dir.clone()));
    let config = AppConfig {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: TEST_SESSION_SECRET.to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir,
        storage_dir,
        ytdlp_path: ytdlp_script.to_string_lossy().into_owned(),
        gallery_dl_path: "definitely-missing-gallery-dl".to_owned(),
        ffmpeg_path: "definitely-missing-ffmpeg".to_owned(),
        deno_path: "definitely-missing-deno".to_owned(),
        ytdlp: Default::default(),
        allowed_origins: Vec::new(),
        public_base_url: None,
        file_ttl_seconds: 3600,
        cleanup_interval_seconds: 60,
        tool_update_interval_seconds: 0,
        max_storage_mb: 20480,
    };
    let (state, user_id, other_user_id) = make_state_with_auth(config, storage);
    let app = smf_server::build_router(state.clone());

    // 1. Starts empty
    let (status, initial) = send_json(&app, Method::GET, "/api/account/cookie", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(initial["has_cookie"], false);
    assert_eq!(initial["domains"], json!([]));

    // 2. PUT saves encrypted at rest (no plaintext smfc1: stored)
    let valid_cookie = "smfc1:eyJ2IjoxLCJkb21haW5zIjpbInlvdXR1YmUuY29tIl0sImNvb2tpZXMiOlt7ImRvbWFpbiI6Ii55b3V0dWJlLmNvbSIsIm5hbWUiOiJTSUQiLCJ2YWx1ZSI6ImFiYzEyMyIsInBhdGgiOiIvIiwic2VjdXJlIjp0cnVlLCJleHBpcmVzIjoxOTAwMDAwMDAwLCJodHRwX29ubHkiOnRydWV9XX0";
    let (status, saved) = send_json(
        &app,
        Method::PUT,
        "/api/account/cookie",
        Some(json!({ "cookie_code": valid_cookie })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["has_cookie"], true);
    assert_eq!(saved["domains"], json!(["youtube.com"]));
    assert!(saved.get("cookie_code").is_none());

    let raw_rec = state
        .db
        .get_user_cookie(user_id)
        .await
        .expect("db get")
        .expect("cookie record");
    assert!(raw_rec.encrypted_cookie_code.starts_with("v1:"));
    assert!(!raw_rec.encrypted_cookie_code.contains("smfc1:"));

    // GET never leaks secret cookie code
    let (status, fetched) = send_json(&app, Method::GET, "/api/account/cookie", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["has_cookie"], true);
    assert!(fetched.get("cookie_code").is_none());

    // Other user has no cookie
    let other_cookie_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/account/cookie")
                .header(
                    header::COOKIE,
                    format!("{SESSION_COOKIE_NAME}={OTHER_SESSION_TOKEN}"),
                )
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(other_cookie_res.status(), StatusCode::OK);
    let other_cookie_json: Value = serde_json::from_slice(
        &other_cookie_res
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes(),
    )
    .expect("json");
    assert_eq!(other_cookie_json["has_cookie"], false);

    // 3. POST /api/inspect without cookie_code automatically uses saved account cookie
    let (status, inspect_ok) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({ "source_url": "https://www.youtube.com/watch?v=demo" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(inspect_ok["title"], "Saved Cookie Video");

    // 4. DELETE /api/account/cookie clears it; next inspect runs without cookies
    let (status, cleared) = send_json(&app, Method::DELETE, "/api/account/cookie", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared["has_cookie"], false);

    let (status, inspect_fail) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({ "source_url": "https://www.youtube.com/watch?v=demo" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(inspect_fail["error"]["requires_cookie"], true);

    let log = std::fs::read_to_string(&calls_file).expect("read log");
    assert_eq!(log.lines().collect::<Vec<_>>(), vec!["cookie=1", "cookie=0"]);

    // 5. DELETE /api/jobs/history removes ONLY logged-in user's terminal jobs
    let own_done = Uuid::new_v4();
    let own_active = Uuid::new_v4();
    let other_done = Uuid::new_v4();
    for (id, owner, st) in [
        (own_done, user_id, JobStatus::Completed),
        (own_active, user_id, JobStatus::Downloading),
        (other_done, other_user_id, JobStatus::Completed),
    ] {
        state
            .db
            .insert_job(NewJobRecord {
                id,
                owner_id: Some(owner),
                source_url: "https://example.com/v.mp4".to_owned(),
                platform: Platform::Unknown,
                lane: JobLane::Direct,
                media_kind: MediaKind::Video,
                title: None,
            })
            .await
            .expect("insert job");
        state
            .db
            .update_job(
                id,
                JobPatch {
                    status: Some(st),
                    ..JobPatch::default()
                },
            )
            .await
            .expect("update job");
    }

    let (status, clear_json) = send_json(&app, Method::DELETE, "/api/jobs/history", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(clear_json["deleted_count"], 1);
    assert!(state.db.get_job(own_done).await.expect("get").is_none());
    assert!(state.db.get_job(own_active).await.expect("get").is_some());
    assert!(state.db.get_job(other_done).await.expect("get").is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn inspect_thumbnail_proxy_enforces_auth_isolation_security_headers_and_ssrf() {
    use std::os::unix::fs::PermissionsExt as _;

    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xde,
    ];

    let saw_referer = Arc::new(std::sync::Mutex::new(None::<String>));
    let saw_referer_c = Arc::clone(&saw_referer);
    let upstream = Router::new()
        .route(
            "/thumb.png",
            get(move |headers: axum::http::HeaderMap| {
                let saw_referer_c = Arc::clone(&saw_referer_c);
                async move {
                    *saw_referer_c.lock().unwrap_or_else(|e| e.into_inner()) = headers
                        .get(header::REFERER)
                        .and_then(|v| v.to_str().ok())
                        .map(ToOwned::to_owned);
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/octet-stream")],
                        TINY_PNG.to_vec(),
                    )
                }
            }),
        )
        .route(
            "/evil.html",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "image/png")],
                    b"<html><script>alert(1)</script></html>".to_vec(),
                )
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
    let addr = listener.local_addr().expect("upstream addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, upstream).await;
    });

    let dir = std::env::temp_dir().join(format!("smf-thumb-proxy-test-{}", Uuid::new_v4()));
    let temp_dir = dir.join("work");
    let storage_dir = dir.join("files");
    std::fs::create_dir_all(&temp_dir).expect("work");
    std::fs::create_dir_all(&storage_dir).expect("files");

    let yt_script = dir.join("yt.sh");
    std::fs::write(
        &yt_script,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '{{\"title\":\"Thumb Video\",\"duration\":42,\"thumbnail\":\"http://{addr}/thumb.png\",\"formats\":[{{\"format_id\":\"v1\",\"ext\":\"mp4\",\"protocol\":\"https\",\"height\":720,\"vcodec\":\"h264\",\"acodec\":\"aac\",\"url\":\"http://{addr}/v.mp4\"}}]}}'\n"
        ),
    )
    .expect("write yt");
    let gdl_script = dir.join("gdl.sh");
    std::fs::write(
        &gdl_script,
        format!(
            "#!/usr/bin/env bash\n\
             printf '%s' '[[2,{{\"title\":\"IG Album\"}}],[3,\"http://{addr}/thumb.png\",{{\"extension\":\"jpg\"}}],[3,\"http://{addr}/thumb.png\",{{\"extension\":\"jpg\"}}]]'\n"
        ),
    )
    .expect("write gdl");
    for s in [&yt_script, &gdl_script] {
        let mut p = std::fs::metadata(s).expect("stat").permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(s, p).expect("chmod");
    }

    let make_config = || AppConfig {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: TEST_SESSION_SECRET.to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir: temp_dir.clone(),
        storage_dir: storage_dir.clone(),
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
    };

    let storage = Arc::new(TestStorage::new(storage_dir.clone()));

    // 1. Default state blocks private IPs (SSRF protection)
    let (default_state, _, _) = make_state_with_auth(make_config(), storage.clone());
    assert!(!default_state.allow_private_preview_hosts);
    let default_app = smf_server::build_router(default_state);
    let (status, direct_ssrf) = send_json(
        &default_app,
        Method::POST,
        "/api/inspect",
        Some(json!({ "source_url": format!("http://{addr}/thumb.png") })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ssrf_proxy_path = direct_ssrf["thumbnail_url"]
        .as_str()
        .expect("proxy path")
        .to_owned();
    assert!(ssrf_proxy_path.starts_with("/api/inspect/thumbnail/"));
    let ssrf_resp = default_app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&ssrf_proxy_path)
                .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("ssrf request");
    assert_ne!(ssrf_resp.status(), StatusCode::OK);

    // 2. Test-enabled private hosts: video, album, and direct image with referer all proxy cleanly
    let (raw_state, user_id, _) = make_state_with_auth(make_config(), storage);
    let state = raw_state.with_allow_private_preview_hosts(true);
    let preview_store = state.preview_store.clone();
    let app = smf_server::build_router(state);

    let (status, video_res) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({ "source_url": "https://www.youtube.com/watch?v=thumb" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let video_proxy = video_res["thumbnail_url"].as_str().expect("video proxy").to_owned();
    assert!(video_proxy.starts_with("/api/inspect/thumbnail/"));

    let (status, album_res) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({ "source_url": "https://www.instagram.com/p/album1/" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(album_res["item_count"], 2);
    assert!(album_res["thumbnail_url"].as_str().unwrap().starts_with("/api/inspect/thumbnail/"));

    let (status, direct_res) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({
            "source_url": format!("http://{addr}/thumb.png"),
            "referer": "https://origin.example/gallery"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let direct_proxy = direct_res["thumbnail_url"].as_str().expect("direct proxy").to_owned();
    assert!(direct_proxy.starts_with("/api/inspect/thumbnail/"));

    // Owner fetches direct proxy -> 200 OK with magic-sniffed image/png, security headers, and forwarded Referer
    let ok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&direct_proxy)
                .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("owner thumb fetch");
    assert_eq!(ok_resp.status(), StatusCode::OK);
    assert_eq!(ok_resp.headers().get(header::CONTENT_TYPE).unwrap(), "image/png");
    assert_eq!(ok_resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(
        ok_resp.headers().get("content-security-policy").unwrap(),
        "default-src 'none'; sandbox"
    );
    assert_eq!(
        ok_resp.headers().get("cross-origin-resource-policy").unwrap(),
        "same-origin"
    );
    assert_eq!(
        ok_resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, max-age=300"
    );
    let ok_bytes = ok_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&ok_bytes[..], TINY_PNG);
    assert_eq!(
        saw_referer.lock().unwrap_or_else(|e| e.into_inner()).as_deref(),
        Some("https://origin.example/gallery")
    );

    // Other user cannot read owner's token -> 404
    let other_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&direct_proxy)
                .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={OTHER_SESSION_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("other user thumb fetch");
    assert_eq!(other_resp.status(), StatusCode::NOT_FOUND);

    // Unauthenticated request -> 401
    let unauth_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&direct_proxy)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("unauth thumb fetch");
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    // Spoofed Content-Type: image/png with HTML body is rejected by magic-byte sniffing
    let evil_token = preview_store.register(
        user_id,
        smf_core::PreviewSourceKind::Image,
        format!("http://{addr}/evil.html"),
        Vec::new(),
        std::collections::HashMap::new(),
    );
    let evil_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/inspect/thumbnail/{evil_token}"))
                .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("evil html fetch");
    assert_ne!(evil_resp.status(), StatusCode::OK);

    // Invalid token format returns 404
    let bad_tok_resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/inspect/thumbnail/not-hex-token")
                .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("bad token fetch");
    assert_eq!(bad_tok_resp.status(), StatusCode::NOT_FOUND);

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn inspect_hls_m3u8_thumbnail_proxy_extracts_jpeg_forwards_referer_and_caches() {
    use std::sync::atomic::AtomicUsize;

    let ts_output = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=0.4:size=320x180:rate=15",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-f",
            "mpegts",
            "pipe:1",
        ])
        .output()
        .expect("generate test ts");
    assert!(ts_output.status.success());
    let ts_bytes = ts_output.stdout;

    let playlist_hits = Arc::new(AtomicUsize::new(0));
    let playlist_hits_c = Arc::clone(&playlist_hits);
    let saw_referer = Arc::new(std::sync::Mutex::new(None::<String>));
    let saw_referer_c = Arc::clone(&saw_referer);

    let upstream = Router::new()
        .route(
            "/stream.m3u8",
            get(move |headers: axum::http::HeaderMap| {
                let playlist_hits_c = Arc::clone(&playlist_hits_c);
                let saw_referer_c = Arc::clone(&saw_referer_c);
                async move {
                    playlist_hits_c.fetch_add(1, Ordering::Relaxed);
                    *saw_referer_c.lock().unwrap_or_else(|e| e.into_inner()) = headers
                        .get(header::REFERER)
                        .and_then(|v| v.to_str().ok())
                        .map(ToOwned::to_owned);
                    "#EXTM3U\n#EXTINF:0.4,\nseg0.ts\n"
                }
            }),
        )
        .route(
            "/seg0.ts",
            get(move || {
                let ts_bytes = ts_bytes.clone();
                async move { (StatusCode::OK, ts_bytes) }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, upstream).await;
    });

    let dir = std::env::temp_dir().join(format!("smf-hls-thumb-api-{}", Uuid::new_v4()));
    let temp_dir = dir.join("work");
    let storage_dir = dir.join("files");
    std::fs::create_dir_all(&temp_dir).expect("work");
    std::fs::create_dir_all(&storage_dir).expect("files");

    let config = AppConfig {
        host: "127.0.0.1".to_owned(),
        port: 0,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: TEST_SESSION_SECRET.to_string(),
        google_client_id: "test-google-client-id".to_string(),
        google_client_secret: "test-google-client-secret".to_string(),
        google_redirect_uri: None,
        admin_emails: ["admin@example.com".to_string()].into_iter().collect(),
        session_ttl_seconds: 3600,
        temp_dir,
        storage_dir: storage_dir.clone(),
        ytdlp_path: "missing-ytdlp".to_owned(),
        gallery_dl_path: "missing-gdl".to_owned(),
        ffmpeg_path: "ffmpeg".to_owned(),
        deno_path: "missing-deno".to_owned(),
        ytdlp: Default::default(),
        allowed_origins: Vec::new(),
        public_base_url: None,
        file_ttl_seconds: 3600,
        cleanup_interval_seconds: 60,
        tool_update_interval_seconds: 0,
        max_storage_mb: 20480,
    };
    let (raw_state, _, _) = make_state_with_auth(config, Arc::new(TestStorage::new(storage_dir)));
    let app = smf_server::build_router(raw_state.with_allow_private_preview_hosts(true));

    // Step 1: inspect returns immediately with proxy path without touching upstream.
    let (status, inspected) = send_json(
        &app,
        Method::POST,
        "/api/inspect",
        Some(json!({
            "source_url": format!("http://{addr}/stream.m3u8"),
            "referer": "https://site.example/watch"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(playlist_hits.load(Ordering::Relaxed), 0);
    let proxy_path = inspected["thumbnail_url"]
        .as_str()
        .expect("thumbnail proxy path")
        .to_owned();
    assert!(proxy_path.starts_with("/api/inspect/thumbnail/"));

    // Step 2: first GET extracts JPEG via ffmpeg with Referer and security headers.
    let resp1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&proxy_path)
                .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("first hls thumb fetch");
    assert_eq!(resp1.status(), StatusCode::OK);
    assert_eq!(resp1.headers().get(header::CONTENT_TYPE).unwrap(), "image/jpeg");
    assert_eq!(resp1.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(
        resp1.headers().get("content-security-policy").unwrap(),
        "default-src 'none'; sandbox"
    );
    assert_eq!(
        resp1.headers().get("cross-origin-resource-policy").unwrap(),
        "same-origin"
    );
    let bytes1 = resp1.into_body().collect().await.unwrap().to_bytes();
    assert!(bytes1.len() > 3 && bytes1[..3] == [0xff, 0xd8, 0xff]);
    assert_eq!(
        saw_referer.lock().unwrap_or_else(|e| e.into_inner()).as_deref(),
        Some("https://site.example/watch")
    );
    assert_eq!(playlist_hits.load(Ordering::Relaxed), 1);

    // Step 3: second GET is served straight from preview_store cache.
    let resp2 = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(&proxy_path)
                .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={TEST_SESSION_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("second hls thumb fetch");
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(playlist_hits.load(Ordering::Relaxed), 1);

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
