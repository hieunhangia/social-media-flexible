use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;

pub const APP_DIR_NAME: &str = "social-media-flexible";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn default_download_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        if let Ok(xdg) = std::env::var("XDG_DOWNLOAD_DIR") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join(APP_DIR_NAME);
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let home_path = PathBuf::from(&home);
            let user_dirs = home_path.join(".config").join("user-dirs.dirs");
            if let Ok(content) = std::fs::read_to_string(user_dirs)
                && let Some(parsed) = parse_xdg_download_dir(&content, &home_path)
            {
                return parsed.join(APP_DIR_NAME);
            }
            return home_path.join("Downloads").join(APP_DIR_NAME);
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("Downloads").join(APP_DIR_NAME);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("Downloads").join(APP_DIR_NAME);
            }
        }
    }

    std::env::temp_dir().join("social-media-flexible-downloads")
}

pub fn default_data_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join(APP_DIR_NAME);
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join(".local")
                    .join("share")
                    .join(APP_DIR_NAME);
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let trimmed = local.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join(APP_DIR_NAME);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("Library")
                    .join("Application Support")
                    .join(APP_DIR_NAME);
            }
        }
    }

    std::env::temp_dir().join("social-media-flexible-data")
}

pub fn open_path_in_os(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("Không tìm thấy tệp hoặc thư mục: {}", path.display()));
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::format::format_io_error("Không mở được tệp hoặc thư mục", &e))
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        if path.is_dir() {
            Command::new("explorer")
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(|_| ())
                .map_err(|e| crate::format::format_io_error("Không mở được thư mục", &e))
        } else {
            Command::new("cmd")
                .args(["/C", "start", ""])
                .arg(path)
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(|_| ())
                .map_err(|e| crate::format::format_io_error("Không mở được tệp", &e))
        }
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::format::format_io_error("Không mở được tệp hoặc thư mục", &e))
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        Err("Hệ điều hành này chưa hỗ trợ mở tệp tự động.".to_owned())
    }
}

#[cfg(any(target_os = "linux", test))]
pub fn parse_xdg_download_dir(content: &str, home_dir: &Path) -> Option<PathBuf> {
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix("XDG_DOWNLOAD_DIR=") else {
            continue;
        };
        let value = rest.trim().trim_matches('"');
        if value.is_empty() {
            return None;
        }
        if let Some(sub) = value.strip_prefix("$HOME/") {
            return Some(home_dir.join(sub));
        }
        if value == "$HOME" {
            return Some(home_dir.to_path_buf());
        }
        if value.starts_with('/') {
            return Some(PathBuf::from(value));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xdg_download_dir_with_home_expansion() {
        let home = Path::new("/home/alice");
        let sample = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Tải xuống\"\n";
        assert_eq!(
            parse_xdg_download_dir(sample, home),
            Some(PathBuf::from("/home/alice/Tải xuống"))
        );

        let absolute = "XDG_DOWNLOAD_DIR=\"/mnt/storage/Downloads\"\n";
        assert_eq!(
            parse_xdg_download_dir(absolute, home),
            Some(PathBuf::from("/mnt/storage/Downloads"))
        );
    }
}
