use std::collections::HashMap;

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

fn clean_http_header_value(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| is_http_url(value))
        .map(ToOwned::to_owned)
}

pub fn build_direct_item_from_url(
    raw_url: &str,
    referer: Option<&str>,
    origin: Option<&str>,
) -> Option<DirectMediaItem> {
    let trimmed = raw_url.trim();
    if !is_http_url(trimmed) {
        return None;
    }

    let clean_path = strip_query_and_fragment(trimmed).to_ascii_lowercase();
    let ext = clean_path
        .rsplit('/')
        .next()
        .and_then(|last| last.rsplit_once('.'))
        .map(|(_, ext)| ext);

    let (media_kind, delivery) = match ext {
        Some("m3u8") | Some("mpd") => (MediaKind::Video, TrackDelivery::ManifestFfmpeg),
        Some(e) if VIDEO_EXTS.contains(&e) => (MediaKind::Video, TrackDelivery::DirectHttp),
        Some(e) if AUDIO_EXTS.contains(&e) => (MediaKind::Audio, TrackDelivery::DirectHttp),
        Some(e) if IMAGE_EXTS.contains(&e) => (MediaKind::Image, TrackDelivery::DirectHttp),
        _ => return None,
    };

    let mut headers = HashMap::new();
    if let Some(referer) = clean_http_header_value(referer) {
        headers.insert("Referer".to_owned(), referer);
    }
    if let Some(origin) = clean_http_header_value(origin) {
        headers.insert("Origin".to_owned(), origin);
    }

    Some(DirectMediaItem {
        url: trimmed.to_owned(),
        audio_url: None,
        filename_hint: None,
        media_kind,
        delivery,
        headers,
    })
}

pub fn build_job_input_from_url(
    raw_input: &str,
    title_override: Option<String>,
    referer: Option<String>,
    origin: Option<String>,
) -> Result<CreateJobInput, AppError> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest("URL cannot be empty".to_owned()));
    }

    if !is_http_url(trimmed) {
        return Err(AppError::BadRequest(
            "URL must start with http:// or https://".to_owned(),
        ));
    }

    let cleaned_title = title_override
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let cleaned_referer = clean_http_header_value(referer.as_deref());
    let cleaned_origin = clean_http_header_value(origin.as_deref());

    let direct_items = build_direct_item_from_url(
        trimmed,
        cleaned_referer.as_deref(),
        cleaned_origin.as_deref(),
    )
    .map(|item| vec![item]);

    Ok(CreateJobInput {
        source_url: trimmed.to_owned(),
        title: cleaned_title,
        direct_items,
        referer: cleaned_referer,
        origin: cleaned_origin,
        cookies: None,
        video_format_id: None,
        audio_format_id: None,
        download_mode: None,
    })
}
