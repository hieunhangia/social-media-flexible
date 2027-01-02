#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Gone(String),
    #[error("{0}")]
    RangeNotSatisfiable(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    Storage(String),
    #[error("{0}")]
    Canceled(String),
    #[error("{0}")]
    Download(String),
    #[error("{0}")]
    ExternalTool(String),
    #[error("{0}")]
    Internal(String),
}

impl AppError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::Gone(_) => "gone",
            Self::RangeNotSatisfiable(_) => "range_not_satisfiable",
            Self::BadRequest(_) => "bad_request",
            Self::Unauthorized(_) => "unauthorized",
            Self::Forbidden(_) => "forbidden",
            Self::Storage(_) => "storage",
            Self::Canceled(_) => "canceled",
            Self::Download(_) => "download",
            Self::ExternalTool(_) => "external_tool",
            Self::Internal(_) => "internal",
        }
    }
}
