use std::sync::Arc;

use smf_core::AppError;
use smf_core::core::manager::JobManager;
use smf_core::downloaders::DownloadConfig;
use smf_core::downloaders::SegmentedDownloader;
use smf_core::storage::FileStorage;
use smf_core::storage::JobStore;

use crate::config::AppConfig;
use crate::db::ServerStore;
use crate::oauth::GoogleOAuthClient;
use crate::oauth::HttpGoogleOAuthClient;

const DEFAULT_MAX_CONCURRENT: usize = 3;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub db: Arc<dyn ServerStore>,
    pub file_storage: Arc<dyn FileStorage>,
    pub manager: JobManager,
    pub oauth: Arc<dyn GoogleOAuthClient>,
}

impl AppState {
    pub fn new(
        config: AppConfig,
        db: Arc<dyn ServerStore>,
        file_storage: Arc<dyn FileStorage>,
    ) -> Result<Self, AppError> {
        let oauth = Arc::new(HttpGoogleOAuthClient::new()?);
        Self::with_oauth(config, db, file_storage, oauth)
    }

    pub fn with_oauth(
        config: AppConfig,
        db: Arc<dyn ServerStore>,
        file_storage: Arc<dyn FileStorage>,
        oauth: Arc<dyn GoogleOAuthClient>,
    ) -> Result<Self, AppError> {
        let downloader = SegmentedDownloader::new(DownloadConfig::default())?;
        let job_store: Arc<dyn JobStore> = db.clone();
        let manager = JobManager::new(
            config.to_engine_config(),
            job_store,
            Arc::clone(&file_storage),
            downloader,
            DEFAULT_MAX_CONCURRENT,
        );
        Ok(Self {
            config,
            db,
            file_storage,
            manager,
            oauth,
        })
    }
}
