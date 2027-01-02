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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectMediaItem {
    pub url: String,
    pub media_kind: MediaKind,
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
    #[serde(default, skip_serializing)]
    pub owner_id: Option<Uuid>,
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
    #[serde(default)]
    pub owner_id: Option<Uuid>,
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
        || matches_domain(&normalized, "fb.me")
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

fn extract_host_and_path_segments(url: &str) -> Option<(String, Vec<String>)> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }

    let without_scheme = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };

    let (authority, rest) = match without_scheme.find(['/', '?', '#', '\\']) {
        Some(idx) => (&without_scheme[..idx], &without_scheme[idx..]),
        None => (without_scheme, ""),
    };

    let host_port = match authority.rsplit_once('@') {
        Some((_, r)) => r,
        None => authority,
    };

    let host = if host_port.starts_with('[') {
        host_port
    } else {
        host_port.split(':').next().unwrap_or("")
    };

    let normalized_host = host.trim_end_matches('.').to_ascii_lowercase();
    if normalized_host.is_empty() {
        return None;
    }

    let path = rest.split(['?', '#']).next().unwrap_or("");
    let segments = path
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(|seg| seg.to_ascii_lowercase())
        .collect();

    Some((normalized_host, segments))
}

pub fn is_tiktok_photo_url(url: &str) -> bool {
    if detect_platform(url) != Platform::Tiktok {
        return false;
    }
    let Some((_, segs)) = extract_host_and_path_segments(url) else {
        return false;
    };
    segs.iter().any(|s| s == "photo")
}

pub fn is_instagram_gallery_preferred_url(url: &str) -> bool {
    if detect_platform(url) != Platform::Instagram {
        return false;
    }
    let Some((_, segs)) = extract_host_and_path_segments(url) else {
        return false;
    };
    let refs: Vec<&str> = segs.iter().map(String::as_str).collect();
    match refs.as_slice() {
        ["p", _] => true,
        ["stories", user] => *user != "highlights" && !user.is_empty(),
        [user, "highlights"] => is_valid_instagram_username(user),
        ["stories", _, _] => true,
        [user, "p", _] => !matches!(*user, "reel" | "reels" | "tv"),
        _ => false,
    }
}

pub fn instagram_avatar_url(url: &str) -> Option<String> {
    if detect_platform(url) != Platform::Instagram {
        return None;
    }
    let (_, segs) = extract_host_and_path_segments(url)?;
    let refs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let username = match refs.as_slice() {
        [username] | [username, "avatar"] => *username,
        _ => return None,
    };
    if !is_valid_instagram_username(username) {
        return None;
    }
    Some(format!("https://www.instagram.com/{username}/avatar/"))
}

fn is_valid_instagram_username(username: &str) -> bool {
    !(username.is_empty()
        || username.len() > 30
        || username.starts_with('.')
        || username.ends_with('.')
        || username.contains("..")
        || !username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
        || matches!(
            username,
            "p" | "reel"
                | "reels"
                | "tv"
                | "stories"
                | "explore"
                | "accounts"
                | "direct"
                | "about"
                | "legal"
                | "privacy"
                | "terms"
                | "developer"
                | "developers"
                | "directory"
                | "lite"
                | "web"
                | "api"
                | "static"
                | "challenge"
                | "consent"
                | "session"
                | "emails"
                | "download"
                | "settings"
                | "your_activity"
                | "create"
                | "graphql"
                | "oauth"
                | "audio"
                | "nametag"
                | "ar"
                | "call"
                | "channel"
                | "tags"
                | "locations"
                | "popular"
                | "public"
        ))
}

pub fn is_facebook_photo_url(url: &str) -> bool {
    if detect_platform(url) != Platform::Facebook {
        return false;
    }
    let Some((_, segs)) = extract_host_and_path_segments(url) else {
        return false;
    };
    let refs: Vec<&str> = segs.iter().map(String::as_str).collect();
    matches!(
        refs.as_slice(),
        ["photo" | "photo.php", ..] | ["media", "set", ..]
    )
}

pub fn is_facebook_post_url(url: &str) -> bool {
    if detect_platform(url) != Platform::Facebook {
        return false;
    }
    let Some((_, segs)) = extract_host_and_path_segments(url) else {
        return false;
    };
    let refs: Vec<&str> = segs.iter().map(String::as_str).collect();
    matches!(
        refs.as_slice(),
        [_, "posts", _, ..]
            | ["permalink.php"]
            | ["story.php"]
            | ["groups", _, "posts", _]
            | ["groups", _, "permalink", _]
    )
}

pub fn is_facebook_share_url(url: &str) -> bool {
    if detect_platform(url) != Platform::Facebook {
        return false;
    }
    let Some((host, segs)) = extract_host_and_path_segments(url) else {
        return false;
    };
    matches_domain(&host, "fb.watch")
        || matches_domain(&host, "fb.me")
        || segs.first().map(String::as_str) == Some("share")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_platform_recognizes_fb_me() {
        assert_eq!(detect_platform("https://fb.me/abc123"), Platform::Facebook);
        assert_eq!(
            detect_platform("https://www.fb.me/share/p/1"),
            Platform::Facebook
        );
        assert_eq!(detect_platform("https://notfb.me/abc"), Platform::Unknown);
    }

    #[test]
    fn tiktok_photo_url_classifier() {
        assert!(is_tiktok_photo_url(
            "https://www.tiktok.com/@creator/photo/7381234567890?lang=en"
        ));
        assert!(is_tiktok_photo_url(
            "https://m.tiktok.com/@creator/PHOTO/123#frag"
        ));
        assert!(!is_tiktok_photo_url(
            "https://www.tiktok.com/@creator/video/7381234567890"
        ));
        assert!(!is_tiktok_photo_url(
            "https://www.instagram.com/@creator/photo/123"
        ));
    }

    #[test]
    fn instagram_gallery_preferred_url_classifier() {
        assert!(is_instagram_gallery_preferred_url(
            "https://www.instagram.com/p/C8abc123/"
        ));
        assert!(is_instagram_gallery_preferred_url(
            "https://www.instagram.com/someuser/p/C8abc123/?img_index=2"
        ));
        assert!(is_instagram_gallery_preferred_url(
            "https://www.instagram.com/stories/someuser/123456789/"
        ));
        assert!(is_instagram_gallery_preferred_url(
            "https://www.instagram.com/stories/highlights/17912345678/"
        ));
        assert!(is_instagram_gallery_preferred_url(
            "https://www.instagram.com/stories/nasa/"
        ));
        assert!(is_instagram_gallery_preferred_url(
            "https://www.instagram.com/nasa/highlights/"
        ));
        assert!(!is_instagram_gallery_preferred_url(
            "https://www.instagram.com/stories/highlights/"
        ));
        assert!(!is_instagram_gallery_preferred_url(
            "https://www.instagram.com/reel/C8abc123/"
        ));
        assert!(!is_instagram_gallery_preferred_url(
            "https://www.instagram.com/reels/C8abc123/"
        ));
        assert!(!is_instagram_gallery_preferred_url(
            "https://www.instagram.com/tv/C8abc123/"
        ));
        assert!(!is_instagram_gallery_preferred_url(
            "https://www.instagram.com/p/"
        ));
        assert!(!is_instagram_gallery_preferred_url(
            "https://www.facebook.com/p/C8abc123/"
        ));
    }

    #[test]
    fn facebook_photo_post_and_share_url_classifiers() {
        assert!(is_facebook_photo_url(
            "https://www.facebook.com/photo/?fbid=123&set=a.456"
        ));
        assert!(is_facebook_photo_url(
            "https://www.facebook.com/photo.php?fbid=123"
        ));
        assert!(is_facebook_photo_url(
            "https://www.facebook.com/media/set/?set=a.123"
        ));
        assert!(!is_facebook_photo_url(
            "https://www.facebook.com/media/settings"
        ));
        assert!(!is_facebook_photo_url(
            "https://www.facebook.com/reel/12345"
        ));

        assert!(is_facebook_post_url(
            "https://www.facebook.com/page/posts/123456"
        ));
        assert!(is_facebook_post_url(
            "https://www.facebook.com/page/posts/slug/123456/"
        ));
        assert!(is_facebook_post_url(
            "https://www.facebook.com/permalink.php?story_fbid=1&id=2"
        ));
        assert!(is_facebook_post_url(
            "https://m.facebook.com/story.php?story_fbid=1&id=2"
        ));
        assert!(is_facebook_post_url(
            "https://www.facebook.com/groups/mygroup/posts/999/"
        ));
        assert!(is_facebook_post_url(
            "https://www.facebook.com/groups/mygroup/permalink/888"
        ));
        assert!(!is_facebook_post_url(
            "https://www.facebook.com/reel/12345"
        ));
        assert!(!is_facebook_post_url(
            "https://www.facebook.com/watch/?v=12345"
        ));

        assert!(is_facebook_share_url("https://fb.watch/abc123/"));
        assert!(is_facebook_share_url("https://fb.me/xyz999"));
        assert!(is_facebook_share_url(
            "https://www.facebook.com/share/p/12345/"
        ));
        assert!(is_facebook_share_url(
            "https://m.facebook.com/share/v/67890/"
        ));
        assert!(!is_facebook_share_url(
            "https://www.facebook.com/page/posts/12345"
        ));
        assert!(!is_facebook_share_url("https://example.com/share/p/12345"));
    }

    #[test]
    fn instagram_avatar_url_normalizes_and_validates() {
        assert_eq!(
            instagram_avatar_url("https://www.instagram.com/nasa/?igsh=xyz"),
            Some("https://www.instagram.com/nasa/avatar/".to_owned())
        );
        assert_eq!(
            instagram_avatar_url("https://instagram.com/NASA/avatar/"),
            Some("https://www.instagram.com/nasa/avatar/".to_owned())
        );
        assert_eq!(
            instagram_avatar_url("https://instagr.am/user_name.1/"),
            Some("https://www.instagram.com/user_name.1/avatar/".to_owned())
        );
        assert_eq!(
            instagram_avatar_url("https://www.instagram.com/nasa/AVATAR?a=1#b"),
            Some("https://www.instagram.com/nasa/avatar/".to_owned())
        );
        assert_eq!(
            instagram_avatar_url(&format!("https://www.instagram.com/{}/", "a".repeat(30))),
            Some(format!(
                "https://www.instagram.com/{}/avatar/",
                "a".repeat(30)
            ))
        );

        // Reserved top-level routes
        for route in [
            "p",
            "reel",
            "reels",
            "tv",
            "stories",
            "explore",
            "accounts",
            "direct",
            "about",
            "legal",
            "privacy",
            "terms",
            "developer",
            "developers",
            "directory",
            "lite",
            "web",
            "api",
            "static",
            "challenge",
            "consent",
            "session",
            "emails",
            "download",
            "settings",
            "your_activity",
            "create",
            "graphql",
            "oauth",
            "audio",
            "nametag",
            "ar",
            "call",
            "channel",
            "tags",
            "locations",
            "popular",
            "public",
        ] {
            assert_eq!(
                instagram_avatar_url(&format!("https://www.instagram.com/{route}/")),
                None,
                "reserved route {route} should return None"
            );
        }

        // Subpaths other than /avatar
        for url in [
            "https://www.instagram.com/",
            "https://www.instagram.com/p/abc/",
            "https://www.instagram.com/nasa/reels/",
            "https://www.instagram.com/nasa/p/1/",
            "https://www.instagram.com/nasa/avatar/extra/",
            "https://www.instagram.com/nasa/following/",
        ] {
            assert_eq!(instagram_avatar_url(url), None, "url={url}");
        }

        // Invalid dots, chars, length
        let too_long = format!("https://www.instagram.com/{}/", "a".repeat(31));
        for url in [
            "https://www.instagram.com/..bad/",
            "https://www.instagram.com/.lead/",
            "https://www.instagram.com/trail./",
            "https://www.instagram.com/a..b/",
            "https://www.instagram.com/bad-char/",
            "https://www.instagram.com/bad%20char/",
            too_long.as_str(),
        ] {
            assert_eq!(instagram_avatar_url(url), None, "invalid url={url}");
        }

        // Non-Instagram domains
        assert_eq!(instagram_avatar_url("https://www.facebook.com/nasa/"), None);
        assert_eq!(instagram_avatar_url("https://example.com/nasa/avatar/"), None);
    }
}
