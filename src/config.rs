use std::env;
use std::path::PathBuf;

use crate::core::error::AppError;

const DEFAULT_HOST: &str = "0.0.0.0";
const DEFAULT_PORT: u16 = 8787;
const DEFAULT_DOWNLOAD_DIR: &str = "/data/downloads";
const DEFAULT_DB_PATH: &str = "/data/social_media_flexible.db";
const DEFAULT_YTDLP_PATH: &str = "/app/bin/yt-dlp";
const DEFAULT_GALLERY_DL_PATH: &str = "/app/bin/gallery-dl";
const DEFAULT_FFMPEG_PATH: &str = "ffmpeg";
const DEFAULT_DENO_PATH: &str = "deno";
const DEFAULT_FILE_TTL_HOURS: u64 = 24;
const DEFAULT_MAX_STORAGE_MB: u64 = 20480;
const FORBIDDEN_DEFAULT_TOKEN: &str = "change-me-local-token";

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub api_token: String,
    pub download_dir: PathBuf,
    pub db_path: PathBuf,
    pub ytdlp_path: String,
    pub gallery_dl_path: String,
    pub ffmpeg_path: String,
    pub deno_path: String,
    pub allowed_origins: Vec<String>,
    pub file_ttl_hours: u64,
    pub max_storage_mb: u64,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, AppError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    pub fn from_lookup<F: Fn(&str) -> Option<String>>(lookup: F) -> Result<Self, AppError> {
        let raw_token = lookup("API_TOKEN").unwrap_or_default();
        let api_token = raw_token.trim().to_owned();
        if api_token.is_empty() || api_token == FORBIDDEN_DEFAULT_TOKEN {
            return Err(AppError::BadRequest(
                "API_TOKEN env var must be set to a strong secret".to_owned(),
            ));
        }

        let non_empty = |key: &str| {
            lookup(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };

        let host = non_empty("HOST").unwrap_or_else(|| DEFAULT_HOST.to_owned());
        let port = non_empty("PORT")
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(DEFAULT_PORT);
        let download_dir = PathBuf::from(
            non_empty("DOWNLOAD_DIR").unwrap_or_else(|| DEFAULT_DOWNLOAD_DIR.to_owned()),
        );
        let db_path =
            PathBuf::from(non_empty("DB_PATH").unwrap_or_else(|| DEFAULT_DB_PATH.to_owned()));
        let ytdlp_path = non_empty("YTDLP_PATH").unwrap_or_else(|| DEFAULT_YTDLP_PATH.to_owned());
        let gallery_dl_path =
            non_empty("GALLERY_DL_PATH").unwrap_or_else(|| DEFAULT_GALLERY_DL_PATH.to_owned());
        let ffmpeg_path =
            non_empty("FFMPEG_PATH").unwrap_or_else(|| DEFAULT_FFMPEG_PATH.to_owned());
        let deno_path = non_empty("DENO_PATH").unwrap_or_else(|| DEFAULT_DENO_PATH.to_owned());
        let allowed_origins = lookup("ALLOWED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let file_ttl_hours = non_empty("FILE_TTL_HOURS")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_FILE_TTL_HOURS);
        let max_storage_mb = non_empty("MAX_STORAGE_MB")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_MAX_STORAGE_MB);

        Ok(Self {
            host,
            port,
            api_token,
            download_dir,
            db_path,
            ytdlp_path,
            gallery_dl_path,
            ffmpeg_path,
            deno_path,
            allowed_origins,
            file_ttl_hours,
            max_storage_mb,
        })
    }
}
