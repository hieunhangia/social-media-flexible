use std::fs::OpenOptions;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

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

pub fn build_cookie_header_for_url(cookies: &[CookieItem], target_url: &str) -> Option<String> {
    let (scheme, host, req_path) = parse_target_url(target_url)?;
    let now_epoch_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let mut pairs: Vec<(String, String)> = Vec::new();

    for cookie in cookies {
        let domain = strip_header_delims(&cookie.domain).trim().to_owned();
        let name = strip_header_delims(&cookie.name).trim().to_owned();
        if domain.is_empty() || name.is_empty() {
            continue;
        }

        if let Some(exp) = cookie.expires
            && exp > 0
            && exp < now_epoch_secs
        {
            continue;
        }

        if cookie.secure == Some(true) && scheme != "https" {
            continue;
        }

        if !domain_matches_rfc6265(&host, &domain) {
            continue;
        }

        let raw_path = cookie.path.as_deref().unwrap_or("/").trim();
        let cookie_path = if raw_path.is_empty() || !raw_path.starts_with('/') {
            "/"
        } else {
            raw_path
        };
        if !path_matches_rfc6265(&req_path, cookie_path) {
            continue;
        }

        let value = strip_header_delims(&cookie.value);
        if let Some(existing) = pairs.iter_mut().find(|(k, _)| k == &name) {
            existing.1 = value;
        } else {
            pairs.push((name, value));
        }
    }

    if pairs.is_empty() {
        return None;
    }

    let header = pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    Some(header)
}

pub struct EphemeralCookieFile {
    path: PathBuf,
}

impl EphemeralCookieFile {
    pub fn create(cookies: &[CookieItem]) -> Result<Self, AppError> {
        let content = format_netscape_cookies(cookies);
        Self::write_bytes(content.as_bytes())
    }

    pub fn copy_from_path(src: &Path) -> Result<Self, AppError> {
        let bytes = std::fs::read(src).map_err(|err| {
            AppError::BadRequest(format!(
                "configured cookies file is unreadable '{}': {err}",
                src.display()
            ))
        })?;
        Self::write_bytes(&bytes)
    }

    fn write_bytes(bytes: &[u8]) -> Result<Self, AppError> {
        let path = std::env::temp_dir().join(format!("smf-cookies-{}.txt", Uuid::new_v4()));

        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut file = opts
            .open(&path)
            .map_err(|err| AppError::Internal(format!("failed to create cookie file: {err}")))?;

        if let Err(err) = file.write_all(bytes) {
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

fn parse_target_url(target_url: &str) -> Option<(String, String, String)> {
    let trimmed = target_url.trim();
    let (scheme_raw, rest) = trimmed.split_once("://")?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }

    let (authority, path_rest) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    let host_port = match authority.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => authority,
    };

    let raw_host = if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        &host_port[..=end]
    } else {
        host_port.split(':').next().unwrap_or("")
    };

    let host = raw_host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }

    let raw_path = if path_rest.starts_with('/') {
        path_rest.split(['?', '#']).next().unwrap_or("/")
    } else {
        "/"
    };
    let req_path = if raw_path.is_empty() { "/" } else { raw_path };

    Some((scheme, host, req_path.to_owned()))
}

fn domain_matches_rfc6265(host: &str, cookie_domain: &str) -> bool {
    let lower = cookie_domain.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('.') {
        let base = rest.trim_start_matches('.').trim_end_matches('.');
        !base.is_empty()
            && (host == base
                || host
                    .strip_suffix(base)
                    .is_some_and(|prefix| prefix.ends_with('.')))
    } else {
        let base = lower.trim_end_matches('.');
        !base.is_empty() && host == base
    }
}

fn path_matches_rfc6265(req_path: &str, cookie_path: &str) -> bool {
    req_path == cookie_path
        || (req_path.starts_with(cookie_path)
            && (cookie_path.ends_with('/')
                || req_path.as_bytes().get(cookie_path.len()) == Some(&b'/')))
}

fn strip_control_delims(value: &str) -> String {
    value
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\t'))
        .collect()
}

fn strip_header_delims(value: &str) -> String {
    value
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n' | ';'))
        .collect()
}
