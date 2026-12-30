use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use serde::Deserialize;
use serde::Serialize;

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type ByteBoxStream =
    Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectStorageInfo {
    pub provider: String,
    pub endpoint: String,
    pub public_endpoint: Option<String>,
    pub bucket: String,
    pub healthy: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UploadObjectRequest<'a> {
    pub key: &'a str,
    pub file_path: &'a Path,
    pub content_type: &'a str,
    pub download_filename: &'a str,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct PresignGetRequest<'a> {
    pub key: &'a str,
    pub download_filename: &'a str,
    pub content_type: &'a str,
    pub expires_in: Duration,
}

pub struct FetchedObject {
    pub stream: ByteBoxStream,
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub content_range: Option<String>,
    pub is_partial: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectSummary {
    pub key: String,
    pub size_bytes: u64,
    pub last_modified_ms: i64,
}

pub trait ObjectStorage: Send + Sync {
    fn ensure_bucket(&self) -> BoxFuture<'_, Result<(), AppError>>;

    fn health_check(&self) -> BoxFuture<'_, ObjectStorageInfo>;

    fn upload_file(
        &self,
        req: UploadObjectRequest<'_>,
        cancel: CancelToken,
    ) -> BoxFuture<'_, Result<(), AppError>>;

    fn get_object(
        &self,
        key: &str,
        range: Option<&str>,
    ) -> BoxFuture<'_, Result<FetchedObject, AppError>>;

    fn presign_get(
        &self,
        req: PresignGetRequest<'_>,
    ) -> BoxFuture<'_, Result<Option<String>, AppError>>;

    fn delete_objects(&self, keys: &[String]) -> BoxFuture<'_, Result<usize, AppError>>;

    fn list_objects(&self, prefix: &str) -> BoxFuture<'_, Result<Vec<ObjectSummary>, AppError>>;

    fn abort_stale_multipart_uploads(
        &self,
        prefix: &str,
        older_than_ms: i64,
    ) -> BoxFuture<'_, Result<usize, AppError>>;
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

pub fn normalize_object_prefix(prefix: &str) -> String {
    let trimmed = prefix.trim().trim_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}/")
    }
}
