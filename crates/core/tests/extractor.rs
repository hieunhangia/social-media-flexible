use std::collections::HashMap;
use std::path::Path;

use smf_core::core::cancel::cancel_pair;
use smf_core::core::error::AppError;
use smf_core::core::models::DirectMediaItem;
use smf_core::core::models::JobLane;
use smf_core::core::models::MediaKind;
use smf_core::core::models::Platform;
use smf_core::extractors::CookieItem;
use smf_core::extractors::EphemeralCookieFile;
use smf_core::extractors::TrackDelivery;
use smf_core::extractors::YtdlpArgOptions;
use smf_core::extractors::YtdlpConfig;
use smf_core::extractors::build_cookie_header_for_url;
use smf_core::extractors::cookies::format_netscape_cookies;
use smf_core::extractors::download_with_ytdlp_native;
use smf_core::extractors::extract_direct;
use smf_core::extractors::extract_with_ytdlp;
use smf_core::extractors::gallery_dl::build_gallery_dl_args;
use smf_core::extractors::parse_gallery_dl_json;
use smf_core::extractors::parse_ytdlp_cookies;
use smf_core::extractors::parse_ytdlp_json;
use smf_core::extractors::sanitize_filename;
use smf_core::extractors::types::choose_remux_container;
use smf_core::extractors::types::infer_extension_from_url;
use smf_core::extractors::ytdlp::build_ytdlp_args;
use smf_core::extractors::ytdlp::build_ytdlp_download_args;
use smf_core::extractors::ytdlp::parse_ytdlp_progress_line;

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
fn extract_direct_handles_single_media_and_validation() {
    // Invalid URL -> BadRequest
    let bad_item = DirectMediaItem {
        url: "javascript:alert(1)".to_owned(),
        media_kind: MediaKind::Image,
        delivery: TrackDelivery::DirectHttp,
        headers: HashMap::new(),
    };
    let err = extract_direct("https://www.instagram.com/p/1", None, bad_item).unwrap_err();
    assert!(matches!(err, AppError::BadRequest(_)));

    // Single image with explicit title
    let img_item = DirectMediaItem {
        url: "https://cdn.fbcdn.net/photo.png?id=1".to_owned(),
        media_kind: MediaKind::Image,
        delivery: TrackDelivery::DirectHttp,
        headers: HashMap::from([("Referer".to_owned(), "https://www.facebook.com/".to_owned())]),
    };
    let res = extract_direct(
        "https://www.facebook.com/p/1",
        Some("Cover Photo".to_owned()),
        img_item,
    )
    .expect("single image");
    assert_eq!(res.platform, Platform::Facebook);
    assert_eq!(res.lane, JobLane::Direct);
    assert_eq!(res.media_kind, MediaKind::Image);
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].filename_stem, "Cover_Photo");
    assert_eq!(res.items[0].output_ext, "png");
    assert_eq!(res.items[0].audio, None);
    assert_eq!(
        res.items[0]
            .primary
            .headers
            .get("Referer")
            .map(String::as_str),
        Some("https://www.facebook.com/")
    );

    // Single video without title defaults to "media"
    let video_item = DirectMediaItem {
        url: "https://cdn.example.com/v.mp4".to_owned(),
        media_kind: MediaKind::Video,
        delivery: TrackDelivery::DirectHttp,
        headers: HashMap::new(),
    };
    let res_video = extract_direct(
        "https://www.tiktok.com/@u/video/1",
        Some("   ".to_owned()),
        video_item,
    )
    .expect("single video");
    assert_eq!(res_video.platform, Platform::Tiktok);
    assert_eq!(res_video.media_kind, MediaKind::Video);
    assert_eq!(res_video.items[0].filename_stem, "media");
    assert_eq!(res_video.items[0].output_ext, "mp4");
    assert_eq!(res_video.items[0].audio, None);

    // Single audio item
    let audio_item = DirectMediaItem {
        url: "https://cdn.example.com/track.m4a".to_owned(),
        media_kind: MediaKind::Audio,
        delivery: TrackDelivery::DirectHttp,
        headers: HashMap::new(),
    };
    let res_audio = extract_direct("https://cdn.example.com/track.m4a", None, audio_item)
        .expect("single audio");
    assert_eq!(res_audio.media_kind, MediaKind::Audio);
    assert_eq!(res_audio.items[0].filename_stem, "media");
    assert_eq!(res_audio.items[0].output_ext, "m4a");
    assert_eq!(res_audio.items[0].primary.delivery, TrackDelivery::DirectHttp);
}

#[test]
fn extract_direct_routes_hls_and_dash_manifests_to_ffmpeg() {
    let hls_by_ext = DirectMediaItem {
        url: "https://cdn.example.com/live/master.m3u8?token=abc".to_owned(),
        media_kind: MediaKind::Video,
        delivery: TrackDelivery::DirectHttp,
        headers: HashMap::from([("Referer".to_owned(), "https://example.com/".to_owned())]),
    };
    let res_hls = extract_direct(
        "https://example.com/watch",
        Some("Stream".to_owned()),
        hls_by_ext,
    )
    .expect("hls direct");
    assert_eq!(
        res_hls.items[0].primary.delivery,
        TrackDelivery::ManifestFfmpeg
    );
    assert_eq!(res_hls.items[0].output_ext, "mp4");
    assert_eq!(res_hls.items[0].audio, None);

    let dash_by_flag = DirectMediaItem {
        url: "https://cdn.example.com/stream/playlist?id=1".to_owned(),
        media_kind: MediaKind::Video,
        delivery: TrackDelivery::ManifestFfmpeg,
        headers: HashMap::new(),
    };
    let res_dash = extract_direct("https://example.com/watch", None, dash_by_flag)
        .expect("dash flag");
    assert_eq!(
        res_dash.items[0].primary.delivery,
        TrackDelivery::ManifestFfmpeg
    );
    assert_eq!(res_dash.items[0].output_ext, "mp4");

    let audio_hls = DirectMediaItem {
        url: "https://cdn.example.com/audio/stream.m3u8".to_owned(),
        media_kind: MediaKind::Audio,
        delivery: TrackDelivery::ManifestFfmpeg,
        headers: HashMap::new(),
    };
    let res_audio = extract_direct("https://example.com/listen", None, audio_hls)
        .expect("audio hls");
    assert_eq!(res_audio.items[0].kind, MediaKind::Audio);
    assert_eq!(
        res_audio.items[0].primary.delivery,
        TrackDelivery::ManifestFfmpeg
    );
    assert_eq!(res_audio.items[0].output_ext, "m4a");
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
    assert_eq!(res.lane, JobLane::Server);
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
fn build_ytdlp_args_with_and_without_cookie_file_and_impersonate() {
    let without = build_ytdlp_args(
        "https://www.tiktok.com/@a/video/1",
        &YtdlpArgOptions {
            deno_path: "deno",
            ..Default::default()
        },
    );
    let without_strs: Vec<String> = without
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let sep_without = without_strs
        .iter()
        .position(|s| s == "--")
        .expect("separator");
    let js_idx = without_strs
        .iter()
        .position(|s| s == "--js-runtimes")
        .expect("js-runtimes flag");
    assert_eq!(without_strs[js_idx + 1], "deno");
    assert!(js_idx < sep_without);
    let rc_idx = without_strs
        .iter()
        .position(|s| s == "--remote-components")
        .expect("remote-components flag");
    assert_eq!(without_strs[rc_idx + 1], "ejs:github");
    assert!(rc_idx < sep_without);
    assert!(!without_strs.contains(&"--cookies".to_owned()));
    assert!(!without_strs.contains(&"--impersonate".to_owned()));
    assert!(!without_strs.contains(&"--force-ipv4".to_owned()));
    assert_eq!(without_strs[without_strs.len() - 2], "--");
    assert_eq!(
        without_strs[without_strs.len() - 1],
        "https://www.tiktok.com/@a/video/1"
    );

    let with_cookie = build_ytdlp_args(
        "https://www.facebook.com/reel/1",
        &YtdlpArgOptions {
            deno_path: "/usr/local/bin/deno",
            cookie_file: Some(Path::new("/tmp/cookies.txt")),
            impersonate: true,
            ..Default::default()
        },
    );
    let with_strs: Vec<String> = with_cookie
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let custom_js_idx = with_strs
        .iter()
        .position(|s| s == "--js-runtimes")
        .expect("js-runtimes flag");
    assert_eq!(with_strs[custom_js_idx + 1], "deno:/usr/local/bin/deno");
    let imp_idx = with_strs
        .iter()
        .position(|s| s == "--impersonate")
        .expect("impersonate flag");
    assert_eq!(with_strs[imp_idx + 1], "chrome");
    let idx = with_strs
        .iter()
        .position(|s| s == "--cookies")
        .expect("cookies flag");
    assert_eq!(with_strs[idx + 1], "/tmp/cookies.txt");
    let sep_idx = with_strs.iter().position(|s| s == "--").expect("separator");
    assert!(imp_idx < sep_idx);
    assert!(custom_js_idx < sep_idx);
    assert_eq!(with_strs[with_strs.len() - 2], "--");
}

#[test]
fn build_cookie_header_for_url_enforces_domain_path_secure_expiry_and_sanitization() {
    let future = 4_102_444_800i64; // 2100-01-01
    let past = 1_577_836_800i64; // 2020-01-01
    let cookies = vec![
        CookieItem {
            domain: ".tiktok.com".to_owned(),
            name: "sessionid".to_owned(),
            value: "old_val".to_owned(),
            path: Some("/".to_owned()),
            secure: Some(true),
            expires: Some(future),
            http_only: Some(true),
        },
        CookieItem {
            domain: ".tiktok.com".to_owned(),
            name: "sessionid".to_owned(),
            value: "new\r\n;val".to_owned(),
            path: Some("/".to_owned()),
            secure: Some(true),
            expires: Some(future),
            http_only: Some(true),
        },
        CookieItem {
            domain: "v16.tiktok.com".to_owned(),
            name: "host_only".to_owned(),
            value: "yes".to_owned(),
            path: Some("/video".to_owned()),
            secure: Some(false),
            expires: Some(0),
            http_only: None,
        },
        CookieItem {
            domain: ".tiktok.com".to_owned(),
            name: "expired".to_owned(),
            value: "gone".to_owned(),
            path: Some("/".to_owned()),
            secure: Some(false),
            expires: Some(past),
            http_only: None,
        },
        CookieItem {
            domain: "eviltiktok.com".to_owned(),
            name: "bad".to_owned(),
            value: "no".to_owned(),
            path: Some("/".to_owned()),
            secure: Some(false),
            expires: Some(future),
            http_only: None,
        },
    ];

    let https_match =
        build_cookie_header_for_url(&cookies, "https://v16.tiktok.com:443/video/123?x=1")
            .expect("expected matching cookies");
    assert_eq!(https_match, "sessionid=newval; host_only=yes");

    // Path prefix boundary: /videos does NOT match /video
    let path_miss = build_cookie_header_for_url(&cookies, "https://v16.tiktok.com/videos/123")
        .expect("sessionid should still match");
    assert_eq!(path_miss, "sessionid=newval");

    // Secure cookie omitted on http://
    let http_only = build_cookie_header_for_url(&cookies, "http://v16.tiktok.com/video/123")
        .expect("host_only should match http");
    assert_eq!(http_only, "host_only=yes");

    // Host-only cookie does not match sibling subdomain
    let sibling = build_cookie_header_for_url(&cookies, "https://v19.tiktok.com/video/123")
        .expect("domain cookie should match sibling");
    assert_eq!(sibling, "sessionid=newval");

    // Suffix spoof domain must NOT match
    assert!(build_cookie_header_for_url(&cookies, "https://not-tiktok.com/video/123").is_none());
    assert!(build_cookie_header_for_url(&cookies, "https://eviltiktok.com/video/123").is_some());
}

#[test]
fn parse_ytdlp_json_hls_manifest_fallback() {
    let raw = r#"{
        "title": "HLS Stream",
        "formats": [
            {
                "url": "https://cdn.example.com/audio.m3u8",
                "protocol": "m3u8_native",
                "ext": "mp4",
                "vcodec": "none",
                "acodec": "aac",
                "tbr": 128.0
            },
            {
                "url": "https://cdn.example.com/master_1080.m3u8?sig=abc",
                "protocol": "m3u8_native",
                "ext": "mp4",
                "height": 1080,
                "vcodec": "h264",
                "acodec": "aac",
                "tbr": 3500.0
            }
        ]
    }"#;

    let res = parse_ytdlp_json("https://www.instagram.com/reel/hls/", raw).expect("hls fallback");
    assert_eq!(res.lane, JobLane::Server);
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].primary.delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(
        res.items[0].primary.url,
        "https://cdn.example.com/master_1080.m3u8?sig=abc"
    );
    assert_eq!(res.items[0].primary.ext, "mp4");
    assert_eq!(res.items[0].output_ext, "mp4");
    assert!(res.items[0].audio.is_none());
}

#[test]
fn parse_gallery_dl_json_single_and_album_and_args() {
    let args: Vec<String> = build_gallery_dl_args(
        "https://www.instagram.com/p/abc/",
        Some(Path::new("/tmp/c.txt")),
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();
    assert_eq!(
        args,
        vec![
            "--resolve-json",
            "--range",
            "1-50",
            "--cookies",
            "/tmp/c.txt",
            "--",
            "https://www.instagram.com/p/abc/",
        ]
    );

    let single_raw = r#"[
        [2, {"title": "Solo Photo", "_http_headers": {"User-Agent": "GdlUA"}}],
        [3, "https://cdn.example.com/solo.jpg", {"extension": "jpg"}]
    ]"#;
    let single =
        parse_gallery_dl_json("https://www.instagram.com/p/solo/", single_raw).expect("single");
    assert_eq!(single.lane, JobLane::Server);
    assert_eq!(single.media_kind, MediaKind::Image);
    assert_eq!(single.items.len(), 1);
    assert_eq!(single.items[0].filename_stem, "Solo_Photo");
    assert_eq!(
        single.items[0]
            .primary
            .headers
            .get("User-Agent")
            .map(String::as_str),
        Some("GdlUA")
    );
    assert_eq!(
        single.items[0]
            .primary
            .headers
            .get("Referer")
            .map(String::as_str),
        Some("https://www.instagram.com/p/solo/")
    );

    let album_raw = r#"[
        [2, {"description": "Carousel Post", "_http_headers": {"User-Agent": "GdlUA"}}],
        [3, "https://cdn.example.com/1.jpg", {"extension": "jpg"}],
        [3, "https://cdn.example.com/2.mp4", {"extension": "mp4", "_http_headers": {"Referer": "https://custom.ref/"}}]
    ]"#;
    let album =
        parse_gallery_dl_json("https://www.tiktok.com/@u/photo/9", album_raw).expect("album");
    assert_eq!(album.platform, Platform::Tiktok);
    assert_eq!(album.media_kind, MediaKind::Album);
    assert_eq!(album.items.len(), 2);
    assert_eq!(album.items[0].filename_stem, "Carousel_Post_01");
    assert_eq!(album.items[0].kind, MediaKind::Image);
    assert_eq!(album.items[1].filename_stem, "Carousel_Post_02");
    assert_eq!(album.items[1].kind, MediaKind::Video);
    assert_eq!(
        album.items[1]
            .primary
            .headers
            .get("Referer")
            .map(String::as_str),
        Some("https://custom.ref/")
    );

    let err = parse_gallery_dl_json("https://www.instagram.com/p/empty/", "[]").unwrap_err();
    assert!(matches!(err, AppError::ExternalTool(_)));
}

#[tokio::test]
async fn extract_with_ytdlp_retries_impersonate_and_tiktok_cookieless() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("smf-ytdlp-retry-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let log_file = dir.join("calls.log");
    let script_path = dir.join("mock-yt-dlp.sh");

    let script = format!(
        "#!/usr/bin/env bash\n\
         echo \"$*\" >> '{log}'\n\
         if [[ \"$*\" != *\"--impersonate\"* ]]; then\n\
           echo 'ERROR: HTTP Error 403: Forbidden' >&2\n\
           exit 1\n\
         fi\n\
         if [[ \"$*\" == *\"--cookies\"* ]]; then\n\
           echo 'ERROR: Unable to extract webpage data; login required' >&2\n\
           exit 1\n\
         fi\n\
         printf '%s' '{{\"title\":\"tt_ok\",\"ext\":\"mp4\",\"url\":\"https://v16.tiktokcdn.com/ok.mp4\"}}'\n",
        log = log_file.display(),
    );
    std::fs::write(&script_path, script).expect("write mock script");
    let mut perms = std::fs::metadata(&script_path).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).expect("chmod");

    let cookies = vec![CookieItem {
        domain: ".tiktok.com".to_owned(),
        name: "sid".to_owned(),
        value: "secret".to_owned(),
        path: Some("/".to_owned()),
        secure: Some(true),
        expires: Some(4_102_444_800),
        http_only: Some(true),
    }];

    let (_handle, token) = cancel_pair();
    let res = extract_with_ytdlp(
        script_path.to_str().expect("utf8 path"),
        "deno",
        "https://www.tiktok.com/@creator/video/123",
        Some(&cookies),
        &YtdlpConfig::default(),
        None,
        token,
    )
    .await
    .expect("should succeed on attempt 3");

    assert_eq!(res.lane, JobLane::Server);
    assert_eq!(res.items[0].filename_stem, "tt_ok");

    let log_text = std::fs::read_to_string(&log_file).expect("read log");
    let calls: Vec<&str> = log_text.lines().collect();
    assert_eq!(calls.len(), 3, "expected 3 attempts, got: {calls:?}");
    assert!(!calls[0].contains("--impersonate") && calls[0].contains("--cookies"));
    assert!(calls[1].contains("--impersonate chrome") && calls[1].contains("--cookies"));
    assert!(calls[2].contains("--impersonate chrome") && !calls[2].contains("--cookies"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn extract_with_ytdlp_precanceled_and_missing_binary() {
    let (handle, token) = cancel_pair();
    handle.cancel();
    let err = extract_with_ytdlp(
        "definitely-missing-yt-dlp-binary-xyz",
        "deno",
        "https://www.facebook.com/reel/1",
        None,
        &YtdlpConfig::default(),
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
        "deno",
        "https://www.facebook.com/reel/1",
        Some(&cookies),
        &YtdlpConfig::default(),
        None,
        token2,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::ExternalTool(_)));
}

#[cfg(unix)]
#[tokio::test]
async fn extract_with_ytdlp_caches_impersonate_hint_across_calls() {
    use smf_core::downloaders::{TransportConfig, TransportPool};
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("smf-ytdlp-hint-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let log_file = dir.join("calls.log");
    let script_path = dir.join("mock-yt-dlp-hint.sh");

    let script = format!(
        "#!/usr/bin/env bash\n\
         echo \"$*\" >> '{log}'\n\
         if [[ \"$*\" != *\"--impersonate\"* ]]; then\n\
           echo 'ERROR: HTTP Error 403: Forbidden' >&2\n\
           exit 1\n\
         fi\n\
         printf '%s' '{{\"title\":\"hint_ok\",\"ext\":\"mp4\",\"url\":\"https://cdn.example.com/ok.mp4\"}}'\n",
        log = log_file.display(),
    );
    std::fs::write(&script_path, script).expect("write mock");
    let mut perms = std::fs::metadata(&script_path).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).expect("chmod");

    let transport = TransportPool::new(TransportConfig::default()).expect("transport");
    assert!(!transport.host_needs_impersonate("www.tiktok.com"));

    // Call 1: fails Attempt 1 without impersonate, succeeds Attempt 2, caches hint.
    let (_h1, t1) = cancel_pair();
    extract_with_ytdlp(
        script_path.to_str().expect("utf8"),
        "deno",
        "https://www.tiktok.com/@a/video/1",
        None,
        &YtdlpConfig::default(),
        Some(&transport),
        t1,
    )
    .await
    .expect("call 1 should succeed on attempt 2");
    assert!(transport.host_needs_impersonate("www.tiktok.com"));

    // Call 2: jumps straight to --impersonate chrome on Attempt 1 (only 1 call added).
    let (_h2, t2) = cancel_pair();
    extract_with_ytdlp(
        script_path.to_str().expect("utf8"),
        "deno",
        "https://www.tiktok.com/@a/video/2",
        None,
        &YtdlpConfig::default(),
        Some(&transport),
        t2,
    )
    .await
    .expect("call 2 should succeed on attempt 1");

    let log_text = std::fs::read_to_string(&log_file).expect("read log");
    let calls: Vec<&str> = log_text.lines().collect();
    assert_eq!(calls.len(), 3, "expected 2 + 1 = 3 total invocations, got: {calls:?}");
    assert!(!calls[0].contains("--impersonate"));
    assert!(calls[1].contains("--impersonate chrome"));
    assert!(calls[2].contains("--impersonate chrome"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn build_ytdlp_args_youtube_options_and_no_impersonate() {
    let args: Vec<String> = build_ytdlp_args(
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        &YtdlpArgOptions {
            deno_path: "deno",
            cookie_file: Some(Path::new("/tmp/ephemeral.txt")),
            impersonate: true, // MUST be ignored for YouTube
            force_ipv4: true,
            pot_provider_url: Some("http://bgutil-provider:4416"),
            plugin_dirs: Some(Path::new("/tmp/yt-dlp-plugins")),
            youtube_player_clients: Some("tv_downgraded,web"),
        },
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();

    assert!(args.contains(&"--force-ipv4".to_owned()));
    assert!(!args.contains(&"--impersonate".to_owned()));
    assert!(
        args.windows(2)
            .any(|w| w == ["--plugin-dirs", "/tmp/yt-dlp-plugins"])
    );
    assert!(
        args.windows(2)
            .any(|w| w == ["--extractor-args", "youtubepot-bgutilhttp:base_url=http://bgutil-provider:4416"])
    );
    assert!(
        args.windows(2)
            .any(|w| w == ["--extractor-args", "youtube:player_client=tv_downgraded,web"])
    );
    assert!(args.windows(2).any(|w| w == ["-S", "lang"]));
    assert!(args.windows(2).any(|w| w == ["--cookies", "/tmp/ephemeral.txt"]));
}

#[test]
fn parse_ytdlp_json_available_at_split_hls_mixed_and_json_fragments() {
    // 1. available_at takes max across video + audio
    let avail_raw = r#"{
        "title": "Monetized YT",
        "available_at": 1798683500,
        "requested_formats": [
            {
                "url": "https://rr1.googlevideo.com/v.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "av01",
                "acodec": "none",
                "available_at": 1798683572
            },
            {
                "url": "https://rr1.googlevideo.com/a.webm",
                "ext": "webm",
                "protocol": "https",
                "vcodec": "none",
                "acodec": "opus",
                "available_at": 1798683560.4
            }
        ]
    }"#;
    let avail = parse_ytdlp_json("https://www.youtube.com/watch?v=dQw4w9WgXcQ", avail_raw)
        .expect("parse available_at");
    assert_eq!(avail.platform, Platform::Youtube);
    assert_eq!(avail.items[0].available_at_epoch_secs, Some(1798683572));
    assert!(!avail.items[0].requires_ytdlp_downloader);
    assert_eq!(avail.items[0].primary.delivery, TrackDelivery::DirectHttp);
    assert_eq!(
        avail.items[0].audio.as_ref().map(|a| a.delivery),
        Some(TrackDelivery::DirectHttp)
    );

    // 2. Split m3u8_native video + audio in requested_formats
    let split_hls = r#"{
        "title": "Split HLS YT",
        "requested_formats": [
            {
                "url": "https://manifest.googlevideo.com/v1080/index.m3u8",
                "ext": "mp4",
                "protocol": "m3u8_native",
                "vcodec": "avc1",
                "acodec": "none",
                "height": 1080
            },
            {
                "url": "https://manifest.googlevideo.com/a128/index.m3u8",
                "ext": "mp4",
                "protocol": "m3u8_native",
                "vcodec": "none",
                "acodec": "mp4a"
            }
        ]
    }"#;
    let hls_res = parse_ytdlp_json("https://youtu.be/abc", split_hls).expect("split hls");
    assert_eq!(hls_res.items[0].primary.delivery, TrackDelivery::ManifestFfmpeg);
    let hls_audio = hls_res.items[0].audio.as_ref().expect("audio manifest kept");
    assert_eq!(hls_audio.delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(hls_audio.ext, "m4a");
    assert_eq!(hls_res.items[0].output_ext, "mp4");

    // 3. Mixed https video + m3u8_native audio
    let mixed = r#"{
        "title": "Mixed YT",
        "requested_formats": [
            {
                "url": "https://rr1.googlevideo.com/v.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "avc1",
                "acodec": "none"
            },
            {
                "url": "https://manifest.googlevideo.com/a.m3u8",
                "ext": "mp4",
                "protocol": "m3u8_native",
                "vcodec": "none",
                "acodec": "mp4a"
            }
        ]
    }"#;
    let mixed_res = parse_ytdlp_json("https://www.youtube.com/watch?v=mix", mixed).expect("mixed");
    assert_eq!(mixed_res.items[0].primary.delivery, TrackDelivery::DirectHttp);
    assert_eq!(
        mixed_res.items[0].audio.as_ref().map(|a| a.delivery),
        Some(TrackDelivery::ManifestFfmpeg)
    );

    // 4. JSON fragments (http_dash_segments without .mpd URL) -> requires_ytdlp_downloader
    let frags = r#"{
        "title": "Dashy YT",
        "requested_formats": [
            {
                "url": "https://rr1.googlevideo.com/videoplayback?id=1",
                "ext": "mp4",
                "protocol": "http_dash_segments",
                "fragments": [{"path": "frag1"}],
                "vcodec": "avc1",
                "acodec": "none",
                "available_at": 1798683999
            },
            {
                "url": "https://rr1.googlevideo.com/audioplayback?id=1",
                "ext": "m4a",
                "protocol": "https",
                "vcodec": "none",
                "acodec": "mp4a"
            }
        ]
    }"#;
    let frags_res = parse_ytdlp_json("https://www.youtube.com/watch?v=frag", frags).expect("frags");
    assert!(frags_res.items[0].requires_ytdlp_downloader);
    assert_eq!(frags_res.items[0].available_at_epoch_secs, Some(1798683999));

    // 5. Fallback skips DRM/storyboard and deprioritizes MISSING POT / DAMAGED
    let fallback = r#"{
        "title": "Filtered Formats",
        "formats": [
            {
                "url": "https://i.ytimg.com/sb.mhtml",
                "protocol": "mhtml",
                "vcodec": "images",
                "height": 2160
            },
            {
                "url": "https://rr1.googlevideo.com/drm.mp4",
                "protocol": "https",
                "has_drm": true,
                "height": 2160,
                "vcodec": "avc1",
                "acodec": "mp4a"
            },
            {
                "url": "https://rr1.googlevideo.com/missingpot.mp4",
                "protocol": "https",
                "height": 1080,
                "vcodec": "avc1",
                "acodec": "mp4a",
                "format_note": "1080p, MISSING POT"
            },
            {
                "url": "https://rr1.googlevideo.com/clean720.mp4",
                "protocol": "https",
                "height": 720,
                "vcodec": "avc1",
                "acodec": "mp4a",
                "format_note": "720p"
            }
        ]
    }"#;
    let fb_res =
        parse_ytdlp_json("https://www.youtube.com/watch?v=clean", fallback).expect("fallback");
    assert_eq!(
        fb_res.items[0].primary.url,
        "https://rr1.googlevideo.com/clean720.mp4"
    );

    // 6. Manifest fallback pairs split video+audio manifests
    let split_man_fb = r#"{
        "title": "Manifest Split FB",
        "formats": [
            {
                "url": "https://manifest.googlevideo.com/muxed360.m3u8",
                "protocol": "m3u8_native",
                "height": 360,
                "vcodec": "avc1",
                "acodec": "mp4a"
            },
            {
                "url": "https://manifest.googlevideo.com/v1080.m3u8",
                "protocol": "m3u8_native",
                "height": 1080,
                "vcodec": "avc1",
                "acodec": "none"
            },
            {
                "url": "https://manifest.googlevideo.com/a128.m3u8",
                "protocol": "m3u8_native",
                "vcodec": "none",
                "acodec": "mp4a"
            }
        ]
    }"#;
    let smf_res = parse_ytdlp_json("https://www.youtube.com/watch?v=hls", split_man_fb)
        .expect("split manifest fallback");
    assert_eq!(
        smf_res.items[0].primary.url,
        "https://manifest.googlevideo.com/v1080.m3u8"
    );
    assert_eq!(
        smf_res.items[0].audio.as_ref().map(|a| a.url.as_str()),
        Some("https://manifest.googlevideo.com/a128.m3u8")
    );
    assert_eq!(smf_res.items[0].primary.delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(
        smf_res.items[0].audio.as_ref().map(|a| a.delivery),
        Some(TrackDelivery::ManifestFfmpeg)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn extract_with_ytdlp_youtube_skips_impersonate_and_falls_back_from_ipv4() {
    use smf_core::downloaders::{TransportConfig, TransportPool};
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("smf-yt-ipv4-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("dir");
    let log_file = dir.join("calls.log");
    let script_path = dir.join("mock-yt-dlp-yt.sh");

    let script = format!(
        "#!/usr/bin/env bash\n\
         echo \"$*\" >> '{log}'\n\
         if [[ \"$*\" == *\"--force-ipv4\"* ]]; then\n\
           echo 'ERROR: [youtube] Network is unreachable' >&2\n\
           exit 1\n\
         fi\n\
         printf '%s' '{{\"title\":\"yt_v6_ok\",\"ext\":\"mp4\",\"url\":\"https://rr1.googlevideo.com/ok.mp4\"}}'\n",
        log = log_file.display(),
    );
    std::fs::write(&script_path, script).expect("write mock");
    let mut perms = std::fs::metadata(&script_path).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).expect("chmod");

    let transport = TransportPool::new(TransportConfig::default()).expect("transport");
    let (_h, t) = cancel_pair();
    let res = extract_with_ytdlp(
        script_path.to_str().expect("utf8"),
        "deno",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        None,
        &YtdlpConfig::default(),
        Some(&transport),
        t,
    )
    .await
    .expect("should succeed after IPv4 fallback");
    assert_eq!(res.items[0].filename_stem, "yt_v6_ok");
    assert!(!transport.host_needs_impersonate("www.youtube.com"));

    let calls: Vec<String> = std::fs::read_to_string(&log_file)
        .expect("log")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(calls.len(), 2, "expected 2 calls, got: {calls:?}");
    assert!(calls[0].contains("--force-ipv4") && !calls[0].contains("--impersonate"));
    assert!(!calls[1].contains("--force-ipv4") && !calls[1].contains("--impersonate"));

    // Verify 403 / bot-check on YouTube NEVER retries with --impersonate chrome
    let bot_log = dir.join("bot_calls.log");
    let bot_script = dir.join("mock-yt-bot.sh");
    std::fs::write(
        &bot_script,
        format!(
            "#!/usr/bin/env bash\n\
             echo \"$*\" >> '{log}'\n\
             echo \"ERROR: [youtube] Sign in to confirm you're not a bot\" >&2\n\
             exit 1\n",
            log = bot_log.display()
        ),
    )
    .expect("write bot mock");
    let mut bperms = std::fs::metadata(&bot_script).expect("meta").permissions();
    bperms.set_mode(0o755);
    std::fs::set_permissions(&bot_script, bperms).expect("chmod");

    let (_h2, t2) = cancel_pair();
    let err = extract_with_ytdlp(
        bot_script.to_str().expect("utf8"),
        "deno",
        "https://www.youtube.com/watch?v=bot123",
        None,
        &YtdlpConfig::default(),
        Some(&transport),
        t2,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("not a bot"));
    let bot_calls: Vec<String> = std::fs::read_to_string(&bot_log)
        .expect("bot log")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(bot_calls.len(), 1, "YouTube must not retry with --impersonate");
    assert!(!transport.host_needs_impersonate("www.youtube.com"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn ytdlp_progress_parser_and_native_download_mock() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;

    let p = parse_ytdlp_progress_line("SMF_PROG|1024|4096|NA|512.7").expect("progress");
    assert_eq!(p.downloaded_bytes, 1024);
    assert_eq!(p.total_bytes, Some(4096));
    assert_eq!(p.speed_bps, 513);

    let p_est = parse_ytdlp_progress_line("SMF_PROG|2048|None|8192|NA").expect("est progress");
    assert_eq!(p_est.downloaded_bytes, 2048);
    assert_eq!(p_est.total_bytes, Some(8192));
    assert_eq!(p_est.speed_bps, 0);
    assert!(parse_ytdlp_progress_line("other line").is_none());

    let dir = std::env::temp_dir().join(format!("smf-yt-native-{}", uuid::Uuid::new_v4()));
    let out_dir = dir.join("out");
    std::fs::create_dir_all(&dir).expect("dir");

    let dl_args: Vec<String> = build_ytdlp_download_args(
        "https://www.youtube.com/watch?v=abc",
        &out_dir,
        "/usr/bin/ffmpeg",
        &YtdlpArgOptions {
            deno_path: "deno",
            force_ipv4: true,
            ..Default::default()
        },
        None,
        false,
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();
    assert!(dl_args.contains(&"--no-simulate".to_owned()));
    assert!(dl_args.contains(&"--no-mtime".to_owned()));
    assert!(dl_args.contains(&"--progress".to_owned()));
    assert!(dl_args.windows(2).any(|w| w == ["--concurrent-fragments", "8"]));
    assert!(dl_args.windows(2).any(|w| w == ["--http-chunk-size", "8M"]));
    assert!(dl_args.windows(2).any(|w| w == ["--buffer-size", "64K"]));
    assert!(dl_args.windows(2).any(|w| w == ["--ffmpeg-location", "/usr/bin/ffmpeg"]));

    let script = dir.join("mock-yt-dl.sh");
    std::fs::write(
        &script,
        format!(
            "#!/usr/bin/env bash\n\
             set -eu\n\
             mkdir -p '{out}'\n\
             echo 'SMF_PROG|512|1024|NA|256' >&2\n\
             echo 'SMF_POST|started'\n\
             printf 'FAKE_VIDEO_DATA' > '{out}/media.mkv'\n\
             echo 'SMF_FILE|{out}/media.mkv'\n",
            out = out_dir.display()
        ),
    )
    .expect("write script");
    let mut perms = std::fs::metadata(&script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");

    let seen_dl = Arc::new(AtomicU64::new(0));
    let seen_remux = Arc::new(AtomicBool::new(false));
    let seen_dl_c = Arc::clone(&seen_dl);
    let seen_remux_c = Arc::clone(&seen_remux);

    let (_h, t) = cancel_pair();
    let result = download_with_ytdlp_native(
        script.to_str().expect("utf8"),
        "deno",
        "ffmpeg",
        "https://www.youtube.com/watch?v=abc",
        &out_dir,
        None,
        &YtdlpConfig::default(),
        None,
        false,
        t,
        Some(Arc::new(move |prog| {
            seen_dl_c.store(prog.downloaded_bytes, Ordering::Relaxed);
        })),
        Some(Arc::new(move || {
            seen_remux_c.store(true, Ordering::Relaxed);
        })),
    )
    .await
    .expect("native download should succeed");

    assert_eq!(result, out_dir.join("media.mkv"));
    assert_eq!(std::fs::read(&result).expect("read"), b"FAKE_VIDEO_DATA");
    assert_eq!(seen_dl.load(Ordering::Relaxed), 512);
    assert!(seen_remux.load(Ordering::Relaxed));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parse_ytdlp_cookies_unquotes_tiktok_tokens_and_enforces_rfc6265() {
    let raw = r#"ttwid=1%7Cabc; Domain=.tiktok.com; Path=/; Secure; Expires=4102444800; Version=1; tt_csrf_token=xyz123; Domain=.tiktok.com; Path=/; Secure; HttpOnly; SameSite=None; tt_chain_token="n5Xnf1HlxcrpCWhjr+M4Ow=="; Domain=.tiktok.com; Path=/; Secure; Expires=Thu, 01 Jan 2099 00:00:00 GMT; escaped="a\054b\"c\\d;e"; Domain=.tiktok.com; Path=/; Secure; old_ck=gone; Domain=.tiktok.com; Path=/; Expires=1577836800"#;

    let parsed = parse_ytdlp_cookies(raw);
    let names: Vec<&str> = parsed.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["ttwid", "tt_csrf_token", "tt_chain_token", "escaped", "old_ck"]
    );

    let chain = parsed
        .iter()
        .find(|c| c.name == "tt_chain_token")
        .expect("tt_chain_token");
    assert_eq!(chain.value, "n5Xnf1HlxcrpCWhjr+M4Ow==");
    assert_eq!(chain.domain, ".tiktok.com");
    assert_eq!(chain.secure, Some(true));
    assert!(chain.expires.is_some_and(|e| e > 4_000_000_000));

    let escaped = parsed
        .iter()
        .find(|c| c.name == "escaped")
        .expect("escaped");
    assert_eq!(escaped.value, "a,b\"c\\d;e");

    let csrf = parsed
        .iter()
        .find(|c| c.name == "tt_csrf_token")
        .expect("tt_csrf_token");
    assert_eq!(csrf.http_only, Some(true));

    let header = build_cookie_header_for_url(
        &parsed,
        "https://v19-webapp-prime.tiktok.com/video/tos/alisg/clip.mp4",
    )
    .expect("matching cookie header");
    assert_eq!(
        header,
        "ttwid=1%7Cabc; tt_csrf_token=xyz123; tt_chain_token=n5Xnf1HlxcrpCWhjr+M4Ow==; escaped=a,b\"c\\de"
    );

    assert!(build_cookie_header_for_url(&parsed, "https://evil.example.com/clip.mp4").is_none());
}

#[test]
fn parse_ytdlp_json_attaches_scoped_cookies_for_tiktok_and_prevents_leakage() {
    let tt_cookie = r#"ttwid=1%7Ctok; Domain=.tiktok.com; Path=/; Secure; Expires=4102444800; tt_chain_token="n5Xnf1HlxcrpCWhjr+M4Ow=="; Domain=.tiktok.com; Path=/; Secure; Expires=4102444800"#;

    // 1. entry.url path
    let single_raw = serde_json::json!({
        "id": "tt1",
        "title": "TT Single",
        "url": "https://v19-webapp-prime.tiktok.com/video/clip.mp4",
        "ext": "mp4",
        "vcodec": "h264",
        "acodec": "aac",
        "cookies": tt_cookie,
        "http_headers": { "Referer": "https://www.tiktok.com/@u/video/1" }
    })
    .to_string();
    let single = parse_ytdlp_json("https://www.tiktok.com/@u/video/1", &single_raw)
        .expect("parse single");
    assert_eq!(
        single.items[0]
            .primary
            .headers
            .get("Cookie")
            .map(String::as_str),
        Some("ttwid=1%7Ctok; tt_chain_token=n5Xnf1HlxcrpCWhjr+M4Ow==")
    );

    // 2. requested_formats path: does NOT leak .tiktok.com cookies to v77.tiktokcdn.com
    let req_raw = serde_json::json!({
        "id": "tt2",
        "title": "TT Split",
        "cookies": tt_cookie,
        "requested_formats": [
            {
                "url": "https://v16-webapp-prime.tiktok.com/v.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "h264",
                "acodec": "none"
            },
            {
                "url": "https://v77.tiktokcdn.com/a.mp3",
                "ext": "mp3",
                "protocol": "https",
                "vcodec": "none",
                "acodec": "mp3"
            }
        ]
    })
    .to_string();
    let req_res =
        parse_ytdlp_json("https://www.tiktok.com/@u/video/2", &req_raw).expect("parse split");
    assert!(req_res.items[0].primary.headers.contains_key("Cookie"));
    assert!(
        !req_res.items[0]
            .audio
            .as_ref()
            .expect("audio")
            .headers
            .contains_key("Cookie")
    );

    // 3. formats fallback path: does NOT leak .tiktok.com cookies to evil.example.com
    let fb_raw = serde_json::json!({
        "id": "tt3",
        "title": "TT Fallback",
        "cookies": tt_cookie,
        "formats": [
            {
                "url": "https://evil.example.com/v.mp4",
                "ext": "mp4",
                "protocol": "https",
                "height": 720,
                "vcodec": "h264",
                "acodec": "aac"
            }
        ]
    })
    .to_string();
    let fb_res =
        parse_ytdlp_json("https://www.tiktok.com/@u/video/3", &fb_raw).expect("parse fb");
    assert!(!fb_res.items[0].primary.headers.contains_key("Cookie"));

    // 4. manifest fallback path attaches scoped cookies
    let man_raw = serde_json::json!({
        "id": "tt4",
        "title": "TT Manifest",
        "formats": [
            {
                "url": "https://v16-webapp-prime.tiktok.com/playlist.m3u8",
                "ext": "mp4",
                "protocol": "m3u8_native",
                "height": 720,
                "vcodec": "h264",
                "acodec": "aac",
                "cookies": tt_cookie
            }
        ]
    })
    .to_string();
    let man_res =
        parse_ytdlp_json("https://www.tiktok.com/@u/video/4", &man_raw).expect("parse manifest");
    assert!(man_res.items[0].primary.headers.contains_key("Cookie"));
}

#[test]
fn parse_ytdlp_json_deprioritizes_tiktok_unplayable_and_watermarked_formats() {
    let raw = r#"{
        "id": "tt_health",
        "title": "TikTok Health",
        "formats": [
            {
                "url": "https://v16-webapp-prime.tiktok.com/bytevc2.mp4",
                "ext": "mp4",
                "protocol": "https",
                "height": 1920,
                "tbr": 5000.0,
                "vcodec": "bytevc2",
                "acodec": "aac",
                "format_note": "UNPLAYABLE"
            },
            {
                "url": "https://v16-webapp-prime.tiktok.com/download.mp4",
                "ext": "mp4",
                "protocol": "https",
                "height": 1920,
                "tbr": 4000.0,
                "vcodec": "h264",
                "acodec": "aac",
                "format_note": "watermarked"
            },
            {
                "url": "https://v16-webapp-prime.tiktok.com/play.mp4",
                "ext": "mp4",
                "protocol": "https",
                "height": 1024,
                "tbr": 1500.0,
                "vcodec": "h264",
                "acodec": "aac"
            }
        ]
    }"#;

    let res = parse_ytdlp_json("https://www.tiktok.com/@u/video/99", raw).expect("parse");
    assert_eq!(
        res.items[0].primary.url,
        "https://v16-webapp-prime.tiktok.com/play.mp4"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn extract_with_ytdlp_handles_missing_impersonate_target_gracefully() {
    use smf_core::downloaders::{TransportConfig, TransportPool};
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("smf-no-cffi-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("dir");

    // 1. Non-TikTok 403 preserves Attempt 1's real error instead of curl_cffi traceback
    let fb_script = dir.join("mock-no-cffi-fb.sh");
    std::fs::write(
        &fb_script,
        "#!/usr/bin/env bash\n\
         if [[ \"$*\" == *\"--impersonate\"* ]]; then\n\
           echo 'yt_dlp.utils.YoutubeDLError: Impersonate target \"chrome\" is not available. Missing dependencies required to support this target.' >&2\n\
           exit 1\n\
         fi\n\
         echo 'ERROR: HTTP Error 403: Forbidden' >&2\n\
         exit 1\n",
    )
    .expect("write fb script");
    let mut perms = std::fs::metadata(&fb_script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fb_script, perms).expect("chmod");

    let transport = TransportPool::new(TransportConfig::default()).expect("transport");
    let (_h1, t1) = cancel_pair();
    let fb_err = extract_with_ytdlp(
        fb_script.to_str().expect("utf8"),
        "deno",
        "https://www.facebook.com/reel/403",
        None,
        &YtdlpConfig::default(),
        Some(&transport),
        t1,
    )
    .await
    .unwrap_err();
    assert!(
        fb_err.to_string().contains("403: Forbidden"),
        "expected Attempt 1 error preserved, got: {fb_err}"
    );
    assert!(!fb_err.to_string().contains("not available"));
    assert!(!transport.host_needs_impersonate("www.facebook.com"));

    // 2. TikTok with cookies retries cookie-less WITHOUT --impersonate chrome and succeeds
    let tt_log = dir.join("tt_calls.log");
    let tt_script = dir.join("mock-no-cffi-tt.sh");
    std::fs::write(
        &tt_script,
        format!(
            "#!/usr/bin/env bash\n\
             echo \"$*\" >> '{log}'\n\
             if [[ \"$*\" == *\"--impersonate\"* ]]; then\n\
               echo 'YoutubeDLError: Impersonate target \"chrome\" is not available' >&2\n\
               exit 1\n\
             fi\n\
             if [[ \"$*\" == *\"--cookies\"* ]]; then\n\
               echo 'ERROR: HTTP Error 403: Forbidden' >&2\n\
               exit 1\n\
             fi\n\
             printf '%s' '{{\"title\":\"tt_no_cffi\",\"ext\":\"mp4\",\"url\":\"https://v16.tiktokcdn.com/ok.mp4\"}}'\n",
            log = tt_log.display(),
        ),
    )
    .expect("write tt script");
    let mut tperms = std::fs::metadata(&tt_script).expect("meta").permissions();
    tperms.set_mode(0o755);
    std::fs::set_permissions(&tt_script, tperms).expect("chmod");

    let cookies = vec![CookieItem {
        domain: ".tiktok.com".to_owned(),
        name: "sid".to_owned(),
        value: "val".to_owned(),
        path: Some("/".to_owned()),
        secure: Some(true),
        expires: Some(4_102_444_800),
        http_only: Some(true),
    }];
    let (_h2, t2) = cancel_pair();
    let tt_res = extract_with_ytdlp(
        tt_script.to_str().expect("utf8"),
        "deno",
        "https://www.tiktok.com/@u/video/123",
        Some(&cookies),
        &YtdlpConfig::default(),
        Some(&transport),
        t2,
    )
    .await
    .expect("tiktok cookieless without impersonate should succeed");
    assert_eq!(tt_res.items[0].filename_stem, "tt_no_cffi");
    assert!(!transport.host_needs_impersonate("www.tiktok.com"));

    let calls: Vec<String> = std::fs::read_to_string(&tt_log)
        .expect("log")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(calls.len(), 3, "expected 3 calls, got: {calls:?}");
    assert!(!calls[0].contains("--impersonate") && calls[0].contains("--cookies"));
    assert!(calls[1].contains("--impersonate chrome") && calls[1].contains("--cookies"));
    assert!(!calls[2].contains("--impersonate") && !calls[2].contains("--cookies"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn build_ytdlp_download_args_impersonates_tiktok_but_not_youtube() {
    let out_dir = std::env::temp_dir().join("smf-tt-dl-args");
    let tt_dl_args: Vec<String> = build_ytdlp_download_args(
        "https://www.tiktok.com/@u/video/1",
        &out_dir,
        "ffmpeg",
        &YtdlpArgOptions {
            deno_path: "deno",
            impersonate: true,
            ..Default::default()
        },
        None,
        false,
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();
    assert!(tt_dl_args.windows(2).any(|w| w == ["--impersonate", "chrome"]));

    let yt_dl_args: Vec<String> = build_ytdlp_download_args(
        "https://www.youtube.com/watch?v=abc",
        &out_dir,
        "ffmpeg",
        &YtdlpArgOptions {
            deno_path: "deno",
            impersonate: true,
            ..Default::default()
        },
        None,
        false,
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();
    assert!(!yt_dl_args.contains(&"--impersonate".to_owned()));
}

#[test]
fn parse_gallery_dl_json_extracts_datajob_errors_and_preserves_partial_items() {
    let err_only = r#"[
        [-1, {"error": "AuthRequired", "message": "authenticated cookies needed to access this profile ('This content isn't available right now')"}]
    ]"#;
    let err = parse_gallery_dl_json("https://www.facebook.com/photo/?fbid=123", err_only)
        .unwrap_err()
        .to_string();
    assert!(err.contains("AuthRequired"), "got: {err}");
    assert!(err.contains("authenticated cookies needed"), "got: {err}");

    let partial = r#"[
        [2, {"title": "Album"}],
        [3, "https://cdn.example.com/1.jpg", {"extension": "jpg"}],
        [-1, {"error": "HttpError", "message": "429 Too Many Requests"}]
    ]"#;
    let res = parse_gallery_dl_json("https://www.instagram.com/p/abc/", partial)
        .expect("partial items should still succeed");
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].primary.url, "https://cdn.example.com/1.jpg");
}

#[tokio::test]
async fn extract_with_gallery_dl_preserves_stderr_on_exit_zero_empty_stdout() {
    use smf_core::extractors::extract_with_gallery_dl;
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("smf-gdl-stderr-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let script_path = dir.join("mock-gallery-dl.sh");
    let script = "#!/usr/bin/env bash\n\
        echo '[tiktok][error] https://www.tiktok.com/@u/photo/123: Region locked - Try downloading with a VPN/proxy connection' >&2\n\
        printf '[]'\n\
        exit 0\n";
    std::fs::write(&script_path, script).expect("write mock");
    let mut perms = std::fs::metadata(&script_path).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).expect("chmod");

    let (_handle, token) = cancel_pair();
    let err = extract_with_gallery_dl(
        script_path.to_str().expect("utf8 path"),
        "https://www.tiktok.com/@u/photo/123",
        None,
        &YtdlpConfig::default(),
        token,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("Region locked"), "got: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn build_gallery_dl_args_supports_ephemeral_cookie_file() {
    let args: Vec<String> = build_gallery_dl_args(
        "https://www.tiktok.com/@u/photo/123",
        Some(Path::new("/tmp/ephemeral.txt")),
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();
    assert_eq!(
        args,
        vec![
            "--resolve-json",
            "--range",
            "1-50",
            "--cookies",
            "/tmp/ephemeral.txt",
            "--",
            "https://www.tiktok.com/@u/photo/123",
        ]
    );
}

#[test]
fn parse_ytdlp_json_collects_identical_tiktok_cdn_mirrors_and_skips_mismatched() {
    let tt_cookie = r#"ttwid=1%7Ctok; Domain=.tiktok.com; Path=/; Secure; Expires=4102444800; tt_chain_token="n5Xnf1HlxcrpCWhjr+M4Ow=="; Domain=.tiktok.com; Path=/; Secure; Expires=4102444800"#;
    let raw = serde_json::json!({
        "id": "tt_mirrors",
        "title": "TikTok Mirrors",
        "format_id": "bytevc1_540p_668450-1",
        "url": "https://v19-webapp-prime.tiktok.com/video/tos/clip.mp4",
        "ext": "mp4",
        "protocol": "https",
        "vcodec": "h265",
        "acodec": "aac",
        "height": 1024,
        "width": 576,
        "filesize": 1_790_611,
        "tbr": 668.4,
        "cookies": tt_cookie,
        "formats": [
            {
                "format_id": "bytevc1_540p_668450-1",
                "url": "https://v19-webapp-prime.tiktok.com/video/tos/clip.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "h265",
                "acodec": "aac",
                "height": 1024,
                "width": 576,
                "filesize": 1_790_611
            },
            {
                "format_id": "bytevc1_540p_668450-0",
                "url": "https://v16-webapp-prime.tiktok.com/video/tos/clip.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "h265",
                "acodec": "aac",
                "height": 1024,
                "width": 576,
                "filesize": 1_790_611,
                "cookies": tt_cookie
            },
            {
                "format_id": "bytevc1_540p_668450-2",
                "url": "https://v16-webapp-prime.tiktok.com/video/tos/dup_host.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "h265",
                "acodec": "aac",
                "height": 1024,
                "width": 576,
                "filesize": 1_790_611
            },
            {
                "format_id": "bytevc1_540p_668450-3",
                "url": "https://v21-webapp-prime.tiktok.com/video/tos/clip.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "h265",
                "acodec": "aac",
                "height": 1024,
                "width": 576,
                "filesize": 1_790_611
            },
            {
                "format_id": "bytevc1_540p_668450-4",
                "url": "https://v23-webapp-prime.tiktok.com/video/tos/clip.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "h265",
                "acodec": "aac",
                "height": 1024,
                "width": 576,
                "filesize": 1_790_611
            },
            {
                "format_id": "download",
                "url": "https://v16m-webapp-prime.tiktok.com/video/tos/wm.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "h265",
                "acodec": "aac",
                "height": 1024,
                "width": 576,
                "filesize": 1_790_611,
                "format_note": "watermarked"
            },
            {
                "format_id": "h264_540p_815015-0",
                "url": "https://v15-webapp-prime.tiktok.com/video/tos/h264.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "h264",
                "acodec": "aac",
                "height": 1024,
                "width": 576,
                "filesize": 1_790_611
            },
            {
                "format_id": "audio",
                "url": "https://v77.tiktokcdn.com/audio.mp3",
                "ext": "mp3",
                "protocol": "https",
                "vcodec": "none",
                "acodec": "mp3"
            }
        ]
    })
    .to_string();

    let res = parse_ytdlp_json("https://www.tiktok.com/@u/video/123", &raw).expect("parse");
    let mirrors = &res.items[0].primary.mirrors;
    assert_eq!(mirrors.len(), 2, "must cap mirrors at 2, got: {mirrors:?}");
    assert_eq!(
        mirrors[0].url,
        "https://v16-webapp-prime.tiktok.com/video/tos/clip.mp4"
    );
    assert_eq!(
        mirrors[0].headers.get("Cookie").map(String::as_str),
        Some("ttwid=1%7Ctok; tt_chain_token=n5Xnf1HlxcrpCWhjr+M4Ow==")
    );
    assert_eq!(
        mirrors[1].url,
        "https://v21-webapp-prime.tiktok.com/video/tos/clip.mp4"
    );
    assert_eq!(
        mirrors[1].headers.get("Cookie").map(String::as_str),
        Some("ttwid=1%7Ctok; tt_chain_token=n5Xnf1HlxcrpCWhjr+M4Ow==")
    );
}

#[test]
fn build_ytdlp_args_uses_muxed_first_format_selector_for_tiktok() {
    let tt_args: Vec<String> = build_ytdlp_args(
        "https://www.tiktok.com/@u/video/1",
        &YtdlpArgOptions {
            deno_path: "deno",
            ..Default::default()
        },
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();
    let f_idx = tt_args.iter().position(|s| s == "-f").expect("-f flag");
    assert_eq!(
        tt_args[f_idx + 1],
        "b[protocol=https]/bv*[protocol=https]+ba[protocol=https]/b"
    );

    let tt_dl_args: Vec<String> = build_ytdlp_download_args(
        "https://www.tiktok.com/@u/video/1",
        Path::new("/tmp/tt"),
        "ffmpeg",
        &YtdlpArgOptions {
            deno_path: "deno",
            ..Default::default()
        },
        None,
        false,
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();
    let df_idx = tt_dl_args.iter().position(|s| s == "-f").expect("-f flag");
    assert_eq!(tt_dl_args[df_idx + 1], "b/bv*+ba");

    let yt_args: Vec<String> = build_ytdlp_args(
        "https://www.youtube.com/watch?v=abc",
        &YtdlpArgOptions {
            deno_path: "deno",
            ..Default::default()
        },
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();
    let yf_idx = yt_args.iter().position(|s| s == "-f").expect("-f flag");
    assert_eq!(
        yt_args[yf_idx + 1],
        "bv*[protocol=https]+ba[protocol=https]/b[protocol=https]/bv*+ba/b"
    );
}

#[test]
fn parse_ytdlp_json_drm_only_entry_classifies_as_drm_protected() {
    use smf_core::ClientSurface;
    use smf_core::UserErrorKind;
    use smf_core::format_app_error;

    let raw = r#"{
        "title": "Protected Stream",
        "formats": [
            {
                "url": "https://cdn.example.com/v.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "avc1",
                "acodec": "mp4a",
                "has_drm": true
            }
        ]
    }"#;

    let err = parse_ytdlp_json("https://www.youtube.com/watch?v=drm123", raw).unwrap_err();
    assert!(matches!(err, AppError::ExternalTool(_)));
    assert!(
        err.to_string().contains("DRM-protected"),
        "unexpected error: {err}"
    );

    let user_err = format_app_error(&err, Some(Platform::Youtube), ClientSurface::Web);
    assert_eq!(user_err.kind, UserErrorKind::DrmProtected);
    assert_eq!(user_err.code, "drm_protected");
    assert!(user_err.message.contains("DRM"));
}

#[test]
fn parse_ytdlp_inspect_json_lists_dedups_and_sorts_video_and_audio_options() {
    let raw = r#"{
        "title": "Sample Multi Format",
        "duration": 185.4,
        "thumbnail": "https://i.ytimg.com/vi/abc/hqdefault.jpg",
        "formats": [
            {
                "format_id": "sb0",
                "protocol": "mhtml",
                "vcodec": "images",
                "acodec": "none",
                "url": "https://i.ytimg.com/sb/0.mhtml"
            },
            {
                "format_id": "18",
                "ext": "mp4",
                "protocol": "https",
                "height": 360,
                "fps": 30,
                "vcodec": "avc1.42001E",
                "acodec": "mp4a.40.2",
                "tbr": 500.0,
                "filesize": 12000000,
                "url": "https://cdn.example.com/360_prog.mp4"
            },
            {
                "format_id": "137",
                "ext": "mp4",
                "protocol": "https",
                "height": 1080,
                "fps": 60,
                "vcodec": "avc1.640028",
                "acodec": "none",
                "tbr": 4200.0,
                "filesize": 95000000,
                "url": "https://cdn.example.com/1080_v.mp4"
            },
            {
                "format_id": "137-hls",
                "ext": "mp4",
                "protocol": "m3u8_native",
                "height": 1080,
                "fps": 60,
                "vcodec": "avc1.640028",
                "acodec": "none",
                "tbr": 4200.0,
                "filesize": 90000000,
                "url": "https://cdn.example.com/1080_v.m3u8"
            },
            {
                "format_id": "248",
                "ext": "webm",
                "protocol": "https",
                "height": 1080,
                "fps": 30,
                "vcodec": "vp9",
                "acodec": "none",
                "tbr": 2600.0,
                "url": "https://cdn.example.com/1080_vp9.webm"
            },
            {
                "format_id": "140",
                "ext": "m4a",
                "protocol": "https",
                "vcodec": "none",
                "acodec": "mp4a.40.2",
                "abr": 128.0,
                "filesize": 3200000,
                "language": "vi",
                "url": "https://cdn.example.com/a128.m4a"
            },
            {
                "format_id": "251",
                "ext": "webm",
                "protocol": "https",
                "vcodec": "none",
                "acodec": "opus",
                "abr": 160.0,
                "filesize": 3800000,
                "url": "https://cdn.example.com/a160.webm"
            }
        ]
    }"#;

    let inspected =
        smf_core::extractors::parse_ytdlp_inspect_json("https://www.youtube.com/watch?v=abc", raw)
            .expect("inspect json");
    assert_eq!(inspected.title.as_deref(), Some("Sample Multi Format"));
    assert_eq!(inspected.platform, Platform::Youtube);
    assert_eq!(inspected.media_kind, MediaKind::Video);
    assert_eq!(inspected.duration_seconds, Some(185.4));
    assert_eq!(
        inspected.video_options.len(),
        2,
        "only highest-quality variant per resolution (1080p and 360p)"
    );
    assert_eq!(inspected.video_options[0].id, "137");
    assert_eq!(inspected.video_options[0].label, "1080p");
    assert_eq!(inspected.video_options[1].id, "18");
    assert!(inspected.video_options[1].has_audio);
    assert_eq!(inspected.video_options[1].label, "360p");
    assert_eq!(inspected.default_video_id.as_deref(), Some("137"));

    assert_eq!(inspected.audio_options.len(), 2);
    assert_eq!(inspected.audio_options[0].id, "251");
    assert_eq!(inspected.audio_options[0].label, "160 kbps");
    assert_eq!(inspected.audio_options[1].id, "140");
    assert_eq!(inspected.audio_options[1].label, "128 kbps · vi");
    assert_eq!(inspected.default_audio_id.as_deref(), Some("251"));

    // Selection: Merged (video + audio)
    let merged = smf_core::extractors::parse_ytdlp_json_with_selection(
        "https://www.youtube.com/watch?v=abc",
        raw,
        &smf_core::extractors::FormatSelection {
            video_format_id: Some("137".to_owned()),
            audio_format_id: Some("140".to_owned()),
            download_mode: smf_core::DownloadMode::Merged,
        },
    )
    .expect("merged");
    assert_eq!(merged.items[0].primary.url, "https://cdn.example.com/1080_v.mp4");
    assert_eq!(
        merged.items[0].audio.as_ref().map(|a| a.url.as_str()),
        Some("https://cdn.example.com/a128.m4a")
    );
    assert_eq!(merged.items[0].output_ext, "mp4");
    assert!(!merged.items[0].strip_audio);

    // Selection: VideoOnly on a progressive format sets strip_audio = true
    let video_only = smf_core::extractors::parse_ytdlp_json_with_selection(
        "https://www.youtube.com/watch?v=abc",
        raw,
        &smf_core::extractors::FormatSelection {
            video_format_id: Some("18".to_owned()),
            audio_format_id: None,
            download_mode: smf_core::DownloadMode::VideoOnly,
        },
    )
    .expect("video only");
    assert_eq!(video_only.items[0].primary.url, "https://cdn.example.com/360_prog.mp4");
    assert_eq!(video_only.items[0].output_ext, "mp4");
    assert!(video_only.items[0].audio.is_none());
    assert!(video_only.items[0].strip_audio);

    // Selection: AudioOnly always outputs mp3
    let audio_only = smf_core::extractors::parse_ytdlp_json_with_selection(
        "https://www.youtube.com/watch?v=abc",
        raw,
        &smf_core::extractors::FormatSelection {
            video_format_id: None,
            audio_format_id: Some("140".to_owned()),
            download_mode: smf_core::DownloadMode::AudioOnly,
        },
    )
    .expect("audio only");
    assert_eq!(audio_only.media_kind, MediaKind::Audio);
    assert_eq!(audio_only.items[0].primary.url, "https://cdn.example.com/a128.m4a");
    assert_eq!(audio_only.items[0].output_ext, "mp3");
    assert!(audio_only.items[0].audio.is_none());

    // Selection: progressive video + separate audio always outputs mp4
    let prog_plus_audio = smf_core::extractors::parse_ytdlp_json_with_selection(
        "https://www.youtube.com/watch?v=abc",
        raw,
        &smf_core::extractors::FormatSelection {
            video_format_id: Some("18".to_owned()),
            audio_format_id: Some("251".to_owned()),
            download_mode: smf_core::DownloadMode::Merged,
        },
    )
    .expect("prog plus audio");
    assert_eq!(prog_plus_audio.items[0].output_ext, "mp4");
    assert_eq!(
        prog_plus_audio.items[0].audio.as_ref().map(|a| a.url.as_str()),
        Some("https://cdn.example.com/a160.webm")
    );

    // Format selector helper
    assert_eq!(
        smf_core::extractors::build_ytdlp_format_selector(
            Platform::Youtube,
            Some(&smf_core::extractors::FormatSelection {
                video_format_id: Some("137".to_owned()),
                audio_format_id: Some("140".to_owned()),
                download_mode: smf_core::DownloadMode::Merged,
            }),
            true,
        ),
        "137+140"
    );
    assert_eq!(
        smf_core::extractors::build_ytdlp_format_selector(
            Platform::Youtube,
            Some(&smf_core::extractors::FormatSelection {
                video_format_id: Some("137".to_owned()),
                audio_format_id: Some("140".to_owned()),
                download_mode: smf_core::DownloadMode::VideoOnly,
            }),
            true,
        ),
        "137"
    );
    assert_eq!(
        smf_core::extractors::build_ytdlp_format_selector(
            Platform::Youtube,
            Some(&smf_core::extractors::FormatSelection {
                video_format_id: Some("137".to_owned()),
                audio_format_id: Some("140".to_owned()),
                download_mode: smf_core::DownloadMode::AudioOnly,
            }),
            true,
        ),
        "140"
    );

    for (mode, native, expected) in [
        (smf_core::DownloadMode::VideoOnly, true, "bv*/b"),
        (
            smf_core::DownloadMode::VideoOnly,
            false,
            "bv*[protocol=https]/bv*/b",
        ),
        (smf_core::DownloadMode::AudioOnly, true, "ba/b"),
        (
            smf_core::DownloadMode::AudioOnly,
            false,
            "ba[protocol=https]/ba/b",
        ),
    ] {
        assert_eq!(
            smf_core::extractors::build_ytdlp_format_selector(
                Platform::Youtube,
                Some(&smf_core::extractors::FormatSelection {
                    video_format_id: None,
                    audio_format_id: None,
                    download_mode: mode,
                }),
                native,
            ),
            expected
        );
    }
}

#[test]
fn decode_cookie_code_parses_valid_smfc1_and_rejects_invalid() {
    let valid = "smfc1:eyJ2IjoxLCJkb21haW4iOiJ5b3V0dWJlLmNvbSIsImNvb2tpZXMiOlt7ImRvbWFpbiI6Ii55b3V0dWJlLmNvbSIsIm5hbWUiOiJTSUQiLCJ2YWx1ZSI6ImFiYzEyMyIsInBhdGgiOiIvIiwic2VjdXJlIjp0cnVlLCJleHBpcmVzIjoxOTAwMDAwMDAwLCJodHRwX29ubHkiOnRydWV9XX0";
    assert!(smf_core::extractors::is_cookie_code(valid));
    assert!(!smf_core::extractors::is_cookie_code("other1:abc"));

    let cookies = smf_core::extractors::decode_cookie_code(valid).expect("decode valid smfc1");
    assert_eq!(cookies.len(), 1);
    assert_eq!(cookies[0].domain, ".youtube.com");
    assert_eq!(cookies[0].name, "SID");
    assert_eq!(cookies[0].value, "abc123");
    assert_eq!(cookies[0].path.as_deref(), Some("/"));
    assert_eq!(cookies[0].secure, Some(true));
    assert_eq!(cookies[0].expires, Some(1_900_000_000));
    assert_eq!(cookies[0].http_only, Some(true));

    // Reject missing prefix, empty payload, bad base64, empty cookies list.
    assert!(smf_core::extractors::decode_cookie_code("not-a-code").is_err());
    assert!(smf_core::extractors::decode_cookie_code("smfc1:").is_err());
    assert!(smf_core::extractors::decode_cookie_code("smfc1:!!!").is_err());
    // {"cookies":[]}
    assert!(smf_core::extractors::decode_cookie_code("smfc1:eyJjb29raWVzIjpbXX0").is_err());

    let multi = vec![
        CookieItem {
            domain: ".youtube.com".to_owned(),
            name: "SID".to_owned(),
            value: "1".to_owned(),
            path: Some("/".to_owned()),
            secure: Some(true),
            expires: None,
            http_only: Some(true),
        },
        CookieItem {
            domain: "www.youtube.com".to_owned(),
            name: "YSC".to_owned(),
            value: "2".to_owned(),
            path: Some("/".to_owned()),
            secure: Some(true),
            expires: None,
            http_only: Some(true),
        },
        CookieItem {
            domain: ".tiktok.com".to_owned(),
            name: "ttwid".to_owned(),
            value: "3".to_owned(),
            path: Some("/".to_owned()),
            secure: Some(true),
            expires: None,
            http_only: Some(true),
        },
        CookieItem {
            domain: "www.vimeo.com".to_owned(),
            name: "vuid".to_owned(),
            value: "4".to_owned(),
            path: Some("/".to_owned()),
            secure: Some(true),
            expires: None,
            http_only: Some(false),
        },
    ];
    assert_eq!(
        smf_core::extractors::summarize_cookies_by_domain(&multi),
        vec![
            "youtube.com".to_owned(),
            "tiktok.com".to_owned(),
            "vimeo.com".to_owned(),
        ]
    );
}

#[tokio::test]
async fn ytdlp_config_cookies_are_passed_via_ephemeral_cookie_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = std::env::temp_dir().join(format!("smf-cfg-cookie-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let script = dir.join("fake-ytdlp.sh");
    let captured_cookie = dir.join("captured-cookie.txt");
    std::fs::write(
        &script,
        format!(
            "#!/usr/bin/env bash\n\
             prev=\"\"\n\
             for arg in \"$@\"; do\n\
               if [[ \"$prev\" == \"--cookies\" ]]; then\n\
                 cp \"$arg\" \"{}\"\n\
               fi\n\
               prev=\"$arg\"\n\
             done\n\
             printf '%s\\n' '{{\"id\":\"v1\",\"title\":\"ok\",\"url\":\"https://cdn.example.com/v.mp4\",\"ext\":\"mp4\"}}'\n",
            captured_cookie.display()
        ),
    )
    .expect("write script");
    let mut perms = std::fs::metadata(&script).expect("stat").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");

    let cfg = YtdlpConfig {
        cookies: Some(vec![CookieItem {
            domain: ".youtube.com".to_owned(),
            name: "SID".to_owned(),
            value: "secret-sid".to_owned(),
            path: Some("/".to_owned()),
            secure: Some(true),
            expires: Some(1_900_000_000),
            http_only: Some(true),
        }]),
        ..Default::default()
    };

    let (_, cancel) = smf_core::core::cancel::cancel_pair();
    let res = smf_core::extractors::extract_with_ytdlp(
        &script.to_string_lossy(),
        "deno",
        "https://www.youtube.com/watch?v=abc",
        None,
        &cfg,
        None,
        cancel,
    )
    .await
    .expect("extract with cfg cookies");

    assert_eq!(res.items.len(), 1);
    let dumped = std::fs::read_to_string(&captured_cookie).expect("read captured cookie");
    assert!(dumped.contains("# Netscape HTTP Cookie File"));
    assert!(dumped.contains(".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSID\tsecret-sid"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parse_gallery_dl_json_marks_manifests_for_ffmpeg() {
    let raw = r#"[
        [2, {"title": "GDL Streams"}],
        [3, "https://cdn.example.com/video/master.m3u8?token=1", {"extension": "m3u8"}],
        [3, "https://cdn.example.com/video/stream.mpd#frag", {"extension": "bin"}],
        [3, "https://cdn.example.com/audio/stream.m3u8?t=2", {"extension": "m4a"}]
    ]"#;
    let res = parse_gallery_dl_json("https://www.instagram.com/p/stream/", raw).expect("manifests");
    assert_eq!(res.media_kind, MediaKind::Album);
    assert_eq!(res.items.len(), 3);

    for (idx, (expected_kind, expected_ext)) in [
        (MediaKind::Video, "mp4"),
        (MediaKind::Video, "mp4"),
        (MediaKind::Audio, "m4a"),
    ]
    .into_iter()
    .enumerate()
    {
        let item = &res.items[idx];
        assert_eq!(item.kind, expected_kind, "idx={idx}");
        assert_eq!(item.primary.delivery, TrackDelivery::ManifestFfmpeg, "idx={idx}");
        assert_eq!(item.primary.ext, expected_ext, "idx={idx}");
        assert_eq!(item.output_ext, expected_ext, "idx={idx}");
    }
}

#[test]
fn ytdlp_parsers_reject_active_and_upcoming_live_but_allow_vod() {
    use smf_core::core::models::DownloadMode;
    use smf_core::extractors::FormatSelection;
    use smf_core::extractors::is_live_stream_error;
    use smf_core::extractors::parse_ytdlp_inspect_json;
    use smf_core::extractors::parse_ytdlp_json_with_selection;

    let sel = FormatSelection {
        video_format_id: None,
        audio_format_id: None,
        download_mode: DownloadMode::Merged,
    };

    let blocked_payloads = [
        r#"{"title":"Live","is_live":true,"url":"https://cdn.example.com/a.mp4","ext":"mp4"}"#,
        r#"{"title":"Live","live_status":"is_live","url":"https://cdn.example.com/a.mp4","ext":"mp4"}"#,
        r#"{"title":"Soon","live_status":"is_upcoming","url":"https://cdn.example.com/a.mp4","ext":"mp4"}"#,
        r#"{"title":"Mix","entries":[{"id":"1","is_live":true,"url":"https://cdn.example.com/a.mp4","ext":"mp4"}]}"#,
        r#"{"title":"Mix","entries":[{"id":"1","live_status":"is_upcoming","url":"https://cdn.example.com/a.mp4","ext":"mp4"}]}"#,
    ];

    for payload in blocked_payloads {
        let e1 = parse_ytdlp_json("https://www.youtube.com/watch?v=live1", payload).unwrap_err();
        assert!(is_live_stream_error(&e1), "parse_ytdlp_json err={e1:?}");

        let e2 =
            parse_ytdlp_inspect_json("https://www.youtube.com/watch?v=live1", payload).unwrap_err();
        assert!(is_live_stream_error(&e2), "inspect err={e2:?}");

        let e3 =
            parse_ytdlp_json_with_selection("https://www.youtube.com/watch?v=live1", payload, &sel)
                .unwrap_err();
        assert!(is_live_stream_error(&e3), "selection err={e3:?}");
    }

    for status in ["was_live", "post_live", "not_live"] {
        let vod = format!(
            r#"{{"title":"VOD","live_status":"{status}","is_live":false,"url":"https://cdn.example.com/vod.mp4","ext":"mp4","format_id":"18","vcodec":"h264","acodec":"aac"}}"#
        );
        let r1 = parse_ytdlp_json("https://www.youtube.com/watch?v=vod1", &vod)
            .expect("vod parse_ytdlp_json");
        assert_eq!(r1.items.len(), 1);
        let r2 = parse_ytdlp_inspect_json("https://www.youtube.com/watch?v=vod1", &vod)
            .expect("vod inspect");
        assert_eq!(r2.media_kind, MediaKind::Video);
        let r3 = parse_ytdlp_json_with_selection("https://www.youtube.com/watch?v=vod1", &vod, &sel)
            .expect("vod selection");
        assert_eq!(r3.items.len(), 1);
    }
}

#[test]
fn parse_ytdlp_json_with_selection_preserves_all_entries_for_multi_entry_carousel() {
    use smf_core::core::models::DownloadMode;
    use smf_core::extractors::FormatSelection;
    use smf_core::extractors::parse_ytdlp_json_with_selection;

    let raw = r#"{
        "title": "Carousel",
        "entries": [
            {
                "id": "e1",
                "title": "Clip One",
                "requested_formats": [
                    {"url": "https://cdn.example.com/v1.mp4", "ext": "mp4", "vcodec": "h264", "acodec": "none"},
                    {"url": "https://cdn.example.com/a1.m4a", "ext": "m4a", "vcodec": "none", "acodec": "mp4a"}
                ]
            },
            {
                "id": "e2",
                "title": "Photo Two",
                "url": "https://cdn.example.com/p2.jpg",
                "ext": "jpg"
            },
            {
                "id": "e3",
                "title": "Clip Three",
                "url": "https://cdn.example.com/v3.webm",
                "ext": "webm",
                "vcodec": "vp9",
                "acodec": "opus"
            }
        ]
    }"#;

    let merged = parse_ytdlp_json_with_selection(
        "https://www.instagram.com/p/multi/",
        raw,
        &FormatSelection {
            download_mode: DownloadMode::Merged,
            ..Default::default()
        },
    )
    .expect("merged multi");
    assert_eq!(merged.media_kind, MediaKind::Album);
    assert_eq!(merged.items.len(), 3);
    assert_eq!(merged.items[0].filename_stem, "Clip_One_01");
    assert_eq!(merged.items[0].output_ext, "mp4");
    assert!(merged.items[0].audio.is_some());
    assert_eq!(merged.items[1].kind, MediaKind::Image);
    assert_eq!(merged.items[1].filename_stem, "Photo_Two_02");
    assert_eq!(merged.items[2].filename_stem, "Clip_Three_03");
    assert_eq!(merged.items[2].output_ext, "mp4");

    let audio_only = parse_ytdlp_json_with_selection(
        "https://www.instagram.com/p/multi/",
        raw,
        &FormatSelection {
            download_mode: DownloadMode::AudioOnly,
            ..Default::default()
        },
    )
    .expect("audio multi");
    assert_eq!(audio_only.media_kind, MediaKind::Album);
    assert_eq!(audio_only.items.len(), 3);
    assert_eq!(audio_only.items[0].kind, MediaKind::Audio);
    assert_eq!(audio_only.items[0].output_ext, "mp3");
    assert_eq!(
        audio_only.items[0].primary.url,
        "https://cdn.example.com/a1.m4a"
    );
    assert!(audio_only.items[0].audio.is_none());
    assert_eq!(audio_only.items[1].kind, MediaKind::Image);
    assert_eq!(audio_only.items[1].output_ext, "jpg");
    assert_eq!(audio_only.items[2].kind, MediaKind::Audio);
    assert_eq!(audio_only.items[2].output_ext, "mp3");
}

#[test]
fn build_ytdlp_download_args_handles_force_keyframes_and_youtube_lang_sort() {
    let yt_args: Vec<String> = build_ytdlp_download_args(
        "https://www.youtube.com/clip/UgkxExample",
        Path::new("/tmp/yt"),
        "ffmpeg",
        &YtdlpArgOptions {
            deno_path: "deno",
            ..Default::default()
        },
        None,
        true,
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();
    assert!(yt_args.windows(2).any(|w| w == ["-S", "lang"]));
    assert!(yt_args.contains(&"--force-keyframes-at-cuts".to_owned()));

    let tt_args: Vec<String> = build_ytdlp_download_args(
        "https://www.tiktok.com/@u/video/1",
        Path::new("/tmp/tt"),
        "ffmpeg",
        &YtdlpArgOptions {
            deno_path: "deno",
            ..Default::default()
        },
        None,
        false,
    )
    .into_iter()
    .map(|s| s.to_string_lossy().into_owned())
    .collect();
    assert!(!tt_args.windows(2).any(|w| w == ["-S", "lang"]));
    assert!(!tt_args.contains(&"--force-keyframes-at-cuts".to_owned()));
}

#[test]
fn parse_ytdlp_json_marks_clip_sections_for_native_keyframe_cuts() {
    use smf_core::core::models::DownloadMode;
    use smf_core::extractors::FormatSelection;
    use smf_core::extractors::parse_ytdlp_json_with_selection;

    let clip_raw = r#"{
        "title": "Highlight Clip",
        "section_start": 12.5,
        "section_end": 42.0,
        "formats": [
            {
                "format_id": "137",
                "url": "https://rr1.googlevideo.com/v1080.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "avc1.640028",
                "acodec": "none",
                "height": 1080
            },
            {
                "format_id": "140",
                "url": "https://rr1.googlevideo.com/a128.m4a",
                "ext": "m4a",
                "protocol": "https",
                "vcodec": "none",
                "acodec": "mp4a.40.2",
                "abr": 128.0
            }
        ]
    }"#;

    let parsed =
        parse_ytdlp_json("https://www.youtube.com/clip/UgkxClip", clip_raw).expect("clip parse");
    assert!(parsed.items[0].requires_ytdlp_downloader);
    assert!(parsed.items[0].force_keyframes_at_cuts);
    assert_eq!(parsed.items[0].primary.vcodec.as_deref(), Some("avc1.640028"));

    let selected = parse_ytdlp_json_with_selection(
        "https://www.youtube.com/clip/UgkxClip",
        clip_raw,
        &FormatSelection {
            video_format_id: Some("137".to_owned()),
            audio_format_id: Some("140".to_owned()),
            download_mode: DownloadMode::Merged,
        },
    )
    .expect("clip selection parse");
    assert!(selected.items[0].requires_ytdlp_downloader);
    assert!(selected.items[0].force_keyframes_at_cuts);
    assert_eq!(
        selected.items[0].primary.vcodec.as_deref(),
        Some("avc1.640028")
    );
}

#[test]
fn parse_ytdlp_audio_dubbing_preserves_languages_labels_and_prefers_original() {
    use smf_core::extractors::parse_ytdlp_inspect_json;

    let raw = r#"{
        "title": "Dubbed Video",
        "formats": [
            {
                "format_id": "137",
                "url": "https://rr1.googlevideo.com/v1080.mp4",
                "ext": "mp4",
                "protocol": "https",
                "vcodec": "avc1.640028",
                "acodec": "none",
                "height": 1080
            },
            {
                "format_id": "140-desc",
                "url": "https://rr1.googlevideo.com/a_desc.m4a",
                "ext": "m4a",
                "protocol": "https",
                "vcodec": "none",
                "acodec": "mp4a.40.2",
                "abr": 128.0,
                "tbr": 128.0,
                "language": "en-US",
                "language_preference": -10,
                "format_note": "English (US) descriptive"
            },
            {
                "format_id": "140-vi",
                "url": "https://rr1.googlevideo.com/a_vi.m4a",
                "ext": "m4a",
                "protocol": "https",
                "vcodec": "none",
                "acodec": "mp4a.40.2",
                "abr": 128.0,
                "tbr": 128.0,
                "language": "vi",
                "language_preference": -1,
                "format_note": "Vietnamese dubbed"
            },
            {
                "format_id": "140-en",
                "url": "https://rr1.googlevideo.com/a_en.m4a",
                "ext": "m4a",
                "protocol": "https",
                "vcodec": "none",
                "acodec": "mp4a.40.2",
                "abr": 128.0,
                "tbr": 128.0,
                "language": "en-US",
                "language_preference": 10,
                "format_note": "English (US) original"
            }
        ]
    }"#;

    let inspected =
        parse_ytdlp_inspect_json("https://www.youtube.com/watch?v=dub1", raw).expect("inspect");
    assert_eq!(inspected.audio_options.len(), 3);
    assert_eq!(inspected.default_audio_id.as_deref(), Some("140-en"));
    assert_eq!(inspected.audio_options[0].id, "140-en");
    assert_eq!(
        inspected.audio_options[0].label,
        "128 kbps · en-US (Original)"
    );
    assert_eq!(inspected.audio_options[1].id, "140-vi");
    assert_eq!(inspected.audio_options[1].label, "128 kbps · vi");
    assert_eq!(inspected.audio_options[2].id, "140-desc");
    assert_eq!(
        inspected.audio_options[2].label,
        "128 kbps · en-US (Descriptive)"
    );

    let fallback =
        parse_ytdlp_json("https://www.youtube.com/watch?v=dub1", raw).expect("fallback");
    assert_eq!(
        fallback.items[0].audio.as_ref().map(|a| a.url.as_str()),
        Some("https://rr1.googlevideo.com/a_en.m4a")
    );
    assert_eq!(
        fallback.items[0]
            .audio
            .as_ref()
            .and_then(|a| a.acodec.as_deref()),
        Some("mp4a.40.2")
    );
}

#[test]
fn parse_gallery_dl_json_instagram_avatar_uses_username_avatar_stem() {
    let raw = r#"[
        [2, {"category": "instagram", "subcategory": "avatar", "username": "nasa"}],
        [3, "https://scontent.cdninstagram.com/v/t51.2885-19/12345678_987654321_n.jpg", {"category": "instagram", "subcategory": "avatar", "username": "nasa", "filename": "12345678_987654321_n", "extension": "jpg"}]
    ]"#;
    let res =
        parse_gallery_dl_json("https://www.instagram.com/nasa/avatar/", raw).expect("avatar parse");
    assert_eq!(res.platform, Platform::Instagram);
    assert_eq!(res.media_kind, MediaKind::Image);
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].kind, MediaKind::Image);
    assert_eq!(res.items[0].filename_stem, "nasa_avatar");
}

#[test]
fn parse_ytdlp_inspect_json_selects_non_heic_thumbnail_fallbacks_headers_and_cookies() {
    let raw = r#"{
        "title": "TikTok Clip",
        "duration": 25.0,
        "http_headers": {
            "User-Agent": "CustomUA/1.0",
            "Accept-Encoding": "gzip, deflate"
        },
        "cookies": "ttwid=abc123; Domain=.tiktokcdn.com; Path=/",
        "thumbnail": "https://p16.tiktokcdn.com/cover.heic?x=1",
        "thumbnails": [
            {"id": "sb0", "url": "https://p16.tiktokcdn.com/storyboard.jpg"},
            {"id": "low", "url": "https://p16.tiktokcdn.com/low.webp"},
            {"id": "origin", "url": "https://p16.tiktokcdn.com/origin.jpg", "http_headers": {"X-Thumb": "yes"}},
            {"id": "heic", "url": "https://p16.tiktokcdn.com/cover.heic?x=1"}
        ],
        "formats": [
            {
                "format_id": "v1",
                "ext": "mp4",
                "protocol": "https",
                "height": 1080,
                "vcodec": "h264",
                "acodec": "aac",
                "url": "https://v16.tiktokcdn.com/video.mp4"
            }
        ]
    }"#;

    let inspected = smf_core::extractors::parse_ytdlp_inspect_json(
        "https://www.tiktok.com/@creator/video/12345",
        raw,
    )
    .expect("inspect tiktok");

    assert_eq!(
        inspected.thumbnail_url.as_deref(),
        Some("https://p16.tiktokcdn.com/origin.jpg")
    );
    assert_eq!(
        inspected.thumbnail_fallback_urls,
        vec![
            "https://p16.tiktokcdn.com/low.webp".to_owned(),
            "https://p16.tiktokcdn.com/cover.heic?x=1".to_owned(),
        ]
    );
    assert_eq!(
        inspected
            .thumbnail_headers
            .get("User-Agent")
            .map(String::as_str),
        Some("CustomUA/1.0")
    );
    assert_eq!(
        inspected
            .thumbnail_headers
            .get("Referer")
            .map(String::as_str),
        Some("https://www.tiktok.com/@creator/video/12345")
    );
    assert_eq!(
        inspected.thumbnail_headers.get("Cookie").map(String::as_str),
        Some("ttwid=abc123")
    );
    assert_eq!(
        inspected
            .thumbnail_headers
            .get("X-Thumb")
            .map(String::as_str),
        Some("yes")
    );

    // Fallback to thumbnails[] (reversed) when top-level thumbnail is absent
    let no_top_raw = r#"{
        "title": "YT No Top Thumb",
        "thumbnails": [
            {"id": "0", "url": "https://i.ytimg.com/vi/z/default.jpg"},
            {"id": "1", "url": "https://i.ytimg.com/vi/z/sddefault.jpg"},
            {"id": "2", "url": "https://i.ytimg.com/vi/z/maxresdefault.jpg"}
        ],
        "formats": [
            {"format_id": "18", "ext": "mp4", "protocol": "https", "height": 360, "vcodec": "h264", "acodec": "aac", "url": "https://rr1.googlevideo.com/v.mp4"}
        ]
    }"#;
    let yt = smf_core::extractors::parse_ytdlp_inspect_json(
        "https://www.youtube.com/watch?v=z",
        no_top_raw,
    )
    .expect("inspect yt");
    assert_eq!(
        yt.thumbnail_url.as_deref(),
        Some("https://i.ytimg.com/vi/z/maxresdefault.jpg")
    );
    assert_eq!(
        yt.thumbnail_fallback_urls,
        vec![
            "https://i.ytimg.com/vi/z/sddefault.jpg".to_owned(),
            "https://i.ytimg.com/vi/z/default.jpg".to_owned(),
        ]
    );
}

#[test]
fn parse_gallery_dl_json_extracts_thumbnails_for_image_album_and_video_only() {
    let single_raw = r#"[
        [2, {"title": "Solo"}],
        [3, "https://cdn.example.com/solo.jpg", {"extension": "jpg", "_http_headers": {"User-Agent": "GdlUA"}}]
    ]"#;
    let single =
        parse_gallery_dl_json("https://www.instagram.com/p/solo/", single_raw).expect("single");
    assert_eq!(
        single.thumbnail_url.as_deref(),
        Some("https://cdn.example.com/solo.jpg")
    );
    assert_eq!(
        single.thumbnail_headers.get("User-Agent").map(String::as_str),
        Some("GdlUA")
    );
    assert_eq!(
        single.thumbnail_headers.get("Referer").map(String::as_str),
        Some("https://www.instagram.com/p/solo/")
    );

    let mixed_raw = r#"[
        [2, {"title": "Mixed"}],
        [3, "https://cdn.example.com/vid.mp4", {"extension": "mp4", "display_url": "https://cdn.example.com/vid_poster.jpg"}],
        [3, "https://cdn.example.com/slide1.jpg", {"extension": "jpg"}]
    ]"#;
    let mixed =
        parse_gallery_dl_json("https://www.instagram.com/p/mix/", mixed_raw).expect("mixed");
    assert_eq!(
        mixed.thumbnail_url.as_deref(),
        Some("https://cdn.example.com/slide1.jpg")
    );

    let video_only_raw = r#"[
        [2, {"title": "VidOnly"}],
        [3, "https://cdn.example.com/vid.mp4", {"extension": "mp4", "video": {"originCover": "https://cdn.example.com/origin_cover.webp"}}]
    ]"#;
    let vid_only =
        parse_gallery_dl_json("https://www.tiktok.com/@u/video/1", video_only_raw)
            .expect("video only");
    assert_eq!(
        vid_only.thumbnail_url.as_deref(),
        Some("https://cdn.example.com/origin_cover.webp")
    );
}
