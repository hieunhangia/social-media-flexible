use std::time::Duration;

use smf_core::core::error::AppError;
use smf_core::core::models::JobLane;
use smf_core::core::models::JobPatch;
use smf_core::core::models::JobStatus;
use smf_core::core::models::MediaKind;
use smf_core::core::models::NewJobRecord;
use smf_core::core::models::Platform;
use smf_core::core::models::StoredFile;
use smf_core::core::models::detect_platform;
use smf_core::storage::JobStore;
use smf_core::storage::MemoryJobStore;
use uuid::Uuid;

fn new_job(url: &str) -> NewJobRecord {
    NewJobRecord {
        id: Uuid::new_v4(),
        owner_id: None,
        source_url: url.to_string(),
        platform: detect_platform(url),
        lane: JobLane::Direct,
        media_kind: MediaKind::Video,
        title: Some("Sample".to_string()),
    }
}

fn sample_stored_file(key: &str, filename: &str) -> StoredFile {
    StoredFile {
        storage_key: key.to_string(),
        filename: filename.to_string(),
        content_type: "video/mp4".to_string(),
        size_bytes: 1024,
        crc32: Some(0x1234_5678),
    }
}

#[tokio::test]
async fn memory_store_crud_clamping_and_ordering() {
    let store = MemoryJobStore::new();
    let rec1 = new_job("https://www.facebook.com/video/1");
    let inserted1 = store.insert_job(rec1.clone()).await.expect("insert 1");
    assert_eq!(inserted1.status, JobStatus::Queued);
    assert_eq!(inserted1.progress_percent, 0.0);
    assert!(inserted1.output_files.is_empty());
    assert!(inserted1.expires_at_ms.is_none());

    let dup = store.insert_job(rec1.clone()).await.expect_err("duplicate");
    assert!(matches!(dup, AppError::Storage(_)));

    tokio::time::sleep(Duration::from_millis(5)).await;
    let rec2 = new_job("https://www.instagram.com/reel/2");
    let inserted2 = store.insert_job(rec2.clone()).await.expect("insert 2");

    let fetched = store.get_job(rec1.id).await.expect("get").expect("present");
    assert_eq!(fetched.id, inserted1.id);
    assert_eq!(fetched.platform, Platform::Facebook);

    let ordered = store.list_jobs(10, 0).await.expect("list");
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[0].id, inserted2.id);
    assert_eq!(ordered[1].id, inserted1.id);

    let clamped_min = store.list_jobs(0, 0).await.expect("list min");
    assert_eq!(clamped_min.len(), 1);

    let sf = sample_stored_file("1/000_out.mp4", "out.mp4");
    let patched = store
        .update_job(
            rec1.id,
            JobPatch {
                status: Some(JobStatus::Remuxing),
                progress_percent: Some(150.0),
                downloaded_bytes: Some(512),
                total_bytes: Some(Some(1024)),
                speed_bps: Some(256),
                output_files: Some(vec![sf.clone()]),
                expires_at_ms: Some(Some(1_900_000_000_000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update high");
    assert_eq!(patched.status, JobStatus::Remuxing);
    assert_eq!(patched.progress_percent, 100.0);
    assert_eq!(patched.downloaded_bytes, 512);
    assert_eq!(patched.total_bytes, Some(1024));
    assert_eq!(patched.speed_bps, 256);
    assert_eq!(patched.output_files, vec![sf]);
    assert_eq!(patched.expires_at_ms, Some(1_900_000_000_000));
    assert!(patched.updated_at_ms >= inserted1.updated_at_ms);

    let patched_nan = store
        .update_job(
            rec1.id,
            JobPatch {
                progress_percent: Some(f32::NAN),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update nan");
    assert_eq!(patched_nan.progress_percent, 0.0);

    let missing = store
        .update_job(Uuid::new_v4(), JobPatch::default())
        .await
        .expect_err("missing");
    assert!(matches!(missing, AppError::NotFound(_)));

    assert!(store.delete_job(rec1.id).await.expect("delete existing"));
    assert!(!store.delete_job(rec1.id).await.expect("delete again"));
    assert!(store.get_job(rec1.id).await.expect("get deleted").is_none());
}

#[tokio::test]
async fn memory_store_lists_stored_files_active_keys_and_terminal_without_files() {
    let store = MemoryJobStore::new();
    let trait_store: &dyn JobStore = &store;

    let completed_with_file_late = new_job("https://www.youtube.com/watch?v=late");
    trait_store
        .insert_job(completed_with_file_late.clone())
        .await
        .expect("insert late");
    trait_store
        .update_job(
            completed_with_file_late.id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![sample_stored_file("late/000.mp4", "late.mp4")]),
                expires_at_ms: Some(Some(2000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update late");

    let completed_with_file_early = new_job("https://www.youtube.com/watch?v=early");
    trait_store
        .insert_job(completed_with_file_early.clone())
        .await
        .expect("insert early");
    trait_store
        .update_job(
            completed_with_file_early.id,
            JobPatch {
                status: Some(JobStatus::Completed),
                output_files: Some(vec![sample_stored_file("early/000.mp4", "early.mp4")]),
                expires_at_ms: Some(Some(1000)),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update early");

    let completed_no_file = new_job("https://www.youtube.com/watch?v=none");
    trait_store
        .insert_job(completed_no_file.clone())
        .await
        .expect("insert none");
    trait_store
        .update_job(
            completed_no_file.id,
            JobPatch {
                status: Some(JobStatus::Completed),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update none");

    let failed_job = new_job("https://www.tiktok.com/@a/video/1");
    trait_store
        .insert_job(failed_job.clone())
        .await
        .expect("insert failed");
    trait_store
        .update_job(
            failed_job.id,
            JobPatch {
                status: Some(JobStatus::Failed),
                error_message: Some(Some("boom".to_owned())),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update failed");

    let canceled_job = new_job("https://www.tiktok.com/@a/video/2");
    trait_store
        .insert_job(canceled_job.clone())
        .await
        .expect("insert canceled");
    trait_store
        .update_job(
            canceled_job.id,
            JobPatch {
                status: Some(JobStatus::Canceled),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update canceled");

    let active_job = new_job("https://www.facebook.com/watch?v=1");
    trait_store
        .insert_job(active_job.clone())
        .await
        .expect("insert active");
    trait_store
        .update_job(
            active_job.id,
            JobPatch {
                status: Some(JobStatus::Remuxing),
                output_files: Some(vec![sample_stored_file("active/000.mp4", "active.mp4")]),
                ..JobPatch::default()
            },
        )
        .await
        .expect("update active");

    let stored = trait_store
        .list_jobs_with_stored_files()
        .await
        .expect("stored");
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].id, completed_with_file_early.id);
    assert_eq!(stored[1].id, completed_with_file_late.id);

    let active_keys = trait_store.list_active_stored_keys().await.expect("active");
    assert_eq!(active_keys, vec!["active/000.mp4"]);

    let terminal_empty = trait_store
        .list_terminal_jobs_without_files()
        .await
        .expect("terminal empty");
    let mut ids: Vec<Uuid> = terminal_empty.into_iter().map(|j| j.id).collect();
    ids.sort();
    let mut expected = vec![completed_no_file.id, failed_job.id, canceled_job.id];
    expected.sort();
    assert_eq!(ids, expected);
}

#[cfg(feature = "sqlite")]
mod sqlite_tests {
    use super::*;
    use smf_core::storage::SqliteStore;

    #[tokio::test]
    async fn sqlite_crud_and_clamping() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let rec1 = new_job("https://www.facebook.com/video/1");
        let inserted1 = store.insert_job(rec1.clone()).await.expect("insert 1");
        assert_eq!(inserted1.status, JobStatus::Queued);
        assert_eq!(inserted1.progress_percent, 0.0);
        assert!(inserted1.output_files.is_empty());
        assert!(inserted1.expires_at_ms.is_none());

        tokio::time::sleep(Duration::from_millis(5)).await;
        let rec2 = new_job("https://www.instagram.com/reel/2");
        let inserted2 = store.insert_job(rec2.clone()).await.expect("insert 2");

        let fetched = store.get_job(rec1.id).await.expect("get").expect("present");
        assert_eq!(fetched.id, inserted1.id);
        assert_eq!(fetched.platform, Platform::Facebook);

        let ordered = store.list_jobs(10, 0).await.expect("list");
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered[0].id, inserted2.id);
        assert_eq!(ordered[1].id, inserted1.id);

        let clamped_min = store.list_jobs(0, 0).await.expect("list min");
        assert_eq!(clamped_min.len(), 1);

        let sf = sample_stored_file("1/000_out.mp4", "out.mp4");
        let patched = store
            .update_job(
                rec1.id,
                JobPatch {
                    status: Some(JobStatus::Remuxing),
                    progress_percent: Some(150.0),
                    downloaded_bytes: Some(512),
                    total_bytes: Some(Some(1024)),
                    speed_bps: Some(256),
                    output_files: Some(vec![sf.clone()]),
                    expires_at_ms: Some(Some(1_900_000_000_000)),
                    ..JobPatch::default()
                },
            )
            .await
            .expect("update high");
        assert_eq!(patched.status, JobStatus::Remuxing);
        assert_eq!(patched.progress_percent, 100.0);
        assert_eq!(patched.title.as_deref(), Some("Sample"));
        assert_eq!(patched.downloaded_bytes, 512);
        assert_eq!(patched.total_bytes, Some(1024));
        assert_eq!(patched.speed_bps, 256);
        assert_eq!(patched.output_files, vec![sf]);
        assert_eq!(patched.expires_at_ms, Some(1_900_000_000_000));
        assert!(patched.updated_at_ms >= inserted1.updated_at_ms);

        let patched_low = store
            .update_job(
                rec1.id,
                JobPatch {
                    title: Some(None),
                    progress_percent: Some(-5.0),
                    total_bytes: Some(None),
                    expires_at_ms: Some(None),
                    ..JobPatch::default()
                },
            )
            .await
            .expect("update low");
        assert_eq!(patched_low.progress_percent, 0.0);
        assert_eq!(patched_low.title, None);
        assert_eq!(patched_low.total_bytes, None);
        assert_eq!(patched_low.expires_at_ms, None);
        assert_eq!(patched_low.status, JobStatus::Remuxing);

        let missing = store
            .update_job(Uuid::new_v4(), JobPatch::default())
            .await
            .expect_err("missing job");
        assert!(matches!(missing, AppError::NotFound(_)));

        assert!(store.delete_job(rec1.id).await.expect("delete existing"));
        assert!(!store.delete_job(rec1.id).await.expect("delete again"));
        assert!(store.get_job(rec1.id).await.expect("get deleted").is_none());
    }

    #[tokio::test]
    async fn sqlite_list_clamps_max_limit_to_200() {
        let store = SqliteStore::open_in_memory().expect("open store");
        for i in 0..205 {
            let rec = new_job(&format!("https://tiktok.com/@u/video/{i}"));
            store.insert_job(rec).await.expect("insert");
        }

        let rows = store.list_jobs(9999, 0).await.expect("list clamped max");
        assert_eq!(rows.len(), 200);
    }

    #[tokio::test]
    async fn sqlite_mark_interrupted_jobs_failed_preserves_terminal_states() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let active_statuses = [
            JobStatus::Queued,
            JobStatus::Extracting,
            JobStatus::Downloading,
            JobStatus::Remuxing,
        ];
        let terminal_statuses = [JobStatus::Completed, JobStatus::Failed, JobStatus::Canceled];

        let mut active_ids = Vec::new();
        for status in active_statuses {
            let rec = new_job("https://www.facebook.com/a");
            store.insert_job(rec.clone()).await.expect("insert active");
            store
                .update_job(
                    rec.id,
                    JobPatch {
                        status: Some(status),
                        ..JobPatch::default()
                    },
                )
                .await
                .expect("set active status");
            active_ids.push(rec.id);
        }

        let mut terminal_ids = Vec::new();
        for status in terminal_statuses {
            let rec = new_job("https://www.facebook.com/b");
            store
                .insert_job(rec.clone())
                .await
                .expect("insert terminal");
            store
                .update_job(
                    rec.id,
                    JobPatch {
                        status: Some(status),
                        error_message: Some(Some("original".to_string())),
                        ..JobPatch::default()
                    },
                )
                .await
                .expect("set terminal status");
            terminal_ids.push((rec.id, status));
        }

        let count = store.mark_interrupted_jobs_failed().await.expect("recover");
        assert_eq!(count, 4);

        for id in active_ids {
            let job = store.get_job(id).await.expect("get").expect("present");
            assert_eq!(job.status, JobStatus::Failed);
            assert_eq!(
                job.error_message.as_deref(),
                Some("Interrupted by server restart")
            );
        }

        for (id, expected_status) in terminal_ids {
            let job = store.get_job(id).await.expect("get").expect("present");
            assert_eq!(job.status, expected_status);
            assert_eq!(job.error_message.as_deref(), Some("original"));
        }
    }

    #[tokio::test]
    async fn sqlite_corrupted_output_files_returns_storage_error() {
        let temp_dir = std::env::temp_dir().join(format!("smf-test-{}", Uuid::new_v4()));
        let db_path = temp_dir.join("test.db");
        let store = SqliteStore::open(&db_path).expect("open file store");
        let rec = new_job("https://www.tiktok.com/@a/video/1");
        store.insert_job(rec.clone()).await.expect("insert");

        let conn = rusqlite::Connection::open(&db_path).expect("open raw conn");
        conn.execute(
            "UPDATE jobs SET output_files_json = '{bad json' WHERE id = ?1",
            [rec.id.to_string()],
        )
        .expect("corrupt row");
        drop(conn);

        let err = store
            .get_job(rec.id)
            .await
            .expect_err("expected storage err");
        assert!(matches!(err, AppError::Storage(_)));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
