use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use uuid::Uuid;

use crate::core::error::AppError;
use crate::extractors::types::CookieItem;

pub fn format_netscape_cookies(cookies: &[CookieItem]) -> String {
    let mut out = String::from("# Netscape HTTP Cookie File\n");

    for cookie in cookies {
        let domain_clean = strip_control_delims(&cookie.domain);
        let domain = domain_clean.trim();
        let name_clean = strip_control_delims(&cookie.name);
        let name = name_clean.trim();

        if domain.is_empty() || name.is_empty() {
            continue;
        }

        let include_subdomains = if domain.starts_with('.') {
            "TRUE"
        } else {
            "FALSE"
        };

        let raw_path = cookie.path.as_deref().unwrap_or("/");
        let path_clean = strip_control_delims(raw_path);
        let path = if path_clean.is_empty() {
            "/"
        } else {
            path_clean.as_str()
        };

        let secure = if cookie.secure.unwrap_or(false) {
            "TRUE"
        } else {
            "FALSE"
        };

        let expires = cookie.expires.unwrap_or(0).max(0);
        let value = strip_control_delims(&cookie.value);

        out.push_str(&format!(
            "{domain}\t{include_subdomains}\t{path}\t{secure}\t{expires}\t{name}\t{value}\n"
        ));
    }

    out
}

pub struct EphemeralCookieFile {
    path: PathBuf,
}

impl EphemeralCookieFile {
    pub fn create(cookies: &[CookieItem]) -> Result<Self, AppError> {
        let path = std::env::temp_dir().join(format!("fsdl-cookies-{}.txt", Uuid::new_v4()));
        let content = format_netscape_cookies(cookies);

        let mut options = OpenOptions::new();
        options.write(true).create_new(true);

        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }

        let mut file = options
            .open(&path)
            .map_err(|err| AppError::Internal(format!("failed to create cookie file: {err}")))?;

        if let Err(err) = file.write_all(content.as_bytes()) {
            let _ = std::fs::remove_file(&path);
            return Err(AppError::Internal(format!(
                "failed to write cookie file: {err}"
            )));
        }

        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for EphemeralCookieFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn strip_control_delims(value: &str) -> String {
    value
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\t'))
        .collect()
}
