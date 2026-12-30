use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Map;
use serde_json::Value;
use tokio::io::AsyncRead;
use tokio::io::AsyncReadExt;

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::core::models::JobLane;
use crate::core::models::MediaKind;
use crate::core::models::Platform;
use crate::core::models::detect_platform;
use crate::downloaders::safe_url_host;
use crate::downloaders::transport::TransportPool;
use crate::extractors::cookies::EphemeralCookieFile;
use crate::extractors::types::CookieItem;
use crate::extractors::types::ExtractedMedia;
use crate::extractors::types::ExtractedTrack;
use crate::extractors::types::ExtractionResult;
use crate::extractors::types::TrackDelivery;
use crate::extractors::types::choose_remux_container;
use crate::extractors::types::infer_extension_from_url;
use crate::extractors::types::is_http_url;
use crate::extractors::types::is_image_ext;
use crate::extractors::types::is_known_media_ext;
use crate::extractors::types::sanitize_filename;
use crate::extractors::types::strip_query_and_fragment;

const MAX_STEM_LEN: usize = 80;
const YTDLP_TIMEOUT: Duration = Duration::from_secs(60);
const STDERR_EXCERPT_CHARS: usize = 500;
const FORMAT_SELECTOR: &str = "bv*[protocol=https]+ba[protocol=https]/b[protocol=https]/bv*+ba/b";

pub fn build_ytdlp_args(
    source_url: &str,
    deno_path: &str,
    cookie_file: Option<&Path>,
    impersonate: bool,
) -> Vec<OsString> {
    let deno_trimmed = deno_path.trim();
    let js_runtime = if deno_trimmed.is_empty() || deno_trimmed == "deno" {
        "deno".to_owned()
    } else {
        format!("deno:{deno_trimmed}")
    };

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
        OsString::from(FORMAT_SELECTOR),
    ];

    if impersonate {
        args.push(OsString::from("--impersonate"));
        args.push(OsString::from("chrome"));
    }

    if let Some(path) = cookie_file {
        args.push(OsString::from("--cookies"));
        args.push(path.as_os_str().to_os_string());
    }

    args.push(OsString::from("--"));
    args.push(OsString::from(source_url));
    args
}

pub fn parse_ytdlp_json(source_url: &str, raw_json: &str) -> Result<ExtractionResult, AppError> {
    let root: Value = serde_json::from_str(raw_json)
        .map_err(|err| AppError::ExternalTool(format!("failed to parse yt-dlp JSON: {err}")))?;

    let root_obj = root
        .as_object()
        .ok_or_else(|| AppError::ExternalTool("yt-dlp JSON root must be an object".to_owned()))?;

    let root_title = non_empty_str(root_obj.get("title"));
    let root_headers = extract_headers(root_obj.get("http_headers"));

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
    for entry in entries {
        let entry_title = non_empty_str(entry.get("title"))
            .or_else(|| root_title.clone())
            .or_else(|| non_empty_str(entry.get("id")));
        let entry_headers = merge_headers(&root_headers, entry.get("http_headers"));
        let item = resolve_entry(entry, entry_title, &entry_headers)?;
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

    Ok(ExtractionResult {
        platform: detect_platform(source_url),
        lane: JobLane::Server,
        media_kind,
        title: root_title,
        items,
    })
}

pub async fn extract_with_ytdlp(
    ytdlp_path: &str,
    deno_path: &str,
    source_url: &str,
    cookies: Option<&[CookieItem]>,
    cancel: CancelToken,
) -> Result<ExtractionResult, AppError> {
    extract_with_ytdlp_with_hints(ytdlp_path, deno_path, source_url, cookies, None, cancel).await
}

pub async fn extract_with_ytdlp_with_hints(
    ytdlp_path: &str,
    deno_path: &str,
    source_url: &str,
    cookies: Option<&[CookieItem]>,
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

    let host = safe_url_host(source_url);
    let hint_impersonate = transport.is_some_and(|t| t.host_needs_impersonate(host));
    let has_cookies = cookies.is_some_and(|c| !c.is_empty());
    let cookie_file = match cookies {
        Some(list) if !list.is_empty() => Some(EphemeralCookieFile::create(list)?),
        _ => None,
    };
    let cookie_path = cookie_file.as_ref().map(EphemeralCookieFile::path);

    // Attempt 1: use cached impersonate hint immediately if this host previously required it.
    let mut last_err = match run_ytdlp_once(
        ytdlp_path,
        deno_path,
        source_url,
        cookie_path,
        hint_impersonate,
        &cancel,
    )
    .await
    {
        Ok(res) => return Ok(res),
        Err(err) => err,
    };

    // Attempt 2: retry with --impersonate chrome on bot-block / 403 / 429 style errors.
    if !hint_impersonate
        && let AppError::ExternalTool(ref msg) = last_err
        && !cancel.is_canceled()
        && should_retry_with_impersonate(msg)
    {
        match run_ytdlp_once(
            ytdlp_path,
            deno_path,
            source_url,
            cookie_path,
            true,
            &cancel,
        )
        .await
        {
            Ok(res) => {
                if let Some(t) = transport {
                    t.mark_host_needs_impersonate(host);
                }
                return Ok(res);
            }
            Err(err) => last_err = err,
        }
    }

    // Attempt 3: TikTok cookie-less retry with --impersonate chrome.
    if let AppError::ExternalTool(ref msg) = last_err
        && !cancel.is_canceled()
        && detect_platform(source_url) == Platform::Tiktok
        && has_cookies
        && should_retry_without_cookies(msg)
    {
        let res = run_ytdlp_once(ytdlp_path, deno_path, source_url, None, true, &cancel).await?;
        if let Some(t) = transport {
            t.mark_host_needs_impersonate(host);
        }
        return Ok(res);
    }

    Err(last_err)
}

async fn run_ytdlp_once(
    ytdlp_path: &str,
    deno_path: &str,
    source_url: &str,
    cookie_file: Option<&Path>,
    impersonate: bool,
    cancel: &CancelToken,
) -> Result<ExtractionResult, AppError> {
    if cancel.is_canceled() {
        return Err(AppError::Canceled("yt-dlp extraction canceled".to_owned()));
    }

    let args = build_ytdlp_args(source_url, deno_path, cookie_file, impersonate);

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

fn should_retry_with_impersonate(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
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
    stderr
        .trim()
        .chars()
        .take(STDERR_EXCERPT_CHARS)
        .collect::<String>()
}

fn resolve_entry(
    entry: &Map<String, Value>,
    title: Option<String>,
    entry_headers: &HashMap<String, String>,
) -> Result<ExtractedMedia, AppError> {
    if let Some(item) = resolve_from_requested_formats(entry, &title, entry_headers) {
        return Ok(item);
    }

    if let Some(item) = resolve_from_entry_url(entry, &title, entry_headers) {
        return Ok(item);
    }

    if let Some(item) = resolve_from_formats_fallback(entry, &title, entry_headers) {
        return Ok(item);
    }

    if let Some(item) = resolve_manifest_fallback(entry, &title, entry_headers) {
        return Ok(item);
    }

    Err(AppError::ExternalTool(
        "yt-dlp entry contains no downloadable http(s) or manifest media URL".to_owned(),
    ))
}

fn resolve_from_requested_formats(
    entry: &Map<String, Value>,
    title: &Option<String>,
    entry_headers: &HashMap<String, String>,
) -> Option<ExtractedMedia> {
    let formats = entry.get("requested_formats").and_then(Value::as_array)?;
    let valid: Vec<&Map<String, Value>> = formats
        .iter()
        .filter_map(Value::as_object)
        .filter(|fmt| is_direct_format(fmt))
        .collect();

    if valid.is_empty() {
        return None;
    }

    let video_fmt = valid
        .iter()
        .copied()
        .find(|fmt| is_present_codec(fmt.get("vcodec")));
    let audio_fmt = valid
        .iter()
        .copied()
        .find(|fmt| is_present_codec(fmt.get("acodec")) && is_none_codec(fmt.get("vcodec")));

    if let (Some(v), Some(a)) = (video_fmt, audio_fmt) {
        let primary = build_track(v, MediaKind::Video, entry_headers)?;
        let audio = build_track(a, MediaKind::Audio, entry_headers)?;
        let output_ext = choose_remux_container(&primary.ext, &audio.ext);
        return Some(ExtractedMedia {
            kind: MediaKind::Video,
            title: title.clone(),
            filename_stem: String::new(),
            primary,
            audio: Some(audio),
            output_ext,
        });
    }

    let single = valid[0];
    let kind = detect_format_kind(single);
    let primary = build_track(single, kind, entry_headers)?;
    let output_ext = primary.ext.clone();
    Some(ExtractedMedia {
        kind,
        title: title.clone(),
        filename_stem: String::new(),
        primary,
        audio: None,
        output_ext,
    })
}

fn resolve_from_entry_url(
    entry: &Map<String, Value>,
    title: &Option<String>,
    entry_headers: &HashMap<String, String>,
) -> Option<ExtractedMedia> {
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

    let primary = ExtractedTrack {
        url: url.to_owned(),
        ext: final_ext.clone(),
        headers: entry_headers.clone(),
        delivery: TrackDelivery::DirectHttp,
    };

    Some(ExtractedMedia {
        kind,
        title: title.clone(),
        filename_stem: String::new(),
        primary,
        audio: None,
        output_ext: final_ext,
    })
}

fn resolve_from_formats_fallback(
    entry: &Map<String, Value>,
    title: &Option<String>,
    entry_headers: &HashMap<String, String>,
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
        .max_by_key(|fmt| format_rank(fmt));

    if let (Some(v), Some(a)) = (best_video_only, best_audio_only) {
        let use_split = match best_progressive {
            Some(prog) => format_height(v) > format_height(prog),
            None => true,
        };
        if use_split {
            let primary = build_track(v, MediaKind::Video, entry_headers)?;
            let audio = build_track(a, MediaKind::Audio, entry_headers)?;
            let output_ext = choose_remux_container(&primary.ext, &audio.ext);
            return Some(ExtractedMedia {
                kind: MediaKind::Video,
                title: title.clone(),
                filename_stem: String::new(),
                primary,
                audio: Some(audio),
                output_ext,
            });
        }
    }

    if let Some(prog) = best_progressive {
        let primary = build_track(prog, MediaKind::Video, entry_headers)?;
        let output_ext = primary.ext.clone();
        return Some(ExtractedMedia {
            kind: MediaKind::Video,
            title: title.clone(),
            filename_stem: String::new(),
            primary,
            audio: None,
            output_ext,
        });
    }

    if let Some(v) = best_video_only {
        let primary = build_track(v, MediaKind::Video, entry_headers)?;
        let output_ext = primary.ext.clone();
        return Some(ExtractedMedia {
            kind: MediaKind::Video,
            title: title.clone(),
            filename_stem: String::new(),
            primary,
            audio: None,
            output_ext,
        });
    }

    if let Some(a) = best_audio_only {
        let primary = build_track(a, MediaKind::Audio, entry_headers)?;
        let output_ext = primary.ext.clone();
        return Some(ExtractedMedia {
            kind: MediaKind::Audio,
            title: title.clone(),
            filename_stem: String::new(),
            primary,
            audio: None,
            output_ext,
        });
    }

    None
}

fn resolve_manifest_fallback(
    entry: &Map<String, Value>,
    title: &Option<String>,
    entry_headers: &HashMap<String, String>,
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

    let best = candidates.into_iter().max_by_key(|fmt| {
        let has_video = u8::from(!is_none_codec(fmt.get("vcodec")));
        let has_audio = u8::from(is_present_codec(fmt.get("acodec")));
        let (height, tbr, filesize) = format_rank(fmt);
        (has_video, has_audio, height, tbr, filesize)
    })?;

    let url = best.get("url").and_then(Value::as_str)?;
    let headers = merge_headers(entry_headers, best.get("http_headers"));
    let kind = if is_none_codec(best.get("vcodec")) && is_present_codec(best.get("acodec")) {
        MediaKind::Audio
    } else {
        MediaKind::Video
    };

    Some(ExtractedMedia {
        kind,
        title: title.clone(),
        filename_stem: String::new(),
        primary: ExtractedTrack {
            url: url.to_owned(),
            ext: "mp4".to_owned(),
            headers,
            delivery: TrackDelivery::ManifestFfmpeg,
        },
        audio: None,
        output_ext: "mp4".to_owned(),
    })
}

fn build_track(
    fmt: &Map<String, Value>,
    kind: MediaKind,
    entry_headers: &HashMap<String, String>,
) -> Option<ExtractedTrack> {
    let url = fmt.get("url").and_then(Value::as_str)?;
    if !is_http_url(url) {
        return None;
    }
    let ext = resolve_ext(fmt, url, kind);
    let headers = merge_headers(entry_headers, fmt.get("http_headers"));
    Some(ExtractedTrack {
        url: url.to_owned(),
        ext,
        headers,
        delivery: TrackDelivery::DirectHttp,
    })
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

fn is_direct_format(fmt: &Map<String, Value>) -> bool {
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

fn format_height(fmt: &Map<String, Value>) -> u64 {
    fmt.get("height").and_then(Value::as_u64).unwrap_or(0)
}

fn format_rank(fmt: &Map<String, Value>) -> (u64, u64, u64) {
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
    (height, tbr, filesize)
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
