use std::io::ErrorKind;

use smf_core::AppError;
use smf_core::ClientSurface;
use smf_core::capture::is_capture_code;
use smf_core::core::models::Job;
use smf_core::core::models::JobStatus;
use smf_core::core::models::Platform;
use smf_core::core::models::detect_platform;
use smf_core::extractors::types::strip_query_and_fragment;

pub fn format_job_error(job: &Job) -> String {
    smf_core::format_job_error(
        job.platform,
        job.error_message.as_deref(),
        ClientSurface::Desktop,
    )
    .message
}

pub fn format_app_error(err: &AppError, platform: Option<Platform>) -> String {
    smf_core::format_app_error(err, platform, ClientSurface::Desktop).message
}

pub fn format_io_error(context: &str, err: &std::io::Error) -> String {
    match err.kind() {
        ErrorKind::NotFound => format!("{context}: Không tìm thấy tệp hoặc thư mục."),
        ErrorKind::PermissionDenied => format!("{context}: Không đủ quyền truy cập."),
        ErrorKind::AlreadyExists => format!("{context}: Đường dẫn đã tồn tại."),
        ErrorKind::InvalidInput => format!("{context}: Đường dẫn hoặc tên không hợp lệ."),
        _ => {
            let lower = err.to_string().to_ascii_lowercase();
            if lower.contains("no space") || lower.contains("disk full") || lower.contains("enospc") {
                format!("{context}: Ổ đĩa đã đầy, không thể ghi dữ liệu.")
            } else if lower.contains("read-only") {
                format!("{context}: Ổ đĩa hoặc thư mục đang ở chế độ chỉ đọc.")
            } else {
                format!("{context}. Vui lòng kiểm tra lại đường dẫn và quyền truy cập.")
            }
        }
    }
}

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
    use smf_core::core::models::JobLane;
    use smf_core::core::models::MediaKind;
    use uuid::Uuid;

    fn make_failed_job(platform: Platform, error_message: Option<&str>) -> Job {
        Job {
            id: Uuid::nil(),
            source_url: "https://example.com/item".to_owned(),
            platform,
            lane: JobLane::Server,
            media_kind: MediaKind::Video,
            title: None,
            status: JobStatus::Failed,
            progress_percent: 0.0,
            downloaded_bytes: 0,
            total_bytes: None,
            speed_bps: 0,
            output_files: Vec::new(),
            expires_at_ms: None,
            error_message: error_message.map(ToOwned::to_owned),
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    fn assert_no_raw_stderr(msg: &str) {
        for forbidden in ["ERROR:", "status ==", "HTTP Error"] {
            assert!(
                !msg.contains(forbidden),
                "unexpected raw marker {forbidden:?} in {msg:?}"
            );
        }
    }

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

    #[test]
    fn formats_job_errors_for_desktop_across_platforms() {
        let tt_region = format_job_error(&make_failed_job(
            Platform::Tiktok,
            Some("ERROR: [TikTok] HttpError: status == 10231: Region locked"),
        ));
        assert!(tt_region.contains("Cài đặt"));
        assert!(!tt_region.contains("máy chủ"));
        assert_no_raw_stderr(&tt_region);

        let tt_ip = format_job_error(&make_failed_job(
            Platform::Tiktok,
            Some("ERROR: [TikTok] 10204: Your IP address is blocked"),
        ));
        assert!(tt_ip.contains("chặn IP"));
        assert!(tt_ip.contains("Cài đặt"));
        assert_no_raw_stderr(&tt_ip);

        let yt_bot = format_job_error(&make_failed_job(
            Platform::Youtube,
            Some("ERROR: [youtube] abc: Sign in to confirm you're not a bot."),
        ));
        assert!(yt_bot.contains("Cookies từ trình duyệt"));
        assert!(yt_bot.contains("Cài đặt"));
        assert!(!yt_bot.contains("PO Token"));
        assert_no_raw_stderr(&yt_bot);

        let fb_login = format_job_error(&make_failed_job(
            Platform::Facebook,
            Some("ERROR: You must be logged in to view this video"),
        ));
        assert!(fb_login.contains("Facebook"));
        assert!(fb_login.contains("Cài đặt"));
        assert_no_raw_stderr(&fb_login);

        let ig_rate = format_job_error(&make_failed_job(
            Platform::Instagram,
            Some("ERROR: [Instagram] Please wait a few minutes before you try again."),
        ));
        assert!(ig_rate.contains("Instagram"));
        assert!(ig_rate.contains("Cài đặt"));
        assert_no_raw_stderr(&ig_rate);

        let generic_cases = [
            ("HTTP Error 403: Forbidden", "từ chối"),
            ("HTTP Error 404: Not Found", "Không tìm thấy"),
            ("HTTP Error 429: Too Many Requests", "giới hạn tốc độ"),
            ("HTTP Error 503: Service Unavailable", "sự cố máy chủ"),
            ("ERROR: only DRM-protected formats", "DRM"),
            ("request timed out after 30s", "Quá thời gian"),
            ("failed to resolve host: dns error", "Kết nối mạng"),
            ("failed to spawn yt-dlp: No such file", "thư mục tools"),
            ("interrupted by server restart", "ứng dụng đóng đột ngột"),
        ];
        for (raw, expected_substr) in generic_cases {
            let msg = format_job_error(&make_failed_job(Platform::Unknown, Some(raw)));
            assert!(
                msg.contains(expected_substr),
                "raw={raw}, expected={expected_substr}, got={msg}"
            );
            assert_no_raw_stderr(&msg);
        }

        let none_msg = format_job_error(&make_failed_job(Platform::Unknown, None));
        assert_eq!(none_msg, "Không thể tải nội dung này. Vui lòng thử lại.");

        let blank_msg = format_job_error(&make_failed_job(Platform::Youtube, Some("   ")));
        assert_eq!(blank_msg, "Không thể tải nội dung này. Vui lòng thử lại.");
    }

    #[test]
    fn formats_app_errors_for_desktop() {
        let invalid_url = format_app_error(
            &AppError::BadRequest("source_url must start with http:// or https://".into()),
            Some(Platform::Unknown),
        );
        assert!(invalid_url.contains("http://"));

        let bad_capture = format_app_error(
            &AppError::BadRequest("bad capture payload".into()),
            Some(Platform::Unknown),
        );
        assert!(bad_capture.contains("Dữ liệu đầu vào"));

        let invalid_proxy = format_app_error(
            &AppError::BadRequest("invalid proxy url".into()),
            Some(Platform::Unknown),
        );
        assert!(invalid_proxy.contains("Proxy"));
        assert!(invalid_proxy.contains("Cài đặt"));

        let bad_cookies = format_app_error(
            &AppError::BadRequest("cookies file is unreadable".into()),
            Some(Platform::Unknown),
        );
        assert!(bad_cookies.contains("cookies"));
        assert!(bad_cookies.contains("Cài đặt"));

        let bad_state = format_app_error(
            &AppError::BadRequest("only failed or canceled jobs can retry".into()),
            None,
        );
        assert!(bad_state.contains("trạng thái hiện tại"));

        let not_found = format_app_error(&AppError::NotFound("job 123 missing".into()), None);
        assert!(not_found.contains("Không tìm thấy tác vụ"));

        let disk_full =
            format_app_error(&AppError::Storage("ENOSPC: no space left".into()), None);
        assert!(disk_full.contains("Ổ đĩa lưu tệp đã đầy"));

        let generic_storage =
            format_app_error(&AppError::Storage("permission denied".into()), None);
        assert!(generic_storage.contains("thư mục lưu"));

        let tool_missing = format_app_error(
            &AppError::ExternalTool("failed to spawn yt-dlp".into()),
            None,
        );
        assert!(tool_missing.contains("Thiếu công cụ hỗ trợ"));
        assert!(tool_missing.contains("thư mục tools"));
    }

    #[test]
    fn formats_io_errors_without_leaking_raw_os_text() {
        let ctx = "Không lưu được tệp cấu hình";
        assert_eq!(
            format_io_error(ctx, &std::io::Error::new(ErrorKind::NotFound, "raw os err")),
            "Không lưu được tệp cấu hình: Không tìm thấy tệp hoặc thư mục."
        );
        assert_eq!(
            format_io_error(
                ctx,
                &std::io::Error::new(ErrorKind::PermissionDenied, "raw denied")
            ),
            "Không lưu được tệp cấu hình: Không đủ quyền truy cập."
        );
        assert_eq!(
            format_io_error(
                ctx,
                &std::io::Error::new(ErrorKind::AlreadyExists, "raw exists")
            ),
            "Không lưu được tệp cấu hình: Đường dẫn đã tồn tại."
        );
        assert_eq!(
            format_io_error(
                ctx,
                &std::io::Error::new(ErrorKind::InvalidInput, "raw invalid")
            ),
            "Không lưu được tệp cấu hình: Đường dẫn hoặc tên không hợp lệ."
        );
        assert_eq!(
            format_io_error(ctx, &std::io::Error::other("ENOSPC: no space left")),
            "Không lưu được tệp cấu hình: Ổ đĩa đã đầy, không thể ghi dữ liệu."
        );
        assert_eq!(
            format_io_error(ctx, &std::io::Error::other("Read-only file system")),
            "Không lưu được tệp cấu hình: Ổ đĩa hoặc thư mục đang ở chế độ chỉ đọc."
        );
        assert_eq!(
            format_io_error(ctx, &std::io::Error::other("some raw os message")),
            "Không lưu được tệp cấu hình. Vui lòng kiểm tra lại đường dẫn và quyền truy cập."
        );
    }
}
