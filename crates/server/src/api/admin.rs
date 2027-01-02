use axum::Extension;
use axum::Json;
use axum::extract::Path;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use crate::ApiError;
use crate::api::auth::AuthUser;
use crate::api::state::AppState;
use crate::db::AddWhitelistError;
use crate::db::WhitelistEntry;
use crate::db::normalize_and_validate_email;
use smf_core::core::error::AppError;

#[derive(Debug, Serialize)]
pub struct WhitelistResponse {
    pub entries: Vec<WhitelistEntry>,
    pub admin_emails: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct AddWhitelistRequest {
    pub email: String,
}

#[derive(Debug, Serialize)]
pub struct DeleteWhitelistResponse {
    pub deleted: bool,
    pub id: Uuid,
}

pub async fn list_whitelist(
    State(state): State<AppState>,
) -> Result<Json<WhitelistResponse>, ApiError> {
    let entries = state.db.list_whitelisted_emails().await?;
    Ok(Json(WhitelistResponse {
        entries,
        admin_emails: state.config.sorted_admin_emails(),
    }))
}

pub async fn add_whitelist_email(
    State(state): State<AppState>,
    Extension(admin): Extension<AuthUser>,
    Json(req): Json<AddWhitelistRequest>,
) -> Result<(StatusCode, Json<WhitelistEntry>), ApiError> {
    let email = normalize_and_validate_email(&req.email)
        .map_err(|_| ApiError::bad_request("invalid email address", "Địa chỉ email không hợp lệ."))?;

    match state
        .db
        .add_whitelisted_email(&email, Some(&admin.email))
        .await?
    {
        Ok(entry) => Ok((StatusCode::CREATED, Json(entry))),
        Err(AddWhitelistError::Duplicate) => Err(ApiError::conflict(
            "email already whitelisted",
            "Email này đã có trong danh sách.",
        )),
        Err(AddWhitelistError::Storage(_)) => {
            Err(AppError::Storage("failed to add email".to_owned()).into())
        }
    }
}

pub async fn delete_whitelist_email(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<DeleteWhitelistResponse>, ApiError> {
    let deleted = state
        .db
        .delete_whitelisted_email(id)
        .await?
        .ok_or_else(|| AppError::NotFound("whitelist entry not found".to_owned()))?;

    if !state.config.is_admin_email(&deleted.email) {
        let _ = state.db.delete_sessions_by_email(&deleted.email).await?;
    }

    Ok(Json(DeleteWhitelistResponse { deleted: true, id }))
}
