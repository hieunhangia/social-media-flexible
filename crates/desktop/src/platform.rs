use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;

use smf_core::tools::resolve_app_data_dir;

pub const DOWNLOADS_SUBDIR: &str = "downloads";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn default_download_dir() -> PathBuf {
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(exe_dir) = current_exe.parent()
    {
        return exe_dir.join(DOWNLOADS_SUBDIR);
    }

    PathBuf::from(DOWNLOADS_SUBDIR)
}

pub fn default_data_dir() -> PathBuf {
    resolve_app_data_dir()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dirs_are_portable_next_to_exe() {
        let exe_dir = std::env::current_exe()
            .expect("current exe")
            .parent()
            .expect("exe parent")
            .to_path_buf();
        let data_dir = default_data_dir();
        assert_eq!(data_dir, exe_dir.join(smf_core::tools::APP_DATA_SUBDIR));
        assert_eq!(default_download_dir(), exe_dir.join(DOWNLOADS_SUBDIR));
    }
}
