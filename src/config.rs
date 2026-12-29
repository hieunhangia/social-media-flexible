use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub api_token: String,
    pub download_dir: PathBuf,
    pub db_path: PathBuf,
    pub ytdlp_path: String,
    pub ffmpeg_path: String,
}

impl AppConfig {
    pub fn from_env() -> Self {
        let host = env::var("HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
        let port = env::var("PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(8787);
        let api_token =
            env::var("API_TOKEN").unwrap_or_else(|_| "change-me-local-token".to_string());
        let download_dir =
            PathBuf::from(env::var("DOWNLOAD_DIR").unwrap_or_else(|_| "downloads".to_string()));
        let db_path = PathBuf::from(
            env::var("DB_PATH").unwrap_or_else(|_| "data/flexible_social_dl.db".to_string()),
        );
        let ytdlp_path = env::var("YTDLP_PATH").unwrap_or_else(|_| "yt-dlp".to_string());
        let ffmpeg_path = env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".to_string());

        Self {
            host,
            port,
            api_token,
            download_dir,
            db_path,
            ytdlp_path,
            ffmpeg_path,
        }
    }
}
