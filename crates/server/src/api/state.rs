use std::sync::Arc;

use smf_core::core::manager::JobManager;
use smf_core::downloaders::DownloadConfig;
use smf_core::downloaders::SegmentedDownloader;
use smf_core::storage::FileStorage;
use smf_core::storage::SqliteStore;
use smf_core::AppError;

use crate::config::AppConfig;

const DEFAULT_MAX_CONCURRENT: usize = 3;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub store: SqliteStore,
    pub file_storage: Arc<dyn FileStorage>,
    pub manager: JobManager,
}

impl AppState {
    pub fn new(
        config: AppConfig,
        store: SqliteStore,
        file_storage: Arc<dyn FileStorage>,
    ) -> Result<Self, AppError> {
        let downloader = SegmentedDownloader::new(DownloadConfig::default())?;
        Ok(Self::with_downloader(
            config,
            store,
            file_storage,
            downloader,
            DEFAULT_MAX_CONCURRENT,
        ))
    }

    pub fn with_downloader(
        config: AppConfig,
        store: SqliteStore,
        file_storage: Arc<dyn FileStorage>,
        downloader: SegmentedDownloader,
        max_concurrent: usize,
    ) -> Self {
        let manager = JobManager::new(
            config.to_engine_config(),
            store.clone(),
            Arc::clone(&file_storage),
            downloader,
            max_concurrent,
        );
        Self {
            config,
            store,
            file_storage,
            manager,
        }
    }
}
