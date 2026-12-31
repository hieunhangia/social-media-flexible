use crate::core::error::AppError;
use crate::core::models::DirectMediaItem;
use crate::core::models::JobLane;
use crate::core::models::MediaKind;
use crate::core::models::detect_platform;
use crate::extractors::types::ExtractedMedia;
use crate::extractors::types::ExtractedTrack;
use crate::extractors::types::ExtractionResult;
use crate::extractors::types::TrackDelivery;
use crate::extractors::types::choose_remux_container;
use crate::extractors::types::extract_known_ext_from_filename;
use crate::extractors::types::infer_extension_from_url;
use crate::extractors::types::is_http_url;
use crate::extractors::types::sanitize_filename;
use crate::extractors::types::strip_known_ext;
use crate::extractors::types::strip_query_and_fragment;

const MAX_STEM_LEN: usize = 80;

pub fn extract_direct(
    source_url: &str,
    title: Option<String>,
    items: Vec<DirectMediaItem>,
) -> Result<ExtractionResult, AppError> {
    if items.is_empty() {
        return Err(AppError::BadRequest(
            "direct extraction requires at least one media item".to_owned(),
        ));
    }

    for item in &items {
        if !is_http_url(&item.url) {
            return Err(AppError::BadRequest(format!(
                "invalid direct media URL: {}",
                item.url
            )));
        }
        if let Some(audio_url) = item.audio_url.as_deref()
            && !is_http_url(audio_url)
        {
            return Err(AppError::BadRequest(format!(
                "invalid direct audio URL: {audio_url}"
            )));
        }
    }

    let total_items = items.len();
    let mut extracted = Vec::with_capacity(total_items);

    for (idx, item) in items.into_iter().enumerate() {
        let clean_url = strip_query_and_fragment(&item.url).to_ascii_lowercase();
        let is_manifest = item.delivery == TrackDelivery::ManifestFfmpeg
            || clean_url.ends_with(".m3u8")
            || clean_url.ends_with(".mpd");

        let (primary_ext, audio, output_ext, kind, delivery) = if is_manifest {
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
            (
                ext.clone(),
                None,
                ext,
                kind,
                TrackDelivery::ManifestFfmpeg,
            )
        } else if let Some(audio_url) = item.audio_url {
            let v_ext = infer_extension_from_url(&item.url, MediaKind::Video);
            let a_ext = infer_extension_from_url(&audio_url, MediaKind::Audio);
            let container = choose_remux_container(&v_ext, &a_ext);
            let audio_track = ExtractedTrack {
                url: audio_url,
                ext: a_ext,
                headers: item.headers.clone(),
                delivery: TrackDelivery::DirectHttp,
                mirrors: Vec::new(),
            };
            (
                v_ext,
                Some(audio_track),
                container,
                MediaKind::Video,
                TrackDelivery::DirectHttp,
            )
        } else {
            let ext = item
                .filename_hint
                .as_deref()
                .and_then(extract_known_ext_from_filename)
                .unwrap_or_else(|| infer_extension_from_url(&item.url, item.media_kind));
            (
                ext.clone(),
                None,
                ext,
                item.media_kind,
                TrackDelivery::DirectHttp,
            )
        };

        let (base_stem, has_hint) = match item.filename_hint.as_deref().map(str::trim) {
            Some(hint) if !hint.is_empty() => (strip_known_ext(hint), true),
            _ => match title.as_deref().map(str::trim) {
                Some(t) if !t.is_empty() => (t, false),
                _ => ("media", false),
            },
        };

        let mut filename_stem = sanitize_filename(base_stem, MAX_STEM_LEN);
        if total_items > 1 && !has_hint {
            filename_stem = format!("{filename_stem}_{:02}", idx + 1);
        }

        let primary = ExtractedTrack {
            url: item.url,
            ext: primary_ext,
            headers: item.headers,
            delivery,
            mirrors: Vec::new(),
        };

        extracted.push(ExtractedMedia {
            kind,
            title: title.clone(),
            filename_stem,
            primary,
            audio,
            output_ext,
            available_at_epoch_secs: None,
            requires_ytdlp_downloader: false,
            strip_audio: false,
        });
    }

    let media_kind = if extracted.len() > 1 {
        MediaKind::Album
    } else {
        extracted[0].kind
    };

    Ok(ExtractionResult {
        platform: detect_platform(source_url),
        lane: JobLane::Direct,
        media_kind,
        title,
        items: extracted,
    })
}
