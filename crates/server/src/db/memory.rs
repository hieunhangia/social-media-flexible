use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::Mutex;

use uuid::Uuid;

use crate::db::AddWhitelistOutcome;
use crate::db::ServerStore;
use crate::db::UserCookieRecord;
use crate::db::UserRecord;
use crate::db::WhitelistEntry;
use smf_core::core::error::AppError;
use smf_core::core::models::Job;
use smf_core::core::models::JobPatch;
use smf_core::core::models::JobStatus;
use smf_core::core::models::NewJobRecord;
use smf_core::core::models::now_epoch_ms;
use smf_core::storage::BoxFuture;
use smf_core::storage::JobStore;
use smf_core::storage::MemoryJobStore;

#[derive(Clone, Default)]
struct AuthState {
    users_by_id: HashMap<Uuid, UserRecord>,
    sessions: HashMap<String, (Uuid, i64)>,
    whitelist: HashMap<Uuid, WhitelistEntry>,
    cookies: HashMap<Uuid, UserCookieRecord>,
}

#[derive(Clone, Default)]
pub struct MemoryServerStore {
    jobs: MemoryJobStore,
    auth: Arc<Mutex<AuthState>>,
}

impl MemoryServerStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn seed_user_session_sync(
        &self,
        google_sub: &str,
        email: &str,
        token_hash: &str,
        expires_at_ms: i64,
    ) -> Uuid {
        let mut auth = self.auth.lock().expect("auth store mutex poisoned");
        let now = now_epoch_ms();
        let normalized_email = email.trim().to_ascii_lowercase();
        let user_id = auth
            .users_by_id
            .values()
            .find(|u| u.google_sub == google_sub)
            .or_else(|| auth.users_by_id.values().find(|u| u.email == normalized_email))
            .map(|u| u.id)
            .unwrap_or_else(|| {
                let id = Uuid::new_v4();
                auth.users_by_id.insert(
                    id,
                    UserRecord {
                        id,
                        google_sub: google_sub.to_owned(),
                        email: normalized_email,
                        name: Some(email.to_owned()),
                        avatar_url: None,
                        created_at_ms: now,
                        updated_at_ms: now,
                    },
                );
                id
            });
        auth.sessions
            .insert(token_hash.to_owned(), (user_id, expires_at_ms));
        user_id
    }

    pub fn add_whitelisted_email_sync(&self, email: &str, added_by_email: Option<&str>) {
        let normalized = email.trim().to_ascii_lowercase();
        let mut auth = self.auth.lock().expect("auth store mutex poisoned");
        if auth.whitelist.values().any(|e| e.email == normalized) {
            return;
        }
        let id = Uuid::new_v4();
        auth.whitelist.insert(
            id,
            WhitelistEntry {
                id,
                email: normalized,
                added_by_email: added_by_email.map(ToOwned::to_owned),
                created_at_ms: now_epoch_ms(),
            },
        );
    }
}

impl JobStore for MemoryServerStore {
    fn insert_job(&self, input: NewJobRecord) -> BoxFuture<'_, Result<Job, AppError>> {
        Box::pin(self.jobs.insert_job(input))
    }

    fn get_job(&self, id: Uuid) -> BoxFuture<'_, Result<Option<Job>, AppError>> {
        Box::pin(self.jobs.get_job(id))
    }

    fn list_jobs(&self, limit: usize, offset: usize) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(self.jobs.list_jobs(limit, offset))
    }

    fn list_jobs_with_stored_files(&self) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(self.jobs.list_jobs_with_stored_files())
    }

    fn list_active_stored_keys(&self) -> BoxFuture<'_, Result<Vec<String>, AppError>> {
        Box::pin(self.jobs.list_active_stored_keys())
    }

    fn list_terminal_jobs_without_files(&self) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(self.jobs.list_terminal_jobs_without_files())
    }

    fn update_job(&self, id: Uuid, patch: JobPatch) -> BoxFuture<'_, Result<Job, AppError>> {
        Box::pin(self.jobs.update_job(id, patch))
    }

    fn delete_job(&self, id: Uuid) -> BoxFuture<'_, Result<bool, AppError>> {
        Box::pin(self.jobs.delete_job(id))
    }
}

impl ServerStore for MemoryServerStore {
    fn upsert_google_user<'a>(
        &'a self,
        google_sub: &'a str,
        email: &'a str,
        name: Option<&'a str>,
        avatar_url: Option<&'a str>,
    ) -> BoxFuture<'a, Result<UserRecord, AppError>> {
        Box::pin(async move {
            let mut auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            let now = now_epoch_ms();
            let normalized_email = email.trim().to_ascii_lowercase();

            let existing_id = auth
                .users_by_id
                .values()
                .find(|u| u.google_sub == google_sub)
                .or_else(|| {
                    auth.users_by_id
                        .values()
                        .find(|u| u.email == normalized_email)
                })
                .map(|u| u.id);

            let user = if let Some(id) = existing_id {
                let entry = auth.users_by_id.get_mut(&id).expect("existing user");
                entry.google_sub = google_sub.to_owned();
                entry.email = normalized_email;
                entry.name = name.map(ToOwned::to_owned);
                entry.avatar_url = avatar_url.map(ToOwned::to_owned);
                entry.updated_at_ms = now;
                entry.clone()
            } else {
                let record = UserRecord {
                    id: Uuid::new_v4(),
                    google_sub: google_sub.to_owned(),
                    email: normalized_email,
                    name: name.map(ToOwned::to_owned),
                    avatar_url: avatar_url.map(ToOwned::to_owned),
                    created_at_ms: now,
                    updated_at_ms: now,
                };
                auth.users_by_id.insert(record.id, record.clone());
                record
            };
            Ok(user)
        })
    }

    fn create_session<'a>(
        &'a self,
        token_hash: &'a str,
        user_id: Uuid,
        expires_at_ms: i64,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            let mut auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            auth.sessions
                .insert(token_hash.to_owned(), (user_id, expires_at_ms));
            Ok(())
        })
    }

    fn get_session_user<'a>(
        &'a self,
        token_hash: &'a str,
        now_ms: i64,
    ) -> BoxFuture<'a, Result<Option<UserRecord>, AppError>> {
        Box::pin(async move {
            let auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            let Some((user_id, expires_at_ms)) = auth.sessions.get(token_hash).copied() else {
                return Ok(None);
            };
            if expires_at_ms <= now_ms {
                return Ok(None);
            }
            Ok(auth.users_by_id.get(&user_id).cloned())
        })
    }

    fn delete_session<'a>(&'a self, token_hash: &'a str) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            let mut auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            auth.sessions.remove(token_hash);
            Ok(())
        })
    }

    fn delete_sessions_by_email<'a>(
        &'a self,
        email: &'a str,
    ) -> BoxFuture<'a, Result<usize, AppError>> {
        Box::pin(async move {
            let normalized = email.trim().to_ascii_lowercase();
            let mut auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            let target_ids: HashSet<Uuid> = auth
                .users_by_id
                .values()
                .filter(|u| u.email == normalized)
                .map(|u| u.id)
                .collect();
            let before = auth.sessions.len();
            auth.sessions
                .retain(|_, (uid, _)| !target_ids.contains(uid));
            Ok(before.saturating_sub(auth.sessions.len()))
        })
    }

    fn delete_expired_sessions(&self, now_ms: i64) -> BoxFuture<'_, Result<usize, AppError>> {
        Box::pin(async move {
            let mut auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            let before = auth.sessions.len();
            auth.sessions.retain(|_, (_, exp)| *exp > now_ms);
            Ok(before.saturating_sub(auth.sessions.len()))
        })
    }

    fn is_email_whitelisted<'a>(&'a self, email: &'a str) -> BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(async move {
            let normalized = email.trim().to_ascii_lowercase();
            let auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            Ok(auth.whitelist.values().any(|entry| entry.email == normalized))
        })
    }

    fn list_whitelisted_emails(&self) -> BoxFuture<'_, Result<Vec<WhitelistEntry>, AppError>> {
        Box::pin(async move {
            let auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            let mut entries: Vec<WhitelistEntry> = auth.whitelist.values().cloned().collect();
            entries.sort_by(|a, b| {
                b.created_at_ms
                    .cmp(&a.created_at_ms)
                    .then_with(|| a.email.cmp(&b.email))
            });
            Ok(entries)
        })
    }

    fn add_whitelisted_email<'a>(
        &'a self,
        email: &'a str,
        added_by_email: Option<&'a str>,
    ) -> BoxFuture<'a, Result<AddWhitelistOutcome, AppError>> {
        Box::pin(async move {
            let normalized = email.trim().to_ascii_lowercase();
            let mut auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            if auth.whitelist.values().any(|e| e.email == normalized) {
                return Ok(AddWhitelistOutcome::AlreadyExists);
            }
            let entry = WhitelistEntry {
                id: Uuid::new_v4(),
                email: normalized,
                added_by_email: added_by_email.map(ToOwned::to_owned),
                created_at_ms: now_epoch_ms(),
            };
            auth.whitelist.insert(entry.id, entry.clone());
            Ok(AddWhitelistOutcome::Added(entry))
        })
    }

    fn delete_whitelisted_email(
        &self,
        id: Uuid,
    ) -> BoxFuture<'_, Result<Option<WhitelistEntry>, AppError>> {
        Box::pin(async move {
            let mut auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            Ok(auth.whitelist.remove(&id))
        })
    }

    fn get_user_cookie(
        &self,
        user_id: Uuid,
    ) -> BoxFuture<'_, Result<Option<UserCookieRecord>, AppError>> {
        Box::pin(async move {
            let auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            Ok(auth.cookies.get(&user_id).cloned())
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
            let mut auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            let record = UserCookieRecord {
                user_id,
                encrypted_cookie_code: encrypted_cookie_code.to_owned(),
                domains: domains.to_vec(),
                updated_at_ms: now_ms,
            };
            auth.cookies.insert(user_id, record.clone());
            Ok(record)
        })
    }

    fn delete_user_cookie(&self, user_id: Uuid) -> BoxFuture<'_, Result<bool, AppError>> {
        Box::pin(async move {
            let mut auth = self
                .auth
                .lock()
                .map_err(|_| AppError::Storage("auth store mutex poisoned".to_owned()))?;
            Ok(auth.cookies.remove(&user_id).is_some())
        })
    }

    fn list_jobs_for_user(
        &self,
        user_id: Uuid,
        limit: usize,
        offset: usize,
    ) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(async move {
            let all = self.jobs.list_jobs(200, 0).await?;
            Ok(all
                .into_iter()
                .filter(|j| j.owner_id == Some(user_id))
                .skip(offset)
                .take(limit.clamp(1, 200))
                .collect())
        })
    }

    fn list_terminal_jobs_for_user(
        &self,
        user_id: Uuid,
    ) -> BoxFuture<'_, Result<Vec<Job>, AppError>> {
        Box::pin(async move {
            let all = self.jobs.list_jobs(200, 0).await?;
            Ok(all
                .into_iter()
                .filter(|j| {
                    j.owner_id == Some(user_id)
                        && matches!(
                            j.status,
                            JobStatus::Completed | JobStatus::Failed | JobStatus::Canceled
                        )
                })
                .collect())
        })
    }

    fn mark_interrupted_jobs_failed(&self) -> BoxFuture<'_, Result<usize, AppError>> {
        Box::pin(async move {
            let all = self.jobs.list_jobs(200, 0).await?;
            let mut updated = 0usize;
            for job in all {
                if !matches!(
                    job.status,
                    JobStatus::Completed | JobStatus::Failed | JobStatus::Canceled
                ) {
                    self.jobs
                        .update_job(
                            job.id,
                            JobPatch {
                                status: Some(JobStatus::Failed),
                                speed_bps: Some(0),
                                error_message: Some(Some(
                                    "Interrupted by server restart".to_owned(),
                                )),
                                ..JobPatch::default()
                            },
                        )
                        .await?;
                    updated = updated.saturating_add(1);
                }
            }
            Ok(updated)
        })
    }

    fn clear_missing_output_files<'a>(
        &'a self,
        existing_keys: &'a HashSet<String>,
    ) -> BoxFuture<'a, Result<usize, AppError>> {
        Box::pin(async move {
            let all = self.jobs.list_jobs(200, 0).await?;
            let mut cleared = 0usize;
            for job in all {
                if job.output_files.is_empty() {
                    continue;
                }
                let all_present = job
                    .output_files
                    .iter()
                    .all(|f| existing_keys.contains(f.storage_key.as_str()));
                if !all_present {
                    self.jobs
                        .update_job(
                            job.id,
                            JobPatch {
                                output_files: Some(Vec::new()),
                                ..JobPatch::default()
                            },
                        )
                        .await?;
                    cleared = cleared.saturating_add(1);
                }
            }
            Ok(cleared)
        })
    }
}
