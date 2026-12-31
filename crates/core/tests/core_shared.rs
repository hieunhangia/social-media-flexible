use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use smf_core::capture::build_job_input_from_url;
use smf_core::core::models::{MediaKind, TrackDelivery};
use smf_core::storage::{FileStorage, LocalFileStorage};
use smf_core::tools::{
    APP_DATA_SUBDIR, TOOLS_SUBDIR, bundled_tool_path_in_dir, platform_exe_name,
};
use uuid::Uuid;

#[test]
fn build_job_input_from_url_detects_hls_direct_extraction_and_capture_payload() {
    let hls = build_job_input_from_url("https://cdn.example.com/live/master.m3u8?tok=1", None)
        .expect("hls");
    let hls_items = hls.direct_items.expect("direct hls");
    assert_eq!(hls_items[0].delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(hls_items[0].media_kind, MediaKind::Video);

    let mp4 = build_job_input_from_url("https://cdn.example.com/v/clip.mp4?sig=abc", None)
        .expect("mp4");
    let mp4_items = mp4.direct_items.expect("direct mp4");
    assert_eq!(mp4_items[0].delivery, TrackDelivery::DirectHttp);
    assert_eq!(mp4_items[0].media_kind, MediaKind::Video);

    let page = build_job_input_from_url("https://www.tiktok.com/@user/video/123", None)
        .expect("page");
    assert!(page.direct_items.is_none());

    let raw_json = serde_json::json!({
        "source_url": "https://example.com/watch",
        "title": "Video từ extension",
        "items": [{
            "url": "https://cdn.example.com/stream.m3u8",
            "media_kind": "video",
            "delivery": "manifest_ffmpeg",
            "referer": "https://example.com/watch"
        }]
    });
    let encoded = URL_SAFE_NO_PAD.encode(raw_json.to_string().as_bytes());
    let capture_code = format!("smf1:{encoded}");
    let decoded = build_job_input_from_url(&capture_code, None).expect("capture code");
    assert_eq!(decoded.title.as_deref(), Some("Video từ extension"));
    let items = decoded.direct_items.expect("capture items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].delivery, TrackDelivery::ManifestFfmpeg);
    assert_eq!(
        items[0].headers.get("Referer").map(String::as_str),
        Some("https://example.com/watch")
    );

    let legacy_capture_url =
        format!("https://social-media-flexible.hieunhangia.dpdns.org/capture#payload={encoded}");
    let legacy = build_job_input_from_url(&legacy_capture_url, None).expect("treated as normal url");
    assert!(legacy.direct_items.is_none());
    assert_eq!(legacy.source_url, legacy_capture_url);

    let no_referer_json = serde_json::json!({
        "source_url": "https://example.com/page",
        "items": [{
            "url": "https://cdn.example.com/video.mp4"
        }]
    });
    let no_referer_code = format!(
        "smf1:{}",
        URL_SAFE_NO_PAD.encode(no_referer_json.to_string().as_bytes())
    );
    let no_referer_decoded =
        build_job_input_from_url(&no_referer_code, None).expect("capture code without referer");
    let nr_items = no_referer_decoded.direct_items.expect("items");
    assert_eq!(
        nr_items[0].headers.get("Referer").map(String::as_str),
        Some("https://example.com/page")
    );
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
