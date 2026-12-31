use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;

use crate::core::error::AppError;
use crate::core::manager::CreateJobInput;
use crate::core::models::DirectMediaItem;
use crate::core::models::MediaKind;
use crate::core::models::TrackDelivery;
use crate::extractors::types::is_http_url;
use crate::extractors::types::strip_query_and_fragment;

const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "webm", "mov", "m4v"];
const AUDIO_EXTS: &[&str] = &["m4a", "mp3", "opus", "aac", "ogg", "flac", "wav"];
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "avif"];

#[derive(Debug, Deserialize)]
struct RawCapturePayload {
    source_url: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    items: Vec<RawCaptureItem>,
}

#[derive(Debug, Deserialize)]
struct RawCaptureItem {
    url: String,
    #[serde(default)]
    audio_url: Option<String>,
    #[serde(default)]
    media_kind: Option<MediaKind>,
    #[serde(default)]
    delivery: Option<TrackDelivery>,
    #[serde(default)]
    filename_hint: Option<String>,
    #[serde(default)]
    referer: Option<String>,
    #[serde(default)]
    origin: Option<String>,
}

pub const CAPTURE_CODE_PREFIX: &str = "smf1:";

pub fn is_capture_code(raw_input: &str) -> bool {
    raw_input.trim().starts_with(CAPTURE_CODE_PREFIX)
}

pub fn decode_capture_payload(raw_input: &str) -> Result<CreateJobInput, AppError> {
    let trimmed = raw_input.trim();
    let encoded = trimmed
        .strip_prefix(CAPTURE_CODE_PREFIX)
        .ok_or_else(|| {
            AppError::BadRequest(format!(
                "invalid capture code: missing {CAPTURE_CODE_PREFIX} prefix"
            ))
        })?
        .trim();

    if encoded.is_empty() {
        return Err(AppError::BadRequest("capture code payload is empty".to_owned()));
    }

    let padded = encoded.trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD
        .decode(padded)
        .map_err(|e| AppError::BadRequest(format!("invalid capture payload base64url: {e}")))?;
    let payload: RawCapturePayload = serde_json::from_slice(&bytes)
        .map_err(|e| AppError::BadRequest(format!("invalid capture payload JSON: {e}")))?;

    let source_url = payload.source_url.trim().to_owned();
    if !is_http_url(&source_url) {
        return Err(AppError::BadRequest(
            "capture source_url must use http:// or https://".to_owned(),
        ));
    }

    let mut direct_items = Vec::new();
    for item in payload.items {
        let url = item.url.trim().to_owned();
        if !is_http_url(&url) {
            continue;
        }
        let audio_url = item
            .audio_url
            .map(|u| u.trim().to_owned())
            .filter(|u| is_http_url(u));
        let clean = strip_query_and_fragment(&url).to_ascii_lowercase();
        let inferred_delivery = if clean.ends_with(".m3u8") || clean.ends_with(".mpd") {
            TrackDelivery::ManifestFfmpeg
        } else {
            TrackDelivery::DirectHttp
        };
        let delivery = item.delivery.unwrap_or(inferred_delivery);
        let media_kind = item.media_kind.unwrap_or(MediaKind::Video);
        let mut headers = HashMap::new();
        let referer = item
            .referer
            .map(|v| v.trim().to_owned())
            .filter(|v| is_http_url(v))
            .unwrap_or_else(|| source_url.clone());
        headers.insert("Referer".to_owned(), referer);
        if let Some(origin) = item.origin.map(|v| v.trim().to_owned()).filter(|v| is_http_url(v)) {
            headers.insert("Origin".to_owned(), origin);
        }

        direct_items.push(DirectMediaItem {
            url,
            audio_url,
            filename_hint: item
                .filename_hint
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            media_kind,
            delivery,
            headers,
        });
    }

    Ok(CreateJobInput {
        source_url,
        title: payload
            .title
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        direct_items: if direct_items.is_empty() {
            None
        } else {
            Some(direct_items)
        },
        cookies: None,
        video_format_id: None,
        audio_format_id: None,
        download_mode: None,
    })
}

pub fn build_job_input_from_url(
    raw_input: &str,
    title_override: Option<String>,
) -> Result<CreateJobInput, AppError> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest("URL cannot be empty".to_owned()));
    }

    let cleaned_title = title_override
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    if is_capture_code(trimmed) {
        let mut decoded = decode_capture_payload(trimmed)?;
        if cleaned_title.is_some() {
            decoded.title = cleaned_title;
        }
        return Ok(decoded);
    }

    if !is_http_url(trimmed) {
        return Err(AppError::BadRequest(
            "URL must start with http:// or https://".to_owned(),
        ));
    }

    let clean_path = strip_query_and_fragment(trimmed).to_ascii_lowercase();
    let ext = clean_path
        .rsplit('/')
        .next()
        .and_then(|last| last.rsplit_once('.'))
        .map(|(_, ext)| ext);

    let direct_item = match ext {
        Some("m3u8") | Some("mpd") => Some(DirectMediaItem {
            url: trimmed.to_owned(),
            audio_url: None,
            filename_hint: None,
            media_kind: MediaKind::Video,
            delivery: TrackDelivery::ManifestFfmpeg,
            headers: HashMap::new(),
        }),
        Some(e) if VIDEO_EXTS.contains(&e) => Some(DirectMediaItem {
            url: trimmed.to_owned(),
            audio_url: None,
            filename_hint: None,
            media_kind: MediaKind::Video,
            delivery: TrackDelivery::DirectHttp,
            headers: HashMap::new(),
        }),
        Some(e) if AUDIO_EXTS.contains(&e) => Some(DirectMediaItem {
            url: trimmed.to_owned(),
            audio_url: None,
            filename_hint: None,
            media_kind: MediaKind::Audio,
            delivery: TrackDelivery::DirectHttp,
            headers: HashMap::new(),
        }),
        Some(e) if IMAGE_EXTS.contains(&e) => Some(DirectMediaItem {
            url: trimmed.to_owned(),
            audio_url: None,
            filename_hint: None,
            media_kind: MediaKind::Image,
            delivery: TrackDelivery::DirectHttp,
            headers: HashMap::new(),
        }),
        _ => None,
    };

    Ok(CreateJobInput {
        source_url: trimmed.to_owned(),
        title: cleaned_title,
        direct_items: direct_item.map(|item| vec![item]),
        cookies: None,
        video_format_id: None,
        audio_format_id: None,
        download_mode: None,
    })
}
