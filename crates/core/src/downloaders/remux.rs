use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;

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
    pub video_codec: Option<String>,
}

pub fn is_hevc_codec(codec: Option<&str>) -> bool {
    let Some(raw) = codec else {
        return false;
    };
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("hev")
        || lower.starts_with("hvc")
        || lower.starts_with("h265")
        || lower.starts_with("h.265")
        || lower.starts_with("hevc")
}

pub fn is_mp4_compatible_vcodec(codec: Option<&str>, ext: &str) -> bool {
    if let Some(raw) = codec.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        return lower.starts_with("avc")
            || lower.starts_with("h264")
            || lower.starts_with("h.264")
            || lower.starts_with("hev")
            || lower.starts_with("hvc")
            || lower.starts_with("h265")
            || lower.starts_with("h.265")
            || lower.starts_with("hevc")
            || lower.starts_with("mp4v");
    }
    matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "m4v" | "mov")
}

pub fn is_mp4_compatible_acodec(codec: Option<&str>, ext: &str) -> bool {
    if let Some(raw) = codec.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        return ["mp4a", "aac", "mp3", "ac-3", "ec-3", "alac"]
            .iter()
            .any(|prefix| lower.starts_with(prefix));
    }
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "m4v" | "mov" | "m4a" | "aac" | "mp3"
    )
}

fn is_mp4_family_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "mp4" | "m4v" | "mov"))
}

fn push_mp4_output_flags(
    args: &mut Vec<OsString>,
    temp_output_path: &Path,
    video_codec: Option<&str>,
    copy_video: bool,
) {
    if is_mp4_family_path(temp_output_path) {
        if copy_video && is_hevc_codec(video_codec) {
            args.push(OsString::from("-tag:v"));
            args.push(OsString::from("hvc1"));
        }
        args.push(OsString::from("-movflags"));
        args.push(OsString::from("+faststart"));
    }
}

pub fn build_ffmpeg_args(
    video_path: &Path,
    audio_path: &Path,
    temp_output_path: &Path,
    video_codec: Option<&str>,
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
    push_mp4_output_flags(&mut args, temp_output_path, video_codec, true);
    args.push(temp_output_path.as_os_str().to_os_string());
    args
}

pub fn build_strip_audio_ffmpeg_args(
    input_path: &Path,
    temp_output_path: &Path,
    video_codec: Option<&str>,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-y"),
        OsString::from("-hide_banner"),
        OsString::from("-loglevel"),
        OsString::from("error"),
        OsString::from("-i"),
        input_path.as_os_str().to_os_string(),
        OsString::from("-map"),
        OsString::from("0:v:0"),
        OsString::from("-an"),
        OsString::from("-c:v"),
        OsString::from("copy"),
    ];
    push_mp4_output_flags(&mut args, temp_output_path, video_codec, true);
    args.push(temp_output_path.as_os_str().to_os_string());
    args
}

fn build_mp4_copy_args(
    input_path: &Path,
    temp_output_path: &Path,
    strip_audio: bool,
    video_codec: Option<&str>,
    audio_codec: Option<&str>,
    input_ext: &str,
) -> Vec<OsString> {
    if strip_audio {
        return build_strip_audio_ffmpeg_args(input_path, temp_output_path, video_codec);
    }
    let mut args = vec![
        OsString::from("-y"),
        OsString::from("-hide_banner"),
        OsString::from("-loglevel"),
        OsString::from("error"),
        OsString::from("-i"),
        input_path.as_os_str().to_os_string(),
        OsString::from("-map"),
        OsString::from("0:v:0"),
        OsString::from("-map"),
        OsString::from("0:a?"),
        OsString::from("-c:v"),
        OsString::from("copy"),
        OsString::from("-c:a"),
    ];
    if is_mp4_compatible_acodec(audio_codec, input_ext) {
        args.push(OsString::from("copy"));
    } else {
        args.extend([
            OsString::from("aac"),
            OsString::from("-b:a"),
            OsString::from("192k"),
        ]);
    }
    push_mp4_output_flags(&mut args, temp_output_path, video_codec, true);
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

    let args = build_ffmpeg_args(
        &req.video_path,
        &req.audio_path,
        &temp_output_path,
        req.video_codec.as_deref(),
    );
    run_ffmpeg_to_temp(ffmpeg_path, args, &temp_output_path, &req.output_path, cancel).await?;

    if req.delete_inputs {
        remove_file_if_exists(&req.video_path).await;
        remove_file_if_exists(&req.audio_path).await;
    }

    Ok(req.output_path)
}

pub fn build_mp3_ffmpeg_args(
    input_path: &Path,
    temp_output_path: &Path,
    title: Option<&str>,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-y"),
        OsString::from("-hide_banner"),
        OsString::from("-loglevel"),
        OsString::from("error"),
        OsString::from("-i"),
        input_path.as_os_str().to_os_string(),
        OsString::from("-vn"),
        OsString::from("-c:a"),
        OsString::from("libmp3lame"),
        OsString::from("-q:a"),
        OsString::from("2"),
        OsString::from("-id3v2_version"),
        OsString::from("3"),
    ];
    if let Some(raw_title) = title {
        let cleaned: String = raw_title
            .chars()
            .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
            .collect();
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            args.push(OsString::from("-metadata"));
            args.push(OsString::from(format!("title={trimmed}")));
        }
    }
    args.push(temp_output_path.as_os_str().to_os_string());
    args
}

pub async fn convert_to_mp3(
    ffmpeg_path: &str,
    input_path: &Path,
    output_path: &Path,
    title: Option<&str>,
    delete_input: bool,
    cancel: CancelToken,
) -> Result<PathBuf, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled("audio convert canceled before start".into()));
    }
    if !input_path.exists() {
        return Err(AppError::BadRequest(format!(
            "audio input does not exist: {}",
            input_path.display()
        )));
    }
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await.map_err(|err| {
            AppError::ExternalTool(format!("failed to create output directory: {err}"))
        })?;
    }

    let temp_output_path = make_temp_output_path(output_path);
    remove_file_if_exists(&temp_output_path).await;

    let args = build_mp3_ffmpeg_args(input_path, &temp_output_path, title);
    run_ffmpeg_to_temp(ffmpeg_path, args, &temp_output_path, output_path, cancel).await?;

    if delete_input && input_path != output_path {
        remove_file_if_exists(input_path).await;
    }

    Ok(output_path.to_path_buf())
}

#[allow(clippy::too_many_arguments)]
pub async fn convert_to_mp4(
    ffmpeg_path: &str,
    input_path: &Path,
    output_path: &Path,
    strip_audio: bool,
    video_codec: Option<&str>,
    audio_codec: Option<&str>,
    delete_input: bool,
    cancel: CancelToken,
) -> Result<PathBuf, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled("remux canceled before start".into()));
    }
    if !input_path.exists() {
        return Err(AppError::BadRequest(format!(
            "video input does not exist: {}",
            input_path.display()
        )));
    }
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await.map_err(|err| {
            AppError::ExternalTool(format!("failed to create output directory: {err}"))
        })?;
    }

    let in_ext = input_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let can_try_copy = match video_codec {
        Some(_) => is_mp4_compatible_vcodec(video_codec, &in_ext),
        None => true,
    };

    let temp_output_path = make_temp_output_path(output_path);
    remove_file_if_exists(&temp_output_path).await;

    let mut need_transcode = !can_try_copy;
    if can_try_copy {
        let copy_args = build_mp4_copy_args(
            input_path,
            &temp_output_path,
            strip_audio,
            video_codec,
            audio_codec,
            &in_ext,
        );

        if let Err(err) = run_ffmpeg_to_temp(
            ffmpeg_path,
            copy_args,
            &temp_output_path,
            output_path,
            cancel.clone(),
        )
        .await
        {
            if cancel.is_canceled()
                || matches!(err, AppError::Canceled(_))
                || is_ffmpeg_spawn_error(&err)
            {
                return Err(err);
            }
            need_transcode = true;
        }
    }

    if need_transcode {
        remove_file_if_exists(&temp_output_path).await;
        let mut transcode_args = vec![
            OsString::from("-y"),
            OsString::from("-hide_banner"),
            OsString::from("-loglevel"),
            OsString::from("error"),
            OsString::from("-i"),
            input_path.as_os_str().to_os_string(),
            OsString::from("-map"),
            OsString::from("0:v:0"),
        ];
        if strip_audio {
            transcode_args.push(OsString::from("-an"));
        } else {
            transcode_args.extend([
                OsString::from("-map"),
                OsString::from("0:a?"),
                OsString::from("-c:a"),
                OsString::from("aac"),
                OsString::from("-b:a"),
                OsString::from("192k"),
            ]);
        }
        transcode_args.extend([
            OsString::from("-c:v"),
            OsString::from("libx264"),
            OsString::from("-pix_fmt"),
            OsString::from("yuv420p"),
            OsString::from("-preset"),
            OsString::from("veryfast"),
            OsString::from("-crf"),
            OsString::from("22"),
        ]);
        push_mp4_output_flags(&mut transcode_args, &temp_output_path, None, false);
        transcode_args.push(temp_output_path.as_os_str().to_os_string());
        run_ffmpeg_to_temp(
            ffmpeg_path,
            transcode_args,
            &temp_output_path,
            output_path,
            cancel,
        )
        .await?;
    }

    if delete_input && input_path != output_path {
        remove_file_if_exists(input_path).await;
    }

    Ok(output_path.to_path_buf())
}

pub async fn remux_to_mp4(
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

    let v_ext = req
        .video_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let a_ext = req
        .audio_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let mp4_native_audio = is_mp4_compatible_acodec(None, &a_ext);
    let mp4_native_video = is_mp4_compatible_vcodec(req.video_codec.as_deref(), &v_ext);

    let temp_output_path = make_temp_output_path(&req.output_path);
    remove_file_if_exists(&temp_output_path).await;

    let mut need_transcode = !mp4_native_video;
    if mp4_native_video {
        let first_args = if mp4_native_audio {
            build_ffmpeg_args(
                &req.video_path,
                &req.audio_path,
                &temp_output_path,
                req.video_codec.as_deref(),
            )
        } else {
            let mut args = vec![
                OsString::from("-y"),
                OsString::from("-hide_banner"),
                OsString::from("-loglevel"),
                OsString::from("error"),
                OsString::from("-i"),
                req.video_path.as_os_str().to_os_string(),
                OsString::from("-i"),
                req.audio_path.as_os_str().to_os_string(),
                OsString::from("-map"),
                OsString::from("0:v:0"),
                OsString::from("-map"),
                OsString::from("1:a:0"),
                OsString::from("-c:v"),
                OsString::from("copy"),
                OsString::from("-c:a"),
                OsString::from("aac"),
                OsString::from("-b:a"),
                OsString::from("192k"),
            ];
            push_mp4_output_flags(
                &mut args,
                &temp_output_path,
                req.video_codec.as_deref(),
                true,
            );
            args.push(temp_output_path.as_os_str().to_os_string());
            args
        };

        if let Err(err) = run_ffmpeg_to_temp(
            ffmpeg_path,
            first_args,
            &temp_output_path,
            &req.output_path,
            cancel.clone(),
        )
        .await
        {
            if cancel.is_canceled()
                || matches!(err, AppError::Canceled(_))
                || is_ffmpeg_spawn_error(&err)
            {
                return Err(err);
            }
            need_transcode = true;
        }
    }

    if need_transcode {
        remove_file_if_exists(&temp_output_path).await;
        let mut transcode_args = vec![
            OsString::from("-y"),
            OsString::from("-hide_banner"),
            OsString::from("-loglevel"),
            OsString::from("error"),
            OsString::from("-i"),
            req.video_path.as_os_str().to_os_string(),
            OsString::from("-i"),
            req.audio_path.as_os_str().to_os_string(),
            OsString::from("-map"),
            OsString::from("0:v:0"),
            OsString::from("-map"),
            OsString::from("1:a:0"),
            OsString::from("-c:v"),
            OsString::from("libx264"),
            OsString::from("-pix_fmt"),
            OsString::from("yuv420p"),
            OsString::from("-preset"),
            OsString::from("veryfast"),
            OsString::from("-crf"),
            OsString::from("22"),
            OsString::from("-c:a"),
            OsString::from("aac"),
            OsString::from("-b:a"),
            OsString::from("192k"),
        ];
        push_mp4_output_flags(&mut transcode_args, &temp_output_path, None, false);
        transcode_args.push(temp_output_path.as_os_str().to_os_string());
        run_ffmpeg_to_temp(
            ffmpeg_path,
            transcode_args,
            &temp_output_path,
            &req.output_path,
            cancel,
        )
        .await?;
    }

    if req.delete_inputs {
        remove_file_if_exists(&req.video_path).await;
        remove_file_if_exists(&req.audio_path).await;
    }

    Ok(req.output_path)
}

fn is_ffmpeg_spawn_error(err: &AppError) -> bool {
    matches!(err, AppError::ExternalTool(msg) if msg.contains("failed to spawn ffmpeg"))
}

async fn run_ffmpeg_to_temp(
    ffmpeg_path: &str,
    args: Vec<OsString>,
    temp_output_path: &Path,
    final_output_path: &Path,
    cancel: CancelToken,
) -> Result<(), AppError> {
    let mut child = match crate::tools::new_background_command(ffmpeg_path)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            remove_file_if_exists(temp_output_path).await;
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
            remove_file_if_exists(temp_output_path).await;
            return Err(AppError::Canceled("remux canceled".into()));
        }
        WaitOutcome::TimedOut => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(task) = stderr_task {
                task.abort();
                let _ = task.await;
            }
            remove_file_if_exists(temp_output_path).await;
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
                remove_file_if_exists(temp_output_path).await;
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
            remove_file_if_exists(temp_output_path).await;
            return Err(AppError::ExternalTool(format!(
                "failed waiting for ffmpeg: {err}"
            )));
        }
    }

    match tokio::fs::remove_file(final_output_path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            remove_file_if_exists(temp_output_path).await;
            return Err(AppError::ExternalTool(format!(
                "failed to replace existing output file: {err}"
            )));
        }
    }

    if let Err(err) = tokio::fs::rename(temp_output_path, final_output_path).await {
        remove_file_if_exists(temp_output_path).await;
        return Err(AppError::ExternalTool(format!(
            "failed to finalize remuxed output file: {err}"
        )));
    }

    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_helpers_classify_hevc_and_mp4_compatibility() {
        assert!(is_hevc_codec(Some("hev1.1.6.L93.B0")));
        assert!(is_hevc_codec(Some("hvc1")));
        assert!(is_hevc_codec(Some("H265")));
        assert!(is_hevc_codec(Some("h.265")));
        assert!(is_hevc_codec(Some("hevc")));
        assert!(!is_hevc_codec(Some("avc1.640028")));
        assert!(!is_hevc_codec(None));

        assert!(is_mp4_compatible_vcodec(Some("avc1.640028"), "mkv"));
        assert!(is_mp4_compatible_vcodec(Some("hev1"), "mp4"));
        assert!(is_mp4_compatible_vcodec(Some("hvc1"), "mp4"));
        assert!(is_mp4_compatible_vcodec(Some("mp4v.20.8"), "webm"));
        assert!(!is_mp4_compatible_vcodec(Some("vp09.00.51.08"), "mp4"));
        assert!(!is_mp4_compatible_vcodec(Some("av01.0.05M.08"), "mp4"));
        assert!(!is_mp4_compatible_vcodec(Some("vp8"), "webm"));
        assert!(!is_mp4_compatible_vcodec(Some("theora"), "ogg"));
        assert!(is_mp4_compatible_vcodec(None, "mp4"));
        assert!(is_mp4_compatible_vcodec(None, "m4v"));
        assert!(is_mp4_compatible_vcodec(None, "mov"));
        assert!(!is_mp4_compatible_vcodec(None, "webm"));
        assert!(!is_mp4_compatible_vcodec(None, "mkv"));

        assert!(is_mp4_compatible_acodec(Some("mp4a.40.2"), "webm"));
        assert!(is_mp4_compatible_acodec(Some("AAC"), "webm"));
        assert!(is_mp4_compatible_acodec(Some("mp3"), "webm"));
        assert!(is_mp4_compatible_acodec(Some("ac-3"), "webm"));
        assert!(is_mp4_compatible_acodec(Some("ec-3"), "webm"));
        assert!(is_mp4_compatible_acodec(Some("alac"), "webm"));
        assert!(!is_mp4_compatible_acodec(Some("opus"), "m4a"));
        assert!(!is_mp4_compatible_acodec(Some("vorbis"), "m4a"));
        assert!(!is_mp4_compatible_acodec(Some("flac"), "m4a"));
        assert!(is_mp4_compatible_acodec(None, "m4a"));
        assert!(!is_mp4_compatible_acodec(None, "webm"));
    }

    #[test]
    fn convert_to_mp4_copy_pass_keeps_compatible_hevc_and_aac_streams() {
        let args: Vec<String> = build_mp4_copy_args(
            Path::new("in.mp4"),
            Path::new("out.remuxing.mp4"),
            false,
            Some("hev1.1.6.L93"),
            Some("mp4a.40.2"),
            "mp4",
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        assert!(args.windows(2).any(|w| w == ["-c:v", "copy"]));
        assert!(args.windows(2).any(|w| w == ["-c:a", "copy"]));
        assert!(args.windows(2).any(|w| w == ["-tag:v", "hvc1"]));
        assert!(args.windows(2).any(|w| w == ["-movflags", "+faststart"]));
    }

    #[test]
    fn build_ffmpeg_args_applies_mp4_faststart_and_hvc1_tag() {
        let v = Path::new("v.mp4");
        let a = Path::new("a.m4a");

        let mp4_avc: Vec<String> =
            build_ffmpeg_args(v, a, Path::new("out.remuxing.mp4"), Some("avc1.640028"))
                .into_iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
        assert!(mp4_avc.windows(2).any(|w| w == ["-movflags", "+faststart"]));
        assert!(!mp4_avc.contains(&"-tag:v".to_owned()));

        let mp4_hevc: Vec<String> =
            build_ffmpeg_args(v, a, Path::new("out.remuxing.mp4"), Some("hev1.1.6.L93"))
                .into_iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
        assert!(mp4_hevc.windows(2).any(|w| w == ["-tag:v", "hvc1"]));
        assert!(mp4_hevc.windows(2).any(|w| w == ["-movflags", "+faststart"]));

        let mkv_hevc: Vec<String> =
            build_ffmpeg_args(v, a, Path::new("out.remuxing.mkv"), Some("hev1.1.6.L93"))
                .into_iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
        assert!(!mkv_hevc.contains(&"-tag:v".to_owned()));
        assert!(!mkv_hevc.contains(&"-movflags".to_owned()));
    }

    #[test]
    fn build_mp3_ffmpeg_args_sets_id3v2_3_and_sanitized_title() {
        let with_title: Vec<String> = build_mp3_ffmpeg_args(
            Path::new("in.m4a"),
            Path::new("out.mp3"),
            Some("  Hello\r\nWorld\0!  "),
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        assert!(with_title.windows(2).any(|w| w == ["-id3v2_version", "3"]));
        assert!(
            with_title
                .windows(2)
                .any(|w| w == ["-metadata", "title=HelloWorld!"])
        );

        let blank_title: Vec<String> =
            build_mp3_ffmpeg_args(Path::new("in.m4a"), Path::new("out.mp3"), Some(" \r\n\0 "))
                .into_iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
        assert!(blank_title.windows(2).any(|w| w == ["-id3v2_version", "3"]));
        assert!(!blank_title.contains(&"-metadata".to_owned()));

        let no_title: Vec<String> =
            build_mp3_ffmpeg_args(Path::new("in.m4a"), Path::new("out.mp3"), None)
                .into_iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
        assert!(no_title.windows(2).any(|w| w == ["-id3v2_version", "3"]));
        assert!(!no_title.contains(&"-metadata".to_owned()));
    }
}
