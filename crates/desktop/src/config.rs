use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use smf_core::EngineConfig;
use smf_core::StorageLayout;
use smf_core::YtdlpConfig;
use smf_core::tools::resolve_tool_path;

use crate::platform::default_data_dir;
use crate::platform::default_download_dir;

pub const SETTINGS_FILENAME: &str = "settings.json";
pub const DB_FILENAME: &str = "desktop_jobs.db";
pub const WORK_SUBDIR: &str = ".smf-work";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopSettings {
    pub download_dir: PathBuf,
    pub ytdlp_path: String,
    pub gallery_dl_path: String,
    pub ffmpeg_path: String,
    pub deno_path: String,
    pub cookies_from_browser: String,
    pub cookies_file: String,
    pub pot_provider_url: String,
    pub proxy: String,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            ytdlp_path: String::new(),
            gallery_dl_path: String::new(),
            ffmpeg_path: String::new(),
            deno_path: String::new(),
            cookies_from_browser: String::new(),
            cookies_file: String::new(),
            pot_provider_url: String::new(),
            proxy: String::new(),
        }
    }
}

impl DesktopSettings {
    pub fn settings_path() -> PathBuf {
        default_data_dir().join(SETTINGS_FILENAME)
    }

    pub fn db_path() -> PathBuf {
        default_data_dir().join(DB_FILENAME)
    }

    pub fn load() -> Self {
        Self::load_from(&Self::settings_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(mut parsed) = serde_json::from_str::<Self>(&raw) else {
            return Self::default();
        };
        if parsed.download_dir.as_os_str().is_empty() {
            parsed.download_dir = default_download_dir();
        }
        parsed
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::settings_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| crate::format::format_io_error("Không tạo được thư mục cấu hình", &e))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|_| "Không lưu được cấu hình ứng dụng. Vui lòng thử lại.".to_owned())?;
        std::fs::write(path, json)
            .map_err(|e| crate::format::format_io_error("Không lưu được tệp cấu hình", &e))
    }

    pub fn resolved_ytdlp(&self) -> String {
        resolve_tool_path(non_empty(&self.ytdlp_path), "yt-dlp")
    }

    pub fn resolved_gallery_dl(&self) -> String {
        resolve_tool_path(non_empty(&self.gallery_dl_path), "gallery-dl")
    }

    pub fn resolved_ffmpeg(&self) -> String {
        resolve_tool_path(non_empty(&self.ffmpeg_path), "ffmpeg")
    }

    pub fn resolved_deno(&self) -> String {
        resolve_tool_path(non_empty(&self.deno_path), "deno")
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.download_dir.join(WORK_SUBDIR)
    }

    pub fn to_engine_config(&self) -> EngineConfig {
        EngineConfig {
            temp_dir: self.temp_dir(),
            ytdlp_path: self.resolved_ytdlp(),
            gallery_dl_path: self.resolved_gallery_dl(),
            ffmpeg_path: self.resolved_ffmpeg(),
            deno_path: self.resolved_deno(),
            ytdlp: YtdlpConfig {
                cookies_file: non_empty(&self.cookies_file).map(PathBuf::from),
                cookies_from_browser: non_empty(&self.cookies_from_browser).map(ToOwned::to_owned),
                pot_provider_url: non_empty(&self.pot_provider_url).map(ToOwned::to_owned),
                proxy: non_empty(&self.proxy).map(ToOwned::to_owned),
                youtube_player_clients: None,
            },
            file_ttl_seconds: None,
            storage_layout: StorageLayout::DirectSave,
            compute_album_crc32: false,
        }
    }
}

fn non_empty(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn settings_roundtrip_and_direct_save_engine_config() {
        let base = std::env::temp_dir().join(format!("smf-desktop-cfg-{}", Uuid::new_v4()));
        let settings_file = base.join("settings.json");
        let dl_dir = base.join("downloads");

        let cfg = DesktopSettings {
            download_dir: dl_dir.clone(),
            ytdlp_path: "/custom/yt-dlp".to_owned(),
            gallery_dl_path: String::new(),
            ffmpeg_path: "/custom/ffmpeg".to_owned(),
            deno_path: String::new(),
            cookies_from_browser: "firefox".to_owned(),
            cookies_file: "/tmp/yt-cookies.txt".to_owned(),
            pot_provider_url: "http://127.0.0.1:4416".to_owned(),
            proxy: "http://127.0.0.1:8080".to_owned(),
        };
        cfg.save_to(&settings_file).expect("save settings");

        let loaded = DesktopSettings::load_from(&settings_file);
        assert_eq!(loaded, cfg);

        let engine = loaded.to_engine_config();
        assert_eq!(engine.temp_dir, dl_dir.join(WORK_SUBDIR));
        assert_eq!(engine.ytdlp_path, "/custom/yt-dlp");
        assert_eq!(engine.ffmpeg_path, "/custom/ffmpeg");
        assert_eq!(
            engine.ytdlp.cookies_from_browser.as_deref(),
            Some("firefox")
        );
        assert_eq!(
            engine.ytdlp.cookies_file.as_deref(),
            Some(Path::new("/tmp/yt-cookies.txt"))
        );
        assert_eq!(
            engine.ytdlp.pot_provider_url.as_deref(),
            Some("http://127.0.0.1:4416")
        );
        assert_eq!(engine.ytdlp.proxy.as_deref(), Some("http://127.0.0.1:8080"));
        assert_eq!(engine.file_ttl_seconds, None);
        assert_eq!(engine.storage_layout, StorageLayout::DirectSave);
        assert!(!engine.compute_album_crc32);

        // Verify backwards-compatible deserialization of older settings.json lacking YouTube fields.
        let legacy_file = base.join("legacy_settings.json");
        std::fs::write(
            &legacy_file,
            serde_json::json!({
                "download_dir": dl_dir,
                "ytdlp_path": "/old/yt-dlp"
            })
            .to_string(),
        )
        .expect("write legacy settings");
        let legacy_loaded = DesktopSettings::load_from(&legacy_file);
        assert_eq!(legacy_loaded.ytdlp_path, "/old/yt-dlp");
        assert_eq!(legacy_loaded.cookies_from_browser, "");
        assert_eq!(legacy_loaded.cookies_file, "");
        assert_eq!(legacy_loaded.pot_provider_url, "");
        assert_eq!(legacy_loaded.proxy, "");

        let _ = std::fs::remove_dir_all(&base);
    }
}
