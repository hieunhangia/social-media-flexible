use std::collections::HashSet;

use serde::Deserialize;
use serde::Serialize;

use crate::core::error::AppError;
use crate::core::manager::JobManager;
use crate::core::models::Job;
use crate::core::models::now_epoch_ms;
use crate::storage::FileStorage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionReport {
    pub expired_files_removed: usize,
    pub orphan_files_removed: usize,
    pub quota_files_removed: usize,
    pub jobs_pruned: usize,
    pub remaining_bytes: u64,
    pub remaining_files: usize,
}

pub async fn calculate_storage_usage(storage: &dyn FileStorage) -> Result<(u64, usize), AppError> {
    let files = storage.list_files().await?;
    let total_bytes = files
        .iter()
        .fold(0u64, |acc, file| acc.saturating_add(file.size_bytes));
    Ok((total_bytes, files.len()))
}

pub async fn prune_storage(
    manager: &JobManager,
    storage: &dyn FileStorage,
    file_ttl_seconds: u64,
    max_storage_mb: u64,
) -> Result<RetentionReport, AppError> {
    let now = now_epoch_ms();
    let ttl_ms = i64::try_from(file_ttl_seconds)
        .unwrap_or(i64::MAX)
        .saturating_mul(1000);

    let candidates = manager.list_jobs_with_stored_files().await?;
    let mut remaining_jobs: Vec<Job> = Vec::with_capacity(candidates.len());

    let mut expired_files_removed = 0usize;
    let mut orphan_files_removed = 0usize;
    let mut quota_files_removed = 0usize;
    let mut jobs_pruned = 0usize;

    // 1. TTL pass: delete expired jobs' files from local storage, only clearing DB on success.
    for job in candidates {
        if job.expires_at_ms.is_some_and(|exp| now >= exp) {
            let keys: Vec<String> = job
                .output_files
                .iter()
                .map(|f| f.storage_key.clone())
                .collect();
            match storage.delete_files(&keys).await {
                Ok(removed_count) => {
                    if manager.evict_pruned_job(job.id, true).await? {
                        expired_files_removed =
                            expired_files_removed.saturating_add(removed_count);
                        jobs_pruned = jobs_pruned.saturating_add(1);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        "Failed to delete expired files for job {}: {err}; will retry on next sweep",
                        job.id
                    );
                    remaining_jobs.push(job);
                }
            }
        } else {
            remaining_jobs.push(job);
        }
    }

    // 2. Quota pass: evict oldest unexpired jobs when usage exceeds max_storage_mb.
    let mut current_files = storage.list_files().await?;
    let mut remaining_bytes: u64 = current_files
        .iter()
        .fold(0u64, |acc, file| acc.saturating_add(file.size_bytes));

    if max_storage_mb > 0 {
        let limit_bytes = max_storage_mb.saturating_mul(1024 * 1024);
        let mut kept_jobs = Vec::with_capacity(remaining_jobs.len());

        for job in remaining_jobs {
            if remaining_bytes <= limit_bytes {
                kept_jobs.push(job);
                continue;
            }
            let keys: Vec<String> = job
                .output_files
                .iter()
                .map(|f| f.storage_key.clone())
                .collect();
            let job_bytes: u64 = job
                .output_files
                .iter()
                .fold(0u64, |acc, f| acc.saturating_add(f.size_bytes));
            match storage.delete_files(&keys).await {
                Ok(removed_count) => {
                    if manager.evict_pruned_job(job.id, true).await? {
                        quota_files_removed = quota_files_removed.saturating_add(removed_count);
                        jobs_pruned = jobs_pruned.saturating_add(1);
                        remaining_bytes = remaining_bytes.saturating_sub(job_bytes);
                    } else {
                        kept_jobs.push(job);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        "Failed to delete over-quota files for job {}: {err}",
                        job.id
                    );
                    kept_jobs.push(job);
                }
            }
        }
        remaining_jobs = kept_jobs;
        current_files = storage.list_files().await?;
    }

    // 3. Stale terminal jobs without stored files pass: evict from store & clean scratch/checkpoint dirs.
    let cutoff = now.saturating_sub(ttl_ms);
    for job in manager.list_terminal_jobs_without_files().await? {
        if job.updated_at_ms <= cutoff && manager.evict_pruned_job(job.id, false).await? {
            jobs_pruned = jobs_pruned.saturating_add(1);
        }
    }

    // 4. Orphan pass: delete unreferenced files older than TTL.
    let active_keys = manager.list_active_stored_keys().await?;
    let mut referenced_keys: HashSet<&str> = HashSet::new();
    for job in &remaining_jobs {
        for file in &job.output_files {
            referenced_keys.insert(file.storage_key.as_str());
        }
    }
    for key in &active_keys {
        referenced_keys.insert(key.as_str());
    }

    let orphan_keys: Vec<String> = current_files
        .iter()
        .filter(|file| !referenced_keys.contains(file.key.as_str()) && file.modified_ms <= cutoff)
        .map(|file| file.key.clone())
        .collect();

    if !orphan_keys.is_empty() {
        match storage.delete_files(&orphan_keys).await {
            Ok(removed) => {
                orphan_files_removed = orphan_files_removed.saturating_add(removed);
            }
            Err(err) => {
                tracing::warn!("Failed to delete orphan files: {err}");
            }
        }
        current_files = storage.list_files().await?;
    }

    let final_bytes = current_files
        .iter()
        .fold(0u64, |acc, file| acc.saturating_add(file.size_bytes));
    Ok(RetentionReport {
        expired_files_removed,
        orphan_files_removed,
        quota_files_removed,
        jobs_pruned,
        remaining_bytes: final_bytes,
        remaining_files: current_files.len(),
    })
}
