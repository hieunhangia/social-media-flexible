use std::process::Stdio;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use serde::Serialize;
use tokio::process::Command;

use crate::api::state::AppState;
use crate::core::error::AppError;
use crate::core::retention::calculate_storage_usage;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_OUTPUT_CHARS: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryStatus {
    pub available: bool,
    pub path: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinariesStatus {
    pub yt_dlp: BinaryStatus,
    pub gallery_dl: BinaryStatus,
    pub ffmpeg: BinaryStatus,
    pub deno: BinaryStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageStatus {
    pub provider: String,
    pub endpoint: String,
    pub public_endpoint: Option<String>,
    pub bucket: String,
    pub healthy: bool,
    pub error: Option<String>,
    pub object_count: usize,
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

pub async fn probe_binary(program: &str, version_arg: &str) -> BinaryStatus {
    let mut cmd = Command::new(program);
    cmd.arg(version_arg)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let output = match tokio::time::timeout(PROBE_TIMEOUT, cmd.output()).await {
        Ok(Ok(output)) if output.status.success() => output,
        _ => {
            return BinaryStatus {
                available: false,
                path: program.to_string(),
                version: None,
            };
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let version = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned);

    BinaryStatus {
        available: true,
        path: program.to_string(),
        version,
    }
}

pub async fn system_status(State(state): State<AppState>) -> Json<SystemStatusResponse> {
    let (yt_dlp, gallery_dl, ffmpeg, deno, storage_info, usage_res) = tokio::join!(
        probe_binary(&state.config.ytdlp_path, "--version"),
        probe_binary(&state.config.gallery_dl_path, "--version"),
        probe_binary(&state.config.ffmpeg_path, "-version"),
        probe_binary(&state.config.deno_path, "--version"),
        state.object_storage.health_check(),
        calculate_storage_usage(
            state.object_storage.as_ref(),
            &state.config.s3_key_prefix,
        ),
    );

    let (used_bytes, object_count) = match usage_res {
        Ok(usage) => usage,
        Err(err) => {
            tracing::warn!("Failed to calculate object storage usage: {err}");
            (0, 0)
        }
    };

    Json(SystemStatusResponse {
        version: env!("CARGO_PKG_VERSION"),
        binaries: BinariesStatus {
            yt_dlp,
            gallery_dl,
            ffmpeg,
            deno,
        },
        storage: StorageStatus {
            provider: storage_info.provider,
            endpoint: storage_info.endpoint,
            public_endpoint: storage_info.public_endpoint,
            bucket: storage_info.bucket,
            healthy: storage_info.healthy,
            error: storage_info.error,
            object_count,
            used_bytes,
            max_storage_mb: state.config.max_storage_mb,
            file_ttl_seconds: state.config.file_ttl_seconds,
        },
    })
}

pub async fn update_ytdlp(
    State(state): State<AppState>,
) -> Result<Json<UpdateYtdlpResponse>, AppError> {
    let mut cmd = Command::new(&state.config.ytdlp_path);
    cmd.arg("-U")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = match tokio::time::timeout(UPDATE_TIMEOUT, cmd.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => {
            return Err(AppError::ExternalTool(format!(
                "failed to spawn yt-dlp '{}': {err}",
                state.config.ytdlp_path
            )));
        }
        Err(_) => {
            return Err(AppError::ExternalTool(format!(
                "yt-dlp update timed out after {}s",
                UPDATE_TIMEOUT.as_secs()
            )));
        }
    };

    let combined = combine_and_trim_output(&output.stdout, &output.stderr);
    if !output.status.success() {
        let detail = if combined.is_empty() {
            format!("yt-dlp update exited with status {}", output.status)
        } else {
            format!(
                "yt-dlp update exited with status {}: {combined}",
                output.status
            )
        };
        return Err(AppError::ExternalTool(detail));
    }

    Ok(Json(UpdateYtdlpResponse {
        updated: true,
        output: combined,
    }))
}

fn combine_and_trim_output(stdout: &[u8], stderr: &[u8]) -> String {
    let out = String::from_utf8_lossy(stdout);
    let err = String::from_utf8_lossy(stderr);
    let combined = match (out.trim(), err.trim()) {
        ("", "") => String::new(),
        (o, "") => o.to_owned(),
        ("", e) => e.to_owned(),
        (o, e) => format!("{o}\n{e}"),
    };
    if combined.chars().count() <= MAX_OUTPUT_CHARS {
        combined
    } else {
        combined.chars().take(MAX_OUTPUT_CHARS).collect()
    }
}
