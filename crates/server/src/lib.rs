pub mod api;
pub mod config;
pub mod crypto;
pub mod db;
pub mod error;
pub mod oauth;
pub mod preview_store;
pub mod signed_link;
pub mod tool_updater;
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
use axum::routing::delete;
use axum::routing::get;
use axum::routing::post;
use rust_embed::RustEmbed;
use serde::Serialize;
use tower_http::trace::TraceLayer;

use crate::api::state::AppState;

const CACHE_NO_CACHE: &str = "no-cache";
const CACHE_IMMUTABLE: &str = "public, max-age=31536000, immutable";
const CACHE_FAVICON: &str = "public, max-age=86400";

#[derive(RustEmbed)]
#[folder = "../../web/dist/"]
struct WebAssets;

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

async fn spa_index_handler(headers: HeaderMap) -> Response {
    serve_asset("index.html", CACHE_NO_CACHE, &headers)
}

async fn hashed_asset_handler(Path(path): Path<String>, headers: HeaderMap) -> Response {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve_asset(&format!("assets/{trimmed}"), CACHE_IMMUTABLE, &headers)
}

async fn favicon_handler(headers: HeaderMap) -> Response {
    serve_asset("favicon.svg", CACHE_FAVICON, &headers)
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

fn serve_asset(path: &str, cache_control: &'static str, req_headers: &HeaderMap) -> Response {
    match WebAssets::get(path) {
        Some(file) => {
            let etag = format_etag(file.metadata.sha256_hash());
            if etag_matches(req_headers, &etag) {
                return (
                    StatusCode::NOT_MODIFIED,
                    [
                        (header::CACHE_CONTROL, cache_control),
                        (header::ETAG, etag.as_str()),
                    ],
                )
                    .into_response();
            }
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            (
                [
                    (header::CONTENT_TYPE, mime.as_ref()),
                    (header::CACHE_CONTROL, cache_control),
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

    let admin_api = Router::new()
        .route("/api/system/status", get(api::system::system_status))
        .route(
            "/api/admin/whitelist",
            get(api::admin::list_whitelist).post(api::admin::add_whitelist_email),
        )
        .route(
            "/api/admin/whitelist/{id}",
            delete(api::admin::delete_whitelist_email),
        )
        .route_layer(middleware::from_fn(api::auth::require_admin));

    let protected_api = Router::new()
        .route(
            "/api/account/cookie",
            get(api::account::get_account_cookie)
                .put(api::account::put_account_cookie)
                .delete(api::account::delete_account_cookie),
        )
        .route("/api/inspect", post(api::jobs::inspect_media))
        .route(
            "/api/inspect/thumbnail/{token}",
            get(api::jobs::get_inspect_thumbnail),
        )
        .route(
            "/api/jobs",
            get(api::jobs::list_jobs).post(api::jobs::create_job),
        )
        .route("/api/jobs/history", delete(api::jobs::clear_job_history))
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
        .merge(admin_api)
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            api::auth::require_auth,
        ));

    Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/me", get(api::auth::auth_me))
        .route("/api/auth/google/login", get(api::auth::google_login))
        .route("/api/auth/google/callback", get(api::auth::google_callback))
        .route("/api/auth/logout", post(api::auth::logout))
        .route(
            "/dl/file/{id}/{index}",
            get(api::jobs::download_signed_file),
        )
        .route("/dl/archive/{id}", get(api::jobs::download_signed_archive))
        .route("/", get(spa_index_handler))
        .route("/login", get(spa_index_handler))
        .route("/admin/white-list-email", get(spa_index_handler))
        .route("/favicon.svg", get(favicon_handler))
        .route("/assets/{*path}", get(hashed_asset_handler))
        .merge(protected_api)
        .with_state(state)
        .layer(api::auth::build_cors_layer(allowed_origins))
        .layer(TraceLayer::new_for_http())
}
