use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;

const REMUX_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_STDERR_CHARS: usize = 500;

#[derive(Debug, Clone)]
pub struct RemuxRequest {
    pub video_path: PathBuf,
    pub audio_path: PathBuf,
    pub output_path: PathBuf,
    pub delete_inputs: bool,
}

pub fn build_ffmpeg_args(
    video_path: &Path,
    audio_path: &Path,
    temp_output_path: &Path,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-y"),
        OsString::from("-hide_banner"),
        OsString::from("-loglevel"),
        OsString::from("error"),
        OsString::from("-i"),
        video_path.as_os_str().to_os_string(),
        OsString::from("-i"),
        audio_path.as_os_str().to_os_string(),
        OsString::from("-map"),
        OsString::from("0:v:0"),
        OsString::from("-map"),
        OsString::from("1:a:0"),
        OsString::from("-c"),
        OsString::from("copy"),
    ];

    let needs_faststart = temp_output_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            let lower = ext.to_ascii_lowercase();
            matches!(lower.as_str(), "mp4" | "m4v" | "mov")
        });

    if needs_faststart {
        args.push(OsString::from("-movflags"));
        args.push(OsString::from("+faststart"));
    }

    args.push(temp_output_path.as_os_str().to_os_string());
    args
}

pub async fn remux_lossless(
    ffmpeg_path: &str,
    req: RemuxRequest,
    cancel: CancelToken,
) -> Result<PathBuf, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled("remux canceled before start".into()));
    }

    if !req.video_path.exists() {
        return Err(AppError::BadRequest(format!(
            "video input does not exist: {}",
            req.video_path.display()
        )));
    }
    if !req.audio_path.exists() {
        return Err(AppError::BadRequest(format!(
            "audio input does not exist: {}",
            req.audio_path.display()
        )));
    }

    if let Some(parent) = req.output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await.map_err(|err| {
            AppError::ExternalTool(format!("failed to create output directory: {err}"))
        })?;
    }

    let temp_output_path = make_temp_output_path(&req.output_path);
    remove_file_if_exists(&temp_output_path).await;

    let args = build_ffmpeg_args(&req.video_path, &req.audio_path, &temp_output_path);
    let mut child = match Command::new(ffmpeg_path)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            remove_file_if_exists(&temp_output_path).await;
            return Err(AppError::ExternalTool(format!(
                "failed to spawn ffmpeg '{ffmpeg_path}': {err}"
            )));
        }
    };

    let stderr_task = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf).await;
            buf
        })
    });

    enum WaitOutcome {
        Canceled,
        TimedOut,
        Finished(std::io::Result<std::process::ExitStatus>),
    }

    let outcome = tokio::select! {
        _ = cancel.cancelled() => WaitOutcome::Canceled,
        res = tokio::time::timeout(REMUX_TIMEOUT, child.wait()) => match res {
            Ok(status_res) => WaitOutcome::Finished(status_res),
            Err(_) => WaitOutcome::TimedOut,
        },
    };

    match outcome {
        WaitOutcome::Canceled => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(task) = stderr_task {
                task.abort();
                let _ = task.await;
            }
            remove_file_if_exists(&temp_output_path).await;
            return Err(AppError::Canceled("remux canceled".into()));
        }
        WaitOutcome::TimedOut => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(task) = stderr_task {
                task.abort();
                let _ = task.await;
            }
            remove_file_if_exists(&temp_output_path).await;
            return Err(AppError::ExternalTool(format!(
                "ffmpeg remux timed out after {}s",
                REMUX_TIMEOUT.as_secs()
            )));
        }
        WaitOutcome::Finished(Ok(status)) => {
            let stderr_bytes = match stderr_task {
                Some(task) => task.await.unwrap_or_default(),
                None => Vec::new(),
            };
            if !status.success() {
                remove_file_if_exists(&temp_output_path).await;
                let excerpt = trim_stderr(&stderr_bytes);
                let detail = if excerpt.is_empty() {
                    format!("ffmpeg exited with status {status}")
                } else {
                    format!("ffmpeg exited with status {status}: {excerpt}")
                };
                return Err(AppError::ExternalTool(detail));
            }
        }
        WaitOutcome::Finished(Err(err)) => {
            if let Some(task) = stderr_task {
                task.abort();
                let _ = task.await;
            }
            remove_file_if_exists(&temp_output_path).await;
            return Err(AppError::ExternalTool(format!(
                "failed waiting for ffmpeg: {err}"
            )));
        }
    }

    match tokio::fs::remove_file(&req.output_path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            remove_file_if_exists(&temp_output_path).await;
            return Err(AppError::ExternalTool(format!(
                "failed to replace existing output file: {err}"
            )));
        }
    }

    if let Err(err) = tokio::fs::rename(&temp_output_path, &req.output_path).await {
        remove_file_if_exists(&temp_output_path).await;
        return Err(AppError::ExternalTool(format!(
            "failed to finalize remuxed output file: {err}"
        )));
    }

    if req.delete_inputs {
        remove_file_if_exists(&req.video_path).await;
        remove_file_if_exists(&req.audio_path).await;
    }

    Ok(req.output_path)
}

fn make_temp_output_path(output_path: &Path) -> PathBuf {
    let parent = output_path.parent().unwrap_or_else(|| Path::new(""));
    let stem = output_path
        .file_stem()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| OsString::from("output"));
    let ext = output_path
        .extension()
        .filter(|e| !e.is_empty())
        .map(|e| e.to_os_string())
        .unwrap_or_else(|| OsString::from("mp4"));

    let mut filename = stem;
    filename.push(".remuxing.");
    filename.push(ext);
    parent.join(filename)
}

fn trim_stderr(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_STDERR_CHARS {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(MAX_STDERR_CHARS).collect()
    }
}

async fn remove_file_if_exists(path: &Path) {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }
}
