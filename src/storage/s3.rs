use std::sync::Arc;
use std::time::Duration;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::BehaviorVersion;
use aws_sdk_s3::config::Credentials;
use aws_sdk_s3::config::Region;
use aws_sdk_s3::config::RequestChecksumCalculation;
use aws_sdk_s3::config::ResponseChecksumValidation;
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::CompletedMultipartUpload;
use aws_sdk_s3::types::CompletedPart;
use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::io::ReaderStream;

use crate::config::AppConfig;
use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::storage::object_store::BoxFuture;
use crate::storage::object_store::FetchedObject;
use crate::storage::object_store::ObjectStorage;
use crate::storage::object_store::ObjectStorageInfo;
use crate::storage::object_store::ObjectSummary;
use crate::storage::object_store::PresignGetRequest;
use crate::storage::object_store::UploadObjectRequest;
use crate::storage::object_store::build_content_disposition_string;

const MULTIPART_THRESHOLD_BYTES: u64 = 16 * 1024 * 1024;
const MULTIPART_PART_SIZE_BYTES: usize = 8 * 1024 * 1024;
const DELETE_CONCURRENCY: usize = 8;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);
const STREAM_CHUNK_CAPACITY: usize = 64 * 1024;

#[derive(Clone)]
pub struct S3ObjectStorage {
    internal_client: Client,
    presign_client: Option<Client>,
    bucket: String,
    endpoint: String,
    public_endpoint: Option<String>,
}

impl S3ObjectStorage {
    pub fn new(cfg: &AppConfig) -> Result<Self, AppError> {
        let internal_client = build_s3_client(cfg, &cfg.s3_endpoint);
        let presign_client = cfg
            .s3_public_endpoint
            .as_deref()
            .map(|public| build_s3_client(cfg, public));

        Ok(Self {
            internal_client,
            presign_client,
            bucket: cfg.s3_bucket.clone(),
            endpoint: cfg.s3_endpoint.clone(),
            public_endpoint: cfg.s3_public_endpoint.clone(),
        })
    }

    async fn put_single(
        &self,
        req: UploadObjectRequest<'_>,
        content_disposition: String,
        cancel: CancelToken,
    ) -> Result<(), AppError> {
        let body = ByteStream::from_path(req.file_path)
            .await
            .map_err(|e| AppError::Storage(format!("failed to open temp file for upload: {e}")))?;

        let content_length = i64::try_from(req.size_bytes)
            .map_err(|_| AppError::Storage("file exceeds maximum S3 object size".to_owned()))?;

        let fut = self
            .internal_client
            .put_object()
            .bucket(&self.bucket)
            .key(req.key)
            .content_type(req.content_type)
            .content_disposition(content_disposition)
            .content_length(content_length)
            .body(body)
            .send();

        let res = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(AppError::Canceled("upload canceled".to_owned()));
            }
            res = fut => res,
        };

        res.map(|_| ())
            .map_err(|e| AppError::Storage(format!("S3 PutObject failed for '{}': {e}", req.key)))
    }

    async fn put_multipart(
        &self,
        req: UploadObjectRequest<'_>,
        content_disposition: String,
        cancel: CancelToken,
    ) -> Result<(), AppError> {
        let create = self
            .internal_client
            .create_multipart_upload()
            .bucket(&self.bucket)
            .key(req.key)
            .content_type(req.content_type)
            .content_disposition(content_disposition)
            .send()
            .await
            .map_err(|e| {
                AppError::Storage(format!(
                    "S3 CreateMultipartUpload failed for '{}': {e}",
                    req.key
                ))
            })?;

        let upload_id = create
            .upload_id()
            .ok_or_else(|| {
                AppError::Storage("S3 CreateMultipartUpload did not return upload_id".to_owned())
            })?
            .to_owned();

        let result = self.upload_parts(&req, &upload_id, &cancel).await;
        match result {
            Ok(completed_parts) => {
                let completed = CompletedMultipartUpload::builder()
                    .set_parts(Some(completed_parts))
                    .build();

                let complete_res = self
                    .internal_client
                    .complete_multipart_upload()
                    .bucket(&self.bucket)
                    .key(req.key)
                    .upload_id(&upload_id)
                    .multipart_upload(completed)
                    .send()
                    .await;

                if let Err(err) = complete_res {
                    self.abort_upload_best_effort(req.key, &upload_id).await;
                    return Err(AppError::Storage(format!(
                        "S3 CompleteMultipartUpload failed for '{}': {err}",
                        req.key
                    )));
                }
                Ok(())
            }
            Err(err) => {
                self.abort_upload_best_effort(req.key, &upload_id).await;
                Err(err)
            }
        }
    }

    async fn upload_parts(
        &self,
        req: &UploadObjectRequest<'_>,
        upload_id: &str,
        cancel: &CancelToken,
    ) -> Result<Vec<CompletedPart>, AppError> {
        let mut file = tokio::fs::File::open(req.file_path)
            .await
            .map_err(|e| AppError::Storage(format!("failed to open temp file for upload: {e}")))?;

        let mut parts = Vec::new();
        let mut part_number: i32 = 1;
        let mut buf = vec![0u8; MULTIPART_PART_SIZE_BYTES];

        loop {
            if cancel.is_canceled() {
                return Err(AppError::Canceled("upload canceled".to_owned()));
            }

            let filled = read_full_chunk(&mut file, &mut buf).await?;
            if filled == 0 {
                break;
            }

            let body = ByteStream::from(buf[..filled].to_vec());
            let upload_fut = self
                .internal_client
                .upload_part()
                .bucket(&self.bucket)
                .key(req.key)
                .upload_id(upload_id)
                .part_number(part_number)
                .content_length(filled as i64)
                .body(body)
                .send();

            let resp = tokio::select! {
                _ = cancel.cancelled() => {
                    return Err(AppError::Canceled("upload canceled".to_owned()));
                }
                res = upload_fut => res,
            }
            .map_err(|e| {
                AppError::Storage(format!(
                    "S3 UploadPart {part_number} failed for '{}': {e}",
                    req.key
                ))
            })?;

            let etag = resp.e_tag().ok_or_else(|| {
                AppError::Storage(format!(
                    "S3 UploadPart {part_number} missing ETag for '{}'",
                    req.key
                ))
            })?;

            parts.push(
                CompletedPart::builder()
                    .e_tag(etag)
                    .part_number(part_number)
                    .build(),
            );
            part_number = part_number.saturating_add(1);
        }

        if parts.is_empty() {
            return Err(AppError::Storage(
                "multipart upload read zero bytes from file".to_owned(),
            ));
        }

        Ok(parts)
    }

    async fn abort_upload_best_effort(&self, key: &str, upload_id: &str) {
        if let Err(err) = self
            .internal_client
            .abort_multipart_upload()
            .bucket(&self.bucket)
            .key(key)
            .upload_id(upload_id)
            .send()
            .await
        {
            tracing::warn!(
                "Failed to abort multipart upload '{upload_id}' for key '{key}': {err}"
            );
        }
    }

    fn base_info(&self) -> ObjectStorageInfo {
        ObjectStorageInfo {
            provider: "s3".to_owned(),
            endpoint: self.endpoint.clone(),
            public_endpoint: self.public_endpoint.clone(),
            bucket: self.bucket.clone(),
            healthy: true,
            error: None,
        }
    }

    async fn delete_single_internal(&self, key: &str) -> Result<bool, AppError> {
        let res = self
            .internal_client
            .delete_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await;

        match res {
            Ok(_) => Ok(true),
            Err(err) => {
                if is_not_found_error(&err) {
                    Ok(false)
                } else {
                    Err(AppError::Storage(format!(
                        "S3 DeleteObject failed for '{key}': {err}"
                    )))
                }
            }
        }
    }
}

impl ObjectStorage for S3ObjectStorage {
    fn ensure_bucket(&self) -> BoxFuture<'_, Result<(), AppError>> {
        Box::pin(async move {
            let head_res = self
                .internal_client
                .head_bucket()
                .bucket(&self.bucket)
                .send()
                .await;

            match head_res {
                Ok(_) => return Ok(()),
                Err(err) if is_not_found_error(&err) => {}
                Err(err) => {
                    return Err(AppError::Storage(format!(
                        "S3 HeadBucket failed for '{}': {err}",
                        self.bucket
                    )));
                }
            }

            let create_res = self
                .internal_client
                .create_bucket()
                .bucket(&self.bucket)
                .send()
                .await;

            match create_res {
                Ok(_) => Ok(()),
                Err(err) if is_bucket_already_exists(&err) => Ok(()),
                Err(err) => Err(AppError::Storage(format!(
                    "S3 CreateBucket failed for '{}': {err}",
                    self.bucket
                ))),
            }
        })
    }

    fn health_check(&self) -> BoxFuture<'_, ObjectStorageInfo> {
        Box::pin(async move {
            let mut info = self.base_info();
            let check = tokio::time::timeout(
                HEALTH_TIMEOUT,
                self.internal_client
                    .head_bucket()
                    .bucket(&self.bucket)
                    .send(),
            )
            .await;

            match check {
                Ok(Ok(_)) => {
                    info.healthy = true;
                    info.error = None;
                }
                Ok(Err(err)) => {
                    info.healthy = false;
                    info.error = Some(format!("{err}"));
                }
                Err(_) => {
                    info.healthy = false;
                    info.error = Some("object storage health check timed out".to_owned());
                }
            }

            info
        })
    }

    fn upload_file(
        &self,
        req: UploadObjectRequest<'_>,
        cancel: CancelToken,
    ) -> BoxFuture<'_, Result<(), AppError>> {
        let key = req.key.to_owned();
        let file_path = req.file_path.to_path_buf();
        let content_type = req.content_type.to_owned();
        let download_filename = req.download_filename.to_owned();
        let size_bytes = req.size_bytes;

        Box::pin(async move {
            let content_disposition = build_content_disposition_string(&download_filename);
            let owned_req = UploadObjectRequest {
                key: &key,
                file_path: &file_path,
                content_type: &content_type,
                download_filename: &download_filename,
                size_bytes,
            };

            if size_bytes >= MULTIPART_THRESHOLD_BYTES {
                self.put_multipart(owned_req, content_disposition, cancel)
                    .await
            } else {
                self.put_single(owned_req, content_disposition, cancel)
                    .await
            }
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
            let mut req = self
                .internal_client
                .get_object()
                .bucket(&self.bucket)
                .key(&key);
            if let Some(ref r) = range {
                req = req.range(r);
            }

            let output = req.send().await.map_err(|err| {
                if is_not_found_error(&err) {
                    AppError::NotFound("file not available".to_owned())
                } else if is_range_not_satisfiable_error(&err) {
                    AppError::RangeNotSatisfiable("requested byte range not satisfiable".to_owned())
                } else {
                    AppError::Storage(format!("S3 GetObject failed for '{key}': {err}"))
                }
            })?;

            let content_type = output.content_type().map(ToOwned::to_owned);
            let content_range = output.content_range().map(ToOwned::to_owned);
            let is_partial = content_range.is_some();
            let content_length = output
                .content_length()
                .and_then(|v| u64::try_from(v).ok());

            let reader = output.body.into_async_read();
            let stream = ReaderStream::with_capacity(reader, STREAM_CHUNK_CAPACITY);

            Ok(FetchedObject {
                stream: Box::pin(stream),
                content_type,
                content_length,
                content_range,
                is_partial,
            })
        })
    }

    fn presign_get(
        &self,
        req: PresignGetRequest<'_>,
    ) -> BoxFuture<'_, Result<Option<String>, AppError>> {
        let key = req.key.to_owned();
        let filename = req.download_filename.to_owned();
        let content_type = req.content_type.to_owned();
        let expires_in = req.expires_in;

        Box::pin(async move {
            let Some(client) = self.presign_client.as_ref() else {
                return Ok(None);
            };

            let presigning_config = PresigningConfig::expires_in(expires_in)
                .map_err(|e| AppError::Internal(format!("invalid presign expiration: {e}")))?;

            let disposition = build_content_disposition_string(&filename);
            let presigned = client
                .get_object()
                .bucket(&self.bucket)
                .key(&key)
                .response_content_disposition(disposition)
                .response_content_type(content_type)
                .presigned(presigning_config)
                .await
                .map_err(|e| AppError::Storage(format!("failed to presign S3 GET URL: {e}")))?;

            Ok(Some(presigned.uri().to_owned()))
        })
    }

    fn delete_objects(&self, keys: &[String]) -> BoxFuture<'_, Result<usize, AppError>> {
        let keys = keys.to_vec();
        Box::pin(async move {
            if keys.is_empty() {
                return Ok(0);
            }

            let sem = Arc::new(Semaphore::new(DELETE_CONCURRENCY));
            let mut join_set = JoinSet::new();

            for key in keys {
                let this = self.clone();
                let sem = Arc::clone(&sem);
                join_set.spawn(async move {
                    let _permit = sem
                        .acquire_owned()
                        .await
                        .map_err(|_| AppError::Internal("delete semaphore closed".to_owned()))?;
                    this.delete_single_internal(&key).await
                });
            }

            let mut removed = 0usize;
            let mut first_err: Option<AppError> = None;
            while let Some(joined) = join_set.join_next().await {
                match joined {
                    Ok(Ok(true)) => removed = removed.saturating_add(1),
                    Ok(Ok(false)) => {}
                    Ok(Err(err)) => {
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                    Err(err) => {
                        if first_err.is_none() {
                            first_err = Some(AppError::Internal(format!(
                                "delete task panicked: {err}"
                            )));
                        }
                    }
                }
            }

            if let Some(err) = first_err {
                return Err(err);
            }
            Ok(removed)
        })
    }

    fn list_objects(&self, prefix: &str) -> BoxFuture<'_, Result<Vec<ObjectSummary>, AppError>> {
        let prefix = prefix.to_owned();
        Box::pin(async move {
            let mut items = Vec::new();
            let mut continuation_token: Option<String> = None;

            loop {
                let mut req = self
                    .internal_client
                    .list_objects_v2()
                    .bucket(&self.bucket);
                if !prefix.is_empty() {
                    req = req.prefix(&prefix);
                }
                if let Some(ref token) = continuation_token {
                    req = req.continuation_token(token);
                }

                let resp = req
                    .send()
                    .await
                    .map_err(|e| AppError::Storage(format!("S3 ListObjectsV2 failed: {e}")))?;

                for obj in resp.contents() {
                    let Some(key) = obj.key() else {
                        continue;
                    };
                    let size_bytes = obj.size().and_then(|s| u64::try_from(s).ok()).unwrap_or(0);
                    let last_modified_ms = obj
                        .last_modified()
                        .and_then(|dt| dt.to_millis().ok())
                        .unwrap_or(0);
                    items.push(ObjectSummary {
                        key: key.to_owned(),
                        size_bytes,
                        last_modified_ms,
                    });
                }

                if resp.is_truncated() == Some(true) {
                    continuation_token = resp.next_continuation_token().map(ToOwned::to_owned);
                    if continuation_token.is_none() {
                        break;
                    }
                } else {
                    break;
                }
            }

            Ok(items)
        })
    }

    fn abort_stale_multipart_uploads(
        &self,
        prefix: &str,
        older_than_ms: i64,
    ) -> BoxFuture<'_, Result<usize, AppError>> {
        let prefix = prefix.to_owned();
        Box::pin(async move {
            let mut aborted = 0usize;
            let mut key_marker: Option<String> = None;
            let mut upload_id_marker: Option<String> = None;

            loop {
                let mut req = self
                    .internal_client
                    .list_multipart_uploads()
                    .bucket(&self.bucket);
                if !prefix.is_empty() {
                    req = req.prefix(&prefix);
                }
                if let Some(ref km) = key_marker {
                    req = req.key_marker(km);
                }
                if let Some(ref um) = upload_id_marker {
                    req = req.upload_id_marker(um);
                }

                let resp = match req.send().await {
                    Ok(resp) => resp,
                    Err(err) if is_not_implemented_error(&err) => return Ok(0),
                    Err(err) => {
                        return Err(AppError::Storage(format!(
                            "S3 ListMultipartUploads failed: {err}"
                        )));
                    }
                };

                for upload in resp.uploads() {
                    let (Some(key), Some(upload_id)) = (upload.key(), upload.upload_id()) else {
                        continue;
                    };
                    let initiated_ms = upload
                        .initiated()
                        .and_then(|dt| dt.to_millis().ok())
                        .unwrap_or(i64::MAX);
                    if initiated_ms <= older_than_ms
                        && self
                            .internal_client
                            .abort_multipart_upload()
                            .bucket(&self.bucket)
                            .key(key)
                            .upload_id(upload_id)
                            .send()
                            .await
                            .is_ok()
                    {
                        aborted = aborted.saturating_add(1);
                    }
                }

                if resp.is_truncated() == Some(true) {
                    key_marker = resp.next_key_marker().map(ToOwned::to_owned);
                    upload_id_marker = resp.next_upload_id_marker().map(ToOwned::to_owned);
                    if key_marker.is_none() && upload_id_marker.is_none() {
                        break;
                    }
                } else {
                    break;
                }
            }

            Ok(aborted)
        })
    }
}

fn build_s3_client(cfg: &AppConfig, endpoint_url: &str) -> Client {
    let creds = Credentials::new(
        cfg.s3_access_key_id.clone(),
        cfg.s3_secret_access_key.clone(),
        None,
        None,
        "static",
    );
    let s3_conf = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new(cfg.s3_region.clone()))
        .endpoint_url(endpoint_url.to_owned())
        .credentials_provider(creds)
        .force_path_style(cfg.s3_force_path_style)
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    Client::from_conf(s3_conf)
}

async fn read_full_chunk(file: &mut tokio::fs::File, buf: &mut [u8]) -> Result<usize, AppError> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = file
            .read(&mut buf[filled..])
            .await
            .map_err(|e| AppError::Storage(format!("failed to read temp file chunk: {e}")))?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

fn extract_status_and_code<E: std::fmt::Debug>(
    err: &aws_sdk_s3::error::SdkError<E>,
) -> (Option<u16>, Option<String>) {
    let status = err.raw_response().map(|resp| resp.status().as_u16());
    let body_text = format!("{err:?}");
    let code = if body_text.contains("NoSuchBucket") {
        Some("NoSuchBucket".to_owned())
    } else if body_text.contains("NoSuchKey") {
        Some("NoSuchKey".to_owned())
    } else if body_text.contains("BucketAlreadyOwnedByYou") {
        Some("BucketAlreadyOwnedByYou".to_owned())
    } else if body_text.contains("BucketAlreadyExists") {
        Some("BucketAlreadyExists".to_owned())
    } else if body_text.contains("InvalidRange") {
        Some("InvalidRange".to_owned())
    } else if body_text.contains("NotImplemented") {
        Some("NotImplemented".to_owned())
    } else {
        None
    };
    (status, code)
}

fn is_not_found_error<E: std::fmt::Debug>(err: &aws_sdk_s3::error::SdkError<E>) -> bool {
    let (status, code) = extract_status_and_code(err);
    status == Some(404) || matches!(code.as_deref(), Some("NoSuchBucket" | "NoSuchKey"))
}

fn is_bucket_already_exists<E: std::fmt::Debug>(err: &aws_sdk_s3::error::SdkError<E>) -> bool {
    let (status, code) = extract_status_and_code(err);
    status == Some(409)
        || matches!(
            code.as_deref(),
            Some("BucketAlreadyOwnedByYou" | "BucketAlreadyExists")
        )
}

fn is_range_not_satisfiable_error<E: std::fmt::Debug>(
    err: &aws_sdk_s3::error::SdkError<E>,
) -> bool {
    let (status, code) = extract_status_and_code(err);
    status == Some(416) || matches!(code.as_deref(), Some("InvalidRange"))
}

fn is_not_implemented_error<E: std::fmt::Debug>(err: &aws_sdk_s3::error::SdkError<E>) -> bool {
    let (status, code) = extract_status_and_code(err);
    status == Some(501) || matches!(code.as_deref(), Some("NotImplemented"))
}
