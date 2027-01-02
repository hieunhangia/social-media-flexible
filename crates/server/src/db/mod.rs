pub mod memory;
pub mod postgres;

use std::collections::HashSet;

use serde::Serialize;
use smf_core::core::error::AppError;
use smf_core::core::models::Job;
use smf_core::storage::BoxFuture;
use smf_core::storage::JobStore;
use uuid::Uuid;

pub use memory::MemoryServerStore;
pub use postgres::PostgresStore;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRecord {
    pub id: Uuid,
    pub google_sub: String,
    pub email: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WhitelistEntry {
    pub id: Uuid,
    pub email: String,
    pub added_by_email: Option<String>,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserCookieRecord {
    pub user_id: Uuid,
    pub encrypted_cookie_code: String,
    pub domains: Vec<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddWhitelistError {
    Duplicate,
    Storage(usize),
}

pub trait ServerStore: JobStore + Send + Sync {
    fn upsert_google_user<'a>(
        &'a self,
        google_sub: &'a str,
        email: &'a str,
        name: Option<&'a str>,
        avatar_url: Option<&'a str>,
    ) -> BoxFuture<'a, Result<UserRecord, AppError>>;

    fn create_session<'a>(
        &'a self,
        token_hash: &'a str,
        user_id: Uuid,
        expires_at_ms: i64,
    ) -> BoxFuture<'a, Result<(), AppError>>;

    fn get_session_user<'a>(
        &'a self,
        token_hash: &'a str,
        now_ms: i64,
    ) -> BoxFuture<'a, Result<Option<UserRecord>, AppError>>;

    fn delete_session<'a>(&'a self, token_hash: &'a str) -> BoxFuture<'a, Result<(), AppError>>;

    fn delete_sessions_by_email<'a>(
        &'a self,
        email: &'a str,
    ) -> BoxFuture<'a, Result<usize, AppError>>;

    fn delete_expired_sessions(&self, now_ms: i64) -> BoxFuture<'_, Result<usize, AppError>>;

    fn is_email_whitelisted<'a>(&'a self, email: &'a str) -> BoxFuture<'a, Result<bool, AppError>>;

    fn list_whitelisted_emails(&self) -> BoxFuture<'_, Result<Vec<WhitelistEntry>, AppError>>;

    fn add_whitelisted_email<'a>(
        &'a self,
        email: &'a str,
        added_by_email: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Result<WhitelistEntry, AddWhitelistError>, AppError>>;

    fn delete_whitelisted_email(
        &self,
        id: Uuid,
    ) -> BoxFuture<'_, Result<Option<WhitelistEntry>, AppError>>;

    fn get_user_cookie(
        &self,
        user_id: Uuid,
    ) -> BoxFuture<'_, Result<Option<UserCookieRecord>, AppError>>;

    fn upsert_user_cookie<'a>(
        &'a self,
        user_id: Uuid,
        encrypted_cookie_code: &'a str,
        domains: &'a [String],
        now_ms: i64,
    ) -> BoxFuture<'a, Result<UserCookieRecord, AppError>>;

    fn delete_user_cookie(&self, user_id: Uuid) -> BoxFuture<'_, Result<bool, AppError>>;

    fn list_jobs_for_user(
        &self,
        user_id: Uuid,
        limit: usize,
        offset: usize,
    ) -> BoxFuture<'_, Result<Vec<Job>, AppError>>;

    fn list_terminal_jobs_for_user(
        &self,
        user_id: Uuid,
    ) -> BoxFuture<'_, Result<Vec<Job>, AppError>>;

    fn mark_interrupted_jobs_failed(&self) -> BoxFuture<'_, Result<usize, AppError>>;

    fn clear_missing_output_files<'a>(
        &'a self,
        existing_keys: &'a HashSet<String>,
    ) -> BoxFuture<'a, Result<usize, AppError>>;
}

pub fn normalize_and_validate_email(raw: &str) -> Result<String, AppError> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() || normalized.len() > 254 {
        return Err(AppError::BadRequest("invalid email address".to_owned()));
    }
    if normalized
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(AppError::BadRequest("invalid email address".to_owned()));
    }
    let Some((local, domain)) = normalized.split_once('@') else {
        return Err(AppError::BadRequest("invalid email address".to_owned()));
    };
    if local.is_empty()
        || local.len() > 64
        || domain.is_empty()
        || domain.contains('@')
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.contains("..")
    {
        return Err(AppError::BadRequest("invalid email address".to_owned()));
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_normalizes_emails() {
        assert_eq!(
            normalize_and_validate_email("  Alice@Example.COM ").unwrap(),
            "alice@example.com"
        );
        for bad in [
            "",
            "   ",
            "notanemail",
            "@example.com",
            "alice@",
            "alice@localhost",
            "alice@.example.com",
            "alice@example.com.",
            "alice@sub..example.com",
            "a@b@c.com",
            "alice smith@example.com",
            "alice\n@example.com",
        ] {
            assert!(
                normalize_and_validate_email(bad).is_err(),
                "expected invalid email for '{bad}'"
            );
        }
    }
}
