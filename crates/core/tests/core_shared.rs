use smf_core::AppError;
use smf_core::core::models::{MediaKind, TrackDelivery};
use smf_core::storage::{FileStorage, LocalFileStorage};
use smf_core::tools::{
    APP_DATA_SUBDIR, TOOLS_SUBDIR, bundled_tool_path_in_dir, platform_exe_name,
};
use smf_core::url_input::{build_direct_item_from_url, build_job_input_from_url};
use uuid::Uuid;

#[test]
fn build_job_input_from_url_validates_and_cleans_optional_headers() {
    let hls = build_job_input_from_url(
        "https://cdn.example.com/live/master.m3u8?tok=1#top",
        Some("  Stream Title  ".to_owned()),
        Some("https://example.com/watch".to_owned()),
        Some("https://example.com".to_owned()),
    )
    .expect("hls");
    assert_eq!(
        hls.source_url,
        "https://cdn.example.com/live/master.m3u8?tok=1#top"
    );
    assert_eq!(hls.title.as_deref(), Some("Stream Title"));
    assert_eq!(hls.referer.as_deref(), Some("https://example.com/watch"));
    assert_eq!(hls.origin.as_deref(), Some("https://example.com"));

    let blank_title = build_job_input_from_url(
        "https://cdn.example.com/live/manifest.mpd?sig=2",
        Some("   ".to_owned()),
        None,
        None,
    )
    .expect("mpd");
    assert!(blank_title.title.is_none());
    assert!(blank_title.referer.is_none());
    assert!(blank_title.origin.is_none());

    let unsafe_headers = build_job_input_from_url(
        "https://cdn.example.com/v/clip.mp4?sig=abc",
        None,
        Some("javascript:alert(1)".to_owned()),
        Some("ftp://invalid".to_owned()),
    )
    .expect("mp4");
    assert!(unsafe_headers.referer.is_none());
    assert!(unsafe_headers.origin.is_none());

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

    let mpd = build_direct_item_from_url(
        "https://cdn.example.com/live/manifest.mpd?sig=2",
        None,
        None,
    )
    .expect("mpd item");
    assert_eq!(mpd.delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(mpd.media_kind, MediaKind::Video);
    assert!(mpd.headers.is_empty());

    let audio = build_direct_item_from_url("https://cdn.example.com/a/track.m4a", None, None)
        .expect("audio item");
    assert_eq!(audio.delivery, TrackDelivery::DirectHttp);
    assert_eq!(audio.media_kind, MediaKind::Audio);

    let image = build_direct_item_from_url("https://cdn.example.com/i/photo.webp", None, None)
        .expect("image item");
    assert_eq!(image.delivery, TrackDelivery::DirectHttp);
    assert_eq!(image.media_kind, MediaKind::Image);

    let stripped = build_direct_item_from_url(
        "https://cdn.example.com/v/file.mp4",
        Some("javascript:alert(1)"),
        Some("ftp://example.com"),
    )
    .expect("mp4 item");
    assert_eq!(stripped.delivery, TrackDelivery::DirectHttp);
    assert_eq!(stripped.media_kind, MediaKind::Video);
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
