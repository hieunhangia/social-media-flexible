use std::collections::HashMap;

use crate::core::error::AppError;
use crate::core::models::DirectMediaItem;
use crate::core::models::JobLane;
use crate::core::models::MediaKind;
use crate::core::models::detect_platform;
use crate::extractors::types::ExtractedMedia;
use crate::extractors::types::ExtractedTrack;
use crate::extractors::types::ExtractionResult;
use crate::extractors::types::TrackDelivery;
use crate::extractors::types::infer_extension_from_url;
use crate::extractors::types::is_http_url;
use crate::extractors::types::sanitize_filename;
use crate::extractors::types::strip_query_and_fragment;

const MAX_STEM_LEN: usize = 80;

pub fn extract_direct(
    source_url: &str,
    title: Option<String>,
    item: DirectMediaItem,
) -> Result<ExtractionResult, AppError> {
    if !is_http_url(&item.url) {
        return Err(AppError::BadRequest(format!(
            "invalid direct media URL: {}",
            item.url
        )));
    }

    let clean_url = strip_query_and_fragment(&item.url).to_ascii_lowercase();
    let is_manifest = item.delivery == TrackDelivery::ManifestFfmpeg
        || clean_url.ends_with(".m3u8")
        || clean_url.ends_with(".mpd");

    let (primary_ext, output_ext, kind, delivery) = if is_manifest {
        let kind = if item.media_kind == MediaKind::Audio {
            MediaKind::Audio
        } else {
            MediaKind::Video
        };
        let ext = if kind == MediaKind::Audio {
            "m4a".to_owned()
        } else {
            "mp4".to_owned()
        };
        (ext.clone(), ext, kind, TrackDelivery::ManifestFfmpeg)
    } else {
        let ext = infer_extension_from_url(&item.url, item.media_kind);
        (
            ext.clone(),
            ext,
            item.media_kind,
            TrackDelivery::DirectHttp,
        )
    };

    let base_stem = match title.as_deref().map(str::trim) {
        Some(t) if !t.is_empty() => t,
        _ => "media",
    };
    let filename_stem = sanitize_filename(base_stem, MAX_STEM_LEN);

    let (thumbnail_url, thumbnail_headers) = if kind == MediaKind::Image {
        (Some(item.url.clone()), item.headers.clone())
    } else {
        (None, HashMap::new())
    };

    let primary = ExtractedTrack {
        url: item.url,
        ext: primary_ext,
        headers: item.headers,
        delivery,
        mirrors: Vec::new(),
        vcodec: None,
        acodec: None,
    };

    Ok(ExtractionResult {
        platform: detect_platform(source_url),
        lane: JobLane::Direct,
        media_kind: kind,
        title: title.clone(),
        thumbnail_url,
        thumbnail_headers,
        items: vec![ExtractedMedia {
            kind,
            title,
            filename_stem,
            primary,
            audio: None,
            output_ext,
            available_at_epoch_secs: None,
            requires_ytdlp_downloader: false,
            strip_audio: false,
            force_keyframes_at_cuts: false,
        }],
    })
}
