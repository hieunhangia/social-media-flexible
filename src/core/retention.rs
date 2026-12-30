use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use crate::core::error::AppError;
use crate::core::manager::JobManager;
use crate::core::manager::is_temp_artifact_name;
use crate::core::models::Job;
use crate::core::models::now_epoch_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionReport {
    pub expired_files_removed: usize,
    pub quota_files_removed: usize,
    pub jobs_pruned: usize,
    pub remaining_bytes: u64,
}

pub async fn calculate_download_dir_bytes(download_dir: &Path) -> u64 {
    let Ok(mut entries) = tokio::fs::read_dir(download_dir).await else {
        return 0;
    };

    let mut total: u64 = 0;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(ft) = entry.file_type().await else {
            continue;
        };
        let path = entry.path();
        if ft.is_file() {
            if !is_temp_artifact_name(&entry.file_name().to_string_lossy())
                && let Ok(meta) = entry.metadata().await
            {
                total = total.saturating_add(meta.len());
            }
        } else if ft.is_dir() {
            let Ok(mut sub_entries) = tokio::fs::read_dir(&path).await else {
                continue;
            };
            while let Ok(Some(sub_entry)) = sub_entries.next_entry().await {
                let Ok(sub_ft) = sub_entry.file_type().await else {
                    continue;
                };
                if sub_ft.is_file()
                    && !is_temp_artifact_name(&sub_entry.file_name().to_string_lossy())
                    && let Ok(meta) = sub_entry.metadata().await
                {
                    total = total.saturating_add(meta.len());
                }
            }
        }
    }

    total
}

pub async fn prune_storage(
    manager: &JobManager,
    download_dir: &Path,
    file_ttl_hours: u64,
    max_storage_mb: u64,
) -> Result<RetentionReport, AppError> {
    let candidates = manager.list_terminal_jobs_with_outputs().await?;
    let mut remaining_jobs: Vec<Job> = Vec::with_capacity(candidates.len());

    let mut expired_files_removed = 0usize;
    let mut quota_files_removed = 0usize;
    let mut jobs_pruned = 0usize;

    // 1. TTL pass
    if file_ttl_hours > 0 {
        let ttl_ms = i64::try_from(file_ttl_hours)
            .unwrap_or(i64::MAX)
            .saturating_mul(3_600_000);
        let cutoff = now_epoch_ms().saturating_sub(ttl_ms);

        for job in candidates {
            if job.updated_at_ms < cutoff {
                let (removed_count, _) =
                    delete_files_inside_dir(download_dir, &job.output_paths).await;
                if manager.clear_job_outputs(job.id).await?.is_some() {
                    expired_files_removed = expired_files_removed.saturating_add(removed_count);
                    jobs_pruned = jobs_pruned.saturating_add(1);
                }
            } else {
                remaining_jobs.push(job);
            }
        }
    } else {
        remaining_jobs = candidates;
    }

    // 2. Quota pass
    if max_storage_mb > 0 {
        let mut remaining_bytes = calculate_download_dir_bytes(download_dir).await;
        let limit_bytes = max_storage_mb.saturating_mul(1024 * 1024);

        for job in remaining_jobs {
            if remaining_bytes <= limit_bytes {
                break;
            }
            let (removed_count, removed_bytes) =
                delete_files_inside_dir(download_dir, &job.output_paths).await;
            if manager.clear_job_outputs(job.id).await?.is_some() {
                quota_files_removed = quota_files_removed.saturating_add(removed_count);
                jobs_pruned = jobs_pruned.saturating_add(1);
                remaining_bytes = remaining_bytes.saturating_sub(removed_bytes);
            }
        }
    }

    let final_bytes = calculate_download_dir_bytes(download_dir).await;
    Ok(RetentionReport {
        expired_files_removed,
        quota_files_removed,
        jobs_pruned,
        remaining_bytes: final_bytes,
    })
}

async fn delete_files_inside_dir(download_dir: &Path, output_paths: &[String]) -> (usize, u64) {
    let Ok(canon_root) = tokio::fs::canonicalize(download_dir).await else {
        return (0, 0);
    };

    let mut removed_count = 0usize;
    let mut removed_bytes = 0u64;

    for raw in output_paths {
        let Ok(canon_file) = tokio::fs::canonicalize(Path::new(raw)).await else {
            continue;
        };
        if !canon_file.starts_with(&canon_root) {
            continue;
        }
        let Ok(meta) = tokio::fs::metadata(&canon_file).await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if tokio::fs::remove_file(&canon_file).await.is_ok() {
            removed_count = removed_count.saturating_add(1);
            removed_bytes = removed_bytes.saturating_add(meta.len());
        }
    }

    (removed_count, removed_bytes)
}
