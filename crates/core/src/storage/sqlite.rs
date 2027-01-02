use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::Mutex;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::Row;
use rusqlite::params;
use uuid::Uuid;

use crate::core::error::AppError;
use crate::core::models::Job;
use crate::core::models::JobLane;
use crate::core::models::JobPatch;
use crate::core::models::JobStatus;
use crate::core::models::MediaKind;
use crate::core::models::NewJobRecord;
use crate::core::models::Platform;
use crate::core::models::StoredFile;
use crate::core::models::now_epoch_ms;
use crate::storage::file_store::BoxFuture;
use crate::storage::job_store::JobStore;

const SCHEMA_SQL: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;

CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY NOT NULL,
    source_url TEXT NOT NULL,
    platform TEXT NOT NULL,
    lane TEXT NOT NULL,
    media_kind TEXT NOT NULL,
    title TEXT,
    status TEXT NOT NULL,
    progress_percent REAL NOT NULL DEFAULT 0.0,
    downloaded_bytes INTEGER NOT NULL DEFAULT 0,
    total_bytes INTEGER,
    speed_bps INTEGER NOT NULL DEFAULT 0,
    output_files_json TEXT NOT NULL DEFAULT '[]',
    expires_at_ms INTEGER,
    error_message TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_jobs_created_at ON jobs(created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_jobs_expires_at ON jobs(expires_at_ms);
";

const SELECT_JOB_COLUMNS: &str = "
    id, source_url, platform, lane, media_kind, title, status,
    progress_percent, downloaded_bytes, total_bytes, speed_bps,
    output_files_json, expires_at_ms, error_message, created_at_ms, updated_at_ms
";

#[derive(Clone)]
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteStore {
    pub fn open(path: &Path) -> Result<Self, AppError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::Storage(format!("failed to create db directory: {e}")))?;
        }

        let conn = Connection::open(path)
            .map_err(|e| AppError::Storage(format!("failed to open sqlite database: {e}")))?;
        init_connection(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn open_in_memory() -> Result<Self, AppError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| AppError::Storage(format!("failed to open in-memory sqlite: {e}")))?;
        init_connection(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    async fn run_blocking<T, F>(&self, op: F) -> Result<T, AppError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, AppError> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn
                .lock()
                .map_err(|_| AppError::Storage("sqlite mutex poisoned".to_string()))?;
            op(&mut guard)
        })
        .await
        .map_err(|e| AppError::Internal(format!("blocking sqlite task failed: {e}")))?
    }

    pub async fn insert_job(&self, input: NewJobRecord) -> Result<Job, AppError> {
        self.run_blocking(move |conn| {
            let now = now_epoch_ms();
            let job = Job {
                id: input.id,
                owner_id: None,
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

            let output_files_json = serde_json::to_string(&job.output_files)
                .map_err(|e| AppError::Storage(format!("failed to serialize output_files: {e}")))?;

            conn.execute(
                "INSERT INTO jobs (
                    id, source_url, platform, lane, media_kind, title, status,
                    progress_percent, downloaded_bytes, total_bytes, speed_bps,
                    output_files_json, expires_at_ms, error_message, created_at_ms, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    job.id.to_string(),
                    job.source_url,
                    job.platform.as_str(),
                    job.lane.as_str(),
                    job.media_kind.as_str(),
                    job.title,
                    job.status.as_str(),
                    f64::from(job.progress_percent),
                    u64_to_i64(job.downloaded_bytes),
                    job.total_bytes.map(u64_to_i64),
                    u64_to_i64(job.speed_bps),
                    output_files_json,
                    job.expires_at_ms,
                    job.error_message,
                    job.created_at_ms,
                    job.updated_at_ms,
                ],
            )
            .map_err(|e| AppError::Storage(format!("failed to insert job: {e}")))?;

            Ok(job)
        })
        .await
    }

    pub async fn get_job(&self, id: Uuid) -> Result<Option<Job>, AppError> {
        self.run_blocking(move |conn| get_job_sync(conn, id)).await
    }

    pub async fn list_jobs(&self, limit: usize, offset: usize) -> Result<Vec<Job>, AppError> {
        let limit = limit.clamp(1, 200) as i64;
        let offset = i64::try_from(offset).unwrap_or(i64::MAX);

        self.run_blocking(move |conn| {
            let sql = format!(
                "SELECT {SELECT_JOB_COLUMNS} FROM jobs ORDER BY created_at_ms DESC, id DESC LIMIT ?1 OFFSET ?2"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| AppError::Storage(format!("failed to prepare list_jobs: {e}")))?;

            let rows = stmt
                .query_map(params![limit, offset], row_to_raw_job)
                .map_err(|e| AppError::Storage(format!("failed to query jobs: {e}")))?;

            let mut jobs = Vec::new();
            for row in rows {
                let raw = row.map_err(|e| AppError::Storage(format!("failed to read row: {e}")))?;
                jobs.push(raw.into_job()?);
            }
            Ok(jobs)
        })
        .await
    }

    pub async fn list_jobs_with_stored_files(&self) -> Result<Vec<Job>, AppError> {
        self.run_blocking(|conn| {
            let sql = format!(
                "SELECT {SELECT_JOB_COLUMNS} FROM jobs
                 WHERE status = 'completed'
                   AND output_files_json != '[]'
                 ORDER BY expires_at_ms ASC, created_at_ms ASC"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| {
                AppError::Storage(format!(
                    "failed to prepare list_jobs_with_stored_files: {e}"
                ))
            })?;

            let rows = stmt
                .query_map([], row_to_raw_job)
                .map_err(|e| AppError::Storage(format!("failed to query terminal jobs: {e}")))?;

            let mut jobs = Vec::new();
            for row in rows {
                let raw = row.map_err(|e| AppError::Storage(format!("failed to read row: {e}")))?;
                jobs.push(raw.into_job()?);
            }
            Ok(jobs)
        })
        .await
    }

    pub async fn list_active_stored_keys(&self) -> Result<Vec<String>, AppError> {
        self.run_blocking(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT output_files_json FROM jobs
                     WHERE status NOT IN ('completed', 'failed', 'canceled')
                       AND output_files_json != '[]'",
                )
                .map_err(|e| {
                    AppError::Storage(format!("failed to prepare list_active_stored_keys: {e}"))
                })?;

            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| {
                    AppError::Storage(format!("failed to query active job files: {e}"))
                })?;

            let mut keys = Vec::new();
            for row in rows {
                let raw =
                    row.map_err(|e| AppError::Storage(format!("failed to read row: {e}")))?;
                let files: Vec<StoredFile> = serde_json::from_str(&raw).map_err(|e| {
                    AppError::Storage(format!("invalid output_files_json on active job: {e}"))
                })?;
                for file in files {
                    keys.push(file.storage_key);
                }
            }
            Ok(keys)
        })
        .await
    }

    pub async fn list_terminal_jobs_without_files(&self) -> Result<Vec<Job>, AppError> {
        self.run_blocking(|conn| {
            let sql = format!(
                "SELECT {SELECT_JOB_COLUMNS} FROM jobs
                 WHERE status IN ('completed', 'failed', 'canceled')
                   AND output_files_json = '[]'"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| {
                AppError::Storage(format!(
                    "failed to prepare list_terminal_jobs_without_files: {e}"
                ))
            })?;

            let rows = stmt
                .query_map([], row_to_raw_job)
                .map_err(|e| AppError::Storage(format!("failed to query terminal jobs: {e}")))?;

            let mut jobs = Vec::new();
            for row in rows {
                let raw = row.map_err(|e| AppError::Storage(format!("failed to read row: {e}")))?;
                jobs.push(raw.into_job()?);
            }
            Ok(jobs)
        })
        .await
    }

    pub async fn update_job(&self, id: Uuid, patch: JobPatch) -> Result<Job, AppError> {
        self.run_blocking(move |conn| {
            let mut job = get_job_sync(conn, id)?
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

            let output_files_json = serde_json::to_string(&job.output_files)
                .map_err(|e| AppError::Storage(format!("failed to serialize output_files: {e}")))?;

            let updated = conn
                .execute(
                    "UPDATE jobs SET
                        status = ?2,
                        media_kind = ?3,
                        title = ?4,
                        progress_percent = ?5,
                        downloaded_bytes = ?6,
                        total_bytes = ?7,
                        speed_bps = ?8,
                        output_files_json = ?9,
                        expires_at_ms = ?10,
                        error_message = ?11,
                        updated_at_ms = ?12
                     WHERE id = ?1",
                    params![
                        job.id.to_string(),
                        job.status.as_str(),
                        job.media_kind.as_str(),
                        job.title,
                        f64::from(job.progress_percent),
                        u64_to_i64(job.downloaded_bytes),
                        job.total_bytes.map(u64_to_i64),
                        u64_to_i64(job.speed_bps),
                        output_files_json,
                        job.expires_at_ms,
                        job.error_message,
                        job.updated_at_ms,
                    ],
                )
                .map_err(|e| AppError::Storage(format!("failed to update job: {e}")))?;

            if updated == 0 {
                return Err(AppError::NotFound(format!("job {id} not found")));
            }

            Ok(job)
        })
        .await
    }

    pub async fn delete_job(&self, id: Uuid) -> Result<bool, AppError> {
        self.run_blocking(move |conn| {
            let deleted = conn
                .execute("DELETE FROM jobs WHERE id = ?1", params![id.to_string()])
                .map_err(|e| AppError::Storage(format!("failed to delete job: {e}")))?;
            Ok(deleted > 0)
        })
        .await
    }

    pub async fn mark_interrupted_jobs_failed(&self) -> Result<usize, AppError> {
        self.run_blocking(|conn| {
            let now = now_epoch_ms();
            let updated = conn
                .execute(
                    "UPDATE jobs
                     SET status = 'failed',
                         error_message = 'Interrupted by server restart',
                         updated_at_ms = ?1
                     WHERE status NOT IN ('completed', 'failed', 'canceled')",
                    params![now],
                )
                .map_err(|e| {
                    AppError::Storage(format!("failed to mark interrupted jobs failed: {e}"))
                })?;
            Ok(updated)
        })
        .await
    }
}

impl JobStore for SqliteStore {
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

fn init_connection(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch(SCHEMA_SQL)
        .map_err(|e| AppError::Storage(format!("failed to initialize sqlite schema: {e}")))
}

fn get_job_sync(conn: &Connection, id: Uuid) -> Result<Option<Job>, AppError> {
    let sql = format!("SELECT {SELECT_JOB_COLUMNS} FROM jobs WHERE id = ?1");
    let raw = conn
        .query_row(&sql, params![id.to_string()], row_to_raw_job)
        .optional()
        .map_err(|e| AppError::Storage(format!("failed to fetch job {id}: {e}")))?;
    raw.map(RawJobRow::into_job).transpose()
}

struct RawJobRow {
    id: String,
    source_url: String,
    platform: String,
    lane: String,
    media_kind: String,
    title: Option<String>,
    status: String,
    progress_percent: f64,
    downloaded_bytes: i64,
    total_bytes: Option<i64>,
    speed_bps: i64,
    output_files_json: String,
    expires_at_ms: Option<i64>,
    error_message: Option<String>,
    created_at_ms: i64,
    updated_at_ms: i64,
}

impl RawJobRow {
    fn into_job(self) -> Result<Job, AppError> {
        let id = Uuid::parse_str(&self.id)
            .map_err(|e| AppError::Storage(format!("invalid job id '{}': {e}", self.id)))?;
        let platform = Platform::from_str(&self.platform).map_err(AppError::Storage)?;
        let lane = JobLane::from_str(&self.lane).map_err(AppError::Storage)?;
        let media_kind = MediaKind::from_str(&self.media_kind).map_err(AppError::Storage)?;
        let status = JobStatus::from_str(&self.status).map_err(AppError::Storage)?;
        let downloaded_bytes = i64_to_u64(self.downloaded_bytes, "downloaded_bytes")?;
        let total_bytes = self
            .total_bytes
            .map(|v| i64_to_u64(v, "total_bytes"))
            .transpose()?;
        let speed_bps = i64_to_u64(self.speed_bps, "speed_bps")?;
        let output_files: Vec<StoredFile> =
            serde_json::from_str(&self.output_files_json).map_err(|e| {
                AppError::Storage(format!("invalid output_files_json for job {id}: {e}"))
            })?;

        Ok(Job {
            id,
            owner_id: None,
            source_url: self.source_url,
            platform,
            lane,
            media_kind,
            title: self.title,
            status,
            progress_percent: clamp_progress(self.progress_percent as f32),
            downloaded_bytes,
            total_bytes,
            speed_bps,
            output_files,
            expires_at_ms: self.expires_at_ms,
            error_message: self.error_message,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

fn row_to_raw_job(row: &Row<'_>) -> rusqlite::Result<RawJobRow> {
    Ok(RawJobRow {
        id: row.get(0)?,
        source_url: row.get(1)?,
        platform: row.get(2)?,
        lane: row.get(3)?,
        media_kind: row.get(4)?,
        title: row.get(5)?,
        status: row.get(6)?,
        progress_percent: row.get(7)?,
        downloaded_bytes: row.get(8)?,
        total_bytes: row.get(9)?,
        speed_bps: row.get(10)?,
        output_files_json: row.get(11)?,
        expires_at_ms: row.get(12)?,
        error_message: row.get(13)?,
        created_at_ms: row.get(14)?,
        updated_at_ms: row.get(15)?,
    })
}

fn clamp_progress(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 100.0)
    }
}

fn u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn i64_to_u64(value: i64, field: &str) -> Result<u64, AppError> {
    u64::try_from(value)
        .map_err(|_| AppError::Storage(format!("negative value for {field}: {value}")))
}
