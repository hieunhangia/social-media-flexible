use std::fs::OpenOptions;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use uuid::Uuid;

use crate::core::error::AppError;
use crate::extractors::types::CookieItem;

pub const COOKIE_CODE_PREFIX: &str = "smfc1:";

#[derive(Debug, Deserialize)]
struct RawCookiePayload {
    #[serde(default)]
    cookies: Vec<CookieItem>,
}

pub fn is_cookie_code(raw: &str) -> bool {
    raw.trim().starts_with(COOKIE_CODE_PREFIX)
}

pub fn decode_cookie_code(raw: &str) -> Result<Vec<CookieItem>, AppError> {
    let trimmed = raw.trim();
    let encoded = trimmed
        .strip_prefix(COOKIE_CODE_PREFIX)
        .ok_or_else(|| {
            AppError::BadRequest(format!(
                "invalid cookie code: missing {COOKIE_CODE_PREFIX} prefix"
            ))
        })?
        .trim();

    if encoded.is_empty() {
        return Err(AppError::BadRequest(
            "invalid cookie code: payload is empty".to_owned(),
        ));
    }

    let padded = encoded.trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD
        .decode(padded)
        .map_err(|e| AppError::BadRequest(format!("invalid cookie code base64url: {e}")))?;

    let payload: RawCookiePayload = serde_json::from_slice(&bytes)
        .map_err(|e| AppError::BadRequest(format!("invalid cookie code JSON: {e}")))?;

    let cookies: Vec<CookieItem> = payload
        .cookies
        .into_iter()
        .filter_map(|mut item| {
            item.domain = strip_control_delims(&item.domain).trim().to_owned();
            item.name = strip_control_delims(&item.name).trim().to_owned();
            item.value = strip_control_delims(&item.value);
            if let Some(ref mut path) = item.path {
                let cleaned = strip_control_delims(path).trim().to_owned();
                if cleaned.is_empty() {
                    item.path = None;
                } else {
                    *path = cleaned;
                }
            }
            if item.domain.is_empty() || item.name.is_empty() {
                None
            } else {
                Some(item)
            }
        })
        .collect();

    if cookies.is_empty() {
        return Err(AppError::BadRequest(
            "invalid cookie code: no valid cookies found".to_owned(),
        ));
    }

    Ok(cookies)
}

pub fn summarize_cookies_by_domain(cookies: &[CookieItem]) -> Vec<(String, usize)> {
    let mut order: Vec<String> = Vec::new();
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

    for cookie in cookies {
        let label = normalize_cookie_summary_domain(&cookie.domain);
        if label.is_empty() {
            continue;
        }
        if let Some(count) = counts.get_mut(&label) {
            *count += 1;
        } else {
            order.push(label.clone());
            counts.insert(label, 1);
        }
    }

    order
        .into_iter()
        .filter_map(|domain| counts.get(&domain).map(|&c| (domain, c)))
        .collect()
}

fn normalize_cookie_summary_domain(raw: &str) -> String {
    let cleaned = raw
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    for base in ["youtube.com", "facebook.com", "instagram.com", "tiktok.com"] {
        if cleaned == base || cleaned.ends_with(&format!(".{base}")) {
            return base.to_owned();
        }
    }
    cleaned
        .strip_prefix("www.")
        .unwrap_or(&cleaned)
        .to_owned()
}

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

pub fn parse_ytdlp_cookies(raw: &str) -> Vec<CookieItem> {
    let mut out = Vec::new();
    let mut current: Option<CookieItem> = None;
    let now_epoch_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    for part in split_semicolon_quote_aware(raw) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some((raw_k, raw_v)) = trimmed.split_once('=') {
            let key = raw_k.trim();
            let val = unquote_cookie_value(raw_v.trim());
            let attr = key
                .strip_prefix('$')
                .unwrap_or(key)
                .to_ascii_lowercase();

            if is_reserved_cookie_attr(&attr) {
                if let Some(ref mut cookie) = current {
                    match attr.as_str() {
                        "domain" => {
                            cookie.domain = val;
                        }
                        "path" => {
                            if !val.is_empty() {
                                cookie.path = Some(val);
                            }
                        }
                        "expires" => {
                            if let Ok(ts) = val.parse::<i64>() {
                                cookie.expires = Some(ts);
                            } else if let Ok(st) = httpdate::parse_http_date(&val)
                                && let Ok(dur) = st.duration_since(UNIX_EPOCH)
                            {
                                cookie.expires = Some(dur.as_secs() as i64);
                            }
                        }
                        "max-age" => {
                            if let Ok(secs) = val.parse::<i64>() {
                                let exp = if secs <= 0 {
                                    1
                                } else {
                                    now_epoch_secs.saturating_add(secs)
                                };
                                cookie.expires = Some(exp);
                            }
                        }
                        "secure" => {
                            cookie.secure = Some(true);
                        }
                        "httponly" => {
                            cookie.http_only = Some(true);
                        }
                        _ => {}
                    }
                }
            } else if !key.is_empty() && !key.starts_with('$') {
                if let Some(prev) = current.take() {
                    out.push(prev);
                }
                current = Some(CookieItem {
                    domain: String::new(),
                    name: key.to_owned(),
                    value: val,
                    path: None,
                    secure: None,
                    expires: None,
                    http_only: None,
                });
            }
        } else {
            let flag = trimmed
                .strip_prefix('$')
                .unwrap_or(trimmed)
                .trim()
                .to_ascii_lowercase();
            match flag.as_str() {
                "secure" => {
                    if let Some(ref mut cookie) = current {
                        cookie.secure = Some(true);
                    }
                }
                "httponly" => {
                    if let Some(ref mut cookie) = current {
                        cookie.http_only = Some(true);
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(last) = current {
        out.push(last);
    }

    out
}

pub(crate) fn extract_url_host(target_url: &str) -> Option<String> {
    parse_target_url(target_url).map(|(_, host, _)| host)
}

fn split_semicolon_quote_aware(raw: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, ch) in raw.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ';' {
            parts.push(&raw[start..idx]);
            start = idx + 1;
        }
    }
    parts.push(&raw[start..]);
    parts
}

fn is_reserved_cookie_attr(attr: &str) -> bool {
    matches!(
        attr,
        "domain"
            | "path"
            | "expires"
            | "max-age"
            | "version"
            | "samesite"
            | "comment"
            | "priority"
            | "secure"
            | "httponly"
            | "partitioned"
    )
}

fn unquote_cookie_value(raw: &str) -> String {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        return raw.to_owned();
    }
    let inner = &raw[1..raw.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let mut look = chars.clone();
            let d1 = look.next();
            let d2 = look.next();
            let d3 = look.next();
            if let (Some(c1 @ '0'..='3'), Some(c2 @ '0'..='7'), Some(c3 @ '0'..='7')) = (d1, d2, d3)
            {
                let oct = [c1, c2, c3].iter().collect::<String>();
                if let Ok(byte) = u8::from_str_radix(&oct, 8) {
                    out.push(char::from(byte));
                    chars.next();
                    chars.next();
                    chars.next();
                    continue;
                }
            }
            if let Some(next) = chars.next() {
                out.push(next);
            } else {
                out.push('\\');
            }
        } else {
            out.push(ch);
        }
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
        .filter(|c| !c.is_control() && *c != ';')
        .collect()
}
