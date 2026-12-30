use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use bytes::Bytes;
use futures_core::Stream;
use serde::Deserialize;
use serde::Serialize;

use crate::core::error::AppError;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type ByteBoxStream =
    Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageInfo {
    pub provider: String,
    pub root_dir: String,
    pub healthy: bool,
    pub error: Option<String>,
}

pub struct OpenedFile {
    pub stream: ByteBoxStream,
    pub content_length: u64,
    pub content_range: Option<String>,
    pub is_partial: bool,
    pub etag: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFileSummary {
    pub key: String,
    pub size_bytes: u64,
    pub modified_ms: i64,
}

pub trait FileStorage: Send + Sync {
    fn init(&self) -> BoxFuture<'_, Result<(), AppError>>;

    fn health_check(&self) -> BoxFuture<'_, StorageInfo>;

    fn commit_file(&self, key: &str, source_path: &Path) -> BoxFuture<'_, Result<u64, AppError>>;

    fn commit_file_unique(
        &self,
        preferred_key: &str,
        source_path: &Path,
    ) -> BoxFuture<'_, Result<(String, u64), AppError>>;

    fn open_file(
        &self,
        key: &str,
        range: Option<&str>,
    ) -> BoxFuture<'_, Result<OpenedFile, AppError>>;

    fn delete_files(&self, keys: &[String]) -> BoxFuture<'_, Result<usize, AppError>>;

    fn list_files(&self) -> BoxFuture<'_, Result<Vec<StoredFileSummary>, AppError>>;

    fn compute_crc32(&self, key: &str) -> BoxFuture<'_, Result<u32, AppError>>;
}

pub fn build_content_disposition_string(raw_name: &str) -> String {
    let cleaned: String = raw_name
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '"' | '\\' | '/'))
        .collect();
    let display_name = if cleaned.trim().is_empty() {
        "download".to_string()
    } else {
        cleaned
    };

    let ascii_safe: String = display_name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded = percent_encode_rfc5987(&display_name);
    format!("attachment; filename=\"{ascii_safe}\"; filename*=UTF-8''{encoded}")
}

pub fn percent_encode_rfc5987(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let is_attr_char = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#' | b'$' | b'&' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
            );
        if is_attr_char {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
    }
    out
}

pub fn parse_byte_range(header: &str, total_len: u64) -> Result<(u64, u64), AppError> {
    if total_len == 0 {
        return Err(AppError::RangeNotSatisfiable(
            "cannot satisfy range on empty file".to_owned(),
        ));
    }
    let spec = header
        .trim()
        .strip_prefix("bytes=")
        .ok_or_else(|| AppError::RangeNotSatisfiable("invalid range header".to_owned()))?;
    if spec.contains(',') {
        return Err(AppError::RangeNotSatisfiable(
            "multi-range requests are not supported".to_owned(),
        ));
    }
    let (start_str, end_str) = spec
        .split_once('-')
        .ok_or_else(|| AppError::RangeNotSatisfiable("invalid byte range".to_owned()))?;

    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        let suffix: u64 = end_str
            .parse()
            .map_err(|_| AppError::RangeNotSatisfiable("invalid suffix range".to_owned()))?;
        if suffix == 0 {
            return Err(AppError::RangeNotSatisfiable(
                "suffix length must be greater than zero".to_owned(),
            ));
        }
        let start = total_len.saturating_sub(suffix);
        return Ok((start, total_len - 1));
    }

    let start: u64 = start_str
        .parse()
        .map_err(|_| AppError::RangeNotSatisfiable("invalid range start".to_owned()))?;
    if start >= total_len {
        return Err(AppError::RangeNotSatisfiable(
            "range start beyond end of file".to_owned(),
        ));
    }

    let end_inclusive = if end_str.is_empty() {
        total_len - 1
    } else {
        let parsed: u64 = end_str
            .parse()
            .map_err(|_| AppError::RangeNotSatisfiable("invalid range end".to_owned()))?;
        if parsed < start {
            return Err(AppError::RangeNotSatisfiable(
                "range end before range start".to_owned(),
            ));
        }
        parsed.min(total_len - 1)
    };

    Ok((start, end_inclusive))
}
