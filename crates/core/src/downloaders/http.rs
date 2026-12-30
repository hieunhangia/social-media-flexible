use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{
    ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, HeaderMap, HeaderName, HeaderValue, RANGE,
    USER_AGENT,
};
use tokio::task::JoinSet;

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::downloaders::disk::{CoalescedDiskWriter, DiskWriteHandle, WRITE_COALESCE_SIZE};
use crate::downloaders::speed::SpeedEstimator;
use crate::downloaders::transport::{
    TransportConfig, TransportPool, parse_retry_after, sleep_retry_backoff,
};
use crate::downloaders::{DEFAULT_USER_AGENT, safe_url_host};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
}

pub type ProgressCallback = Arc<dyn Fn(DownloadProgress) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct DownloadConfig {
    pub connections: usize,
    pub min_segment_size: u64,
    pub max_retries: usize,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub progress_interval: Duration,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            connections: 8,
            min_segment_size: 2 * 1024 * 1024,
            max_retries: 3,
            connect_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(30),
            progress_interval: Duration::from_millis(200),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub url: String,
    pub dest_path: PathBuf,
    pub headers: HashMap<String, String>,
    pub compute_crc32: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadResult {
    pub path: PathBuf,
    pub bytes_written: u64,
    pub segments_used: usize,
    pub crc32: Option<u32>,
}

#[derive(Clone)]
pub struct SegmentedDownloader {
    transport: TransportPool,
    config: DownloadConfig,
}

#[derive(Debug, Clone, Copy)]
struct ProbeInfo {
    total_bytes: Option<u64>,
    accept_ranges: bool,
}

#[derive(Debug)]
enum AttemptError {
    Retryable {
        msg: String,
        use_retry_client: bool,
        retry_after: Option<Duration>,
    },
    Fatal(AppError),
}

impl SegmentedDownloader {
    pub fn new(config: DownloadConfig) -> Result<Self, AppError> {
        let transport = TransportPool::new(TransportConfig {
            connect_timeout: config.connect_timeout,
            read_timeout: config.read_timeout,
            bulk_pool_max_idle: config.connections.max(16).saturating_mul(2),
        })?;
        Ok(Self { transport, config })
    }

    pub fn with_transport(config: DownloadConfig, transport: TransportPool) -> Self {
        Self { transport, config }
    }

    pub fn transport(&self) -> &TransportPool {
        &self.transport
    }

    pub async fn download(
        &self,
        req: DownloadRequest,
        cancel: CancelToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<DownloadResult, AppError> {
        validate_url(&req.url)?;
        if cancel.is_canceled() {
            return Err(AppError::Canceled("download canceled before start".into()));
        }

        let headers = build_headers(&req.headers)?;
        if let Some(parent) = req.dest_path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent).await.map_err(|err| {
                AppError::Download(format!("failed to create destination directory: {err}"))
            })?;
        }

        let part_path = make_part_path(&req.dest_path);
        remove_file_if_exists(&part_path).await;

        let result = self
            .download_inner(
                &req.url,
                &part_path,
                headers,
                req.compute_crc32,
                cancel.clone(),
                on_progress.clone(),
            )
            .await;

        let (bytes_written, segments_used, crc32) = match result {
            Ok(vals) => vals,
            Err(err) => {
                remove_file_if_exists(&part_path).await;
                return Err(err);
            }
        };

        if cancel.is_canceled() {
            remove_file_if_exists(&part_path).await;
            return Err(AppError::Canceled(
                "download canceled before finalize".into(),
            ));
        }

        if let Err(err) = finalize_part_file(&part_path, &req.dest_path).await {
            remove_file_if_exists(&part_path).await;
            return Err(err);
        }

        if let Some(cb) = on_progress {
            cb(DownloadProgress {
                downloaded_bytes: bytes_written,
                total_bytes: Some(bytes_written),
                speed_bps: 0,
            });
        }

        Ok(DownloadResult {
            path: req.dest_path,
            bytes_written,
            segments_used,
            crc32,
        })
    }

    async fn download_inner(
        &self,
        url: &str,
        part_path: &Path,
        headers: HeaderMap,
        compute_crc32: bool,
        cancel: CancelToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<(u64, usize, Option<u32>), AppError> {
        let probe = self.probe_remote(url, &headers, &cancel).await?;

        if probe.accept_ranges
            && let Some(total) = probe.total_bytes
            && total >= self.config.min_segment_size.saturating_mul(2)
            && self.config.connections > 1
        {
            let segments =
                ((total / self.config.min_segment_size) as usize).clamp(1, self.config.connections);
            let (bytes, crc32) = self
                .download_segmented(
                    url,
                    part_path,
                    &headers,
                    total,
                    segments,
                    compute_crc32,
                    cancel,
                    on_progress,
                )
                .await?;
            return Ok((bytes, segments, crc32));
        }

        let (bytes, crc32) = self
            .download_single_stream(
                url,
                part_path,
                &headers,
                probe.total_bytes,
                compute_crc32,
                cancel,
                on_progress,
            )
            .await?;
        Ok((bytes, 1, crc32))
    }

    async fn probe_remote(
        &self,
        url: &str,
        headers: &HeaderMap,
        cancel: &CancelToken,
    ) -> Result<ProbeInfo, AppError> {
        let mut total_bytes: Option<u64> = None;
        let mut accept_ranges = false;

        let head_fut = self
            .transport
            .bulk_client()
            .head(url)
            .headers(headers.clone())
            .send();
        let head_res = tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("download canceled".into())),
            res = tokio::time::timeout(self.config.read_timeout, head_fut) => res,
        };

        if let Ok(Ok(resp)) = head_res
            && resp.status().is_success()
        {
            total_bytes = parse_content_length(resp.headers());
            accept_ranges = header_accepts_bytes(resp.headers());
        }

        if total_bytes.is_some() && accept_ranges {
            return Ok(ProbeInfo {
                total_bytes,
                accept_ranges,
            });
        }

        // Fallback GET Range: bytes=0-0 probe.
        let mut range_headers = headers.clone();
        range_headers.insert(RANGE, HeaderValue::from_static("bytes=0-0"));

        let get_fut = self
            .transport
            .bulk_client()
            .get(url)
            .headers(range_headers)
            .send();
        let get_res = tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("download canceled".into())),
            res = tokio::time::timeout(self.config.read_timeout, get_fut) => res,
        };

        if let Ok(Ok(resp)) = get_res {
            if resp.status() == StatusCode::PARTIAL_CONTENT {
                if let Some(total) = resp
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range_total)
                {
                    return Ok(ProbeInfo {
                        total_bytes: Some(total),
                        accept_ranges: true,
                    });
                }
            } else if resp.status().is_success() && total_bytes.is_none() {
                total_bytes = parse_content_length(resp.headers());
            }
        }

        Ok(ProbeInfo {
            total_bytes,
            accept_ranges,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_segmented(
        &self,
        url: &str,
        part_path: &Path,
        headers: &HeaderMap,
        total_bytes: u64,
        segments: usize,
        compute_crc32: bool,
        cancel: CancelToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<(u64, Option<u32>), AppError> {
        let writer = CoalescedDiskWriter::create(part_path, Some(total_bytes), compute_crc32).await?;
        let writer_handle = writer.handle();

        let ranges = partition_ranges(total_bytes, segments);
        let downloaded = Arc::new(AtomicU64::new(0));
        let progress_task = on_progress.map(|cb| {
            let counter = Arc::clone(&downloaded);
            let interval = self.config.progress_interval.max(Duration::from_millis(10));
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(interval);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut estimator = SpeedEstimator::new();
                loop {
                    ticker.tick().await;
                    let cur_bytes = counter.load(Ordering::Relaxed);
                    let speed_bps = estimator.record(cur_bytes);
                    cb(DownloadProgress {
                        downloaded_bytes: cur_bytes,
                        total_bytes: Some(total_bytes),
                        speed_bps,
                    });
                }
            })
        });

        let mut join_set = JoinSet::new();
        for (start, end) in ranges {
            let transport = self.transport.clone();
            let url = url.to_owned();
            let handle = writer_handle.clone();
            let headers = headers.clone();
            let cancel = cancel.clone();
            let counter = Arc::clone(&downloaded);
            let max_retries = self.config.max_retries;
            let read_timeout = self.config.read_timeout;

            join_set.spawn(async move {
                download_segment(
                    transport,
                    url,
                    handle,
                    headers,
                    start,
                    end,
                    max_retries,
                    read_timeout,
                    cancel,
                    counter,
                )
                .await
            });
        }

        let mut first_err: Option<AppError> = None;
        while let Some(res) = join_set.join_next().await {
            match res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    first_err = Some(err);
                    break;
                }
                Err(join_err) => {
                    first_err = Some(AppError::Download(format!(
                        "segment task failed: {join_err}"
                    )));
                    break;
                }
            }
        }

        drop(writer_handle);
        if let Some(err) = first_err {
            join_set.abort_all();
            while join_set.join_next().await.is_some() {}
            if let Some(task) = progress_task {
                task.abort();
                let _ = task.await;
            }
            writer.abort().await;
            return Err(err);
        }

        if let Some(task) = progress_task {
            task.abort();
            let _ = task.await;
        }

        let final_bytes = downloaded.load(Ordering::Relaxed);
        if final_bytes != total_bytes {
            writer.abort().await;
            return Err(AppError::Download(format!(
                "segmented download byte mismatch: expected {total_bytes}, got {final_bytes}"
            )));
        }

        let crc32 = writer.finish(final_bytes).await?;
        Ok((final_bytes, crc32))
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_single_stream(
        &self,
        url: &str,
        part_path: &Path,
        headers: &HeaderMap,
        expected_total: Option<u64>,
        compute_crc32: bool,
        cancel: CancelToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<(u64, Option<u32>), AppError> {
        let mut last_err = String::new();
        let mut use_retry_client = false;
        let mut pending_retry_after: Option<Duration> = None;
        let host = safe_url_host(url);
        let interval = self.config.progress_interval.max(Duration::from_millis(10));

        for attempt in 0..=self.config.max_retries {
            if cancel.is_canceled() {
                return Err(AppError::Canceled("download canceled".into()));
            }
            if attempt > 0 {
                sleep_retry_backoff(attempt, pending_retry_after.take(), &cancel).await?;
            }

            let active_client = if use_retry_client {
                self.transport.retry_client()
            } else {
                self.transport.bulk_client()
            };

            match self
                .single_stream_attempt(
                    active_client,
                    url,
                    part_path,
                    headers,
                    expected_total,
                    compute_crc32,
                    &cancel,
                    &on_progress,
                    interval,
                )
                .await
            {
                Ok(pair) => return Ok(pair),
                Err(AttemptError::Fatal(err)) => return Err(err),
                Err(AttemptError::Retryable {
                    msg,
                    use_retry_client: fallback,
                    retry_after,
                }) => {
                    if fallback {
                        use_retry_client = true;
                    }
                    pending_retry_after = retry_after;
                    tracing::warn!(
                        host,
                        attempt = attempt + 1,
                        retry_client = use_retry_client,
                        "HTTP single-stream download failed: {msg}; retrying"
                    );
                    last_err = msg;
                }
            }
        }

        Err(AppError::Download(format!(
            "download failed after {} attempts: {last_err}",
            self.config.max_retries + 1
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn single_stream_attempt(
        &self,
        client: &reqwest::Client,
        url: &str,
        part_path: &Path,
        headers: &HeaderMap,
        expected_total: Option<u64>,
        compute_crc32: bool,
        cancel: &CancelToken,
        on_progress: &Option<ProgressCallback>,
        interval: Duration,
    ) -> Result<(u64, Option<u32>), AttemptError> {
        let send_fut = client.get(url).headers(headers.clone()).send();
        let resp = match tokio::select! {
            _ = cancel.cancelled() => return Err(AttemptError::Fatal(AppError::Canceled("download canceled".into()))),
            res = tokio::time::timeout(self.config.read_timeout, send_fut) => res,
        } {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                return Err(AttemptError::Retryable {
                    msg: format!("request error: {err}"),
                    use_retry_client: true,
                    retry_after: None,
                });
            }
            Err(_) => {
                return Err(AttemptError::Retryable {
                    msg: "request timed out".into(),
                    use_retry_client: true,
                    retry_after: None,
                });
            }
        };

        let status = resp.status();
        if is_retryable_status(status) {
            let retry_after = parse_retry_after(resp.headers());
            return Err(AttemptError::Retryable {
                msg: format!("HTTP {status}"),
                use_retry_client: false,
                retry_after,
            });
        }
        if !status.is_success() {
            return Err(AttemptError::Fatal(AppError::Download(format!(
                "unexpected HTTP status {status}"
            ))));
        }

        let total_bytes = parse_content_length(resp.headers()).or(expected_total);
        let writer = CoalescedDiskWriter::create(part_path, total_bytes, compute_crc32)
            .await
            .map_err(AttemptError::Fatal)?;
        let handle = writer.handle();
        let mut buf = handle.pool().acquire(WRITE_COALESCE_SIZE).await;
        let mut buf_offset = 0u64;

        let mut resp = resp;
        let mut downloaded = 0u64;
        let mut estimator = SpeedEstimator::new();
        let mut last_emit = std::time::Instant::now();

        loop {
            let chunk_res = tokio::select! {
                _ = cancel.cancelled() => {
                    handle.pool().release(buf);
                    drop(handle);
                    writer.abort().await;
                    return Err(AttemptError::Fatal(AppError::Canceled("download canceled".into())));
                }
                res = tokio::time::timeout(self.config.read_timeout, resp.chunk()) => res,
            };

            let maybe_chunk = match chunk_res {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(err)) => {
                    handle.pool().release(buf);
                    drop(handle);
                    writer.abort().await;
                    return Err(AttemptError::Retryable {
                        msg: format!("stream read error: {err}"),
                        use_retry_client: true,
                        retry_after: None,
                    });
                }
                Err(_) => {
                    handle.pool().release(buf);
                    drop(handle);
                    writer.abort().await;
                    return Err(AttemptError::Retryable {
                        msg: "stream read timed out".into(),
                        use_retry_client: true,
                        retry_after: None,
                    });
                }
            };

            let Some(chunk) = maybe_chunk else {
                break;
            };

            let mut slice = &chunk[..];
            while !slice.is_empty() {
                let space = WRITE_COALESCE_SIZE.saturating_sub(buf.len());
                let take = space.min(slice.len());
                buf.extend_from_slice(&slice[..take]);
                slice = &slice[take..];
                if buf.len() >= WRITE_COALESCE_SIZE {
                    let flush_len = buf.len() as u64;
                    if let Err(err) = handle.write_at(buf_offset, buf).await {
                        drop(handle);
                        writer.abort().await;
                        return Err(AttemptError::Fatal(err));
                    }
                    buf_offset = buf_offset.saturating_add(flush_len);
                    buf = handle.pool().acquire(WRITE_COALESCE_SIZE).await;
                }
            }
            downloaded = downloaded.saturating_add(chunk.len() as u64);

            if let Some(cb) = on_progress
                && last_emit.elapsed() >= interval
            {
                last_emit = std::time::Instant::now();
                let speed_bps = estimator.record(downloaded);
                cb(DownloadProgress {
                    downloaded_bytes: downloaded,
                    total_bytes,
                    speed_bps,
                });
            }
        }

        if !buf.is_empty() {
            if let Err(err) = handle.write_at(buf_offset, buf).await {
                drop(handle);
                writer.abort().await;
                return Err(AttemptError::Fatal(err));
            }
        } else {
            handle.pool().release(buf);
        }
        drop(handle);

        let crc32 = writer.finish(downloaded).await.map_err(AttemptError::Fatal)?;

        if let Some(expected) = total_bytes
            && downloaded != expected
        {
            return Err(AttemptError::Retryable {
                msg: format!("incomplete body: expected {expected} bytes, got {downloaded}"),
                use_retry_client: true,
                retry_after: None,
            });
        }

        Ok((downloaded, crc32))
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_segment(
    transport: TransportPool,
    url: String,
    writer: DiskWriteHandle,
    headers: HeaderMap,
    start: u64,
    end: u64,
    max_retries: usize,
    read_timeout: Duration,
    cancel: CancelToken,
    counter: Arc<AtomicU64>,
) -> Result<(), AppError> {
    let expected_len = end
        .checked_sub(start)
        .and_then(|d| d.checked_add(1))
        .ok_or_else(|| AppError::Download("invalid segment byte range".into()))?;

    let mut written_in_seg = 0u64;
    let mut last_err = String::new();
    let mut use_retry_client = false;
    let mut pending_retry_after: Option<Duration> = None;
    let host = safe_url_host(&url);

    for attempt in 0..=max_retries {
        if cancel.is_canceled() {
            return Err(AppError::Canceled("download canceled".into()));
        }
        if attempt > 0 {
            sleep_retry_backoff(attempt, pending_retry_after.take(), &cancel).await?;
        }

        let range_start = start + written_in_seg;
        let range_value = format!("bytes={range_start}-{end}");
        let Ok(range_header) = HeaderValue::from_str(&range_value) else {
            return Err(AppError::Download(
                "failed to construct Range header".into(),
            ));
        };

        let mut req_headers = headers.clone();
        req_headers.insert(RANGE, range_header);

        let active_client = if use_retry_client {
            transport.retry_client()
        } else {
            transport.bulk_client()
        };

        let send_fut = active_client.get(&url).headers(req_headers).send();
        let resp = match tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("download canceled".into())),
            res = tokio::time::timeout(read_timeout, send_fut) => res,
        } {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                last_err = format!("segment request error: {err}");
                use_retry_client = true;
                tracing::warn!(
                    host,
                    attempt = attempt + 1,
                    range = %range_value,
                    retry_client = use_retry_client,
                    "HTTP segment request error: {err}"
                );
                continue;
            }
            Err(_) => {
                last_err = "segment request timed out".into();
                use_retry_client = true;
                tracing::warn!(
                    host,
                    attempt = attempt + 1,
                    range = %range_value,
                    "HTTP segment request timed out; switching retries to retry HTTP/1.1 pool"
                );
                continue;
            }
        };

        let status = resp.status();
        let version = resp.version();
        if is_retryable_status(status) {
            pending_retry_after = parse_retry_after(resp.headers());
            last_err = format!("segment HTTP {status}");
            tracing::warn!(
                host,
                attempt = attempt + 1,
                ?version,
                %status,
                range = %range_value,
                "HTTP segment returned retryable status"
            );
            continue;
        }
        if status != StatusCode::PARTIAL_CONTENT {
            return Err(AppError::Download(format!(
                "expected HTTP 206 for range request, got {status}"
            )));
        }

        let mut resp = resp;
        let mut should_retry = false;
        let mut buf = writer.pool().acquire(WRITE_COALESCE_SIZE).await;
        let mut buf_offset = start + written_in_seg;

        loop {
            let chunk_res = tokio::select! {
                _ = cancel.cancelled() => {
                    writer.pool().release(buf);
                    return Err(AppError::Canceled("download canceled".into()));
                }
                res = tokio::time::timeout(read_timeout, resp.chunk()) => res,
            };

            let maybe_chunk = match chunk_res {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(err)) => {
                    last_err = format!("segment read error: {err}");
                    should_retry = true;
                    break;
                }
                Err(_) => {
                    last_err = "segment read timed out".into();
                    should_retry = true;
                    break;
                }
            };

            let Some(chunk) = maybe_chunk else {
                break;
            };

            let chunk_len = chunk.len() as u64;
            let new_written = written_in_seg.saturating_add(chunk_len);
            if new_written > expected_len {
                writer.pool().release(buf);
                return Err(AppError::Download(format!(
                    "segment overflow: expected {expected_len} bytes, received at least {new_written}"
                )));
            }

            let mut slice = &chunk[..];
            while !slice.is_empty() {
                let space = WRITE_COALESCE_SIZE.saturating_sub(buf.len());
                let take = space.min(slice.len());
                buf.extend_from_slice(&slice[..take]);
                slice = &slice[take..];
                if buf.len() >= WRITE_COALESCE_SIZE {
                    let flush_len = buf.len() as u64;
                    writer.write_at(buf_offset, buf).await?;
                    buf_offset = buf_offset.saturating_add(flush_len);
                    buf = writer.pool().acquire(WRITE_COALESCE_SIZE).await;
                }
            }

            written_in_seg = new_written;
            counter.fetch_add(chunk_len, Ordering::Relaxed);
        }

        if !buf.is_empty() {
            writer.write_at(buf_offset, buf).await?;
        } else {
            writer.pool().release(buf);
        }

        if written_in_seg == expected_len {
            return Ok(());
        }

        use_retry_client = true;
        if !should_retry {
            last_err =
                format!("segment truncated: expected {expected_len} bytes, got {written_in_seg}");
        }
        tracing::warn!(
            host,
            attempt = attempt + 1,
            ?version,
            received_bytes = written_in_seg,
            expected_bytes = expected_len,
            "{last_err}; resuming with retry HTTP/1.1 pool"
        );
    }

    Err(AppError::Download(format!(
        "segment {start}-{end} failed after {} attempts: {last_err}",
        max_retries + 1
    )))
}

fn validate_url(url: &str) -> Result<(), AppError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest(
            "download URL must not be empty".into(),
        ));
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(AppError::BadRequest(
            "download URL must use http:// or https://".into(),
        ));
    }
    Ok(())
}

fn build_headers(raw: &HashMap<String, String>) -> Result<HeaderMap, AppError> {
    let mut map = HeaderMap::new();
    for (k, v) in raw {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|err| AppError::BadRequest(format!("invalid header name '{k}': {err}")))?;
        let value = HeaderValue::from_str(v).map_err(|err| {
            AppError::BadRequest(format!("invalid header value for '{k}': {err}"))
        })?;
        map.insert(name, value);
    }
    if !map.contains_key(USER_AGENT) {
        map.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
    }
    Ok(map)
}

fn make_part_path(dest_path: &Path) -> PathBuf {
    let mut os: OsString = dest_path.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

async fn remove_file_if_exists(path: &Path) {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }
}

async fn finalize_part_file(part_path: &Path, dest_path: &Path) -> Result<(), AppError> {
    match tokio::fs::remove_file(dest_path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(AppError::Download(format!(
                "failed to remove existing destination file: {err}"
            )));
        }
    }

    tokio::fs::rename(part_path, dest_path)
        .await
        .map_err(|err| AppError::Download(format!("failed to finalize downloaded file: {err}")))
}

fn parse_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn header_accepts_bytes(headers: &HeaderMap) -> bool {
    headers
        .get_all(ACCEPT_RANGES)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|s| s.to_ascii_lowercase().contains("bytes"))
}

fn parse_content_range_total(header_value: &str) -> Option<u64> {
    // Expected format: "bytes 0-0/<total>"
    let trimmed = header_value.trim();
    let (_, total_part) = trimmed.split_once('/')?;
    let total_str = total_part.trim();
    if total_str == "*" || total_str.is_empty() {
        return None;
    }
    total_str.parse::<u64>().ok()
}

fn partition_ranges(total: u64, segments: usize) -> Vec<(u64, u64)> {
    let segs = segments as u64;
    let base = total / segs;
    let rem = total % segs;
    let mut ranges = Vec::with_capacity(segments);
    let mut offset = 0u64;
    for i in 0..segs {
        let len = base + u64::from(i < rem);
        if len == 0 {
            continue;
        }
        let end = offset + len - 1;
        ranges.push((offset, end));
        offset = end + 1;
    }
    ranges
}

fn is_retryable_status(status: StatusCode) -> bool {
    status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}
