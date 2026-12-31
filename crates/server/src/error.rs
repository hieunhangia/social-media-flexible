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
}

impl ApiError {
    pub fn with_platform(error: AppError, platform: Platform) -> Self {
        Self {
            error,
            platform: Some(platform),
        }
    }

    pub fn status_code(&self) -> StatusCode {
        match &self.error {
            AppError::NotFound(_) => StatusCode::NOT_FOUND,
            AppError::Gone(_) => StatusCode::GONE,
            AppError::RangeNotSatisfiable(_) => StatusCode::RANGE_NOT_SATISFIABLE,
            AppError::BadRequest(_) => StatusCode::BAD_REQUEST,
            AppError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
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

        match &self.error {
            AppError::Download(_) | AppError::ExternalTool(_) => {
                tracing::warn!(
                    status = status.as_u16(),
                    code,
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
                    code,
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
                code,
                detail_code: user_err.code,
                message: &message,
                user_message: &user_err.message,
                requires_cookie: user_err.requires_cookie,
            },
        };
        (status, Json(body)).into_response()
    }
}
