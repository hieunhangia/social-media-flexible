use std::collections::HashMap;
use std::path::Path;

use flexible_social_dl::core::cancel::cancel_pair;
use flexible_social_dl::core::error::AppError;
use flexible_social_dl::core::models::DirectMediaItem;
use flexible_social_dl::core::models::JobLane;
use flexible_social_dl::core::models::MediaKind;
use flexible_social_dl::core::models::Platform;
use flexible_social_dl::extractors::CookieItem;
use flexible_social_dl::extractors::EphemeralCookieFile;
use flexible_social_dl::extractors::cookies::format_netscape_cookies;
use flexible_social_dl::extractors::extract_direct;
use flexible_social_dl::extractors::extract_with_ytdlp;
use flexible_social_dl::extractors::parse_ytdlp_json;
use flexible_social_dl::extractors::sanitize_filename;
use flexible_social_dl::extractors::types::choose_remux_container;
use flexible_social_dl::extractors::types::infer_extension_from_url;
use flexible_social_dl::extractors::ytdlp::build_ytdlp_args;

#[test]
fn sanitize_filename_handles_reserved_forbidden_dots_and_utf8() {
    assert_eq!(sanitize_filename("CON", 80), "_CON");
    assert_eq!(sanitize_filename("lpt9", 80), "_lpt9");
    assert_eq!(sanitize_filename("aux", 80), "_aux");

    let forbidden = sanitize_filename("a/b:c*d?e\"f<g>h|i\n", 80);
    assert_eq!(forbidden, "abcdefghi");
    assert!(!forbidden.chars().any(|c| c.is_control()));

    assert_eq!(sanitize_filename("...", 80), "media");
    assert_eq!(sanitize_filename("   ___...  ", 80), "media");
    assert_eq!(
        sanitize_filename("hello   world  video", 80),
        "hello_world_video"
    );
    assert_eq!(sanitize_filename("hello\tworld", 80), "helloworld");

    let vn = "Video tiếng Việt rất dài";
    let truncated = sanitize_filename(vn, 12);
    assert!(truncated.chars().count() <= 12);
    assert!(!truncated.ends_with('_'));
    assert!(!truncated.ends_with('.'));
    assert_eq!(truncated, "Video_tiếng");
}

#[test]
fn infer_extension_and_choose_remux_container() {
    assert_eq!(
        infer_extension_from_url(
            "https://cdn.example.com/a/b/video.MP4?token=1#frag",
            MediaKind::Video
        ),
        "mp4"
    );
    assert_eq!(
        infer_extension_from_url(
            "https://cdn.example.com/a/photo.webp?size=lg",
            MediaKind::Image
        ),
        "webp"
    );
    assert_eq!(
        infer_extension_from_url(
            "https://cdn.example.com/no-ext?mime=video",
            MediaKind::Image
        ),
        "jpg"
    );
    assert_eq!(
        infer_extension_from_url("https://cdn.example.com/no-ext", MediaKind::Video),
        "mp4"
    );
    assert_eq!(
        infer_extension_from_url("https://cdn.example.com/no-ext", MediaKind::Audio),
        "m4a"
    );
    assert_eq!(
        infer_extension_from_url("https://cdn.example.com/no-ext", MediaKind::Unknown),
        "bin"
    );

    assert_eq!(choose_remux_container("mp4", "m4a"), "mp4");
    assert_eq!(choose_remux_container("MOV", "AAC"), "mp4");
    assert_eq!(choose_remux_container("m4v", "mp3"), "mp4");
    assert_eq!(choose_remux_container("webm", "opus"), "mkv");
    assert_eq!(choose_remux_container("mp4", "opus"), "mkv");
}

#[test]
fn format_netscape_cookies_sanitizes_and_skips_invalid() {
    let cookies = vec![
        CookieItem {
            domain: ".facebook.com".to_owned(),
            name: "c_user".to_owned(),
            value: "123\r\n\t456".to_owned(),
            path: None,
            secure: Some(true),
            expires: Some(-10),
            http_only: Some(true),
        },
        CookieItem {
            domain: "instagram.com".to_owned(),
            name: "sessionid".to_owned(),
            value: "abc".to_owned(),
            path: Some("/accounts\t".to_owned()),
            secure: Some(false),
            expires: Some(1_900_000_000),
            http_only: None,
        },
        CookieItem {
            domain: "   ".to_owned(),
            name: "skip_domain".to_owned(),
            value: "x".to_owned(),
            path: None,
            secure: None,
            expires: None,
            http_only: None,
        },
        CookieItem {
            domain: ".tiktok.com".to_owned(),
            name: "\t\n".to_owned(),
            value: "skip_name".to_owned(),
            path: None,
            secure: None,
            expires: None,
            http_only: None,
        },
    ];

    let formatted = format_netscape_cookies(&cookies);
    let lines: Vec<&str> = formatted.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "# Netscape HTTP Cookie File");
    assert_eq!(lines[1], ".facebook.com\tTRUE\t/\tTRUE\t0\tc_user\t123456");
    assert_eq!(
        lines[2],
        "instagram.com\tFALSE\t/accounts\tFALSE\t1900000000\tsessionid\tabc"
    );
}

#[test]
fn ephemeral_cookie_file_is_removed_on_drop() {
    let cookies = vec![CookieItem {
        domain: ".example.com".to_owned(),
        name: "sid".to_owned(),
        value: "secret".to_owned(),
        path: Some("/".to_owned()),
        secure: Some(true),
        expires: Some(100),
        http_only: Some(true),
    }];

    let path = {
        let file = EphemeralCookieFile::create(&cookies).expect("create cookie file");
        let p = file.path().to_path_buf();
        assert!(p.exists());
        let content = std::fs::read_to_string(&p).expect("read cookie file");
        assert!(content.starts_with("# Netscape HTTP Cookie File\n"));
        assert!(content.contains("sid\tsecret"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        p
    };

    assert!(!path.exists());
}

#[test]
fn extract_direct_handles_single_split_album_and_validation() {
    // Empty items -> BadRequest
    let err = extract_direct("https://www.facebook.com/p/1", None, vec![]).unwrap_err();
    assert!(matches!(err, AppError::BadRequest(_)));

    // Invalid URL -> BadRequest
    let bad_item = DirectMediaItem {
        url: "javascript:alert(1)".to_owned(),
        audio_url: None,
        filename_hint: None,
        media_kind: MediaKind::Image,
        headers: HashMap::new(),
    };
    let err = extract_direct("https://www.instagram.com/p/1", None, vec![bad_item]).unwrap_err();
    assert!(matches!(err, AppError::BadRequest(_)));

    // Single image with filename_hint extension override
    let img_item = DirectMediaItem {
        url: "https://cdn.fbcdn.net/photo?id=1".to_owned(),
        audio_url: None,
        filename_hint: Some("cover_photo.png".to_owned()),
        media_kind: MediaKind::Image,
        headers: HashMap::from([("Referer".to_owned(), "https://www.facebook.com/".to_owned())]),
    };
    let res = extract_direct(
        "https://www.facebook.com/p/1",
        Some("Post".to_owned()),
        vec![img_item],
    )
    .expect("single image");
    assert_eq!(res.platform, Platform::Facebook);
    assert_eq!(res.lane, JobLane::Direct);
    assert_eq!(res.media_kind, MediaKind::Image);
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].filename_stem, "cover_photo");
    assert_eq!(res.items[0].output_ext, "png");
    assert_eq!(res.items[0].audio, None);

    // Split video+audio mp4+m4a -> mp4
    let split_mp4 = DirectMediaItem {
        url: "https://cdn.example.com/v.mp4".to_owned(),
        audio_url: Some("https://cdn.example.com/a.m4a".to_owned()),
        filename_hint: None,
        media_kind: MediaKind::Video,
        headers: HashMap::new(),
    };
    let res_mp4 = extract_direct(
        "https://www.tiktok.com/@u/video/1",
        Some("Clip".to_owned()),
        vec![split_mp4],
    )
    .expect("split mp4");
    assert_eq!(res_mp4.platform, Platform::Tiktok);
    assert_eq!(res_mp4.items[0].output_ext, "mp4");
    assert!(res_mp4.items[0].audio.is_some());

    // Split video+audio webm+opus -> mkv
    let split_mkv = DirectMediaItem {
        url: "https://cdn.example.com/v.webm".to_owned(),
        audio_url: Some("https://cdn.example.com/a.opus".to_owned()),
        filename_hint: None,
        media_kind: MediaKind::Video,
        headers: HashMap::new(),
    };
    let res_mkv = extract_direct("https://www.facebook.com/reel/1", None, vec![split_mkv])
        .expect("split mkv");
    assert_eq!(res_mkv.items[0].output_ext, "mkv");

    // Multi-item album numbering when no per-item filename_hint
    let album_items = vec![
        DirectMediaItem {
            url: "https://cdn.example.com/1.jpg".to_owned(),
            audio_url: None,
            filename_hint: None,
            media_kind: MediaKind::Image,
            headers: HashMap::new(),
        },
        DirectMediaItem {
            url: "https://cdn.example.com/2.jpg".to_owned(),
            audio_url: None,
            filename_hint: None,
            media_kind: MediaKind::Image,
            headers: HashMap::new(),
        },
    ];
    let album = extract_direct(
        "https://www.instagram.com/p/abc/",
        Some("My Album".to_owned()),
        album_items,
    )
    .expect("album");
    assert_eq!(album.media_kind, MediaKind::Album);
    assert_eq!(album.items[0].filename_stem, "My_Album_01");
    assert_eq!(album.items[1].filename_stem, "My_Album_02");
}

#[test]
fn parse_ytdlp_json_split_dash_merges_headers() {
    let raw = r#"{
        "title": "FB Reel 1080p",
        "http_headers": { "User-Agent": "RootUA", "Referer": "https://facebook.com/" },
        "requested_formats": [
            {
                "url": "https://video.fbcdn.net/v1080.mp4",
                "ext": "mp4",
                "vcodec": "avc1",
                "acodec": "none",
                "http_headers": { "User-Agent": "VideoUA" }
            },
            {
                "url": "https://video.fbcdn.net/a128.m4a",
                "ext": "m4a",
                "vcodec": "none",
                "acodec": "mp4a"
            }
        ]
    }"#;

    let res = parse_ytdlp_json("https://www.facebook.com/reel/123", raw).expect("parse dash");
    assert_eq!(res.platform, Platform::Facebook);
    assert_eq!(res.lane, JobLane::Ytdlp);
    assert_eq!(res.media_kind, MediaKind::Video);
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].output_ext, "mp4");
    assert_eq!(
        res.items[0]
            .primary
            .headers
            .get("User-Agent")
            .map(String::as_str),
        Some("VideoUA")
    );
    assert_eq!(
        res.items[0]
            .primary
            .headers
            .get("Referer")
            .map(String::as_str),
        Some("https://facebook.com/")
    );
    let audio = res.items[0].audio.as_ref().expect("audio track");
    assert_eq!(audio.ext, "m4a");
    assert_eq!(
        audio.headers.get("User-Agent").map(String::as_str),
        Some("RootUA")
    );
}

#[test]
fn parse_ytdlp_json_progressive_tiktok_single_url() {
    let raw = r#"{
        "id": "tt99",
        "title": "TikTok Dance",
        "url": "https://v16.tiktokcdn.com/play.mp4?expire=123",
        "ext": "mp4",
        "vcodec": "h264",
        "acodec": "aac"
    }"#;

    let res = parse_ytdlp_json("https://www.tiktok.com/@creator/video/99", raw).expect("tiktok");
    assert_eq!(res.platform, Platform::Tiktok);
    assert_eq!(res.media_kind, MediaKind::Video);
    assert_eq!(res.items.len(), 1);
    assert!(res.items[0].audio.is_none());
    assert_eq!(res.items[0].output_ext, "mp4");
    assert_eq!(res.items[0].filename_stem, "TikTok_Dance");
}

#[test]
fn parse_ytdlp_json_ig_carousel_skips_null_entries() {
    let raw = r#"{
        "title": "IG Carousel",
        "entries": [
            null,
            {
                "id": "slide1",
                "url": "https://scontent.cdninstagram.com/slide1.jpg",
                "ext": "jpg"
            },
            {
                "id": "slide2",
                "url": "https://scontent.cdninstagram.com/slide2.mp4",
                "ext": "mp4",
                "vcodec": "h264",
                "acodec": "aac"
            }
        ]
    }"#;

    let res = parse_ytdlp_json("https://www.instagram.com/p/xyz/", raw).expect("carousel");
    assert_eq!(res.platform, Platform::Instagram);
    assert_eq!(res.media_kind, MediaKind::Album);
    assert_eq!(res.items.len(), 2);
    assert_eq!(res.items[0].kind, MediaKind::Image);
    assert_eq!(res.items[0].filename_stem, "IG_Carousel_01");
    assert_eq!(res.items[1].kind, MediaKind::Video);
    assert_eq!(res.items[1].filename_stem, "IG_Carousel_02");
}

#[test]
fn parse_ytdlp_json_formats_fallback_prefers_higher_split_and_skips_m3u8() {
    let raw = r#"{
        "title": "Fallback Video",
        "formats": [
            {
                "url": "https://cdn.example.com/playlist.m3u8",
                "ext": "mp4",
                "height": 2160,
                "vcodec": "h264",
                "acodec": "aac"
            },
            {
                "url": "https://cdn.example.com/prog480.mp4",
                "ext": "mp4",
                "protocol": "https",
                "height": 480,
                "tbr": 800.0,
                "vcodec": "h264",
                "acodec": "aac"
            },
            {
                "url": "https://cdn.example.com/video1080.mp4",
                "ext": "mp4",
                "protocol": "https",
                "height": 1080,
                "tbr": 3200.0,
                "vcodec": "h264",
                "acodec": "none"
            },
            {
                "url": "https://cdn.example.com/audio.m4a",
                "ext": "m4a",
                "protocol": "https",
                "tbr": 128.0,
                "vcodec": "none",
                "acodec": "mp4a"
            }
        ]
    }"#;

    let res = parse_ytdlp_json("https://www.facebook.com/watch/?v=1", raw).expect("fallback");
    assert_eq!(res.items.len(), 1);
    assert_eq!(
        res.items[0].primary.url,
        "https://cdn.example.com/video1080.mp4"
    );
    assert_eq!(
        res.items[0].audio.as_ref().map(|a| a.url.as_str()),
        Some("https://cdn.example.com/audio.m4a")
    );
    assert_eq!(res.items[0].output_ext, "mp4");
}

#[test]
fn parse_ytdlp_json_errors_on_invalid_json_and_missing_url() {
    let err = parse_ytdlp_json("https://www.facebook.com/1", "{bad json").unwrap_err();
    assert!(matches!(err, AppError::ExternalTool(_)));

    let err = parse_ytdlp_json("https://www.facebook.com/1", r#"{"title":"empty"}"#).unwrap_err();
    assert!(matches!(err, AppError::ExternalTool(_)));
}

#[test]
fn build_ytdlp_args_with_and_without_cookie_file() {
    let without = build_ytdlp_args("https://www.tiktok.com/@a/video/1", None);
    let without_strs: Vec<String> = without
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(!without_strs.contains(&"--cookies".to_owned()));
    assert_eq!(without_strs[without_strs.len() - 2], "--");
    assert_eq!(
        without_strs[without_strs.len() - 1],
        "https://www.tiktok.com/@a/video/1"
    );

    let with_cookie = build_ytdlp_args(
        "https://www.facebook.com/reel/1",
        Some(Path::new("/tmp/cookies.txt")),
    );
    let with_strs: Vec<String> = with_cookie
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let idx = with_strs
        .iter()
        .position(|s| s == "--cookies")
        .expect("cookies flag");
    assert_eq!(with_strs[idx + 1], "/tmp/cookies.txt");
    assert_eq!(with_strs[with_strs.len() - 2], "--");
}

#[tokio::test]
async fn extract_with_ytdlp_precanceled_and_missing_binary() {
    let (handle, token) = cancel_pair();
    handle.cancel();
    let err = extract_with_ytdlp(
        "definitely-missing-yt-dlp-binary-xyz",
        "https://www.facebook.com/reel/1",
        None,
        token,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::Canceled(_)));

    let (_handle2, token2) = cancel_pair();
    let cookies = vec![CookieItem {
        domain: ".facebook.com".to_owned(),
        name: "c_user".to_owned(),
        value: "123".to_owned(),
        path: Some("/".to_owned()),
        secure: Some(true),
        expires: Some(999_999),
        http_only: Some(true),
    }];

    let err = extract_with_ytdlp(
        "definitely-missing-yt-dlp-binary-xyz",
        "https://www.facebook.com/reel/1",
        Some(&cookies),
        token2,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::ExternalTool(_)));
}
