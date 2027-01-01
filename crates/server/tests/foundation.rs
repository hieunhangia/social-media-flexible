use std::sync::Arc;

use axum::body::Body;
use axum::http::Method;
use axum::http::Request;
use axum::http::StatusCode;
use axum::http::header;
use http_body_util::BodyExt;
use serde_json::Value;
use smf_core::core::models::Platform;
use smf_core::core::models::detect_platform;
use smf_core::storage::LocalFileStorage;
use smf_core::tools::probe_binary;
use smf_server::api::auth::constant_time_eq;
use smf_server::api::state::AppState;
use smf_server::config::AppConfig;
use tower::ServiceExt;
use uuid::Uuid;

fn test_state(token: &str) -> AppState {
    test_state_with_origins(token, Vec::new())
}

fn test_config(token: &str, allowed_origins: Vec<String>, base: &std::path::Path) -> AppConfig {
    AppConfig {
        host: "127.0.0.1".to_string(),
        port: 8787,
        api_token: token.to_string(),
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

fn test_state_with_origins(token: &str, allowed_origins: Vec<String>) -> AppState {
    let base = std::env::temp_dir().join(format!("smf-foundation-{}", Uuid::new_v4()));
    let _ = std::fs::create_dir_all(base.join("files"));
    let cfg = test_config(token, allowed_origins, &base);
    let storage = Arc::new(LocalFileStorage::new(cfg.storage_dir.clone()));
    AppState::new(cfg, storage).expect("app state")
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
    assert_eq!(
        detect_platform("https://music.youtube.com/watch?v=abc"),
        Platform::Youtube
    );
    assert_eq!(
        detect_platform("https://www.youtube-nocookie.com/embed/abc"),
        Platform::Youtube
    );
    assert_eq!(
        detect_platform("https://notyoutube.com/watch?v=abc"),
        Platform::Unknown
    );
    assert_eq!(
        detect_platform("https://youtube.com.evil.com/watch?v=abc"),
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
async fn verify_auth_and_removed_jobs_list_endpoint() {
    let token = "local-secret-token";
    let app = smf_server::build_router(test_state(token));

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/verify")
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
                .uri("/api/auth/verify")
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
                .uri("/api/auth/verify")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.expect("body").to_bytes();
    let json: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["ok"], true);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/jobs")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let res = app
        .oneshot(
            Request::builder()
                .uri("/api/jobs")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn auth_middleware_enforces_token_on_system_status() {
    let token = "local-secret-token";
    let app = smf_server::build_router(test_state(token));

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
    assert_eq!(json["storage"]["provider"], "local");
    assert!(json["storage"]["root_dir"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(json["storage"]["healthy"], true);
    assert_eq!(json["storage"]["file_count"], 0);
    assert_eq!(json["storage"]["used_bytes"], 0);
    assert_eq!(json["storage"]["max_storage_mb"], 20480);
    assert_eq!(json["storage"]["file_ttl_seconds"], 3600);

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
async fn cors_denies_extensions_and_loopback_by_default() {
    let app = smf_server::build_router(test_state("tok"));

    for origin in [
        "chrome-extension://abcdef",
        "moz-extension://12345",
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
    let app = smf_server::build_router(test_state_with_origins(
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

#[test]
fn app_config_parses_tool_update_interval_seconds() {
    let parse_with = |interval: Option<&str>| {
        AppConfig::from_lookup(|key| match key {
            "API_TOKEN" => Some("super-secret-token".to_owned()),
            "TOOL_UPDATE_INTERVAL_SECONDS" => interval.map(ToOwned::to_owned),
            _ => None,
        })
    };

    let default_cfg = parse_with(None).expect("default config");
    assert_eq!(default_cfg.tool_update_interval_seconds, 86_400);

    let empty_cfg = parse_with(Some("  ")).expect("empty config");
    assert_eq!(empty_cfg.tool_update_interval_seconds, 86_400);

    let disabled_cfg = parse_with(Some("0")).expect("disabled config");
    assert_eq!(disabled_cfg.tool_update_interval_seconds, 0);

    let clamped_cfg = parse_with(Some("120")).expect("clamped config");
    assert_eq!(clamped_cfg.tool_update_interval_seconds, 3_600);

    let custom_cfg = parse_with(Some("43200")).expect("custom config");
    assert_eq!(custom_cfg.tool_update_interval_seconds, 43_200);

    let invalid_err = parse_with(Some("abc")).expect_err("invalid should error");
    assert!(matches!(invalid_err, smf_core::core::error::AppError::BadRequest(_)));
}
