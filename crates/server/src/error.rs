use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Serialize;
use smf_core::AppError;
use smf_core::core::models::Platform;

#[derive(Debug)]
pub struct ApiError {
    pub error: AppError,
    pub platform: Option<Platform>,
    pub status_override: Option<StatusCode>,
    pub user_message_override: Option<String>,
}

impl ApiError {
    pub fn with_platform(error: AppError, platform: Platform) -> Self {
        Self {
            error,
            platform: Some(platform),
            status_override: None,
            user_message_override: None,
        }
    }

    pub fn forbidden() -> Self {
        Self {
            error: AppError::Forbidden("Không có quyền truy cập.".to_owned()),
            platform: None,
            status_override: Some(StatusCode::FORBIDDEN),
            user_message_override: Some("Không có quyền truy cập.".to_owned()),
        }
    }

    pub fn bad_request(message: impl Into<String>, user_message: impl Into<String>) -> Self {
        Self {
            error: AppError::BadRequest(message.into()),
            platform: None,
            status_override: Some(StatusCode::BAD_REQUEST),
            user_message_override: Some(user_message.into()),
        }
    }

    pub fn conflict(message: impl Into<String>, user_message: impl Into<String>) -> Self {
        Self {
            error: AppError::BadRequest(message.into()),
            platform: None,
            status_override: Some(StatusCode::CONFLICT),
            user_message_override: Some(user_message.into()),
        }
    }

    pub fn status_code(&self) -> StatusCode {
        if let Some(status) = self.status_override {
            return status;
        }
        match &self.error {
            AppError::NotFound(_) => StatusCode::NOT_FOUND,
            AppError::Gone(_) => StatusCode::GONE,
            AppError::RangeNotSatisfiable(_) => StatusCode::RANGE_NOT_SATISFIABLE,
            AppError::BadRequest(_) => StatusCode::BAD_REQUEST,
            AppError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            AppError::Forbidden(_) => StatusCode::FORBIDDEN,
            AppError::Canceled(_) => StatusCode::CONFLICT,
            // Use 422 instead of 502 so Cloudflare/proxies never swallow the JSON error payload.
            AppError::Download(_) | AppError::ExternalTool(_) => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::Storage(_) | AppError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        Self {
            error,
            platform: None,
            status_override: None,
            user_message_override: None,
        }
    }
}

#[derive(Serialize)]
struct ErrorResponse<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'static str,
    detail_code: &'static str,
    message: &'a str,
    user_message: &'a str,
    requires_cookie: bool,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let code = self.error.code();
        let message = self.error.to_string();
        let user_err =
            smf_core::format_app_error(&self.error, self.platform, smf_core::ClientSurface::Web);
        let user_message = self
            .user_message_override
            .as_deref()
            .unwrap_or(&user_err.message);
        let effective_code = if status == StatusCode::CONFLICT && matches!(self.error, AppError::BadRequest(_)) {
            "conflict"
        } else {
            code
        };

        match &self.error {
            AppError::Download(_) | AppError::ExternalTool(_) => {
                tracing::warn!(
                    status = status.as_u16(),
                    code = effective_code,
                    detail_code = user_err.code,
                    platform = ?self.platform,
                    requires_cookie = user_err.requires_cookie,
                    message = %message,
                    "Extraction or download failed"
                );
            }
            AppError::Storage(_) | AppError::Internal(_) => {
                tracing::error!(
                    status = status.as_u16(),
                    code = effective_code,
                    detail_code = user_err.code,
                    platform = ?self.platform,
                    message = %message,
                    "Internal server error"
                );
            }
            _ => {}
        }

        let body = ErrorResponse {
            error: ErrorBody {
                code: effective_code,
                detail_code: user_err.code,
                message: &message,
                user_message,
                requires_cookie: user_err.requires_cookie,
            },
        };
        (status, Json(body)).into_response()
    }
}
