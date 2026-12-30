use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use serde::Serialize;
use smf_core::core::retention::calculate_storage_usage;
use smf_core::tools::BinariesStatus;
use smf_core::tools::probe_all_binaries;
use smf_core::tools::update_ytdlp as run_update_ytdlp;

use crate::ApiError;
use crate::api::state::AppState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageStatus {
    pub provider: String,
    pub root_dir: String,
    pub healthy: bool,
    pub error: Option<String>,
    pub file_count: usize,
    pub used_bytes: u64,
    pub max_storage_mb: u64,
    pub file_ttl_seconds: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemStatusResponse {
    pub version: &'static str,
    pub binaries: BinariesStatus,
    pub storage: StorageStatus,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateYtdlpResponse {
    pub updated: bool,
    pub output: String,
}

pub async fn system_status(State(state): State<AppState>) -> Json<SystemStatusResponse> {
    let (binaries, storage_info, usage_res) = tokio::join!(
        probe_all_binaries(
            &state.config.ytdlp_path,
            &state.config.gallery_dl_path,
            &state.config.ffmpeg_path,
            &state.config.deno_path,
        ),
        state.file_storage.health_check(),
        calculate_storage_usage(state.file_storage.as_ref()),
    );

    let (used_bytes, file_count) = match usage_res {
        Ok(usage) => usage,
        Err(err) => {
            tracing::warn!("Failed to calculate storage usage: {err}");
            (0, 0)
        }
    };

    Json(SystemStatusResponse {
        version: env!("CARGO_PKG_VERSION"),
        binaries,
        storage: StorageStatus {
            provider: storage_info.provider,
            root_dir: storage_info.root_dir,
            healthy: storage_info.healthy,
            error: storage_info.error,
            file_count,
            used_bytes,
            max_storage_mb: state.config.max_storage_mb,
            file_ttl_seconds: state.config.file_ttl_seconds,
        },
    })
}

pub async fn update_ytdlp(
    State(state): State<AppState>,
) -> Result<Json<UpdateYtdlpResponse>, ApiError> {
    let res = run_update_ytdlp(&state.config.ytdlp_path).await?;
    Ok(Json(UpdateYtdlpResponse {
        updated: res.updated,
        output: res.output,
    }))
}
