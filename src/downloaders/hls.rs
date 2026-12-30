use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{StatusCode, Url};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::task::JoinSet;

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::downloaders::{DEFAULT_USER_AGENT, DownloadProgress, ProgressCallback};

const MANIFEST_TIMEOUT: Duration = Duration::from_secs(600);
const FETCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const FETCH_READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PLAYLIST_BYTES: usize = 8 * 1024 * 1024;
const MAX_MASTER_DEPTH: usize = 3;
const SEGMENT_CONCURRENCY: usize = 8;
const SEGMENT_WINDOW_AHEAD: usize = 16;
const SEGMENT_MAX_RETRIES: usize = 3;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
const MAX_STDERR_CHARS: usize = 500;
const TS_PACKET_SIZE: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;
const TS_SCAN_LIMIT: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestFormat {
    Hls,
    Dash,
}

#[derive(Debug, Clone)]
pub struct ManifestDownloadRequest {
    pub url: String,
    pub output_path: PathBuf,
    pub headers: HashMap<String, String>,
}

enum ResolvedManifest {
    NativeHlsVod { segment_urls: Vec<String> },
    Ffmpeg { url: String, format: ManifestFormat },
}

struct MasterVariant {
    url: String,
    height: u64,
    bandwidth: u64,
    audio_group: Option<String>,
}

pub fn strip_disguised_ts_prefix(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }

    if bytes[0] == TS_SYNC_BYTE && (bytes.len() <= TS_PACKET_SIZE || bytes[TS_PACKET_SIZE] == TS_SYNC_BYTE)
    {
        return bytes;
    }

    let scan_end = bytes.len().min(TS_SCAN_LIMIT);
    for i in 1..scan_end {
        if bytes[i] != TS_SYNC_BYTE {
            continue;
        }
        let has_second = i + TS_PACKET_SIZE < bytes.len() && bytes[i + TS_PACKET_SIZE] == TS_SYNC_BYTE;
        let has_third =
            i + TS_PACKET_SIZE * 2 < bytes.len() && bytes[i + TS_PACKET_SIZE * 2] == TS_SYNC_BYTE;

        if has_third || (bytes.len() < TS_PACKET_SIZE * 3 && has_second) {
            return &bytes[i..];
        }
    }

    bytes
}

pub fn build_manifest_ffmpeg_args(
    req: &ManifestDownloadRequest,
    format: ManifestFormat,
    temp_output_path: &Path,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-y"),
        OsString::from("-hide_banner"),
        OsString::from("-loglevel"),
        OsString::from("error"),
        OsString::from("-protocol_whitelist"),
        OsString::from("http,https,tcp,tls,crypto"),
        OsString::from("-reconnect"),
        OsString::from("1"),
        OsString::from("-reconnect_streamed"),
        OsString::from("1"),
        OsString::from("-reconnect_on_network_error"),
        OsString::from("1"),
        OsString::from("-reconnect_on_http_error"),
        OsString::from("429,500,502,503,504"),
        OsString::from("-reconnect_delay_max"),
        OsString::from("5"),
        OsString::from("-rw_timeout"),
        OsString::from("30000000"),
    ];

    match format {
        ManifestFormat::Hls => {
            args.push(OsString::from("-allowed_extensions"));
            args.push(OsString::from("ALL"));
            args.push(OsString::from("-allowed_segment_extensions"));
            args.push(OsString::from("ALL"));
            args.push(OsString::from("-extension_picky"));
            args.push(OsString::from("0"));
            args.push(OsString::from("-seg_max_retry"));
            args.push(OsString::from("3"));
        }
        ManifestFormat::Dash => {
            args.push(OsString::from("-allowed_extensions"));
            args.push(OsString::from("ALL"));
        }
    }

    let header_block = format_ffmpeg_headers(&req.headers);
    args.push(OsString::from("-headers"));
    args.push(OsString::from(header_block));

    args.push(OsString::from("-i"));
    args.push(OsString::from(&req.url));
    args.push(OsString::from("-c"));
    args.push(OsString::from("copy"));

    if is_mp4_family(temp_output_path) {
        args.push(OsString::from("-movflags"));
        args.push(OsString::from("+faststart"));
    }

    args.push(temp_output_path.as_os_str().to_os_string());
    args
}

pub async fn download_manifest(
    ffmpeg_path: &str,
    req: ManifestDownloadRequest,
    cancel: CancelToken,
    on_progress: Option<ProgressCallback>,
) -> Result<PathBuf, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled(
            "manifest download canceled before start".into(),
        ));
    }

    let trimmed_url = req.url.trim();
    if !(trimmed_url.starts_with("http://") || trimmed_url.starts_with("https://")) {
        return Err(AppError::BadRequest(
            "manifest URL must use http:// or https://".into(),
        ));
    }

    if let Some(parent) = req.output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await.map_err(|err| {
            AppError::ExternalTool(format!("failed to create output directory: {err}"))
        })?;
    }

    let client = reqwest::Client::builder()
        .connect_timeout(FETCH_CONNECT_TIMEOUT)
        .pool_max_idle_per_host(SEGMENT_CONCURRENCY * 2)
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .map_err(|err| AppError::Internal(format!("failed to build manifest HTTP client: {err}")))?;

    let req_headers = build_reqwest_headers(&req.headers)?;
    let resolved = resolve_manifest(&client, trimmed_url, &req_headers, &cancel).await?;

    let temp_output_path = make_temp_output_path(&req.output_path, "remuxing");
    remove_file_if_exists(&temp_output_path).await;

    match resolved {
        ResolvedManifest::NativeHlsVod { segment_urls } => {
            download_native_hls_vod(
                &client,
                ffmpeg_path,
                &req_headers,
                segment_urls,
                &temp_output_path,
                &req.output_path,
                cancel,
                on_progress,
            )
            .await
        }
        ResolvedManifest::Ffmpeg { url, format } => {
            let ffmpeg_req = ManifestDownloadRequest {
                url,
                output_path: req.output_path.clone(),
                headers: req.headers,
            };
            let args = build_manifest_ffmpeg_args(&ffmpeg_req, format, &temp_output_path);
            run_ffmpeg_and_finalize(ffmpeg_path, &args, &temp_output_path, &req.output_path, cancel)
                .await
        }
    }
}

async fn resolve_manifest(
    client: &reqwest::Client,
    initial_url: &str,
    headers: &HeaderMap,
    cancel: &CancelToken,
) -> Result<ResolvedManifest, AppError> {
    let fallback_format = infer_fallback_format(initial_url);
    let mut current_url = initial_url.to_owned();

    for _depth in 0..=MAX_MASTER_DEPTH {
        let fetched = match fetch_playlist_text(client, &current_url, headers, cancel).await {
            Ok(Some(text)) => text,
            Ok(None) => {
                return Ok(ResolvedManifest::Ffmpeg {
                    url: current_url,
                    format: fallback_format,
                });
            }
            Err(err) => return Err(err),
        };

        let trimmed = fetched.trim_start_matches('\u{feff}').trim_start();
        if trimmed.starts_with("<") || trimmed.contains("<MPD") {
            return Ok(ResolvedManifest::Ffmpeg {
                url: current_url,
                format: ManifestFormat::Dash,
            });
        }
        if !trimmed.starts_with("#EXTM3U") {
            return Ok(ResolvedManifest::Ffmpeg {
                url: current_url,
                format: fallback_format,
            });
        }

        if let Some(master_res) = parse_master_playlist(&current_url, trimmed) {
            match master_res {
                MasterDecision::Follow(next_url) => {
                    current_url = next_url;
                    continue;
                }
                MasterDecision::UseFfmpeg => {
                    return Ok(ResolvedManifest::Ffmpeg {
                        url: current_url,
                        format: ManifestFormat::Hls,
                    });
                }
            }
        }

        if let Some(segment_urls) = parse_media_playlist(&current_url, trimmed) {
            return Ok(ResolvedManifest::NativeHlsVod { segment_urls });
        }

        return Ok(ResolvedManifest::Ffmpeg {
            url: current_url,
            format: ManifestFormat::Hls,
        });
    }

    Ok(ResolvedManifest::Ffmpeg {
        url: current_url,
        format: ManifestFormat::Hls,
    })
}

async fn fetch_playlist_text(
    client: &reqwest::Client,
    url: &str,
    headers: &HeaderMap,
    cancel: &CancelToken,
) -> Result<Option<String>, AppError> {
    let send_fut = client.get(url).headers(headers.clone()).send();
    let resp = match tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::Canceled("manifest fetch canceled".into())),
        res = tokio::time::timeout(FETCH_READ_TIMEOUT, send_fut) => res,
    } {
        Ok(Ok(resp)) => resp,
        Ok(Err(_)) | Err(_) => return Ok(None),
    };

    let status = resp.status();
    if matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::GONE
    ) {
        return Err(AppError::Download(format!(
            "manifest request returned HTTP {status}"
        )));
    }
    if !status.is_success() {
        return Ok(None);
    }

    let mut resp = resp;
    let mut buf = Vec::new();
    loop {
        let chunk_res = tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("manifest fetch canceled".into())),
            res = tokio::time::timeout(FETCH_READ_TIMEOUT, resp.chunk()) => res,
        };
        let chunk = match chunk_res {
            Ok(Ok(Some(c))) => c,
            Ok(Ok(None)) => break,
            Ok(Err(_)) | Err(_) => return Ok(None),
        };
        if buf.len().saturating_add(chunk.len()) > MAX_PLAYLIST_BYTES {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk);
    }

    Ok(String::from_utf8(buf).ok())
}

enum MasterDecision {
    Follow(String),
    UseFfmpeg,
}

fn parse_master_playlist(base_url: &str, text: &str) -> Option<MasterDecision> {
    let base = Url::parse(base_url).ok()?;
    let mut has_external_audio_uri = false;
    let mut variants = Vec::new();
    let mut pending_info: Option<(u64, u64, Option<String>)> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-MEDIA:") {
            let upper = line.to_ascii_uppercase();
            if upper.contains("TYPE=AUDIO") && upper.contains("URI=") {
                has_external_audio_uri = true;
            }
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let bandwidth = parse_numeric_attr(attrs, "BANDWIDTH").unwrap_or(0);
            let height = parse_resolution_height(attrs).unwrap_or(0);
            let audio_group = parse_quoted_attr(attrs, "AUDIO");
            pending_info = Some((height, bandwidth, audio_group));
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some((height, bandwidth, audio_group)) = pending_info.take()
            && let Some(resolved) = resolve_http_url(&base, line)
        {
            variants.push(MasterVariant {
                url: resolved,
                height,
                bandwidth,
                audio_group,
            });
        }
    }

    if variants.is_empty() {
        return None;
    }

    variants.sort_by_key(|a| std::cmp::Reverse((a.height, a.bandwidth)));
    let best = &variants[0];
    if has_external_audio_uri && best.audio_group.is_some() {
        return Some(MasterDecision::UseFfmpeg);
    }

    Some(MasterDecision::Follow(best.url.clone()))
}

fn parse_media_playlist(base_url: &str, text: &str) -> Option<Vec<String>> {
    let base = Url::parse(base_url).ok()?;
    let mut has_endlist = false;
    let mut segments = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "#EXT-X-ENDLIST" {
            has_endlist = true;
            continue;
        }
        if let Some(key_attrs) = line.strip_prefix("#EXT-X-KEY:") {
            if !key_attrs.to_ascii_uppercase().contains("METHOD=NONE") {
                return None;
            }
            continue;
        }
        if line.starts_with("#EXT-X-MAP:") || line.starts_with("#EXT-X-BYTERANGE:") {
            return None;
        }
        if line.starts_with('#') {
            continue;
        }
        let resolved = resolve_http_url(&base, line)?;
        segments.push(resolved);
    }

    if !has_endlist || segments.is_empty() {
        return None;
    }

    Some(segments)
}

#[allow(clippy::too_many_arguments)]
async fn download_native_hls_vod(
    client: &reqwest::Client,
    ffmpeg_path: &str,
    headers: &HeaderMap,
    segment_urls: Vec<String>,
    temp_output_path: &Path,
    final_output_path: &Path,
    cancel: CancelToken,
    on_progress: Option<ProgressCallback>,
) -> Result<PathBuf, AppError> {
    let total_segments = segment_urls.len();
    let ts_path = make_temp_output_path(final_output_path, "segments");
    let ts_path = ts_path.with_extension("ts");
    remove_file_if_exists(&ts_path).await;

    let download_res = fetch_and_concat_segments(
        client,
        headers,
        Arc::new(segment_urls),
        &ts_path,
        &cancel,
        &on_progress,
    )
    .await;

    if let Err(err) = download_res {
        remove_file_if_exists(&ts_path).await;
        return Err(err);
    }

    let mut remux_args = vec![
        OsString::from("-y"),
        OsString::from("-hide_banner"),
        OsString::from("-loglevel"),
        OsString::from("error"),
        OsString::from("-i"),
        ts_path.as_os_str().to_os_string(),
        OsString::from("-c"),
        OsString::from("copy"),
    ];
    if is_mp4_family(temp_output_path) {
        remux_args.push(OsString::from("-movflags"));
        remux_args.push(OsString::from("+faststart"));
    }
    remux_args.push(temp_output_path.as_os_str().to_os_string());

    let remux_res =
        run_ffmpeg_and_finalize(ffmpeg_path, &remux_args, temp_output_path, final_output_path, cancel)
            .await;

    remove_file_if_exists(&ts_path).await;

    if let Ok(ref _path) = remux_res
        && let Some(cb) = on_progress
    {
        let final_size = tokio::fs::metadata(final_output_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        cb(DownloadProgress {
            downloaded_bytes: final_size,
            total_bytes: Some(final_size),
            speed_bps: 0,
        });
    }

    let _ = total_segments;
    remux_res
}

async fn fetch_and_concat_segments(
    client: &reqwest::Client,
    headers: &HeaderMap,
    segment_urls: Arc<Vec<String>>,
    ts_path: &Path,
    cancel: &CancelToken,
    on_progress: &Option<ProgressCallback>,
) -> Result<u64, AppError> {
    let total_segments = segment_urls.len();
    let mut out_file = File::create(ts_path)
        .await
        .map_err(|err| AppError::Download(format!("failed to create HLS temp file: {err}")))?;

    let mut join_set: JoinSet<Result<(usize, Vec<u8>), AppError>> = JoinSet::new();
    let mut ready: std::collections::BTreeMap<usize, Vec<u8>> = std::collections::BTreeMap::new();
    let mut next_to_spawn = 0usize;
    let mut next_to_write = 0usize;
    let mut completed_segments = 0usize;
    let mut written_bytes = 0u64;
    let mut last_emit = Instant::now();
    let mut last_bytes = 0u64;

    while next_to_write < total_segments {
        if cancel.is_canceled() {
            join_set.abort_all();
            while join_set.join_next().await.is_some() {}
            return Err(AppError::Canceled("HLS download canceled".into()));
        }

        while next_to_spawn < total_segments
            && join_set.len() < SEGMENT_CONCURRENCY
            && next_to_spawn < next_to_write + SEGMENT_WINDOW_AHEAD
        {
            let idx = next_to_spawn;
            next_to_spawn += 1;
            let client = client.clone();
            let headers = headers.clone();
            let url = segment_urls[idx].clone();
            let cancel = cancel.clone();
            join_set.spawn(async move {
                let bytes = fetch_segment_with_retry(&client, &headers, &url, &cancel).await?;
                Ok((idx, bytes))
            });
        }

        let joined = tokio::select! {
            _ = cancel.cancelled() => {
                join_set.abort_all();
                while join_set.join_next().await.is_some() {}
                return Err(AppError::Canceled("HLS download canceled".into()));
            }
            next = join_set.join_next() => match next {
                Some(res) => res,
                None => break,
            }
        };

        let (idx, bytes) = match joined {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => {
                join_set.abort_all();
                while join_set.join_next().await.is_some() {}
                return Err(err);
            }
            Err(err) => {
                join_set.abort_all();
                while join_set.join_next().await.is_some() {}
                return Err(AppError::Download(format!("HLS segment task failed: {err}")));
            }
        };

        completed_segments += 1;
        ready.insert(idx, bytes);

        while let Some(seg_bytes) = ready.remove(&next_to_write) {
            let clean = strip_disguised_ts_prefix(&seg_bytes);
            out_file.write_all(clean).await.map_err(|err| {
                AppError::Download(format!("failed to write HLS segment data: {err}"))
            })?;
            written_bytes = written_bytes.saturating_add(clean.len() as u64);
            next_to_write += 1;
        }

        if let Some(cb) = on_progress
            && (last_emit.elapsed() >= PROGRESS_INTERVAL || next_to_write == total_segments)
        {
            let elapsed = last_emit.elapsed().as_secs_f64();
            let delta = written_bytes.saturating_sub(last_bytes);
            let speed_bps = if elapsed > 0.0 {
                (delta as f64 / elapsed) as u64
            } else {
                0
            };
            last_emit = Instant::now();
            last_bytes = written_bytes;
            let estimated_total = if completed_segments > 0 && next_to_write > 0 {
                let scaled = (written_bytes as u128)
                    .saturating_mul(total_segments as u128)
                    / (next_to_write as u128);
                Some(scaled.min(u64::MAX as u128) as u64)
            } else {
                None
            };
            cb(DownloadProgress {
                downloaded_bytes: written_bytes,
                total_bytes: estimated_total,
                speed_bps,
            });
        }
    }

    if next_to_write != total_segments {
        return Err(AppError::Download(format!(
            "HLS download incomplete: wrote {next_to_write}/{total_segments} segments"
        )));
    }

    out_file
        .flush()
        .await
        .map_err(|err| AppError::Download(format!("failed to flush HLS temp file: {err}")))?;
    Ok(written_bytes)
}

async fn fetch_segment_with_retry(
    client: &reqwest::Client,
    headers: &HeaderMap,
    url: &str,
    cancel: &CancelToken,
) -> Result<Vec<u8>, AppError> {
    let mut last_err = String::new();
    for attempt in 0..=SEGMENT_MAX_RETRIES {
        if cancel.is_canceled() {
            return Err(AppError::Canceled("HLS download canceled".into()));
        }
        if attempt > 0 {
            let delay = Duration::from_millis(250 * (1u64 << (attempt - 1)));
            tokio::select! {
                _ = cancel.cancelled() => return Err(AppError::Canceled("HLS download canceled".into())),
                _ = tokio::time::sleep(delay) => {}
            }
        }

        let send_fut = client.get(url).headers(headers.clone()).send();
        let resp = match tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("HLS download canceled".into())),
            res = tokio::time::timeout(FETCH_READ_TIMEOUT, send_fut) => res,
        } {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                last_err = format!("segment request error: {err}");
                continue;
            }
            Err(_) => {
                last_err = "segment request timed out".to_owned();
                continue;
            }
        };

        let status = resp.status();
        if status == StatusCode::REQUEST_TIMEOUT
            || status == StatusCode::TOO_MANY_REQUESTS
            || status.is_server_error()
        {
            last_err = format!("segment HTTP {status}");
            continue;
        }
        if !status.is_success() {
            return Err(AppError::Download(format!(
                "HLS segment returned HTTP {status}"
            )));
        }

        let body_fut = resp.bytes();
        match tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("HLS download canceled".into())),
            res = tokio::time::timeout(FETCH_READ_TIMEOUT, body_fut) => res,
        } {
            Ok(Ok(bytes)) => return Ok(bytes.to_vec()),
            Ok(Err(err)) => last_err = format!("segment body error: {err}"),
            Err(_) => last_err = "segment body timed out".to_owned(),
        }
    }

    Err(AppError::Download(format!(
        "HLS segment failed after {} attempts: {last_err}",
        SEGMENT_MAX_RETRIES + 1
    )))
}

async fn run_ffmpeg_and_finalize(
    ffmpeg_path: &str,
    args: &[OsString],
    temp_output_path: &Path,
    final_output_path: &Path,
    cancel: CancelToken,
) -> Result<PathBuf, AppError> {
    let mut child = match Command::new(ffmpeg_path)
        .args(args)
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
        res = tokio::time::timeout(MANIFEST_TIMEOUT, child.wait()) => match res {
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
            return Err(AppError::Canceled("manifest download canceled".into()));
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
                "ffmpeg manifest download timed out after {}s",
                MANIFEST_TIMEOUT.as_secs()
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
            "failed to finalize manifest output file: {err}"
        )));
    }

    Ok(final_output_path.to_path_buf())
}

fn infer_fallback_format(url: &str) -> ManifestFormat {
    let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    if path.ends_with(".mpd") {
        ManifestFormat::Dash
    } else {
        ManifestFormat::Hls
    }
}

fn resolve_http_url(base: &Url, raw: &str) -> Option<String> {
    let joined = base.join(raw.trim()).ok()?;
    if matches!(joined.scheme(), "http" | "https") {
        Some(joined.to_string())
    } else {
        None
    }
}

fn parse_numeric_attr(attrs: &str, name: &str) -> Option<u64> {
    let target = format!("{name}=");
    for part in attrs.split(',') {
        let trimmed = part.trim();
        if trimmed.len() > target.len()
            && trimmed[..target.len()].eq_ignore_ascii_case(&target)
        {
            return trimmed[target.len()..].trim().parse::<u64>().ok();
        }
    }
    None
}

fn parse_resolution_height(attrs: &str) -> Option<u64> {
    let target = "RESOLUTION=";
    for part in attrs.split(',') {
        let trimmed = part.trim();
        if trimmed.len() > target.len()
            && trimmed[..target.len()].eq_ignore_ascii_case(target)
        {
            let value = trimmed[target.len()..].trim();
            let (_, h) = value.split_once('x').or_else(|| value.split_once('X'))?;
            return h.trim().parse::<u64>().ok();
        }
    }
    None
}

fn parse_quoted_attr(attrs: &str, name: &str) -> Option<String> {
    let target = format!("{name}=");
    let upper = attrs.to_ascii_uppercase();
    let idx = upper.find(&target)?;
    let after = attrs[idx + target.len()..].trim_start();
    let rest = after.strip_prefix('"')?;
    let end = rest.find('"')?;
    let val = rest[..end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_owned())
    }
}

fn build_reqwest_headers(raw: &HashMap<String, String>) -> Result<HeaderMap, AppError> {
    let mut map = HeaderMap::new();
    for (k, v) in raw {
        let clean_k = strip_crlf(k).trim().to_owned();
        if clean_k.is_empty() {
            continue;
        }
        let clean_v = strip_crlf(v);
        let name = HeaderName::from_bytes(clean_k.as_bytes())
            .map_err(|err| AppError::BadRequest(format!("invalid header name '{clean_k}': {err}")))?;
        let value = HeaderValue::from_str(&clean_v).map_err(|err| {
            AppError::BadRequest(format!("invalid header value for '{clean_k}': {err}"))
        })?;
        map.insert(name, value);
    }
    if !map.contains_key(USER_AGENT) {
        map.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
    }
    Ok(map)
}

fn format_ffmpeg_headers(headers: &HashMap<String, String>) -> String {
    let mut has_user_agent = false;
    let mut entries: Vec<(String, String)> = headers
        .iter()
        .filter_map(|(k, v)| {
            let clean_k = strip_crlf(k).trim().to_owned();
            if clean_k.is_empty() {
                return None;
            }
            if clean_k.eq_ignore_ascii_case("user-agent") {
                has_user_agent = true;
            }
            let clean_v = strip_crlf(v);
            Some((clean_k, clean_v))
        })
        .collect();

    if !has_user_agent {
        entries.push(("User-Agent".to_owned(), DEFAULT_USER_AGENT.to_owned()));
    }

    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = String::new();
    for (k, v) in entries {
        out.push_str(&k);
        out.push_str(": ");
        out.push_str(&v);
        out.push_str("\r\n");
    }
    out
}

fn is_mp4_family(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4" | "m4v" | "mov"
            )
        })
}

fn strip_crlf(input: &str) -> String {
    input
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n'))
        .collect()
}

fn make_temp_output_path(output_path: &Path, tag: &str) -> PathBuf {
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
    filename.push(format!(".{tag}."));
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
