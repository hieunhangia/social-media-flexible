use serde::Deserialize;
use serde::Serialize;

use crate::core::error::AppError;
use crate::core::models::Platform;

const DEFAULT_UNKNOWN_MESSAGE: &str = "Không thể tải nội dung này. Vui lòng thử lại.";

const STDERR_ERROR_INDICATORS: &[&str] = &[
    "error:",
    "[error]",
    "http error",
    "status ==",
    "statuscode",
    "status_code",
    "exception",
    "region locked",
    "blocked",
    "forbidden",
    "unavailable",
    "not available",
    "private",
    "login",
    "bot",
    "drm",
    "timeout",
    "timed out",
    "no space",
    "403",
    "404",
    "429",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientSurface {
    Web,
    Desktop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserErrorKind {
    // Platform-specific
    YoutubeBotCheck,
    YoutubeMembersOnly,
    YoutubeAgeRestricted,
    YoutubePremiereOrLive,
    YoutubeCopyrightRemoved,
    YoutubeGeoBlocked,
    YoutubePrivate,
    YoutubeUnavailable,
    TiktokRegionLocked,
    TiktokIpBlocked,
    TiktokPrivateOrLogin,
    TiktokUnavailable,
    FacebookPrivateOrLogin,
    FacebookUnavailableOrLogin,
    FacebookUnavailable,
    InstagramLoginOrRateLimit,
    InstagramUnavailableOrLogin,
    InstagramUnavailable,
    // Generic
    Canceled,
    InterruptedByRestart,
    Unauthorized,
    FileExpired,
    JobNotFound,
    FileNotFound,
    InvalidRange,
    InvalidUrl,
    InvalidInput,
    InvalidJobState,
    InvalidCookiesConfig,
    DrmProtected,
    LiveStreamNotSupported,
    GeoRestricted,
    AgeRestricted,
    PrivateOrLoginRequired,
    ContentNotFound,
    RateLimited,
    AccessForbidden,
    UnsupportedUrl,
    NoMediaFound,
    ToolMissing,
    Timeout,
    NetworkError,
    StorageOrDiskFull,
    StorageError,
    MediaProcessingFailed,
    UpstreamServerError,
    InternalError,
    Unknown,
}

impl UserErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::YoutubeBotCheck => "youtube_bot_check",
            Self::YoutubeMembersOnly => "youtube_members_only",
            Self::YoutubeAgeRestricted => "youtube_age_restricted",
            Self::YoutubePremiereOrLive => "youtube_premiere_or_live",
            Self::YoutubeCopyrightRemoved => "youtube_copyright_removed",
            Self::YoutubeGeoBlocked => "youtube_geo_blocked",
            Self::YoutubePrivate => "youtube_private",
            Self::YoutubeUnavailable => "youtube_unavailable",
            Self::TiktokRegionLocked => "tiktok_region_locked",
            Self::TiktokIpBlocked => "tiktok_ip_blocked",
            Self::TiktokPrivateOrLogin => "tiktok_private_or_login",
            Self::TiktokUnavailable => "tiktok_unavailable",
            Self::FacebookPrivateOrLogin => "facebook_private_or_login",
            Self::FacebookUnavailableOrLogin => "facebook_unavailable_or_login",
            Self::FacebookUnavailable => "facebook_unavailable",
            Self::InstagramLoginOrRateLimit => "instagram_login_or_rate_limit",
            Self::InstagramUnavailableOrLogin => "instagram_unavailable_or_login",
            Self::InstagramUnavailable => "instagram_unavailable",
            Self::Canceled => "canceled",
            Self::InterruptedByRestart => "interrupted_by_restart",
            Self::Unauthorized => "unauthorized",
            Self::FileExpired => "file_expired",
            Self::JobNotFound => "job_not_found",
            Self::FileNotFound => "file_not_found",
            Self::InvalidRange => "invalid_range",
            Self::InvalidUrl => "invalid_url",
            Self::InvalidInput => "invalid_input",
            Self::InvalidJobState => "invalid_job_state",
            Self::InvalidCookiesConfig => "invalid_cookies_config",
            Self::DrmProtected => "drm_protected",
            Self::LiveStreamNotSupported => "live_stream_not_supported",
            Self::GeoRestricted => "geo_restricted",
            Self::AgeRestricted => "age_restricted",
            Self::PrivateOrLoginRequired => "private_or_login_required",
            Self::ContentNotFound => "content_not_found",
            Self::RateLimited => "rate_limited",
            Self::AccessForbidden => "access_forbidden",
            Self::UnsupportedUrl => "unsupported_url",
            Self::NoMediaFound => "no_media_found",
            Self::ToolMissing => "tool_missing",
            Self::Timeout => "timeout",
            Self::NetworkError => "network_error",
            Self::StorageOrDiskFull => "storage_or_disk_full",
            Self::StorageError => "storage_error",
            Self::MediaProcessingFailed => "media_processing_failed",
            Self::UpstreamServerError => "upstream_server_error",
            Self::InternalError => "internal_error",
            Self::Unknown => "unknown",
        }
    }

    pub fn requires_cookie(self) -> bool {
        matches!(
            self,
            Self::PrivateOrLoginRequired
                | Self::FacebookPrivateOrLogin
                | Self::FacebookUnavailableOrLogin
                | Self::TiktokPrivateOrLogin
                | Self::InstagramLoginOrRateLimit
                | Self::InstagramUnavailableOrLogin
                | Self::YoutubePrivate
                | Self::YoutubeAgeRestricted
                | Self::YoutubeBotCheck
                | Self::AgeRestricted
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserError {
    pub kind: UserErrorKind,
    pub code: &'static str,
    pub message: String,
    pub requires_cookie: bool,
}

impl UserError {
    fn new(kind: UserErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            code: kind.code(),
            message: message.into(),
            requires_cookie: kind.requires_cookie(),
        }
    }

    fn from_kind(kind: UserErrorKind, surface: ClientSurface) -> Self {
        Self::new(kind, message_for_kind(kind, surface))
    }
}

pub fn format_job_error(
    platform: Platform,
    raw_message: Option<&str>,
    surface: ClientSurface,
) -> UserError {
    let Some(raw) = raw_message.map(str::trim).filter(|s| !s.is_empty()) else {
        return UserError::new(UserErrorKind::Unknown, DEFAULT_UNKNOWN_MESSAGE);
    };
    classify_raw_error(platform, raw, surface)
}

pub fn format_app_error(
    err: &AppError,
    platform: Option<Platform>,
    surface: ClientSurface,
) -> UserError {
    match err {
        AppError::Canceled(_) => UserError::from_kind(UserErrorKind::Canceled, surface),
        AppError::Unauthorized(msg) => {
            let lower = msg.to_ascii_lowercase();
            let text = if lower.contains("not configured") {
                "Máy chủ chưa cấu hình mã truy cập."
            } else if lower.contains("missing api token") {
                "Vui lòng nhập mã truy cập trước khi tiếp tục."
            } else if lower.contains("invalid api token") {
                "Mã truy cập chưa đúng. Vui lòng kiểm tra và nhập lại."
            } else {
                "Phiên hoặc liên kết tải không hợp lệ hoặc đã hết quyền truy cập."
            };
            UserError::new(UserErrorKind::Unauthorized, text)
        }
        AppError::Gone(_) => UserError::from_kind(UserErrorKind::FileExpired, surface),
        AppError::RangeNotSatisfiable(_) => {
            UserError::from_kind(UserErrorKind::InvalidRange, surface)
        }
        AppError::NotFound(msg) => {
            let lower = msg.to_ascii_lowercase();
            let kind = if lower.contains("job ") {
                UserErrorKind::JobNotFound
            } else if lower.contains("file ") {
                UserErrorKind::FileNotFound
            } else {
                UserErrorKind::ContentNotFound
            };
            UserError::from_kind(kind, surface)
        }
        AppError::BadRequest(msg) => {
            let lower = msg.to_ascii_lowercase();
            let kind = if lower.contains("cookie code") {
                UserErrorKind::InvalidCookiesConfig
            } else if lower.contains("only failed or canceled")
                || lower.contains("only server lane")
            {
                UserErrorKind::InvalidJobState
            } else if lower.contains("source_url")
                || lower.contains("invalid source url")
                || lower.contains("http:// or https://")
                || lower.contains("url")
            {
                UserErrorKind::InvalidUrl
            } else {
                UserErrorKind::InvalidInput
            };
            UserError::from_kind(kind, surface)
        }
        AppError::Storage(msg) => {
            let lower = msg.to_ascii_lowercase();
            let kind = if contains_any(&lower, &["no space", "disk full", "enospc"]) {
                UserErrorKind::StorageOrDiskFull
            } else {
                UserErrorKind::StorageError
            };
            UserError::from_kind(kind, surface)
        }
        AppError::Download(msg) | AppError::ExternalTool(msg) => {
            classify_raw_error(platform.unwrap_or(Platform::Unknown), msg, surface)
        }
        AppError::Internal(msg) => {
            let classified =
                classify_raw_error(platform.unwrap_or(Platform::Unknown), msg, surface);
            if classified.kind == UserErrorKind::Unknown {
                UserError::from_kind(UserErrorKind::InternalError, surface)
            } else {
                classified
            }
        }
    }
}

pub fn classify_raw_error(
    platform: Platform,
    raw_message: &str,
    surface: ClientSurface,
) -> UserError {
    let trimmed = raw_message.trim();
    if trimmed.is_empty() {
        return UserError::new(UserErrorKind::Unknown, DEFAULT_UNKNOWN_MESSAGE);
    }

    let raw_lower = trimmed.to_ascii_lowercase().replace('’', "'");
    let lower = strip_missing_gallery_dl_fallback(&raw_lower);
    let cleaned = strip_cookie_hints(lower);
    let effective_platform = resolve_effective_platform(platform, lower);

    let kind = classify_priority_one(lower)
        .or_else(|| classify_platform_specific(effective_platform, lower, &cleaned))
        .or_else(|| classify_generic(lower, &cleaned))
        .unwrap_or(UserErrorKind::Unknown);

    UserError::from_kind(kind, surface)
}

pub fn extract_stderr_excerpt(stderr: &str, max_chars: usize) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return String::new();
    }

    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }

    let prioritized_lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            contains_any(&lower, STDERR_ERROR_INDICATORS)
        })
        .collect();

    let prioritized = if prioritized_lines.is_empty() {
        None
    } else {
        let joined = prioritized_lines.join("\n");
        if joined.chars().count() <= max_chars {
            return joined;
        }
        Some(joined)
    };

    let source = prioritized.as_deref().unwrap_or(trimmed);
    let chars: Vec<char> = source.chars().collect();
    if chars.len() <= max_chars {
        return source.to_owned();
    }

    if max_chars < 10 {
        return chars.into_iter().take(max_chars).collect();
    }

    let sep = " ... ";
    let head = max_chars / 2;
    let tail = max_chars.saturating_sub(head + sep.len());

    let mut out = String::with_capacity(source.len().min(max_chars * 4));
    out.extend(chars.iter().take(head));
    out.push_str(sep);
    if tail > 0 {
        out.extend(chars.iter().skip(chars.len().saturating_sub(tail)));
    }
    out
}

const UPSTREAM_5XX_PATTERNS: &[&str] = &[
    "http error 500",
    "http error 502",
    "http error 503",
    "http error 504",
    "http status 500",
    "http status 502",
    "http status 503",
    "http status 504",
    "returned http 500",
    "returned http 502",
    "returned http 503",
    "returned http 504",
    "bad gateway",
    "service unavailable",
    "internal server error",
];

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn contains_numeric_token(haystack: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(rel_idx) = haystack[offset..].find(token) {
        let start = offset + rel_idx;
        let end = start + token.len();
        let prev_is_digit = start > 0 && bytes[start - 1].is_ascii_digit();
        let next_is_digit = end < bytes.len() && bytes[end].is_ascii_digit();
        if !prev_is_digit && !next_is_digit {
            return true;
        }
        let step = haystack[start..].chars().next().map_or(1, char::len_utf8);
        offset = start + step;
    }
    false
}

fn contains_any_numeric_token(haystack: &str, tokens: &[&str]) -> bool {
    tokens
        .iter()
        .any(|token| contains_numeric_token(haystack, token))
}

fn is_upstream_5xx(lower: &str) -> bool {
    contains_any(lower, UPSTREAM_5XX_PATTERNS)
}

fn is_rate_limited(lower: &str) -> bool {
    contains_numeric_token(lower, "429")
        || contains_any(
            lower,
            &[
                "http error 429",
                "http status 429",
                "returned http 429",
                "too many requests",
                "rate limit",
                "rate-limit",
                "please wait a few minutes",
            ],
        )
}

fn strip_missing_gallery_dl_fallback(lower: &str) -> &str {
    if let Some((prefix, tail)) = lower.split_once("; gallery-dl fallback failed:")
        && tail.contains("failed to spawn gallery-dl")
        && !prefix.contains("failed to spawn yt-dlp")
    {
        return prefix.trim_end();
    }
    lower
}

fn strip_cookie_hints(lower: &str) -> String {
    let mut out = lower.to_owned();
    for pattern in [
        "use --cookies-from-browser or --cookies for the authentication.",
        "use --cookies-from-browser or --cookies for the authentication",
        "use --cookies-from-browser or --cookies",
        "see  https://github.com/yt-dlp/yt-dlp/wiki/faq#how-do-i-pass-cookies-to-yt-dlp",
        "see https://github.com/yt-dlp/yt-dlp/wiki/faq#how-do-i-pass-cookies-to-yt-dlp",
        "see https://github.com/yt-dlp/yt-dlp/wiki/faq",
        "https://github.com/yt-dlp/yt-dlp/wiki/faq#how-do-i-pass-cookies-to-yt-dlp",
        "https://github.com/yt-dlp/yt-dlp/wiki/extractors#exporting-youtube-cookies",
        "how-do-i-pass-cookies",
        "--cookies-from-browser",
        "--cookies",
        "for how to manually pass cookies",
        "manually pass cookies",
        "exporting youtube cookies",
        "exporting-youtube-cookies",
        "pass cookies to yt-dlp",
    ] {
        out = out.replace(pattern, " ");
    }
    out
}

fn resolve_effective_platform(platform: Platform, lower: &str) -> Platform {
    if platform != Platform::Unknown {
        return platform;
    }
    if contains_any(
        lower,
        &[
            "[youtube]",
            "youtube.com",
            "youtu.be",
            "youtube-nocookie",
            "youtubepot",
            "po token",
            "sabr",
            "youtube:",
        ],
    ) {
        Platform::Youtube
    } else if contains_any(lower, &["[tiktok]", "tiktok.com", "tiktokv.com", "tiktok"]) {
        Platform::Tiktok
    } else if contains_any(
        lower,
        &["[facebook]", "facebook.com", "fb.watch", "fbcdn", "facebook"],
    ) {
        Platform::Facebook
    } else if contains_any(
        lower,
        &[
            "[instagram]",
            "instagram.com",
            "instagr.am",
            "cdninstagram",
            "instagram",
        ],
    ) {
        Platform::Instagram
    } else {
        Platform::Unknown
    }
}

fn classify_priority_one(lower: &str) -> Option<UserErrorKind> {
    if contains_any(lower, &["canceled", "cancelled"]) {
        return Some(UserErrorKind::Canceled);
    }
    if lower.contains("interrupted by server restart") {
        return Some(UserErrorKind::InterruptedByRestart);
    }
    if contains_any(
        lower,
        &[
            "invalid cookie code",
            "failed to create ephemeral cookie",
            "failed to write ephemeral cookie",
        ],
    ) {
        return Some(UserErrorKind::InvalidCookiesConfig);
    }
    if contains_any(
        lower,
        &[
            "failed to spawn yt-dlp",
            "failed to spawn gallery-dl",
            "failed to spawn ffmpeg",
            "failed to open ffmpeg stdin pipe",
        ],
    ) {
        return Some(UserErrorKind::ToolMissing);
    }
    if contains_any(
        lower,
        &[
            "only drm-protected",
            "protected by drm",
            "drm protected",
            "has_drm",
            "widevine",
            "playready",
            "fairplay",
            "aes-128 key",
            "encrypted stream",
            "contentprotection",
        ],
    ) {
        return Some(UserErrorKind::DrmProtected);
    }
    None
}

fn classify_platform_specific(
    platform: Platform,
    lower: &str,
    cleaned: &str,
) -> Option<UserErrorKind> {
    match platform {
        Platform::Youtube => {
            if contains_any(
                lower,
                &[
                    "not a bot",
                    "confirm you're not a bot",
                    "po token",
                    "sabr",
                    "captcha challenge before playback",
                    "requiring a captcha challenge",
                ],
            ) || (lower.contains("sign in to confirm you")
                && !contains_any(
                    lower,
                    &[
                        "confirm your age",
                        "age-restricted",
                        "age restricted",
                        "inappropriate for some users",
                    ],
                ))
            {
                Some(UserErrorKind::YoutubeBotCheck)
            } else if contains_any(
                lower,
                &[
                    "members-only",
                    "members only",
                    "join this channel",
                    "channel members",
                ],
            ) {
                Some(UserErrorKind::YoutubeMembersOnly)
            } else if contains_any(
                lower,
                &[
                    "age-restricted",
                    "age restricted",
                    "confirm your age",
                    "inappropriate for some users",
                ],
            ) {
                Some(UserErrorKind::YoutubeAgeRestricted)
            } else if contains_any(
                lower,
                &[
                    "premieres in",
                    "live event will begin",
                    "live stream recording is not available",
                    "upcoming",
                    "this live event",
                    "live stream is offline",
                    "live stream is currently active",
                    "live event or premiere has not started",
                ],
            ) {
                Some(UserErrorKind::YoutubePremiereOrLive)
            } else if contains_any(
                lower,
                &[
                    "copyright claim",
                    "copyright grounds",
                    "account associated with this video has been terminated",
                    "uploader has closed",
                    "account has been terminated",
                ],
            ) {
                Some(UserErrorKind::YoutubeCopyrightRemoved)
            } else if contains_any(
                lower,
                &[
                    "not made this video available in your country",
                    "blocked it in your country",
                    "geo-restricted",
                    "geo restricted",
                    "not available in your country",
                    "not available in your region",
                    "geoblock",
                ],
            ) {
                Some(UserErrorKind::YoutubeGeoBlocked)
            } else if contains_any(lower, &["private video", "this video is private"]) {
                Some(UserErrorKind::YoutubePrivate)
            } else if contains_any(
                lower,
                &[
                    "video unavailable",
                    "this video is unavailable",
                    "this video is no longer available",
                ],
            ) {
                Some(UserErrorKind::YoutubeUnavailable)
            } else {
                None
            }
        }
        Platform::Tiktok => {
            if contains_numeric_token(lower, "10231")
                || contains_any(
                    lower,
                    &[
                        "region locked",
                        "region-locked",
                        "not available in your region",
                        "not available in your country",
                        "geo-restricted",
                        "geo restricted",
                        "geoblock",
                    ],
                )
            {
                Some(UserErrorKind::TiktokRegionLocked)
            } else if contains_numeric_token(lower, "10204")
                || contains_any(lower, &["your ip address is blocked", "ip address is blocked"])
            {
                Some(UserErrorKind::TiktokIpBlocked)
            } else if contains_any_numeric_token(lower, &["10216", "10222"])
                || contains_any(
                    lower,
                    &[
                        "private account",
                        "account is private",
                        "private video",
                        "friends only",
                        "friends-only",
                        "captcha",
                        "verify to continue",
                        "login required",
                        "requiring login",
                        "log in to view",
                        "log in for access",
                        "you do not have permission to view",
                        "you may need cookies",
                        "redirect to login",
                        "requires login",
                        "sign in",
                    ],
                )
            {
                Some(UserErrorKind::TiktokPrivateOrLogin)
            } else if !is_upstream_5xx(lower)
                && !is_rate_limited(lower)
                && (contains_any_numeric_token(lower, &["10202", "10203", "10217", "10221"])
                    || contains_any(
                        lower,
                        &[
                            "video currently unavailable",
                            "video is currently unavailable",
                            "item doesn't exist",
                            "couldn't find this video",
                            "could not be found",
                            "video not available",
                            "post is not available",
                            "not available",
                            "unavailable",
                            "deleted",
                            "removed",
                        ],
                    ))
            {
                Some(UserErrorKind::TiktokUnavailable)
            } else {
                None
            }
        }
        Platform::Facebook => {
            if contains_any(
                lower,
                &[
                    "must be logged in",
                    "login required",
                    "log in to continue",
                    "only available to",
                    "private",
                    "checkpoint",
                    "consent",
                    "redirect to login",
                    "redirected to login",
                    "redirect to challenge",
                ],
            ) || contains_any(cleaned, &["login", "log in", "sign in", "cookie"])
            {
                Some(UserErrorKind::FacebookPrivateOrLogin)
            } else if lower.contains("no video found") && lower.contains("without being logged-in")
            {
                Some(UserErrorKind::FacebookUnavailableOrLogin)
            } else if !is_upstream_5xx(lower)
                && !is_rate_limited(lower)
                && (contains_numeric_token(lower, "404")
                    || (lower.contains("no video found")
                        && (!lower.contains("gallery-dl fallback failed:")
                            || lower.contains("gallery-dl returned no downloadable media items")))
                    || contains_any(
                        lower,
                        &[
                            "this content isn't available",
                            "content isn't available",
                            "content is not available",
                            "broken link",
                            "may have been removed",
                            "video unavailable",
                            "not available",
                            "unavailable",
                            "not found",
                            "deleted",
                            "removed",
                        ],
                    ))
            {
                Some(UserErrorKind::FacebookUnavailable)
            } else {
                None
            }
        }
        Platform::Instagram => {
            if lower.contains("empty media response") && lower.contains("without being logged-in")
            {
                Some(UserErrorKind::InstagramUnavailableOrLogin)
            } else if contains_any(
                lower,
                &[
                    "please wait a few minutes",
                    "rate-limit reached",
                    "empty media response",
                    "checkpoint_required",
                    "challenge_required",
                    "login required",
                    "this content is unreachable",
                    "redirect to login",
                    "redirect to challenge",
                    "restricted video",
                    "only available for registered users",
                    "private account",
                    "restricted profile",
                ],
            ) || contains_any(cleaned, &["login", "log in", "sign in", "cookie", "private"])
            {
                Some(UserErrorKind::InstagramLoginOrRateLimit)
            } else if !is_upstream_5xx(lower)
                && !is_rate_limited(lower)
                && (contains_numeric_token(lower, "404")
                    || contains_any(
                        lower,
                        &[
                            "post does not exist",
                            "page isn't available",
                            "story has expired",
                            "not available",
                            "unavailable",
                            "not found",
                            "deleted",
                            "removed",
                        ],
                    ))
            {
                Some(UserErrorKind::InstagramUnavailable)
            } else {
                None
            }
        }
        Platform::Unknown => None,
    }
}

fn classify_generic(lower: &str, cleaned: &str) -> Option<UserErrorKind> {
    if contains_any(
        lower,
        &[
            "live stream is currently active",
            "live event or premiere has not started",
            "live stream is offline",
            "cannot download live",
        ],
    ) {
        Some(UserErrorKind::LiveStreamNotSupported)
    } else if contains_any(
        lower,
        &[
            "geo-restricted",
            "geo restricted",
            "region locked",
            "region-locked",
            "not available in your country",
            "not available in your region",
            "not available from your location",
            "blocked in your country",
            "geoblock",
        ],
    ) {
        Some(UserErrorKind::GeoRestricted)
    } else if contains_any(
        lower,
        &[
            "age-restricted",
            "age restricted",
            "confirm your age",
            "inappropriate for some users",
            "mature content",
        ],
    ) {
        Some(UserErrorKind::AgeRestricted)
    } else if contains_any(
        cleaned,
        &[
            "private",
            "login required",
            "log in",
            "sign in",
            "authentication",
            "members-only",
            "subscribers only",
            "followers only",
            "friends only",
            "http error 401",
            "http status 401",
            "returned http 401",
            "unauthorized",
            "cookie",
        ],
    ) {
        Some(UserErrorKind::PrivateOrLoginRequired)
    } else if is_rate_limited(lower) {
        Some(UserErrorKind::RateLimited)
    } else if is_upstream_5xx(lower) {
        Some(UserErrorKind::UpstreamServerError)
    } else if contains_numeric_token(lower, "404")
        || contains_any(
            lower,
            &[
                "http error 404",
                "http status 404",
                "returned http 404",
                "http error 410",
                "http status 410",
                "returned http 410",
                "not found",
                "deleted",
                "removed",
                "does not exist",
                "doesn't exist",
                "no longer available",
                "unavailable",
                "not available",
            ],
        )
    {
        Some(UserErrorKind::ContentNotFound)
    } else if contains_numeric_token(lower, "403")
        || contains_any(
            lower,
            &[
                "http error 403",
                "http status 403",
                "returned http 403",
                "forbidden",
                "access denied",
                "cloudflare",
                "captcha",
                "blocked",
                "challenge",
                "http error 451",
            ],
        )
    {
        Some(UserErrorKind::AccessForbidden)
    } else if contains_any(
        lower,
        &[
            "unsupported url",
            "invalid url",
            "bad url",
            "invalid source url",
            "source_url must start with",
        ],
    ) {
        Some(UserErrorKind::UnsupportedUrl)
    } else if contains_any(
        lower,
        &[
            "no video formats found",
            "no downloadable",
            "no usable entries",
            "no media",
            "without producing an output file",
            "unable to extract",
        ],
    ) {
        Some(UserErrorKind::NoMediaFound)
    } else if contains_any(lower, &["timed out", "timeout", "deadline has elapsed"]) {
        Some(UserErrorKind::Timeout)
    } else if contains_any(
        lower,
        &[
            "no space left",
            "disk full",
            "storage quota",
            "too large",
            "size limit",
            "file too big",
            "enospc",
        ],
    ) {
        Some(UserErrorKind::StorageOrDiskFull)
    } else if contains_any(
        lower,
        &[
            "ffmpeg exited",
            "ffmpeg pipe",
            "remux",
            "expected http 206",
            "byte mismatch",
            "truncated",
            "incomplete body",
            "incomplete segment",
            "invalid data found when processing input",
            "moov atom not found",
            "pkcs",
            "ciphertext",
            "crc32",
            "failed to parse yt-dlp json",
            "failed to parse gallery-dl json",
            "not valid utf-8",
        ],
    ) {
        Some(UserErrorKind::MediaProcessingFailed)
    } else if contains_any(
        lower,
        &[
            "dns",
            "failed to resolve",
            "name or service not known",
            "network is unreachable",
            "no route to host",
            "cannot assign requested address",
            "connection refused",
            "connection reset",
            "broken pipe",
            "unexpected eof",
            "error sending request",
            "tls",
            "ssl",
            "certificate",
            "network",
            "connection",
        ],
    ) {
        Some(UserErrorKind::NetworkError)
    } else {
        None
    }
}

fn message_for_kind(kind: UserErrorKind, surface: ClientSurface) -> &'static str {
    match kind {
        UserErrorKind::YoutubeBotCheck => match surface {
            ClientSurface::Web => {
                "YouTube đang chặn IP máy chủ (yêu cầu đăng nhập xác minh không phải bot). Hãy sao chép cookie từ extension và dán vào hộp thoại để lưu trên trình duyệt và tiếp tục tải."
            }
            ClientSurface::Desktop => {
                "YouTube đang yêu cầu xác minh không phải bot từ mạng hiện tại. Hãy sao chép cookie từ extension và dán vào Cài đặt hoặc thử lại sau."
            }
        },
        UserErrorKind::YoutubeMembersOnly => {
            "Video YouTube này chỉ dành cho hội viên của kênh nên chưa thể tải."
        }
        UserErrorKind::YoutubeAgeRestricted => match surface {
            ClientSurface::Web => {
                "Video YouTube này bị giới hạn độ tuổi và cần đăng nhập. Hãy sao chép cookie từ extension và dán vào hộp thoại để lưu trên trình duyệt và tiếp tục tải."
            }
            ClientSurface::Desktop => {
                "Video YouTube này bị giới hạn độ tuổi. Hãy sao chép cookie từ extension và dán vào Cài đặt rồi thử lại."
            }
        },
        UserErrorKind::YoutubePremiereOrLive => {
            "Video YouTube này đang công chiếu hoặc phát trực tiếp chưa kết thúc nên chưa thể tải."
        }
        UserErrorKind::YoutubeCopyrightRemoved => {
            "Video YouTube này đã bị gỡ do bản quyền hoặc kênh đăng tải không còn tồn tại."
        }
        UserErrorKind::YoutubeGeoBlocked => match surface {
            ClientSurface::Web => {
                "Video YouTube này bị giới hạn khu vực tại máy chủ. Hãy tải trực tiếp bằng ứng dụng trên máy."
            }
            ClientSurface::Desktop => {
                "Video YouTube này bị giới hạn tại khu vực mạng hiện tại. Hãy thử đổi mạng/VPN."
            }
        },
        UserErrorKind::YoutubePrivate => {
            "Video YouTube này đang ở chế độ riêng tư nên không thể tải."
        }
        UserErrorKind::YoutubeUnavailable => {
            "Video YouTube này không khả dụng. Có thể video đã bị xóa, ẩn hoặc đường dẫn không còn tồn tại."
        }
        UserErrorKind::TiktokRegionLocked => match surface {
            ClientSurface::Web => {
                "Video TikTok này bị giới hạn khu vực tại máy chủ. Hãy tải trực tiếp bằng ứng dụng trên máy."
            }
            ClientSurface::Desktop => {
                "Video TikTok này bị giới hạn tại khu vực mạng hiện tại. Hãy thử đổi mạng/VPN."
            }
        },
        UserErrorKind::TiktokIpBlocked => match surface {
            ClientSurface::Web => {
                "TikTok đang chặn IP máy chủ với nội dung này. Hãy tải trực tiếp bằng ứng dụng trên máy."
            }
            ClientSurface::Desktop => {
                "TikTok đang tạm chặn IP mạng hiện tại. Hãy thử đổi mạng/VPN hoặc thử lại sau."
            }
        },
        UserErrorKind::TiktokPrivateOrLogin => match surface {
            ClientSurface::Web => {
                "Nội dung TikTok này ở chế độ riêng tư hoặc yêu cầu đăng nhập/xác minh. Hãy sao chép cookie từ extension và dán vào hộp thoại hoặc thử lại bằng ứng dụng trên máy."
            }
            ClientSurface::Desktop => {
                "Nội dung TikTok này ở chế độ riêng tư hoặc yêu cầu đăng nhập/xác minh. Hãy sao chép cookie từ extension dán vào Cài đặt rồi thử lại."
            }
        },
        UserErrorKind::TiktokUnavailable => match surface {
            ClientSurface::Web => {
                "Video TikTok này hiện không khả dụng (có thể bị giới hạn khu vực tại máy chủ, đã bị xóa hoặc chuyển sang riêng tư). Hãy thử kiểm tra lại đường dẫn hoặc tải bằng ứng dụng trên máy."
            }
            ClientSurface::Desktop => {
                "Video TikTok này hiện không khả dụng. Có thể bài đăng đã bị xóa, chuyển sang riêng tư hoặc không còn tồn tại."
            }
        },
        UserErrorKind::FacebookPrivateOrLogin => match surface {
            ClientSurface::Web => {
                "Nội dung Facebook này đang ở chế độ riêng tư hoặc yêu cầu đăng nhập. Hãy sao chép cookie từ extension và dán vào hộp thoại để tiếp tục tải."
            }
            ClientSurface::Desktop => {
                "Nội dung Facebook này đang ở chế độ riêng tư hoặc yêu cầu đăng nhập. Hãy sao chép cookie từ extension dán vào Cài đặt."
            }
        },
        UserErrorKind::FacebookUnavailableOrLogin => match surface {
            ClientSurface::Web => {
                "Không tìm thấy video Facebook này. Có thể bài viết đã bị xóa hoặc chỉ hiển thị với một số người. Nếu bạn vẫn xem được trên Facebook, hãy sao chép cookie từ extension và dán vào hộp thoại để thử lại."
            }
            ClientSurface::Desktop => {
                "Không tìm thấy video Facebook này. Có thể bài viết đã bị xóa hoặc chỉ hiển thị với một số người. Nếu bạn vẫn xem được trên Facebook, hãy sao chép cookie từ extension và dán vào Cài đặt rồi thử lại."
            }
        },
        UserErrorKind::FacebookUnavailable => {
            "Không tìm thấy nội dung Facebook này. Có thể bài viết đã bị xóa, đổi quyền xem hoặc đường dẫn không hợp lệ."
        }
        UserErrorKind::InstagramLoginOrRateLimit => match surface {
            ClientSurface::Web => {
                "Instagram đang yêu cầu đăng nhập hoặc tạm giới hạn truy cập từ máy chủ. Hãy sao chép cookie từ extension dán vào hộp thoại hoặc thử lại sau ít phút."
            }
            ClientSurface::Desktop => {
                "Instagram đang yêu cầu đăng nhập hoặc tạm giới hạn truy cập. Hãy sao chép cookie từ extension dán vào Cài đặt hoặc thử lại sau."
            }
        },
        UserErrorKind::InstagramUnavailableOrLogin => match surface {
            ClientSurface::Web => {
                "Không tìm thấy nội dung Instagram này. Có thể bài viết đã bị xóa hoặc chỉ hiển thị với một số người / yêu cầu đăng nhập. Nếu bạn vẫn xem được trên Instagram, hãy sao chép cookie từ extension và dán vào hộp thoại để thử lại."
            }
            ClientSurface::Desktop => {
                "Không tìm thấy nội dung Instagram này. Có thể bài viết đã bị xóa hoặc chỉ hiển thị với một số người / yêu cầu đăng nhập. Nếu bạn vẫn xem được trên Instagram, hãy sao chép cookie từ extension và dán vào Cài đặt rồi thử lại."
            }
        },
        UserErrorKind::InstagramUnavailable => {
            "Không tìm thấy nội dung Instagram này. Có thể bài viết đã bị xóa, story đã hết hạn hoặc tài khoản đang riêng tư."
        }
        UserErrorKind::Canceled => "Đã hủy tải xuống.",
        UserErrorKind::InterruptedByRestart => match surface {
            ClientSurface::Web => {
                "Tác vụ bị gián đoạn do máy chủ vừa khởi động lại. Vui lòng bấm Thử lại."
            }
            ClientSurface::Desktop => {
                "Tác vụ bị gián đoạn do ứng dụng đóng đột ngột. Vui lòng bấm Thử lại."
            }
        },
        UserErrorKind::Unauthorized => {
            "Phiên hoặc liên kết tải không hợp lệ hoặc đã hết quyền truy cập."
        }
        UserErrorKind::FileExpired => "Tệp này đã hết thời gian lưu và được dọn dẹp.",
        UserErrorKind::JobNotFound => "Không tìm thấy tác vụ tải này. Có thể mục đã bị xóa.",
        UserErrorKind::FileNotFound => {
            "Không tìm thấy tệp tải về. Có thể tệp chưa sẵn sàng hoặc đã bị xóa."
        }
        UserErrorKind::InvalidRange => {
            "Yêu cầu tải phân đoạn tệp không hợp lệ. Vui lòng tải lại từ đầu."
        }
        UserErrorKind::InvalidUrl => {
            "Đường dẫn không hợp lệ. Vui lòng dán liên kết bắt đầu bằng http:// hoặc https://."
        }
        UserErrorKind::InvalidInput => {
            "Dữ liệu đầu vào không hợp lệ. Vui lòng kiểm tra lại đường dẫn."
        }
        UserErrorKind::InvalidJobState => {
            "Không thể thực hiện thao tác này với trạng thái hiện tại của tác vụ."
        }
        UserErrorKind::InvalidCookiesConfig => match surface {
            ClientSurface::Web => {
                "Chuỗi cookie không hợp lệ hoặc bị hỏng. Hãy sao chép lại từ nút Copy cookie tải video trên extension."
            }
            ClientSurface::Desktop => {
                "Chuỗi cookie trong Cài đặt không hợp lệ hoặc bị hỏng. Hãy sao chép lại từ extension."
            }
        },
        UserErrorKind::DrmProtected => {
            "Nội dung này được bảo vệ bản quyền (DRM) nên không thể tải xuống."
        }
        UserErrorKind::LiveStreamNotSupported => {
            "Nội dung đang phát trực tiếp (Livestream) chưa thể tải. Vui lòng đợi buổi phát kết thúc rồi thử lại."
        }
        UserErrorKind::GeoRestricted => match surface {
            ClientSurface::Web => {
                "Nội dung này bị giới hạn khu vực địa lý tại máy chủ. Hãy tải trực tiếp bằng ứng dụng trên máy."
            }
            ClientSurface::Desktop => {
                "Nội dung này bị giới hạn tại khu vực mạng hiện tại. Hãy thử đổi mạng/VPN."
            }
        },
        UserErrorKind::AgeRestricted => "Nội dung này bị giới hạn độ tuổi nên chưa thể tải.",
        UserErrorKind::PrivateOrLoginRequired => match surface {
            ClientSurface::Web => {
                "Nội dung này đang ở chế độ riêng tư hoặc yêu cầu đăng nhập. Hãy sao chép cookie từ extension và dán vào hộp thoại để thử lại."
            }
            ClientSurface::Desktop => {
                "Nội dung này đang ở chế độ riêng tư hoặc yêu cầu đăng nhập. Hãy sao chép cookie từ extension và dán vào Cài đặt rồi thử lại."
            }
        },
        UserErrorKind::ContentNotFound => {
            "Không tìm thấy nội dung. Có thể bài viết đã bị xóa hoặc đường dẫn không còn tồn tại."
        }
        UserErrorKind::RateLimited => {
            "Trang nguồn đang giới hạn tốc độ truy cập. Vui lòng đợi một lát rồi thử lại."
        }
        UserErrorKind::AccessForbidden => match surface {
            ClientSurface::Web => {
                "Trang nguồn đang từ chối truy cập từ máy chủ. Vui lòng thử lại sau ít phút hoặc tải trực tiếp bằng ứng dụng trên máy."
            }
            ClientSurface::Desktop => {
                "Trang nguồn tạm thời từ chối yêu cầu truy cập. Vui lòng thử lại sau ít phút."
            }
        },
        UserErrorKind::UnsupportedUrl => {
            "Đường dẫn này chưa được hỗ trợ. Hãy kiểm tra lại hoặc thử đường dẫn khác."
        }
        UserErrorKind::NoMediaFound => {
            "Không tìm thấy video, hình ảnh hoặc âm thanh có thể tải từ đường dẫn này."
        }
        UserErrorKind::ToolMissing => match surface {
            ClientSurface::Web => {
                "Thiếu công cụ hỗ trợ tải hoặc xử lý media trên máy chủ. Vui lòng kiểm tra cấu hình máy chủ."
            }
            ClientSurface::Desktop => {
                "Thiếu công cụ hỗ trợ (yt-dlp, gallery-dl hoặc ffmpeg). Vui lòng đặt các tệp công cụ trong thư mục data/tools cạnh ứng dụng."
            }
        },
        UserErrorKind::Timeout => {
            "Quá thời gian chờ phản hồi từ trang nguồn. Vui lòng thử lại sau ít phút."
        }
        UserErrorKind::NetworkError => {
            "Kết nối mạng tạm thời gián đoạn. Vui lòng kiểm tra mạng và thử lại."
        }
        UserErrorKind::StorageOrDiskFull => match surface {
            ClientSurface::Web => {
                "Dung lượng lưu trữ tạm trên máy chủ đã đầy hoặc vượt giới hạn. Vui lòng xóa bớt mục cũ hoặc chọn nội dung nhỏ hơn."
            }
            ClientSurface::Desktop => {
                "Ổ đĩa lưu tệp đã đầy hoặc không đủ quyền ghi. Vui lòng giải phóng dung lượng hoặc đổi thư mục lưu trong Cài đặt."
            }
        },
        UserErrorKind::StorageError => match surface {
            ClientSurface::Web => "Không thể đọc hoặc lưu tệp trên máy chủ. Vui lòng thử lại sau.",
            ClientSurface::Desktop => {
                "Không thể đọc hoặc ghi dữ liệu vào thư mục lưu. Vui lòng kiểm tra thư mục tải và thử lại."
            }
        },
        UserErrorKind::MediaProcessingFailed => {
            "Quá trình tải hoặc ghép tệp media gặp lỗi do dữ liệu nguồn bị gián đoạn. Vui lòng bấm Thử lại."
        }
        UserErrorKind::UpstreamServerError => {
            "Trang nguồn đang gặp sự cố máy chủ tạm thời. Vui lòng thử lại sau ít phút."
        }
        UserErrorKind::InternalError => {
            "Đã xảy ra lỗi hệ thống trong quá trình xử lý. Vui lòng thử lại."
        }
        UserErrorKind::Unknown => {
            "Chưa thể tải nội dung này lúc này. Bạn hãy thử lại hoặc kiểm tra lại đường dẫn."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiktok_combined_fallback_prefers_region_locked_over_unavailable() {
        let raw = "yt-dlp failed: yt-dlp exited with status 1: ERROR: [TikTok] 123: Video not available; gallery-dl fallback failed: gallery-dl exited with status 1: [tiktok][error] HttpError: status == 10231: Region locked";

        let web = classify_raw_error(Platform::Tiktok, raw, ClientSurface::Web);
        assert_eq!(web.kind, UserErrorKind::TiktokRegionLocked);
        assert_eq!(web.code, "tiktok_region_locked");
        assert!(web.message.contains("máy chủ"));

        let desktop = classify_raw_error(Platform::Tiktok, raw, ClientSurface::Desktop);
        assert_eq!(desktop.kind, UserErrorKind::TiktokRegionLocked);
        assert_eq!(desktop.code, "tiktok_region_locked");
        assert!(desktop.message.contains("VPN"));
        assert_ne!(web.message, desktop.message);

        // Also works when platform is Unknown (inferred from raw message).
        let inferred = classify_raw_error(Platform::Unknown, raw, ClientSurface::Web);
        assert_eq!(inferred.kind, UserErrorKind::TiktokRegionLocked);
    }

    #[test]
    fn tiktok_distinct_error_kinds_and_messages() {
        let ip = classify_raw_error(
            Platform::Tiktok,
            "ERROR: [TikTok] 10204: Your IP address is blocked from accessing this post",
            ClientSurface::Web,
        );
        assert_eq!(ip.kind, UserErrorKind::TiktokIpBlocked);
        assert_eq!(ip.code, "tiktok_ip_blocked");
        assert!(ip.message.contains("chặn IP"));

        let priv_login = classify_raw_error(
            Platform::Tiktok,
            "ERROR: [TikTok] Verify to continue (captcha required)",
            ClientSurface::Desktop,
        );
        assert_eq!(priv_login.kind, UserErrorKind::TiktokPrivateOrLogin);
        assert_eq!(priv_login.code, "tiktok_private_or_login");
        assert!(priv_login.message.contains("đăng nhập/xác minh"));

        let unavail = classify_raw_error(
            Platform::Tiktok,
            "ERROR: [TikTok] 123: Video not available",
            ClientSurface::Desktop,
        );
        assert_eq!(unavail.kind, UserErrorKind::TiktokUnavailable);
        assert_eq!(unavail.code, "tiktok_unavailable");
        assert!(unavail.message.contains("không khả dụng"));

        assert_ne!(ip.message, priv_login.message);
        assert_ne!(priv_login.message, unavail.message);
    }

    #[test]
    fn youtube_classifications_handle_bot_check_apostrophes_and_cookie_hint() {
        let straight = "ERROR: [youtube] abc: Sign in to confirm you're not a bot. Use --cookies-from-browser or --cookies for the authentication. See  https://github.com/yt-dlp/yt-dlp/wiki/FAQ#how-do-i-pass-cookies-to-yt-dlp  for how to manually pass cookies.";
        let curly = "ERROR: [youtube] abc: Sign in to confirm you’re not a bot. Use --cookies-from-browser or --cookies for the authentication.";

        for raw in [straight, curly] {
            let web = classify_raw_error(Platform::Youtube, raw, ClientSurface::Web);
            assert_eq!(web.kind, UserErrorKind::YoutubeBotCheck);
            assert_eq!(web.code, "youtube_bot_check");
            assert!(web.message.contains("cookie từ extension"));

            let desktop = classify_raw_error(Platform::Youtube, raw, ClientSurface::Desktop);
            assert_eq!(desktop.kind, UserErrorKind::YoutubeBotCheck);
            assert!(desktop.message.contains("cookie từ extension"));
        }

        let cases = [
            (
                "Join this channel to get access to members-only content",
                UserErrorKind::YoutubeMembersOnly,
            ),
            (
                "Sign in to confirm your age. This video may be inappropriate for some users.",
                UserErrorKind::YoutubeAgeRestricted,
            ),
            (
                "Premieres in 45 minutes",
                UserErrorKind::YoutubePremiereOrLive,
            ),
            (
                "This video is no longer available due to a copyright claim",
                UserErrorKind::YoutubeCopyrightRemoved,
            ),
            (
                "The uploader has not made this video available in your country",
                UserErrorKind::YoutubeGeoBlocked,
            ),
            ("This video is private", UserErrorKind::YoutubePrivate),
            ("Video unavailable", UserErrorKind::YoutubeUnavailable),
        ];

        for (raw, expected) in cases {
            let res = classify_raw_error(Platform::Youtube, raw, ClientSurface::Web);
            assert_eq!(res.kind, expected, "raw={raw}");
            assert!(!res.message.is_empty());
        }
    }

    #[test]
    fn facebook_and_instagram_classifications() {
        let fb_login = classify_raw_error(
            Platform::Facebook,
            "ERROR: You must be logged in to view this video",
            ClientSurface::Web,
        );
        assert_eq!(fb_login.kind, UserErrorKind::FacebookPrivateOrLogin);
        assert_eq!(fb_login.code, "facebook_private_or_login");

        let fb_unavail = classify_raw_error(
            Platform::Facebook,
            "ERROR: [facebook] 123: This content isn't available right now. Use --cookies-from-browser or --cookies for the authentication.",
            ClientSurface::Web,
        );
        assert_eq!(fb_unavail.kind, UserErrorKind::FacebookUnavailable);
        assert_eq!(fb_unavail.code, "facebook_unavailable");

        // Exact truncated yt-dlp 2026.12.12 + silent gallery-dl fallback when logged out.
        let fb_logged_out_combined = "yt-dlp failed: yt-dlp exited with status 1: ERROR: [facebook] 123456789012345: No video found. Check if this post is accessible in your browser without being logged-in. If it is not, then use --cookies-from-browser or --cookies for the authentication. See  https://github.com/yt-dlp/yt-dlp/wiki ... Otherwise, if the post is accessible in browser without being logged-in, please report this issue on  https://github.com/yt-dlp/yt-dlp/issues?q= , filling out the appropriate issue template. Confirm you are on the latest version using  yt-dlp -U; gallery-dl fallback failed: gallery-dl returned no downloadable media items";
        let fb_maybe_login_web =
            classify_raw_error(Platform::Facebook, fb_logged_out_combined, ClientSurface::Web);
        assert_eq!(fb_maybe_login_web.kind, UserErrorKind::FacebookUnavailableOrLogin);
        assert_eq!(fb_maybe_login_web.code, "facebook_unavailable_or_login");
        assert!(fb_maybe_login_web.requires_cookie);
        assert!(fb_maybe_login_web.message.contains("vẫn xem được trên Facebook"));
        assert!(fb_maybe_login_web.message.contains("cookie"));

        let fb_maybe_login_desktop = classify_raw_error(
            Platform::Facebook,
            fb_logged_out_combined,
            ClientSurface::Desktop,
        );
        assert_eq!(
            fb_maybe_login_desktop.kind,
            UserErrorKind::FacebookUnavailableOrLogin
        );
        assert!(fb_maybe_login_desktop.requires_cookie);
        assert!(fb_maybe_login_desktop.message.contains("Cài đặt"));

        // When cookies were already sent, yt-dlp only says "No video found" (no login hint).
        let fb_logged_in_missing = "yt-dlp failed: yt-dlp exited with status 1: ERROR: [facebook] 123456789012345: No video found; gallery-dl fallback failed: gallery-dl returned no downloadable media items";
        let fb_missing =
            classify_raw_error(Platform::Facebook, fb_logged_in_missing, ClientSurface::Web);
        assert_eq!(fb_missing.kind, UserErrorKind::FacebookUnavailable);
        assert!(!fb_missing.requires_cookie);

        // A real rate-limit error from gallery-dl should not be masked by yt-dlp's "No video found".
        let fb_logged_in_429 = "yt-dlp failed: yt-dlp exited with status 1: ERROR: [facebook] 123: No video found; gallery-dl fallback failed: gallery-dl exited with status 1: HTTP Error 429: Too Many Requests";
        let fb_429 = classify_raw_error(Platform::Facebook, fb_logged_in_429, ClientSurface::Web);
        assert_eq!(fb_429.kind, UserErrorKind::RateLimited);
        assert!(!fb_429.requires_cookie);

        // Facebook share URL redirect hint triggers login prompt even when both tools fail generically.
        let fb_share_redir = classify_raw_error(
            Platform::Facebook,
            "yt-dlp failed: Cannot parse data; gallery-dl fallback failed: gallery-dl returned no downloadable media items; facebook share url redirected to login",
            ClientSurface::Web,
        );
        assert_eq!(fb_share_redir.kind, UserErrorKind::FacebookPrivateOrLogin);
        assert!(fb_share_redir.requires_cookie);

        // Instagram ambiguous empty media response (logged out).
        let ig_empty_logged_out = classify_raw_error(
            Platform::Instagram,
            "yt-dlp failed: yt-dlp exited with status 1: ERROR: [Instagram] abc: Instagram sent an empty media response. Check if this post is accessible in your browser without being logged-in. If it is not, then use --cookies-from-browser or --cookies for the authentication.; gallery-dl fallback failed: gallery-dl returned no downloadable media items",
            ClientSurface::Web,
        );
        assert_eq!(
            ig_empty_logged_out.kind,
            UserErrorKind::InstagramUnavailableOrLogin
        );
        assert_eq!(ig_empty_logged_out.code, "instagram_unavailable_or_login");
        assert!(ig_empty_logged_out.requires_cookie);
        assert!(ig_empty_logged_out.message.contains("vẫn xem được trên Instagram"));

        let ig_empty_desktop = classify_raw_error(
            Platform::Instagram,
            "ERROR: [Instagram] abc: Instagram sent an empty media response. Check if this post is accessible in your browser without being logged-in.",
            ClientSurface::Desktop,
        );
        assert_eq!(ig_empty_desktop.kind, UserErrorKind::InstagramUnavailableOrLogin);
        assert!(ig_empty_desktop.message.contains("Cài đặt"));

        // Instagram story/highlight unreachable after stripping yt-dlp cookie boilerplate.
        let ig_unreachable = classify_raw_error(
            Platform::Instagram,
            "ERROR: [instagram:story] user: This content is unreachable. Use --cookies-from-browser or --cookies for the authentication. See https://github.com/yt-dlp/yt-dlp/wiki/FAQ#how-do-i-pass-cookies-to-yt-dlp for how to manually pass cookies",
            ClientSurface::Web,
        );
        assert_eq!(ig_unreachable.kind, UserErrorKind::InstagramLoginOrRateLimit);
        assert!(ig_unreachable.requires_cookie);

        // gallery-dl DataJob -1 redirect error for Instagram.
        let ig_gdl_redir = classify_raw_error(
            Platform::Instagram,
            "gallery-dl extraction failed: AbortExtraction: HTTP redirect to login page (https://www.instagram.com/accounts/login/)",
            ClientSurface::Web,
        );
        assert_eq!(ig_gdl_redir.kind, UserErrorKind::InstagramLoginOrRateLimit);
        assert!(ig_gdl_redir.requires_cookie);

        // TikTok yt-dlp "requiring login" & gallery-dl 10221 / cookies messages.
        let tt_req_login = classify_raw_error(
            Platform::Tiktok,
            "ERROR: [TikTok] 123: TikTok is requiring login for access to this content. Use --cookies-from-browser or --cookies for the authentication.",
            ClientSurface::Web,
        );
        assert_eq!(tt_req_login.kind, UserErrorKind::TiktokPrivateOrLogin);
        assert!(tt_req_login.requires_cookie);

        let tt_gdl_cookies = classify_raw_error(
            Platform::Tiktok,
            "gallery-dl returned no downloadable media items: [tiktok][error] 123: Failed to extract video URLs. You may need cookies to continue.",
            ClientSurface::Web,
        );
        assert_eq!(tt_gdl_cookies.kind, UserErrorKind::TiktokPrivateOrLogin);
        assert!(tt_gdl_cookies.requires_cookie);

        let tt_10221 = classify_raw_error(
            Platform::Tiktok,
            "gallery-dl returned no downloadable media items: [tiktok][error] https://www.tiktok.com/@u: User account could not be found",
            ClientSurface::Web,
        );
        assert_eq!(tt_10221.kind, UserErrorKind::TiktokUnavailable);
        assert!(!tt_10221.requires_cookie);

        // 429 rate-limit must win over unavailable messages from the other tool.
        for platform in [Platform::Tiktok, Platform::Facebook, Platform::Instagram] {
            let res = classify_raw_error(
                platform,
                "yt-dlp failed: Video not available; gallery-dl fallback failed: HttpError: 429 Too Many Requests",
                ClientSurface::Web,
            );
            assert_eq!(res.kind, UserErrorKind::RateLimited, "platform={platform:?}");
        }

        // YouTube captcha challenge maps to YoutubeBotCheck.
        let yt_captcha = classify_raw_error(
            Platform::Youtube,
            "ERROR: [youtube] abc: Video unavailable. YouTube is requiring a captcha challenge before playback",
            ClientSurface::Web,
        );
        assert_eq!(yt_captcha.kind, UserErrorKind::YoutubeBotCheck);
        assert!(yt_captcha.requires_cookie);

        // Generic PrivateOrLoginRequired guides users to paste cookies.
        let generic_priv_web = classify_raw_error(
            Platform::Unknown,
            "HTTP Error 401: Unauthorized",
            ClientSurface::Web,
        );
        assert_eq!(generic_priv_web.kind, UserErrorKind::PrivateOrLoginRequired);
        assert!(generic_priv_web.message.contains("cookie"));

        let ig_rate = classify_raw_error(
            Platform::Instagram,
            "ERROR: [Instagram] Please wait a few minutes before you try again.",
            ClientSurface::Desktop,
        );
        assert_eq!(ig_rate.kind, UserErrorKind::InstagramLoginOrRateLimit);
        assert_eq!(ig_rate.code, "instagram_login_or_rate_limit");

        let ig_unavail = classify_raw_error(
            Platform::Instagram,
            "ERROR: [Instagram] Post does not exist. Use --cookies-from-browser or --cookies for the authentication.",
            ClientSurface::Web,
        );
        assert_eq!(ig_unavail.kind, UserErrorKind::InstagramUnavailable);
        assert_eq!(ig_unavail.code, "instagram_unavailable");
    }

    #[test]
    fn generic_cookie_boilerplate_does_not_misclassify_as_private() {
        let raw_404 = "HTTP Error 404: Not Found. Use --cookies-from-browser or --cookies for the authentication. See https://github.com/yt-dlp/yt-dlp/wiki/FAQ#how-do-i-pass-cookies-to-yt-dlp";
        let res = classify_raw_error(Platform::Unknown, raw_404, ClientSurface::Web);
        assert_eq!(res.kind, UserErrorKind::ContentNotFound);

        let raw_geo = "Not available in your country. Use --cookies-from-browser or --cookies";
        let res_geo = classify_raw_error(Platform::Unknown, raw_geo, ClientSurface::Desktop);
        assert_eq!(res_geo.kind, UserErrorKind::GeoRestricted);
    }

    #[test]
    fn generic_rules_and_edge_cases() {
        let cases = [
            (
                Platform::Unknown,
                "yt-dlp entry contains only DRM-protected formats",
                UserErrorKind::DrmProtected,
            ),
            (
                Platform::Unknown,
                "Video is geo-restricted from your location",
                UserErrorKind::GeoRestricted,
            ),
            (
                Platform::Unknown,
                "HTTP Error 403: Forbidden",
                UserErrorKind::AccessForbidden,
            ),
            (
                Platform::Tiktok,
                "unexpected HTTP status 403",
                UserErrorKind::AccessForbidden,
            ),
            (
                Platform::Unknown,
                "HTTP Error 404: Not Found",
                UserErrorKind::ContentNotFound,
            ),
            (
                Platform::Unknown,
                "HTTP Error 429: Too Many Requests",
                UserErrorKind::RateLimited,
            ),
            (
                Platform::Unknown,
                "HTTP Error 502: Bad Gateway",
                UserErrorKind::UpstreamServerError,
            ),
            (
                Platform::Unknown,
                "HTTP Error 503: Service Unavailable",
                UserErrorKind::UpstreamServerError,
            ),
            (
                Platform::Unknown,
                "request timed out after 30s",
                UserErrorKind::Timeout,
            ),
            (
                Platform::Unknown,
                "failed to resolve host: dns error",
                UserErrorKind::NetworkError,
            ),
            (
                Platform::Unknown,
                "os error: No space left on device",
                UserErrorKind::StorageOrDiskFull,
            ),
            (
                Platform::Unknown,
                "failed to spawn ffmpeg: No such file or directory",
                UserErrorKind::ToolMissing,
            ),
            (
                Platform::Unknown,
                "invalid cookie code: payload is empty",
                UserErrorKind::InvalidCookiesConfig,
            ),
            (
                Platform::Unknown,
                "job interrupted by server restart",
                UserErrorKind::InterruptedByRestart,
            ),
            (
                Platform::Unknown,
                "yt-dlp extraction canceled",
                UserErrorKind::Canceled,
            ),
        ];

        for (platform, raw, expected) in cases {
            let res = classify_raw_error(platform, raw, ClientSurface::Web);
            assert_eq!(res.kind, expected, "platform={platform:?}, raw={raw}");
        }

        // Must NOT trigger StorageOrDiskFull on "namespace" or "whitespace".
        for benign in ["invalid namespace header", "unexpected whitespace in value"] {
            let res = classify_raw_error(Platform::Unknown, benign, ClientSurface::Web);
            assert_ne!(res.kind, UserErrorKind::StorageOrDiskFull, "raw={benign}");
            assert_eq!(res.kind, UserErrorKind::Unknown, "raw={benign}");
        }
    }

    #[test]
    fn format_job_error_and_format_app_error_cover_all_variants() {
        let none_err = format_job_error(Platform::Unknown, None, ClientSurface::Web);
        assert_eq!(none_err.kind, UserErrorKind::Unknown);
        assert_eq!(none_err.message, DEFAULT_UNKNOWN_MESSAGE);

        let blank_err = format_job_error(Platform::Youtube, Some("   "), ClientSurface::Desktop);
        assert_eq!(blank_err.kind, UserErrorKind::Unknown);
        assert_eq!(blank_err.message, DEFAULT_UNKNOWN_MESSAGE);

        assert_eq!(
            format_app_error(&AppError::Canceled("x".into()), None, ClientSurface::Web).kind,
            UserErrorKind::Canceled
        );
        assert_eq!(
            format_app_error(
                &AppError::Unauthorized("API token not configured".into()),
                None,
                ClientSurface::Web
            )
            .message,
            "Máy chủ chưa cấu hình mã truy cập."
        );
        assert_eq!(
            format_app_error(
                &AppError::Unauthorized("missing api token".into()),
                None,
                ClientSurface::Web
            )
            .message,
            "Vui lòng nhập mã truy cập trước khi tiếp tục."
        );
        assert_eq!(
            format_app_error(
                &AppError::Unauthorized("invalid api token".into()),
                None,
                ClientSurface::Web
            )
            .message,
            "Mã truy cập chưa đúng. Vui lòng kiểm tra và nhập lại."
        );
        assert_eq!(
            format_app_error(
                &AppError::Unauthorized("expired signed link".into()),
                None,
                ClientSurface::Web
            )
            .message,
            "Phiên hoặc liên kết tải không hợp lệ hoặc đã hết quyền truy cập."
        );
        assert_eq!(
            format_app_error(&AppError::Gone("expired".into()), None, ClientSurface::Web).kind,
            UserErrorKind::FileExpired
        );
        assert_eq!(
            format_app_error(
                &AppError::RangeNotSatisfiable("bad".into()),
                None,
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::InvalidRange
        );
        assert_eq!(
            format_app_error(
                &AppError::NotFound("job 123 missing".into()),
                None,
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::JobNotFound
        );
        assert_eq!(
            format_app_error(
                &AppError::NotFound("file foo missing".into()),
                None,
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::FileNotFound
        );
        assert_eq!(
            format_app_error(
                &AppError::NotFound("post removed".into()),
                None,
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::ContentNotFound
        );
        assert_eq!(
            format_app_error(
                &AppError::BadRequest("invalid cookie code: bad base64".into()),
                None,
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::InvalidCookiesConfig
        );
        assert_eq!(
            format_app_error(
                &AppError::BadRequest("only failed or canceled jobs can retry".into()),
                None,
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::InvalidJobState
        );
        assert_eq!(
            format_app_error(
                &AppError::BadRequest("source_url must start with http:// or https://".into()),
                None,
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::InvalidUrl
        );
        assert_eq!(
            format_app_error(
                &AppError::BadRequest("bad payload".into()),
                None,
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::InvalidInput
        );
        assert_eq!(
            format_app_error(
                &AppError::Storage("ENOSPC: no space left".into()),
                None,
                ClientSurface::Desktop
            )
            .kind,
            UserErrorKind::StorageOrDiskFull
        );
        assert_eq!(
            format_app_error(
                &AppError::Storage("permission denied".into()),
                None,
                ClientSurface::Desktop
            )
            .kind,
            UserErrorKind::StorageError
        );
        assert_eq!(
            format_app_error(
                &AppError::Download("HTTP Error 429: Too Many Requests".into()),
                Some(Platform::Unknown),
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::RateLimited
        );
        assert_eq!(
            format_app_error(
                &AppError::ExternalTool("yt-dlp entry contains only DRM-protected formats".into()),
                Some(Platform::Youtube),
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::DrmProtected
        );
        assert_eq!(
            format_app_error(
                &AppError::Internal("something completely unexpected".into()),
                None,
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::InternalError
        );
        assert_eq!(
            format_app_error(
                &AppError::Internal("failed to spawn ffmpeg".into()),
                None,
                ClientSurface::Web
            )
            .kind,
            UserErrorKind::ToolMissing
        );
    }

    #[test]
    fn extract_stderr_excerpt_preserves_trailing_error_and_handles_small_bounds() {
        let padding = "warning: noisy deprecation notice while probing media metadata\n".repeat(15);
        assert!(padding.chars().count() > 700);
        let stderr = format!("{padding}ERROR: [tiktok] status == 10231: Region locked\n");

        let excerpt = extract_stderr_excerpt(&stderr, 500);
        assert!(excerpt.chars().count() <= 500);
        assert!(
            excerpt.contains("10231: Region locked"),
            "excerpt was: {excerpt}"
        );

        let no_markers = format!("{}{}", "a".repeat(400), "Z".repeat(400));
        let split = extract_stderr_excerpt(&no_markers, 100);
        assert_eq!(split.chars().count(), 100);
        assert!(split.contains(" ... "));
        assert!(split.starts_with('a'));
        assert!(split.ends_with('Z'));

        assert_eq!(extract_stderr_excerpt("", 500), "");
        assert_eq!(extract_stderr_excerpt("ERROR: boom", 0), "");
        assert_eq!(extract_stderr_excerpt("ERROR: boom", 5), "ERROR");
        assert_eq!(extract_stderr_excerpt("short error", 500), "short error");
    }

    #[test]
    fn missing_gallery_dl_fallback_preserves_ytdlp_error() {
        let masked = "yt-dlp failed: ERROR: [TikTok] 10204: Your IP address is blocked; gallery-dl fallback failed: failed to spawn gallery-dl: No such file or directory";
        assert_eq!(
            classify_raw_error(Platform::Tiktok, masked, ClientSurface::Web).kind,
            UserErrorKind::TiktokIpBlocked
        );

        let both_missing = "yt-dlp failed: failed to spawn yt-dlp: not found; gallery-dl fallback failed: failed to spawn gallery-dl: not found";
        assert_eq!(
            classify_raw_error(Platform::Tiktok, both_missing, ClientSurface::Web).kind,
            UserErrorKind::ToolMissing
        );

        let standalone = "failed to spawn gallery-dl: not found";
        assert_eq!(
            classify_raw_error(Platform::Tiktok, standalone, ClientSurface::Web).kind,
            UserErrorKind::ToolMissing
        );
    }

    #[test]
    fn numeric_tokens_do_not_false_match_inside_media_ids() {
        assert_eq!(
            classify_raw_error(
                Platform::Tiktok,
                "ERROR: [TikTok] 7206382931023134662: unexpected error",
                ClientSurface::Web,
            )
            .kind,
            UserErrorKind::Unknown
        );
        assert_eq!(
            classify_raw_error(
                Platform::Tiktok,
                "ERROR: [TikTok] 7206382937404134662: unexpected error",
                ClientSurface::Web,
            )
            .kind,
            UserErrorKind::Unknown
        );
        assert_eq!(
            classify_raw_error(
                Platform::Tiktok,
                "ERROR: [TikTok] 7206382937403134662: unexpected error",
                ClientSurface::Web,
            )
            .kind,
            UserErrorKind::Unknown
        );

        assert_eq!(
            classify_raw_error(
                Platform::Tiktok,
                "status == 10231: Region locked",
                ClientSurface::Web,
            )
            .kind,
            UserErrorKind::TiktokRegionLocked
        );
        assert_eq!(
            classify_raw_error(
                Platform::Tiktok,
                "unexpected HTTP status 403",
                ClientSurface::Web,
            )
            .kind,
            UserErrorKind::AccessForbidden
        );
    }

    #[test]
    fn platform_specific_503_service_unavailable_maps_to_upstream_server_error() {
        for platform in [Platform::Tiktok, Platform::Facebook, Platform::Instagram] {
            let res = classify_raw_error(
                platform,
                "HTTP Error 503: Service Unavailable",
                ClientSurface::Web,
            );
            assert_eq!(
                res.kind,
                UserErrorKind::UpstreamServerError,
                "platform={platform:?}"
            );
        }
    }

    #[test]
    fn requires_cookie_matches_only_login_and_bot_check_errors() {
        for kind in [
            UserErrorKind::PrivateOrLoginRequired,
            UserErrorKind::FacebookPrivateOrLogin,
            UserErrorKind::FacebookUnavailableOrLogin,
            UserErrorKind::TiktokPrivateOrLogin,
            UserErrorKind::InstagramLoginOrRateLimit,
            UserErrorKind::InstagramUnavailableOrLogin,
            UserErrorKind::YoutubePrivate,
            UserErrorKind::YoutubeAgeRestricted,
            UserErrorKind::YoutubeBotCheck,
            UserErrorKind::AgeRestricted,
        ] {
            assert!(kind.requires_cookie(), "expected true for {kind:?}");
        }

        for kind in [
            UserErrorKind::YoutubeMembersOnly,
            UserErrorKind::YoutubeUnavailable,
            UserErrorKind::YoutubeGeoBlocked,
            UserErrorKind::FacebookUnavailable,
            UserErrorKind::TiktokRegionLocked,
            UserErrorKind::TiktokIpBlocked,
            UserErrorKind::InvalidCookiesConfig,
            UserErrorKind::DrmProtected,
            UserErrorKind::LiveStreamNotSupported,
            UserErrorKind::ContentNotFound,
            UserErrorKind::RateLimited,
            UserErrorKind::NetworkError,
            UserErrorKind::ToolMissing,
            UserErrorKind::Unknown,
        ] {
            assert!(!kind.requires_cookie(), "expected false for {kind:?}");
        }
    }

    #[test]
    fn live_stream_errors_classify_by_platform() {
        for platform in [
            Platform::Tiktok,
            Platform::Facebook,
            Platform::Instagram,
            Platform::Unknown,
        ] {
            for msg in [
                "live stream is currently active and cannot be downloaded until it ends",
                "live event or premiere has not started yet",
                "ERROR: live stream is offline",
                "cannot download live stream",
            ] {
                let res = classify_raw_error(platform, msg, ClientSurface::Web);
                assert_eq!(
                    res.kind,
                    UserErrorKind::LiveStreamNotSupported,
                    "platform={platform:?}, msg={msg}"
                );
                assert_eq!(res.code, "live_stream_not_supported");
                assert!(!res.requires_cookie);
                assert!(res.message.contains("Livestream"));
            }
        }

        for msg in [
            "live stream is currently active and cannot be downloaded until it ends",
            "live event or premiere has not started yet",
        ] {
            let res = classify_raw_error(Platform::Youtube, msg, ClientSurface::Web);
            assert_eq!(res.kind, UserErrorKind::YoutubePremiereOrLive, "msg={msg}");
            assert!(!res.requires_cookie);
        }
    }
}
