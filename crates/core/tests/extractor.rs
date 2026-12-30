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
use smf_core::extractors::build_cookie_header_for_url;
use smf_core::extractors::cookies::format_netscape_cookies;
use smf_core::extractors::extract_direct;
use smf_core::extractors::extract_with_ytdlp;
use smf_core::extractors::gallery_dl::build_gallery_dl_args;
use smf_core::extractors::parse_gallery_dl_json;
use smf_core::extractors::parse_ytdlp_json;
use smf_core::extractors::sanitize_filename;
use smf_core::extractors::types::choose_remux_container;
use smf_core::extractors::types::infer_extension_from_url;
use smf_core::extractors::ytdlp::build_ytdlp_args;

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
        delivery: TrackDelivery::DirectHttp,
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
        delivery: TrackDelivery::DirectHttp,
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
        delivery: TrackDelivery::DirectHttp,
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
        delivery: TrackDelivery::DirectHttp,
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
            delivery: TrackDelivery::DirectHttp,
            headers: HashMap::new(),
        },
        DirectMediaItem {
            url: "https://cdn.example.com/2.jpg".to_owned(),
            audio_url: None,
            filename_hint: None,
            media_kind: MediaKind::Image,
            delivery: TrackDelivery::DirectHttp,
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
fn extract_direct_routes_hls_and_dash_manifests_to_ffmpeg() {
    let hls_by_ext = DirectMediaItem {
        url: "https://cdn.example.com/live/master.m3u8?token=abc".to_owned(),
        audio_url: None,
        filename_hint: None,
        media_kind: MediaKind::Video,
        delivery: TrackDelivery::DirectHttp,
        headers: HashMap::from([("Referer".to_owned(), "https://example.com/".to_owned())]),
    };
    let res_hls = extract_direct("https://example.com/watch", Some("Stream".to_owned()), vec![hls_by_ext])
        .expect("hls direct");
    assert_eq!(res_hls.items[0].primary.delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(res_hls.items[0].output_ext, "mp4");
    assert_eq!(res_hls.items[0].audio, None);

    let dash_by_flag = DirectMediaItem {
        url: "https://cdn.example.com/stream/playlist?id=1".to_owned(),
        audio_url: None,
        filename_hint: None,
        media_kind: MediaKind::Video,
        delivery: TrackDelivery::ManifestFfmpeg,
        headers: HashMap::new(),
    };
    let res_dash = extract_direct("https://example.com/watch", None, vec![dash_by_flag])
        .expect("dash flag");
    assert_eq!(res_dash.items[0].primary.delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(res_dash.items[0].output_ext, "mp4");

    let audio_hls = DirectMediaItem {
        url: "https://cdn.example.com/audio/stream.m3u8".to_owned(),
        audio_url: None,
        filename_hint: None,
        media_kind: MediaKind::Audio,
        delivery: TrackDelivery::ManifestFfmpeg,
        headers: HashMap::new(),
    };
    let res_audio = extract_direct("https://example.com/listen", None, vec![audio_hls])
        .expect("audio hls");
    assert_eq!(res_audio.items[0].kind, MediaKind::Audio);
    assert_eq!(res_audio.items[0].primary.delivery, TrackDelivery::ManifestFfmpeg);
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
    let without = build_ytdlp_args("https://www.tiktok.com/@a/video/1", "deno", None, false);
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
    assert_eq!(without_strs[without_strs.len() - 2], "--");
    assert_eq!(
        without_strs[without_strs.len() - 1],
        "https://www.tiktok.com/@a/video/1"
    );

    let with_cookie = build_ytdlp_args(
        "https://www.facebook.com/reel/1",
        "/usr/local/bin/deno",
        Some(Path::new("/tmp/cookies.txt")),
        true,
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
            "--dump-json",
            "--no-download",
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
    use smf_core::extractors::extract_with_ytdlp_with_hints;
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
    extract_with_ytdlp_with_hints(
        script_path.to_str().expect("utf8"),
        "deno",
        "https://www.tiktok.com/@a/video/1",
        None,
        Some(&transport),
        t1,
    )
    .await
    .expect("call 1 should succeed on attempt 2");
    assert!(transport.host_needs_impersonate("www.tiktok.com"));

    // Call 2: jumps straight to --impersonate chrome on Attempt 1 (only 1 call added).
    let (_h2, t2) = cancel_pair();
    extract_with_ytdlp_with_hints(
        script_path.to_str().expect("utf8"),
        "deno",
        "https://www.tiktok.com/@a/video/2",
        None,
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
