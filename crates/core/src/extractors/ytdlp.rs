use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::Map;
use serde_json::Value;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncRead;
use tokio::io::AsyncReadExt;
use tokio::io::BufReader;

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::core::models::DownloadMode;
use crate::core::models::JobLane;
use crate::core::models::MediaKind;
use crate::core::models::Platform;
use crate::core::models::detect_platform;
use crate::core::user_error::extract_stderr_excerpt;
use crate::downloaders::DownloadProgress;
use crate::downloaders::PhaseCallback;
use crate::downloaders::ProgressCallback;
use crate::downloaders::safe_url_host;
use crate::downloaders::transport::TransportPool;
use crate::extractors::cookies::EphemeralCookieFile;
use crate::extractors::cookies::build_cookie_header_for_url;
use crate::extractors::cookies::extract_url_host;
use crate::extractors::cookies::parse_ytdlp_cookies;
use crate::extractors::types::CookieItem;
use crate::extractors::types::ExtractedMedia;
use crate::extractors::types::ExtractedTrack;
use crate::extractors::types::ExtractionResult;
use crate::extractors::types::FormatOption;
use crate::extractors::types::FormatSelection;
use crate::extractors::types::InspectResult;
use crate::extractors::types::PreviewSourceKind;
use crate::extractors::types::TrackDelivery;
use crate::extractors::types::TrackMirror;
use crate::extractors::types::choose_remux_container;
use crate::extractors::types::infer_extension_from_url;
use crate::extractors::types::is_audio_ext;
use crate::extractors::types::is_http_url;
use crate::extractors::types::is_image_ext;
use crate::extractors::types::is_known_media_ext;
use crate::extractors::types::sanitize_filename;
use crate::extractors::types::strip_query_and_fragment;

const MAX_STEM_LEN: usize = 80;
const YTDLP_TIMEOUT: Duration = Duration::from_secs(90);
const YTDLP_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(1800);
const STDERR_EXCERPT_CHARS: usize = 500;
const STDERR_CAPTURE_CHARS: usize = 8192;
const FORMAT_SELECTOR: &str = "bv*[protocol=https]+ba[protocol=https]/b[protocol=https]/bv*+ba/b";
const TIKTOK_FORMAT_SELECTOR: &str = "b[protocol=https]/bv*[protocol=https]+ba[protocol=https]/b";
const NATIVE_FORMAT_SELECTOR: &str = "bv*+ba/b";
const TIKTOK_NATIVE_FORMAT_SELECTOR: &str = "b/bv*+ba";
const MAX_TRACK_MIRRORS: usize = 2;

const PROG_PREFIX: &str = "SMF_PROG|";
const POST_PREFIX: &str = "SMF_POST|";
const FILE_PREFIX: &str = "SMF_FILE|";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct YtdlpConfig {
    pub cookies: Option<Vec<CookieItem>>,
    pub pot_provider_url: Option<String>,
    pub ytdlp_plugin_dirs: Option<PathBuf>,
    pub youtube_player_clients: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct YtdlpArgOptions<'a> {
    pub deno_path: &'a str,
    pub cookie_file: Option<&'a Path>,
    pub impersonate: bool,
    pub force_ipv4: bool,
    pub pot_provider_url: Option<&'a str>,
    pub plugin_dirs: Option<&'a Path>,
    pub youtube_player_clients: Option<&'a str>,
}

pub fn build_ytdlp_inspect_args(source_url: &str, opts: &YtdlpArgOptions<'_>) -> Vec<OsString> {
    let platform = detect_platform(source_url);
    let is_youtube = platform == Platform::Youtube;
    let js_runtime = format_js_runtime(opts.deno_path);

    let mut args = vec![
        OsString::from("--dump-single-json"),
        OsString::from("--no-warnings"),
        OsString::from("--skip-download"),
        OsString::from("--no-playlist"),
        OsString::from("--js-runtimes"),
        OsString::from(js_runtime),
        OsString::from("--remote-components"),
        OsString::from("ejs:github"),
    ];

    if opts.force_ipv4 {
        args.push(OsString::from("--force-ipv4"));
    }

    if is_youtube {
        push_plugin_dirs_arg(&mut args, opts.plugin_dirs);
        push_youtube_extractor_args(&mut args, opts.pot_provider_url, opts.youtube_player_clients);
    }

    if opts.impersonate && !is_youtube {
        args.push(OsString::from("--impersonate"));
        args.push(OsString::from("chrome"));
    }

    push_cookie_args(&mut args, opts.cookie_file);

    args.push(OsString::from("--"));
    args.push(OsString::from(source_url));
    args
}

pub fn build_ytdlp_format_selector(
    platform: Platform,
    selection: Option<&FormatSelection>,
    native: bool,
) -> String {
    if let Some(sel) = selection {
        let normalized = sel.normalized();
        let v = normalized.video_format_id.as_deref();
        let a = normalized.audio_format_id.as_deref();
        match normalized.download_mode {
            DownloadMode::VideoOnly => {
                if let Some(vid) = v {
                    return vid.to_owned();
                }
                return if native {
                    "bv*/b".to_owned()
                } else {
                    "bv*[protocol=https]/bv*/b".to_owned()
                };
            }
            DownloadMode::AudioOnly => {
                if let Some(aid) = a {
                    return aid.to_owned();
                }
                return if native {
                    "ba/b".to_owned()
                } else {
                    "ba[protocol=https]/ba/b".to_owned()
                };
            }
            DownloadMode::Merged | DownloadMode::Auto => match (v, a) {
                (Some(vid), Some(aid)) => return format!("{vid}+{aid}"),
                (Some(vid), None) => return vid.to_owned(),
                (None, Some(aid)) => return aid.to_owned(),
                (None, None) => {}
            },
        }
    }

    match (platform, native) {
        (Platform::Tiktok, true) => TIKTOK_NATIVE_FORMAT_SELECTOR.to_owned(),
        (Platform::Tiktok, false) => TIKTOK_FORMAT_SELECTOR.to_owned(),
        (_, true) => NATIVE_FORMAT_SELECTOR.to_owned(),
        (_, false) => FORMAT_SELECTOR.to_owned(),
    }
}

pub fn build_ytdlp_args(source_url: &str, opts: &YtdlpArgOptions<'_>) -> Vec<OsString> {
    let platform = detect_platform(source_url);
    let is_youtube = platform == Platform::Youtube;
    let format_selector = if platform == Platform::Tiktok {
        TIKTOK_FORMAT_SELECTOR
    } else {
        FORMAT_SELECTOR
    };
    let js_runtime = format_js_runtime(opts.deno_path);

    let mut args = vec![
        OsString::from("--dump-single-json"),
        OsString::from("--no-warnings"),
        OsString::from("--skip-download"),
        OsString::from("--no-playlist"),
        OsString::from("--js-runtimes"),
        OsString::from(js_runtime),
        OsString::from("--remote-components"),
        OsString::from("ejs:github"),
        OsString::from("-f"),
        OsString::from(format_selector),
    ];

    if opts.force_ipv4 {
        args.push(OsString::from("--force-ipv4"));
    }

    if is_youtube {
        push_plugin_dirs_arg(&mut args, opts.plugin_dirs);
        push_youtube_extractor_args(&mut args, opts.pot_provider_url, opts.youtube_player_clients);
        args.push(OsString::from("-S"));
        args.push(OsString::from("lang"));
    }

    if opts.impersonate && !is_youtube {
        args.push(OsString::from("--impersonate"));
        args.push(OsString::from("chrome"));
    }

    push_cookie_args(&mut args, opts.cookie_file);

    args.push(OsString::from("--"));
    args.push(OsString::from(source_url));
    args
}

pub fn build_ytdlp_download_args(
    source_url: &str,
    output_dir: &Path,
    ffmpeg_path: &str,
    opts: &YtdlpArgOptions<'_>,
    selection: Option<&FormatSelection>,
    force_keyframes_at_cuts: bool,
) -> Vec<OsString> {
    let platform = detect_platform(source_url);
    let is_youtube = platform == Platform::Youtube;
    let native_format_selector = build_ytdlp_format_selector(platform, selection, true);
    let js_runtime = format_js_runtime(opts.deno_path);
    let output_template = output_dir.join("media.%(ext)s");

    let mut args = vec![
        OsString::from("--no-warnings"),
        OsString::from("--no-playlist"),
        OsString::from("--no-simulate"),
        OsString::from("--newline"),
        OsString::from("--progress"),
        OsString::from("--no-mtime"),
        OsString::from("--js-runtimes"),
        OsString::from(js_runtime),
        OsString::from("--remote-components"),
        OsString::from("ejs:github"),
    ];

    let ffmpeg_trimmed = ffmpeg_path.trim();
    if !ffmpeg_trimmed.is_empty() {
        args.push(OsString::from("--ffmpeg-location"));
        args.push(OsString::from(ffmpeg_trimmed));
    }

    args.extend([
        OsString::from("--concurrent-fragments"),
        OsString::from("8"),
        OsString::from("--http-chunk-size"),
        OsString::from("8M"),
        OsString::from("--buffer-size"),
        OsString::from("64K"),
        OsString::from("-f"),
        OsString::from(native_format_selector),
        OsString::from("--progress-template"),
        OsString::from(
            "download:SMF_PROG|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s",
        ),
        OsString::from("--progress-template"),
        OsString::from("postprocess:SMF_POST|%(progress.status)s"),
        OsString::from("--print"),
        OsString::from("after_move:SMF_FILE|%(filepath)s"),
        OsString::from("-o"),
        output_template.into_os_string(),
    ]);

    if opts.force_ipv4 {
        args.push(OsString::from("--force-ipv4"));
    }

    if is_youtube {
        push_plugin_dirs_arg(&mut args, opts.plugin_dirs);
        push_youtube_extractor_args(&mut args, opts.pot_provider_url, opts.youtube_player_clients);
        args.push(OsString::from("-S"));
        args.push(OsString::from("lang"));
    }

    if force_keyframes_at_cuts {
        args.push(OsString::from("--force-keyframes-at-cuts"));
    }

    if opts.impersonate && !is_youtube {
        args.push(OsString::from("--impersonate"));
        args.push(OsString::from("chrome"));
    }

    push_cookie_args(&mut args, opts.cookie_file);

    args.push(OsString::from("--"));
    args.push(OsString::from(source_url));
    args
}

pub fn parse_ytdlp_progress_line(line: &str) -> Option<DownloadProgress> {
    let rest = line.trim().strip_prefix(PROG_PREFIX)?;
    let mut parts = rest.split('|');
    let downloaded_raw = parts.next()?;
    let total_raw = parts.next()?;
    let total_est_raw = parts.next()?;
    let speed_raw = parts.next()?;

    let downloaded_bytes = parse_optional_u64_field(downloaded_raw).unwrap_or(0);
    let total_bytes =
        parse_optional_u64_field(total_raw).or_else(|| parse_optional_u64_field(total_est_raw));
    let speed_bps = parse_optional_u64_field(speed_raw).unwrap_or(0);

    Some(DownloadProgress {
        downloaded_bytes,
        total_bytes,
        speed_bps,
    })
}

const LIVE_ACTIVE_ERROR: &str =
    "live stream is currently active and cannot be downloaded until it ends";
const LIVE_UPCOMING_ERROR: &str = "live event or premiere has not started yet";

fn is_active_or_upcoming_live(obj: &Map<String, Value>) -> Option<&'static str> {
    if obj.get("is_live") == Some(&Value::Bool(true))
        || obj.get("live_status").and_then(Value::as_str) == Some("is_live")
    {
        return Some(LIVE_ACTIVE_ERROR);
    }
    if obj.get("live_status").and_then(Value::as_str) == Some("is_upcoming") {
        return Some(LIVE_UPCOMING_ERROR);
    }
    None
}

pub fn is_live_stream_error(err: &AppError) -> bool {
    matches!(
        err,
        AppError::ExternalTool(msg)
            if msg.contains("live stream is currently active")
                || msg.contains("live event or premiere has not started")
    )
}

pub(crate) fn apply_download_mode_to_item(item: &mut ExtractedMedia, mode: DownloadMode) {
    match mode {
        DownloadMode::AudioOnly => {
            if let Some(a) = item.audio.take() {
                item.primary = a;
                item.kind = MediaKind::Audio;
                item.output_ext = "mp3".to_owned();
            } else if item.kind != MediaKind::Image {
                item.kind = MediaKind::Audio;
                item.output_ext = "mp3".to_owned();
            }
        }
        DownloadMode::VideoOnly => {
            if item.kind == MediaKind::Video {
                if item.audio.is_some() {
                    item.audio = None;
                } else {
                    item.strip_audio = true;
                }
                item.output_ext = "mp4".to_owned();
            }
        }
        DownloadMode::Merged => {
            if item.kind == MediaKind::Video {
                item.output_ext = "mp4".to_owned();
            } else if item.kind == MediaKind::Audio {
                item.output_ext = "mp3".to_owned();
            }
        }
        DownloadMode::Auto => {}
    }
}

fn has_clip_section(obj: &Map<String, Value>) -> bool {
    let is_positive = |key: &str| {
        obj.get(key)
            .and_then(Value::as_f64)
            .is_some_and(|v| v.is_finite() && v > 0.0)
    };
    is_positive("section_end") || is_positive("section_start")
}

pub fn parse_ytdlp_json(source_url: &str, raw_json: &str) -> Result<ExtractionResult, AppError> {
    let root: Value = serde_json::from_str(raw_json)
        .map_err(|err| AppError::ExternalTool(format!("failed to parse yt-dlp JSON: {err}")))?;

    let root_obj = root
        .as_object()
        .ok_or_else(|| AppError::ExternalTool("yt-dlp JSON root must be an object".to_owned()))?;

    if let Some(msg) = is_active_or_upcoming_live(root_obj) {
        return Err(AppError::ExternalTool(msg.to_owned()));
    }

    let root_title = non_empty_str(root_obj.get("title"));
    let root_headers = extract_headers(root_obj.get("http_headers"));
    let root_cookies = parse_cookies_field(root_obj.get("cookies"));
    let root_available_at = extract_available_at(root_obj);

    let entries: Vec<&Map<String, Value>> = match root_obj.get("entries").and_then(Value::as_array)
    {
        Some(arr) if !arr.is_empty() => arr.iter().filter_map(Value::as_object).collect(),
        _ => vec![root_obj],
    };

    if entries.is_empty() {
        return Err(AppError::ExternalTool(
            "yt-dlp returned no usable entries".to_owned(),
        ));
    }

    let mut items = Vec::with_capacity(entries.len());
    for entry in &entries {
        if let Some(msg) = is_active_or_upcoming_live(entry) {
            return Err(AppError::ExternalTool(msg.to_owned()));
        }
        let entry_title = non_empty_str(entry.get("title"))
            .or_else(|| root_title.clone())
            .or_else(|| non_empty_str(entry.get("id")));
        let entry_headers = merge_headers(&root_headers, entry.get("http_headers"));
        let mut item = resolve_entry(entry, entry_title, &entry_headers, &root_cookies)?;
        if item.available_at_epoch_secs.is_none() {
            item.available_at_epoch_secs = root_available_at;
        }
        if has_clip_section(root_obj) || has_clip_section(entry) {
            item.requires_ytdlp_downloader = true;
            item.force_keyframes_at_cuts = true;
        }
        items.push(item);
    }

    if items.is_empty() {
        return Err(AppError::ExternalTool(
            "yt-dlp returned no downloadable media items".to_owned(),
        ));
    }

    let total_items = items.len();
    for (idx, item) in items.iter_mut().enumerate() {
        let base_title = item.title.as_deref().unwrap_or("media");
        let sanitized = sanitize_filename(base_title, MAX_STEM_LEN);
        item.filename_stem = if total_items > 1 {
            format!("{sanitized}_{:02}", idx + 1)
        } else {
            sanitized
        };
    }

    let media_kind = if items.len() > 1 {
        MediaKind::Album
    } else {
        items[0].kind
    };

    let (thumbnail_url, thumbnail_headers) =
        select_ytdlp_extraction_thumbnail(root_obj, &entries, &root_headers, &root_cookies);

    Ok(ExtractionResult {
        platform: detect_platform(source_url),
        lane: JobLane::Server,
        media_kind,
        title: root_title,
        thumbnail_url,
        thumbnail_headers,
        items,
    })
}

pub async fn extract_with_ytdlp(
    ytdlp_path: &str,
    deno_path: &str,
    source_url: &str,
    cookies: Option<&[CookieItem]>,
    ytdlp_cfg: &YtdlpConfig,
    transport: Option<&TransportPool>,
    cancel: CancelToken,
) -> Result<ExtractionResult, AppError> {
    if !is_http_url(source_url) {
        return Err(AppError::BadRequest(format!(
            "invalid source URL: {source_url}"
        )));
    }

    if cancel.is_canceled() {
        return Err(AppError::Canceled("yt-dlp extraction canceled".to_owned()));
    }

    let platform = detect_platform(source_url);
    let is_youtube = platform == Platform::Youtube;
    let host = safe_url_host(source_url);
    let hint_impersonate = !is_youtube && transport.is_some_and(|t| t.host_needs_impersonate(host));
    let has_request_cookies = cookies.is_some_and(|c| !c.is_empty());
    let force_ipv4 = is_youtube;

    let cookie_file = resolve_cookie_source(cookies, ytdlp_cfg)?;
    let cookie_path = cookie_file.as_ref().map(EphemeralCookieFile::path);

    let base_opts = YtdlpArgOptions {
        deno_path,
        cookie_file: cookie_path,
        impersonate: hint_impersonate,
        force_ipv4,
        pot_provider_url: ytdlp_cfg.pot_provider_url.as_deref(),
        plugin_dirs: ytdlp_cfg.ytdlp_plugin_dirs.as_deref(),
        youtube_player_clients: ytdlp_cfg.youtube_player_clients.as_deref(),
    };

    let mut impersonate_available = true;

    // Attempt 1: run with configured options (force IPv4 for YouTube; cached impersonate for others).
    let mut last_err = match run_ytdlp_once(ytdlp_path, source_url, &base_opts, &cancel).await {
        Ok(res) => return Ok(res),
        Err(err) => err,
    };

    // If a cached impersonate hint failed because curl_cffi is unavailable, retry cleanly without it.
    if hint_impersonate
        && let AppError::ExternalTool(ref msg) = last_err
        && !cancel.is_canceled()
        && is_impersonate_unavailable_error(msg)
    {
        impersonate_available = false;
        let plain_opts = YtdlpArgOptions {
            impersonate: false,
            ..base_opts.clone()
        };
        match run_ytdlp_once(ytdlp_path, source_url, &plain_opts, &cancel).await {
            Ok(res) => return Ok(res),
            Err(err) => last_err = err,
        }
    }

    // Attempt 2 (YouTube IPv6-only fallback): retry without --force-ipv4 on IPv4 network errors.
    if force_ipv4
        && let AppError::ExternalTool(ref msg) = last_err
        && !cancel.is_canceled()
        && is_ipv4_network_error(msg)
    {
        let retry_opts = YtdlpArgOptions {
            force_ipv4: false,
            ..base_opts.clone()
        };
        match run_ytdlp_once(ytdlp_path, source_url, &retry_opts, &cancel).await {
            Ok(res) => return Ok(res),
            Err(err) => last_err = err,
        }
    }

    // Attempt 2 (non-YouTube): retry with --impersonate chrome on bot-block / 403 / 429 style errors.
    if !is_youtube
        && !hint_impersonate
        && impersonate_available
        && let AppError::ExternalTool(ref msg) = last_err
        && !cancel.is_canceled()
        && should_retry_with_impersonate(msg)
    {
        let imp_opts = YtdlpArgOptions {
            impersonate: true,
            ..base_opts.clone()
        };
        match run_ytdlp_once(ytdlp_path, source_url, &imp_opts, &cancel).await {
            Ok(res) => {
                if let Some(t) = transport {
                    t.mark_host_needs_impersonate(host);
                }
                return Ok(res);
            }
            Err(AppError::ExternalTool(ref imp_msg))
                if is_impersonate_unavailable_error(imp_msg) =>
            {
                // Preserve Attempt 1's real error instead of overwriting with curl_cffi traceback.
                impersonate_available = false;
            }
            Err(err) => last_err = err,
        }
    }

    // Attempt 3: TikTok cookie-less retry (with --impersonate chrome only if available).
    if let AppError::ExternalTool(ref msg) = last_err
        && !cancel.is_canceled()
        && platform == Platform::Tiktok
        && has_request_cookies
        && should_retry_without_cookies(msg)
    {
        let cookieless_opts = YtdlpArgOptions {
            cookie_file: None,
            impersonate: impersonate_available,
            ..base_opts.clone()
        };
        match run_ytdlp_once(ytdlp_path, source_url, &cookieless_opts, &cancel).await {
            Ok(res) => {
                if impersonate_available
                    && let Some(t) = transport
                {
                    t.mark_host_needs_impersonate(host);
                }
                return Ok(res);
            }
            Err(AppError::ExternalTool(ref imp_msg))
                if impersonate_available
                    && !cancel.is_canceled()
                    && is_impersonate_unavailable_error(imp_msg) =>
            {
                let plain_cookieless_opts = YtdlpArgOptions {
                    cookie_file: None,
                    impersonate: false,
                    ..base_opts
                };
                return run_ytdlp_once(ytdlp_path, source_url, &plain_cookieless_opts, &cancel)
                    .await
                    .map_err(|retry_err| choose_cookieless_retry_error(last_err, retry_err));
            }
            Err(retry_err) => return Err(choose_cookieless_retry_error(last_err, retry_err)),
        }
    }

    Err(last_err)
}

#[allow(clippy::too_many_arguments)]
pub async fn download_with_ytdlp_native(
    ytdlp_path: &str,
    deno_path: &str,
    ffmpeg_path: &str,
    source_url: &str,
    output_dir: &Path,
    cookies: Option<&[CookieItem]>,
    ytdlp_cfg: &YtdlpConfig,
    selection: Option<&FormatSelection>,
    force_keyframes_at_cuts: bool,
    cancel: CancelToken,
    on_progress: Option<ProgressCallback>,
    on_remux_start: Option<PhaseCallback>,
) -> Result<PathBuf, AppError> {
    if !is_http_url(source_url) {
        return Err(AppError::BadRequest(format!(
            "invalid source URL: {source_url}"
        )));
    }
    if cancel.is_canceled() {
        return Err(AppError::Canceled("yt-dlp download canceled".to_owned()));
    }

    tokio::fs::create_dir_all(output_dir).await.map_err(|err| {
        AppError::ExternalTool(format!(
            "failed to create yt-dlp output directory '{}': {err}",
            output_dir.display()
        ))
    })?;

    let is_youtube = detect_platform(source_url) == Platform::Youtube;
    let force_ipv4 = is_youtube;

    let cookie_file = resolve_cookie_source(cookies, ytdlp_cfg)?;
    let cookie_path = cookie_file.as_ref().map(EphemeralCookieFile::path);

    let base_opts = YtdlpArgOptions {
        deno_path,
        cookie_file: cookie_path,
        impersonate: false,
        force_ipv4,
        pot_provider_url: ytdlp_cfg.pot_provider_url.as_deref(),
        plugin_dirs: ytdlp_cfg.ytdlp_plugin_dirs.as_deref(),
        youtube_player_clients: ytdlp_cfg.youtube_player_clients.as_deref(),
    };

    let first_res = run_ytdlp_download_once(
        ytdlp_path,
        ffmpeg_path,
        source_url,
        output_dir,
        &base_opts,
        selection,
        force_keyframes_at_cuts,
        &cancel,
        on_progress.clone(),
        on_remux_start.clone(),
    )
    .await;

    match first_res {
        Ok(path) => Ok(path),
        Err(AppError::ExternalTool(ref msg))
            if force_ipv4 && !cancel.is_canceled() && is_ipv4_network_error(msg) =>
        {
            clear_dir_contents(output_dir).await;
            let retry_opts = YtdlpArgOptions {
                force_ipv4: false,
                ..base_opts
            };
            run_ytdlp_download_once(
                ytdlp_path,
                ffmpeg_path,
                source_url,
                output_dir,
                &retry_opts,
                selection,
                force_keyframes_at_cuts,
                &cancel,
                on_progress,
                on_remux_start,
            )
            .await
        }
        Err(AppError::ExternalTool(ref msg))
            if !is_youtube && !cancel.is_canceled() && should_retry_with_impersonate(msg) =>
        {
            clear_dir_contents(output_dir).await;
            let imp_opts = YtdlpArgOptions {
                impersonate: true,
                ..base_opts
            };
            match run_ytdlp_download_once(
                ytdlp_path,
                ffmpeg_path,
                source_url,
                output_dir,
                &imp_opts,
                selection,
                force_keyframes_at_cuts,
                &cancel,
                on_progress,
                on_remux_start,
            )
            .await
            {
                Ok(path) => Ok(path),
                Err(AppError::ExternalTool(ref imp_msg))
                    if is_impersonate_unavailable_error(imp_msg) =>
                {
                    Err(AppError::ExternalTool(msg.clone()))
                }
                Err(err) => Err(err),
            }
        }
        Err(err) => Err(err),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_ytdlp_download_once(
    ytdlp_path: &str,
    ffmpeg_path: &str,
    source_url: &str,
    output_dir: &Path,
    opts: &YtdlpArgOptions<'_>,
    selection: Option<&FormatSelection>,
    force_keyframes_at_cuts: bool,
    cancel: &CancelToken,
    on_progress: Option<ProgressCallback>,
    on_remux_start: Option<PhaseCallback>,
) -> Result<PathBuf, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled("yt-dlp download canceled".to_owned()));
    }

    let args = build_ytdlp_download_args(
        source_url,
        output_dir,
        ffmpeg_path,
        opts,
        selection,
        force_keyframes_at_cuts,
    );
    let mut command = crate::tools::new_background_command(ytdlp_path);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = command
        .spawn()
        .map_err(|err| AppError::ExternalTool(format!("failed to spawn yt-dlp: {err}")))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let printed_path: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let stderr_buf: Arc<Mutex<HeadTailStderr>> =
        Arc::new(Mutex::new(HeadTailStderr::new(2048, STDERR_CAPTURE_CHARS.saturating_sub(2048))));
    let remux_fired = Arc::new(AtomicBool::new(false));

    let stdout_task = {
        let printed_path = Arc::clone(&printed_path);
        let on_progress = on_progress.clone();
        let on_remux_start = on_remux_start.clone();
        let remux_fired = Arc::clone(&remux_fired);
        tokio::spawn(async move {
            let Some(pipe) = stdout_pipe else {
                return;
            };
            let mut lines = BufReader::new(pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if handle_shared_stream_line(&line, &on_progress, &on_remux_start, &remux_fired) {
                    continue;
                }
                if let Some(raw_path) = line.trim().strip_prefix(FILE_PREFIX) {
                    let trimmed = raw_path.trim();
                    if !trimmed.is_empty() {
                        *printed_path.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(PathBuf::from(trimmed));
                    }
                }
            }
        })
    };

    let stderr_task = {
        let stderr_buf = Arc::clone(&stderr_buf);
        let on_progress = on_progress.clone();
        let on_remux_start = on_remux_start.clone();
        let remux_fired = Arc::clone(&remux_fired);
        tokio::spawn(async move {
            let Some(pipe) = stderr_pipe else {
                return;
            };
            let mut lines = BufReader::new(pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if handle_shared_stream_line(&line, &on_progress, &on_remux_start, &remux_fired) {
                    continue;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let mut guard = stderr_buf.lock().unwrap_or_else(|e| e.into_inner());
                guard.push_line(trimmed);
            }
        })
    };

    let status = tokio::select! {
        wait_res = child.wait() => {
            wait_res.map_err(|err| {
                stdout_task.abort();
                stderr_task.abort();
                AppError::ExternalTool(format!("failed waiting for yt-dlp download: {err}"))
            })?
        }
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            clear_dir_contents(output_dir).await;
            return Err(AppError::Canceled("yt-dlp download canceled".to_owned()));
        }
        _ = tokio::time::sleep(YTDLP_DOWNLOAD_TIMEOUT) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            clear_dir_contents(output_dir).await;
            return Err(AppError::ExternalTool("yt-dlp download timed out".to_owned()));
        }
    };

    let _ = stdout_task.await;
    let _ = stderr_task.await;

    if !status.success() {
        let raw_stderr = stderr_buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .render();
        let excerpt = stderr_excerpt(&raw_stderr);
        let message = if excerpt.is_empty() {
            format!("yt-dlp download exited with status {status}")
        } else {
            format!("yt-dlp download exited with status {status}: {excerpt}")
        };
        return Err(AppError::ExternalTool(message));
    }

    let printed = printed_path
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    resolve_downloaded_file(output_dir, printed).await
}

fn handle_shared_stream_line(
    line: &str,
    on_progress: &Option<ProgressCallback>,
    on_remux_start: &Option<PhaseCallback>,
    remux_fired: &AtomicBool,
) -> bool {
    let trimmed = line.trim();
    if let Some(progress) = parse_ytdlp_progress_line(trimmed) {
        if let Some(cb) = on_progress {
            cb(progress);
        }
        return true;
    }
    if trimmed.starts_with(POST_PREFIX) {
        if !remux_fired.swap(true, Ordering::AcqRel)
            && let Some(cb) = on_remux_start
        {
            cb();
        }
        return true;
    }
    false
}

async fn resolve_downloaded_file(
    output_dir: &Path,
    printed: Option<PathBuf>,
) -> Result<PathBuf, AppError> {
    if let Some(path) = printed
        && path.is_file()
        && is_within_dir(&path, output_dir)
    {
        return Ok(path);
    }

    let mut entries = tokio::fs::read_dir(output_dir).await.map_err(|err| {
        AppError::ExternalTool(format!(
            "failed to read yt-dlp output directory '{}': {err}",
            output_dir.display()
        ))
    })?;

    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".part") || name.ends_with(".ytdl") {
            continue;
        }
        return Ok(path);
    }

    Err(AppError::ExternalTool(
        "yt-dlp completed without producing an output file".to_owned(),
    ))
}

fn is_within_dir(path: &Path, dir: &Path) -> bool {
    let canon_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let canon_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canon_path.starts_with(&canon_dir)
}

async fn clear_dir_contents(dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.is_dir() {
            let _ = tokio::fs::remove_dir_all(&path).await;
        } else {
            let _ = tokio::fs::remove_file(&path).await;
        }
    }
}

async fn run_ytdlp_once(
    ytdlp_path: &str,
    source_url: &str,
    opts: &YtdlpArgOptions<'_>,
    cancel: &CancelToken,
) -> Result<ExtractionResult, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled("yt-dlp extraction canceled".to_owned()));
    }

    let args = build_ytdlp_args(source_url, opts);

    let mut command = crate::tools::new_background_command(ytdlp_path);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = command
        .spawn()
        .map_err(|err| AppError::ExternalTool(format!("failed to spawn yt-dlp: {err}")))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move { read_all_bytes(stdout_pipe).await });
    let stderr_task = tokio::spawn(async move { read_all_bytes(stderr_pipe).await });

    let status = tokio::select! {
        wait_res = child.wait() => {
            wait_res.map_err(|err| {
                stdout_task.abort();
                stderr_task.abort();
                AppError::ExternalTool(format!("failed waiting for yt-dlp: {err}"))
            })?
        }
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AppError::Canceled("yt-dlp extraction canceled".to_owned()));
        }
        _ = tokio::time::sleep(YTDLP_TIMEOUT) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AppError::ExternalTool("yt-dlp extraction timed out".to_owned()));
        }
    };

    let stdout_bytes = stdout_task.await.unwrap_or_default();
    let stderr_bytes = stderr_task.await.unwrap_or_default();

    if !status.success() {
        let stderr_text = String::from_utf8_lossy(&stderr_bytes);
        let excerpt = stderr_excerpt(&stderr_text);
        let message = if excerpt.is_empty() {
            format!("yt-dlp exited with status {status}")
        } else {
            format!("yt-dlp exited with status {status}: {excerpt}")
        };
        return Err(AppError::ExternalTool(message));
    }

    let stdout = String::from_utf8(stdout_bytes).map_err(|err| {
        AppError::ExternalTool(format!("yt-dlp stdout was not valid UTF-8: {err}"))
    })?;

    parse_ytdlp_json(source_url, &stdout)
}

fn resolve_cookie_source(
    cookies: Option<&[CookieItem]>,
    ytdlp_cfg: &YtdlpConfig,
) -> Result<Option<EphemeralCookieFile>, AppError> {
    if let Some(list) = cookies
        && !list.is_empty()
    {
        return Ok(Some(EphemeralCookieFile::create(list)?));
    }
    if let Some(list) = ytdlp_cfg.cookies.as_deref()
        && !list.is_empty()
    {
        return Ok(Some(EphemeralCookieFile::create(list)?));
    }
    Ok(None)
}

fn format_js_runtime(deno_path: &str) -> String {
    let deno_trimmed = deno_path.trim();
    if deno_trimmed.is_empty() || deno_trimmed == "deno" {
        "deno".to_owned()
    } else {
        format!("deno:{deno_trimmed}")
    }
}

fn push_plugin_dirs_arg(args: &mut Vec<OsString>, plugin_dirs: Option<&Path>) {
    if let Some(dir) = plugin_dirs.filter(|p| !p.as_os_str().is_empty()) {
        args.push(OsString::from("--plugin-dirs"));
        args.push(dir.as_os_str().to_os_string());
    }
}

fn push_youtube_extractor_args(
    args: &mut Vec<OsString>,
    pot_provider_url: Option<&str>,
    youtube_player_clients: Option<&str>,
) {
    if let Some(pot_url) = trimmed_non_empty(pot_provider_url) {
        args.push(OsString::from("--extractor-args"));
        args.push(OsString::from(format!(
            "youtubepot-bgutilhttp:base_url={pot_url}"
        )));
    }
    if let Some(clients) = trimmed_non_empty(youtube_player_clients) {
        args.push(OsString::from("--extractor-args"));
        args.push(OsString::from(format!("youtube:player_client={clients}")));
    }
}

fn push_cookie_args(args: &mut Vec<OsString>, cookie_file: Option<&Path>) {
    if let Some(path) = cookie_file {
        args.push(OsString::from("--cookies"));
        args.push(path.as_os_str().to_os_string());
    }
}

fn trimmed_non_empty(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

fn parse_optional_u64_field(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("na") || s.eq_ignore_ascii_case("none") {
        return None;
    }
    if let Ok(v) = s.parse::<u64>() {
        return Some(v);
    }
    let f = s.parse::<f64>().ok()?;
    if f.is_finite() && f >= 0.0 {
        Some(f.round() as u64)
    } else {
        None
    }
}

fn is_ipv4_network_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    [
        "network is unreachable",
        "no route to host",
        "cannot assign requested address",
        "failed to resolve",
        "errno 101",
        "errno 113",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_impersonate_unavailable_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    (lower.contains("impersonate") && lower.contains("not available"))
        || lower.contains("missing dependencies required to support this target")
        || lower.contains("curl_cffi")
}

fn should_retry_with_impersonate(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("your ip address is blocked") {
        return false;
    }
    [
        "403",
        "forbidden",
        "impersonat",
        "cloudflare",
        "blocked",
        "unable to extract",
        "http error 429",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn should_retry_without_cookies(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    ["403", "forbidden", "login", "cookie", "unable to extract"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn choose_cookieless_retry_error(original: AppError, retry: AppError) -> AppError {
    if matches!(retry, AppError::Canceled(_)) {
        return retry;
    }
    let AppError::ExternalTool(ref retry_msg) = retry else {
        return retry;
    };
    let retry_lower = retry_msg.to_ascii_lowercase();
    let retry_is_generic =
        retry_lower.contains("unable to extract") || !retry_lower.contains("error:");
    let retry_is_login_wall = [
        "login required",
        "requiring login",
        "log in for access",
        "log into an account",
        "not be comfortable for some audiences",
    ]
    .iter()
    .any(|needle| retry_lower.contains(needle));

    if retry_is_generic || retry_is_login_wall {
        original
    } else {
        retry
    }
}

struct HeadTailStderr {
    head_limit: usize,
    tail_limit: usize,
    head: String,
    head_chars: usize,
    tail: std::collections::VecDeque<char>,
    truncated: bool,
}

impl HeadTailStderr {
    fn new(head_limit: usize, tail_limit: usize) -> Self {
        Self {
            head_limit,
            tail_limit,
            head: String::new(),
            head_chars: 0,
            tail: std::collections::VecDeque::new(),
            truncated: false,
        }
    }

    fn push_line(&mut self, line: &str) {
        if self.head_chars > 0 {
            self.push_char('\n');
        }
        for ch in line.chars() {
            self.push_char(ch);
        }
    }

    fn push_char(&mut self, ch: char) {
        if self.head_chars < self.head_limit {
            self.head.push(ch);
            self.head_chars += 1;
            return;
        }
        if self.tail_limit == 0 {
            self.truncated = true;
            return;
        }
        if self.tail.len() == self.tail_limit {
            self.tail.pop_front();
            self.truncated = true;
        }
        self.tail.push_back(ch);
    }

    fn render(&self) -> String {
        if self.tail.is_empty() {
            return self.head.clone();
        }
        let mut out = String::with_capacity(self.head.len() + self.tail.len() + 16);
        out.push_str(&self.head);
        if self.truncated {
            out.push_str("\n ... \n");
        }
        for &ch in &self.tail {
            out.push(ch);
        }
        out
    }
}

async fn read_all_bytes<R>(reader: Option<R>) -> Vec<u8>
where
    R: AsyncRead + Unpin,
{
    let Some(mut r) = reader else {
        return Vec::new();
    };
    let mut buf = Vec::new();
    let _ = r.read_to_end(&mut buf).await;
    buf
}

fn stderr_excerpt(stderr: &str) -> String {
    extract_stderr_excerpt(stderr, STDERR_EXCERPT_CHARS)
}

fn resolve_entry(
    entry: &Map<String, Value>,
    title: Option<String>,
    entry_headers: &HashMap<String, String>,
    root_cookies: &[CookieItem],
) -> Result<ExtractedMedia, AppError> {
    let mut entry_inherited_cookies: Vec<CookieItem> = root_cookies
        .iter()
        .filter(|c| !c.domain.trim().is_empty())
        .cloned()
        .collect();
    entry_inherited_cookies.extend(
        parse_cookies_field(entry.get("cookies"))
            .into_iter()
            .filter(|c| !c.domain.trim().is_empty()),
    );

    if let Some(item) =
        resolve_from_requested_formats(entry, &title, entry_headers, &entry_inherited_cookies)
    {
        return Ok(item);
    }

    if let Some(item) =
        resolve_from_entry_url(entry, &title, entry_headers, &entry_inherited_cookies)
    {
        return Ok(item);
    }

    if let Some(item) =
        resolve_from_formats_fallback(entry, &title, entry_headers, &entry_inherited_cookies)
    {
        return Ok(item);
    }

    if let Some(item) =
        resolve_manifest_fallback(entry, &title, entry_headers, &entry_inherited_cookies)
    {
        return Ok(item);
    }

    if entry_has_drm_formats(entry) {
        return Err(AppError::ExternalTool(
            "yt-dlp entry contains only DRM-protected formats".to_owned(),
        ));
    }

    Err(AppError::ExternalTool(
        "yt-dlp entry contains no downloadable http(s) or manifest media URL".to_owned(),
    ))
}

fn resolve_from_requested_formats(
    entry: &Map<String, Value>,
    title: &Option<String>,
    entry_headers: &HashMap<String, String>,
    inherited_cookies: &[CookieItem],
) -> Option<ExtractedMedia> {
    let formats = entry.get("requested_formats").and_then(Value::as_array)?;
    let objs: Vec<&Map<String, Value>> = formats.iter().filter_map(Value::as_object).collect();
    if objs.is_empty() {
        return None;
    }

    let entry_avail = extract_available_at(entry);
    let max_avail = objs
        .iter()
        .filter_map(|fmt| extract_available_at(fmt))
        .chain(entry_avail)
        .max();

    // If any selected format uses JSON fragments (or cannot be mapped cleanly to a direct/manifest
    // track without dropping audio/video), hand the job off to yt-dlp's native downloader.
    let any_json_fragments = objs.iter().any(|fmt| is_json_fragments_format(fmt));
    if any_json_fragments {
        return Some(build_ytdlp_native_item(
            objs[0],
            title,
            entry_headers,
            inherited_cookies,
            max_avail,
        ));
    }

    let video_fmt = objs
        .iter()
        .copied()
        .find(|fmt| is_present_codec(fmt.get("vcodec")));
    let audio_fmt = objs
        .iter()
        .copied()
        .find(|fmt| is_present_codec(fmt.get("acodec")) && is_none_codec(fmt.get("vcodec")));

    if let (Some(v), Some(a)) = (video_fmt, audio_fmt) {
        let Some(primary) =
            build_any_track(entry, v, MediaKind::Video, entry_headers, inherited_cookies)
        else {
            return Some(build_ytdlp_native_item(
                v,
                title,
                entry_headers,
                inherited_cookies,
                max_avail,
            ));
        };
        let Some(audio) =
            build_any_track(entry, a, MediaKind::Audio, entry_headers, inherited_cookies)
        else {
            return Some(build_ytdlp_native_item(
                v,
                title,
                entry_headers,
                inherited_cookies,
                max_avail,
            ));
        };
        let output_ext = choose_remux_container(&primary.ext, &audio.ext);
        let avail = extract_available_at(v)
            .into_iter()
            .chain(extract_available_at(a))
            .chain(entry_avail)
            .max();
        return Some(ExtractedMedia {
            kind: MediaKind::Video,
            title: title.clone(),
            filename_stem: String::new(),
            primary,
            audio: Some(audio),
            output_ext,
            available_at_epoch_secs: avail,
            requires_ytdlp_downloader: false,
            strip_audio: false,
            force_keyframes_at_cuts: false,
        });
    }

    let single = objs[0];
    let kind = detect_format_kind(single);
    let Some(primary) = build_any_track(entry, single, kind, entry_headers, inherited_cookies)
    else {
        return Some(build_ytdlp_native_item(
            single,
            title,
            entry_headers,
            inherited_cookies,
            max_avail,
        ));
    };
    let output_ext = primary.ext.clone();
    Some(ExtractedMedia {
        kind,
        title: title.clone(),
        filename_stem: String::new(),
        primary,
        audio: None,
        output_ext,
        available_at_epoch_secs: extract_available_at(single).or(entry_avail),
        requires_ytdlp_downloader: false,
        strip_audio: false,
        force_keyframes_at_cuts: false,
    })
}

fn build_ytdlp_native_item(
    fmt: &Map<String, Value>,
    title: &Option<String>,
    entry_headers: &HashMap<String, String>,
    inherited_cookies: &[CookieItem],
    available_at_epoch_secs: Option<i64>,
) -> ExtractedMedia {
    let url = fmt
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let kind = detect_format_kind(fmt);
    let ext = resolve_ext(fmt, &url, kind);
    let mut headers = merge_headers(entry_headers, fmt.get("http_headers"));
    if !url.is_empty() {
        apply_ytdlp_cookies_to_headers(&mut headers, &url, inherited_cookies, fmt.get("cookies"));
    }
    ExtractedMedia {
        kind,
        title: title.clone(),
        filename_stem: String::new(),
        primary: ExtractedTrack {
            url,
            ext: ext.clone(),
            headers,
            delivery: TrackDelivery::DirectHttp,
            mirrors: Vec::new(),
            vcodec: extract_codec(fmt.get("vcodec")),
            acodec: extract_codec(fmt.get("acodec")),
        },
        audio: None,
        output_ext: ext,
        available_at_epoch_secs,
        requires_ytdlp_downloader: true,
        strip_audio: false,
        force_keyframes_at_cuts: false,
    }
}

fn resolve_from_entry_url(
    entry: &Map<String, Value>,
    title: &Option<String>,
    entry_headers: &HashMap<String, String>,
    inherited_cookies: &[CookieItem],
) -> Option<ExtractedMedia> {
    if is_json_fragments_format(entry) {
        let avail = extract_available_at(entry);
        return Some(build_ytdlp_native_item(
            entry,
            title,
            entry_headers,
            inherited_cookies,
            avail,
        ));
    }

    if !is_direct_format(entry) {
        return None;
    }
    let url = entry.get("url").and_then(Value::as_str)?;

    let ext = resolve_ext(entry, url, MediaKind::Video);
    let kind = if is_none_codec(entry.get("vcodec")) && is_present_codec(entry.get("acodec")) {
        MediaKind::Audio
    } else if is_image_ext(&ext) {
        MediaKind::Image
    } else {
        MediaKind::Video
    };

    let final_ext = if entry.get("ext").and_then(Value::as_str).is_some() {
        ext
    } else {
        infer_extension_from_url(url, kind)
    };

    let mut headers = entry_headers.clone();
    apply_ytdlp_cookies_to_headers(&mut headers, url, inherited_cookies, entry.get("cookies"));

    let mirrors = collect_identical_mirrors(
        entry,
        entry,
        url,
        &final_ext,
        kind,
        entry_headers,
        inherited_cookies,
    );

    let primary = ExtractedTrack {
        url: url.to_owned(),
        ext: final_ext.clone(),
        headers,
        delivery: TrackDelivery::DirectHttp,
        mirrors,
        vcodec: extract_codec(entry.get("vcodec")),
        acodec: extract_codec(entry.get("acodec")),
    };

    Some(ExtractedMedia {
        kind,
        title: title.clone(),
        filename_stem: String::new(),
        primary,
        audio: None,
        output_ext: final_ext,
        available_at_epoch_secs: extract_available_at(entry),
        requires_ytdlp_downloader: false,
        strip_audio: false,
        force_keyframes_at_cuts: false,
    })
}

fn resolve_from_formats_fallback(
    entry: &Map<String, Value>,
    title: &Option<String>,
    entry_headers: &HashMap<String, String>,
    inherited_cookies: &[CookieItem],
) -> Option<ExtractedMedia> {
    let formats = entry.get("formats").and_then(Value::as_array)?;
    let candidates: Vec<&Map<String, Value>> = formats
        .iter()
        .filter_map(Value::as_object)
        .filter(|fmt| is_direct_format(fmt))
        .collect();

    if candidates.is_empty() {
        return None;
    }

    let entry_avail = extract_available_at(entry);

    let best_progressive = candidates
        .iter()
        .copied()
        .filter(|fmt| is_present_codec(fmt.get("vcodec")) && is_present_codec(fmt.get("acodec")))
        .max_by_key(|fmt| format_rank(fmt));

    let best_video_only = candidates
        .iter()
        .copied()
        .filter(|fmt| is_present_codec(fmt.get("vcodec")) && is_none_codec(fmt.get("acodec")))
        .max_by_key(|fmt| format_rank(fmt));

    let best_audio_only = candidates
        .iter()
        .copied()
        .filter(|fmt| is_present_codec(fmt.get("acodec")) && is_none_codec(fmt.get("vcodec")))
        .max_by_key(|fmt| audio_format_rank(fmt));

    if let (Some(v), Some(a)) = (best_video_only, best_audio_only) {
        let use_split = match best_progressive {
            Some(prog) => format_height(v) > format_height(prog),
            None => true,
        };
        if use_split {
            let primary =
                build_direct_track(entry, v, MediaKind::Video, entry_headers, inherited_cookies)?;
            let audio =
                build_direct_track(entry, a, MediaKind::Audio, entry_headers, inherited_cookies)?;
            let output_ext = choose_remux_container(&primary.ext, &audio.ext);
            let avail = extract_available_at(v)
                .into_iter()
                .chain(extract_available_at(a))
                .chain(entry_avail)
                .max();
            return Some(ExtractedMedia {
                kind: MediaKind::Video,
                title: title.clone(),
                filename_stem: String::new(),
                primary,
                audio: Some(audio),
                output_ext,
                available_at_epoch_secs: avail,
                requires_ytdlp_downloader: false,
                strip_audio: false,
                force_keyframes_at_cuts: false,
            });
        }
    }

    if let Some(prog) = best_progressive {
        let primary =
            build_direct_track(entry, prog, MediaKind::Video, entry_headers, inherited_cookies)?;
        let output_ext = primary.ext.clone();
        return Some(ExtractedMedia {
            kind: MediaKind::Video,
            title: title.clone(),
            filename_stem: String::new(),
            primary,
            audio: None,
            output_ext,
            available_at_epoch_secs: extract_available_at(prog).or(entry_avail),
            requires_ytdlp_downloader: false,
            strip_audio: false,
            force_keyframes_at_cuts: false,
        });
    }

    if let Some(v) = best_video_only {
        let primary =
            build_direct_track(entry, v, MediaKind::Video, entry_headers, inherited_cookies)?;
        let output_ext = primary.ext.clone();
        return Some(ExtractedMedia {
            kind: MediaKind::Video,
            title: title.clone(),
            filename_stem: String::new(),
            primary,
            audio: None,
            output_ext,
            available_at_epoch_secs: extract_available_at(v).or(entry_avail),
            requires_ytdlp_downloader: false,
            strip_audio: false,
            force_keyframes_at_cuts: false,
        });
    }

    if let Some(a) = best_audio_only {
        let primary =
            build_direct_track(entry, a, MediaKind::Audio, entry_headers, inherited_cookies)?;
        let output_ext = primary.ext.clone();
        return Some(ExtractedMedia {
            kind: MediaKind::Audio,
            title: title.clone(),
            filename_stem: String::new(),
            primary,
            audio: None,
            output_ext,
            available_at_epoch_secs: extract_available_at(a).or(entry_avail),
            requires_ytdlp_downloader: false,
            strip_audio: false,
            force_keyframes_at_cuts: false,
        });
    }

    None
}

fn resolve_manifest_fallback(
    entry: &Map<String, Value>,
    title: &Option<String>,
    entry_headers: &HashMap<String, String>,
    inherited_cookies: &[CookieItem],
) -> Option<ExtractedMedia> {
    let mut candidates: Vec<&Map<String, Value>> = Vec::new();

    if let Some(formats) = entry.get("formats").and_then(Value::as_array) {
        candidates.extend(
            formats
                .iter()
                .filter_map(Value::as_object)
                .filter(|fmt| is_manifest_format(fmt)),
        );
    }

    if let Some(requested) = entry.get("requested_formats").and_then(Value::as_array) {
        candidates.extend(
            requested
                .iter()
                .filter_map(Value::as_object)
                .filter(|fmt| is_manifest_format(fmt)),
        );
    }

    if is_manifest_format(entry) {
        candidates.push(entry);
    }

    if candidates.is_empty() {
        return None;
    }

    let entry_avail = extract_available_at(entry);

    let best_muxed = candidates
        .iter()
        .copied()
        .filter(|fmt| is_present_codec(fmt.get("vcodec")) && is_present_codec(fmt.get("acodec")))
        .max_by_key(|fmt| format_rank(fmt));

    let best_video_only = candidates
        .iter()
        .copied()
        .filter(|fmt| is_present_codec(fmt.get("vcodec")) && is_none_codec(fmt.get("acodec")))
        .max_by_key(|fmt| format_rank(fmt));

    let best_audio_only = candidates
        .iter()
        .copied()
        .filter(|fmt| is_present_codec(fmt.get("acodec")) && !is_present_codec(fmt.get("vcodec")))
        .max_by_key(|fmt| audio_format_rank(fmt));

    if let (Some(v), Some(a)) = (best_video_only, best_audio_only) {
        let use_split = match best_muxed {
            Some(mux) => format_height(v) > format_height(mux),
            None => true,
        };
        if use_split {
            let primary =
                build_manifest_track(v, MediaKind::Video, entry_headers, inherited_cookies)?;
            let audio =
                build_manifest_track(a, MediaKind::Audio, entry_headers, inherited_cookies)?;
            let avail = extract_available_at(v)
                .into_iter()
                .chain(extract_available_at(a))
                .chain(entry_avail)
                .max();
            return Some(ExtractedMedia {
                kind: MediaKind::Video,
                title: title.clone(),
                filename_stem: String::new(),
                primary,
                audio: Some(audio),
                output_ext: "mp4".to_owned(),
                available_at_epoch_secs: avail,
                requires_ytdlp_downloader: false,
                strip_audio: false,
                force_keyframes_at_cuts: false,
            });
        }
    }

    let best = best_muxed.or_else(|| {
        candidates.into_iter().max_by_key(|fmt| {
            let has_video = u8::from(!is_none_codec(fmt.get("vcodec")));
            let has_audio = u8::from(is_present_codec(fmt.get("acodec")));
            let (healthy, height, tbr, filesize) = format_rank(fmt);
            (healthy, has_video, has_audio, height, tbr, filesize)
        })
    })?;

    let kind = if is_none_codec(best.get("vcodec")) && is_present_codec(best.get("acodec")) {
        MediaKind::Audio
    } else {
        MediaKind::Video
    };
    let primary = build_manifest_track(best, kind, entry_headers, inherited_cookies)?;
    let output_ext = primary.ext.clone();

    Some(ExtractedMedia {
        kind,
        title: title.clone(),
        filename_stem: String::new(),
        primary,
        audio: None,
        output_ext,
        available_at_epoch_secs: extract_available_at(best).or(entry_avail),
        requires_ytdlp_downloader: false,
        strip_audio: false,
        force_keyframes_at_cuts: false,
    })
}

fn build_any_track(
    entry: &Map<String, Value>,
    fmt: &Map<String, Value>,
    kind: MediaKind,
    entry_headers: &HashMap<String, String>,
    inherited_cookies: &[CookieItem],
) -> Option<ExtractedTrack> {
    if is_direct_format(fmt) {
        build_direct_track(entry, fmt, kind, entry_headers, inherited_cookies)
    } else if is_manifest_format(fmt) {
        build_manifest_track(fmt, kind, entry_headers, inherited_cookies)
    } else {
        None
    }
}

fn build_direct_track(
    entry: &Map<String, Value>,
    fmt: &Map<String, Value>,
    kind: MediaKind,
    entry_headers: &HashMap<String, String>,
    inherited_cookies: &[CookieItem],
) -> Option<ExtractedTrack> {
    let url = fmt.get("url").and_then(Value::as_str)?;
    if !is_http_url(url) {
        return None;
    }
    let ext = resolve_ext(fmt, url, kind);
    let mut headers = merge_headers(entry_headers, fmt.get("http_headers"));
    apply_ytdlp_cookies_to_headers(&mut headers, url, inherited_cookies, fmt.get("cookies"));
    let mirrors = collect_identical_mirrors(
        entry,
        fmt,
        url,
        &ext,
        kind,
        entry_headers,
        inherited_cookies,
    );
    Some(ExtractedTrack {
        url: url.to_owned(),
        ext,
        headers,
        delivery: TrackDelivery::DirectHttp,
        mirrors,
        vcodec: extract_codec(fmt.get("vcodec")),
        acodec: extract_codec(fmt.get("acodec")),
    })
}

fn build_manifest_track(
    fmt: &Map<String, Value>,
    kind: MediaKind,
    entry_headers: &HashMap<String, String>,
    inherited_cookies: &[CookieItem],
) -> Option<ExtractedTrack> {
    let url = fmt.get("url").and_then(Value::as_str)?;
    if !is_http_url(url) {
        return None;
    }
    let ext = if kind == MediaKind::Audio {
        "m4a".to_owned()
    } else {
        "mp4".to_owned()
    };
    let mut headers = merge_headers(entry_headers, fmt.get("http_headers"));
    apply_ytdlp_cookies_to_headers(&mut headers, url, inherited_cookies, fmt.get("cookies"));
    Some(ExtractedTrack {
        url: url.to_owned(),
        ext,
        headers,
        delivery: TrackDelivery::ManifestFfmpeg,
        mirrors: Vec::new(),
        vcodec: extract_codec(fmt.get("vcodec")),
        acodec: extract_codec(fmt.get("acodec")),
    })
}

fn collect_identical_mirrors(
    entry: &Map<String, Value>,
    selected_fmt: &Map<String, Value>,
    selected_url: &str,
    primary_ext: &str,
    kind: MediaKind,
    entry_headers: &HashMap<String, String>,
    inherited_cookies: &[CookieItem],
) -> Vec<TrackMirror> {
    let Some(formats) = entry.get("formats").and_then(Value::as_array) else {
        return Vec::new();
    };
    let selected_host = extract_url_host(selected_url).unwrap_or_default();
    let selected_filesize = selected_fmt
        .get("filesize")
        .and_then(Value::as_u64)
        .filter(|&sz| sz > 0);
    let selected_stem = selected_fmt
        .get("format_id")
        .and_then(Value::as_str)
        .and_then(mirror_format_stem);
    let selected_height = format_height(selected_fmt);
    let selected_width = selected_fmt
        .get("width")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let selected_tbr = selected_fmt
        .get("tbr")
        .and_then(Value::as_f64)
        .map(|v| v.max(0.0).round() as u64);

    let mut seen_hosts = Vec::new();
    if !selected_host.is_empty() {
        seen_hosts.push(selected_host);
    }

    let mut mirrors = Vec::new();
    for cand in formats.iter().filter_map(Value::as_object) {
        if mirrors.len() >= MAX_TRACK_MIRRORS {
            break;
        }
        if !is_direct_format(cand) || !format_is_healthy(cand) {
            continue;
        }
        let Some(cand_url) = cand.get("url").and_then(Value::as_str) else {
            continue;
        };
        if cand_url == selected_url {
            continue;
        }
        let Some(cand_host) = extract_url_host(cand_url) else {
            continue;
        };
        if seen_hosts.iter().any(|h| h == &cand_host) {
            continue;
        }

        if resolve_ext(cand, cand_url, kind) != primary_ext {
            continue;
        }
        if !codec_matches(selected_fmt.get("vcodec"), cand.get("vcodec"))
            || !codec_matches(selected_fmt.get("acodec"), cand.get("acodec"))
        {
            continue;
        }

        let cand_height = format_height(cand);
        if selected_height > 0 && cand_height != selected_height {
            continue;
        }
        let cand_width = cand.get("width").and_then(Value::as_u64).unwrap_or(0);
        if selected_width > 0 && cand_width > 0 && cand_width != selected_width {
            continue;
        }

        let filesize_matches = selected_filesize.is_some()
            && cand
                .get("filesize")
                .and_then(Value::as_u64)
                .filter(|&sz| sz > 0)
                == selected_filesize;
        let cand_tbr = cand
            .get("tbr")
            .and_then(Value::as_f64)
            .map(|v| v.max(0.0).round() as u64);
        let tbr_close = match (selected_tbr, cand_tbr) {
            (Some(a), Some(b)) => a.abs_diff(b) <= 1,
            _ => true,
        };
        let stem_matches = selected_stem.is_some()
            && cand
                .get("format_id")
                .and_then(Value::as_str)
                .and_then(mirror_format_stem)
                == selected_stem
            && tbr_close;

        if !filesize_matches && !stem_matches {
            continue;
        }

        let mut headers = merge_headers(entry_headers, cand.get("http_headers"));
        apply_ytdlp_cookies_to_headers(
            &mut headers,
            cand_url,
            inherited_cookies,
            cand.get("cookies"),
        );
        seen_hosts.push(cand_host);
        mirrors.push(TrackMirror {
            url: cand_url.to_owned(),
            headers,
        });
    }

    mirrors
}

fn codec_matches(a: Option<&Value>, b: Option<&Value>) -> bool {
    let norm = |v: Option<&Value>| -> Option<String> {
        let s = v.and_then(Value::as_str)?.trim().to_ascii_lowercase();
        if s.is_empty() || s == "none" {
            None
        } else {
            Some(s)
        }
    };
    norm(a) == norm(b)
}

fn mirror_format_stem(format_id: &str) -> Option<&str> {
    let trimmed = format_id.trim();
    let (prefix, suffix) = trimmed.rsplit_once('-')?;
    if !prefix.is_empty()
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
    {
        Some(prefix)
    } else {
        None
    }
}

fn parse_cookies_field(val: Option<&Value>) -> Vec<CookieItem> {
    val.and_then(Value::as_str)
        .map(parse_ytdlp_cookies)
        .unwrap_or_default()
}

fn apply_ytdlp_cookies_to_headers(
    headers: &mut HashMap<String, String>,
    track_url: &str,
    inherited_cookies: &[CookieItem],
    own_cookies_val: Option<&Value>,
) {
    if headers.keys().any(|k| k.eq_ignore_ascii_case("cookie")) {
        return;
    }

    let mut candidates: Vec<CookieItem> = inherited_cookies
        .iter()
        .filter(|c| !c.domain.trim().is_empty())
        .cloned()
        .collect();

    let host_fallback = extract_url_host(track_url).unwrap_or_default();
    for mut cookie in parse_cookies_field(own_cookies_val) {
        if cookie.domain.trim().is_empty() {
            cookie.domain = host_fallback.clone();
        }
        if !cookie.domain.trim().is_empty() {
            candidates.push(cookie);
        }
    }

    if let Some(cookie_header) = build_cookie_header_for_url(&candidates, track_url) {
        headers.insert("Cookie".to_owned(), cookie_header);
    }
}

fn resolve_ext(obj: &Map<String, Value>, url: &str, kind: MediaKind) -> String {
    if let Some(ext) = obj.get("ext").and_then(Value::as_str) {
        let lower = ext.trim().to_ascii_lowercase();
        if is_known_media_ext(&lower) {
            return lower;
        }
    }
    infer_extension_from_url(url, kind)
}

fn detect_format_kind(fmt: &Map<String, Value>) -> MediaKind {
    if is_none_codec(fmt.get("vcodec")) && is_present_codec(fmt.get("acodec")) {
        return MediaKind::Audio;
    }
    if let Some(ext) = fmt.get("ext").and_then(Value::as_str)
        && is_image_ext(ext)
    {
        return MediaKind::Image;
    }
    if let Some(url) = fmt.get("url").and_then(Value::as_str)
        && is_image_ext(&infer_extension_from_url(url, MediaKind::Unknown))
    {
        return MediaKind::Image;
    }
    MediaKind::Video
}

fn is_drm_format(fmt: &Map<String, Value>) -> bool {
    fmt.get("has_drm") == Some(&Value::Bool(true))
}

fn entry_has_drm_formats(entry: &Map<String, Value>) -> bool {
    if is_drm_format(entry) {
        return true;
    }
    for key in ["formats", "requested_formats"] {
        if let Some(arr) = entry.get(key).and_then(Value::as_array)
            && arr.iter().filter_map(Value::as_object).any(is_drm_format)
        {
            return true;
        }
    }
    false
}

fn is_storyboard_or_ignored(fmt: &Map<String, Value>) -> bool {
    if is_drm_format(fmt) {
        return true;
    }
    if let Some(proto) = fmt.get("protocol").and_then(Value::as_str)
        && proto.eq_ignore_ascii_case("mhtml")
    {
        return true;
    }
    if let Some(vcodec) = fmt.get("vcodec").and_then(Value::as_str)
        && vcodec.eq_ignore_ascii_case("images")
    {
        return true;
    }
    false
}

fn is_json_fragments_format(fmt: &Map<String, Value>) -> bool {
    let is_dash_segments = fmt
        .get("protocol")
        .and_then(Value::as_str)
        .is_some_and(|p| p.eq_ignore_ascii_case("http_dash_segments"));
    if !is_dash_segments {
        return false;
    }
    let has_fragments = fmt
        .get("fragments")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if !has_fragments {
        return false;
    }
    match fmt.get("url").and_then(Value::as_str) {
        Some(url) => {
            let clean = strip_query_and_fragment(url).to_ascii_lowercase();
            !clean.ends_with(".mpd") && !clean.ends_with(".m3u8")
        }
        None => true,
    }
}

fn is_direct_format(fmt: &Map<String, Value>) -> bool {
    if is_storyboard_or_ignored(fmt) || is_json_fragments_format(fmt) {
        return false;
    }
    let Some(url) = fmt.get("url").and_then(Value::as_str) else {
        return false;
    };
    if !is_http_url(url) {
        return false;
    }

    match fmt.get("protocol").and_then(Value::as_str) {
        Some(proto) => matches!(proto.to_ascii_lowercase().as_str(), "https" | "http"),
        None => {
            let clean = strip_query_and_fragment(url).to_ascii_lowercase();
            !clean.ends_with(".m3u8") && !clean.ends_with(".mpd")
        }
    }
}

fn is_manifest_format(fmt: &Map<String, Value>) -> bool {
    if is_drm_format(fmt) || is_json_fragments_format(fmt) {
        return false;
    }
    let Some(url) = fmt.get("url").and_then(Value::as_str) else {
        return false;
    };
    if !is_http_url(url) {
        return false;
    }

    if let Some(proto) = fmt.get("protocol").and_then(Value::as_str)
        && matches!(
            proto.to_ascii_lowercase().as_str(),
            "m3u8" | "m3u8_native" | "http_dash_segments"
        )
    {
        return true;
    }

    let clean = strip_query_and_fragment(url).to_ascii_lowercase();
    clean.ends_with(".m3u8") || clean.ends_with(".mpd")
}

fn is_none_codec(val: Option<&Value>) -> bool {
    val.and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("none"))
}

fn is_present_codec(val: Option<&Value>) -> bool {
    val.and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("none"))
}

fn extract_codec(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
        .map(str::to_owned)
}

fn extract_language_preference(fmt: &Map<String, Value>) -> i64 {
    fmt.get("language_preference")
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

fn is_audio_description(
    fmt: &Map<String, Value>,
    language: Option<&str>,
    note: Option<&str>,
) -> bool {
    if extract_language_preference(fmt) <= -10 {
        return true;
    }
    if language.is_some_and(|l| l.trim().to_ascii_lowercase().ends_with("-desc")) {
        return true;
    }
    note.is_some_and(|n| {
        let lower = n.to_ascii_lowercase();
        lower.contains("descriptive") || lower.contains("audio description")
    })
}

fn is_original_audio(lang_pref: i64, note: Option<&str>) -> bool {
    lang_pref >= 10 || note.is_some_and(|n| n.to_ascii_lowercase().contains("original"))
}

fn audio_format_rank(fmt: &Map<String, Value>) -> (bool, bool, i64, u64, u64) {
    let healthy = format_is_healthy(fmt);
    let lang_pref = extract_language_preference(fmt);
    let language = fmt.get("language").and_then(Value::as_str);
    let note = fmt.get("format_note").and_then(Value::as_str);
    let is_audio_desc = is_audio_description(fmt, language, note);
    let tbr = fmt
        .get("tbr")
        .and_then(Value::as_f64)
        .map(|v| v.max(0.0).round() as u64)
        .unwrap_or(0);
    let filesize = fmt
        .get("filesize")
        .or_else(|| fmt.get("filesize_approx"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    (healthy, !is_audio_desc, lang_pref, tbr, filesize)
}

fn extract_available_at(obj: &Map<String, Value>) -> Option<i64> {
    let val = obj.get("available_at")?;
    let secs = if let Some(i) = val.as_i64() {
        i
    } else {
        let f = val.as_f64()?;
        if !f.is_finite() {
            return None;
        }
        f.ceil() as i64
    };
    (secs > 0).then_some(secs)
}

fn format_height(fmt: &Map<String, Value>) -> u64 {
    fmt.get("height").and_then(Value::as_u64).unwrap_or(0)
}

fn format_is_healthy(fmt: &Map<String, Value>) -> bool {
    let Some(note) = fmt.get("format_note").and_then(Value::as_str) else {
        return true;
    };
    let upper = note.to_ascii_uppercase();
    !upper.contains("MISSING POT")
        && !upper.contains("DAMAGED")
        && !upper.contains("UNPLAYABLE")
        && !upper.contains("WATERMARK")
}

fn format_rank(fmt: &Map<String, Value>) -> (bool, u64, u64, u64) {
    let healthy = format_is_healthy(fmt);
    let height = format_height(fmt);
    let tbr = fmt
        .get("tbr")
        .and_then(Value::as_f64)
        .map(|v| v.max(0.0).round() as u64)
        .unwrap_or(0);
    let filesize = fmt
        .get("filesize")
        .or_else(|| fmt.get("filesize_approx"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    (healthy, height, tbr, filesize)
}

fn non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn extract_headers(val: Option<&Value>) -> HashMap<String, String> {
    let mut headers = HashMap::new();
    if let Some(map) = val.and_then(Value::as_object) {
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                headers.insert(k.clone(), s.to_owned());
            }
        }
    }
    headers
}

fn merge_headers(
    base: &HashMap<String, String>,
    overlay: Option<&Value>,
) -> HashMap<String, String> {
    let mut merged = base.clone();
    if let Some(map) = overlay.and_then(Value::as_object) {
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                merged.insert(k.clone(), s.to_owned());
            }
        }
    }
    merged
}

pub async fn inspect_with_ytdlp(
    ytdlp_path: &str,
    deno_path: &str,
    source_url: &str,
    cookies: Option<&[CookieItem]>,
    ytdlp_cfg: &YtdlpConfig,
    transport: Option<&TransportPool>,
    cancel: CancelToken,
) -> Result<(InspectResult, String), AppError> {
    if !is_http_url(source_url) {
        return Err(AppError::BadRequest(format!(
            "invalid source URL: {source_url}"
        )));
    }
    if cancel.is_canceled() {
        return Err(AppError::Canceled("yt-dlp inspection canceled".to_owned()));
    }

    let platform = detect_platform(source_url);
    let is_youtube = platform == Platform::Youtube;
    let host = safe_url_host(source_url);
    let hint_impersonate = !is_youtube && transport.is_some_and(|t| t.host_needs_impersonate(host));
    let has_request_cookies = cookies.is_some_and(|c| !c.is_empty());
    let force_ipv4 = is_youtube;

    let cookie_file = resolve_cookie_source(cookies, ytdlp_cfg)?;
    let cookie_path = cookie_file.as_ref().map(EphemeralCookieFile::path);

    let base_opts = YtdlpArgOptions {
        deno_path,
        cookie_file: cookie_path,
        impersonate: hint_impersonate,
        force_ipv4,
        pot_provider_url: ytdlp_cfg.pot_provider_url.as_deref(),
        plugin_dirs: ytdlp_cfg.ytdlp_plugin_dirs.as_deref(),
        youtube_player_clients: ytdlp_cfg.youtube_player_clients.as_deref(),
    };

    let mut impersonate_available = true;

    let mut last_err = match run_ytdlp_inspect_raw(ytdlp_path, source_url, &base_opts, &cancel).await {
        Ok(raw) => {
            let parsed = parse_ytdlp_inspect_json(source_url, &raw)?;
            return Ok((parsed, raw));
        }
        Err(err) => err,
    };

    if hint_impersonate
        && let AppError::ExternalTool(ref msg) = last_err
        && !cancel.is_canceled()
        && is_impersonate_unavailable_error(msg)
    {
        impersonate_available = false;
        let plain_opts = YtdlpArgOptions {
            impersonate: false,
            ..base_opts.clone()
        };
        match run_ytdlp_inspect_raw(ytdlp_path, source_url, &plain_opts, &cancel).await {
            Ok(raw) => {
                let parsed = parse_ytdlp_inspect_json(source_url, &raw)?;
                return Ok((parsed, raw));
            }
            Err(err) => last_err = err,
        }
    }

    if force_ipv4
        && let AppError::ExternalTool(ref msg) = last_err
        && !cancel.is_canceled()
        && is_ipv4_network_error(msg)
    {
        let retry_opts = YtdlpArgOptions {
            force_ipv4: false,
            ..base_opts.clone()
        };
        match run_ytdlp_inspect_raw(ytdlp_path, source_url, &retry_opts, &cancel).await {
            Ok(raw) => {
                let parsed = parse_ytdlp_inspect_json(source_url, &raw)?;
                return Ok((parsed, raw));
            }
            Err(err) => last_err = err,
        }
    }

    if !is_youtube
        && !hint_impersonate
        && impersonate_available
        && let AppError::ExternalTool(ref msg) = last_err
        && !cancel.is_canceled()
        && should_retry_with_impersonate(msg)
    {
        let imp_opts = YtdlpArgOptions {
            impersonate: true,
            ..base_opts.clone()
        };
        match run_ytdlp_inspect_raw(ytdlp_path, source_url, &imp_opts, &cancel).await {
            Ok(raw) => {
                if let Some(t) = transport {
                    t.mark_host_needs_impersonate(host);
                }
                let parsed = parse_ytdlp_inspect_json(source_url, &raw)?;
                return Ok((parsed, raw));
            }
            Err(AppError::ExternalTool(ref imp_msg))
                if is_impersonate_unavailable_error(imp_msg) =>
            {
                impersonate_available = false;
            }
            Err(err) => last_err = err,
        }
    }

    if let AppError::ExternalTool(ref msg) = last_err
        && !cancel.is_canceled()
        && platform == Platform::Tiktok
        && has_request_cookies
        && should_retry_without_cookies(msg)
    {
        let cookieless_opts = YtdlpArgOptions {
            cookie_file: None,
            impersonate: impersonate_available,
            ..base_opts.clone()
        };
        match run_ytdlp_inspect_raw(ytdlp_path, source_url, &cookieless_opts, &cancel).await {
            Ok(raw) => {
                if impersonate_available
                    && let Some(t) = transport
                {
                    t.mark_host_needs_impersonate(host);
                }
                let parsed = parse_ytdlp_inspect_json(source_url, &raw)?;
                return Ok((parsed, raw));
            }
            Err(AppError::ExternalTool(ref imp_msg))
                if impersonate_available
                    && !cancel.is_canceled()
                    && is_impersonate_unavailable_error(imp_msg) =>
            {
                let plain_cookieless_opts = YtdlpArgOptions {
                    cookie_file: None,
                    impersonate: false,
                    ..base_opts
                };
                let raw = match run_ytdlp_inspect_raw(
                    ytdlp_path,
                    source_url,
                    &plain_cookieless_opts,
                    &cancel,
                )
                .await
                {
                    Ok(raw) => raw,
                    Err(retry_err) => return Err(choose_cookieless_retry_error(last_err, retry_err)),
                };
                let parsed = parse_ytdlp_inspect_json(source_url, &raw)?;
                return Ok((parsed, raw));
            }
            Err(retry_err) => return Err(choose_cookieless_retry_error(last_err, retry_err)),
        }
    }

    Err(last_err)
}

async fn run_ytdlp_inspect_raw(
    ytdlp_path: &str,
    source_url: &str,
    opts: &YtdlpArgOptions<'_>,
    cancel: &CancelToken,
) -> Result<String, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled("yt-dlp inspection canceled".to_owned()));
    }

    let args = build_ytdlp_inspect_args(source_url, opts);

    let mut command = crate::tools::new_background_command(ytdlp_path);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = command
        .spawn()
        .map_err(|err| AppError::ExternalTool(format!("failed to spawn yt-dlp: {err}")))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move { read_all_bytes(stdout_pipe).await });
    let stderr_task = tokio::spawn(async move { read_all_bytes(stderr_pipe).await });

    let status = tokio::select! {
        wait_res = child.wait() => {
            wait_res.map_err(|err| {
                stdout_task.abort();
                stderr_task.abort();
                AppError::ExternalTool(format!("failed waiting for yt-dlp: {err}"))
            })?
        }
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AppError::Canceled("yt-dlp inspection canceled".to_owned()));
        }
        _ = tokio::time::sleep(YTDLP_TIMEOUT) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AppError::ExternalTool("yt-dlp inspection timed out".to_owned()));
        }
    };

    let stdout_bytes = stdout_task.await.unwrap_or_default();
    let stderr_bytes = stderr_task.await.unwrap_or_default();

    if !status.success() {
        let stderr_text = String::from_utf8_lossy(&stderr_bytes);
        let excerpt = stderr_excerpt(&stderr_text);
        let message = if excerpt.is_empty() {
            format!("yt-dlp exited with status {status}")
        } else {
            format!("yt-dlp exited with status {status}: {excerpt}")
        };
        return Err(AppError::ExternalTool(message));
    }

    String::from_utf8(stdout_bytes)
        .map_err(|err| AppError::ExternalTool(format!("yt-dlp stdout was not valid UTF-8: {err}")))
}

pub fn parse_ytdlp_inspect_json(
    source_url: &str,
    raw_json: &str,
) -> Result<InspectResult, AppError> {
    let root: Value = serde_json::from_str(raw_json)
        .map_err(|err| AppError::ExternalTool(format!("failed to parse yt-dlp JSON: {err}")))?;
    let root_obj = root
        .as_object()
        .ok_or_else(|| AppError::ExternalTool("yt-dlp JSON root must be an object".to_owned()))?;

    if let Some(msg) = is_active_or_upcoming_live(root_obj) {
        return Err(AppError::ExternalTool(msg.to_owned()));
    }

    let root_title = non_empty_str(root_obj.get("title"));
    let root_headers = extract_headers(root_obj.get("http_headers"));
    let root_cookies = parse_cookies_field(root_obj.get("cookies"));
    let entries: Vec<&Map<String, Value>> = match root_obj.get("entries").and_then(Value::as_array)
    {
        Some(arr) if !arr.is_empty() => arr.iter().filter_map(Value::as_object).collect(),
        _ => vec![root_obj],
    };

    if entries.is_empty() {
        return Err(AppError::ExternalTool(
            "yt-dlp returned no usable entries".to_owned(),
        ));
    }

    for entry in &entries {
        if let Some(msg) = is_active_or_upcoming_live(entry) {
            return Err(AppError::ExternalTool(msg.to_owned()));
        }
    }

    let item_count = entries.len();
    let entry = entries[0];
    let title = root_title
        .or_else(|| non_empty_str(entry.get("title")))
        .or_else(|| non_empty_str(entry.get("id")));
    let duration_seconds = entry
        .get("duration")
        .or_else(|| root_obj.get("duration"))
        .and_then(Value::as_f64)
        .filter(|d| d.is_finite() && *d > 0.0);
    let platform = detect_platform(source_url);
    let entry_headers = merge_headers(&root_headers, entry.get("http_headers"));
    let (thumbnail_url, thumbnail_fallback_urls, mut thumbnail_headers) =
        select_ytdlp_thumbnails(entry, root_obj);
    let mut merged_thumb_headers = entry_headers;
    for (k, v) in thumbnail_headers {
        merged_thumb_headers.insert(k, v);
    }
    thumbnail_headers = merged_thumb_headers;
    if matches!(
        platform,
        Platform::Facebook | Platform::Instagram | Platform::Tiktok
    ) && !thumbnail_headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("referer"))
    {
        thumbnail_headers.insert("Referer".to_owned(), source_url.to_owned());
    }
    if let Some(ref thumb_url) = thumbnail_url
        && !root_cookies.is_empty()
        && !thumbnail_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("cookie"))
        && let Some(cookie_header) = build_cookie_header_for_url(&root_cookies, thumb_url)
    {
        thumbnail_headers.insert("Cookie".to_owned(), cookie_header);
    }

    let raw_formats: Vec<&Map<String, Value>> = match entry.get("formats").and_then(Value::as_array)
    {
        Some(arr) if !arr.is_empty() => arr.iter().filter_map(Value::as_object).collect(),
        _ => vec![entry],
    };

    let mut video_candidates: Vec<(FormatOption, bool, u8)> = Vec::new();
    let mut audio_candidates: Vec<(FormatOption, bool, bool, i64, u8)> = Vec::new();
    let mut seen_video_keys: HashMap<String, usize> = HashMap::new();
    let mut seen_audio_keys: HashMap<String, usize> = HashMap::new();

    for fmt in raw_formats {
        if is_storyboard_or_ignored(fmt) {
            continue;
        }
        let Some(format_id) = non_empty_str(fmt.get("format_id")) else {
            continue;
        };
        let url_str = fmt.get("url").and_then(Value::as_str).unwrap_or("");
        let has_json_frags = is_json_fragments_format(fmt);
        if !has_json_frags && !is_http_url(url_str) {
            continue;
        }

        let healthy = format_is_healthy(fmt);
        let proto = non_empty_str(fmt.get("protocol"));
        let proto_pref: u8 = if is_direct_format(fmt) {
            2
        } else if is_manifest_format(fmt) {
            1
        } else {
            0
        };

        let raw_vcodec = non_empty_str(fmt.get("vcodec"));
        let raw_acodec = non_empty_str(fmt.get("acodec"));
        let v_present = is_present_codec(fmt.get("vcodec"));
        let a_present = is_present_codec(fmt.get("acodec"));
        let v_none = is_none_codec(fmt.get("vcodec"));
        let a_none = is_none_codec(fmt.get("acodec"));

        let ext = resolve_ext(
            fmt,
            url_str,
            if v_none && a_present {
                MediaKind::Audio
            } else {
                MediaKind::Video
            },
        );
        if is_image_ext(&ext) && item_count > 1 {
            continue;
        }

        let height = fmt.get("height").and_then(Value::as_u64).filter(|&h| h > 0);
        let width = fmt.get("width").and_then(Value::as_u64).filter(|&w| w > 0);
        let fps = fmt
            .get("fps")
            .and_then(Value::as_f64)
            .filter(|f| f.is_finite() && *f > 0.0);
        let tbr_kbps = fmt
            .get("tbr")
            .and_then(Value::as_f64)
            .filter(|b| b.is_finite() && *b > 0.0);
        let abr_kbps = fmt
            .get("abr")
            .and_then(Value::as_f64)
            .filter(|b| b.is_finite() && *b > 0.0);
        let filesize_bytes = fmt
            .get("filesize")
            .or_else(|| fmt.get("filesize_approx"))
            .and_then(Value::as_u64)
            .filter(|&s| s > 0);
        let note = non_empty_str(fmt.get("format_note"));
        let language = non_empty_str(fmt.get("language"));

        let is_audio_only = (v_none && a_present) || (!v_present && !a_none && is_audio_ext(&ext));
        let is_video = v_present || (!v_none && !a_present && !is_image_ext(&ext) && !is_audio_ext(&ext));

        if is_image_ext(&ext) {
            continue;
        }

        if is_video {
            let has_audio = a_present;
            let vcodec_short = raw_vcodec.as_deref().map(shorten_codec);
            let acodec_short = if has_audio {
                raw_acodec.as_deref().map(shorten_codec)
            } else {
                None
            };
            let label = build_video_option_label(height, filesize_bytes);
            let option = FormatOption {
                id: format_id,
                label,
                ext: ext.clone(),
                height,
                width,
                fps,
                vcodec: vcodec_short,
                acodec: acodec_short,
                tbr_kbps,
                abr_kbps,
                filesize_bytes,
                has_video: true,
                has_audio,
                protocol: proto.clone(),
                note: note.clone(),
                language: language.clone(),
                is_direct_fallback: false,
            };

            let dedup_key = match height {
                Some(h) => format!("{h}p"),
                None => "video".to_owned(),
            };
            let candidate_rank = (
                healthy,
                fps.map(|f| (f * 10.0).round() as u64).unwrap_or(0),
                tbr_kbps.map(|t| t.round() as u64).unwrap_or(0),
                proto_pref,
                filesize_bytes.unwrap_or(0),
            );
            if let Some(&existing_idx) = seen_video_keys.get(&dedup_key) {
                let (ref ex_opt, ex_healthy, ex_proto_pref) = video_candidates[existing_idx];
                let existing_rank = (
                    ex_healthy,
                    ex_opt.fps.map(|f| (f * 10.0).round() as u64).unwrap_or(0),
                    ex_opt.tbr_kbps.map(|t| t.round() as u64).unwrap_or(0),
                    ex_proto_pref,
                    ex_opt.filesize_bytes.unwrap_or(0),
                );
                if candidate_rank > existing_rank {
                    video_candidates[existing_idx] = (option, healthy, proto_pref);
                }
            } else {
                let idx = video_candidates.len();
                seen_video_keys.insert(dedup_key, idx);
                video_candidates.push((option, healthy, proto_pref));
            }
        } else if is_audio_only {
            let acodec_short = raw_acodec.as_deref().map(shorten_codec);
            let bitrate = abr_kbps.or(tbr_kbps);
            let kbps_rounded = bitrate.map(|b| b.round() as u64);
            let lang_pref = extract_language_preference(fmt);
            let is_audio_desc = is_audio_description(fmt, language.as_deref(), note.as_deref());
            let is_orig = is_original_audio(lang_pref, note.as_deref());
            let label = build_audio_option_label(
                kbps_rounded,
                language.as_deref(),
                is_orig,
                is_audio_desc,
            );
            let option = FormatOption {
                id: format_id,
                label,
                ext: ext.clone(),
                height: None,
                width: None,
                fps: None,
                vcodec: None,
                acodec: acodec_short,
                tbr_kbps,
                abr_kbps: bitrate,
                filesize_bytes,
                has_video: false,
                has_audio: true,
                protocol: proto.clone(),
                note: note.clone(),
                language: language.clone(),
                is_direct_fallback: false,
            };

            let kbps_part = match kbps_rounded {
                Some(k) => format!("{k}kbps"),
                None => "audio".to_owned(),
            };
            let lang_part = language
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let desc_part = if is_audio_desc { "desc" } else { "" };
            let dedup_key = format!("{kbps_part}|{lang_part}|{desc_part}");
            let candidate_rank = (
                healthy,
                !is_audio_desc,
                lang_pref,
                bitrate.map(|b| (b * 10.0).round() as u64).unwrap_or(0),
                proto_pref,
                filesize_bytes.unwrap_or(0),
            );
            if let Some(&existing_idx) = seen_audio_keys.get(&dedup_key) {
                let (ref ex_opt, ex_healthy, ex_is_audio_desc, ex_lang_pref, ex_proto_pref) =
                    audio_candidates[existing_idx];
                let existing_rank = (
                    ex_healthy,
                    !ex_is_audio_desc,
                    ex_lang_pref,
                    ex_opt
                        .abr_kbps
                        .or(ex_opt.tbr_kbps)
                        .map(|b| (b * 10.0).round() as u64)
                        .unwrap_or(0),
                    ex_proto_pref,
                    ex_opt.filesize_bytes.unwrap_or(0),
                );
                if candidate_rank > existing_rank {
                    audio_candidates[existing_idx] =
                        (option, healthy, is_audio_desc, lang_pref, proto_pref);
                }
            } else {
                let idx = audio_candidates.len();
                seen_audio_keys.insert(dedup_key, idx);
                audio_candidates.push((option, healthy, is_audio_desc, lang_pref, proto_pref));
            }
        }
    }

    video_candidates.sort_by(|a, b| {
        let key = |item: &(FormatOption, bool, u8)| {
            (
                item.1,
                item.0.height.unwrap_or(0),
                item.0.fps.map(|f| (f * 10.0).round() as u64).unwrap_or(0),
                item.0.tbr_kbps.map(|t| t.round() as u64).unwrap_or(0),
                item.2,
                item.0.filesize_bytes.unwrap_or(0),
            )
        };
        key(b).cmp(&key(a))
    });

    audio_candidates.sort_by(|a, b| {
        let key = |item: &(FormatOption, bool, bool, i64, u8)| {
            (
                item.1,
                !item.2,
                item.3,
                item.0
                    .abr_kbps
                    .or(item.0.tbr_kbps)
                    .map(|t| t.round() as u64)
                    .unwrap_or(0),
                item.4,
                item.0.filesize_bytes.unwrap_or(0),
            )
        };
        key(b).cmp(&key(a))
    });

    let video_options: Vec<FormatOption> = video_candidates.into_iter().map(|(o, _, _)| o).collect();
    let audio_options: Vec<FormatOption> = audio_candidates
        .into_iter()
        .map(|(o, _, _, _, _)| o)
        .collect();

    let default_video_id = video_options.first().map(|o| o.id.clone());
    let default_audio_id = audio_options.first().map(|o| o.id.clone());

    let media_kind = if item_count > 1 {
        MediaKind::Album
    } else if !video_options.is_empty() {
        MediaKind::Video
    } else if !audio_options.is_empty() {
        MediaKind::Audio
    } else if entry_has_drm_formats(entry) {
        return Err(AppError::ExternalTool(
            "yt-dlp entry contains only DRM-protected formats".to_owned(),
        ));
    } else {
        MediaKind::Image
    };

    Ok(InspectResult {
        source_url: source_url.to_owned(),
        platform,
        media_kind,
        title,
        duration_seconds,
        thumbnail_url,
        thumbnail_kind: PreviewSourceKind::Image,
        thumbnail_fallback_urls,
        thumbnail_headers,
        video_options,
        audio_options,
        default_video_id,
        default_audio_id,
        item_count,
    })
}

fn is_heif_thumbnail_url(url: &str) -> bool {
    let clean = strip_query_and_fragment(url).to_ascii_lowercase();
    clean.ends_with(".heic") || clean.ends_with(".heif")
}

fn select_ytdlp_thumbnails(
    entry: &Map<String, Value>,
    root_obj: &Map<String, Value>,
) -> (Option<String>, Vec<String>, HashMap<String, String>) {
    let mut candidates: Vec<(String, HashMap<String, String>)> = Vec::new();
    let mut push_unique = |url: String, headers: HashMap<String, String>| {
        if !is_http_url(&url) {
            return;
        }
        if let Some((_, existing_headers)) = candidates.iter_mut().find(|(u, _)| u == &url) {
            if existing_headers.is_empty() && !headers.is_empty() {
                *existing_headers = headers;
            }
            return;
        }
        candidates.push((url, headers));
    };

    let raw_list = entry
        .get("thumbnails")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .or_else(|| root_obj.get("thumbnails").and_then(Value::as_array));

    // Build lookup of thumbnail-specific headers from thumbnails[].
    let mut list_candidates: Vec<(String, HashMap<String, String>)> = Vec::new();
    if let Some(arr) = raw_list {
        for item in arr.iter().rev() {
            let Some(obj) = item.as_object() else {
                continue;
            };
            if let Some(id) = non_empty_str(obj.get("id")) {
                let lower = id.to_ascii_lowercase();
                let is_sb_index = lower
                    .strip_prefix("sb")
                    .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
                if lower.contains("storyboard") || is_sb_index {
                    continue;
                }
            }
            let Some(url) = non_empty_str(obj.get("url")).filter(|u| is_http_url(u)) else {
                continue;
            };
            let hdrs = extract_headers(obj.get("http_headers"));
            list_candidates.push((url, hdrs));
        }
    }

    for direct in [
        non_empty_str(entry.get("thumbnail")),
        non_empty_str(root_obj.get("thumbnail")),
    ]
    .into_iter()
    .flatten()
    {
        let matched_hdrs = list_candidates
            .iter()
            .find(|(u, _)| u == &direct)
            .map(|(_, h)| h.clone())
            .unwrap_or_default();
        push_unique(direct, matched_hdrs);
    }

    for (url, hdrs) in list_candidates {
        push_unique(url, hdrs);
    }

    if candidates.is_empty() {
        return (None, Vec::new(), HashMap::new());
    }

    // Prefer non-HEIC/HEIF formats (JPEG/PNG/WebP) over HEIC when available.
    let mut non_heif = Vec::new();
    let mut heif = Vec::new();
    for cand in candidates {
        if is_heif_thumbnail_url(&cand.0) {
            heif.push(cand);
        } else {
            non_heif.push(cand);
        }
    }
    let ordered = if !non_heif.is_empty() {
        non_heif.extend(heif);
        non_heif
    } else {
        heif
    };

    let mut iter = ordered.into_iter();
    let Some((primary_url, primary_headers)) = iter.next() else {
        return (None, Vec::new(), HashMap::new());
    };
    let fallback_urls: Vec<String> = iter.take(2).map(|(u, _)| u).collect();
    (Some(primary_url), fallback_urls, primary_headers)
}

fn select_ytdlp_extraction_thumbnail(
    root_obj: &Map<String, Value>,
    entries: &[&Map<String, Value>],
    root_headers: &HashMap<String, String>,
    root_cookies: &[CookieItem],
) -> (Option<String>, HashMap<String, String>) {
    let Some(first_entry) = entries.first() else {
        return (None, HashMap::new());
    };
    let (thumb_url, _, specific_headers) = select_ytdlp_thumbnails(first_entry, root_obj);
    let mut headers = merge_headers(root_headers, first_entry.get("http_headers"));
    for (k, v) in specific_headers {
        headers.insert(k, v);
    }
    if let Some(ref url) = thumb_url
        && !root_cookies.is_empty()
        && !headers.keys().any(|k| k.eq_ignore_ascii_case("cookie"))
        && let Some(cookie_header) = build_cookie_header_for_url(root_cookies, url)
    {
        headers.insert("Cookie".to_owned(), cookie_header);
    }
    (thumb_url, headers)
}

pub fn parse_ytdlp_json_with_selection(
    source_url: &str,
    raw_json: &str,
    selection: &FormatSelection,
) -> Result<ExtractionResult, AppError> {
    let sel = selection.normalized();
    if sel.is_default() {
        return parse_ytdlp_json(source_url, raw_json);
    }

    let root: Value = serde_json::from_str(raw_json)
        .map_err(|err| AppError::ExternalTool(format!("failed to parse yt-dlp JSON: {err}")))?;
    let root_obj = root
        .as_object()
        .ok_or_else(|| AppError::ExternalTool("yt-dlp JSON root must be an object".to_owned()))?;

    if let Some(msg) = is_active_or_upcoming_live(root_obj) {
        return Err(AppError::ExternalTool(msg.to_owned()));
    }

    let root_title = non_empty_str(root_obj.get("title"));
    let root_headers = extract_headers(root_obj.get("http_headers"));
    let root_cookies = parse_cookies_field(root_obj.get("cookies"));
    let root_available_at = extract_available_at(root_obj);

    let entries: Vec<&Map<String, Value>> = match root_obj.get("entries").and_then(Value::as_array)
    {
        Some(arr) if !arr.is_empty() => arr.iter().filter_map(Value::as_object).collect(),
        _ => vec![root_obj],
    };
    if entries.is_empty() {
        return Err(AppError::ExternalTool(
            "yt-dlp returned no usable entries".to_owned(),
        ));
    }
    for entry in &entries {
        if let Some(msg) = is_active_or_upcoming_live(entry) {
            return Err(AppError::ExternalTool(msg.to_owned()));
        }
    }

    if entries.len() > 1 {
        let mut items = Vec::with_capacity(entries.len());
        for entry in &entries {
            let entry_title = non_empty_str(entry.get("title"))
                .or_else(|| root_title.clone())
                .or_else(|| non_empty_str(entry.get("id")));
            let entry_headers = merge_headers(&root_headers, entry.get("http_headers"));
            let mut item = resolve_entry(entry, entry_title, &entry_headers, &root_cookies)?;
            if item.available_at_epoch_secs.is_none() {
                item.available_at_epoch_secs = root_available_at;
            }
            if has_clip_section(root_obj) || has_clip_section(entry) {
                item.requires_ytdlp_downloader = true;
                item.force_keyframes_at_cuts = true;
            }
            apply_download_mode_to_item(&mut item, sel.download_mode);
            items.push(item);
        }

        if items.is_empty() {
            return Err(AppError::ExternalTool(
                "yt-dlp returned no downloadable media items".to_owned(),
            ));
        }

        let total_items = items.len();
        for (idx, item) in items.iter_mut().enumerate() {
            let base_title = item.title.as_deref().unwrap_or("media");
            let sanitized = sanitize_filename(base_title, MAX_STEM_LEN);
            item.filename_stem = if total_items > 1 {
                format!("{sanitized}_{:02}", idx + 1)
            } else {
                sanitized
            };
        }

        let (thumbnail_url, thumbnail_headers) =
            select_ytdlp_extraction_thumbnail(root_obj, &entries, &root_headers, &root_cookies);

        return Ok(ExtractionResult {
            platform: detect_platform(source_url),
            lane: JobLane::Server,
            media_kind: MediaKind::Album,
            title: root_title,
            thumbnail_url,
            thumbnail_headers,
            items,
        });
    }

    let entry = entries[0];

    let entry_title = non_empty_str(entry.get("title"))
        .or_else(|| root_title.clone())
        .or_else(|| non_empty_str(entry.get("id")));
    let entry_headers = merge_headers(&root_headers, entry.get("http_headers"));
    let mut inherited_cookies: Vec<CookieItem> = root_cookies
        .iter()
        .filter(|c| !c.domain.trim().is_empty())
        .cloned()
        .collect();
    inherited_cookies.extend(
        parse_cookies_field(entry.get("cookies"))
            .into_iter()
            .filter(|c| !c.domain.trim().is_empty()),
    );
    let entry_avail = extract_available_at(entry).or(root_available_at);

    let all_formats: Vec<&Map<String, Value>> = match entry.get("formats").and_then(Value::as_array)
    {
        Some(arr) if !arr.is_empty() => arr.iter().filter_map(Value::as_object).collect(),
        _ => vec![entry],
    };

    let find_format = |id: &str| -> Option<&Map<String, Value>> {
        all_formats
            .iter()
            .copied()
            .find(|fmt| fmt.get("format_id").and_then(Value::as_str) == Some(id))
            .or_else(|| {
                (entry.get("format_id").and_then(Value::as_str) == Some(id)).then_some(entry)
            })
    };

    let build_single = |fmt: &Map<String, Value>, kind: MediaKind, strip_audio: bool, forced_ext: &str| -> ExtractedMedia {
        let avail = extract_available_at(fmt).or(entry_avail);
        if is_json_fragments_format(fmt) {
            let mut native =
                build_ytdlp_native_item(fmt, &entry_title, &entry_headers, &inherited_cookies, avail);
            native.output_ext = forced_ext.to_owned();
            native.strip_audio = strip_audio;
            return native;
        }
        match build_any_track(entry, fmt, kind, &entry_headers, &inherited_cookies) {
            Some(primary) => ExtractedMedia {
                kind,
                title: entry_title.clone(),
                filename_stem: String::new(),
                primary,
                audio: None,
                output_ext: forced_ext.to_owned(),
                available_at_epoch_secs: avail,
                requires_ytdlp_downloader: false,
                strip_audio,
                force_keyframes_at_cuts: false,
            },
            None => {
                let mut native = build_ytdlp_native_item(
                    fmt,
                    &entry_title,
                    &entry_headers,
                    &inherited_cookies,
                    avail,
                );
                native.output_ext = forced_ext.to_owned();
                native.strip_audio = strip_audio;
                native
            }
        }
    };

    let item = match sel.download_mode {
        DownloadMode::VideoOnly => {
            let v_id = sel.video_format_id.as_deref().ok_or_else(|| {
                AppError::BadRequest("video_format_id is required for video_only mode".to_owned())
            })?;
            let v_fmt = find_format(v_id).ok_or_else(|| {
                AppError::BadRequest(format!("selected video format '{v_id}' is not available"))
            })?;
            let strip_audio = is_present_codec(v_fmt.get("acodec"));
            build_single(v_fmt, MediaKind::Video, strip_audio, "mp4")
        }
        DownloadMode::AudioOnly => {
            let a_id = sel.audio_format_id.as_deref().ok_or_else(|| {
                AppError::BadRequest("audio_format_id is required for audio_only mode".to_owned())
            })?;
            let a_fmt = find_format(a_id).ok_or_else(|| {
                AppError::BadRequest(format!("selected audio format '{a_id}' is not available"))
            })?;
            build_single(a_fmt, MediaKind::Audio, false, "mp3")
        }
        DownloadMode::Merged | DownloadMode::Auto => {
            match (sel.video_format_id.as_deref(), sel.audio_format_id.as_deref()) {
                (Some(v_id), Some(a_id)) => {
                    let v_fmt = find_format(v_id).ok_or_else(|| {
                        AppError::BadRequest(format!(
                            "selected video format '{v_id}' is not available"
                        ))
                    })?;
                    let a_fmt = find_format(a_id).ok_or_else(|| {
                        AppError::BadRequest(format!(
                            "selected audio format '{a_id}' is not available"
                        ))
                    })?;
                    let avail = extract_available_at(v_fmt)
                        .into_iter()
                        .chain(extract_available_at(a_fmt))
                        .chain(entry_avail)
                        .max();

                    if is_json_fragments_format(v_fmt) || is_json_fragments_format(a_fmt) {
                        let mut native = build_ytdlp_native_item(
                            v_fmt,
                            &entry_title,
                            &entry_headers,
                            &inherited_cookies,
                            avail,
                        );
                        native.output_ext = "mp4".to_owned();
                        native
                    } else if let (Some(primary), Some(audio)) = (
                        build_any_track(
                            entry,
                            v_fmt,
                            MediaKind::Video,
                            &entry_headers,
                            &inherited_cookies,
                        ),
                        build_any_track(
                            entry,
                            a_fmt,
                            MediaKind::Audio,
                            &entry_headers,
                            &inherited_cookies,
                        ),
                    ) {
                        ExtractedMedia {
                            kind: MediaKind::Video,
                            title: entry_title.clone(),
                            filename_stem: String::new(),
                            primary,
                            audio: Some(audio),
                            output_ext: "mp4".to_owned(),
                            available_at_epoch_secs: avail,
                            requires_ytdlp_downloader: false,
                            strip_audio: false,
                            force_keyframes_at_cuts: false,
                        }
                    } else {
                        let mut native = build_ytdlp_native_item(
                            v_fmt,
                            &entry_title,
                            &entry_headers,
                            &inherited_cookies,
                            avail,
                        );
                        native.output_ext = "mp4".to_owned();
                        native
                    }
                }
                (Some(v_id), None) => {
                    let v_fmt = find_format(v_id).ok_or_else(|| {
                        AppError::BadRequest(format!(
                            "selected video format '{v_id}' is not available"
                        ))
                    })?;
                    build_single(v_fmt, MediaKind::Video, false, "mp4")
                }
                (None, Some(a_id)) => {
                    let a_fmt = find_format(a_id).ok_or_else(|| {
                        AppError::BadRequest(format!(
                            "selected audio format '{a_id}' is not available"
                        ))
                    })?;
                    build_single(a_fmt, MediaKind::Audio, false, "mp3")
                }
                (None, None) => return parse_ytdlp_json(source_url, raw_json),
            }
        }
    };

    let mut final_item = item;
    if has_clip_section(root_obj) || has_clip_section(entry) {
        final_item.requires_ytdlp_downloader = true;
        final_item.force_keyframes_at_cuts = true;
    }
    let base_title = final_item.title.as_deref().unwrap_or("media");
    final_item.filename_stem = sanitize_filename(base_title, MAX_STEM_LEN);
    let media_kind = final_item.kind;

    let (thumbnail_url, thumbnail_headers) =
        select_ytdlp_extraction_thumbnail(root_obj, &entries, &root_headers, &root_cookies);

    Ok(ExtractionResult {
        platform: detect_platform(source_url),
        lane: JobLane::Server,
        media_kind,
        title: entry_title.or(root_title),
        thumbnail_url,
        thumbnail_headers,
        items: vec![final_item],
    })
}

fn shorten_codec(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((prefix, _)) = trimmed.split_once('.') {
        prefix.to_ascii_lowercase()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn build_video_option_label(height: Option<u64>, _filesize_bytes: Option<u64>) -> String {
    match height {
        Some(h) => format!("{h}p"),
        None => "Video".to_owned(),
    }
}

fn build_audio_option_label(
    kbps: Option<u64>,
    language: Option<&str>,
    is_original: bool,
    is_descriptive: bool,
) -> String {
    let mut label = match kbps {
        Some(k) => format!("{k} kbps"),
        None => "Audio".to_owned(),
    };
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        label.push_str(&format!(" · {lang}"));
    }
    if is_original {
        label.push_str(" (Original)");
    } else if is_descriptive {
        label.push_str(" (Descriptive)");
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_tail_stderr_preserves_trailing_error_after_overflow() {
        let mut buf = HeadTailStderr::new(20, 40);
        buf.push_line("HEADER_START_MARKER");
        for i in 0..20 {
            buf.push_line(&format!("warning line number {i} with noisy details"));
        }
        buf.push_line("ERROR: final real failure");
        let out = buf.render();
        assert!(out.starts_with("HEADER_START_MARKER"), "out={out}");
        assert!(out.contains(" ... "), "out={out}");
        assert!(out.ends_with("ERROR: final real failure"), "out={out}");
    }

    #[test]
    fn choose_cookieless_retry_error_keeps_original_on_login_or_generic_retry() {
        let orig_msg = "ERROR: HTTP Error 403: Forbidden";
        let login_retry = AppError::ExternalTool(
            "ERROR: [TikTok] 123: TikTok is requiring login for access to this content".to_owned(),
        );
        assert!(
            choose_cookieless_retry_error(
                AppError::ExternalTool(orig_msg.to_owned()),
                login_retry,
            )
            .to_string()
            .contains(orig_msg)
        );

        let generic_retry =
            AppError::ExternalTool("yt-dlp exited with status 1: no details".to_owned());
        assert!(
            choose_cookieless_retry_error(
                AppError::ExternalTool(orig_msg.to_owned()),
                generic_retry,
            )
            .to_string()
            .contains(orig_msg)
        );

        let region_msg = "ERROR: [TikTok] 123: Video not available, status code 10231";
        assert!(
            choose_cookieless_retry_error(
                AppError::ExternalTool(orig_msg.to_owned()),
                AppError::ExternalTool(region_msg.to_owned()),
            )
            .to_string()
            .contains("10231")
        );
    }
}
