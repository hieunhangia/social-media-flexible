pub mod api;
pub mod config;
pub mod error;
pub mod signed_link;
pub mod zip_stream;

pub use error::ApiError;

use std::fmt::Write as _;

use axum::Json;
use axum::Router;
use axum::extract::Path;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header;
use axum::middleware;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::get;
use axum::routing::post;
use rust_embed::RustEmbed;
use serde::Serialize;
use tower_http::trace::TraceLayer;

use crate::api::state::AppState;

#[derive(RustEmbed)]
#[folder = "../../web/"]
struct WebAssets;

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

async fn index_handler(headers: HeaderMap) -> Response {
    serve_asset("index.html", &headers)
}

async fn capture_handler(headers: HeaderMap) -> Response {
    serve_asset("capture.html", &headers)
}

async fn static_handler(Path(path): Path<String>, headers: HeaderMap) -> Response {
    let trimmed = path.trim_start_matches('/');
    serve_asset(trimmed, &headers)
}

fn format_etag(hash: [u8; 32]) -> String {
    let mut etag = String::with_capacity(66);
    etag.push('"');
    for byte in hash {
        let _ = write!(&mut etag, "{byte:02x}");
    }
    etag.push('"');
    etag
}

fn etag_matches(req_headers: &HeaderMap, etag: &str) -> bool {
    let Some(if_none_match) = req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };

    if_none_match.split(',').any(|raw| {
        let token = raw.trim();
        if token == "*" {
            return true;
        }
        let normalized = token.strip_prefix("W/").unwrap_or(token);
        normalized == etag
    })
}

fn serve_asset(path: &str, req_headers: &HeaderMap) -> Response {
    match WebAssets::get(path) {
        Some(file) => {
            let etag = format_etag(file.metadata.sha256_hash());
            if etag_matches(req_headers, &etag) {
                return (
                    StatusCode::NOT_MODIFIED,
                    [
                        (header::CACHE_CONTROL, "no-cache"),
                        (header::ETAG, etag.as_str()),
                    ],
                )
                    .into_response();
            }
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            (
                [
                    (header::CONTENT_TYPE, mime.as_ref()),
                    (header::CACHE_CONTROL, "no-cache"),
                    (header::ETAG, etag.as_str()),
                ],
                file.data,
            )
                .into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub fn build_router(state: AppState) -> Router {
    let allowed_origins = state.config.allowed_origins.clone();
    let protected_api = Router::new()
        .route("/api/system/status", get(api::system::system_status))
        .route("/api/system/update-ytdlp", post(api::system::update_ytdlp))
        .route("/api/inspect", post(api::jobs::inspect_media))
        .route(
            "/api/jobs",
            post(api::jobs::create_job).get(api::jobs::list_jobs),
        )
        .route(
            "/api/jobs/{id}",
            get(api::jobs::get_job).delete(api::jobs::delete_job),
        )
        .route(
            "/api/jobs/{id}/files/{index}/link",
            get(api::jobs::get_job_file_link),
        )
        .route(
            "/api/jobs/{id}/archive/link",
            get(api::jobs::get_job_archive_link),
        )
        .route("/api/jobs/{id}/cancel", post(api::jobs::cancel_job))
        .route("/api/jobs/{id}/retry", post(api::jobs::retry_job))
        .route("/api/ws", get(api::ws::ws_handler))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            api::auth::require_api_token,
        ));

    Router::new()
        .route("/api/health", get(health))
        .route(
            "/dl/file/{id}/{index}",
            get(api::jobs::download_signed_file),
        )
        .route("/dl/archive/{id}", get(api::jobs::download_signed_archive))
        .route("/", get(index_handler))
        .route("/capture", get(capture_handler))
        .route("/static/{*path}", get(static_handler))
        .merge(protected_api)
        .with_state(state)
        .layer(api::auth::build_cors_layer(allowed_origins))
        .layer(TraceLayer::new_for_http())
}
