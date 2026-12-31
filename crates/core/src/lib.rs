pub mod capture;
pub mod core;
pub mod downloaders;
pub mod extractors;
pub mod storage;
pub mod tools;

pub use core::error::AppError;
pub use core::manager::{CreateJobInput, EngineConfig, JobEvent, JobManager, StorageLayout};
pub use core::user_error::{
    ClientSurface, UserError, UserErrorKind, classify_raw_error, format_app_error,
    format_job_error,
};
pub use extractors::YtdlpConfig;
