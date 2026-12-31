use std::collections::HashMap;
use std::str::FromStr;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Facebook,
    Instagram,
    Tiktok,
    Youtube,
    Unknown,
}

impl Platform {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Facebook => "facebook",
            Self::Instagram => "instagram",
            Self::Tiktok => "tiktok",
            Self::Youtube => "youtube",
            Self::Unknown => "unknown",
        }
    }
}

impl FromStr for Platform {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "facebook" => Ok(Self::Facebook),
            "instagram" => Ok(Self::Instagram),
            "tiktok" => Ok(Self::Tiktok),
            "youtube" => Ok(Self::Youtube),
            "unknown" => Ok(Self::Unknown),
            other => Err(format!("unknown platform: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    Video,
    Album,
    Audio,
    Unknown,
}

impl MediaKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Album => "album",
            Self::Audio => "audio",
            Self::Unknown => "unknown",
        }
    }
}

impl FromStr for MediaKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "image" => Ok(Self::Image),
            "video" => Ok(Self::Video),
            "album" => Ok(Self::Album),
            "audio" => Ok(Self::Audio),
            "unknown" => Ok(Self::Unknown),
            other => Err(format!("unknown media_kind: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobLane {
    Direct,
    Server,
}

impl JobLane {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Server => "server",
        }
    }
}

impl FromStr for JobLane {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "direct" => Ok(Self::Direct),
            "server" => Ok(Self::Server),
            other => Err(format!("unknown job lane: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Extracting,
    Downloading,
    Remuxing,
    Completed,
    Failed,
    Canceled,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Extracting => "extracting",
            Self::Downloading => "downloading",
            Self::Remuxing => "remuxing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }
}

impl FromStr for JobStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "queued" => Ok(Self::Queued),
            "extracting" => Ok(Self::Extracting),
            "downloading" => Ok(Self::Downloading),
            "remuxing" => Ok(Self::Remuxing),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "canceled" => Ok(Self::Canceled),
            other => Err(format!("unknown job status: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackDelivery {
    #[default]
    DirectHttp,
    ManifestFfmpeg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadMode {
    #[default]
    Auto,
    Merged,
    VideoOnly,
    AudioOnly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirectMediaItem {
    pub url: String,
    pub audio_url: Option<String>,
    pub filename_hint: Option<String>,
    pub media_kind: MediaKind,
    #[serde(default)]
    pub delivery: TrackDelivery,
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFile {
    pub storage_key: String,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: u64,
    pub crc32: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: Uuid,
    pub source_url: String,
    pub platform: Platform,
    pub lane: JobLane,
    pub media_kind: MediaKind,
    pub title: Option<String>,
    pub status: JobStatus,
    pub progress_percent: f32,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
    pub output_files: Vec<StoredFile>,
    pub expires_at_ms: Option<i64>,
    pub error_message: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewJobRecord {
    pub id: Uuid,
    pub source_url: String,
    pub platform: Platform,
    pub lane: JobLane,
    pub media_kind: MediaKind,
    pub title: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct JobPatch {
    pub status: Option<JobStatus>,
    pub media_kind: Option<MediaKind>,
    pub title: Option<Option<String>>,
    pub progress_percent: Option<f32>,
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<Option<u64>>,
    pub speed_bps: Option<u64>,
    pub output_files: Option<Vec<StoredFile>>,
    pub expires_at_ms: Option<Option<i64>>,
    pub error_message: Option<Option<String>>,
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

pub fn detect_platform(url: &str) -> Platform {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Platform::Unknown;
    }

    let without_scheme = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };

    let authority = without_scheme
        .split(['/', '?', '#', '\\'])
        .next()
        .unwrap_or("");

    let host_port = match authority.rsplit_once('@') {
        Some((_, rest)) => rest,
        None => authority,
    };

    let host = if host_port.starts_with('[') {
        host_port
    } else {
        host_port.split(':').next().unwrap_or("")
    };

    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        return Platform::Unknown;
    }

    if matches_domain(&normalized, "facebook.com")
        || matches_domain(&normalized, "fb.watch")
        || matches_domain(&normalized, "fb.com")
    {
        Platform::Facebook
    } else if matches_domain(&normalized, "instagram.com")
        || matches_domain(&normalized, "instagr.am")
    {
        Platform::Instagram
    } else if matches_domain(&normalized, "tiktok.com")
        || matches_domain(&normalized, "tiktokv.com")
    {
        Platform::Tiktok
    } else if matches_domain(&normalized, "youtube.com")
        || matches_domain(&normalized, "youtu.be")
        || matches_domain(&normalized, "youtube-nocookie.com")
    {
        Platform::Youtube
    } else {
        Platform::Unknown
    }
}

fn matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}
