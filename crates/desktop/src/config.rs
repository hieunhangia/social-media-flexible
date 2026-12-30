use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use smf_core::EngineConfig;
use smf_core::StorageLayout;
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
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            ytdlp_path: String::new(),
            gallery_dl_path: String::new(),
            ffmpeg_path: String::new(),
            deno_path: String::new(),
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
                .map_err(|e| format!("Không tạo được thư mục cấu hình: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Không tuần tự hóa được cấu hình: {e}"))?;
        std::fs::write(path, json).map_err(|e| format!("Không lưu được cấu hình: {e}"))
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
        };
        cfg.save_to(&settings_file).expect("save settings");

        let loaded = DesktopSettings::load_from(&settings_file);
        assert_eq!(loaded, cfg);

        let engine = loaded.to_engine_config();
        assert_eq!(engine.temp_dir, dl_dir.join(WORK_SUBDIR));
        assert_eq!(engine.ytdlp_path, "/custom/yt-dlp");
        assert_eq!(engine.ffmpeg_path, "/custom/ffmpeg");
        assert_eq!(engine.file_ttl_seconds, None);
        assert_eq!(engine.storage_layout, StorageLayout::DirectSave);
        assert!(!engine.compute_album_crc32);

        let _ = std::fs::remove_dir_all(&base);
    }
}
