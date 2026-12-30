use std::collections::HashSet;

use serde::Deserialize;
use serde::Serialize;

use crate::core::error::AppError;
use crate::core::manager::JobManager;
use crate::core::models::Job;
use crate::core::models::now_epoch_ms;
use crate::storage::ObjectStorage;
use crate::storage::normalize_object_prefix;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionReport {
    pub expired_objects_removed: usize,
    pub orphan_objects_removed: usize,
    pub quota_objects_removed: usize,
    pub aborted_multipart_uploads: usize,
    pub jobs_pruned: usize,
    pub remaining_bytes: u64,
    pub remaining_objects: usize,
}

pub async fn calculate_storage_usage(
    storage: &dyn ObjectStorage,
    key_prefix: &str,
) -> Result<(u64, usize), AppError> {
    let prefix = normalize_object_prefix(key_prefix);
    let objects = storage.list_objects(&prefix).await?;
    let total_bytes = objects
        .iter()
        .fold(0u64, |acc, obj| acc.saturating_add(obj.size_bytes));
    Ok((total_bytes, objects.len()))
}

pub async fn prune_storage(
    manager: &JobManager,
    storage: &dyn ObjectStorage,
    key_prefix: &str,
    file_ttl_seconds: u64,
    max_storage_mb: u64,
) -> Result<RetentionReport, AppError> {
    let now = now_epoch_ms();
    let ttl_ms = i64::try_from(file_ttl_seconds)
        .unwrap_or(i64::MAX)
        .saturating_mul(1000);
    let prefix = normalize_object_prefix(key_prefix);

    let candidates = manager.list_jobs_with_stored_files().await?;
    let mut remaining_jobs: Vec<Job> = Vec::with_capacity(candidates.len());

    let mut expired_objects_removed = 0usize;
    let mut orphan_objects_removed = 0usize;
    let mut quota_objects_removed = 0usize;
    let mut jobs_pruned = 0usize;

    // 1. TTL pass: delete expired jobs' objects from Object Storage, only clearing DB on success.
    for job in candidates {
        if job.expires_at_ms.is_some_and(|exp| now >= exp) {
            let keys: Vec<String> = job
                .output_files
                .iter()
                .map(|f| f.object_key.clone())
                .collect();
            match storage.delete_objects(&keys).await {
                Ok(removed_count) => {
                    if manager.clear_job_outputs(job.id).await?.is_some() {
                        expired_objects_removed =
                            expired_objects_removed.saturating_add(removed_count);
                        jobs_pruned = jobs_pruned.saturating_add(1);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        "Failed to delete expired objects for job {}: {err}; will retry on next sweep",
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
    let mut current_objects = storage.list_objects(&prefix).await?;
    let mut remaining_bytes: u64 = current_objects
        .iter()
        .fold(0u64, |acc, obj| acc.saturating_add(obj.size_bytes));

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
                .map(|f| f.object_key.clone())
                .collect();
            let job_bytes: u64 = job
                .output_files
                .iter()
                .fold(0u64, |acc, f| acc.saturating_add(f.size_bytes));
            match storage.delete_objects(&keys).await {
                Ok(removed_count) => {
                    if manager.clear_job_outputs(job.id).await?.is_some() {
                        quota_objects_removed = quota_objects_removed.saturating_add(removed_count);
                        jobs_pruned = jobs_pruned.saturating_add(1);
                        remaining_bytes = remaining_bytes.saturating_sub(job_bytes);
                    } else {
                        kept_jobs.push(job);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        "Failed to delete over-quota objects for job {}: {err}",
                        job.id
                    );
                    kept_jobs.push(job);
                }
            }
        }
        remaining_jobs = kept_jobs;
        current_objects = storage.list_objects(&prefix).await?;
    }

    // 3. Orphan pass: delete unreferenced objects under prefix older than TTL.
    let cutoff = now.saturating_sub(ttl_ms);
    let active_keys = manager.list_active_stored_object_keys().await?;
    let mut referenced_keys: HashSet<&str> = HashSet::new();
    for job in &remaining_jobs {
        for file in &job.output_files {
            referenced_keys.insert(file.object_key.as_str());
        }
    }
    for key in &active_keys {
        referenced_keys.insert(key.as_str());
    }

    let orphan_keys: Vec<String> = current_objects
        .iter()
        .filter(|obj| !referenced_keys.contains(obj.key.as_str()) && obj.last_modified_ms <= cutoff)
        .map(|obj| obj.key.clone())
        .collect();

    if !orphan_keys.is_empty() {
        match storage.delete_objects(&orphan_keys).await {
            Ok(removed) => {
                orphan_objects_removed = orphan_objects_removed.saturating_add(removed);
            }
            Err(err) => {
                tracing::warn!("Failed to delete orphan objects: {err}");
            }
        }
        current_objects = storage.list_objects(&prefix).await?;
    }

    // 4. Stale incomplete multipart upload cleanup.
    let aborted_multipart_uploads = match storage
        .abort_stale_multipart_uploads(&prefix, cutoff)
        .await
    {
        Ok(count) => count,
        Err(err) => {
            tracing::warn!("Failed to abort stale multipart uploads: {err}");
            0
        }
    };

    let final_bytes = current_objects
        .iter()
        .fold(0u64, |acc, obj| acc.saturating_add(obj.size_bytes));
    Ok(RetentionReport {
        expired_objects_removed,
        orphan_objects_removed,
        quota_objects_removed,
        aborted_multipart_uploads,
        jobs_pruned,
        remaining_bytes: final_bytes,
        remaining_objects: current_objects.len(),
    })
}
