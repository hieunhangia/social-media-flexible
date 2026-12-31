use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use reqwest::header::{
    ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, ETAG, HeaderMap, HeaderName, HeaderValue,
    IF_RANGE, LAST_MODIFIED, RANGE, USER_AGENT,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;

use crate::core::cancel::{CancelHandle, CancelToken, cancel_pair};
use crate::core::error::AppError;
use crate::downloaders::checkpoint::{
    DownloadCheckpoint, load_checkpoint, remove_checkpoint_if_exists, save_checkpoint_atomic,
};
use crate::downloaders::disk::{CoalescedDiskWriter, DiskWriteHandle, WRITE_COALESCE_SIZE};
use crate::downloaders::speed::SpeedEstimator;
use crate::downloaders::transport::{
    TransportConfig, TransportPool, parse_retry_after, sleep_retry_backoff,
};
use crate::downloaders::{DEFAULT_USER_AGENT, safe_url_host};

const INITIAL_PROBE_CAP: u64 = 512 * 1024;
const COLD_START_MAX_BLOCK: u64 = 2 * 1024 * 1024;
const H2_SMALL_FILE_THRESHOLD: u64 = 16 * 1024 * 1024;
const MAX_DOWNLOAD_MIRRORS: usize = 2;
const MIN_SPLIT_CAP: u64 = 256 * 1024;
const ALIGN_BOUNDARY: u64 = 64 * 1024;
const CHECKPOINT_SAVE_INTERVAL: Duration = Duration::from_secs(2);
const WATCHDOG_TICK: Duration = Duration::from_millis(200);
const SLOW_SOCKET_MIN_AGE: Duration = Duration::from_secs(6);
const SLOW_SOCKET_ABS_BPS: u64 = 64 * 1024;
const AIMD_EVAL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
}

pub type ProgressCallback = Arc<dyn Fn(DownloadProgress) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct DownloadConfig {
    pub initial_connections: usize,
    pub max_connections: usize,
    pub min_segment_size: u64,
    pub max_block_size: u64,
    pub max_retries: usize,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub stall_timeout: Duration,
    pub progress_interval: Duration,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            initial_connections: 6,
            max_connections: 16,
            min_segment_size: 256 * 1024,
            max_block_size: 8 * 1024 * 1024,
            max_retries: 4,
            connect_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(30),
            stall_timeout: Duration::from_secs(8),
            progress_interval: Duration::from_millis(200),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadMirror {
    pub url: String,
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub url: String,
    pub dest_path: PathBuf,
    pub headers: HashMap<String, String>,
    pub compute_crc32: bool,
    pub resume: bool,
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
    global_permits: Option<Arc<Semaphore>>,
}

#[derive(Debug)]
struct InitialProbeOutcome {
    resp: reqwest::Response,
    status: StatusCode,
    total_bytes: Option<u64>,
    range_start: u64,
    range_end: Option<u64>,
    accept_ranges: bool,
    etag: Option<String>,
    last_modified: Option<String>,
}

impl SegmentedDownloader {
    pub fn new(config: DownloadConfig) -> Result<Self, AppError> {
        Self::new_with_proxy(config, None)
    }

    pub fn new_with_proxy(
        config: DownloadConfig,
        proxy: Option<String>,
    ) -> Result<Self, AppError> {
        let transport = TransportPool::new(TransportConfig {
            connect_timeout: config.connect_timeout,
            read_timeout: config.read_timeout,
            bulk_pool_max_idle: config.max_connections.max(16).saturating_mul(2),
            proxy,
        })?;
        Ok(Self {
            transport,
            config,
            global_permits: None,
        })
    }

    pub fn with_transport(config: DownloadConfig, transport: TransportPool) -> Self {
        Self {
            transport,
            config,
            global_permits: None,
        }
    }

    pub fn with_global_permits(mut self, permits: Arc<Semaphore>) -> Self {
        self.global_permits = Some(permits);
        self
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
        self.download_with_mirrors(req, Vec::new(), cancel, on_progress)
            .await
    }

    pub async fn download_with_mirrors(
        &self,
        req: DownloadRequest,
        mirrors: Vec<DownloadMirror>,
        cancel: CancelToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<DownloadResult, AppError> {
        validate_url(&req.url)?;
        if cancel.is_canceled() {
            return Err(AppError::Canceled("download canceled before start".into()));
        }

        let headers = build_headers(&req.headers)?;
        let mut prepared_mirrors: Vec<(String, HeaderMap)> = Vec::new();
        for mirror in mirrors {
            if prepared_mirrors.len() >= MAX_DOWNLOAD_MIRRORS {
                break;
            }
            if mirror.url == req.url
                || prepared_mirrors.iter().any(|(u, _)| u == &mirror.url)
            {
                continue;
            }
            if let Err(err) = validate_url(&mirror.url) {
                tracing::debug!(%err, url = %mirror.url, "Skipping invalid download mirror URL");
                continue;
            }
            match build_headers(&mirror.headers) {
                Ok(h) => prepared_mirrors.push((mirror.url, h)),
                Err(err) => {
                    tracing::debug!(%err, host = safe_url_host(&mirror.url), "Skipping download mirror with invalid headers");
                }
            }
        }

        if let Some(parent) = req.dest_path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent).await.map_err(|err| {
                AppError::Download(format!("failed to create destination directory: {err}"))
            })?;
        }

        let part_path = make_part_path(&req.dest_path);
        if !req.resume {
            remove_file_if_exists(&part_path).await;
            remove_checkpoint_if_exists(&part_path).await;
        }

        let result = self
            .download_inner(
                &req.url,
                &part_path,
                headers,
                prepared_mirrors,
                req.compute_crc32,
                req.resume,
                cancel.clone(),
                on_progress.clone(),
            )
            .await;

        let (bytes_written, segments_used, crc32) = match result {
            Ok(vals) => vals,
            Err(err) => {
                // Keep `.part` + `.meta` ONLY on non-canceled retryable failure when resume is enabled.
                if !req.resume || matches!(err, AppError::Canceled(_)) || is_non_resumable(&err) {
                    remove_file_if_exists(&part_path).await;
                    remove_checkpoint_if_exists(&part_path).await;
                }
                return Err(err);
            }
        };

        if cancel.is_canceled() {
            remove_file_if_exists(&part_path).await;
            remove_checkpoint_if_exists(&part_path).await;
            return Err(AppError::Canceled(
                "download canceled before finalize".into(),
            ));
        }

        if let Err(err) = finalize_part_file(&part_path, &req.dest_path).await {
            remove_file_if_exists(&part_path).await;
            remove_checkpoint_if_exists(&part_path).await;
            return Err(err);
        }
        remove_checkpoint_if_exists(&part_path).await;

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

    #[allow(clippy::too_many_arguments)]
    async fn download_inner(
        &self,
        url: &str,
        part_path: &Path,
        headers: HeaderMap,
        mirrors: Vec<(String, HeaderMap)>,
        compute_crc32: bool,
        resume: bool,
        cancel: CancelToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<(u64, usize, Option<u32>), AppError> {
        let initial_block_len = self.config.min_segment_size.clamp(1024, INITIAL_PROBE_CAP);

        // Attempt checkpoint resume before issuing a fresh probe.
        let existing_cp = if resume && part_path.exists() {
            load_checkpoint(part_path).await
        } else {
            None
        };

        if let Some(cp) = existing_cp
            && cp.total_bytes > 0
            && cp.matches_remote(url, cp.total_bytes, cp.etag.as_deref(), cp.last_modified.as_deref())
        {
            let missing = cp.missing_ranges();
            if missing.is_empty() {
                if let Ok(meta) = tokio::fs::metadata(part_path).await
                    && meta.len() == cp.total_bytes
                {
                    return Ok((cp.total_bytes, 1, None));
                }
            } else {
                let (first_s, first_e) = missing[0];
                let probe_end = first_e.min(first_s.saturating_add(initial_block_len - 1));
                let mut resume_headers = headers.clone();
                if let Some(if_range) = cp.if_range_value()
                    && let Ok(val) = HeaderValue::from_str(if_range)
                {
                    resume_headers.insert(IF_RANGE, val);
                }

                let probe = self
                    .probe_and_open(url, &resume_headers, first_s, probe_end, &cancel)
                    .await?;

                if probe.status == StatusCode::PARTIAL_CONTENT
                    && let Some(remote_total) = probe.total_bytes
                    && cp.matches_remote(
                        url,
                        remote_total,
                        probe.etag.as_deref(),
                        probe.last_modified.as_deref(),
                    )
                    && tokio::fs::metadata(part_path)
                        .await
                        .is_ok_and(|m| m.len() == remote_total)
                {
                    return self
                        .run_dynamic_segmented(
                            url,
                            part_path,
                            &headers,
                            probe,
                            Some(cp),
                            false, // pre-existing bytes on disk -> skip inline CRC32
                            true,
                            cancel,
                            on_progress,
                        )
                        .await;
                }

                // Remote changed or returned 200 OK; discard stale checkpoint and stream fresh.
                remove_checkpoint_if_exists(part_path).await;
                if probe.status.is_success() && probe.range_start == 0 {
                    return self
                        .handle_initial_probe_response(
                            url,
                            part_path,
                            &headers,
                            probe,
                            compute_crc32,
                            resume,
                            cancel,
                            on_progress,
                        )
                        .await;
                }
            }
        }

        // Fresh 0-RTT Probe-and-Stream: race identical CDN mirrors when available.
        let (winning_url, winning_headers, probe) = if mirrors.is_empty() {
            let probe = self
                .probe_and_open(url, &headers, 0, initial_block_len - 1, &cancel)
                .await?;
            (url.to_owned(), headers, probe)
        } else {
            let mut candidates = Vec::with_capacity(1 + mirrors.len());
            candidates.push((url.to_owned(), headers));
            candidates.extend(mirrors);
            self.probe_and_open_racing(candidates, 0, initial_block_len - 1, &cancel)
                .await?
        };

        self.handle_initial_probe_response(
            &winning_url,
            part_path,
            &winning_headers,
            probe,
            compute_crc32,
            resume,
            cancel,
            on_progress,
        )
        .await
    }

    async fn probe_and_open_racing(
        &self,
        candidates: Vec<(String, HeaderMap)>,
        start: u64,
        end: u64,
        cancel: &CancelToken,
    ) -> Result<(String, HeaderMap, InitialProbeOutcome), AppError> {
        let primary_host = safe_url_host(&candidates[0].0).to_owned();
        let (race_cancel_handle, race_cancel_token) = cancel_pair();
        let mut join_set: JoinSet<(usize, Result<InitialProbeOutcome, AppError>)> = JoinSet::new();

        for (idx, (cand_url, cand_headers)) in candidates.iter().enumerate() {
            let this = self.clone();
            let u = cand_url.clone();
            let h = cand_headers.clone();
            let tok = race_cancel_token.clone();
            join_set.spawn(async move {
                let res = this.probe_and_open(&u, &h, start, end, &tok).await;
                (idx, res)
            });
        }

        let mut primary_err: Option<AppError> = None;
        let mut fallback_err: Option<AppError> = None;

        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    race_cancel_handle.cancel();
                    join_set.abort_all();
                    while join_set.join_next().await.is_some() {}
                    return Err(AppError::Canceled("download canceled".into()));
                }
                joined = join_set.join_next() => {
                    let Some(joined) = joined else {
                        break;
                    };
                    match joined {
                        Ok((idx, Ok(outcome))) => {
                            race_cancel_handle.cancel();
                            join_set.abort_all();
                            let (win_url, win_headers) = candidates[idx].clone();
                            if idx > 0 {
                                tracing::info!(
                                    primary_host = %primary_host,
                                    winning_host = safe_url_host(&win_url),
                                    "CDN mirror beat primary in 0-RTT probe race"
                                );
                            }
                            return Ok((win_url, win_headers, outcome));
                        }
                        Ok((idx, Err(err))) => {
                            if idx == 0 {
                                primary_err = Some(err);
                            } else if fallback_err.is_none() {
                                fallback_err = Some(err);
                            }
                        }
                        Err(join_err) => {
                            if fallback_err.is_none() {
                                fallback_err = Some(AppError::Download(format!(
                                    "mirror probe task failed: {join_err}"
                                )));
                            }
                        }
                    }
                }
            }
        }

        Err(primary_err
            .or(fallback_err)
            .unwrap_or_else(|| AppError::Download("all download mirrors failed".into())))
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_initial_probe_response(
        &self,
        url: &str,
        part_path: &Path,
        headers: &HeaderMap,
        probe: InitialProbeOutcome,
        compute_crc32: bool,
        resume: bool,
        cancel: CancelToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<(u64, usize, Option<u32>), AppError> {
        let max_conns = self.config.max_connections.max(1);
        if probe.status == StatusCode::PARTIAL_CONTENT
            && let Some(total_bytes) = probe.total_bytes
        {
            let first_end = probe.range_end.unwrap_or(total_bytes.saturating_sub(1));
            let single_shot = first_end.saturating_add(1) >= total_bytes
                || total_bytes < self.config.min_segment_size.saturating_mul(2)
                || max_conns <= 1;

            if single_shot {
                return self
                    .stream_open_single(
                        url,
                        part_path,
                        headers,
                        probe,
                        compute_crc32,
                        cancel,
                        on_progress,
                    )
                    .await;
            }

            return self
                .run_dynamic_segmented(
                    url,
                    part_path,
                    headers,
                    probe,
                    None,
                    compute_crc32,
                    resume,
                    cancel,
                    on_progress,
                )
                .await;
        }

        // Server responded 200 OK (ignored Range or didn't advertise total). Stream it directly!
        self.stream_open_single(
            url,
            part_path,
            headers,
            probe,
            compute_crc32,
            cancel,
            on_progress,
        )
        .await
    }

    async fn probe_and_open(
        &self,
        url: &str,
        headers: &HeaderMap,
        start: u64,
        end: u64,
        cancel: &CancelToken,
    ) -> Result<InitialProbeOutcome, AppError> {
        let host = safe_url_host(url);
        let is_https = url.starts_with("https://");
        let mut use_retry = false;
        let mut send_range = true;
        let mut pending_retry_after: Option<Duration> = None;
        let mut last_err = String::new();

        for attempt in 0..=self.config.max_retries {
            if cancel.is_canceled() {
                return Err(AppError::Canceled("download canceled".into()));
            }
            if attempt > 0 {
                sleep_retry_backoff(attempt, pending_retry_after.take(), cancel).await?;
            }

            let mut req_headers = headers.clone();
            if send_range {
                let rv = format!("bytes={start}-{end}");
                if let Ok(val) = HeaderValue::from_str(&rv) {
                    req_headers.insert(RANGE, val);
                }
            }

            let client = if use_retry {
                self.transport.retry_client()
            } else if is_https {
                self.transport.manifest_client_for(host, 0)
            } else {
                self.transport.bulk_client()
            };

            let send_fut = client.get(url).headers(req_headers).send();
            let resp = match tokio::select! {
                _ = cancel.cancelled() => return Err(AppError::Canceled("download canceled".into())),
                res = tokio::time::timeout(self.config.read_timeout, send_fut) => res,
            } {
                Ok(Ok(resp)) => {
                    if !use_retry && is_https {
                        self.transport.record_h2_success(host);
                    }
                    resp
                }
                Ok(Err(err)) => {
                    if !use_retry && is_https {
                        self.transport.record_h2_failure(host);
                    }
                    last_err = format!("request error: {err}");
                    use_retry = true;
                    tracing::warn!(host, attempt = attempt + 1, "HTTP probe error: {err}");
                    continue;
                }
                Err(_) => {
                    if !use_retry && is_https {
                        self.transport.record_h2_failure(host);
                    }
                    last_err = "request timed out".into();
                    use_retry = true;
                    tracing::warn!(host, attempt = attempt + 1, "HTTP probe timed out");
                    continue;
                }
            };

            let status = resp.status();
            self.transport.observe_alt_svc(host, resp.headers());
            // Handle 0-byte files or Range-intolerant origins with a single plain GET fallback.
            if status == StatusCode::RANGE_NOT_SATISFIABLE && send_range && start == 0 {
                send_range = false;
                continue;
            }
            if is_retryable_status(status) {
                pending_retry_after = parse_retry_after(resp.headers());
                last_err = format!("HTTP {status}");
                tracing::warn!(host, attempt = attempt + 1, %status, "HTTP probe retryable status");
                continue;
            }
            if !status.is_success() {
                return Err(AppError::Download(format!(
                    "unexpected HTTP status {status}"
                )));
            }

            let accept_ranges = header_accepts_bytes(resp.headers());
            let etag = header_string(resp.headers(), ETAG);
            let last_modified = header_string(resp.headers(), LAST_MODIFIED);

            if status == StatusCode::PARTIAL_CONTENT {
                let parsed_cr = resp
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range);
                let (range_start, range_end, total_bytes) = match parsed_cr {
                    Some((rs, re, tot)) => (rs, Some(re), tot),
                    None if send_range && start == 0 => {
                        // Buggy origin returned 206 without Content-Range; re-fetch as plain GET
                        // so we never mistake a single block's Content-Length for total file size.
                        send_range = false;
                        continue;
                    }
                    None => (start, None, None),
                };
                return Ok(InitialProbeOutcome {
                    resp,
                    status,
                    total_bytes,
                    range_start,
                    range_end,
                    accept_ranges: true,
                    etag,
                    last_modified,
                });
            }

            let total_bytes = parse_content_length(resp.headers());
            return Ok(InitialProbeOutcome {
                resp,
                status,
                total_bytes,
                range_start: 0,
                range_end: total_bytes.and_then(|t| t.checked_sub(1)),
                accept_ranges,
                etag,
                last_modified,
            });
        }

        Err(AppError::Download(format!(
            "download failed after {} attempts: {last_err}",
            self.config.max_retries + 1
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_open_single(
        &self,
        url: &str,
        part_path: &Path,
        headers: &HeaderMap,
        probe: InitialProbeOutcome,
        compute_crc32: bool,
        cancel: CancelToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<(u64, usize, Option<u32>), AppError> {
        let total_bytes = probe.total_bytes;
        let can_range_resume = probe.accept_ranges || probe.etag.is_some();
        let if_range_val = probe
            .etag
            .as_deref()
            .filter(|s| !s.starts_with("W/"))
            .or(probe.last_modified.as_deref())
            .map(str::to_owned);

        let writer = CoalescedDiskWriter::create(part_path, total_bytes, compute_crc32).await?;
        let handle = writer.handle();
        let mut downloaded = 0u64;
        let mut max_written = 0u64;
        let mut current_resp = Some(probe.resp);
        let mut expected_seg_end = if probe.status == StatusCode::PARTIAL_CONTENT {
            probe.range_end
        } else {
            total_bytes.and_then(|t| t.checked_sub(1))
        };
        let mut estimator = SpeedEstimator::new();
        let mut last_emit = Instant::now();
        let interval = self.config.progress_interval.max(Duration::from_millis(10));
        let mut last_err = String::new();
        let mut pending_retry_after: Option<Duration> = None;
        let mut retries = 0usize;

        loop {
            if cancel.is_canceled() {
                drop(handle);
                writer.abort().await;
                return Err(AppError::Canceled("download canceled".into()));
            }

            let resp = match current_resp.take() {
                Some(r) => r,
                None => {
                    if retries >= self.config.max_retries {
                        break;
                    }
                    retries += 1;
                    sleep_retry_backoff(retries, pending_retry_after.take(), &cancel).await?;
                    let mut req_headers = headers.clone();
                    if downloaded > 0 && can_range_resume {
                        let rv = match total_bytes {
                            Some(tot) if tot > downloaded => {
                                format!("bytes={downloaded}-{}", tot - 1)
                            }
                            _ => format!("bytes={downloaded}-"),
                        };
                        if let Ok(val) = HeaderValue::from_str(&rv) {
                            req_headers.insert(RANGE, val);
                        }
                        if let Some(ref ir) = if_range_val
                            && let Ok(val) = HeaderValue::from_str(ir)
                        {
                            req_headers.insert(IF_RANGE, val);
                        }
                    } else if downloaded > 0 {
                        // Server cannot resume via Range; restart stream from byte 0 cleanly.
                        downloaded = 0;
                    }

                    let send_fut = self
                        .transport
                        .retry_client()
                        .get(url)
                        .headers(req_headers)
                        .send();
                    let resp = match tokio::select! {
                        _ = cancel.cancelled() => {
                            drop(handle);
                            writer.abort().await;
                            return Err(AppError::Canceled("download canceled".into()));
                        }
                        res = tokio::time::timeout(self.config.read_timeout, send_fut) => res,
                    } {
                        Ok(Ok(r)) => r,
                        Ok(Err(err)) => {
                            last_err = format!("stream retry error: {err}");
                            continue;
                        }
                        Err(_) => {
                            last_err = "stream retry timed out".into();
                            continue;
                        }
                    };

                    let status = resp.status();
                    if is_retryable_status(status) {
                        pending_retry_after = parse_retry_after(resp.headers());
                        last_err = format!("HTTP {status}");
                        continue;
                    }
                    if !status.is_success() {
                        drop(handle);
                        writer.abort().await;
                        return Err(AppError::Download(format!(
                            "unexpected HTTP status {status}"
                        )));
                    }
                    if status == StatusCode::OK && downloaded > 0 {
                        // Server ignored Range/If-Range and sent full body from byte 0.
                        downloaded = 0;
                    }
                    expected_seg_end = total_bytes.and_then(|t| t.checked_sub(1));
                    resp
                }
            };

            let mut resp = resp;
            let mut buf = handle.pool().acquire(WRITE_COALESCE_SIZE).await;
            let mut buf_offset = downloaded;
            let mut stream_err: Option<String> = None;

            loop {
                let chunk_res = tokio::select! {
                    _ = cancel.cancelled() => {
                        handle.pool().release(buf);
                        drop(handle);
                        writer.abort().await;
                        return Err(AppError::Canceled("download canceled".into()));
                    }
                    res = tokio::time::timeout(self.config.read_timeout, resp.chunk()) => res,
                };

                let maybe_chunk = match chunk_res {
                    Ok(Ok(c)) => c,
                    Ok(Err(err)) => {
                        stream_err = Some(format!("stream read error: {err}"));
                        break;
                    }
                    Err(_) => {
                        stream_err = Some("stream read timed out".into());
                        break;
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
                            return Err(err);
                        }
                        buf_offset = buf_offset.saturating_add(flush_len);
                        max_written = max_written.max(buf_offset);
                        buf = handle.pool().acquire(WRITE_COALESCE_SIZE).await;
                    }
                }
                downloaded = downloaded.saturating_add(chunk.len() as u64);

                if let Some(ref cb) = on_progress
                    && last_emit.elapsed() >= interval
                {
                    last_emit = Instant::now();
                    let speed_bps = estimator.record(downloaded);
                    cb(DownloadProgress {
                        downloaded_bytes: downloaded,
                        total_bytes,
                        speed_bps,
                    });
                }
            }

            if !buf.is_empty() {
                let flush_end = buf_offset.saturating_add(buf.len() as u64);
                if let Err(err) = handle.write_at(buf_offset, buf).await {
                    drop(handle);
                    writer.abort().await;
                    return Err(err);
                }
                max_written = max_written.max(flush_end);
            } else {
                handle.pool().release(buf);
            }

            if let Some(err_msg) = stream_err {
                last_err = err_msg;
                continue;
            }

            // If initial 206 was only the first block of a small file, continue fetching the rest.
            if let Some(expected_total) = total_bytes {
                if downloaded == expected_total {
                    drop(handle);
                    let crc32 = writer.finish(downloaded).await?;
                    truncate_if_shrunk(part_path, max_written, downloaded).await?;
                    return Ok((downloaded, 1, crc32));
                }
                if downloaded < expected_total {
                    if let Some(seg_end) = expected_seg_end
                        && seg_end.saturating_add(1) < expected_total
                        && downloaded == seg_end.saturating_add(1)
                    {
                        // Cleanly finished initial block; fetch remaining without consuming retry budget.
                        let mut req_headers = headers.clone();
                        let rv = format!("bytes={downloaded}-{}", expected_total - 1);
                        if let Ok(val) = HeaderValue::from_str(&rv) {
                            req_headers.insert(RANGE, val);
                        }
                        let send_fut = self
                            .transport
                            .bulk_client()
                            .get(url)
                            .headers(req_headers)
                            .send();
                        if let Ok(Ok(next_resp)) = tokio::select! {
                            _ = cancel.cancelled() => {
                                drop(handle);
                                writer.abort().await;
                                return Err(AppError::Canceled("download canceled".into()));
                            }
                            res = tokio::time::timeout(self.config.read_timeout, send_fut) => res,
                        } && next_resp.status() == StatusCode::PARTIAL_CONTENT
                        {
                            expected_seg_end = Some(expected_total - 1);
                            current_resp = Some(next_resp);
                            continue;
                        }
                    }
                    last_err = format!(
                        "incomplete body: expected {expected_total} bytes, got {downloaded}"
                    );
                    continue;
                }
            }

            // Unknown Content-Length completed cleanly at EOF.
            drop(handle);
            let crc32 = writer.finish(downloaded).await?;
            truncate_if_shrunk(part_path, max_written, downloaded).await?;
            return Ok((downloaded, 1, crc32));
        }

        drop(handle);
        writer.abort().await;
        Err(AppError::Download(format!(
            "download failed after {} attempts: {last_err}",
            retries + 1
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_dynamic_segmented(
        &self,
        url: &str,
        part_path: &Path,
        headers: &HeaderMap,
        probe: InitialProbeOutcome,
        resumed_cp: Option<DownloadCheckpoint>,
        compute_crc32: bool,
        save_checkpoints: bool,
        cancel: CancelToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<(u64, usize, Option<u32>), AppError> {
        let total_bytes = probe.total_bytes.expect("total_bytes checked");
        let is_resume = resumed_cp.is_some();
        let writer = if is_resume {
            CoalescedDiskWriter::open_existing(part_path, false).await?
        } else {
            CoalescedDiskWriter::create(part_path, Some(total_bytes), compute_crc32).await?
        };
        let writer_handle = writer.handle();

        let mut cp = resumed_cp.unwrap_or_else(|| {
            DownloadCheckpoint::new(url, total_bytes, probe.etag.clone(), probe.last_modified.clone())
        });
        let initial_completed = cp.completed_bytes();
        let downloaded = Arc::new(AtomicU64::new(initial_completed));
        let max_conns = self.config.max_connections.max(1);
        let init_conns = self.config.initial_connections.clamp(1, max_conns);
        let mut aimd = AimdController::new(init_conns, max_conns);
        let peak_conns = Arc::new(AtomicUsize::new(1));
        let min_seg = self.config.min_segment_size.max(1024);
        let min_split = min_seg.clamp(1024, MIN_SPLIT_CAP);
        let epoch = Instant::now();

        // Determine the first block covered by the already-open probe response.
        let probe_start = probe.range_start;
        let probe_end = probe
            .range_end
            .unwrap_or(total_bytes - 1)
            .min(total_bytes - 1);

        // Compute remaining pending intervals excluding the open probe response and completed bytes.
        let mut temp_cp = cp.clone();
        temp_cp.add_completed_range(probe_start, probe_end);
        let pending_intervals = temp_cp.missing_ranges();

        let scheduler = Arc::new(Mutex::new(SchedulerState {
            pending: VecDeque::from(pending_intervals),
            active: HashMap::new(),
            completed: cp.clone(),
            next_slot_id: 1,
            errors_in_window: 0,
            last_retry_after: None,
            has_overlap_or_hedge: false,
        }));

        let slot0_id = 0u64;
        let (slot0_cancel_handle, slot0_cancel_token) = cancel_pair();
        let slot0 = Arc::new(ActiveSlot {
            id: slot0_id,
            start: probe_start,
            cursor: AtomicU64::new(probe_start),
            end: AtomicU64::new(probe_end),
            speed_bps: AtomicU64::new(0),
            last_byte_ms: AtomicU64::new(0),
            started_ms: 0,
            is_hedge: false,
            hedged: AtomicBool::new(false),
            cancel: slot0_cancel_handle,
        });
        {
            let mut st = scheduler.lock().unwrap_or_else(|e| e.into_inner());
            st.active.insert(slot0_id, Arc::clone(&slot0));
        }

        let mut join_set: JoinSet<WorkerOutcome> = JoinSet::new();
        let use_h2_shards = total_bytes <= H2_SMALL_FILE_THRESHOLD && url.starts_with("https://");
        let mut next_shard: usize = 1;

        // Worker 0 streams the already-open probe response (0 wasted RTTs!).
        {
            let transport = self.transport.clone();
            let url = url.to_owned();
            let headers = headers.clone();
            let handle = writer_handle.clone();
            let scheduler = Arc::clone(&scheduler);
            let downloaded = Arc::clone(&downloaded);
            let cancel = cancel.clone();
            let read_timeout = self.config.read_timeout;
            let max_retries = self.config.max_retries;
            let slot = Arc::clone(&slot0);
            join_set.spawn(async move {
                run_worker_loop(
                    WorkerCtx {
                        transport,
                        url,
                        headers,
                        writer: handle,
                        scheduler,
                        downloaded,
                        cancel,
                        read_timeout,
                        max_retries,
                        epoch,
                        use_retry_client: false,
                        use_h2_shards,
                        shard_hint: 0,
                        _permit: None,
                    },
                    Some((slot, slot0_cancel_token, Some(probe.resp))),
                )
                .await
            });
        }

        let mut last_progress = Instant::now();
        let mut last_aimd = Instant::now();
        let mut last_checkpoint = Instant::now();
        let mut speed_est = SpeedEstimator::new();
        let mut retry_pause_until: Option<Instant> = None;
        let mut first_err: Option<AppError> = None;
        let mut active_workers = 1usize;
        let progress_interval = self.config.progress_interval.max(Duration::from_millis(10));
        let stall_ms = self.config.stall_timeout.as_millis() as u64;
        let mut ticker = tokio::time::interval(WATCHDOG_TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // Pre-spawn initial workers up to init_conns.
        let mut spawn_needed = init_conns.saturating_sub(active_workers);
        for i in 0..spawn_needed {
            let permit = match self.acquire_extra_permit(active_workers) {
                Some(p) => p,
                None => break,
            };
            let remaining_slots = spawn_needed - i;
            let Some(slot_spec) = claim_next_task(
                &scheduler,
                speed_est.speed_bps(),
                active_workers,
                remaining_slots,
                min_seg,
                self.config.max_block_size,
                min_split,
                epoch,
            ) else {
                break;
            };
            active_workers += 1;
            update_peak(&peak_conns, active_workers);
            let shard_hint = next_shard;
            next_shard = next_shard.wrapping_add(1);
            spawn_claimed_worker(
                &mut join_set,
                &self.transport,
                url,
                headers,
                &writer_handle,
                &scheduler,
                &downloaded,
                &cancel,
                self.config.read_timeout,
                self.config.max_retries,
                epoch,
                use_h2_shards,
                shard_hint,
                slot_spec,
                permit,
            );
        }

        loop {
            if cancel.is_canceled() {
                first_err = Some(AppError::Canceled("download canceled".into()));
                break;
            }

            if active_workers == 0 {
                let done = {
                    let st = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                    st.pending.is_empty() && st.active.is_empty()
                };
                if done {
                    break;
                }
            }

            tokio::select! {
                _ = cancel.cancelled() => {
                    first_err = Some(AppError::Canceled("download canceled".into()));
                    break;
                }
                joined = join_set.join_next(), if !join_set.is_empty() => {
                    active_workers = active_workers.saturating_sub(1);
                    match joined {
                        Some(Ok(WorkerOutcome::Done)) => {}
                        Some(Ok(WorkerOutcome::RetryableThrottle { retry_after })) => {
                            aimd.on_throttle();
                            let pause = retry_after.unwrap_or(Duration::from_millis(400));
                            retry_pause_until = Some(Instant::now() + pause);
                        }
                        Some(Ok(WorkerOutcome::Fatal(err))) => {
                            first_err = Some(err);
                            break;
                        }
                        Some(Err(join_err)) => {
                            first_err = Some(AppError::Download(format!("segment worker failed: {join_err}")));
                            break;
                        }
                        None => {}
                    }
                }
                _ = ticker.tick() => {
                    let now = Instant::now();
                    let now_ms = now.duration_since(epoch).as_millis() as u64;

                    // Slow-socket watchdog.
                    run_watchdog(&scheduler, now_ms, stall_ms);

                    // Progress reporting.
                    if let Some(ref cb) = on_progress
                        && last_progress.elapsed() >= progress_interval
                    {
                        last_progress = now;
                        let cur_bytes = downloaded.load(Ordering::Relaxed);
                        let speed_bps = speed_est.record(cur_bytes);
                        cb(DownloadProgress {
                            downloaded_bytes: cur_bytes,
                            total_bytes: Some(total_bytes),
                            speed_bps,
                        });
                    }

                    // AIMD concurrency adjustment every 1s.
                    if last_aimd.elapsed() >= AIMD_EVAL_INTERVAL {
                        last_aimd = now;
                        let cur_bytes = downloaded.load(Ordering::Relaxed);
                        let cur_bps = speed_est.record(cur_bytes);
                        let (errs, pending_ra, has_pending_work) = {
                            let mut st = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                            let e = st.errors_in_window;
                            st.errors_in_window = 0;
                            (e, st.last_retry_after.take(), !st.pending.is_empty())
                        };
                        aimd.on_interval(cur_bps, errs, has_pending_work);
                        if errs > 0
                            && let Some(ra) = pending_ra
                        {
                            retry_pause_until = Some(now + ra);
                        }
                    }

                    // Periodic atomic checkpoint save.
                    if save_checkpoints && last_checkpoint.elapsed() >= CHECKPOINT_SAVE_INTERVAL {
                        last_checkpoint = now;
                        let snapshot = {
                            let st = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                            st.completed.clone()
                        };
                        let _ = save_checkpoint_atomic(part_path, &snapshot).await;
                    }
                }
            }

            // Spawn new workers (from pending queue or ETA work-stealing / hedging) up to target_conns.
            let paused = retry_pause_until.is_some_and(|until| Instant::now() < until);
            if !paused {
                let desired = aimd.target();
                spawn_needed = desired.saturating_sub(active_workers);
                for i in 0..spawn_needed {
                    let permit = match self.acquire_extra_permit(active_workers) {
                        Some(p) => p,
                        None => break,
                    };
                    let remaining_slots = spawn_needed - i;
                    let Some(slot_spec) = claim_next_task(
                        &scheduler,
                        speed_est.speed_bps(),
                        active_workers,
                        remaining_slots,
                        min_seg,
                        self.config.max_block_size,
                        min_split,
                        epoch,
                    ) else {
                        break;
                    };
                    active_workers += 1;
                    update_peak(&peak_conns, active_workers);
                    let shard_hint = next_shard;
                    next_shard = next_shard.wrapping_add(1);
                    spawn_claimed_worker(
                        &mut join_set,
                        &self.transport,
                        url,
                        headers,
                        &writer_handle,
                        &scheduler,
                        &downloaded,
                        &cancel,
                        self.config.read_timeout,
                        self.config.max_retries,
                        epoch,
                        use_h2_shards,
                        shard_hint,
                        slot_spec,
                        permit,
                    );
                }
            }

            if active_workers == 0 {
                let done = {
                    let st = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                    st.pending.is_empty() && st.active.is_empty()
                };
                if done {
                    break;
                }
            }
        }

        // Cancel & drain all remaining workers before closing disk writer handle.
        if first_err.is_some() {
            {
                let st = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                for slot in st.active.values() {
                    slot.cancel.cancel();
                }
            }
            join_set.abort_all();
            while join_set.join_next().await.is_some() {}
        }

        drop(writer_handle);

        let (final_cp, had_overlap) = {
            let st = scheduler.lock().unwrap_or_else(|e| e.into_inner());
            (st.completed.clone(), st.has_overlap_or_hedge)
        };
        cp = final_cp;

        if let Some(err) = first_err {
            writer.abort().await;
            if save_checkpoints && !matches!(err, AppError::Canceled(_)) && !is_non_resumable(&err) {
                let _ = save_checkpoint_atomic(part_path, &cp).await;
            }
            return Err(err);
        }

        let completed_bytes = cp.completed_bytes();
        if completed_bytes != total_bytes {
            writer.abort().await;
            if save_checkpoints {
                let _ = save_checkpoint_atomic(part_path, &cp).await;
            }
            return Err(AppError::Download(format!(
                "segmented download byte mismatch: expected {total_bytes}, got {completed_bytes}"
            )));
        }

        let crc32 = writer.finish(total_bytes).await?;
        let final_crc = if had_overlap || is_resume {
            None
        } else {
            crc32
        };
        let used = peak_conns.load(Ordering::Relaxed).max(1);
        Ok((total_bytes, used, final_crc))
    }

    fn acquire_extra_permit(&self, active_workers: usize) -> Option<Option<OwnedSemaphorePermit>> {
        if active_workers == 0 {
            // Never starve a download's first active worker under global connection pressure.
            return Some(None);
        }
        let Some(ref sem) = self.global_permits else {
            return Some(None);
        };
        Arc::clone(sem).try_acquire_owned().ok().map(Some)
    }
}

struct ActiveSlot {
    id: u64,
    start: u64,
    cursor: AtomicU64,
    end: AtomicU64,
    speed_bps: AtomicU64,
    last_byte_ms: AtomicU64,
    started_ms: u64,
    is_hedge: bool,
    hedged: AtomicBool,
    cancel: CancelHandle,
}

struct SchedulerState {
    pending: VecDeque<(u64, u64)>,
    active: HashMap<u64, Arc<ActiveSlot>>,
    completed: DownloadCheckpoint,
    next_slot_id: u64,
    errors_in_window: usize,
    last_retry_after: Option<Duration>,
    has_overlap_or_hedge: bool,
}

struct ClaimedSlot {
    slot: Arc<ActiveSlot>,
    cancel_token: CancelToken,
    use_retry_client: bool,
}

struct WorkerCtx {
    transport: TransportPool,
    url: String,
    headers: HeaderMap,
    writer: DiskWriteHandle,
    scheduler: Arc<Mutex<SchedulerState>>,
    downloaded: Arc<AtomicU64>,
    cancel: CancelToken,
    read_timeout: Duration,
    max_retries: usize,
    epoch: Instant,
    use_retry_client: bool,
    use_h2_shards: bool,
    shard_hint: usize,
    _permit: Option<OwnedSemaphorePermit>,
}

enum WorkerOutcome {
    Done,
    RetryableThrottle { retry_after: Option<Duration> },
    Fatal(AppError),
}

fn update_peak(peak: &AtomicUsize, current: usize) {
    let mut cur = peak.load(Ordering::Relaxed);
    while current > cur {
        match peak.compare_exchange_weak(cur, current, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

struct AimdController {
    init_conns: usize,
    max_conns: usize,
    target_conns: usize,
    baseline_bps: u64,
    probing: bool,
    cooldown_ticks: u32,
}

impl AimdController {
    fn new(init_conns: usize, max_conns: usize) -> Self {
        let max_c = max_conns.max(1);
        let init_c = init_conns.clamp(1, max_c);
        Self {
            init_conns: init_c,
            max_conns: max_c,
            target_conns: init_c,
            baseline_bps: 0,
            probing: false,
            cooldown_ticks: 0,
        }
    }

    fn target(&self) -> usize {
        self.target_conns
    }

    fn on_throttle(&mut self) -> usize {
        self.target_conns = (self.target_conns / 2).max(1);
        self.probing = false;
        self.baseline_bps = 0;
        self.cooldown_ticks = 4;
        self.target_conns
    }

    fn on_interval(&mut self, cur_bps: u64, errs: usize, has_pending_work: bool) -> usize {
        if errs > 0 {
            return self.on_throttle();
        }
        if self.probing {
            let improved =
                cur_bps.saturating_mul(100) >= self.baseline_bps.saturating_mul(108);
            if improved && self.target_conns < self.max_conns && has_pending_work {
                self.baseline_bps = cur_bps;
                self.target_conns = (self.target_conns + 2).min(self.max_conns);
            } else if improved {
                self.baseline_bps = cur_bps;
                self.probing = false;
            } else {
                let regressed =
                    cur_bps.saturating_mul(100) < self.baseline_bps.saturating_mul(95);
                let step_back = if regressed { 2 } else { 1 };
                self.target_conns = self
                    .target_conns
                    .saturating_sub(step_back)
                    .max(self.init_conns);
                self.probing = false;
                self.cooldown_ticks = 5;
            }
        } else if self.cooldown_ticks > 0 {
            self.cooldown_ticks -= 1;
        } else if cur_bps > 0 && self.target_conns < self.max_conns && has_pending_work {
            self.baseline_bps = cur_bps;
            self.target_conns = (self.target_conns + 2).min(self.max_conns);
            self.probing = true;
        }
        self.target_conns
    }
}

fn adaptive_block_size(
    total_bps: u64,
    active_workers: usize,
    remaining_slots: usize,
    min_seg: u64,
    max_block: u64,
    remaining_bytes: u64,
) -> u64 {
    let max_b = max_block.max(min_seg);
    let raw = if total_bps == 0 {
        let cold_cap = max_b.min(COLD_START_MAX_BLOCK);
        let divisor = remaining_slots.max(1) as u64;
        (remaining_bytes / divisor).clamp(min_seg, cold_cap.max(min_seg))
    } else {
        let per_worker = total_bps / (active_workers.max(1) as u64);
        // Target ~2 seconds per Range request to amortize RTT while staying <= max_block (8 MiB).
        per_worker.saturating_mul(2).clamp(min_seg, max_b)
    };
    if raw >= ALIGN_BOUNDARY {
        (raw / ALIGN_BOUNDARY) * ALIGN_BOUNDARY
    } else {
        raw
    }
}

#[allow(clippy::too_many_arguments)]
fn claim_next_task(
    scheduler: &Arc<Mutex<SchedulerState>>,
    total_bps: u64,
    active_workers: usize,
    remaining_slots: usize,
    min_seg: u64,
    max_block: u64,
    min_split: u64,
    epoch: Instant,
) -> Option<ClaimedSlot> {
    let now_ms = epoch.elapsed().as_millis() as u64;
    let mut st = scheduler.lock().unwrap_or_else(|e| e.into_inner());

    // 1. Prefer pulling an adaptive-sized block from the pending queue (100% Keep-Alive reuse).
    if let Some((p_start, p_end)) = st.pending.pop_front() {
        let p_len = p_end.saturating_sub(p_start).saturating_add(1);
        let block_size = adaptive_block_size(
            total_bps,
            active_workers,
            remaining_slots,
            min_seg,
            max_block,
            p_len,
        );
        let assign_end = if p_len > block_size.saturating_add(min_seg / 2) {
            let e = p_start + block_size - 1;
            st.pending.push_front((e + 1, p_end));
            e
        } else {
            p_end
        };

        let id = st.next_slot_id;
        st.next_slot_id += 1;
        let (cancel_handle, cancel_token) = cancel_pair();
        let slot = Arc::new(ActiveSlot {
            id,
            start: p_start,
            cursor: AtomicU64::new(p_start),
            end: AtomicU64::new(assign_end),
            speed_bps: AtomicU64::new(0),
            last_byte_ms: AtomicU64::new(now_ms),
            started_ms: now_ms,
            is_hedge: false,
            hedged: AtomicBool::new(false),
            cancel: cancel_handle,
        });
        st.active.insert(id, Arc::clone(&slot));
        return Some(ClaimedSlot {
            slot,
            cancel_token,
            use_retry_client: false,
        });
    }

    // 2. Tail Phase: ETA-based Work Stealing (target furthest projected completion time).
    let mut best_victim: Option<(Arc<ActiveSlot>, u64, u64, f64)> = None;
    for candidate in st.active.values() {
        if candidate.is_hedge {
            continue;
        }
        let cur = candidate.cursor.load(Ordering::Acquire);
        let end = candidate.end.load(Ordering::Acquire);
        if cur > end {
            continue;
        }
        let rem = end - cur + 1;
        let spd = candidate.speed_bps.load(Ordering::Relaxed);
        let eta = if spd > 0 {
            rem as f64 / spd as f64
        } else {
            // Unmeasured yet: treat as mild wait only after brief startup.
            if now_ms.saturating_sub(candidate.started_ms) > 500 {
                (rem as f64 / 16_384.0).max(2.0)
            } else {
                0.0
            }
        };
        if best_victim
            .as_ref()
            .is_none_or(|(_, _, _, best_eta)| eta > *best_eta)
        {
            best_victim = Some((Arc::clone(candidate), cur, end, eta));
        }
    }

    let (victim, cur, old_end, eta) = best_victim?;
    let rem = old_end - cur + 1;
    let victim_bps = victim.speed_bps.load(Ordering::Relaxed);

    if rem >= min_split.saturating_mul(2) && (eta >= 0.4 || (victim_bps > 0 && victim_bps < SLOW_SOCKET_ABS_BPS)) {
        let mut half = rem / 2;
        if rem >= ALIGN_BOUNDARY * 4 {
            half = ((half / ALIGN_BOUNDARY) * ALIGN_BOUNDARY).max(min_split);
        }
        let mid = cur + half - 1;
        if mid >= cur + min_split - 1
            && mid < old_end
            && victim
                .end
                .compare_exchange(old_end, mid, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            let steal_start = mid + 1;
            let id = st.next_slot_id;
            st.next_slot_id += 1;
            let (cancel_handle, cancel_token) = cancel_pair();
            let slot = Arc::new(ActiveSlot {
                id,
                start: steal_start,
                cursor: AtomicU64::new(steal_start),
                end: AtomicU64::new(old_end),
                speed_bps: AtomicU64::new(0),
                last_byte_ms: AtomicU64::new(now_ms),
                started_ms: now_ms,
                is_hedge: false,
                hedged: AtomicBool::new(false),
                cancel: cancel_handle,
            });
            st.active.insert(id, Arc::clone(&slot));
            return Some(ClaimedSlot {
                slot,
                cancel_token,
                use_retry_client: true,
            });
        }
    } else if rem > 0 && eta >= 2.5 && !victim.hedged.swap(true, Ordering::AcqRel) {
        // Too small to bisect, but projected tail is slow: fire a hedged request!
        st.has_overlap_or_hedge = true;
        let id = st.next_slot_id;
        st.next_slot_id += 1;
        let (cancel_handle, cancel_token) = cancel_pair();
        let slot = Arc::new(ActiveSlot {
            id,
            start: cur,
            cursor: AtomicU64::new(cur),
            end: AtomicU64::new(old_end),
            speed_bps: AtomicU64::new(0),
            last_byte_ms: AtomicU64::new(now_ms),
            started_ms: now_ms,
            is_hedge: true,
            hedged: AtomicBool::new(true),
            cancel: cancel_handle,
        });
        st.active.insert(id, Arc::clone(&slot));
        return Some(ClaimedSlot {
            slot,
            cancel_token,
            use_retry_client: true,
        });
    }

    None
}

fn run_watchdog(scheduler: &Arc<Mutex<SchedulerState>>, now_ms: u64, stall_ms: u64) {
    let st = scheduler.lock().unwrap_or_else(|e| e.into_inner());
    if st.active.is_empty() {
        return;
    }

    let mut speeds: Vec<u64> = st
        .active
        .values()
        .map(|s| s.speed_bps.load(Ordering::Relaxed))
        .filter(|&v| v > 0)
        .collect();
    speeds.sort_unstable();
    let median_bps = if speeds.is_empty() {
        0
    } else {
        speeds[speeds.len() / 2]
    };

    let mut stalled_ids = Vec::new();
    for slot in st.active.values() {
        let last_ms = slot.last_byte_ms.load(Ordering::Relaxed);
        let idle = now_ms.saturating_sub(last_ms);
        let age = now_ms.saturating_sub(slot.started_ms);
        let spd = slot.speed_bps.load(Ordering::Relaxed);

        let hard_stall = stall_ms > 0 && idle >= stall_ms;
        let crawl_stall = age >= SLOW_SOCKET_MIN_AGE.as_millis() as u64
            && median_bps > SLOW_SOCKET_ABS_BPS * 2
            && spd > 0
            && spd < median_bps / 10
            && spd < SLOW_SOCKET_ABS_BPS;

        if hard_stall || crawl_stall {
            stalled_ids.push(slot.id);
        }
    }

    for id in stalled_ids {
        if let Some(slot) = st.active.get(&id) {
            slot.cancel.cancel();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_claimed_worker(
    join_set: &mut JoinSet<WorkerOutcome>,
    transport: &TransportPool,
    url: &str,
    headers: &HeaderMap,
    writer: &DiskWriteHandle,
    scheduler: &Arc<Mutex<SchedulerState>>,
    downloaded: &Arc<AtomicU64>,
    cancel: &CancelToken,
    read_timeout: Duration,
    max_retries: usize,
    epoch: Instant,
    use_h2_shards: bool,
    shard_hint: usize,
    claimed: ClaimedSlot,
    permit: Option<OwnedSemaphorePermit>,
) {
    let ctx = WorkerCtx {
        transport: transport.clone(),
        url: url.to_owned(),
        headers: headers.clone(),
        writer: writer.clone(),
        scheduler: Arc::clone(scheduler),
        downloaded: Arc::clone(downloaded),
        cancel: cancel.clone(),
        read_timeout,
        max_retries,
        epoch,
        use_retry_client: claimed.use_retry_client,
        use_h2_shards,
        shard_hint,
        _permit: permit,
    };
    join_set.spawn(async move {
        run_worker_loop(ctx, Some((claimed.slot, claimed.cancel_token, None))).await
    });
}

async fn run_worker_loop(
    ctx: WorkerCtx,
    initial: Option<(Arc<ActiveSlot>, CancelToken, Option<reqwest::Response>)>,
) -> WorkerOutcome {
    let Some((slot, slot_cancel, initial_resp)) = initial else {
        return WorkerOutcome::Done;
    };

    let outcome = fetch_slot_with_retry(&ctx, &slot, &slot_cancel, initial_resp).await;

    // Remove slot from active map and record completed bytes or re-queue remainder.
    match outcome {
        Ok(completed_end) => {
            let mut st = ctx.scheduler.lock().unwrap_or_else(|e| e.into_inner());
            st.active.remove(&slot.id);
            if let Some(end) = completed_end
                && end >= slot.start
            {
                let before = st.completed.completed_bytes();
                st.completed.add_completed_range(slot.start, end);
                if slot.is_hedge {
                    let newly_completed = st.completed.completed_bytes().saturating_sub(before);
                    if newly_completed > 0 {
                        ctx.downloaded.fetch_add(newly_completed, Ordering::Relaxed);
                    }
                }
            }
            if slot.is_hedge {
                // Cancel any sibling slot overlapping the completed hedged range.
                for other in st.active.values() {
                    if other.id != slot.id
                        && other.start <= slot.start
                        && other.end.load(Ordering::Acquire) >= slot.start
                    {
                        other.cancel.cancel();
                    }
                }
            }
            WorkerOutcome::Done
        }
        Err(SlotError::Preempted) => {
            let cur = slot.cursor.load(Ordering::Acquire);
            let end = slot.end.load(Ordering::Acquire);
            let mut st = ctx.scheduler.lock().unwrap_or_else(|e| e.into_inner());
            st.active.remove(&slot.id);
            if cur > slot.start {
                st.completed.add_completed_range(slot.start, cur - 1);
            }
            if !slot.is_hedge && cur <= end {
                let remaining = st.completed.subtract_completed(cur, end);
                if !remaining.is_empty() {
                    st.has_overlap_or_hedge = true;
                    for range in remaining.into_iter().rev() {
                        st.pending.push_front(range);
                    }
                }
            }
            WorkerOutcome::Done
        }
        Err(SlotError::Throttled { retry_after }) => {
            let cur = slot.cursor.load(Ordering::Acquire);
            let end = slot.end.load(Ordering::Acquire);
            let mut st = ctx.scheduler.lock().unwrap_or_else(|e| e.into_inner());
            st.active.remove(&slot.id);
            st.errors_in_window = st.errors_in_window.saturating_add(1);
            st.last_retry_after = retry_after;
            if cur > slot.start {
                st.completed.add_completed_range(slot.start, cur - 1);
            }
            if !slot.is_hedge && cur <= end {
                let remaining = st.completed.subtract_completed(cur, end);
                for range in remaining.into_iter().rev() {
                    st.pending.push_front(range);
                }
            }
            WorkerOutcome::RetryableThrottle { retry_after }
        }
        Err(SlotError::Fatal(err)) => {
            let mut st = ctx.scheduler.lock().unwrap_or_else(|e| e.into_inner());
            st.active.remove(&slot.id);
            WorkerOutcome::Fatal(err)
        }
    }
}

enum SlotError {
    Preempted,
    Throttled { retry_after: Option<Duration> },
    Fatal(AppError),
}

async fn fetch_slot_with_retry(
    ctx: &WorkerCtx,
    slot: &Arc<ActiveSlot>,
    slot_cancel: &CancelToken,
    mut initial_resp: Option<reqwest::Response>,
) -> Result<Option<u64>, SlotError> {
    let host = safe_url_host(&ctx.url);
    let mut use_retry_client = ctx.use_retry_client;
    let mut pending_retry_after: Option<Duration> = None;
    let mut last_err = String::new();
    let mut estimator = SpeedEstimator::new();
    let mut local_bytes = 0u64;
    let mut last_written_end: Option<u64> = None;

    for attempt in 0..=ctx.max_retries {
        if ctx.cancel.is_canceled() {
            return Err(SlotError::Fatal(AppError::Canceled(
                "download canceled".into(),
            )));
        }
        if slot_cancel.is_canceled() {
            return Err(SlotError::Preempted);
        }

        let cur = slot.cursor.load(Ordering::Acquire);
        let target_end = slot.end.load(Ordering::Acquire);
        if cur > target_end {
            return Ok(last_written_end);
        }

        let resp = match initial_resp.take() {
            Some(r) => r,
            None => {
                if attempt > 0 {
                    sleep_retry_backoff(attempt, pending_retry_after.take(), &ctx.cancel)
                        .await
                        .map_err(SlotError::Fatal)?;
                    if slot_cancel.is_canceled() {
                        return Err(SlotError::Preempted);
                    }
                }

                let cur = slot.cursor.load(Ordering::Acquire);
                let target_end = slot.end.load(Ordering::Acquire);
                if cur > target_end {
                    return Ok(last_written_end);
                }

                let rv = format!("bytes={cur}-{target_end}");
                let Ok(range_header) = HeaderValue::from_str(&rv) else {
                    return Err(SlotError::Fatal(AppError::Download(
                        "failed to construct Range header".into(),
                    )));
                };
                let mut req_headers = ctx.headers.clone();
                req_headers.insert(RANGE, range_header);

                let client = if use_retry_client {
                    ctx.transport.retry_client()
                } else if ctx.use_h2_shards {
                    ctx.transport.manifest_client_for(host, ctx.shard_hint)
                } else {
                    ctx.transport.bulk_client()
                };

                let send_fut = client.get(&ctx.url).headers(req_headers).send();
                let resp = match tokio::select! {
                    _ = ctx.cancel.cancelled() => return Err(SlotError::Fatal(AppError::Canceled("download canceled".into()))),
                    _ = slot_cancel.cancelled() => return Err(SlotError::Preempted),
                    res = tokio::time::timeout(ctx.read_timeout, send_fut) => res,
                } {
                    Ok(Ok(r)) => {
                        if !use_retry_client && ctx.use_h2_shards {
                            ctx.transport.record_h2_success(host);
                        }
                        r
                    }
                    Ok(Err(err)) => {
                        if !use_retry_client && ctx.use_h2_shards {
                            ctx.transport.record_h2_failure(host);
                        }
                        last_err = format!("segment request error: {err}");
                        use_retry_client = true;
                        tracing::warn!(host, attempt = attempt + 1, range = %rv, "{last_err}");
                        continue;
                    }
                    Err(_) => {
                        if !use_retry_client && ctx.use_h2_shards {
                            ctx.transport.record_h2_failure(host);
                        }
                        last_err = "segment request timed out".into();
                        use_retry_client = true;
                        tracing::warn!(host, attempt = attempt + 1, range = %rv, "{last_err}");
                        continue;
                    }
                };

                let status = resp.status();
                if is_retryable_status(status) {
                    let ra = parse_retry_after(resp.headers());
                    if matches!(status, StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE)
                        && attempt >= 1
                    {
                        return Err(SlotError::Throttled { retry_after: ra });
                    }
                    pending_retry_after = ra;
                    last_err = format!("segment HTTP {status}");
                    use_retry_client = true;
                    tracing::warn!(host, attempt = attempt + 1, %status, range = %rv, "HTTP segment retryable status");
                    continue;
                }
                if status != StatusCode::PARTIAL_CONTENT {
                    return Err(SlotError::Fatal(AppError::Download(format!(
                        "expected HTTP 206 for range request, got {status}"
                    ))));
                }
                resp
            }
        };

        let mut resp = resp;
        let mut buf = ctx.writer.pool().acquire(WRITE_COALESCE_SIZE).await;
        let mut buf_offset = slot.cursor.load(Ordering::Acquire);
        let mut should_retry = false;

        loop {
            let chunk_res = tokio::select! {
                _ = ctx.cancel.cancelled() => {
                    ctx.writer.pool().release(buf);
                    return Err(SlotError::Fatal(AppError::Canceled("download canceled".into())));
                }
                _ = slot_cancel.cancelled() => {
                    // Flush bytes already received before yielding the slot back.
                    if !buf.is_empty() {
                        let flush_len = buf.len() as u64;
                        let _ = ctx.writer.write_at(buf_offset, buf).await;
                        slot.cursor.store(buf_offset + flush_len, Ordering::Release);
                    } else {
                        ctx.writer.pool().release(buf);
                    }
                    return Err(SlotError::Preempted);
                }
                res = tokio::time::timeout(ctx.read_timeout, resp.chunk()) => res,
            };

            let maybe_chunk = match chunk_res {
                Ok(Ok(c)) => c,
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

            // Dynamically honor bisection: check live `slot.end` on every chunk.
            let cur_cursor = slot.cursor.load(Ordering::Acquire);
            let live_end = slot.end.load(Ordering::Acquire);
            if cur_cursor > live_end {
                break;
            }
            let remaining_allowed = (live_end - cur_cursor + 1) as usize;
            let usable_len = chunk.len().min(remaining_allowed);
            let mut slice = &chunk[..usable_len];
            let now_ms = ctx.epoch.elapsed().as_millis() as u64;
            slot.last_byte_ms.store(now_ms, Ordering::Relaxed);

            while !slice.is_empty() {
                let space = WRITE_COALESCE_SIZE.saturating_sub(buf.len());
                let take = space.min(slice.len());
                buf.extend_from_slice(&slice[..take]);
                slice = &slice[take..];
                if buf.len() >= WRITE_COALESCE_SIZE {
                    let flush_len = buf.len() as u64;
                    ctx.writer
                        .write_at(buf_offset, buf)
                        .await
                        .map_err(SlotError::Fatal)?;
                    last_written_end = Some(buf_offset + flush_len - 1);
                    buf_offset = buf_offset.saturating_add(flush_len);
                    buf = ctx.writer.pool().acquire(WRITE_COALESCE_SIZE).await;
                }
            }

            let added = usable_len as u64;
            slot.cursor.store(cur_cursor + added, Ordering::Release);
            local_bytes = local_bytes.saturating_add(added);
            slot.speed_bps
                .store(estimator.record(local_bytes), Ordering::Relaxed);
            if !slot.is_hedge {
                ctx.downloaded.fetch_add(added, Ordering::Relaxed);
            }

            if cur_cursor + added > live_end {
                break;
            }
        }

        if !buf.is_empty() {
            let flush_len = buf.len() as u64;
            ctx.writer
                .write_at(buf_offset, buf)
                .await
                .map_err(SlotError::Fatal)?;
            last_written_end = Some(buf_offset + flush_len - 1);
        } else {
            ctx.writer.pool().release(buf);
        }

        let after_cursor = slot.cursor.load(Ordering::Acquire);
        let final_end = slot.end.load(Ordering::Acquire);
        if after_cursor > final_end {
            return Ok(Some(final_end));
        }

        use_retry_client = true;
        if !should_retry {
            last_err = format!(
                "segment truncated: expected up to {final_end}, reached {}",
                after_cursor.saturating_sub(1)
            );
        }
        tracing::warn!(host, attempt = attempt + 1, "{last_err}; retrying");
    }

    Err(SlotError::Fatal(AppError::Download(format!(
        "segment {}-{} failed after {} attempts: {last_err}",
        slot.start,
        slot.end.load(Ordering::Acquire),
        ctx.max_retries + 1
    ))))
}

fn is_non_resumable(err: &AppError) -> bool {
    matches!(err, AppError::BadRequest(_) | AppError::Canceled(_))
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

async fn truncate_if_shrunk(part_path: &Path, max_written: u64, final_len: u64) -> Result<(), AppError> {
    if max_written <= final_len {
        return Ok(());
    }
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(part_path)
        .await
        .map_err(|err| AppError::Download(format!("failed to open part file for truncate: {err}")))?;
    file.set_len(final_len)
        .await
        .map_err(|err| AppError::Download(format!("failed to truncate part file: {err}")))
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

fn header_string(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn header_accepts_bytes(headers: &HeaderMap) -> bool {
    headers
        .get_all(ACCEPT_RANGES)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|s| s.to_ascii_lowercase().contains("bytes"))
}

/// Parses `"bytes <start>-<end>/<total|*>"` into `(start, end, Option<total>)`.
fn parse_content_range(header_value: &str) -> Option<(u64, u64, Option<u64>)> {
    let trimmed = header_value.trim();
    let spec = trimmed.strip_prefix("bytes ")?.trim();
    let (range_part, total_part) = spec.split_once('/')?;
    let (start_s, end_s) = range_part.split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    let end: u64 = end_s.trim().parse().ok()?;
    if end < start {
        return None;
    }
    let total_str = total_part.trim();
    let total = if total_str == "*" || total_str.is_empty() {
        None
    } else {
        Some(total_str.parse::<u64>().ok()?)
    };
    Some((start, end, total))
}

fn is_retryable_status(status: StatusCode) -> bool {
    status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aimd_controller_ramps_proactively_to_max_and_stops_on_saturation() {
        let mut aimd = AimdController::new(6, 16);
        assert_eq!(aimd.target(), 6);

        // First tick starts probing: 6 -> 8
        assert_eq!(aimd.on_interval(10_000_000, 0, true), 8);
        // Sustained >=8% growth keeps ramping all the way to max=16
        assert_eq!(aimd.on_interval(11_000_000, 0, true), 10);
        assert_eq!(aimd.on_interval(12_000_000, 0, true), 12);
        assert_eq!(aimd.on_interval(13_500_000, 0, true), 14);
        assert_eq!(aimd.on_interval(15_000_000, 0, true), 16);
        // At max: stays at 16 and clears probing
        assert_eq!(aimd.on_interval(17_000_000, 0, true), 16);

        // Saturated probe steps back by 1 and enters cooldown
        let mut sat = AimdController::new(6, 16);
        assert_eq!(sat.on_interval(10_000_000, 0, true), 8);
        assert_eq!(sat.on_interval(10_200_000, 0, true), 7);
        for _ in 0..5 {
            assert_eq!(sat.on_interval(10_200_000, 0, true), 7);
        }
        // After cooldown expires, probes again
        assert_eq!(sat.on_interval(10_200_000, 0, true), 9);
        // Contention regression (<95% of baseline) steps back by 2
        assert_eq!(sat.on_interval(9_000_000, 0, true), 7);

        // Throttle halves target and triggers cooldown
        assert_eq!(sat.on_throttle(), 3);
        for _ in 0..4 {
            assert_eq!(sat.on_interval(5_000_000, 0, true), 3);
        }
        assert_eq!(sat.on_interval(5_000_000, 0, true), 5);
    }

    #[test]
    fn adaptive_block_size_cold_start_and_scaling() {
        let min_seg = 256 * 1024;
        let max_block = 8 * 1024 * 1024;

        // Cold start on 4.84 MiB TikTok video with 5 remaining slots dispatches 1 balanced wave
        let tiktok_rem = 5_076_682u64 - 262_144;
        assert_eq!(
            adaptive_block_size(0, 1, 5, min_seg, max_block, tiktok_rem),
            917_504
        );
        // Cold start on 200 MiB YouTube file caps cleanly at 2 MiB
        assert_eq!(
            adaptive_block_size(0, 1, 5, min_seg, max_block, 200 * 1024 * 1024),
            2 * 1024 * 1024
        );
        // Cold start on small 16 KiB unit-test file honors remaining slots and bounds
        assert_eq!(
            adaptive_block_size(0, 1, 16, 1024, 4096, 16 * 1024),
            1024
        );
        assert_eq!(
            adaptive_block_size(0, 1, 4, 1024, 4096, 16 * 1024),
            4096
        );

        // Warm scaling targets ~2s per request and caps at 8 MiB (below YouTube's 10 MiB cliff)
        assert_eq!(
            adaptive_block_size(12 * 1024 * 1024, 6, 1, min_seg, max_block, 200 * 1024 * 1024),
            4 * 1024 * 1024
        );
        assert_eq!(
            adaptive_block_size(60 * 1024 * 1024, 6, 1, min_seg, max_block, 200 * 1024 * 1024),
            8 * 1024 * 1024
        );
    }
}
