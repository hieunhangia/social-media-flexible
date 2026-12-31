use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;
use tokio::process::Command;

use crate::core::error::AppError;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_OUTPUT_CHARS: usize = 1000;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

#[derive(Debug, Clone, Serialize)]
pub struct UpdateYtdlpResult {
    pub updated: bool,
    pub output: String,
}

pub fn new_background_command(program: &str) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn platform_exe_name(base_name: &str) -> String {
    #[cfg(windows)]
    {
        if base_name.to_ascii_lowercase().ends_with(".exe") {
            base_name.to_owned()
        } else {
            format!("{base_name}.exe")
        }
    }
    #[cfg(not(windows))]
    {
        base_name.to_owned()
    }
}

pub const APP_DATA_SUBDIR: &str = "data";
pub const TOOLS_SUBDIR: &str = "tools";
pub const YTDLP_PLUGINS_SUBDIR: &str = "yt-dlp-plugins";
pub const BGUTIL_POT_PLUGIN_FILENAME: &str = "bgutil-ytdlp-pot-provider-rs.zip";

pub fn resolve_app_data_dir() -> PathBuf {
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(exe_dir) = current_exe.parent()
    {
        return app_data_dir_in_dir(exe_dir);
    }

    PathBuf::from(APP_DATA_SUBDIR)
}

pub fn app_data_dir_in_dir(exe_dir: &Path) -> PathBuf {
    exe_dir.join(APP_DATA_SUBDIR)
}

pub fn resolve_bundled_tool_path(base_name: &str) -> String {
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(exe_dir) = current_exe.parent()
    {
        return bundled_tool_path_in_dir(exe_dir, base_name);
    }

    PathBuf::from(APP_DATA_SUBDIR)
        .join(TOOLS_SUBDIR)
        .join(platform_exe_name(base_name))
        .to_string_lossy()
        .into_owned()
}

pub fn resolve_bundled_ytdlp_plugins_dir() -> PathBuf {
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(exe_dir) = current_exe.parent()
    {
        return bundled_ytdlp_plugins_dir_in_dir(exe_dir);
    }

    PathBuf::from(APP_DATA_SUBDIR)
        .join(TOOLS_SUBDIR)
        .join(YTDLP_PLUGINS_SUBDIR)
}

pub fn bundled_tool_path_in_dir(exe_dir: &Path, base_name: &str) -> String {
    app_data_dir_in_dir(exe_dir)
        .join(TOOLS_SUBDIR)
        .join(platform_exe_name(base_name))
        .to_string_lossy()
        .into_owned()
}

pub fn bundled_ytdlp_plugins_dir_in_dir(exe_dir: &Path) -> PathBuf {
    app_data_dir_in_dir(exe_dir)
        .join(TOOLS_SUBDIR)
        .join(YTDLP_PLUGINS_SUBDIR)
}

pub async fn probe_binary(program: &str, version_arg: &str) -> BinaryStatus {
    let mut cmd = new_background_command(program);
    cmd.arg(version_arg)
        .stdin(Stdio::null())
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

pub async fn probe_all_binaries(
    ytdlp_path: &str,
    gallery_dl_path: &str,
    ffmpeg_path: &str,
    deno_path: &str,
) -> BinariesStatus {
    let (yt_dlp, gallery_dl, ffmpeg, deno) = tokio::join!(
        probe_binary(ytdlp_path, "--version"),
        probe_binary(gallery_dl_path, "--version"),
        probe_binary(ffmpeg_path, "-version"),
        probe_binary(deno_path, "--version"),
    );
    BinariesStatus {
        yt_dlp,
        gallery_dl,
        ffmpeg,
        deno,
    }
}

pub async fn update_ytdlp(ytdlp_path: &str) -> Result<UpdateYtdlpResult, AppError> {
    let mut cmd = new_background_command(ytdlp_path);
    cmd.arg("-U")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = match tokio::time::timeout(UPDATE_TIMEOUT, cmd.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => {
            return Err(AppError::ExternalTool(format!(
                "failed to spawn yt-dlp '{ytdlp_path}': {err}"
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

    Ok(UpdateYtdlpResult {
        updated: true,
        output: combined,
    })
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
