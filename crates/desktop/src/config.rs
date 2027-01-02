use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use smf_core::EngineConfig;
use smf_core::StorageLayout;
use smf_core::YtdlpConfig;
use smf_core::extractors::decode_cookie_code;
use smf_core::tools::BGUTIL_POT_PLUGIN_FILENAME;
use smf_core::tools::resolve_bundled_tool_path;
use smf_core::tools::resolve_bundled_ytdlp_plugins_dir;

use crate::platform::default_data_dir;
use crate::platform::default_download_dir;

pub const SETTINGS_FILENAME: &str = "settings.json";
pub const DB_FILENAME: &str = "desktop_jobs.db";
pub const WORK_SUBDIR: &str = ".smf-work";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopSettings {
    pub download_dir: PathBuf,
    pub cookie_string: String,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            cookie_string: String::new(),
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

    pub fn resolved_ytdlp() -> String {
        resolve_bundled_tool_path("yt-dlp")
    }

    pub fn resolved_gallery_dl() -> String {
        resolve_bundled_tool_path("gallery-dl")
    }

    pub fn resolved_ffmpeg() -> String {
        resolve_bundled_tool_path("ffmpeg")
    }

    pub fn resolved_deno() -> String {
        resolve_bundled_tool_path("deno")
    }

    pub fn resolved_bgutil_pot() -> String {
        resolve_bundled_tool_path("bgutil-pot")
    }

    pub fn resolved_ytdlp_plugin_dirs() -> PathBuf {
        resolve_bundled_ytdlp_plugins_dir()
    }

    pub fn resolved_bgutil_pot_plugin() -> PathBuf {
        Self::resolved_ytdlp_plugin_dirs().join(BGUTIL_POT_PLUGIN_FILENAME)
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.download_dir.join(WORK_SUBDIR)
    }

    pub fn to_engine_config_with_pot(&self, auto_pot_url: Option<&str>) -> EngineConfig {
        let effective_pot = auto_pot_url.and_then(non_empty).map(ToOwned::to_owned);
        let plugin_dirs = Self::resolved_ytdlp_plugin_dirs();
        let ytdlp_plugin_dirs = if plugin_dirs.is_dir() {
            Some(plugin_dirs)
        } else {
            None
        };

        let cookies = non_empty(&self.cookie_string).and_then(|raw| decode_cookie_code(raw).ok());

        EngineConfig {
            temp_dir: self.temp_dir(),
            ytdlp_path: Self::resolved_ytdlp(),
            gallery_dl_path: Self::resolved_gallery_dl(),
            ffmpeg_path: Self::resolved_ffmpeg(),
            deno_path: Self::resolved_deno(),
            ytdlp: YtdlpConfig {
                cookies,
                pot_provider_url: effective_pot,
                ytdlp_plugin_dirs,
                youtube_player_clients: None,
            },
            file_ttl_seconds: None,
            storage_layout: StorageLayout::DirectSave,
            compute_album_crc32: false,
            retain_expired_job_history: false,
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

        let cookie_code = "smfc1:eyJ2IjoxLCJkb21haW5zIjpbInlvdXR1YmUuY29tIl0sImNvb2tpZXMiOlt7ImRvbWFpbiI6Ii55b3V0dWJlLmNvbSIsIm5hbWUiOiJTSUQiLCJ2YWx1ZSI6ImFiYzEyMyIsInBhdGgiOiIvIiwic2VjdXJlIjp0cnVlLCJleHBpcmVzIjoxOTAwMDAwMDAwLCJodHRwX29ubHkiOnRydWV9XX0".to_owned();

        let cfg = DesktopSettings {
            download_dir: dl_dir.clone(),
            cookie_string: cookie_code,
        };
        cfg.save_to(&settings_file).expect("save settings");

        let loaded = DesktopSettings::load_from(&settings_file);
        assert_eq!(loaded, cfg);

        let engine = loaded.to_engine_config_with_pot(Some("http://127.0.0.1:49999"));
        assert_eq!(engine.temp_dir, dl_dir.join(WORK_SUBDIR));
        assert_eq!(engine.ytdlp_path, DesktopSettings::resolved_ytdlp());
        assert_eq!(
            engine.gallery_dl_path,
            DesktopSettings::resolved_gallery_dl()
        );
        assert_eq!(engine.ffmpeg_path, DesktopSettings::resolved_ffmpeg());
        assert_eq!(engine.deno_path, DesktopSettings::resolved_deno());
        let decoded = engine.ytdlp.cookies.as_deref().expect("decoded cookies");
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].domain, ".youtube.com");
        assert_eq!(decoded[0].name, "SID");
        assert_eq!(decoded[0].value, "abc123");
        assert_eq!(
            engine.ytdlp.pot_provider_url.as_deref(),
            Some("http://127.0.0.1:49999")
        );
        assert_eq!(engine.file_ttl_seconds, None);
        assert_eq!(engine.storage_layout, StorageLayout::DirectSave);
        assert!(!engine.compute_album_crc32);

        let _ = std::fs::remove_dir_all(&base);
    }
}
