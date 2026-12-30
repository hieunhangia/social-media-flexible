use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{StatusCode, Url};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin};
use tokio::task::{JoinHandle, JoinSet};

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::downloaders::remux::{RemuxRequest, remux_lossless};
use crate::downloaders::{
    DEFAULT_USER_AGENT, DownloadProgress, ProgressCallback, build_tuned_http_client, safe_url_host,
};

pub type PhaseCallback = Arc<dyn Fn() + Send + Sync>;

const MANIFEST_TIMEOUT: Duration = Duration::from_secs(600);
const PIPE_FINALIZE_TIMEOUT: Duration = Duration::from_secs(120);
const BROKEN_PIPE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const FETCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const FETCH_READ_TIMEOUT: Duration = Duration::from_secs(30);
const SEGMENT_BODY_MAX_DURATION: Duration = Duration::from_secs(300);
const MAX_PLAYLIST_BYTES: usize = 8 * 1024 * 1024;
const MAX_PREALLOC_SEGMENT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MASTER_DEPTH: usize = 3;
const SEGMENT_CONCURRENCY: usize = 12;
const SPLIT_VIDEO_CONCURRENCY: usize = 8;
const SPLIT_AUDIO_CONCURRENCY: usize = 4;
const SEGMENT_WINDOW_AHEAD: usize = 48;
const MAX_READY_BYTES: usize = 96 * 1024 * 1024;
const SPLIT_MAX_READY_BYTES: usize = 48 * 1024 * 1024;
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
    NativeHlsVod {
        segment_urls: Vec<String>,
    },
    NativeHlsVodSplit {
        video_segments: Vec<String>,
        audio_segments: Vec<String>,
    },
    Ffmpeg {
        url: String,
        format: ManifestFormat,
    },
}

struct MasterVariant {
    url: String,
    height: u64,
    bandwidth: u64,
    audio_group: Option<String>,
}

struct AudioTrackOption {
    url: String,
    is_default: bool,
    autoselect: bool,
}

impl AudioTrackOption {
    fn rank(&self) -> u8 {
        if self.is_default {
            2
        } else if self.autoselect {
            1
        } else {
            0
        }
    }
}

pub fn build_hls_client() -> Result<reqwest::Client, AppError> {
    build_tuned_http_client(FETCH_CONNECT_TIMEOUT, FETCH_READ_TIMEOUT, 32, false)
}

pub fn build_hls_http1_client() -> Result<reqwest::Client, AppError> {
    build_tuned_http_client(FETCH_CONNECT_TIMEOUT, FETCH_READ_TIMEOUT, 32, true)
}

pub fn strip_disguised_ts_prefix(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }

    if bytes[0] == TS_SYNC_BYTE
        && (bytes.len() <= TS_PACKET_SIZE || bytes[TS_PACKET_SIZE] == TS_SYNC_BYTE)
    {
        return bytes;
    }

    let scan_end = bytes.len().min(TS_SCAN_LIMIT);
    for i in 1..scan_end {
        if bytes[i] != TS_SYNC_BYTE {
            continue;
        }
        let has_second =
            i + TS_PACKET_SIZE < bytes.len() && bytes[i + TS_PACKET_SIZE] == TS_SYNC_BYTE;
        let has_third =
            i + TS_PACKET_SIZE * 2 < bytes.len() && bytes[i + TS_PACKET_SIZE * 2] == TS_SYNC_BYTE;

        if has_third || (bytes.len() < TS_PACKET_SIZE * 3 && has_second) {
            return &bytes[i..];
        }
    }

    bytes
}

pub fn build_pipe_ffmpeg_args(temp_output_path: &Path) -> Vec<OsString> {
    vec![
        OsString::from("-y"),
        OsString::from("-hide_banner"),
        OsString::from("-loglevel"),
        OsString::from("error"),
        OsString::from("-f"),
        OsString::from("mpegts"),
        OsString::from("-fflags"),
        OsString::from("+genpts"),
        OsString::from("-i"),
        OsString::from("pipe:0"),
        OsString::from("-c"),
        OsString::from("copy"),
        temp_output_path.as_os_str().to_os_string(),
    ]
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
    args.push(temp_output_path.as_os_str().to_os_string());
    args
}

pub async fn download_manifest(
    ffmpeg_path: &str,
    req: ManifestDownloadRequest,
    cancel: CancelToken,
    on_progress: Option<ProgressCallback>,
) -> Result<PathBuf, AppError> {
    let client = build_hls_client()?;
    download_manifest_with_client(&client, ffmpeg_path, req, cancel, on_progress, None).await
}

pub async fn download_manifest_with_client(
    client: &reqwest::Client,
    ffmpeg_path: &str,
    req: ManifestDownloadRequest,
    cancel: CancelToken,
    on_progress: Option<ProgressCallback>,
    on_remux_start: Option<PhaseCallback>,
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

    let req_headers = build_reqwest_headers(&req.headers)?;
    let resolved = resolve_manifest(client, trimmed_url, &req_headers, &cancel).await?;

    let temp_output_path = make_temp_output_path(&req.output_path, "remuxing");
    remove_file_if_exists(&temp_output_path).await;

    match resolved {
        ResolvedManifest::NativeHlsVod { segment_urls } => {
            download_native_hls_vod(
                client,
                ffmpeg_path,
                &req_headers,
                segment_urls,
                &temp_output_path,
                &req.output_path,
                cancel,
                on_progress,
                on_remux_start,
            )
            .await
        }
        ResolvedManifest::NativeHlsVodSplit {
            video_segments,
            audio_segments,
        } => {
            download_native_hls_vod_split(
                client,
                ffmpeg_path,
                &req_headers,
                video_segments,
                audio_segments,
                &req.output_path,
                cancel,
                on_progress,
                on_remux_start,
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
            run_ffmpeg_and_finalize(
                ffmpeg_path,
                &args,
                &temp_output_path,
                &req.output_path,
                cancel,
            )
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
        if trimmed.starts_with('<') || trimmed.contains("<MPD") {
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
                MasterDecision::FollowWithAudio {
                    video_url,
                    audio_url,
                } => {
                    let (video_text, audio_text) = tokio::try_join!(
                        fetch_playlist_text(client, &video_url, headers, cancel),
                        fetch_playlist_text(client, &audio_url, headers, cancel),
                    )?;
                    if let (Some(v_text), Some(a_text)) = (video_text, audio_text) {
                        let v_trimmed = v_text.trim_start_matches('\u{feff}').trim_start();
                        let a_trimmed = a_text.trim_start_matches('\u{feff}').trim_start();
                        if let (Some(video_segments), Some(audio_segments)) = (
                            parse_media_playlist(&video_url, v_trimmed),
                            parse_media_playlist(&audio_url, a_trimmed),
                        ) {
                            return Ok(ResolvedManifest::NativeHlsVodSplit {
                                video_segments,
                                audio_segments,
                            });
                        }
                    }
                    return Ok(ResolvedManifest::Ffmpeg {
                        url: current_url,
                        format: ManifestFormat::Hls,
                    });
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
    FollowWithAudio {
        video_url: String,
        audio_url: String,
    },
    UseFfmpeg,
}

fn parse_master_playlist(base_url: &str, text: &str) -> Option<MasterDecision> {
    let base = Url::parse(base_url).ok()?;
    let mut has_external_audio_uri = false;
    let mut audio_groups: HashMap<String, AudioTrackOption> = HashMap::new();
    let mut variants = Vec::new();
    let mut pending_info: Option<(u64, u64, Option<String>)> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-MEDIA:") {
            let media_type = parse_unquoted_or_quoted_attr(attrs, "TYPE");
            if media_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("AUDIO"))
                && let Some(uri) = parse_quoted_attr(attrs, "URI")
            {
                has_external_audio_uri = true;
                if let (Some(group_id), Some(resolved)) = (
                    parse_quoted_attr(attrs, "GROUP-ID"),
                    resolve_http_url(&base, &uri),
                ) {
                    let is_default = parse_unquoted_or_quoted_attr(attrs, "DEFAULT")
                        .is_some_and(|v| v.eq_ignore_ascii_case("YES"));
                    let autoselect = parse_unquoted_or_quoted_attr(attrs, "AUTOSELECT")
                        .is_some_and(|v| v.eq_ignore_ascii_case("YES"));
                    let option = AudioTrackOption {
                        url: resolved,
                        is_default,
                        autoselect,
                    };
                    let replace = audio_groups
                        .get(&group_id)
                        .is_none_or(|existing| option.rank() > existing.rank());
                    if replace {
                        audio_groups.insert(group_id, option);
                    }
                }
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
    if let Some(group_id) = best.audio_group.as_deref()
        && let Some(audio) = audio_groups.get(group_id)
    {
        return Some(MasterDecision::FollowWithAudio {
            video_url: best.url.clone(),
            audio_url: audio.url.clone(),
        });
    }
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

enum SegmentSink {
    Pipe {
        child: Child,
        stdin: ChildStdin,
        stderr_task: Option<JoinHandle<Vec<u8>>>,
    },
    File {
        file: File,
        path: PathBuf,
    },
}

impl SegmentSink {
    async fn init(
        first_chunk: &[u8],
        ffmpeg_path: &str,
        temp_output_path: &Path,
        final_output_path: &Path,
    ) -> Result<Self, AppError> {
        if first_chunk.first() == Some(&TS_SYNC_BYTE) {
            let args = build_pipe_ffmpeg_args(temp_output_path);
            let mut child = match crate::tools::new_background_command(ffmpeg_path)
                .args(&args)
                .stdin(Stdio::piped())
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

            let Some(stdin) = child.stdin.take() else {
                let _ = child.kill().await;
                let _ = child.wait().await;
                remove_file_if_exists(temp_output_path).await;
                return Err(AppError::ExternalTool(
                    "failed to open ffmpeg stdin pipe".into(),
                ));
            };

            let stderr_task = child.stderr.take().map(|mut stderr| {
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let _ = stderr.read_to_end(&mut buf).await;
                    buf
                })
            });

            Ok(Self::Pipe {
                child,
                stdin,
                stderr_task,
            })
        } else {
            let fallback_path = make_temp_output_path(final_output_path, "segments")
                .with_extension("bin");
            remove_file_if_exists(&fallback_path).await;
            let file = File::create(&fallback_path).await.map_err(|err| {
                AppError::Download(format!("failed to create HLS temp file: {err}"))
            })?;
            Ok(Self::File {
                file,
                path: fallback_path,
            })
        }
    }

    async fn abort_and_cleanup(self, temp_output_path: &Path) {
        match self {
            Self::Pipe {
                mut child,
                stdin,
                stderr_task,
            } => {
                drop(stdin);
                let _ = child.kill().await;
                let _ = child.wait().await;
                if let Some(task) = stderr_task {
                    task.abort();
                    let _ = task.await;
                }
                remove_file_if_exists(temp_output_path).await;
            }
            Self::File { file, path } => {
                drop(file);
                remove_file_if_exists(&path).await;
                remove_file_if_exists(temp_output_path).await;
            }
        }
    }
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
    on_remux_start: Option<PhaseCallback>,
) -> Result<PathBuf, AppError> {
    let total_segments = segment_urls.len();
    let urls = Arc::new(segment_urls);
    let http1_fallback: Arc<OnceLock<reqwest::Client>> = Arc::new(OnceLock::new());
    let live_bytes = Arc::new(AtomicU64::new(0));
    let completed_bytes = Arc::new(AtomicU64::new(0));
    let completed_segs = Arc::new(AtomicU64::new(0));
    let mut join_set: JoinSet<Result<(usize, Vec<u8>), AppError>> = JoinSet::new();
    let mut ready: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let mut ready_bytes: usize = 0;
    let mut next_to_spawn = 0usize;
    let mut next_to_write = 0usize;
    let mut written_bytes = 0u64;
    let mut sink: Option<SegmentSink> = None;

    let mut progress_task = on_progress.as_ref().map(|cb| {
        let cb = Arc::clone(cb);
        let live_bytes = Arc::clone(&live_bytes);
        let completed_bytes = Arc::clone(&completed_bytes);
        let completed_segs = Arc::clone(&completed_segs);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last_emit = Instant::now();
            let mut last_bytes = 0u64;
            loop {
                ticker.tick().await;
                let now = Instant::now();
                let dl = live_bytes.load(Ordering::Relaxed);
                let elapsed = now.duration_since(last_emit).as_secs_f64();
                let delta = dl.saturating_sub(last_bytes);
                let speed_bps = if elapsed > 0.0 {
                    (delta as f64 / elapsed) as u64
                } else {
                    0
                };
                last_emit = now;
                last_bytes = dl;
                let done_segs = completed_segs.load(Ordering::Relaxed);
                let est_total = if done_segs > 0 {
                    let done_bytes = completed_bytes.load(Ordering::Relaxed);
                    let scaled = (done_bytes as u128).saturating_mul(total_segments as u128)
                        / (done_segs as u128);
                    Some((scaled.min(u64::MAX as u128) as u64).max(dl))
                } else {
                    None
                };
                cb(DownloadProgress {
                    downloaded_bytes: dl,
                    total_bytes: est_total,
                    speed_bps,
                });
            }
        })
    });

    while next_to_write < total_segments {
        if cancel.is_canceled() {
            abort_progress_task(&mut progress_task).await;
            abort_join_set(&mut join_set).await;
            if let Some(s) = sink.take() {
                s.abort_and_cleanup(temp_output_path).await;
            }
            return Err(AppError::Canceled("HLS download canceled".into()));
        }

        while next_to_spawn < total_segments
            && join_set.len() < SEGMENT_CONCURRENCY
            && next_to_spawn < next_to_write + SEGMENT_WINDOW_AHEAD
            && (ready_bytes < MAX_READY_BYTES || next_to_spawn == next_to_write)
        {
            let idx = next_to_spawn;
            next_to_spawn += 1;
            let client = client.clone();
            let http1_fallback = Arc::clone(&http1_fallback);
            let headers = headers.clone();
            let url = urls[idx].clone();
            let cancel = cancel.clone();
            let live_bytes = Arc::clone(&live_bytes);
            join_set.spawn(async move {
                let bytes = fetch_segment_with_retry(
                    &client,
                    &http1_fallback,
                    &headers,
                    &url,
                    &cancel,
                    Some(&live_bytes),
                )
                .await?;
                Ok((idx, bytes))
            });
        }

        let joined = tokio::select! {
            _ = cancel.cancelled() => {
                abort_progress_task(&mut progress_task).await;
                abort_join_set(&mut join_set).await;
                if let Some(s) = sink.take() {
                    s.abort_and_cleanup(temp_output_path).await;
                }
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
                abort_progress_task(&mut progress_task).await;
                abort_join_set(&mut join_set).await;
                if let Some(s) = sink.take() {
                    s.abort_and_cleanup(temp_output_path).await;
                }
                return Err(err);
            }
            Err(err) => {
                abort_progress_task(&mut progress_task).await;
                abort_join_set(&mut join_set).await;
                if let Some(s) = sink.take() {
                    s.abort_and_cleanup(temp_output_path).await;
                }
                return Err(AppError::Download(format!("HLS segment task failed: {err}")));
            }
        };

        completed_segs.fetch_add(1, Ordering::Relaxed);
        completed_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        ready_bytes = ready_bytes.saturating_add(bytes.len());
        ready.insert(idx, bytes);

        while let Some(seg_bytes) = ready.remove(&next_to_write) {
            ready_bytes = ready_bytes.saturating_sub(seg_bytes.len());
            let clean = strip_disguised_ts_prefix(&seg_bytes);

            if sink.is_none() {
                match SegmentSink::init(clean, ffmpeg_path, temp_output_path, final_output_path)
                    .await
                {
                    Ok(created) => sink = Some(created),
                    Err(err) => {
                        abort_progress_task(&mut progress_task).await;
                        abort_join_set(&mut join_set).await;
                        return Err(err);
                    }
                }
            }

            let write_res = match sink.as_mut() {
                Some(SegmentSink::Pipe { stdin, .. }) => {
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            abort_progress_task(&mut progress_task).await;
                            abort_join_set(&mut join_set).await;
                            if let Some(s) = sink.take() {
                                s.abort_and_cleanup(temp_output_path).await;
                            }
                            return Err(AppError::Canceled("HLS download canceled".into()));
                        }
                        res = stdin.write_all(clean) => res,
                    }
                }
                Some(SegmentSink::File { file, .. }) => file.write_all(clean).await,
                None => unreachable!("sink initialized above"),
            };

            if let Err(write_err) = write_res {
                abort_progress_task(&mut progress_task).await;
                abort_join_set(&mut join_set).await;
                if let Some(s) = sink.take() {
                    return match s {
                        SegmentSink::Pipe {
                            mut child,
                            stdin,
                            stderr_task,
                        } => {
                            drop(stdin);
                            let _ = tokio::time::timeout(BROKEN_PIPE_WAIT_TIMEOUT, child.wait())
                                .await;
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            let stderr_bytes = match stderr_task {
                                Some(task) => task.await.unwrap_or_default(),
                                None => Vec::new(),
                            };
                            remove_file_if_exists(temp_output_path).await;
                            let excerpt = trim_stderr(&stderr_bytes);
                            let detail = if excerpt.is_empty() {
                                format!("ffmpeg pipe write failed: {write_err}")
                            } else {
                                format!("ffmpeg pipe failed: {excerpt}")
                            };
                            Err(AppError::ExternalTool(detail))
                        }
                        SegmentSink::File { file, path } => {
                            drop(file);
                            remove_file_if_exists(&path).await;
                            remove_file_if_exists(temp_output_path).await;
                            Err(AppError::Download(format!(
                                "failed to write HLS segment data: {write_err}"
                            )))
                        }
                    };
                }
            }

            written_bytes = written_bytes.saturating_add(clean.len() as u64);
            next_to_write += 1;
        }
    }

    abort_progress_task(&mut progress_task).await;

    if next_to_write != total_segments {
        abort_join_set(&mut join_set).await;
        if let Some(s) = sink.take() {
            s.abort_and_cleanup(temp_output_path).await;
        }
        return Err(AppError::Download(format!(
            "HLS download incomplete: wrote {next_to_write}/{total_segments} segments"
        )));
    }

    let Some(active_sink) = sink.take() else {
        return Err(AppError::Download("HLS playlist had no segment data".into()));
    };

    if let Some(cb) = on_remux_start {
        cb();
    }

    match active_sink {
        SegmentSink::Pipe {
            mut child,
            mut stdin,
            stderr_task,
        } => {
            if let Err(err) = stdin.flush().await {
                tracing::debug!("ffmpeg stdin flush error before EOF: {err}");
            }
            drop(stdin);

            let outcome = tokio::select! {
                _ = cancel.cancelled() => WaitOutcome::Canceled,
                res = tokio::time::timeout(PIPE_FINALIZE_TIMEOUT, child.wait()) => match res {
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
                    return Err(AppError::Canceled("HLS remux canceled".into()));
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
                        "ffmpeg pipe finalization timed out after {}s",
                        PIPE_FINALIZE_TIMEOUT.as_secs()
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

            finalize_output_file(temp_output_path, final_output_path).await?;
        }
        SegmentSink::File { mut file, path } => {
            if let Err(err) = file.flush().await {
                drop(file);
                remove_file_if_exists(&path).await;
                return Err(AppError::Download(format!(
                    "failed to flush HLS temp file: {err}"
                )));
            }
            drop(file);

            let remux_args = vec![
                OsString::from("-y"),
                OsString::from("-hide_banner"),
                OsString::from("-loglevel"),
                OsString::from("error"),
                OsString::from("-i"),
                path.as_os_str().to_os_string(),
                OsString::from("-c"),
                OsString::from("copy"),
                temp_output_path.as_os_str().to_os_string(),
            ];
            let remux_res = run_ffmpeg_and_finalize(
                ffmpeg_path,
                &remux_args,
                temp_output_path,
                final_output_path,
                cancel,
            )
            .await;
            remove_file_if_exists(&path).await;
            remux_res?;
        }
    }

    if let Some(cb) = on_progress {
        let final_size = tokio::fs::metadata(final_output_path)
            .await
            .map(|m| m.len())
            .unwrap_or(written_bytes);
        cb(DownloadProgress {
            downloaded_bytes: final_size,
            total_bytes: Some(final_size),
            speed_bps: 0,
        });
    }

    Ok(final_output_path.to_path_buf())
}

#[derive(Default)]
struct SplitTrackState {
    downloaded: AtomicU64,
    estimated_total: AtomicU64,
}

#[allow(clippy::too_many_arguments)]
async fn download_native_hls_vod_split(
    client: &reqwest::Client,
    ffmpeg_path: &str,
    headers: &HeaderMap,
    video_segments: Vec<String>,
    audio_segments: Vec<String>,
    final_output_path: &Path,
    cancel: CancelToken,
    on_progress: Option<ProgressCallback>,
    on_remux_start: Option<PhaseCallback>,
) -> Result<PathBuf, AppError> {
    let video_temp = make_temp_output_path(final_output_path, "hls_v").with_extension("raw");
    let audio_temp = make_temp_output_path(final_output_path, "hls_a").with_extension("raw");
    remove_file_if_exists(&video_temp).await;
    remove_file_if_exists(&audio_temp).await;

    let v_state = Arc::new(SplitTrackState::default());
    let a_state = Arc::new(SplitTrackState::default());
    let http1_fallback: Arc<OnceLock<reqwest::Client>> = Arc::new(OnceLock::new());

    let progress_task = on_progress.as_ref().map(|cb| {
        let cb = Arc::clone(cb);
        let v_state = Arc::clone(&v_state);
        let a_state = Arc::clone(&a_state);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last_time = Instant::now();
            let mut last_bytes = 0u64;
            loop {
                ticker.tick().await;
                let now = Instant::now();
                let v_dl = v_state.downloaded.load(Ordering::Relaxed);
                let a_dl = a_state.downloaded.load(Ordering::Relaxed);
                let v_tot = v_state.estimated_total.load(Ordering::Relaxed);
                let a_tot = a_state.estimated_total.load(Ordering::Relaxed);
                let total_dl = v_dl.saturating_add(a_dl);
                let est_total = if v_tot > 0 && a_tot > 0 {
                    Some(v_tot.saturating_add(a_tot))
                } else {
                    None
                };
                let elapsed = now.duration_since(last_time).as_secs_f64();
                let delta = total_dl.saturating_sub(last_bytes);
                let speed_bps = if elapsed > 0.0 {
                    (delta as f64 / elapsed) as u64
                } else {
                    0
                };
                last_time = now;
                last_bytes = total_dl;
                cb(DownloadProgress {
                    downloaded_bytes: total_dl,
                    total_bytes: est_total,
                    speed_bps,
                });
            }
        })
    });

    let dl_res = tokio::try_join!(
        fetch_segments_to_file(
            client,
            Arc::clone(&http1_fallback),
            headers,
            Arc::new(video_segments),
            &video_temp,
            SPLIT_VIDEO_CONCURRENCY,
            &cancel,
            Arc::clone(&v_state),
        ),
        fetch_segments_to_file(
            client,
            Arc::clone(&http1_fallback),
            headers,
            Arc::new(audio_segments),
            &audio_temp,
            SPLIT_AUDIO_CONCURRENCY,
            &cancel,
            Arc::clone(&a_state),
        ),
    );

    if let Some(task) = progress_task {
        task.abort();
        let _ = task.await;
    }

    if let Err(err) = dl_res {
        remove_file_if_exists(&video_temp).await;
        remove_file_if_exists(&audio_temp).await;
        return Err(err);
    }

    if cancel.is_canceled() {
        remove_file_if_exists(&video_temp).await;
        remove_file_if_exists(&audio_temp).await;
        return Err(AppError::Canceled("HLS download canceled".into()));
    }

    if let Some(cb) = on_remux_start {
        cb();
    }

    let remux_res = remux_lossless(
        ffmpeg_path,
        RemuxRequest {
            video_path: video_temp.clone(),
            audio_path: audio_temp.clone(),
            output_path: final_output_path.to_path_buf(),
            delete_inputs: true,
        },
        cancel,
    )
    .await;

    if let Err(err) = remux_res {
        remove_file_if_exists(&video_temp).await;
        remove_file_if_exists(&audio_temp).await;
        return Err(err);
    }

    if let Some(cb) = on_progress {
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

    remux_res
}

#[allow(clippy::too_many_arguments)]
async fn fetch_segments_to_file(
    client: &reqwest::Client,
    http1_fallback: Arc<OnceLock<reqwest::Client>>,
    headers: &HeaderMap,
    segment_urls: Arc<Vec<String>>,
    dest_path: &Path,
    concurrency: usize,
    cancel: &CancelToken,
    state: Arc<SplitTrackState>,
) -> Result<u64, AppError> {
    let total_segments = segment_urls.len();
    let mut out_file = File::create(dest_path)
        .await
        .map_err(|err| AppError::Download(format!("failed to create HLS temp file: {err}")))?;

    let mut join_set: JoinSet<Result<(usize, Vec<u8>), AppError>> = JoinSet::new();
    let mut ready: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let mut ready_bytes: usize = 0;
    let mut next_to_spawn = 0usize;
    let mut next_to_write = 0usize;
    let mut written_bytes = 0u64;

    while next_to_write < total_segments {
        if cancel.is_canceled() {
            abort_join_set(&mut join_set).await;
            return Err(AppError::Canceled("HLS download canceled".into()));
        }

        while next_to_spawn < total_segments
            && join_set.len() < concurrency
            && next_to_spawn < next_to_write + SEGMENT_WINDOW_AHEAD
            && (ready_bytes < SPLIT_MAX_READY_BYTES || next_to_spawn == next_to_write)
        {
            let idx = next_to_spawn;
            next_to_spawn += 1;
            let client = client.clone();
            let http1_fallback = Arc::clone(&http1_fallback);
            let headers = headers.clone();
            let url = segment_urls[idx].clone();
            let cancel = cancel.clone();
            let live_counter = Arc::clone(&state);
            join_set.spawn(async move {
                let bytes = fetch_segment_with_retry(
                    &client,
                    &http1_fallback,
                    &headers,
                    &url,
                    &cancel,
                    Some(&live_counter.downloaded),
                )
                .await?;
                Ok((idx, bytes))
            });
        }

        let joined = tokio::select! {
            _ = cancel.cancelled() => {
                abort_join_set(&mut join_set).await;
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
                abort_join_set(&mut join_set).await;
                return Err(err);
            }
            Err(err) => {
                abort_join_set(&mut join_set).await;
                return Err(AppError::Download(format!("HLS segment task failed: {err}")));
            }
        };

        ready_bytes = ready_bytes.saturating_add(bytes.len());
        ready.insert(idx, bytes);

        while let Some(seg_bytes) = ready.remove(&next_to_write) {
            ready_bytes = ready_bytes.saturating_sub(seg_bytes.len());
            let clean = strip_disguised_ts_prefix(&seg_bytes);
            out_file.write_all(clean).await.map_err(|err| {
                AppError::Download(format!("failed to write HLS segment data: {err}"))
            })?;
            written_bytes = written_bytes.saturating_add(clean.len() as u64);
            next_to_write += 1;

            let est = (written_bytes as u128).saturating_mul(total_segments as u128)
                / (next_to_write as u128);
            state
                .estimated_total
                .store(est.min(u64::MAX as u128) as u64, Ordering::Relaxed);
        }
    }

    if next_to_write != total_segments {
        abort_join_set(&mut join_set).await;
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

async fn abort_join_set<T: 'static>(join_set: &mut JoinSet<T>) {
    join_set.abort_all();
    while join_set.join_next().await.is_some() {}
}

async fn abort_progress_task<T>(task_opt: &mut Option<JoinHandle<T>>) {
    if let Some(task) = task_opt.take() {
        task.abort();
        let _ = task.await;
    }
}

fn subtract_atomic(counter: &AtomicU64, amount: u64) {
    if amount == 0 {
        return;
    }
    let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
        Some(cur.saturating_sub(amount))
    });
}

async fn fetch_segment_with_retry(
    client: &reqwest::Client,
    http1_fallback: &OnceLock<reqwest::Client>,
    headers: &HeaderMap,
    url: &str,
    cancel: &CancelToken,
    live_bytes: Option<&AtomicU64>,
) -> Result<Vec<u8>, AppError> {
    let mut last_err = String::new();
    let mut use_http1_fallback = false;
    let host = safe_url_host(url);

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

        let active_client = if use_http1_fallback {
            http1_fallback.get_or_init(|| {
                build_hls_http1_client().unwrap_or_else(|_| client.clone())
            })
        } else {
            client
        };

        let send_fut = active_client.get(url).headers(headers.clone()).send();
        let resp = match tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("HLS download canceled".into())),
            res = tokio::time::timeout(FETCH_READ_TIMEOUT, send_fut) => res,
        } {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                last_err = format!("segment request error: {err}");
                tracing::warn!(
                    host,
                    attempt = attempt + 1,
                    http1_fallback = use_http1_fallback,
                    "HLS segment request error: {err}"
                );
                continue;
            }
            Err(_) => {
                last_err = "segment request timed out".to_owned();
                use_http1_fallback = true;
                tracing::warn!(
                    host,
                    attempt = attempt + 1,
                    "HLS segment request timed out; switching retries to HTTP/1.1"
                );
                continue;
            }
        };

        let status = resp.status();
        let version = resp.version();
        if status == StatusCode::REQUEST_TIMEOUT
            || status == StatusCode::TOO_MANY_REQUESTS
            || status.is_server_error()
        {
            last_err = format!("segment HTTP {status}");
            tracing::warn!(
                host,
                attempt = attempt + 1,
                ?version,
                %status,
                "HLS segment returned retryable HTTP status"
            );
            continue;
        }
        if !status.is_success() {
            return Err(AppError::Download(format!(
                "HLS segment returned HTTP {status}"
            )));
        }

        let expected_len = resp.content_length();
        let initial_cap = expected_len
            .unwrap_or(0)
            .min(MAX_PREALLOC_SEGMENT_BYTES) as usize;
        let mut buf = Vec::with_capacity(initial_cap);
        let mut attempt_bytes = 0u64;
        let body_deadline = Instant::now() + SEGMENT_BODY_MAX_DURATION;
        let mut resp = resp;

        let body_err: Option<String> = loop {
            let now = Instant::now();
            if now >= body_deadline {
                break Some("segment body exceeded max duration".to_owned());
            }
            let chunk_timeout = FETCH_READ_TIMEOUT.min(body_deadline.saturating_duration_since(now));
            let chunk_res = tokio::select! {
                _ = cancel.cancelled() => {
                    if let Some(counter) = live_bytes {
                        subtract_atomic(counter, attempt_bytes);
                    }
                    return Err(AppError::Canceled("HLS download canceled".into()));
                }
                res = tokio::time::timeout(chunk_timeout, resp.chunk()) => res,
            };

            match chunk_res {
                Ok(Ok(Some(chunk))) => {
                    let chunk_len = chunk.len() as u64;
                    buf.extend_from_slice(&chunk);
                    attempt_bytes = attempt_bytes.saturating_add(chunk_len);
                    if let Some(counter) = live_bytes {
                        counter.fetch_add(chunk_len, Ordering::Relaxed);
                    }
                }
                Ok(Ok(None)) => {
                    if let Some(expected) = expected_len
                        && attempt_bytes != expected
                    {
                        break Some(format!(
                            "segment body truncated: expected {expected} bytes, got {attempt_bytes}"
                        ));
                    }
                    break None;
                }
                Ok(Err(err)) => break Some(format!("segment body error: {err}")),
                Err(_) => break Some("segment body timed out".to_owned()),
            }
        };

        if let Some(err_msg) = body_err {
            if let Some(counter) = live_bytes {
                subtract_atomic(counter, attempt_bytes);
            }
            // Escape stalled/flaky HTTP/2 connections via dedicated HTTP/1.1 client
            // (RFC 9113 forbids sending Connection: close on HTTP/2).
            use_http1_fallback = true;
            tracing::warn!(
                host,
                attempt = attempt + 1,
                ?version,
                received_bytes = attempt_bytes,
                expected_bytes = ?expected_len,
                "{err_msg}; retrying with HTTP/1.1 fallback"
            );
            last_err = err_msg;
            continue;
        }

        return Ok(buf);
    }

    Err(AppError::Download(format!(
        "HLS segment failed after {} attempts: {last_err}",
        SEGMENT_MAX_RETRIES + 1
    )))
}

enum WaitOutcome {
    Canceled,
    TimedOut,
    Finished(std::io::Result<std::process::ExitStatus>),
}

async fn run_ffmpeg_and_finalize(
    ffmpeg_path: &str,
    args: &[OsString],
    temp_output_path: &Path,
    final_output_path: &Path,
    cancel: CancelToken,
) -> Result<PathBuf, AppError> {
    let mut child = match crate::tools::new_background_command(ffmpeg_path)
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

    finalize_output_file(temp_output_path, final_output_path).await?;
    Ok(final_output_path.to_path_buf())
}

async fn finalize_output_file(
    temp_output_path: &Path,
    final_output_path: &Path,
) -> Result<(), AppError> {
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

    Ok(())
}

fn infer_fallback_format(url: &str) -> ManifestFormat {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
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

fn parse_unquoted_or_quoted_attr(attrs: &str, name: &str) -> Option<String> {
    let target = format!("{name}=");
    for part in split_m3u8_attrs(attrs) {
        let trimmed = part.trim();
        if trimmed.len() > target.len()
            && trimmed[..target.len()].eq_ignore_ascii_case(&target)
        {
            let raw = trimmed[target.len()..].trim();
            let val = raw
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(raw)
                .trim();
            return if val.is_empty() {
                None
            } else {
                Some(val.to_owned())
            };
        }
    }
    None
}

fn split_m3u8_attrs(attrs: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut start = 0usize;
    for (i, ch) in attrs.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                parts.push(&attrs[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&attrs[start..]);
    parts
}

fn build_reqwest_headers(raw: &HashMap<String, String>) -> Result<HeaderMap, AppError> {
    let mut map = HeaderMap::new();
    for (k, v) in raw {
        let clean_k = strip_crlf(k).trim().to_owned();
        if clean_k.is_empty() {
            continue;
        }
        let clean_v = strip_crlf(v);
        let name = HeaderName::from_bytes(clean_k.as_bytes()).map_err(|err| {
            AppError::BadRequest(format!("invalid header name '{clean_k}': {err}"))
        })?;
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
