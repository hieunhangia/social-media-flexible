use smf_core::AppError;
use smf_core::core::models::{MediaKind, TrackDelivery};
use smf_core::storage::{FileStorage, LocalFileStorage};
use smf_core::tools::{
    APP_DATA_SUBDIR, TOOLS_SUBDIR, bundled_tool_path_in_dir, platform_exe_name,
};
use smf_core::url_input::{build_direct_item_from_url, build_job_input_from_url};
use uuid::Uuid;

#[test]
fn build_job_input_from_url_classifies_direct_manifest_and_page_urls() {
    let hls = build_job_input_from_url(
        "https://cdn.example.com/live/master.m3u8?tok=1#top",
        None,
        Some("https://example.com/watch".to_owned()),
        Some("https://example.com".to_owned()),
    )
    .expect("hls");
    assert_eq!(hls.referer.as_deref(), Some("https://example.com/watch"));
    assert_eq!(hls.origin.as_deref(), Some("https://example.com"));
    let hls_items = hls.direct_items.expect("direct hls");
    assert_eq!(hls_items[0].delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(hls_items[0].media_kind, MediaKind::Video);
    assert_eq!(
        hls_items[0].headers.get("Referer").map(String::as_str),
        Some("https://example.com/watch")
    );
    assert_eq!(
        hls_items[0].headers.get("Origin").map(String::as_str),
        Some("https://example.com")
    );

    let mpd = build_job_input_from_url(
        "https://cdn.example.com/live/manifest.mpd?sig=2",
        Some("DASH Stream".to_owned()),
        None,
        None,
    )
    .expect("mpd");
    assert_eq!(mpd.title.as_deref(), Some("DASH Stream"));
    let mpd_items = mpd.direct_items.expect("direct mpd");
    assert_eq!(mpd_items[0].delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(mpd_items[0].media_kind, MediaKind::Video);
    assert!(mpd_items[0].headers.is_empty());

    let mp4 = build_job_input_from_url(
        "https://cdn.example.com/v/clip.mp4?sig=abc",
        None,
        Some("javascript:alert(1)".to_owned()),
        Some("   ".to_owned()),
    )
    .expect("mp4");
    assert!(mp4.referer.is_none());
    assert!(mp4.origin.is_none());
    let mp4_items = mp4.direct_items.expect("direct mp4");
    assert_eq!(mp4_items[0].delivery, TrackDelivery::DirectHttp);
    assert_eq!(mp4_items[0].media_kind, MediaKind::Video);
    assert!(mp4_items[0].headers.is_empty());

    let audio = build_job_input_from_url(
        "https://cdn.example.com/a/track.m4a",
        None,
        Some("ftp://invalid".to_owned()),
        None,
    )
    .expect("audio");
    let audio_items = audio.direct_items.expect("direct audio");
    assert_eq!(audio_items[0].delivery, TrackDelivery::DirectHttp);
    assert_eq!(audio_items[0].media_kind, MediaKind::Audio);
    assert!(audio_items[0].headers.is_empty());

    let image = build_job_input_from_url("https://cdn.example.com/i/photo.webp", None, None, None)
        .expect("image");
    let image_items = image.direct_items.expect("direct image");
    assert_eq!(image_items[0].delivery, TrackDelivery::DirectHttp);
    assert_eq!(image_items[0].media_kind, MediaKind::Image);

    let page = build_job_input_from_url(
        "https://www.tiktok.com/@user/video/123",
        None,
        Some("https://www.tiktok.com".to_owned()),
        Some("https://www.tiktok.com".to_owned()),
    )
    .expect("page");
    assert!(page.direct_items.is_none());
    assert_eq!(page.referer.as_deref(), Some("https://www.tiktok.com"));
    assert_eq!(page.origin.as_deref(), Some("https://www.tiktok.com"));

    assert!(matches!(
        build_job_input_from_url("   ", None, None, None),
        Err(AppError::BadRequest(msg)) if msg == "URL cannot be empty"
    ));
    assert!(matches!(
        build_job_input_from_url("smf1:eyJzb3VyY2VfdXJsIjoiaHR0cHM6Ly9leGFtcGxlLmNvbSJ9", None, None, None),
        Err(AppError::BadRequest(_))
    ));
    assert!(matches!(
        build_job_input_from_url("ftp://cdn.example.com/video.mp4", None, None, None),
        Err(AppError::BadRequest(_))
    ));
}

#[test]
fn build_direct_item_from_url_filters_headers_and_extensions() {
    assert!(build_direct_item_from_url("smf1:abc", None, None).is_none());
    assert!(build_direct_item_from_url("https://www.youtube.com/watch?v=123", None, None).is_none());

    let item = build_direct_item_from_url(
        "https://cdn.example.com/live/index.m3u8?token=abc#top",
        Some(" https://example.com/player "),
        Some("https://example.com"),
    )
    .expect("manifest item");
    assert_eq!(item.delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(item.media_kind, MediaKind::Video);
    assert_eq!(
        item.headers.get("Referer").map(String::as_str),
        Some("https://example.com/player")
    );
    assert_eq!(
        item.headers.get("Origin").map(String::as_str),
        Some("https://example.com")
    );

    let stripped = build_direct_item_from_url(
        "https://cdn.example.com/v/file.mp4",
        Some("javascript:alert(1)"),
        Some("ftp://example.com"),
    )
    .expect("mp4 item");
    assert!(stripped.headers.is_empty());
}

#[tokio::test]
async fn commit_file_unique_deduplicates_collisions() {
    let base = std::env::temp_dir().join(format!("smf-core-unique-{}", Uuid::new_v4()));
    let work = base.join("work");
    let storage_dir = base.join("files");
    std::fs::create_dir_all(&work).expect("work");
    let storage = LocalFileStorage::new(storage_dir.clone());
    storage.init().await.expect("init");

    let src1 = work.join("s1.mp4");
    let src2 = work.join("s2.mp4");
    let src3 = work.join("s3.mp4");
    std::fs::write(&src1, b"ONE").expect("w1");
    std::fs::write(&src2, b"TWO").expect("w2");
    std::fs::write(&src3, b"THREE").expect("w3");

    let (k1, _) = storage.commit_file_unique("video.mp4", &src1).await.expect("c1");
    let (k2, _) = storage.commit_file_unique("video.mp4", &src2).await.expect("c2");
    let (k3, _) = storage.commit_file_unique("video.mp4", &src3).await.expect("c3");
    assert_eq!(k1, "video.mp4");
    assert_eq!(k2, "video (2).mp4");
    assert_eq!(k3, "video (3).mp4");

    assert_eq!(std::fs::read(storage_dir.join(k1)).expect("r1"), b"ONE");
    assert_eq!(std::fs::read(storage_dir.join(k2)).expect("r2"), b"TWO");
    assert_eq!(std::fs::read(storage_dir.join(k3)).expect("r3"), b"THREE");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn bundled_tool_path_in_dir_always_targets_data_tools_subfolder() {
    let base = std::env::temp_dir().join(format!("smf-tool-resolve-{}", Uuid::new_v4()));
    let bin_dir = base.join("bin");
    let legacy_tools_dir = base.join(TOOLS_SUBDIR);
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    std::fs::create_dir_all(&legacy_tools_dir).expect("legacy tools dir");

    let expected = base
        .join(APP_DATA_SUBDIR)
        .join(TOOLS_SUBDIR)
        .join(platform_exe_name("ffmpeg"));

    // Strictly resolves to <exe_dir>/data/tools/<tool>[.exe], even when missing.
    assert_eq!(
        bundled_tool_path_in_dir(&base, "ffmpeg"),
        expected.to_string_lossy()
    );

    // Sibling file next to binary, ./tools/<tool>, and ./bin/<tool> are all ignored.
    std::fs::write(base.join(platform_exe_name("ffmpeg")), b"x").expect("sibling");
    std::fs::write(legacy_tools_dir.join(platform_exe_name("ffmpeg")), b"z").expect("legacy tools");
    std::fs::write(bin_dir.join(platform_exe_name("ffmpeg")), b"y").expect("bin");
    assert_eq!(
        bundled_tool_path_in_dir(&base, "ffmpeg"),
        expected.to_string_lossy()
    );

    let _ = std::fs::remove_dir_all(&base);
}
