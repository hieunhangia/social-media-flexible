use crate::config::AppConfig;
use crate::storage::SqliteStore;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub store: SqliteStore,
}
