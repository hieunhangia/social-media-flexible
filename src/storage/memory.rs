use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::task::Context;
use std::task::Poll;

use bytes::Bytes;
use futures_core::Stream;

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::core::models::now_epoch_ms;
use crate::storage::object_store::BoxFuture;
use crate::storage::object_store::FetchedObject;
use crate::storage::object_store::ObjectStorage;
use crate::storage::object_store::ObjectStorageInfo;
use crate::storage::object_store::ObjectSummary;
use crate::storage::object_store::PresignGetRequest;
use crate::storage::object_store::UploadObjectRequest;
use crate::storage::object_store::build_content_disposition_string;
use crate::storage::object_store::percent_encode_rfc5987;

#[derive(Debug, Clone)]
struct StoredEntry {
    bytes: Bytes,
    content_type: String,
    last_modified_ms: i64,
}

struct OnceStream {
    data: Option<Bytes>,
}

impl Stream for OnceStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.data.take().map(Ok))
    }
}

#[derive(Clone)]
pub struct InMemoryObjectStorage {
    bucket: String,
    endpoint: String,
    public_endpoint: Option<String>,
    objects: Arc<Mutex<HashMap<String, StoredEntry>>>,
    fail_deletes: Arc<AtomicBool>,
    fail_uploads: Arc<AtomicBool>,
}

impl InMemoryObjectStorage {
    pub fn new(bucket: impl Into<String>) -> Self {
        Self {
            bucket: bucket.into(),
            endpoint: "http://memory.local:8333".to_owned(),
            public_endpoint: None,
            objects: Arc::new(Mutex::new(HashMap::new())),
            fail_deletes: Arc::new(AtomicBool::new(false)),
            fail_uploads: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_public_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.public_endpoint = Some(endpoint.into().trim_end_matches('/').to_owned());
        self
    }

    pub fn put_raw(
        &self,
        key: impl Into<String>,
        bytes: Vec<u8>,
        content_type: impl Into<String>,
        last_modified_ms: i64,
    ) {
        let mut guard = self.objects.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(
            key.into(),
            StoredEntry {
                bytes: Bytes::from(bytes),
                content_type: content_type.into(),
                last_modified_ms,
            },
        );
    }

    pub fn get_bytes(&self, key: &str) -> Option<Vec<u8>> {
        let guard = self.objects.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(key).map(|entry| entry.bytes.to_vec())
    }

    pub fn contains_key(&self, key: &str) -> bool {
        let guard = self.objects.lock().unwrap_or_else(|e| e.into_inner());
        guard.contains_key(key)
    }

    pub fn keys(&self) -> Vec<String> {
        let guard = self.objects.lock().unwrap_or_else(|e| e.into_inner());
        guard.keys().cloned().collect()
    }

    pub fn set_fail_deletes(&self, fail: bool) {
        self.fail_deletes.store(fail, Ordering::Relaxed);
    }

    pub fn set_fail_uploads(&self, fail: bool) {
        self.fail_uploads.store(fail, Ordering::Relaxed);
    }

    fn base_info(&self) -> ObjectStorageInfo {
        ObjectStorageInfo {
            provider: "memory".to_owned(),
            endpoint: self.endpoint.clone(),
            public_endpoint: self.public_endpoint.clone(),
            bucket: self.bucket.clone(),
            healthy: true,
            error: None,
        }
    }
}

impl ObjectStorage for InMemoryObjectStorage {
    fn ensure_bucket(&self) -> BoxFuture<'_, Result<(), AppError>> {
        Box::pin(async { Ok(()) })
    }

    fn health_check(&self) -> BoxFuture<'_, ObjectStorageInfo> {
        Box::pin(async move { self.base_info() })
    }

    fn upload_file(
        &self,
        req: UploadObjectRequest<'_>,
        cancel: CancelToken,
    ) -> BoxFuture<'_, Result<(), AppError>> {
        let key = req.key.to_owned();
        let file_path = req.file_path.to_path_buf();
        let content_type = req.content_type.to_owned();

        Box::pin(async move {
            if cancel.is_canceled() {
                return Err(AppError::Canceled("upload canceled".to_owned()));
            }
            if self.fail_uploads.load(Ordering::Relaxed) {
                return Err(AppError::Storage("simulated upload failure".to_owned()));
            }
            let data = tokio::fs::read(&file_path)
                .await
                .map_err(|e| AppError::Storage(format!("failed to read temp file: {e}")))?;
            if cancel.is_canceled() {
                return Err(AppError::Canceled("upload canceled".to_owned()));
            }
            let mut guard = self.objects.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                key,
                StoredEntry {
                    bytes: Bytes::from(data),
                    content_type,
                    last_modified_ms: now_epoch_ms(),
                },
            );
            Ok(())
        })
    }

    fn get_object(
        &self,
        key: &str,
        range: Option<&str>,
    ) -> BoxFuture<'_, Result<FetchedObject, AppError>> {
        let key = key.to_owned();
        let range = range.map(str::to_owned);

        Box::pin(async move {
            let entry = {
                let guard = self.objects.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .get(&key)
                    .cloned()
                    .ok_or_else(|| AppError::NotFound("object not found".to_owned()))?
            };

            let total_len = entry.bytes.len();
            if let Some(range_header) = range {
                let (start, end_inclusive) = parse_byte_range(&range_header, total_len)?;
                let slice = entry.bytes.slice(start..=end_inclusive);
                let len = slice.len() as u64;
                return Ok(FetchedObject {
                    stream: Box::pin(OnceStream { data: Some(slice) }),
                    content_type: Some(entry.content_type),
                    content_length: Some(len),
                    content_range: Some(format!("bytes {start}-{end_inclusive}/{total_len}")),
                    is_partial: true,
                });
            }

            let len = total_len as u64;
            Ok(FetchedObject {
                stream: Box::pin(OnceStream {
                    data: Some(entry.bytes),
                }),
                content_type: Some(entry.content_type),
                content_length: Some(len),
                content_range: None,
                is_partial: false,
            })
        })
    }

    fn presign_get(
        &self,
        req: PresignGetRequest<'_>,
    ) -> BoxFuture<'_, Result<Option<String>, AppError>> {
        let public = self.public_endpoint.clone();
        let bucket = self.bucket.clone();
        let key = req.key.to_owned();
        let disp = build_content_disposition_string(req.download_filename);
        let ctype = req.content_type.to_owned();
        let expires = req.expires_in.as_secs().max(1);

        Box::pin(async move {
            let Some(base) = public else {
                return Ok(None);
            };
            let encoded_key: String = key
                .split('/')
                .map(percent_encode_rfc5987)
                .collect::<Vec<_>>()
                .join("/");
            let url = format!(
                "{base}/{bucket}/{encoded_key}?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Expires={expires}&X-Amz-Signature=memorytest&response-content-disposition={}&response-content-type={}",
                percent_encode_rfc5987(&disp),
                percent_encode_rfc5987(&ctype),
            );
            Ok(Some(url))
        })
    }

    fn delete_objects(&self, keys: &[String]) -> BoxFuture<'_, Result<usize, AppError>> {
        let keys = keys.to_vec();
        Box::pin(async move {
            if self.fail_deletes.load(Ordering::Relaxed) {
                return Err(AppError::Storage("simulated delete failure".to_owned()));
            }
            let mut guard = self.objects.lock().unwrap_or_else(|e| e.into_inner());
            let mut removed = 0usize;
            for key in keys {
                if guard.remove(&key).is_some() {
                    removed = removed.saturating_add(1);
                }
            }
            Ok(removed)
        })
    }

    fn list_objects(&self, prefix: &str) -> BoxFuture<'_, Result<Vec<ObjectSummary>, AppError>> {
        let prefix = prefix.to_owned();
        Box::pin(async move {
            let guard = self.objects.lock().unwrap_or_else(|e| e.into_inner());
            let mut items: Vec<ObjectSummary> = guard
                .iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .map(|(k, v)| ObjectSummary {
                    key: k.clone(),
                    size_bytes: v.bytes.len() as u64,
                    last_modified_ms: v.last_modified_ms,
                })
                .collect();
            items.sort_by(|a, b| a.key.cmp(&b.key));
            Ok(items)
        })
    }

    fn abort_stale_multipart_uploads(
        &self,
        _prefix: &str,
        _older_than_ms: i64,
    ) -> BoxFuture<'_, Result<usize, AppError>> {
        Box::pin(async { Ok(0) })
    }
}

fn parse_byte_range(header: &str, total_len: usize) -> Result<(usize, usize), AppError> {
    if total_len == 0 {
        return Err(AppError::RangeNotSatisfiable(
            "cannot satisfy range on empty object".to_owned(),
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
        let suffix: usize = end_str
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

    let start: usize = start_str
        .parse()
        .map_err(|_| AppError::RangeNotSatisfiable("invalid range start".to_owned()))?;
    if start >= total_len {
        return Err(AppError::RangeNotSatisfiable(
            "range start beyond end of object".to_owned(),
        ));
    }

    let end_inclusive = if end_str.is_empty() {
        total_len - 1
    } else {
        let parsed: usize = end_str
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
