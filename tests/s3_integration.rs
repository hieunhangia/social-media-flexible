use std::env;
use std::path::PathBuf;
use std::time::Duration;

use social_media_flexible::config::AppConfig;
use social_media_flexible::core::cancel::cancel_pair;
use social_media_flexible::storage::ObjectStorage;
use social_media_flexible::storage::PresignGetRequest;
use social_media_flexible::storage::S3ObjectStorage;
use social_media_flexible::storage::UploadObjectRequest;
use uuid::Uuid;

#[tokio::test]
async fn live_s3_object_storage_end_to_end() {
    let Ok(endpoint) = env::var("TEST_S3_ENDPOINT") else {
        eprintln!("Skipping live_s3_object_storage_end_to_end (TEST_S3_ENDPOINT not set)");
        return;
    };
    let bucket = env::var("TEST_S3_BUCKET").unwrap_or_else(|_| "smf-temp-downloads".to_owned());
    let access_key = env::var("TEST_S3_ACCESS_KEY_ID").expect("TEST_S3_ACCESS_KEY_ID");
    let secret_key = env::var("TEST_S3_SECRET_ACCESS_KEY").expect("TEST_S3_SECRET_ACCESS_KEY");

    let cfg = AppConfig {
        host: "127.0.0.1".to_owned(),
        port: 0,
        api_token: "integration-test-token".to_owned(),
        temp_dir: std::env::temp_dir(),
        db_path: PathBuf::from(":memory:"),
        ytdlp_path: "yt-dlp".to_owned(),
        gallery_dl_path: "gallery-dl".to_owned(),
        ffmpeg_path: "ffmpeg".to_owned(),
        deno_path: "deno".to_owned(),
        allowed_origins: Vec::new(),
        public_base_url: None,
        file_ttl_seconds: 3600,
        cleanup_interval_seconds: 60,
        max_storage_mb: 20480,
        s3_endpoint: endpoint.clone(),
        s3_public_endpoint: Some(endpoint.clone()),
        s3_bucket: bucket.clone(),
        s3_region: "us-east-1".to_owned(),
        s3_access_key_id: access_key,
        s3_secret_access_key: secret_key,
        s3_force_path_style: true,
        s3_key_prefix: "it-jobs".to_owned(),
    };

    let storage = S3ObjectStorage::new(&cfg).expect("create S3ObjectStorage");
    storage.ensure_bucket().await.expect("ensure_bucket");

    let health = storage.health_check().await;
    assert!(health.healthy, "expected healthy storage: {:?}", health.error);

    let run_prefix = format!("it-jobs/{}", Uuid::new_v4());
    let small_key = format!("{run_prefix}/small.bin");
    let large_key = format!("{run_prefix}/large.bin");

    let scratch = std::env::temp_dir().join(format!("smf-s3-it-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).expect("create scratch");

    let small_bytes = b"hello-seaweedfs-object-storage-0123456789".to_vec();
    let small_path = scratch.join("small.bin");
    std::fs::write(&small_path, &small_bytes).expect("write small");

    let (_handle, cancel) = cancel_pair();
    storage
        .upload_file(
            UploadObjectRequest {
                key: &small_key,
                file_path: &small_path,
                content_type: "application/octet-stream",
                download_filename: "small.bin",
                size_bytes: small_bytes.len() as u64,
            },
            cancel.clone(),
        )
        .await
        .expect("upload small");

    // Large file (17 MiB) exercises multipart upload path
    let large_size = 17 * 1024 * 1024usize;
    let large_bytes = vec![0xABu8; large_size];
    let large_path = scratch.join("large.bin");
    std::fs::write(&large_path, &large_bytes).expect("write large");
    storage
        .upload_file(
            UploadObjectRequest {
                key: &large_key,
                file_path: &large_path,
                content_type: "application/octet-stream",
                download_filename: "large.bin",
                size_bytes: large_size as u64,
            },
            cancel,
        )
        .await
        .expect("upload large multipart");

    // Verify list_objects finds both
    let listed = storage.list_objects(&run_prefix).await.expect("list_objects");
    assert_eq!(listed.len(), 2);

    // Verify presigned GET URL works with full GET and Range 206
    let presigned = storage
        .presign_get(PresignGetRequest {
            key: &small_key,
            download_filename: "small_dl.bin",
            content_type: "application/octet-stream",
            expires_in: Duration::from_secs(3600),
        })
        .await
        .expect("presign")
        .expect("expected Some presigned url");

    let http = reqwest::Client::new();
    let resp = http.get(&presigned).send().await.expect("GET presigned");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body = resp.bytes().await.expect("bytes");
    assert_eq!(body.as_ref(), small_bytes.as_slice());

    let range_resp = http
        .get(&presigned)
        .header("Range", "bytes=0-4")
        .send()
        .await
        .expect("Range GET presigned");
    assert_eq!(range_resp.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(range_resp.bytes().await.expect("range bytes").as_ref(), b"hello");

    // Unauthenticated raw GET must be denied (403)
    let raw_url = format!("{endpoint}/{bucket}/{small_key}");
    let unauth_resp = http.get(&raw_url).send().await.expect("unauth GET");
    assert!(
        unauth_resp.status() == reqwest::StatusCode::FORBIDDEN
            || unauth_resp.status() == reqwest::StatusCode::UNAUTHORIZED,
        "expected unauthenticated S3 GET to be rejected, got {}",
        unauth_resp.status()
    );

    // Cleanup uploaded test objects
    let deleted = storage
        .delete_objects(&[small_key, large_key])
        .await
        .expect("delete_objects");
    assert_eq!(deleted, 2);

    let after = storage.list_objects(&run_prefix).await.expect("list after");
    assert!(after.is_empty());

    let _ = std::fs::remove_dir_all(&scratch);
}
