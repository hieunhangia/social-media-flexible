use std::env;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use smf_core::EngineConfig;
use smf_core::StorageLayout;
use smf_core::YtdlpConfig;
use smf_core::core::error::AppError;

const DEFAULT_HOST: &str = "0.0.0.0";
const DEFAULT_PORT: u16 = 8787;
const DEFAULT_DATA_DIR: &str = "/data";
const DEFAULT_YTDLP_PATH: &str = "/app/bin/yt-dlp";
const DEFAULT_GALLERY_DL_PATH: &str = "/app/bin/gallery-dl";
const DEFAULT_FFMPEG_PATH: &str = "ffmpeg";
const DEFAULT_DENO_PATH: &str = "deno";
const DEFAULT_FILE_TTL_SECONDS: u64 = 3600;
const MIN_FILE_TTL_SECONDS: u64 = 60;
const MAX_FILE_TTL_SECONDS: u64 = 604_800;
const DEFAULT_CLEANUP_INTERVAL_SECONDS: u64 = 60;
const MIN_CLEANUP_INTERVAL_SECONDS: u64 = 10;
const DEFAULT_MAX_STORAGE_MB: u64 = 20480;
const FORBIDDEN_DEFAULT_TOKEN: &str = "change-me-local-token";

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub api_token: String,
    pub temp_dir: PathBuf,
    pub storage_dir: PathBuf,
    pub db_path: PathBuf,
    pub ytdlp_path: String,
    pub gallery_dl_path: String,
    pub ffmpeg_path: String,
    pub deno_path: String,
    pub ytdlp: YtdlpConfig,
    pub allowed_origins: Vec<String>,
    pub public_base_url: Option<String>,
    pub file_ttl_seconds: u64,
    pub cleanup_interval_seconds: u64,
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

        let data_dir = PathBuf::from(
            non_empty("DATA_DIR").unwrap_or_else(|| DEFAULT_DATA_DIR.to_owned()),
        );
        let temp_dir = non_empty("TEMP_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("work"));
        let storage_dir = non_empty("STORAGE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("files"));
        let db_path = non_empty("DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("social_media_flexible.db"));

        validate_storage_paths(&temp_dir, &storage_dir, &db_path)?;

        let ytdlp_path = non_empty("YTDLP_PATH").unwrap_or_else(|| DEFAULT_YTDLP_PATH.to_owned());
        let gallery_dl_path =
            non_empty("GALLERY_DL_PATH").unwrap_or_else(|| DEFAULT_GALLERY_DL_PATH.to_owned());
        let ffmpeg_path =
            non_empty("FFMPEG_PATH").unwrap_or_else(|| DEFAULT_FFMPEG_PATH.to_owned());
        let deno_path = non_empty("DENO_PATH").unwrap_or_else(|| DEFAULT_DENO_PATH.to_owned());

        let cookies_file = non_empty("YTDLP_COOKIES_FILE").map(PathBuf::from);
        let pot_provider_url = match non_empty("YTDLP_POT_PROVIDER_URL") {
            Some(raw) => Some(validate_http_url("YTDLP_POT_PROVIDER_URL", &raw)?),
            None => None,
        };
        let proxy = match non_empty("YTDLP_PROXY") {
            Some(raw) => Some(validate_proxy_url("YTDLP_PROXY", &raw)?),
            None => None,
        };
        let youtube_player_clients = non_empty("YOUTUBE_PLAYER_CLIENTS");
        let ytdlp = YtdlpConfig {
            cookies_file,
            cookies_from_browser: None,
            pot_provider_url,
            proxy,
            youtube_player_clients,
        };

        let allowed_origins = lookup("ALLOWED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty())
            .collect();

        let public_base_url = match non_empty("PUBLIC_BASE_URL") {
            Some(raw) => Some(validate_http_url("PUBLIC_BASE_URL", &raw)?),
            None => None,
        };

        let file_ttl_seconds = match non_empty("FILE_TTL_SECONDS") {
            Some(raw) => {
                let parsed = raw.parse::<u64>().map_err(|_| {
                    AppError::BadRequest(format!(
                        "FILE_TTL_SECONDS must be an integer between {MIN_FILE_TTL_SECONDS} and {MAX_FILE_TTL_SECONDS}"
                    ))
                })?;
                if !(MIN_FILE_TTL_SECONDS..=MAX_FILE_TTL_SECONDS).contains(&parsed) {
                    return Err(AppError::BadRequest(format!(
                        "FILE_TTL_SECONDS must be between {MIN_FILE_TTL_SECONDS} and {MAX_FILE_TTL_SECONDS}"
                    )));
                }
                parsed
            }
            None => DEFAULT_FILE_TTL_SECONDS,
        };

        let cleanup_interval_seconds = match non_empty("CLEANUP_INTERVAL_SECONDS") {
            Some(raw) => raw
                .parse::<u64>()
                .map_err(|_| {
                    AppError::BadRequest(
                        "CLEANUP_INTERVAL_SECONDS must be a positive integer".to_owned(),
                    )
                })?
                .max(MIN_CLEANUP_INTERVAL_SECONDS),
            None => DEFAULT_CLEANUP_INTERVAL_SECONDS,
        };

        let max_storage_mb = non_empty("MAX_STORAGE_MB")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_MAX_STORAGE_MB);

        Ok(Self {
            host,
            port,
            api_token,
            temp_dir,
            storage_dir,
            db_path,
            ytdlp_path,
            gallery_dl_path,
            ffmpeg_path,
            deno_path,
            ytdlp,
            allowed_origins,
            public_base_url,
            file_ttl_seconds,
            cleanup_interval_seconds,
            max_storage_mb,
        })
    }

    pub fn to_engine_config(&self) -> EngineConfig {
        EngineConfig {
            temp_dir: self.temp_dir.clone(),
            ytdlp_path: self.ytdlp_path.clone(),
            gallery_dl_path: self.gallery_dl_path.clone(),
            ffmpeg_path: self.ffmpeg_path.clone(),
            deno_path: self.deno_path.clone(),
            ytdlp: self.ytdlp.clone(),
            file_ttl_seconds: Some(self.file_ttl_seconds),
            storage_layout: StorageLayout::JobScoped,
            compute_album_crc32: true,
        }
    }
}

fn validate_storage_paths(
    temp_dir: &Path,
    storage_dir: &Path,
    db_path: &Path,
) -> Result<(), AppError> {
    let norm_temp = normalize_lexical(temp_dir);
    let norm_storage = normalize_lexical(storage_dir);

    if norm_temp == norm_storage
        || norm_temp.starts_with(&norm_storage)
        || norm_storage.starts_with(&norm_temp)
    {
        return Err(AppError::BadRequest(
            "TEMP_DIR and STORAGE_DIR must not be equal or nested inside each other".to_owned(),
        ));
    }

    if db_path != Path::new(":memory:") {
        let norm_db = normalize_lexical(db_path);
        if norm_db == norm_temp || norm_db.starts_with(&norm_temp) {
            return Err(AppError::BadRequest(
                "DB_PATH must not be placed inside TEMP_DIR".to_owned(),
            ));
        }
        if norm_db == norm_storage || norm_db.starts_with(&norm_storage) {
            return Err(AppError::BadRequest(
                "DB_PATH must not be placed inside STORAGE_DIR".to_owned(),
            ));
        }
    }

    Ok(())
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn validate_http_url(name: &str, raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(AppError::BadRequest(format!(
            "{name} must start with http:// or https://"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_proxy_url(name: &str, raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let valid = ["http://", "https://", "socks4://", "socks4a://", "socks5://", "socks5h://"]
        .iter()
        .any(|prefix| lower.starts_with(prefix));
    if !valid {
        return Err(AppError::BadRequest(format!(
            "{name} must start with http://, https://, socks4://, socks4a://, socks5://, or socks5h://"
        )));
    }
    Ok(trimmed.to_owned())
}
