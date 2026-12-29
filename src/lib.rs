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
    let protected_api = Router::new()
        .route("/api/system/status", get(api::system::system_status))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            api::auth::require_api_token,
        ));

    Router::new()
        .route("/api/health", get(health))
        .route("/", get(index_handler))
        .route("/static/{*path}", get(static_handler))
        .merge(protected_api)
        .with_state(state)
        .layer(api::auth::build_cors_layer())
        .layer(TraceLayer::new_for_http())
}
