pub mod url_input;
pub mod core;
pub mod downloaders;
pub mod extractors;
pub mod preview;
pub mod storage;
pub mod tools;

pub use core::error::AppError;
pub use core::manager::{
    CreateJobInput, EngineConfig, InspectInput, JobEvent, JobManager, StorageLayout,
};
pub use core::models::DownloadMode;
pub use core::user_error::{
    ClientSurface, UserError, UserErrorKind, classify_raw_error, format_app_error,
    format_job_error,
};
pub use extractors::{
    FormatOption, FormatSelection, InspectResult, PreviewSourceKind, YtdlpConfig,
};
