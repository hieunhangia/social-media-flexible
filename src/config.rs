use std::env;
use std::path::PathBuf;

use crate::core::error::AppError;

const DEFAULT_HOST: &str = "0.0.0.0";
const DEFAULT_PORT: u16 = 8787;
const DEFAULT_TEMP_DIR: &str = "/tmp/smf-work";
const DEFAULT_DB_PATH: &str = "/data/social_media_flexible.db";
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
const DEFAULT_S3_BUCKET: &str = "smf-temp-downloads";
const DEFAULT_S3_REGION: &str = "us-east-1";
const DEFAULT_S3_KEY_PREFIX: &str = "jobs";
const FORBIDDEN_DEFAULT_TOKEN: &str = "change-me-local-token";

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub api_token: String,
    pub temp_dir: PathBuf,
    pub db_path: PathBuf,
    pub ytdlp_path: String,
    pub gallery_dl_path: String,
    pub ffmpeg_path: String,
    pub deno_path: String,
    pub allowed_origins: Vec<String>,
    pub public_base_url: Option<String>,
    pub file_ttl_seconds: u64,
    pub cleanup_interval_seconds: u64,
    pub max_storage_mb: u64,
    pub s3_endpoint: String,
    pub s3_public_endpoint: Option<String>,
    pub s3_bucket: String,
    pub s3_region: String,
    pub s3_access_key_id: String,
    pub s3_secret_access_key: String,
    pub s3_force_path_style: bool,
    pub s3_key_prefix: String,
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
        let temp_dir =
            PathBuf::from(non_empty("TEMP_DIR").unwrap_or_else(|| DEFAULT_TEMP_DIR.to_owned()));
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

        let s3_endpoint = match non_empty("S3_ENDPOINT") {
            Some(raw) => validate_http_url("S3_ENDPOINT", &raw)?,
            None => {
                return Err(AppError::BadRequest(
                    "S3_ENDPOINT env var must be set (e.g. http://seaweedfs:8333)".to_owned(),
                ));
            }
        };

        let s3_public_endpoint = match non_empty("S3_PUBLIC_ENDPOINT") {
            Some(raw) => Some(validate_http_url("S3_PUBLIC_ENDPOINT", &raw)?),
            None => None,
        };

        let s3_bucket = non_empty("S3_BUCKET").unwrap_or_else(|| DEFAULT_S3_BUCKET.to_owned());
        if s3_bucket.is_empty() {
            return Err(AppError::BadRequest(
                "S3_BUCKET env var must not be empty".to_owned(),
            ));
        }

        let s3_region = non_empty("S3_REGION").unwrap_or_else(|| DEFAULT_S3_REGION.to_owned());

        let s3_access_key_id = non_empty("S3_ACCESS_KEY_ID").ok_or_else(|| {
            AppError::BadRequest("S3_ACCESS_KEY_ID env var must be set".to_owned())
        })?;
        let s3_secret_access_key = non_empty("S3_SECRET_ACCESS_KEY").ok_or_else(|| {
            AppError::BadRequest("S3_SECRET_ACCESS_KEY env var must be set".to_owned())
        })?;

        let s3_force_path_style = match non_empty("S3_FORCE_PATH_STYLE") {
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => true,
                "false" | "0" | "no" => false,
                _ => {
                    return Err(AppError::BadRequest(
                        "S3_FORCE_PATH_STYLE must be true or false".to_owned(),
                    ));
                }
            },
            None => true,
        };

        let s3_key_prefix = non_empty("S3_KEY_PREFIX")
            .unwrap_or_else(|| DEFAULT_S3_KEY_PREFIX.to_owned())
            .trim_matches('/')
            .to_owned();

        Ok(Self {
            host,
            port,
            api_token,
            temp_dir,
            db_path,
            ytdlp_path,
            gallery_dl_path,
            ffmpeg_path,
            deno_path,
            allowed_origins,
            public_base_url,
            file_ttl_seconds,
            cleanup_interval_seconds,
            max_storage_mb,
            s3_endpoint,
            s3_public_endpoint,
            s3_bucket,
            s3_region,
            s3_access_key_id,
            s3_secret_access_key,
            s3_force_path_style,
            s3_key_prefix,
        })
    }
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
