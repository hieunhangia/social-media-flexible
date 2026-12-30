pub mod api;
pub mod config;
pub mod core;
pub mod downloaders;
pub mod extractors;
pub mod storage;

use axum::Json;
use axum::Router;
use axum::extract::Path;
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
#[folder = "web/"]
struct WebAssets;

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

async fn index_handler() -> Response {
    serve_asset("index.html")
}

async fn capture_handler() -> Response {
    serve_asset("capture.html")
}

async fn static_handler(Path(path): Path<String>) -> Response {
    let trimmed = path.trim_start_matches('/');
    serve_asset(trimmed)
}

fn serve_asset(path: &str) -> Response {
    match WebAssets::get(path) {
        Some(file) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref())], file.data).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub fn build_router(state: AppState) -> Router {
    let allowed_origins = state.config.allowed_origins.clone();
    let protected_api = Router::new()
        .route("/api/system/status", get(api::system::system_status))
        .route("/api/system/update-ytdlp", post(api::system::update_ytdlp))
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
