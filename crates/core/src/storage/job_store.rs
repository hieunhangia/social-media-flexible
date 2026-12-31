use uuid::Uuid;

use crate::core::error::AppError;
use crate::core::models::Job;
use crate::core::models::JobPatch;
use crate::core::models::NewJobRecord;
use crate::storage::file_store::BoxFuture;

pub trait JobStore: Send + Sync {
    fn insert_job(&self, input: NewJobRecord) -> BoxFuture<'_, Result<Job, AppError>>;

    fn get_job(&self, id: Uuid) -> BoxFuture<'_, Result<Option<Job>, AppError>>;

    fn list_jobs(&self, limit: usize, offset: usize) -> BoxFuture<'_, Result<Vec<Job>, AppError>>;

    fn list_jobs_with_stored_files(&self) -> BoxFuture<'_, Result<Vec<Job>, AppError>>;

    fn list_active_stored_keys(&self) -> BoxFuture<'_, Result<Vec<String>, AppError>>;

    fn list_terminal_jobs_without_files(&self) -> BoxFuture<'_, Result<Vec<Job>, AppError>>;

    fn update_job(&self, id: Uuid, patch: JobPatch) -> BoxFuture<'_, Result<Job, AppError>>;

    fn delete_job(&self, id: Uuid) -> BoxFuture<'_, Result<bool, AppError>>;
}
