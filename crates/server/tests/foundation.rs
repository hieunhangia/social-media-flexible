use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::http::Method;
use axum::http::Request;
use axum::http::StatusCode;
use axum::http::header;
use axum::routing::get;
use axum::routing::post;
use http_body_util::BodyExt;
use serde_json::Value;
use serde_json::json;
use smf_core::core::models::Platform;
use smf_core::core::models::detect_platform;
use smf_core::storage::LocalFileStorage;
use smf_core::tools::probe_binary;
use smf_server::api::auth::OAUTH_STATE_COOKIE_NAME;
use smf_server::api::auth::SESSION_COOKIE_NAME;
use smf_server::api::state::AppState;
use smf_server::config::AppConfig;
use smf_server::crypto::constant_time_eq;
use smf_server::db::MemoryServerStore;
use smf_server::db::ServerStore;
use smf_server::oauth::GoogleUserInfo;
use smf_server::oauth::HttpGoogleOAuthClient;
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

fn test_config(
    admin_emails: Vec<&str>,
    allowed_origins: Vec<String>,
    base: &std::path::Path,
) -> AppConfig {
    AppConfig {
        host: "127.0.0.1".to_string(),
        port: 8787,
        database_url: "postgres://smf:pass@localhost:5432/smf".to_string(),
        session_secret: "foundation-test-session-secret-012345".to_string(),
        google_client_id: "mock-google-client-id".to_string(),
        google_client_secret: "mock-google-client-secret".to_string(),
        google_redirect_uri: Some("http://127.0.0.1:8787/api/auth/google/callback".to_string()),
        admin_emails: admin_emails.into_iter().map(str::to_owned).collect(),
        session_ttl_seconds: 3600,
        temp_dir: base.join("work"),
        storage_dir: base.join("files"),
        ytdlp_path: "definitely-missing-yt-dlp-binary".to_string(),
        gallery_dl_path: "definitely-missing-gallery-dl-binary".to_string(),
        ffmpeg_path: "definitely-missing-ffmpeg-binary".to_string(),
        deno_path: "definitely-missing-deno-binary".to_string(),
        ytdlp: Default::default(),
        allowed_origins,
        public_base_url: None,
        file_ttl_seconds: 3600,
        cleanup_interval_seconds: 60,
        tool_update_interval_seconds: 0,
        max_storage_mb: 20480,
    }
}

fn test_state_with_origins(allowed_origins: Vec<String>) -> AppState {
    let base = std::env::temp_dir().join(format!("smf-foundation-{}", Uuid::new_v4()));
    let _ = std::fs::create_dir_all(base.join("files"));
    let cfg = test_config(vec!["admin@example.com"], allowed_origins, &base);
    let storage = Arc::new(LocalFileStorage::new(cfg.storage_dir.clone()));
    let db: Arc<dyn ServerStore> = Arc::new(MemoryServerStore::new());
    AppState::new(cfg, db, storage).expect("app state")
}

fn extract_set_cookie_pair(res: &axum::response::Response, name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    for val in res.headers().get_all(header::SET_COOKIE) {
        let Ok(s) = val.to_str() else { continue };
        let pair = s.split(';').next().unwrap_or("").trim();
        if pair.starts_with(&prefix) && pair.len() > prefix.len() {
            return Some(pair.to_owned());
        }
    }
    None
}

fn extract_query_param(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    let prefix = format!("{key}=");
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix(&prefix) {
            return Some(val.to_owned());
        }
    }
    None
}

async fn start_mock_google_server(
    next_user: Arc<Mutex<GoogleUserInfo>>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("addr");
    let router = Router::new()
        .route(
            "/token",
            post(|| async { Json(json!({ "access_token": "mock-access-token" })) }),
        )
        .route(
            "/userinfo",
            get(move || {
                let next_user = Arc::clone(&next_user);
                async move {
                    let info = next_user.lock().expect("lock").clone();
                    Json(json!({
                        "sub": info.sub,
                        "email": info.email,
                        "email_verified": info.email_verified,
                        "name": info.name,
                        "picture": info.picture,
                    }))
                }
            }),
        );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), handle)
}

async fn perform_oauth_login(app: &Router, next_param: Option<&str>) -> axum::response::Response {
    let login_uri = match next_param {
        Some(n) => format!("/api/auth/google/login?next={n}"),
        None => "/api/auth/google/login".to_owned(),
    };
    let start_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&login_uri)
                .header(header::HOST, "127.0.0.1:8787")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(start_res.status(), StatusCode::SEE_OTHER);
    let location = start_res
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .expect("location")
        .to_owned();
    assert!(location.contains("code_challenge="));
    assert!(location.contains("code_challenge_method=S256"));
    let state = extract_query_param(&location, "state").expect("state");
    let state_cookie =
        extract_set_cookie_pair(&start_res, OAUTH_STATE_COOKIE_NAME).expect("oauth state cookie");

    app.clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/auth/google/callback?code=mock-code&state={state}"
                ))
                .header(header::HOST, "127.0.0.1:8787")
                .header(header::COOKIE, state_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res")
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
        detect_platform("https://www.tiktokv.com/share/video/123"),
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
    assert_eq!(
        detect_platform("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
        Platform::Youtube
    );
    assert_eq!(
        detect_platform("https://youtu.be/dQw4w9WgXcQ"),
        Platform::Youtube
    );
    assert_eq!(detect_platform("not a url"), Platform::Unknown);
}

#[test]
fn constant_time_eq_compares_bytes() {
    assert!(constant_time_eq(b"secret", b"secret"));
    assert!(!constant_time_eq(b"secret", b"secreu"));
    assert!(!constant_time_eq(b"secret", b"secret2"));
    assert!(constant_time_eq(b"", b""));
}

#[tokio::test]
async fn full_google_oauth_whitelist_admin_and_session_revocation_flow() {
    let current_user = Arc::new(Mutex::new(GoogleUserInfo {
        sub: "sub-stranger".to_owned(),
        email: "stranger@example.com".to_owned(),
        email_verified: true,
        name: Some("Stranger".to_owned()),
        picture: None,
    }));
    let (mock_url, mock_handle) = start_mock_google_server(Arc::clone(&current_user)).await;

    let base = std::env::temp_dir().join(format!("smf-oauth-flow-{}", Uuid::new_v4()));
    let _ = std::fs::create_dir_all(base.join("files"));
    let cfg = test_config(vec!["admin@example.com"], Vec::new(), &base);
    let storage = Arc::new(LocalFileStorage::new(cfg.storage_dir.clone()));
    let db: Arc<dyn ServerStore> = Arc::new(MemoryServerStore::new());
    let oauth = Arc::new(
        HttpGoogleOAuthClient::with_endpoints(
            format!("{mock_url}/auth"),
            format!("{mock_url}/token"),
            format!("{mock_url}/userinfo"),
        )
        .expect("mock oauth client"),
    );
    let state = AppState::with_oauth(cfg, db, storage, oauth).expect("state");
    let app = smf_server::build_router(state);

    // 1. Unauthenticated requests are rejected.
    let res = app
        .clone()
        .oneshot(Request::builder().uri("/api/jobs").body(Body::empty()).expect("req"))
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let me_res = app
        .clone()
        .oneshot(Request::builder().uri("/api/auth/me").body(Body::empty()).expect("req"))
        .await
        .expect("res");
    assert_eq!(me_res.status(), StatusCode::OK);
    let me_json: Value =
        serde_json::from_slice(&me_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(me_json["authenticated"], false);

    // 2. Non-whitelisted email is immediately rejected on OAuth callback.
    let denied_cb = perform_oauth_login(&app, Some("/")).await;
    assert_eq!(denied_cb.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        denied_cb.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/login?error=access_denied")
    );
    assert!(extract_set_cookie_pair(&denied_cb, SESSION_COOKIE_NAME).is_none());

    // 3. Admin email logs in even when whitelist table is empty.
    *current_user.lock().unwrap() = GoogleUserInfo {
        sub: "sub-admin".to_owned(),
        email: "Admin@Example.com".to_owned(),
        email_verified: true,
        name: Some("Admin".to_owned()),
        picture: Some("https://lh3.googleusercontent.com/a/admin".to_owned()),
    };
    let admin_cb = perform_oauth_login(&app, Some("/admin/white-list-email")).await;
    assert_eq!(admin_cb.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        admin_cb.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/admin/white-list-email")
    );
    let admin_cookie =
        extract_set_cookie_pair(&admin_cb, SESSION_COOKIE_NAME).expect("admin session cookie");

    // Admin /api/auth/me reports is_admin: true.
    let admin_me = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/me")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let admin_me_json: Value =
        serde_json::from_slice(&admin_me.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(admin_me_json["authenticated"], true);
    assert_eq!(admin_me_json["user"]["email"], "admin@example.com");
    assert_eq!(admin_me_json["user"]["is_admin"], true);

    // Admin can access /api/system/status.
    let sys_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/system/status")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(sys_res.status(), StatusCode::OK);

    // 4. Admin adds member@example.com to whitelist; duplicate returns 409; invalid returns 400.
    let bad_wl = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/admin/whitelist")
                .header(header::COOKIE, &admin_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"email":"not-an-email"}"#))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(bad_wl.status(), StatusCode::BAD_REQUEST);

    let add_wl = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/admin/whitelist")
                .header(header::COOKIE, &admin_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"email":" Member@Example.com "}"#))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(add_wl.status(), StatusCode::CREATED);
    let added_json: Value =
        serde_json::from_slice(&add_wl.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let wl_id = added_json["id"].as_str().expect("whitelist id").to_owned();
    assert_eq!(added_json["email"], "member@example.com");

    let dup_wl = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/admin/whitelist")
                .header(header::COOKIE, &admin_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"email":"member@example.com"}"#))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(dup_wl.status(), StatusCode::CONFLICT);

    // 5. Whitelisted non-admin can log in, cannot access admin APIs (403 bare message).
    *current_user.lock().unwrap() = GoogleUserInfo {
        sub: "sub-member".to_owned(),
        email: "member@example.com".to_owned(),
        email_verified: true,
        name: Some("Member".to_owned()),
        picture: None,
    };
    let member_cb = perform_oauth_login(&app, Some("/")).await;
    assert_eq!(member_cb.status(), StatusCode::SEE_OTHER);
    let member_cookie =
        extract_set_cookie_pair(&member_cb, SESSION_COOKIE_NAME).expect("member cookie");

    let member_jobs = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/jobs")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(member_jobs.status(), StatusCode::OK);

    let member_admin = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/admin/whitelist")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(member_admin.status(), StatusCode::FORBIDDEN);
    let err_json: Value =
        serde_json::from_slice(&member_admin.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(err_json["error"]["user_message"], "Không có quyền truy cập.");

    // 6. Removing member from whitelist immediately revokes their active session.
    let del_wl = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/admin/whitelist/{wl_id}"))
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(del_wl.status(), StatusCode::OK);

    let revoked_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/jobs")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(revoked_res.status(), StatusCode::UNAUTHORIZED);

    // 7. Cross-origin CSRF mutating request is rejected.
    let csrf_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/admin/whitelist")
                .header(header::HOST, "127.0.0.1:8787")
                .header(header::ORIGIN, "https://evil.example")
                .header(header::COOKIE, &admin_cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"email":"x@example.com"}"#))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(csrf_res.status(), StatusCode::FORBIDDEN);

    // 8. Logout invalidates admin session.
    let logout_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/logout")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(logout_res.status(), StatusCode::OK);

    let after_logout = app
        .oneshot(
            Request::builder()
                .uri("/api/jobs")
                .header(header::COOKIE, &admin_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(after_logout.status(), StatusCode::UNAUTHORIZED);

    mock_handle.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn cors_denies_extensions_and_loopback_by_default() {
    let app = smf_server::build_router(test_state_with_origins(Vec::new()));

    for origin in [
        "chrome-extension://abcdef",
        "moz-extension://12345",
        "http://127.0.0.1:8787",
        "http://localhost:3000",
        "https://evil.example",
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
async fn cors_allows_configured_allowed_origins_with_credentials() {
    let app = smf_server::build_router(test_state_with_origins(vec![
        " https://dl.example.com/ ".to_string(),
        "HTTPS://APP.EXAMPLE.COM///".to_string(),
    ]));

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
        assert_eq!(allow, Some(origin));
        assert_eq!(
            res.headers()
                .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );
    }
}

#[tokio::test]
async fn probe_binary_reports_unavailable_for_missing_program() {
    let status = probe_binary("definitely-missing-executable-12345", "--version").await;
    assert!(!status.available);
    assert_eq!(status.path, "definitely-missing-executable-12345");
    assert_eq!(status.version, None);
}

#[test]
fn app_config_validates_oauth_database_and_admin_emails() {
    let base = |key: &str| match key {
        "SESSION_SECRET" => Some("super-strong-secret-key-2026".to_owned()),
        "GOOGLE_CLIENT_ID" => Some("google-cid".to_owned()),
        "GOOGLE_CLIENT_SECRET" => Some("google-csecret".to_owned()),
        "ADMIN_EMAILS" => Some(" Admin@Example.com , boss@example.com , ".to_owned()),
        _ => None,
    };

    let cfg = AppConfig::from_lookup(base).expect("valid config");
    assert_eq!(cfg.database_url, "postgres://smf:smf@postgres:5432/smf");
    let expected_admins: HashSet<String> = ["admin@example.com", "boss@example.com"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(cfg.admin_emails, expected_admins);
    assert!(cfg.is_admin_email("ADMIN@EXAMPLE.COM"));
    assert!(!cfg.is_admin_email("member@example.com"));
    assert_eq!(cfg.session_ttl_seconds, 2_592_000);
    assert_eq!(cfg.tool_update_interval_seconds, 86_400);

    // Missing required vars must error.
    for required in [
        "SESSION_SECRET",
        "GOOGLE_CLIENT_ID",
        "GOOGLE_CLIENT_SECRET",
    ] {
        let err = AppConfig::from_lookup(|key| if key == required { None } else { base(key) })
            .expect_err("missing required var must error");
        assert!(matches!(err, smf_core::core::error::AppError::BadRequest(_)));
    }

    // Weak SESSION_SECRET must error.
    assert!(AppConfig::from_lookup(|key| {
        if key == "SESSION_SECRET" {
            Some("short".to_owned())
        } else {
            base(key)
        }
    })
    .is_err());
}
