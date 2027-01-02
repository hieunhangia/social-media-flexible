use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{StatusCode, Url};

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::downloaders::aes128::parse_hex_iv;
use crate::downloaders::dash::{ResolvedDash, parse_dash_mpd};
use crate::downloaders::http::{DownloadConfig, DownloadRequest, SegmentedDownloader};
use crate::downloaders::manifest_runner::{
    Aes128KeySpec, ByteRangeSpec, ManifestRunnerConfig, PhaseCallback, SegmentSpec, TrackPlan,
    make_temp_output_path, remove_file_if_exists, run_ffmpeg_and_finalize, run_single_track,
    run_split_tracks,
};
use crate::downloaders::remux::{RemuxRequest, remux_lossless};
use crate::downloaders::transport::TransportPool;
use crate::downloaders::{DEFAULT_USER_AGENT, ProgressCallback, safe_url_host};

pub use crate::downloaders::manifest_runner::{build_pipe_ffmpeg_args, strip_disguised_ts_prefix};

const FETCH_READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PLAYLIST_BYTES: usize = 8 * 1024 * 1024;
const MAX_MASTER_DEPTH: usize = 3;
const PREVIEW_MAX_SEGMENTS: usize = 12;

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

#[derive(Debug, Clone)]
pub struct SplitManifestDownloadRequest {
    pub video_url: String,
    pub video_headers: HashMap<String, String>,
    pub audio_url: String,
    pub audio_headers: HashMap<String, String>,
    pub output_path: PathBuf,
}

enum ResolvedManifest {
    NativeSingleTrack {
        plan: TrackPlan,
    },
    NativeSplitTracks {
        video: TrackPlan,
        audio: TrackPlan,
    },
    NativeDirectSplit {
        video_url: String,
        audio_url: Option<String>,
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
    transport: &TransportPool,
    runner_cfg: &ManifestRunnerConfig,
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
    let resolved = resolve_manifest(transport, trimmed_url, &req_headers, &cancel).await?;

    let temp_output_path = make_temp_output_path(&req.output_path, "remuxing");
    remove_file_if_exists(&temp_output_path).await;

    match resolved {
        ResolvedManifest::NativeSingleTrack { plan } => {
            run_single_track(
                transport,
                runner_cfg,
                ffmpeg_path,
                &req_headers,
                plan,
                &temp_output_path,
                &req.output_path,
                cancel,
                on_progress,
                on_remux_start,
            )
            .await
        }
        ResolvedManifest::NativeSplitTracks { video, audio } => {
            run_split_tracks(
                transport,
                runner_cfg,
                ffmpeg_path,
                &req_headers,
                &req_headers,
                video,
                audio,
                &req.output_path,
                cancel,
                on_progress,
                on_remux_start,
            )
            .await
        }
        ResolvedManifest::NativeDirectSplit {
            video_url,
            audio_url,
        } => {
            let mut dl = SegmentedDownloader::with_transport(
                DownloadConfig::default(),
                transport.clone(),
            );
            if let Some(ref sem) = runner_cfg.global_permits {
                dl = dl.with_global_permits(std::sync::Arc::clone(sem));
            }

            if let Some(a_url) = audio_url {
                let video_temp = make_temp_output_path(&req.output_path, "dash_v").with_extension("raw");
                let audio_temp = make_temp_output_path(&req.output_path, "dash_a").with_extension("raw");
                remove_file_if_exists(&video_temp).await;
                remove_file_if_exists(&audio_temp).await;

                let dl_res = tokio::try_join!(
                    dl.download(
                        DownloadRequest {
                            url: video_url,
                            dest_path: video_temp.clone(),
                            headers: req.headers.clone(),
                            compute_crc32: false,
                            resume: false,
                        },
                        cancel.clone(),
                        on_progress.clone(),
                    ),
                    dl.download(
                        DownloadRequest {
                            url: a_url,
                            dest_path: audio_temp.clone(),
                            headers: req.headers,
                            compute_crc32: false,
                            resume: false,
                        },
                        cancel.clone(),
                        None,
                    ),
                );
                if let Err(err) = dl_res {
                    remove_file_if_exists(&video_temp).await;
                    remove_file_if_exists(&audio_temp).await;
                    return Err(err);
                }
                if let Some(cb) = on_remux_start {
                    cb();
                }
                let remux_res = remux_lossless(
                    ffmpeg_path,
                    RemuxRequest {
                        video_path: video_temp.clone(),
                        audio_path: audio_temp.clone(),
                        output_path: req.output_path.clone(),
                        delete_inputs: true,
                        video_codec: None,
                    },
                    cancel,
                )
                .await;
                if let Err(err) = remux_res {
                    remove_file_if_exists(&video_temp).await;
                    remove_file_if_exists(&audio_temp).await;
                    return Err(err);
                }
                remux_res
            } else {
                dl.download(
                    DownloadRequest {
                        url: video_url,
                        dest_path: req.output_path.clone(),
                        headers: req.headers,
                        compute_crc32: false,
                        resume: false,
                    },
                    cancel,
                    on_progress,
                )
                .await
                .map(|r| r.path)
            }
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

#[allow(clippy::too_many_arguments)]
pub async fn download_split_manifests(
    transport: &TransportPool,
    runner_cfg: &ManifestRunnerConfig,
    ffmpeg_path: &str,
    req: SplitManifestDownloadRequest,
    cancel: CancelToken,
    on_progress: Option<ProgressCallback>,
    on_remux_start: Option<PhaseCallback>,
) -> Result<PathBuf, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled(
            "split manifest download canceled before start".into(),
        ));
    }

    let v_url = req.video_url.trim();
    let a_url = req.audio_url.trim();
    if !(v_url.starts_with("http://") || v_url.starts_with("https://")) {
        return Err(AppError::BadRequest(
            "video manifest URL must use http:// or https://".into(),
        ));
    }
    if !(a_url.starts_with("http://") || a_url.starts_with("https://")) {
        return Err(AppError::BadRequest(
            "audio manifest URL must use http:// or https://".into(),
        ));
    }

    if let Some(parent) = req.output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await.map_err(|err| {
            AppError::ExternalTool(format!("failed to create output directory: {err}"))
        })?;
    }

    let v_headers = build_reqwest_headers(&req.video_headers)?;
    let a_headers = build_reqwest_headers(&req.audio_headers)?;

    let (v_resolved, a_resolved) = tokio::try_join!(
        resolve_manifest(transport, v_url, &v_headers, &cancel),
        resolve_manifest(transport, a_url, &a_headers, &cancel),
    )?;

    // Fast path: 1 ffmpeg pass, balanced 8 video + 4 audio concurrency, native HTTP/3 QUIC+BBR.
    if let (
        ResolvedManifest::NativeSingleTrack { plan: video_plan },
        ResolvedManifest::NativeSingleTrack { plan: audio_plan },
    ) = (v_resolved, a_resolved)
    {
        return run_split_tracks(
            transport,
            runner_cfg,
            ffmpeg_path,
            &v_headers,
            &a_headers,
            video_plan,
            audio_plan,
            &req.output_path,
            cancel,
            on_progress,
            on_remux_start,
        )
        .await;
    }

    // Fallback when either playlist is live/multi-variant/ffmpeg-only.
    let video_temp = make_temp_output_path(&req.output_path, "split_v").with_extension("mp4");
    let audio_temp = make_temp_output_path(&req.output_path, "split_a").with_extension("m4a");
    remove_file_if_exists(&video_temp).await;
    remove_file_if_exists(&audio_temp).await;

    let dl_res = tokio::try_join!(
        download_manifest(
            transport,
            runner_cfg,
            ffmpeg_path,
            ManifestDownloadRequest {
                url: req.video_url,
                output_path: video_temp.clone(),
                headers: req.video_headers,
            },
            cancel.clone(),
            on_progress,
            None,
        ),
        download_manifest(
            transport,
            runner_cfg,
            ffmpeg_path,
            ManifestDownloadRequest {
                url: req.audio_url,
                output_path: audio_temp.clone(),
                headers: req.audio_headers,
            },
            cancel.clone(),
            None,
            None,
        ),
    );
    if let Err(err) = dl_res {
        remove_file_if_exists(&video_temp).await;
        remove_file_if_exists(&audio_temp).await;
        return Err(err);
    }

    if let Some(cb) = on_remux_start {
        cb();
    }
    let remux_res = remux_lossless(
        ffmpeg_path,
        RemuxRequest {
            video_path: video_temp.clone(),
            audio_path: audio_temp.clone(),
            output_path: req.output_path.clone(),
            delete_inputs: true,
            video_codec: None,
        },
        cancel,
    )
    .await;
    if let Err(err) = remux_res {
        remove_file_if_exists(&video_temp).await;
        remove_file_if_exists(&audio_temp).await;
        return Err(err);
    }
    remux_res
}

async fn resolve_manifest(
    transport: &TransportPool,
    initial_url: &str,
    headers: &HeaderMap,
    cancel: &CancelToken,
) -> Result<ResolvedManifest, AppError> {
    let fallback_format = infer_fallback_format(initial_url);
    let mut current_url = initial_url.to_owned();

    for _depth in 0..=MAX_MASTER_DEPTH {
        let fetched = match fetch_playlist_text(transport, &current_url, headers, cancel).await {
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
            return match parse_dash_mpd(&current_url, trimmed) {
                Some(ResolvedDash::SplitTracks {
                    video,
                    audio: Some(audio),
                }) => Ok(ResolvedManifest::NativeSplitTracks {
                    video: *video,
                    audio: *audio,
                }),
                Some(ResolvedDash::SplitTracks { video, audio: None }) => {
                    Ok(ResolvedManifest::NativeSingleTrack { plan: *video })
                }
                Some(ResolvedDash::DirectSplit {
                    video_url,
                    audio_url,
                }) => Ok(ResolvedManifest::NativeDirectSplit {
                    video_url,
                    audio_url,
                }),
                None => Ok(ResolvedManifest::Ffmpeg {
                    url: current_url,
                    format: ManifestFormat::Dash,
                }),
            };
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
                        fetch_playlist_text(transport, &video_url, headers, cancel),
                        fetch_playlist_text(transport, &audio_url, headers, cancel),
                    )?;
                    if let (Some(v_text), Some(a_text)) = (video_text, audio_text) {
                        let v_trimmed = v_text.trim_start_matches('\u{feff}').trim_start();
                        let a_trimmed = a_text.trim_start_matches('\u{feff}').trim_start();
                        if let (Some(video), Some(audio)) = (
                            parse_media_playlist(&video_url, v_trimmed),
                            parse_media_playlist(&audio_url, a_trimmed),
                        ) {
                            return Ok(ResolvedManifest::NativeSplitTracks { video, audio });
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

        if let Some(plan) = parse_media_playlist(&current_url, trimmed) {
            return Ok(ResolvedManifest::NativeSingleTrack { plan });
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
    transport: &TransportPool,
    url: &str,
    headers: &HeaderMap,
    cancel: &CancelToken,
) -> Result<Option<String>, AppError> {
    let host = safe_url_host(url);
    let send_fut = transport
        .manifest_client_for(host, 0)
        .get(url)
        .headers(headers.clone())
        .send();
    let resp = match tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::Canceled("manifest fetch canceled".into())),
        res = tokio::time::timeout(FETCH_READ_TIMEOUT, send_fut) => res,
    } {
        Ok(Ok(resp)) => resp,
        Ok(Err(_)) | Err(_) => return Ok(None),
    };

    let status = resp.status();
    transport.observe_alt_svc(host, resp.headers());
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

pub fn parse_master_playlist_for_preview(base_url: &str, text: &str) -> Vec<String> {
    let Ok(base) = Url::parse(base_url) else {
        return Vec::new();
    };
    let mut variants: Vec<(String, u64, u64, bool)> = Vec::new();
    let mut pending: Option<(u64, u64, bool)> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let bandwidth = parse_numeric_attr(attrs, "BANDWIDTH").unwrap_or(0);
            let height = parse_resolution_height(attrs).unwrap_or(0);
            let codecs = parse_quoted_attr(attrs, "CODECS");
            let is_audio_only = height == 0
                && codecs
                    .as_deref()
                    .is_some_and(codecs_list_is_audio_only);
            pending = Some((height, bandwidth, is_audio_only));
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some((height, bandwidth, is_audio_only)) = pending.take()
            && let Some(resolved) = resolve_http_url(&base, line)
        {
            variants.push((resolved, height, bandwidth, is_audio_only));
        }
    }

    if variants.is_empty() {
        return Vec::new();
    }

    // Drop explicit audio-only variants if any video variant exists.
    if variants.iter().any(|v| !v.3) {
        variants.retain(|v| !v.3);
    }
    // Prefer variants with explicit height > 0 when available.
    if variants.iter().any(|v| v.1 > 0) {
        variants.retain(|v| v.1 > 0);
    }

    variants.sort_by_key(|v| preview_variant_sort_key(v.1, v.2));

    let mut out = Vec::with_capacity(2);
    for (url, _, _, _) in variants {
        if !out.contains(&url) {
            out.push(url);
            if out.len() >= 2 {
                break;
            }
        }
    }
    out
}

fn preview_variant_sort_key(height: u64, bandwidth: u64) -> (u8, u64, u64) {
    let nz_bw = if bandwidth == 0 { u64::MAX } else { bandwidth };
    if height >= 360 {
        (0, height, nz_bw)
    } else {
        (1, u64::MAX - height, nz_bw)
    }
}

fn codecs_list_is_audio_only(codecs: &str) -> bool {
    let mut saw_any = false;
    for raw in codecs.split(',') {
        let token = raw.trim().to_ascii_lowercase();
        if token.is_empty() {
            continue;
        }
        saw_any = true;
        let is_audio = ["mp4a", "ac-3", "ec-3", "opus", "vorbis", "flac", "mp3", "alac", "aac"]
            .iter()
            .any(|prefix| token == *prefix || token.starts_with(&format!("{prefix}.")));
        if !is_audio {
            return false;
        }
    }
    saw_any
}

pub fn parse_media_playlist(base_url: &str, text: &str) -> Option<TrackPlan> {
    parse_media_playlist_inner(base_url, text, true, None)
}

pub fn parse_media_playlist_for_preview(base_url: &str, text: &str) -> Option<TrackPlan> {
    parse_media_playlist_inner(base_url, text, false, Some(PREVIEW_MAX_SEGMENTS))
}

fn parse_media_playlist_inner(
    base_url: &str,
    text: &str,
    require_endlist: bool,
    max_segments: Option<usize>,
) -> Option<TrackPlan> {
    let base = Url::parse(base_url).ok()?;
    let mut has_endlist = false;
    let mut media_sequence: u64 = 0;
    let mut current_key: Option<Aes128KeySpec> = None;
    let mut init_segment: Option<SegmentSpec> = None;
    let mut pending_byterange: Option<(u64, Option<u64>)> = None;
    let mut last_byterange_end_by_url: HashMap<String, u64> = HashMap::new();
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
        if let Some(seq_str) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            media_sequence = seq_str.trim().parse::<u64>().unwrap_or(0);
            continue;
        }
        if let Some(key_attrs) = line.strip_prefix("#EXT-X-KEY:") {
            let method = parse_unquoted_or_quoted_attr(key_attrs, "METHOD")
                .unwrap_or_default()
                .to_ascii_uppercase();
            match method.as_str() {
                "NONE" => current_key = None,
                "AES-128" => {
                    let uri = parse_quoted_attr(key_attrs, "URI")?;
                    let resolved_uri = resolve_http_url(&base, &uri)?;
                    let iv = match parse_unquoted_or_quoted_attr(key_attrs, "IV") {
                        Some(raw_iv) => Some(parse_hex_iv(&raw_iv)?),
                        None => None,
                    };
                    current_key = Some(Aes128KeySpec {
                        uri: resolved_uri,
                        iv,
                    });
                }
                // Unsupported DRM methods (SAMPLE-AES, SAMPLE-AES-CTR, etc.) fall back safely.
                _ => return None,
            }
            continue;
        }
        if let Some(map_attrs) = line.strip_prefix("#EXT-X-MAP:") {
            // Multiple rotating EXT-X-MAP init segments are rare; fall back cleanly.
            if init_segment.is_some() {
                return None;
            }
            let uri = parse_quoted_attr(map_attrs, "URI")?;
            let resolved_uri = resolve_http_url(&base, &uri)?;
            let byte_range = match parse_quoted_attr(map_attrs, "BYTERANGE") {
                Some(raw_br) => {
                    let (len, offset_opt) = parse_hls_byterange(&raw_br)?;
                    Some(ByteRangeSpec {
                        offset: offset_opt.unwrap_or(0),
                        length: len,
                    })
                }
                None => None,
            };
            init_segment = Some(SegmentSpec {
                url: resolved_uri,
                byte_range,
                encryption: current_key.clone(),
                sequence: media_sequence,
            });
            continue;
        }
        if let Some(br_raw) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            pending_byterange = Some(parse_hls_byterange(br_raw)?);
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        let resolved = resolve_http_url(&base, line)?;
        let byte_range = if let Some((length, offset_opt)) = pending_byterange.take() {
            let offset = match offset_opt {
                Some(o) => o,
                None => last_byterange_end_by_url
                    .get(&resolved)
                    .copied()
                    .unwrap_or(0),
            };
            last_byterange_end_by_url.insert(resolved.clone(), offset.saturating_add(length));
            Some(ByteRangeSpec { offset, length })
        } else {
            None
        };

        let seq = media_sequence.saturating_add(segments.len() as u64);
        segments.push(SegmentSpec {
            url: resolved,
            byte_range,
            encryption: current_key.clone(),
            sequence: seq,
        });
        if max_segments.is_some_and(|limit| segments.len() >= limit) {
            break;
        }
    }

    if (require_endlist && !has_endlist) || segments.is_empty() {
        return None;
    }

    Some(TrackPlan {
        init_segment,
        segments,
    })
}

/// Parses RFC 8216 byte-range syntax `<length>[@<offset>]`.
fn parse_hls_byterange(raw: &str) -> Option<(u64, Option<u64>)> {
    let trimmed = raw.trim().trim_matches('"');
    let (len_s, offset_opt) = match trimmed.split_once('@') {
        Some((l, o)) => (l, Some(o.trim().parse::<u64>().ok()?)),
        None => (trimmed, None),
    };
    let len = len_s.trim().parse::<u64>().ok()?;
    Some((len, offset_opt))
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
    for part in split_m3u8_attrs(attrs) {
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
    for part in split_m3u8_attrs(attrs) {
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
    for part in split_m3u8_attrs(attrs) {
        let trimmed = part.trim();
        if trimmed.len() > target.len()
            && trimmed[..target.len()].eq_ignore_ascii_case(&target)
        {
            let raw = trimmed[target.len()..].trim();
            let rest = raw.strip_prefix('"')?;
            let end = rest.find('"')?;
            let val = rest[..end].trim();
            return if val.is_empty() {
                None
            } else {
                Some(val.to_owned())
            };
        }
    }
    None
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

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn parse_master_playlist_for_preview_skips_audio_only_and_picks_lowest_360p() {
        let master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=128000,CODECS=\"mp4a.40.2\"
audio_only.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=6000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\"
v1080.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=854x480
v480.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360
v360_hi.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=600000,RESOLUTION=640x360
v360_lo.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=200000,RESOLUTION=256x144
v144.m3u8
";
        let picked = parse_master_playlist_for_preview("https://cdn.example/master.m3u8", master);
        assert_eq!(
            picked,
            vec![
                "https://cdn.example/v360_lo.m3u8".to_owned(),
                "https://cdn.example/v360_hi.m3u8".to_owned(),
            ]
        );
    }

    #[test]
    fn parse_media_playlist_for_preview_allows_live_and_caps_at_12_segments() {
        let mut playlist = String::from(
            "#EXTM3U\n\
             #EXT-X-MEDIA-SEQUENCE:5\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x00000000000000000000000000000001\n\
             #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"600@0\"\n",
        );
        for i in 0..20 {
            playlist.push_str(&format!("#EXTINF:2.0,\n#EXT-X-BYTERANGE:1000\nseg_{i}.m4s\n"));
        }

        // Strict downloader parser rejects playlists without EXT-X-ENDLIST.
        assert!(parse_media_playlist("https://cdn.example/live.m3u8", &playlist).is_none());

        let preview =
            parse_media_playlist_for_preview("https://cdn.example/live.m3u8", &playlist)
                .expect("preview plan");
        assert_eq!(preview.segments.len(), PREVIEW_MAX_SEGMENTS);
        assert_eq!(
            preview.init_segment.as_ref().map(|s| s.url.as_str()),
            Some("https://cdn.example/init.mp4")
        );
        assert_eq!(preview.segments[0].sequence, 5);
        assert_eq!(
            preview.segments[0].byte_range,
            Some(ByteRangeSpec {
                offset: 0,
                length: 1000
            })
        );
        assert_eq!(
            preview.segments[0]
                .encryption
                .as_ref()
                .map(|k| k.uri.as_str()),
            Some("https://cdn.example/key.bin")
        );
    }
}
