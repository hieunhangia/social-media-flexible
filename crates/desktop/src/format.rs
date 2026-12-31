use smf_core::capture::is_capture_code;
use smf_core::core::models::JobStatus;
use smf_core::core::models::Platform;
use smf_core::core::models::detect_platform;
use smf_core::extractors::types::strip_query_and_fragment;

pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_owned();
    }
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut idx = 0usize;
    while value >= 1024.0 && idx < UNITS.len() - 1 {
        value /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[idx])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[idx])
    } else {
        format!("{value:.2} {}", UNITS[idx])
    }
}

pub fn format_speed(bps: u64) -> String {
    if bps == 0 {
        "—".to_owned()
    } else {
        format!("{}/s", format_bytes(bps))
    }
}

pub fn status_label(status: JobStatus) -> &'static str {
    match status {
        JobStatus::Queued => "Đang chờ",
        JobStatus::Extracting => "Đang phân tích",
        JobStatus::Downloading => "Đang tải",
        JobStatus::Remuxing => "Đang ghép",
        JobStatus::Completed => "Hoàn thành",
        JobStatus::Failed => "Lỗi",
        JobStatus::Canceled => "Đã hủy",
    }
}

pub fn is_active_status(status: JobStatus) -> bool {
    matches!(
        status,
        JobStatus::Queued | JobStatus::Extracting | JobStatus::Downloading | JobStatus::Remuxing
    )
}

pub fn detect_input_badge(raw_input: &str) -> &'static str {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return "Sẵn sàng";
    }
    if is_capture_code(trimmed) {
        return "Mã từ extension";
    }
    let clean = strip_query_and_fragment(trimmed).to_ascii_lowercase();
    if let Some(ext) = clean
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, e)| e)
    {
        if ext == "m3u8" {
            return "HLS trực tiếp";
        }
        if ext == "mpd" {
            return "DASH";
        }
        if matches!(
            ext,
            "mp4" | "mkv" | "webm" | "mov" | "m4v" | "m4a" | "mp3" | "opus" | "aac" | "jpg"
                | "jpeg" | "png" | "webp" | "gif"
        ) {
            return "Direct";
        }
    }

    match detect_platform(trimmed) {
        Platform::Facebook => "Facebook",
        Platform::Instagram => "Instagram",
        Platform::Tiktok => "TikTok",
        Platform::Youtube => "YouTube",
        Platform::Unknown => "Web / yt-dlp",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_and_detects_input_badges() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.50 KB");
        assert_eq!(format_bytes(15 * 1024 * 1024), "15.0 MB");
        assert_eq!(format_speed(0), "—");
        assert_eq!(format_speed(2 * 1024 * 1024), "2.00 MB/s");

        assert_eq!(
            detect_input_badge("https://cdn.example.com/v/master.m3u8?x=1"),
            "HLS trực tiếp"
        );
        assert_eq!(
            detect_input_badge("https://cdn.example.com/v/video.mp4"),
            "Direct"
        );
        assert_eq!(
            detect_input_badge("smf1:eyJzb3VyY2VfdXJsIjoiaHR0cHM6Ly9leGFtcGxlLmNvbSJ9"),
            "Mã từ extension"
        );
        assert_eq!(
            detect_input_badge("https://example.com/capture#payload=abc"),
            "Web / yt-dlp"
        );
        assert_eq!(
            detect_input_badge("https://www.tiktok.com/@u/video/1"),
            "TikTok"
        );
        assert_eq!(
            detect_input_badge("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            "YouTube"
        );
        assert_eq!(
            detect_input_badge("https://youtu.be/dQw4w9WgXcQ"),
            "YouTube"
        );
    }
}
