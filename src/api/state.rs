use crate::config::AppConfig;
use crate::core::error::AppError;
use crate::core::manager::JobManager;
use crate::downloaders::DownloadConfig;
use crate::downloaders::SegmentedDownloader;
use crate::storage::SqliteStore;

const DEFAULT_MAX_CONCURRENT: usize = 3;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub store: SqliteStore,
    pub manager: JobManager,
}

impl AppState {
    pub fn new(config: AppConfig, store: SqliteStore) -> Result<Self, AppError> {
        let downloader = SegmentedDownloader::new(DownloadConfig::default())?;
        Ok(Self::with_downloader(
            config,
            store,
            downloader,
            DEFAULT_MAX_CONCURRENT,
        ))
    }

    pub fn with_downloader(
        config: AppConfig,
        store: SqliteStore,
        downloader: SegmentedDownloader,
        max_concurrent: usize,
    ) -> Self {
        let manager = JobManager::new(config.clone(), store.clone(), downloader, max_concurrent);
        Self {
            config,
            store,
            manager,
        }
    }
}
