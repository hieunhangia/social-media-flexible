use std::collections::HashMap;

use serde::Deserialize;
use serde::Serialize;

use crate::core::models::DownloadMode;
use crate::core::models::JobLane;
use crate::core::models::MediaKind;
use crate::core::models::Platform;
pub use crate::core::models::TrackDelivery;

const KNOWN_MEDIA_EXTS: &[&str] = &[
    "mp4", "webm", "mkv", "mov", "m4v", "m4a", "mp3", "opus", "ogg", "aac", "jpg", "jpeg", "png",
    "webp", "gif", "avif",
];

const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "avif"];
const AUDIO_EXTS: &[&str] = &["m4a", "mp3", "opus", "ogg", "aac"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieItem {
    pub domain: String,
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub secure: Option<bool>,
    #[serde(default)]
    pub expires: Option<i64>,
    #[serde(default)]
    pub http_only: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackMirror {
    pub url: String,
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedTrack {
    pub url: String,
    pub ext: String,
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub delivery: TrackDelivery,
    #[serde(default)]
    pub mirrors: Vec<TrackMirror>,
    #[serde(default)]
    pub vcodec: Option<String>,
    #[serde(default)]
    pub acodec: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedMedia {
    pub kind: MediaKind,
    pub title: Option<String>,
    pub filename_stem: String,
    pub primary: ExtractedTrack,
    pub audio: Option<ExtractedTrack>,
    pub output_ext: String,
    #[serde(default)]
    pub available_at_epoch_secs: Option<i64>,
    #[serde(default)]
    pub requires_ytdlp_downloader: bool,
    #[serde(default)]
    pub strip_audio: bool,
    #[serde(default)]
    pub force_keyframes_at_cuts: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormatOption {
    pub id: String,
    pub label: String,
    pub ext: String,
    #[serde(default)]
    pub height: Option<u64>,
    #[serde(default)]
    pub width: Option<u64>,
    #[serde(default)]
    pub fps: Option<f64>,
    #[serde(default)]
    pub vcodec: Option<String>,
    #[serde(default)]
    pub acodec: Option<String>,
    #[serde(default)]
    pub tbr_kbps: Option<f64>,
    #[serde(default)]
    pub abr_kbps: Option<f64>,
    #[serde(default)]
    pub filesize_bytes: Option<u64>,
    #[serde(default)]
    pub has_video: bool,
    #[serde(default)]
    pub has_audio: bool,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub is_direct_fallback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewSourceKind {
    #[default]
    Image,
    VideoStream,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectResult {
    pub source_url: String,
    pub platform: Platform,
    pub media_kind: MediaKind,
    pub title: Option<String>,
    #[serde(default)]
    pub duration_seconds: Option<f64>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default, skip_serializing)]
    pub thumbnail_kind: PreviewSourceKind,
    #[serde(default, skip_serializing)]
    pub thumbnail_fallback_urls: Vec<String>,
    #[serde(default, skip_serializing)]
    pub thumbnail_headers: HashMap<String, String>,
    #[serde(default)]
    pub video_options: Vec<FormatOption>,
    #[serde(default)]
    pub audio_options: Vec<FormatOption>,
    #[serde(default)]
    pub default_video_id: Option<String>,
    #[serde(default)]
    pub default_audio_id: Option<String>,
    #[serde(default)]
    pub item_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatSelection {
    #[serde(default)]
    pub video_format_id: Option<String>,
    #[serde(default)]
    pub audio_format_id: Option<String>,
    #[serde(default)]
    pub download_mode: DownloadMode,
}

impl FormatSelection {
    pub fn is_default(&self) -> bool {
        self.download_mode == DownloadMode::Auto
            && self
                .video_format_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self
                .audio_format_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
    }

    pub fn normalized(&self) -> Self {
        let video_format_id = self
            .video_format_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let audio_format_id = self
            .audio_format_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        Self {
            video_format_id,
            audio_format_id,
            download_mode: self.download_mode,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionResult {
    pub platform: Platform,
    pub lane: JobLane,
    pub media_kind: MediaKind,
    pub title: Option<String>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub thumbnail_headers: HashMap<String, String>,
    pub items: Vec<ExtractedMedia>,
}

pub fn sanitize_filename(input: &str, max_len: usize) -> String {
    let mut cleaned = String::with_capacity(input.len());
    let mut pending_ws = false;

    for ch in input.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            continue;
        }

        if ch.is_whitespace() {
            pending_ws = true;
            continue;
        }

        if pending_ws {
            if !cleaned.is_empty() && !cleaned.ends_with('_') {
                cleaned.push('_');
            }
            pending_ws = false;
        }

        cleaned.push(ch);
    }

    let trimmed = cleaned.trim_matches(|c: char| c == '_' || c == '.' || c.is_whitespace());
    let limit = max_len.max(1);
    let truncated: String = trimmed.chars().take(limit).collect();
    let final_stem = truncated.trim_end_matches(['.', '_']);

    if final_stem.is_empty() {
        return "media".to_owned();
    }

    if is_windows_reserved_name(final_stem) {
        format!("_{final_stem}")
    } else {
        final_stem.to_owned()
    }
}

pub fn infer_extension_from_url(url: &str, kind: MediaKind) -> String {
    let path = strip_query_and_fragment(url);
    let last_segment = path.rsplit('/').next().unwrap_or("");
    if let Some((_, ext)) = last_segment.rsplit_once('.') {
        let lower = ext.to_ascii_lowercase();
        if is_known_media_ext(&lower) {
            return lower;
        }
    }

    match kind {
        MediaKind::Image => "jpg".to_owned(),
        MediaKind::Video => "mp4".to_owned(),
        MediaKind::Audio => "m4a".to_owned(),
        _ => "bin".to_owned(),
    }
}

pub fn choose_remux_container(video_ext: &str, audio_ext: &str) -> String {
    let v = video_ext.to_ascii_lowercase();
    let a = audio_ext.to_ascii_lowercase();
    if matches!(v.as_str(), "mp4" | "m4v" | "mov")
        && matches!(a.as_str(), "m4a" | "aac" | "mp4" | "mp3")
    {
        "mp4".to_owned()
    } else {
        "mkv".to_owned()
    }
}

pub(crate) fn is_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

pub fn strip_query_and_fragment(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

pub(crate) fn is_known_media_ext(ext: &str) -> bool {
    KNOWN_MEDIA_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

pub(crate) fn is_image_ext(ext: &str) -> bool {
    IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

pub(crate) fn is_audio_ext(ext: &str) -> bool {
    AUDIO_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

pub fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

#[cfg(test)]
mod tests {
    use super::is_windows_reserved_name;

    #[test]
    fn is_windows_reserved_name_checks_stem_before_first_dot() {
        assert!(is_windows_reserved_name("CON"));
        assert!(is_windows_reserved_name("CON.mp4"));
        assert!(is_windows_reserved_name("nul.txt"));
        assert!(is_windows_reserved_name("aux.jpg"));
        assert!(is_windows_reserved_name("COM1.tar.gz"));
        assert!(!is_windows_reserved_name("normal.mp4"));
        assert!(!is_windows_reserved_name("CON2.mp4"));
    }
}
