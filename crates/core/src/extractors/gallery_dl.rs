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
use crate::core::models::detect_platform;
use crate::core::user_error::extract_stderr_excerpt;
use crate::extractors::cookies::EphemeralCookieFile;
use crate::extractors::cookies::build_cookie_header_for_url;
use crate::extractors::types::CookieItem;
use crate::extractors::types::ExtractedMedia;
use crate::extractors::types::ExtractedTrack;
use crate::extractors::types::ExtractionResult;
use crate::extractors::types::TrackDelivery;
use crate::extractors::types::infer_extension_from_url;
use crate::extractors::types::is_audio_ext;
use crate::extractors::types::is_http_url;
use crate::extractors::types::is_image_ext;
use crate::extractors::types::is_known_media_ext;
use crate::extractors::types::sanitize_filename;
use crate::extractors::types::strip_query_and_fragment;
use crate::extractors::ytdlp::YtdlpConfig;

const MAX_STEM_LEN: usize = 80;
const GALLERY_DL_TIMEOUT: Duration = Duration::from_secs(60);
const STDERR_EXCERPT_CHARS: usize = 500;
const DEFAULT_GALLERY_RANGE: &str = "1-50";

pub fn build_gallery_dl_args(source_url: &str, cookie_file: Option<&Path>) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--resolve-json"),
        OsString::from("--range"),
        OsString::from(DEFAULT_GALLERY_RANGE),
    ];

    if let Some(path) = cookie_file {
        args.push(OsString::from("--cookies"));
        args.push(path.as_os_str().to_os_string());
    }

    args.push(OsString::from("--"));
    args.push(OsString::from(source_url));
    args
}

pub fn parse_gallery_dl_json(
    source_url: &str,
    raw_json: &str,
) -> Result<ExtractionResult, AppError> {
    let root: Value = serde_json::from_str(raw_json)
        .map_err(|err| AppError::ExternalTool(format!("failed to parse gallery-dl JSON: {err}")))?;

    let entries = root.as_array().ok_or_else(|| {
        AppError::ExternalTool("gallery-dl JSON root must be an array".to_owned())
    })?;

    let mut default_title: Option<String> = None;
    let mut default_headers: HashMap<String, String> = HashMap::new();
    let mut items: Vec<ExtractedMedia> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut fallback_meta_thumbnail: Option<(String, HashMap<String, String>)> = None;

    for entry in entries {
        let Some(tuple) = entry.as_array() else {
            continue;
        };
        let Some(code) = tuple.first().and_then(Value::as_i64) else {
            continue;
        };

        match code {
            -1 => {
                if let Some(err_obj) = tuple.get(1).and_then(Value::as_object) {
                    let err_name = non_empty_value_str(err_obj.get("error"));
                    let err_msg = non_empty_value_str(err_obj.get("message"));
                    match (err_name, err_msg) {
                        (Some(name), Some(msg)) => errors.push(format!("{name}: {msg}")),
                        (Some(name), None) => errors.push(name),
                        (None, Some(msg)) => errors.push(msg),
                        (None, None) => {}
                    }
                }
            }
            2 => {
                if let Some(meta) = tuple.get(1).and_then(Value::as_object) {
                    if default_title.is_none() {
                        default_title = extract_title(meta);
                    }
                    merge_http_headers(&mut default_headers, meta.get("_http_headers"));
                    if fallback_meta_thumbnail.is_none()
                        && let Some(thumb) = extract_gallery_thumbnail(meta)
                    {
                        let mut thumb_headers = default_headers.clone();
                        if !thumb_headers.keys().any(|k| k.eq_ignore_ascii_case("referer")) {
                            thumb_headers.insert("Referer".to_owned(), source_url.to_owned());
                        }
                        fallback_meta_thumbnail = Some((thumb, thumb_headers));
                    }
                }
            }
            3 => {
                let Some(url) = tuple.get(1).and_then(Value::as_str) else {
                    continue;
                };
                if !is_http_url(url) {
                    continue;
                }

                let meta = tuple.get(2).and_then(Value::as_object);
                let item_title = meta
                    .and_then(extract_title)
                    .or_else(|| default_title.clone());
                let clean_url = strip_query_and_fragment(url).to_ascii_lowercase();
                let is_manifest = clean_url.ends_with(".m3u8") || clean_url.ends_with(".mpd");

                let raw_ext = meta
                    .and_then(|m| non_empty_value_str(m.get("extension")))
                    .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
                    .filter(|e| is_known_media_ext(e))
                    .unwrap_or_else(|| infer_extension_from_url(url, MediaKind::Unknown));

                let (kind, ext, delivery) = if is_manifest {
                    let kind = if is_audio_ext(&raw_ext) {
                        MediaKind::Audio
                    } else {
                        MediaKind::Video
                    };
                    let out_ext = if kind == MediaKind::Audio {
                        "m4a".to_owned()
                    } else {
                        "mp4".to_owned()
                    };
                    (kind, out_ext, TrackDelivery::ManifestFfmpeg)
                } else {
                    let kind = if is_image_ext(&raw_ext) {
                        MediaKind::Image
                    } else if is_audio_ext(&raw_ext) {
                        MediaKind::Audio
                    } else {
                        MediaKind::Video
                    };
                    (kind, raw_ext, TrackDelivery::DirectHttp)
                };

                let mut headers = default_headers.clone();
                if let Some(m) = meta {
                    merge_http_headers(&mut headers, m.get("_http_headers"));
                }
                let has_referer = headers.keys().any(|k| k.eq_ignore_ascii_case("referer"));
                if !has_referer {
                    headers.insert("Referer".to_owned(), source_url.to_owned());
                }

                if let Some(m) = meta
                    && fallback_meta_thumbnail.is_none()
                    && let Some(thumb) = extract_gallery_thumbnail(m)
                {
                    fallback_meta_thumbnail = Some((thumb, headers.clone()));
                }

                items.push(ExtractedMedia {
                    kind,
                    title: item_title,
                    filename_stem: String::new(),
                    primary: ExtractedTrack {
                        url: url.to_owned(),
                        ext: ext.clone(),
                        headers,
                        delivery,
                        mirrors: Vec::new(),
                        vcodec: None,
                        acodec: None,
                    },
                    audio: None,
                    output_ext: ext,
                    available_at_epoch_secs: None,
                    requires_ytdlp_downloader: false,
                    strip_audio: false,
                    force_keyframes_at_cuts: false,
                });
            }
            _ => {}
        }
    }

    if items.is_empty() {
        if !errors.is_empty() {
            let joined = errors.join("; ");
            let excerpt = stderr_excerpt(&joined);
            return Err(AppError::ExternalTool(format!(
                "gallery-dl extraction failed: {excerpt}"
            )));
        }
        return Err(AppError::ExternalTool(
            "gallery-dl returned no downloadable media items".to_owned(),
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
        if let Some(first_image) = items.iter().find(|i| i.kind == MediaKind::Image) {
            (
                Some(first_image.primary.url.clone()),
                first_image.primary.headers.clone(),
            )
        } else if let Some((url, headers)) = fallback_meta_thumbnail {
            (Some(url), headers)
        } else {
            (None, HashMap::new())
        };

    Ok(ExtractionResult {
        platform: detect_platform(source_url),
        lane: JobLane::Server,
        media_kind,
        title: default_title,
        thumbnail_url,
        thumbnail_headers,
        items,
    })
}

pub async fn extract_with_gallery_dl(
    gallery_dl_path: &str,
    source_url: &str,
    cookies: Option<&[CookieItem]>,
    ytdlp_cfg: &YtdlpConfig,
    cancel: CancelToken,
) -> Result<ExtractionResult, AppError> {
    if !is_http_url(source_url) {
        return Err(AppError::BadRequest(format!(
            "invalid source URL: {source_url}"
        )));
    }

    if cancel.is_canceled() {
        return Err(AppError::Canceled(
            "gallery-dl extraction canceled".to_owned(),
        ));
    }

    let effective_cookies = cookies
        .filter(|list| !list.is_empty())
        .or_else(|| ytdlp_cfg.cookies.as_deref().filter(|list| !list.is_empty()));
    let cookie_file = effective_cookies
        .map(EphemeralCookieFile::create)
        .transpose()?;

    let args = build_gallery_dl_args(
        source_url,
        cookie_file.as_ref().map(EphemeralCookieFile::path),
    );

    let mut command = crate::tools::new_background_command(gallery_dl_path);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = command
        .spawn()
        .map_err(|err| AppError::ExternalTool(format!("failed to spawn gallery-dl: {err}")))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move { read_all_bytes(stdout_pipe).await });
    let stderr_task = tokio::spawn(async move { read_all_bytes(stderr_pipe).await });

    let status = tokio::select! {
        wait_res = child.wait() => {
            wait_res.map_err(|err| {
                stdout_task.abort();
                stderr_task.abort();
                AppError::ExternalTool(format!("failed waiting for gallery-dl: {err}"))
            })?
        }
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AppError::Canceled("gallery-dl extraction canceled".to_owned()));
        }
        _ = tokio::time::sleep(GALLERY_DL_TIMEOUT) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AppError::ExternalTool("gallery-dl extraction timed out".to_owned()));
        }
    };

    let stdout_bytes = stdout_task.await.unwrap_or_default();
    let stderr_bytes = stderr_task.await.unwrap_or_default();

    if !status.success() {
        let stderr_text = String::from_utf8_lossy(&stderr_bytes);
        let excerpt = stderr_excerpt(&stderr_text);
        let message = if excerpt.is_empty() {
            format!("gallery-dl exited with status {status}")
        } else {
            format!("gallery-dl exited with status {status}: {excerpt}")
        };
        return Err(AppError::ExternalTool(message));
    }

    let stdout = String::from_utf8(stdout_bytes).map_err(|err| {
        AppError::ExternalTool(format!("gallery-dl stdout was not valid UTF-8: {err}"))
    })?;

    let mut result = match parse_gallery_dl_json(source_url, &stdout) {
        Ok(res) => res,
        Err(AppError::ExternalTool(msg))
            if msg == "gallery-dl returned no downloadable media items" =>
        {
            // Some extractors (e.g., TikTok) catch exceptions / non-zero statusCodes,
            // log them to stderr, and exit 0 with empty JSON stdout.
            let stderr_text = String::from_utf8_lossy(&stderr_bytes);
            let excerpt = meaningful_stderr_excerpt(&stderr_text);
            if excerpt.is_empty() {
                return Err(AppError::ExternalTool(msg));
            }
            return Err(AppError::ExternalTool(format!("{msg}: {excerpt}")));
        }
        Err(err) => return Err(err),
    };
    if let Some(list) = effective_cookies {
        for item in &mut result.items {
            let has_cookie = item
                .primary
                .headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("cookie"));
            if !has_cookie
                && let Some(cookie_header) = build_cookie_header_for_url(list, &item.primary.url)
            {
                item.primary
                    .headers
                    .insert("Cookie".to_owned(), cookie_header);
            }
        }
        if let Some(ref thumb_url) = result.thumbnail_url {
            let has_cookie = result
                .thumbnail_headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("cookie"));
            if !has_cookie
                && let Some(cookie_header) = build_cookie_header_for_url(list, thumb_url)
            {
                result
                    .thumbnail_headers
                    .insert("Cookie".to_owned(), cookie_header);
            }
        }
    }
    Ok(result)
}

fn extract_gallery_thumbnail(meta: &Map<String, Value>) -> Option<String> {
    const TOP_LEVEL_KEYS: &[&str] = &[
        "thumbnail",
        "thumbnail_url",
        "thumbnail_src",
        "display_url",
        "preview",
        "cover",
        "originCover",
        "poster",
    ];
    for key in TOP_LEVEL_KEYS {
        if let Some(url) = non_empty_value_str(meta.get(*key)).filter(|u| is_http_url(u)) {
            return Some(url);
        }
    }

    if let Some(video_obj) = meta.get("video").and_then(Value::as_object) {
        const NESTED_VIDEO_KEYS: &[&str] = &["cover", "originCover", "thumbnail", "display_url"];
        for key in NESTED_VIDEO_KEYS {
            if let Some(url) = non_empty_value_str(video_obj.get(*key)).filter(|u| is_http_url(u)) {
                return Some(url);
            }
        }
    }

    None
}

fn extract_title(meta: &Map<String, Value>) -> Option<String> {
    non_empty_value_str(meta.get("title"))
        .or_else(|| non_empty_value_str(meta.get("description")))
        .or_else(|| non_empty_value_str(meta.get("post_id")))
        .or_else(|| {
            let is_avatar = non_empty_value_str(meta.get("subcategory"))
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("avatar"));
            if is_avatar {
                non_empty_value_str(meta.get("username"))
                    .map(|username| format!("{username}_avatar"))
            } else {
                None
            }
        })
        .or_else(|| non_empty_value_str(meta.get("filename")))
}

fn non_empty_value_str(val: Option<&Value>) -> Option<String> {
    let val = val?;
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn merge_http_headers(target: &mut HashMap<String, String>, overlay: Option<&Value>) {
    let Some(map) = overlay.and_then(Value::as_object) else {
        return;
    };
    for (k, v) in map {
        if let Some(s) = v.as_str() {
            target.insert(k.clone(), s.to_owned());
        }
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

fn meaningful_stderr_excerpt(stderr: &str) -> String {
    let filtered: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            !(lower.contains("[info]") && lower.contains("no results for "))
        })
        .collect();
    if filtered.is_empty() {
        return String::new();
    }
    extract_stderr_excerpt(&filtered.join("\n"), STDERR_EXCERPT_CHARS)
}
