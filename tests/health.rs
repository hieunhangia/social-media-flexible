use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use axum::http::StatusCode;
use axum::http::header;
use http_body_util::BodyExt;
use social_media_flexible::api::state::AppState;
use social_media_flexible::config::AppConfig;
use social_media_flexible::storage::InMemoryObjectStorage;
use social_media_flexible::storage::SqliteStore;
use tower::ServiceExt;

fn test_state() -> AppState {
    let storage = Arc::new(InMemoryObjectStorage::new("smf-temp-downloads"));
    AppState::new(
        AppConfig {
            host: "127.0.0.1".to_string(),
            port: 8787,
            api_token: "test-token".to_string(),
            temp_dir: PathBuf::from("/tmp/smf-health-work"),
            db_path: PathBuf::from(":memory:"),
            ytdlp_path: "nonexistent-yt-dlp".to_string(),
            gallery_dl_path: "nonexistent-gallery-dl".to_string(),
            ffmpeg_path: "nonexistent-ffmpeg".to_string(),
            deno_path: "nonexistent-deno".to_string(),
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
        },
        SqliteStore::open_in_memory().expect("in-memory sqlite"),
        storage,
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
    assert!(html.contains("id=\"storage-status\""));
    assert!(html.contains("id=\"object-storage-value\""));
    assert!(html.contains("id=\"storage-usage-value\""));
}

#[tokio::test]
async fn capture_route_serves_embedded_html() {
    let app = social_media_flexible::build_router(test_state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/capture")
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
    assert!(html.contains("id=\"capture-card\""));
    assert!(html.contains("id=\"btn-download-now\""));
    assert!(html.contains("id=\"media-items-list\""));
    assert!(html.contains("id=\"job-panel\""));
    assert!(html.contains("/static/capture.js"));
}

#[tokio::test]
async fn static_assets_serve_with_expected_content_types() {
    let cases = [
        ("/static/styles.css", "text/css"),
        ("/static/app.js", "javascript"),
        ("/static/api.js", "javascript"),
        ("/static/format.js", "javascript"),
        ("/static/capture.js", "javascript"),
        ("/static/capture-payload.js", "javascript"),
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
async fn api_js_has_no_default_token_and_exports_link_helpers() {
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
    assert!(js.contains("fetchJobFileLink"));
    assert!(js.contains("fetchJobArchiveLink"));
    assert!(!js.contains("buildJobFileUrl"));
    assert!(!js.contains("buildJobArchiveUrl"));
    assert!(!js.contains("delete_files"));
    assert_eq!(js.matches("?token=").count(), 1); // WebSocket URL only
}

#[tokio::test]
async fn static_and_html_assets_return_no_cache_etag_and_304() {
    for uri in ["/", "/capture", "/static/api.js"] {
        let app = social_media_flexible::build_router(test_state());
        let response = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).expect("req"))
            .await
            .expect("res");

        assert_eq!(response.status(), StatusCode::OK, "expected 200 for {uri}");
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-cache"),
            "missing no-cache on {uri}"
        );
        let etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .expect("etag header")
            .to_owned();
        assert!(etag.starts_with('"') && etag.ends_with('"'));

        // Exact strong ETag -> 304 Not Modified
        let not_mod = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::IF_NONE_MATCH, etag.as_str())
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(
            not_mod.status(),
            StatusCode::NOT_MODIFIED,
            "expected 304 for {uri}"
        );
        assert_eq!(
            not_mod
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-cache")
        );
        assert_eq!(
            not_mod
                .headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok()),
            Some(etag.as_str())
        );
        let empty_body = not_mod
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        assert!(empty_body.is_empty());

        // Weak ETag (Cloudflare style) -> 304 Not Modified
        let weak_etag = format!("W/{etag}");
        let weak_not_mod = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::IF_NONE_MATCH, weak_etag.as_str())
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(
            weak_not_mod.status(),
            StatusCode::NOT_MODIFIED,
            "expected 304 for weak ETag on {uri}"
        );

        // Stale ETag -> 200 OK with full body
        let stale = app
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(header::IF_NONE_MATCH, "\"stale\"")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(stale.status(), StatusCode::OK);
        let stale_body = stale
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        assert!(!stale_body.is_empty());
    }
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
