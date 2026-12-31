use std::sync::Arc;

use smf_core::AppError;
use smf_core::core::manager::JobManager;
use smf_core::downloaders::DownloadConfig;
use smf_core::downloaders::SegmentedDownloader;
use smf_core::storage::FileStorage;
use smf_core::storage::JobStore;
use smf_core::storage::MemoryJobStore;

use crate::config::AppConfig;

const DEFAULT_MAX_CONCURRENT: usize = 3;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub store: Arc<MemoryJobStore>,
    pub file_storage: Arc<dyn FileStorage>,
    pub manager: JobManager,
}

impl AppState {
    pub fn new(
        config: AppConfig,
        file_storage: Arc<dyn FileStorage>,
    ) -> Result<Self, AppError> {
        let downloader = SegmentedDownloader::new(DownloadConfig::default())?;
        let store = Arc::new(MemoryJobStore::new());
        let manager = JobManager::new(
            config.to_engine_config(),
            Arc::clone(&store) as Arc<dyn JobStore>,
            Arc::clone(&file_storage),
            downloader,
            DEFAULT_MAX_CONCURRENT,
        );
        Ok(Self {
            config,
            store,
            file_storage,
            manager,
        })
    }
}
