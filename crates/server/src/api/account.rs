use std::collections::BTreeSet;

use axum::Extension;
use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use crate::ApiError;
use crate::api::auth::AuthUser;
use crate::api::state::AppState;
use crate::crypto::decrypt_at_rest;
use crate::crypto::encrypt_at_rest;
use smf_core::core::models::now_epoch_ms;
use smf_core::extractors::CookieItem;
use smf_core::extractors::decode_cookie_code;

#[derive(Debug, Serialize)]
pub struct AccountCookieStatusResponse {
    pub has_cookie: bool,
    pub domains: Vec<String>,
    pub updated_at_ms: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct SaveAccountCookieRequest {
    pub cookie_code: String,
}

pub async fn get_account_cookie(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Result<Json<AccountCookieStatusResponse>, ApiError> {
    let record = state.db.get_user_cookie(user.id).await?;
    Ok(Json(match record {
        Some(rec) => AccountCookieStatusResponse {
            has_cookie: true,
            domains: rec.domains,
            updated_at_ms: Some(rec.updated_at_ms),
        },
        None => AccountCookieStatusResponse {
            has_cookie: false,
            domains: Vec::new(),
            updated_at_ms: None,
        },
    }))
}

pub async fn put_account_cookie(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<SaveAccountCookieRequest>,
) -> Result<Json<AccountCookieStatusResponse>, ApiError> {
    let trimmed = req.cookie_code.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(
            "cookie_code cannot be empty",
            "Vui lòng dán chuỗi cookie smfc1:... sao chép từ extension.",
        ));
    }

    let items = decode_cookie_code(trimmed)?;
    let domains = extract_unique_domains(&items);
    let encrypted = encrypt_at_rest(&state.config.session_secret, trimmed)?;
    let saved = state
        .db
        .upsert_user_cookie(user.id, &encrypted, &domains, now_epoch_ms())
        .await?;

    Ok(Json(AccountCookieStatusResponse {
        has_cookie: true,
        domains: saved.domains,
        updated_at_ms: Some(saved.updated_at_ms),
    }))
}

pub async fn delete_account_cookie(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Result<Json<AccountCookieStatusResponse>, ApiError> {
    state.db.delete_user_cookie(user.id).await?;
    Ok(Json(AccountCookieStatusResponse {
        has_cookie: false,
        domains: Vec::new(),
        updated_at_ms: None,
    }))
}

pub async fn load_user_cookies(state: &AppState, user_id: Uuid) -> Option<Vec<CookieItem>> {
    let record = match state.db.get_user_cookie(user_id).await {
        Ok(Some(rec)) => rec,
        Ok(None) => return None,
        Err(err) => {
            tracing::warn!(%user_id, "Failed to fetch stored user cookie: {err}");
            return None;
        }
    };

    let plaintext = match decrypt_at_rest(&state.config.session_secret, &record.encrypted_cookie_code)
    {
        Ok(pt) => pt,
        Err(err) => {
            tracing::warn!(%user_id, "Failed to decrypt stored user cookie: {err}");
            return None;
        }
    };

    match decode_cookie_code(&plaintext) {
        Ok(items) => Some(items),
        Err(err) => {
            tracing::warn!(%user_id, "Stored user cookie failed to decode: {err}");
            None
        }
    }
}

fn extract_unique_domains(items: &[CookieItem]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in items {
        let dom = item.domain.trim().trim_start_matches('.').to_ascii_lowercase();
        if !dom.is_empty() {
            set.insert(dom);
        }
    }
    set.into_iter().collect()
}
