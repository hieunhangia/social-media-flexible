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
    pub allowed_origins: Vec<String>,
}

pub fn resolve_sidecar_path_in(
    configured: &str,
    default_name: &str,
    search_dirs: &[PathBuf],
) -> String {
    let trimmed = configured.trim();
    if trimmed != default_name {
        return trimmed.to_owned();
    }

    #[cfg(windows)]
    let candidates = [format!("{default_name}.exe"), default_name.to_owned()];
    #[cfg(not(windows))]
    let candidates = [default_name.to_owned()];

    for dir in search_dirs {
        let bin_dir = dir.join("bin");
        for base in [dir.as_path(), bin_dir.as_path()] {
            for candidate in &candidates {
                let path = base.join(candidate);
                if path.is_file() {
                    return path.to_string_lossy().into_owned();
                }
            }
        }
    }

    default_name.to_owned()
}

pub fn resolve_sidecar_path(configured: &str, default_name: &str) -> String {
    let mut search_dirs = Vec::new();
    if let Ok(exe_path) = env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
    {
        search_dirs.push(exe_dir.to_path_buf());
    }
    if let Ok(cwd) = env::current_dir() {
        search_dirs.push(cwd);
    }
    resolve_sidecar_path_in(configured, default_name, &search_dirs)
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
        let raw_ytdlp = env::var("YTDLP_PATH").unwrap_or_else(|_| "yt-dlp".to_string());
        let raw_ffmpeg = env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".to_string());
        let ytdlp_path = resolve_sidecar_path(&raw_ytdlp, "yt-dlp");
        let ffmpeg_path = resolve_sidecar_path(&raw_ffmpeg, "ffmpeg");
        let allowed_origins = env::var("ALLOWED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .collect();

        Self {
            host,
            port,
            api_token,
            download_dir,
            db_path,
            ytdlp_path,
            ffmpeg_path,
            allowed_origins,
        }
    }
}
