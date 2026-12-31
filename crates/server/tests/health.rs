use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use axum::http::StatusCode;
use axum::http::header;
use http_body_util::BodyExt;
use smf_core::storage::LocalFileStorage;
use smf_core::storage::SqliteStore;
use smf_server::api::state::AppState;
use smf_server::config::AppConfig;
use tower::ServiceExt;

fn test_state() -> AppState {
    let base = std::env::temp_dir().join("smf-health-test");
    let storage_dir = base.join("files");
    let _ = std::fs::create_dir_all(&storage_dir);
    let storage = Arc::new(LocalFileStorage::new(storage_dir.clone()));
    AppState::new(
        AppConfig {
            host: "127.0.0.1".to_string(),
            port: 8787,
            api_token: "test-token".to_string(),
            temp_dir: base.join("work"),
            storage_dir,
            db_path: PathBuf::from(":memory:"),
            ytdlp_path: "nonexistent-yt-dlp".to_string(),
            gallery_dl_path: "nonexistent-gallery-dl".to_string(),
            ffmpeg_path: "nonexistent-ffmpeg".to_string(),
            deno_path: "nonexistent-deno".to_string(),
            ytdlp: Default::default(),
            allowed_origins: Vec::new(),
            public_base_url: None,
            file_ttl_seconds: 3600,
            cleanup_interval_seconds: 60,
            max_storage_mb: 20480,
        },
        SqliteStore::open_in_memory().expect("in-memory sqlite"),
        storage,
    )
    .expect("app state")
}

fn extract_asset_paths(html: &str, ext: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = html;
    let needle = "/assets/";
    while let Some(idx) = rest.find(needle) {
        let after = &rest[idx..];
        let end = after
            .find(['"', '\'', ' ', '>'])
            .unwrap_or(after.len());
        let candidate = &after[..end];
        if candidate.ends_with(ext) && !found.iter().any(|p| p == candidate) {
            found.push(candidate.to_owned());
        }
        rest = &after[end..];
    }
    found
}

async fn fetch_index_html() -> String {
    let app = smf_server::build_router(test_state());
    let response = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).expect("request"))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    std::str::from_utf8(&body).expect("utf8").to_owned()
}

#[tokio::test]
async fn health_returns_ok() {
    let app = smf_server::build_router(test_state());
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
async fn index_and_capture_serve_spa_html() {
    for uri in ["/", "/capture"] {
        let app = smf_server::build_router(test_state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::OK, "unexpected status for {uri}");
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            content_type.contains("text/html"),
            "expected text/html for {uri}, got '{content_type}'"
        );
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let html = std::str::from_utf8(&body).expect("utf8");
        assert!(html.contains("<title>Tải Media</title>"));
        assert!(html.contains("id=\"root\""));
        assert!(!extract_asset_paths(html, ".js").is_empty());
        assert!(!extract_asset_paths(html, ".css").is_empty());
        assert!(!html.contains("yt-dlp"));
        assert!(!html.contains("gallery-dl"));
        assert!(!html.contains("ffmpeg"));
        assert!(!html.contains("deno"));
        assert!(!html.contains("API_TOKEN"));
        assert!(!html.contains("storage-path-value"));
    }
}

#[tokio::test]
async fn hashed_assets_and_favicon_serve_with_immutable_cache_and_mime() {
    let html = fetch_index_html().await;
    let js_assets = extract_asset_paths(&html, ".js");
    let css_assets = extract_asset_paths(&html, ".css");
    assert!(!js_assets.is_empty(), "expected JS asset in index.html");
    assert!(!css_assets.is_empty(), "expected CSS asset in index.html");

    let mut cases: Vec<(String, &str, &str)> = Vec::new();
    for path in js_assets {
        cases.push((path, "javascript", "public, max-age=31536000, immutable"));
    }
    for path in css_assets {
        cases.push((path, "text/css", "public, max-age=31536000, immutable"));
    }
    cases.push(("/favicon.svg".to_owned(), "image/svg+xml", "public, max-age=86400"));

    for (uri, expected_mime_part, expected_cache) in cases {
        let app = smf_server::build_router(test_state());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&uri)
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
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some(expected_cache),
            "unexpected cache-control for {uri}"
        );
        let etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .expect("etag header")
            .to_owned();

        let not_mod = app
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .header(header::IF_NONE_MATCH, etag.as_str())
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("res");
        assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);
    }
}

#[tokio::test]
async fn built_js_bundle_has_no_default_token_and_only_ws_query_token() {
    let html = fetch_index_html().await;
    let js_assets = extract_asset_paths(&html, ".js");
    assert!(!js_assets.is_empty());

    let mut combined = String::new();
    for uri in js_assets {
        let app = smf_server::build_router(test_state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri(&uri)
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
        combined.push_str(std::str::from_utf8(&body).expect("utf8"));
    }

    assert!(!combined.contains("change-me-local-token"));
    assert!(!combined.contains("buildJobFileUrl"));
    assert!(!combined.contains("buildJobArchiveUrl"));
    assert_eq!(combined.matches("?token=").count(), 1); // WebSocket URL only
}

#[tokio::test]
async fn spa_html_returns_no_cache_etag_and_304() {
    for uri in ["/", "/capture"] {
        let app = smf_server::build_router(test_state());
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
async fn legacy_static_and_missing_assets_return_not_found() {
    for uri in [
        "/static/missing.js",
        "/static/app.js",
        "/static/styles.css",
        "/assets/missing.js",
    ] {
        let app = smf_server::build_router(test_state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::NOT_FOUND, "expected 404 for {uri}");
    }
}
