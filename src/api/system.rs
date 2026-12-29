use std::process::Stdio;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use serde::Serialize;
use tokio::process::Command;

use crate::api::state::AppState;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryStatus {
    pub available: bool,
    pub path: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinariesStatus {
    pub yt_dlp: BinaryStatus,
    pub ffmpeg: BinaryStatus,
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemStatusResponse {
    pub version: &'static str,
    pub download_dir: String,
    pub binaries: BinariesStatus,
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
    let (yt_dlp, ffmpeg) = tokio::join!(
        probe_binary(&state.config.ytdlp_path, "--version"),
        probe_binary(&state.config.ffmpeg_path, "-version"),
    );

    Json(SystemStatusResponse {
        version: env!("CARGO_PKG_VERSION"),
        download_dir: state.config.download_dir.to_string_lossy().into_owned(),
        binaries: BinariesStatus { yt_dlp, ffmpeg },
    })
}
