use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use uuid::Uuid;

use crate::core::error::AppError;
use crate::core::models::Job;
use crate::core::models::JobPatch;
use crate::core::models::JobStatus;
use crate::core::models::NewJobRecord;
use crate::core::models::now_epoch_ms;
use crate::storage::file_store::BoxFuture;
use crate::storage::job_store::JobStore;

#[derive(Clone, Default)]
pub struct MemoryJobStore {
    jobs: Arc<Mutex<HashMap<Uuid, Job>>>,
}

impl MemoryJobStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn insert_job(&self, input: NewJobRecord) -> Result<Job, AppError> {
        let mut map = self
            .jobs
            .lock()
            .map_err(|_| AppError::Storage("memory job store mutex poisoned".to_string()))?;

        if map.contains_key(&input.id) {
            return Err(AppError::Storage(format!(
                "job {} already exists",
                input.id
            )));
        }

        let now = now_epoch_ms();
        let job = Job {
            id: input.id,
            owner_id: input.owner_id,
            source_url: input.source_url,
            platform: input.platform,
            lane: input.lane,
            media_kind: input.media_kind,
            title: input.title,
            status: JobStatus::Queued,
            progress_percent: 0.0,
            downloaded_bytes: 0,
            total_bytes: None,
            speed_bps: 0,
            output_files: Vec::new(),
            expires_at_ms: None,
            error_message: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        map.insert(job.id, job.clone());
        Ok(job)
    }

    pub async fn get_job(&self, id: Uuid) -> Result<Option<Job>, AppError> {
        let map = self
            .jobs
            .lock()
            .map_err(|_| AppError::Storage("memory job store mutex poisoned".to_string()))?;
        Ok(map.get(&id).cloned())
    }

    pub async fn list_jobs(&self, limit: usize, offset: usize) -> Result<Vec<Job>, AppError> {
        let limit = limit.clamp(1, 200);
        let map = self
            .jobs
            .lock()
            .map_err(|_| AppError::Storage("memory job store mutex poisoned".to_string()))?;

        let mut jobs: Vec<Job> = map.values().cloned().collect();
        jobs.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| b.id.cmp(&a.id))
        });

        Ok(jobs.into_iter().skip(offset).take(limit).collect())
    }

    pub async fn list_jobs_with_stored_files(&self) -> Result<Vec<Job>, AppError> {
        let map = self
            .jobs
            .lock()
            .map_err(|_| AppError::Storage("memory job store mutex poisoned".to_string()))?;

        let mut jobs: Vec<Job> = map
            .values()
            .filter(|job| job.status == JobStatus::Completed && !job.output_files.is_empty())
            .cloned()
            .collect();
        jobs.sort_by(|a, b| {
            a.expires_at_ms
                .cmp(&b.expires_at_ms)
                .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
        });
        Ok(jobs)
    }

    pub async fn list_active_stored_keys(&self) -> Result<Vec<String>, AppError> {
        let map = self
            .jobs
            .lock()
            .map_err(|_| AppError::Storage("memory job store mutex poisoned".to_string()))?;

        let mut keys = Vec::new();
        for job in map.values() {
            if !is_terminal(job.status) && !job.output_files.is_empty() {
                for file in &job.output_files {
                    keys.push(file.storage_key.clone());
                }
            }
        }
        Ok(keys)
    }

    pub async fn list_terminal_jobs_without_files(&self) -> Result<Vec<Job>, AppError> {
        let map = self
            .jobs
            .lock()
            .map_err(|_| AppError::Storage("memory job store mutex poisoned".to_string()))?;

        let jobs = map
            .values()
            .filter(|job| is_terminal(job.status) && job.output_files.is_empty())
            .cloned()
            .collect();
        Ok(jobs)
    }

    pub async fn update_job(&self, id: Uuid, patch: JobPatch) -> Result<Job, AppError> {
        let mut map = self
            .jobs
            .lock()
            .map_err(|_| AppError::Storage("memory job store mutex poisoned".to_string()))?;

        let job = map
            .get_mut(&id)
            .ok_or_else(|| AppError::NotFound(format!("job {id} not found")))?;

        if let Some(status) = patch.status {
            job.status = status;
        }
        if let Some(media_kind) = patch.media_kind {
            job.media_kind = media_kind;
        }
        if let Some(title) = patch.title {
            job.title = title;
        }
        if let Some(progress_percent) = patch.progress_percent {
            job.progress_percent = clamp_progress(progress_percent);
        }
        if let Some(downloaded_bytes) = patch.downloaded_bytes {
            job.downloaded_bytes = downloaded_bytes;
        }
        if let Some(total_bytes) = patch.total_bytes {
            job.total_bytes = total_bytes;
        }
        if let Some(speed_bps) = patch.speed_bps {
            job.speed_bps = speed_bps;
        }
        if let Some(output_files) = patch.output_files {
            job.output_files = output_files;
        }
        if let Some(expires_at_ms) = patch.expires_at_ms {
            job.expires_at_ms = expires_at_ms;
        }
        if let Some(error_message) = patch.error_message {
            job.error_message = error_message;
        }

        job.updated_at_ms = now_epoch_ms();
        Ok(job.clone())
    }

    pub async fn delete_job(&self, id: Uuid) -> Result<bool, AppError> {
        let mut map = self
            .jobs
            .lock()
            .map_err(|_| AppError::Storage("memory job store mutex poisoned".to_string()))?;
        Ok(map.remove(&id).is_some())
    }
}

impl JobStore for MemoryJobStore {
    fn insert_job(&self, input: NewJobRecord) -> BoxFuture<'_, Result<Job, AppError>> {
        Box::pin(Self::insert_job(self, input))
    }

    fn get_job(&self, id: Uuid) -> BoxFuture<'_, Result<Option<Job>, AppError>> {
        Box::pin(Self::get_job(self, id))
    }

    fn list_jobs(&self, limit: usize, offset: usize) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(Self::list_jobs(self, limit, offset))
    }

    fn list_jobs_with_stored_files(&self) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(Self::list_jobs_with_stored_files(self))
    }

    fn list_active_stored_keys(&self) -> BoxFuture<'_, Result<Vec<String>, AppError>> {
        Box::pin(Self::list_active_stored_keys(self))
    }

    fn list_terminal_jobs_without_files(&self) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(Self::list_terminal_jobs_without_files(self))
    }

    fn update_job(&self, id: Uuid, patch: JobPatch) -> BoxFuture<'_, Result<Job, AppError>> {
        Box::pin(Self::update_job(self, id, patch))
    }

    fn delete_job(&self, id: Uuid) -> BoxFuture<'_, Result<bool, AppError>> {
        Box::pin(Self::delete_job(self, id))
    }
}

fn is_terminal(status: JobStatus) -> bool {
    matches!(
        status,
        JobStatus::Completed | JobStatus::Failed | JobStatus::Canceled
    )
}

fn clamp_progress(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 100.0)
    }
}
