use std::collections::HashSet;
use std::str::FromStr;

use sqlx::PgPool;
use sqlx::Row;
use sqlx::postgres::PgPoolOptions;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::db::AddWhitelistOutcome;
use crate::db::ServerStore;
use crate::db::UserCookieRecord;
use crate::db::UserRecord;
use crate::db::WhitelistEntry;
use smf_core::core::error::AppError;
use smf_core::core::models::Job;
use smf_core::core::models::JobLane;
use smf_core::core::models::JobPatch;
use smf_core::core::models::JobStatus;
use smf_core::core::models::MediaKind;
use smf_core::core::models::NewJobRecord;
use smf_core::core::models::Platform;
use smf_core::core::models::StoredFile;
use smf_core::core::models::now_epoch_ms;
use smf_core::storage::BoxFuture;
use smf_core::storage::JobStore;

const SELECT_JOB_COLUMNS: &str = "
    id, user_id, source_url, platform, lane, media_kind, title, status,
    progress_percent, downloaded_bytes, total_bytes, speed_bps,
    output_files_json, expires_at_ms, error_message, created_at_ms, updated_at_ms
";

const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS users (
        id UUID PRIMARY KEY,
        google_sub TEXT NOT NULL UNIQUE,
        email TEXT NOT NULL UNIQUE,
        name TEXT,
        avatar_url TEXT,
        created_at_ms BIGINT NOT NULL,
        updated_at_ms BIGINT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS whitelisted_emails (
        id UUID PRIMARY KEY,
        email TEXT NOT NULL UNIQUE,
        added_by_email TEXT,
        created_at_ms BIGINT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS sessions (
        token_hash TEXT PRIMARY KEY,
        user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        expires_at_ms BIGINT NOT NULL,
        created_at_ms BIGINT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions(user_id)",
    "CREATE INDEX IF NOT EXISTS idx_sessions_expires_at ON sessions(expires_at_ms)",
    "CREATE TABLE IF NOT EXISTS user_cookies (
        user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        encrypted_cookie_code TEXT NOT NULL,
        domains_json JSONB NOT NULL DEFAULT '[]'::jsonb,
        updated_at_ms BIGINT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS jobs (
        id UUID PRIMARY KEY,
        user_id UUID REFERENCES users(id) ON DELETE CASCADE,
        source_url TEXT NOT NULL,
        platform TEXT NOT NULL,
        lane TEXT NOT NULL,
        media_kind TEXT NOT NULL,
        title TEXT,
        status TEXT NOT NULL,
        progress_percent REAL NOT NULL DEFAULT 0.0,
        downloaded_bytes BIGINT NOT NULL DEFAULT 0,
        total_bytes BIGINT,
        speed_bps BIGINT NOT NULL DEFAULT 0,
        output_files_json JSONB NOT NULL DEFAULT '[]'::jsonb,
        expires_at_ms BIGINT,
        error_message TEXT,
        created_at_ms BIGINT NOT NULL,
        updated_at_ms BIGINT NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_jobs_user_created ON jobs(user_id, created_at_ms DESC, id DESC)",
    "CREATE INDEX IF NOT EXISTS idx_jobs_expires_at ON jobs(expires_at_ms)",
];

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    pub async fn connect(database_url: &str) -> Result<Self, AppError> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .connect(database_url)
            .await
            .map_err(|e| AppError::Storage(format!("failed to connect to PostgreSQL: {e}")))?;
        Ok(Self { pool })
    }

    pub async fn migrate(&self) -> Result<(), AppError> {
        for stmt in MIGRATIONS {
            sqlx::query(stmt).execute(&self.pool).await.map_err(|e| {
                AppError::Storage(format!("failed to run PostgreSQL migration: {e}"))
            })?;
        }
        Ok(())
    }

    async fn get_job_inner(&self, id: Uuid) -> Result<Option<Job>, AppError> {
        let sql = format!("SELECT {SELECT_JOB_COLUMNS} FROM jobs WHERE id = $1");
        let row = sqlx::query(&sql)
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to fetch job {id}: {e}")))?;
        row.as_ref().map(row_to_job).transpose()
    }
}

impl JobStore for PostgresStore {
    fn insert_job(&self, input: NewJobRecord) -> BoxFuture<'_, Result<Job, AppError>> {
        Box::pin(async move {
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

            let output_files_json = serde_json::to_value(&job.output_files)
                .map_err(|e| AppError::Storage(format!("failed to serialize output_files: {e}")))?;

            sqlx::query(
                "INSERT INTO jobs (
                    id, user_id, source_url, platform, lane, media_kind, title, status,
                    progress_percent, downloaded_bytes, total_bytes, speed_bps,
                    output_files_json, expires_at_ms, error_message, created_at_ms, updated_at_ms
                ) VALUES (
                    $1, $2, $3, $4, $5, $6, $7, $8,
                    $9, $10, $11, $12,
                    $13, $14, $15, $16, $17
                )",
            )
            .bind(job.id)
            .bind(job.owner_id)
            .bind(&job.source_url)
            .bind(job.platform.as_str())
            .bind(job.lane.as_str())
            .bind(job.media_kind.as_str())
            .bind(&job.title)
            .bind(job.status.as_str())
            .bind(job.progress_percent)
            .bind(u64_to_i64(job.downloaded_bytes))
            .bind(job.total_bytes.map(u64_to_i64))
            .bind(u64_to_i64(job.speed_bps))
            .bind(output_files_json)
            .bind(job.expires_at_ms)
            .bind(&job.error_message)
            .bind(job.created_at_ms)
            .bind(job.updated_at_ms)
            .execute(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to insert job: {e}")))?;

            Ok(job)
        })
    }

    fn get_job(&self, id: Uuid) -> BoxFuture<'_, Result<Option<Job>, AppError>> {
        Box::pin(self.get_job_inner(id))
    }

    fn list_jobs(&self, limit: usize, offset: usize) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(async move {
            let limit = limit.clamp(1, 200) as i64;
            let offset = i64::try_from(offset).unwrap_or(i64::MAX);
            let sql = format!(
                "SELECT {SELECT_JOB_COLUMNS} FROM jobs ORDER BY created_at_ms DESC, id DESC LIMIT $1 OFFSET $2"
            );
            let rows = sqlx::query(&sql)
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| AppError::Storage(format!("failed to list jobs: {e}")))?;
            rows.iter().map(row_to_job).collect()
        })
    }

    fn list_jobs_with_stored_files(&self) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(async move {
            let sql = format!(
                "SELECT {SELECT_JOB_COLUMNS} FROM jobs
                 WHERE status = 'completed'
                   AND jsonb_array_length(output_files_json) > 0
                 ORDER BY expires_at_ms ASC NULLS LAST, created_at_ms ASC"
            );
            let rows = sqlx::query(&sql)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| {
                    AppError::Storage(format!("failed to list jobs with stored files: {e}"))
                })?;
            rows.iter().map(row_to_job).collect()
        })
    }

    fn list_active_stored_keys(&self) -> BoxFuture<'_, Result<Vec<String>, AppError>> {
        Box::pin(async move {
            let rows = sqlx::query(
                "SELECT output_files_json FROM jobs
                 WHERE status NOT IN ('completed', 'failed', 'canceled')
                   AND jsonb_array_length(output_files_json) > 0",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to list active stored keys: {e}")))?;

            let mut keys = Vec::new();
            for row in rows {
                let raw: serde_json::Value = row
                    .try_get(0)
                    .map_err(|e| AppError::Storage(format!("failed to read output_files_json: {e}")))?;
                let files: Vec<StoredFile> = serde_json::from_value(raw).map_err(|e| {
                    AppError::Storage(format!("invalid output_files_json on active job: {e}"))
                })?;
                for file in files {
                    keys.push(file.storage_key);
                }
            }
            Ok(keys)
        })
    }

    fn list_terminal_jobs_without_files(&self) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(async move {
            let sql = format!(
                "SELECT {SELECT_JOB_COLUMNS} FROM jobs
                 WHERE status IN ('completed', 'failed', 'canceled')
                   AND jsonb_array_length(output_files_json) = 0"
            );
            let rows = sqlx::query(&sql)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| {
                    AppError::Storage(format!("failed to list terminal jobs without files: {e}"))
                })?;
            rows.iter().map(row_to_job).collect()
        })
    }

    fn update_job(&self, id: Uuid, patch: JobPatch) -> BoxFuture<'_, Result<Job, AppError>> {
        Box::pin(async move {
            let mut job = self
                .get_job_inner(id)
                .await?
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
            let output_files_json = serde_json::to_value(&job.output_files)
                .map_err(|e| AppError::Storage(format!("failed to serialize output_files: {e}")))?;

            let res = sqlx::query(
                "UPDATE jobs SET
                    status = $2,
                    media_kind = $3,
                    title = $4,
                    progress_percent = $5,
                    downloaded_bytes = $6,
                    total_bytes = $7,
                    speed_bps = $8,
                    output_files_json = $9,
                    expires_at_ms = $10,
                    error_message = $11,
                    updated_at_ms = $12
                 WHERE id = $1",
            )
            .bind(job.id)
            .bind(job.status.as_str())
            .bind(job.media_kind.as_str())
            .bind(&job.title)
            .bind(job.progress_percent)
            .bind(u64_to_i64(job.downloaded_bytes))
            .bind(job.total_bytes.map(u64_to_i64))
            .bind(u64_to_i64(job.speed_bps))
            .bind(output_files_json)
            .bind(job.expires_at_ms)
            .bind(&job.error_message)
            .bind(job.updated_at_ms)
            .execute(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to update job: {e}")))?;

            if res.rows_affected() == 0 {
                return Err(AppError::NotFound(format!("job {id} not found")));
            }
            Ok(job)
        })
    }

    fn delete_job(&self, id: Uuid) -> BoxFuture<'_, Result<bool, AppError>> {
        Box::pin(async move {
            let res = sqlx::query("DELETE FROM jobs WHERE id = $1")
                .bind(id)
                .execute(&self.pool)
                .await
                .map_err(|e| AppError::Storage(format!("failed to delete job: {e}")))?;
            Ok(res.rows_affected() > 0)
        })
    }
}

impl ServerStore for PostgresStore {
    fn upsert_google_user<'a>(
        &'a self,
        google_sub: &'a str,
        email: &'a str,
        name: Option<&'a str>,
        avatar_url: Option<&'a str>,
    ) -> BoxFuture<'a, Result<UserRecord, AppError>> {
        Box::pin(async move {
            let now = now_epoch_ms();
            let normalized_email = email.trim().to_ascii_lowercase();
            let new_id = Uuid::new_v4();

            // Check if a user already exists by google_sub or email.
            let existing = sqlx::query(
                "SELECT id FROM users WHERE google_sub = $1 OR email = $2
                 ORDER BY CASE WHEN google_sub = $1 THEN 0 ELSE 1 END
                 LIMIT 1",
            )
            .bind(google_sub)
            .bind(&normalized_email)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to lookup user: {e}")))?;

            let row = if let Some(found) = existing {
                let id: Uuid = found
                    .try_get(0)
                    .map_err(|e| AppError::Storage(format!("failed to read user id: {e}")))?;
                sqlx::query(
                    "UPDATE users
                     SET google_sub = $2, email = $3, name = $4, avatar_url = $5, updated_at_ms = $6
                     WHERE id = $1
                     RETURNING id, google_sub, email, name, avatar_url, created_at_ms, updated_at_ms",
                )
                .bind(id)
                .bind(google_sub)
                .bind(&normalized_email)
                .bind(name)
                .bind(avatar_url)
                .bind(now)
                .fetch_one(&self.pool)
                .await
                .map_err(|e| AppError::Storage(format!("failed to update user: {e}")))?
            } else {
                sqlx::query(
                    "INSERT INTO users (id, google_sub, email, name, avatar_url, created_at_ms, updated_at_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                     RETURNING id, google_sub, email, name, avatar_url, created_at_ms, updated_at_ms",
                )
                .bind(new_id)
                .bind(google_sub)
                .bind(&normalized_email)
                .bind(name)
                .bind(avatar_url)
                .bind(now)
                .bind(now)
                .fetch_one(&self.pool)
                .await
                .map_err(|e| AppError::Storage(format!("failed to insert user: {e}")))?
            };

            row_to_user(&row)
        })
    }

    fn create_session<'a>(
        &'a self,
        token_hash: &'a str,
        user_id: Uuid,
        expires_at_ms: i64,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            let now = now_epoch_ms();
            sqlx::query(
                "INSERT INTO sessions (token_hash, user_id, expires_at_ms, created_at_ms)
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(token_hash)
            .bind(user_id)
            .bind(expires_at_ms)
            .bind(now)
            .execute(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to create session: {e}")))?;
            Ok(())
        })
    }

    fn get_session_user<'a>(
        &'a self,
        token_hash: &'a str,
        now_ms: i64,
    ) -> BoxFuture<'a, Result<Option<UserRecord>, AppError>> {
        Box::pin(async move {
            let row = sqlx::query(
                "SELECT u.id, u.google_sub, u.email, u.name, u.avatar_url, u.created_at_ms, u.updated_at_ms
                 FROM sessions s
                 INNER JOIN users u ON u.id = s.user_id
                 WHERE s.token_hash = $1 AND s.expires_at_ms > $2",
            )
            .bind(token_hash)
            .bind(now_ms)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to query session: {e}")))?;
            row.as_ref().map(row_to_user).transpose()
        })
    }

    fn delete_session<'a>(&'a self, token_hash: &'a str) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            sqlx::query("DELETE FROM sessions WHERE token_hash = $1")
                .bind(token_hash)
                .execute(&self.pool)
                .await
                .map_err(|e| AppError::Storage(format!("failed to delete session: {e}")))?;
            Ok(())
        })
    }

    fn delete_sessions_by_email<'a>(
        &'a self,
        email: &'a str,
    ) -> BoxFuture<'a, Result<usize, AppError>> {
        Box::pin(async move {
            let normalized = email.trim().to_ascii_lowercase();
            let res = sqlx::query(
                "DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE email = $1)",
            )
            .bind(normalized)
            .execute(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to revoke user sessions: {e}")))?;
            Ok(res.rows_affected() as usize)
        })
    }

    fn delete_expired_sessions(&self, now_ms: i64) -> BoxFuture<'_, Result<usize, AppError>> {
        Box::pin(async move {
            let res = sqlx::query("DELETE FROM sessions WHERE expires_at_ms <= $1")
                .bind(now_ms)
                .execute(&self.pool)
                .await
                .map_err(|e| AppError::Storage(format!("failed to prune expired sessions: {e}")))?;
            Ok(res.rows_affected() as usize)
        })
    }

    fn is_email_whitelisted<'a>(&'a self, email: &'a str) -> BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(async move {
            let normalized = email.trim().to_ascii_lowercase();
            let row = sqlx::query("SELECT 1 FROM whitelisted_emails WHERE email = $1 LIMIT 1")
                .bind(normalized)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| AppError::Storage(format!("failed to check whitelist: {e}")))?;
            Ok(row.is_some())
        })
    }

    fn list_whitelisted_emails(&self) -> BoxFuture<'_, Result<Vec<WhitelistEntry>, AppError>> {
        Box::pin(async move {
            let rows = sqlx::query(
                "SELECT id, email, added_by_email, created_at_ms
                 FROM whitelisted_emails
                 ORDER BY created_at_ms DESC, email ASC",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to list whitelist: {e}")))?;
            rows.iter().map(row_to_whitelist_entry).collect()
        })
    }

    fn add_whitelisted_email<'a>(
        &'a self,
        email: &'a str,
        added_by_email: Option<&'a str>,
    ) -> BoxFuture<'a, Result<AddWhitelistOutcome, AppError>> {
        Box::pin(async move {
            let id = Uuid::new_v4();
            let normalized = email.trim().to_ascii_lowercase();
            let now = now_epoch_ms();
            let res = sqlx::query(
                "INSERT INTO whitelisted_emails (id, email, added_by_email, created_at_ms)
                 VALUES ($1, $2, $3, $4)
                 RETURNING id, email, added_by_email, created_at_ms",
            )
            .bind(id)
            .bind(&normalized)
            .bind(added_by_email)
            .bind(now)
            .fetch_one(&self.pool)
            .await;

            match res {
                Ok(row) => Ok(AddWhitelistOutcome::Added(row_to_whitelist_entry(&row)?)),
                Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
                    Ok(AddWhitelistOutcome::AlreadyExists)
                }
                Err(e) => Err(AppError::Storage(format!("failed to add whitelisted email: {e}"))),
            }
        })
    }

    fn delete_whitelisted_email(
        &self,
        id: Uuid,
    ) -> BoxFuture<'_, Result<Option<WhitelistEntry>, AppError>> {
        Box::pin(async move {
            let row = sqlx::query(
                "DELETE FROM whitelisted_emails
                 WHERE id = $1
                 RETURNING id, email, added_by_email, created_at_ms",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to delete whitelisted email: {e}")))?;
            row.as_ref().map(row_to_whitelist_entry).transpose()
        })
    }

    fn get_user_cookie(
        &self,
        user_id: Uuid,
    ) -> BoxFuture<'_, Result<Option<UserCookieRecord>, AppError>> {
        Box::pin(async move {
            let row = sqlx::query(
                "SELECT user_id, encrypted_cookie_code, domains_json, updated_at_ms
                 FROM user_cookies
                 WHERE user_id = $1",
            )
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to fetch user cookie: {e}")))?;
            row.as_ref().map(row_to_user_cookie).transpose()
        })
    }

    fn upsert_user_cookie<'a>(
        &'a self,
        user_id: Uuid,
        encrypted_cookie_code: &'a str,
        domains: &'a [String],
        now_ms: i64,
    ) -> BoxFuture<'a, Result<UserCookieRecord, AppError>> {
        Box::pin(async move {
            let domains_json = serde_json::to_value(domains)
                .map_err(|e| AppError::Storage(format!("failed to serialize domains: {e}")))?;
            let row = sqlx::query(
                "INSERT INTO user_cookies (user_id, encrypted_cookie_code, domains_json, updated_at_ms)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (user_id) DO UPDATE
                 SET encrypted_cookie_code = EXCLUDED.encrypted_cookie_code,
                     domains_json = EXCLUDED.domains_json,
                     updated_at_ms = EXCLUDED.updated_at_ms
                 RETURNING user_id, encrypted_cookie_code, domains_json, updated_at_ms",
            )
            .bind(user_id)
            .bind(encrypted_cookie_code)
            .bind(domains_json)
            .bind(now_ms)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| AppError::Storage(format!("failed to save user cookie: {e}")))?;
            row_to_user_cookie(&row)
        })
    }

    fn delete_user_cookie(&self, user_id: Uuid) -> BoxFuture<'_, Result<bool, AppError>> {
        Box::pin(async move {
            let res = sqlx::query("DELETE FROM user_cookies WHERE user_id = $1")
                .bind(user_id)
                .execute(&self.pool)
                .await
                .map_err(|e| AppError::Storage(format!("failed to delete user cookie: {e}")))?;
            Ok(res.rows_affected() > 0)
        })
    }

    fn list_jobs_for_user(
        &self,
        user_id: Uuid,
        limit: usize,
        offset: usize,
    ) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(async move {
            let limit = limit.clamp(1, 200) as i64;
            let offset = i64::try_from(offset).unwrap_or(i64::MAX);
            let sql = format!(
                "SELECT {SELECT_JOB_COLUMNS} FROM jobs
                 WHERE user_id = $1
                 ORDER BY created_at_ms DESC, id DESC
                 LIMIT $2 OFFSET $3"
            );
            let rows = sqlx::query(&sql)
                .bind(user_id)
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| AppError::Storage(format!("failed to list user jobs: {e}")))?;
            rows.iter().map(row_to_job).collect()
        })
    }

    fn list_terminal_jobs_for_user(
        &self,
        user_id: Uuid,
    ) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(async move {
            let sql = format!(
                "SELECT {SELECT_JOB_COLUMNS} FROM jobs
                 WHERE user_id = $1
                   AND status IN ('completed', 'failed', 'canceled')"
            );
            let rows = sqlx::query(&sql)
                .bind(user_id)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| {
                    AppError::Storage(format!("failed to list terminal jobs for user: {e}"))
                })?;
            rows.iter().map(row_to_job).collect()
        })
    }

    fn mark_interrupted_jobs_failed(&self) -> BoxFuture<'_, Result<usize, AppError>> {
        Box::pin(async move {
            let now = now_epoch_ms();
            let res = sqlx::query(
                "UPDATE jobs
                 SET status = 'failed',
                     speed_bps = 0,
                     error_message = 'Interrupted by server restart',
                     updated_at_ms = $1
                 WHERE status NOT IN ('completed', 'failed', 'canceled')",
            )
            .bind(now)
            .execute(&self.pool)
            .await
            .map_err(|e| {
                AppError::Storage(format!("failed to mark interrupted jobs failed: {e}"))
            })?;
            Ok(res.rows_affected() as usize)
        })
    }

    fn clear_missing_output_files<'a>(
        &'a self,
        existing_keys: &'a HashSet<String>,
    ) -> BoxFuture<'a, Result<usize, AppError>> {
        Box::pin(async move {
            let rows = sqlx::query(
                "SELECT id, output_files_json FROM jobs WHERE jsonb_array_length(output_files_json) > 0",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| {
                AppError::Storage(format!("failed to scan jobs for missing files: {e}"))
            })?;

            let now = now_epoch_ms();
            let mut cleared = 0usize;
            for row in rows {
                let id: Uuid = row
                    .try_get(0)
                    .map_err(|e| AppError::Storage(format!("failed to read job id: {e}")))?;
                let raw: serde_json::Value = row.try_get(1).map_err(|e| {
                    AppError::Storage(format!("failed to read output_files_json: {e}"))
                })?;
                let files: Vec<StoredFile> = serde_json::from_value(raw).unwrap_or_default();
                let all_present = !files.is_empty()
                    && files
                        .iter()
                        .all(|f| existing_keys.contains(f.storage_key.as_str()));
                if !all_present {
                    sqlx::query(
                        "UPDATE jobs SET output_files_json = '[]'::jsonb, updated_at_ms = $2 WHERE id = $1",
                    )
                    .bind(id)
                    .bind(now)
                    .execute(&self.pool)
                    .await
                    .map_err(|e| {
                        AppError::Storage(format!("failed to clear missing output_files: {e}"))
                    })?;
                    cleared = cleared.saturating_add(1);
                }
            }
            Ok(cleared)
        })
    }
}

fn row_to_user(row: &PgRow) -> Result<UserRecord, AppError> {
    Ok(UserRecord {
        id: row
            .try_get(0)
            .map_err(|e| AppError::Storage(format!("user.id: {e}")))?,
        google_sub: row
            .try_get(1)
            .map_err(|e| AppError::Storage(format!("user.google_sub: {e}")))?,
        email: row
            .try_get(2)
            .map_err(|e| AppError::Storage(format!("user.email: {e}")))?,
        name: row
            .try_get(3)
            .map_err(|e| AppError::Storage(format!("user.name: {e}")))?,
        avatar_url: row
            .try_get(4)
            .map_err(|e| AppError::Storage(format!("user.avatar_url: {e}")))?,
        created_at_ms: row
            .try_get(5)
            .map_err(|e| AppError::Storage(format!("user.created_at_ms: {e}")))?,
        updated_at_ms: row
            .try_get(6)
            .map_err(|e| AppError::Storage(format!("user.updated_at_ms: {e}")))?,
    })
}

fn row_to_whitelist_entry(row: &PgRow) -> Result<WhitelistEntry, AppError> {
    Ok(WhitelistEntry {
        id: row
            .try_get(0)
            .map_err(|e| AppError::Storage(format!("whitelist.id: {e}")))?,
        email: row
            .try_get(1)
            .map_err(|e| AppError::Storage(format!("whitelist.email: {e}")))?,
        added_by_email: row
            .try_get(2)
            .map_err(|e| AppError::Storage(format!("whitelist.added_by_email: {e}")))?,
        created_at_ms: row
            .try_get(3)
            .map_err(|e| AppError::Storage(format!("whitelist.created_at_ms: {e}")))?,
    })
}

fn row_to_user_cookie(row: &PgRow) -> Result<UserCookieRecord, AppError> {
    let raw_domains: serde_json::Value = row
        .try_get(2)
        .map_err(|e| AppError::Storage(format!("user_cookie.domains_json: {e}")))?;
    let domains: Vec<String> = serde_json::from_value(raw_domains).unwrap_or_default();
    Ok(UserCookieRecord {
        user_id: row
            .try_get(0)
            .map_err(|e| AppError::Storage(format!("user_cookie.user_id: {e}")))?,
        encrypted_cookie_code: row
            .try_get(1)
            .map_err(|e| AppError::Storage(format!("user_cookie.encrypted_cookie_code: {e}")))?,
        domains,
        updated_at_ms: row
            .try_get(3)
            .map_err(|e| AppError::Storage(format!("user_cookie.updated_at_ms: {e}")))?,
    })
}

fn row_to_job(row: &PgRow) -> Result<Job, AppError> {
    let id: Uuid = row
        .try_get(0)
        .map_err(|e| AppError::Storage(format!("job.id: {e}")))?;
    let owner_id: Option<Uuid> = row
        .try_get(1)
        .map_err(|e| AppError::Storage(format!("job.user_id: {e}")))?;
    let source_url: String = row
        .try_get(2)
        .map_err(|e| AppError::Storage(format!("job.source_url: {e}")))?;
    let platform_str: String = row
        .try_get(3)
        .map_err(|e| AppError::Storage(format!("job.platform: {e}")))?;
    let lane_str: String = row
        .try_get(4)
        .map_err(|e| AppError::Storage(format!("job.lane: {e}")))?;
    let media_kind_str: String = row
        .try_get(5)
        .map_err(|e| AppError::Storage(format!("job.media_kind: {e}")))?;
    let title: Option<String> = row
        .try_get(6)
        .map_err(|e| AppError::Storage(format!("job.title: {e}")))?;
    let status_str: String = row
        .try_get(7)
        .map_err(|e| AppError::Storage(format!("job.status: {e}")))?;
    let progress_percent: f32 = row
        .try_get(8)
        .map_err(|e| AppError::Storage(format!("job.progress_percent: {e}")))?;
    let downloaded_bytes_i64: i64 = row
        .try_get(9)
        .map_err(|e| AppError::Storage(format!("job.downloaded_bytes: {e}")))?;
    let total_bytes_i64: Option<i64> = row
        .try_get(10)
        .map_err(|e| AppError::Storage(format!("job.total_bytes: {e}")))?;
    let speed_bps_i64: i64 = row
        .try_get(11)
        .map_err(|e| AppError::Storage(format!("job.speed_bps: {e}")))?;
    let raw_files: serde_json::Value = row
        .try_get(12)
        .map_err(|e| AppError::Storage(format!("job.output_files_json: {e}")))?;
    let expires_at_ms: Option<i64> = row
        .try_get(13)
        .map_err(|e| AppError::Storage(format!("job.expires_at_ms: {e}")))?;
    let error_message: Option<String> = row
        .try_get(14)
        .map_err(|e| AppError::Storage(format!("job.error_message: {e}")))?;
    let created_at_ms: i64 = row
        .try_get(15)
        .map_err(|e| AppError::Storage(format!("job.created_at_ms: {e}")))?;
    let updated_at_ms: i64 = row
        .try_get(16)
        .map_err(|e| AppError::Storage(format!("job.updated_at_ms: {e}")))?;

    let platform = Platform::from_str(&platform_str).map_err(AppError::Storage)?;
    let lane = JobLane::from_str(&lane_str).map_err(AppError::Storage)?;
    let media_kind = MediaKind::from_str(&media_kind_str).map_err(AppError::Storage)?;
    let status = JobStatus::from_str(&status_str).map_err(AppError::Storage)?;
    let output_files: Vec<StoredFile> = serde_json::from_value(raw_files).map_err(|e| {
        AppError::Storage(format!("invalid output_files_json for job {id}: {e}"))
    })?;

    Ok(Job {
        id,
        owner_id,
        source_url,
        platform,
        lane,
        media_kind,
        title,
        status,
        progress_percent: clamp_progress(progress_percent),
        downloaded_bytes: i64_to_u64(downloaded_bytes_i64, "downloaded_bytes")?,
        total_bytes: total_bytes_i64
            .map(|v| i64_to_u64(v, "total_bytes"))
            .transpose()?,
        speed_bps: i64_to_u64(speed_bps_i64, "speed_bps")?,
        output_files,
        expires_at_ms,
        error_message,
        created_at_ms,
        updated_at_ms,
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
