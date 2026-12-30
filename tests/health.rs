use std::path::PathBuf;

use axum::body::Body;
use axum::http::Request;
use axum::http::StatusCode;
use axum::http::header;
use social_media_flexible::api::state::AppState;
use social_media_flexible::config::AppConfig;
use social_media_flexible::storage::SqliteStore;
use http_body_util::BodyExt;
use tower::ServiceExt;

fn test_state() -> AppState {
    AppState::new(
        AppConfig {
            host: "127.0.0.1".to_string(),
            port: 8787,
            api_token: "test-token".to_string(),
            download_dir: PathBuf::from("downloads"),
            db_path: PathBuf::from(":memory:"),
            ytdlp_path: "nonexistent-yt-dlp".to_string(),
            gallery_dl_path: "nonexistent-gallery-dl".to_string(),
            ffmpeg_path: "nonexistent-ffmpeg".to_string(),
            deno_path: "nonexistent-deno".to_string(),
            allowed_origins: Vec::new(),
            file_ttl_hours: 24,
            max_storage_mb: 20480,
        },
        SqliteStore::open_in_memory().expect("in-memory sqlite"),
    )
    .expect("app state")
}

#[tokio::test]
async fn health_returns_ok() {
    let app = social_media_flexible::build_router(test_state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    assert_eq!(&body[..], br#"{"status":"ok"}"#);
}

#[tokio::test]
async fn index_serves_embedded_html() {
    let app = social_media_flexible::build_router(test_state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let html = std::str::from_utf8(&body).expect("utf8");
    assert!(html.contains("social-media-flexible"));
    assert!(html.contains("id=\"download-form\""));
    assert!(html.contains("id=\"jobs-list\""));
    assert!(html.contains("id=\"settings-panel\""));
    assert!(html.contains("id=\"gallerydl-status\""));
    assert!(html.contains("id=\"deno-status\""));
    assert!(html.contains("id=\"storage-usage-value\""));
}

#[tokio::test]
async fn static_assets_serve_with_expected_content_types() {
    let cases = [
        ("/static/styles.css", "text/css"),
        ("/static/app.js", "javascript"),
        ("/static/api.js", "javascript"),
        ("/static/format.js", "javascript"),
    ];

    for (uri, expected_mime_part) in cases {
        let app = social_media_flexible::build_router(test_state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");

        assert_eq!(
            response.status(),
            StatusCode::OK,
            "unexpected status for {uri}"
        );
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            content_type.contains(expected_mime_part),
            "expected content-type containing '{expected_mime_part}' for {uri}, got '{content_type}'"
        );
    }
}

#[tokio::test]
async fn api_js_has_no_default_token_and_exports_archive_helper() {
    let app = social_media_flexible::build_router(test_state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/static/api.js")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let js = std::str::from_utf8(&body).expect("utf8");
    assert!(!js.contains("change-me-local-token"));
    assert!(js.contains("buildJobArchiveUrl"));
}

#[tokio::test]
async fn missing_static_asset_returns_not_found() {
    let app = social_media_flexible::build_router(test_state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/static/missing.js")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}
