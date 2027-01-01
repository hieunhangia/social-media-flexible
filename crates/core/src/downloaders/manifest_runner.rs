use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderValue, RANGE};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::core::cancel::CancelToken;
use crate::core::error::AppError;
use crate::downloaders::aes128::{decrypt_aes128_cbc_in_place, iv_from_media_sequence};
use crate::downloaders::disk::{CoalescedDiskWriter, DiskWriteHandle, WRITE_COALESCE_SIZE};
use crate::downloaders::http3::H3FetchOutcome;
use crate::downloaders::remux::{RemuxRequest, remux_lossless};
use crate::downloaders::speed::SpeedEstimator;
use crate::downloaders::transport::{TransportPool, parse_retry_after, sleep_retry_backoff};
use crate::downloaders::{DownloadProgress, ProgressCallback, safe_url_host};

pub type PhaseCallback = Arc<dyn Fn() + Send + Sync>;

const PIPE_FINALIZE_TIMEOUT: Duration = Duration::from_secs(120);
const BROKEN_PIPE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const MANIFEST_FFMPEG_TIMEOUT: Duration = Duration::from_secs(600);
const FETCH_READ_TIMEOUT: Duration = Duration::from_secs(30);
const SEGMENT_BODY_MAX_DURATION: Duration = Duration::from_secs(300);
const MAX_PREALLOC_SEGMENT_BYTES: u64 = 16 * 1024 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
const HEDGE_TICK: Duration = Duration::from_millis(100);
const MAX_STDERR_CHARS: usize = 500;
const TS_PACKET_SIZE: usize = 188;
pub const TS_SYNC_BYTE: u8 = 0x47;
const TS_SCAN_LIMIT: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRangeSpec {
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aes128KeySpec {
    pub uri: String,
    pub iv: Option<[u8; 16]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentSpec {
    pub url: String,
    pub byte_range: Option<ByteRangeSpec>,
    pub encryption: Option<Aes128KeySpec>,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackPlan {
    pub init_segment: Option<SegmentSpec>,
    pub segments: Vec<SegmentSpec>,
}

#[derive(Debug, Clone)]
pub struct ManifestRunnerConfig {
    pub concurrency: usize,
    pub split_video_concurrency: usize,
    pub split_audio_concurrency: usize,
    pub window_ahead: usize,
    pub max_ready_bytes: usize,
    pub split_max_ready_bytes: usize,
    pub max_retries: usize,
    pub hedge_min_delay: Duration,
    pub global_permits: Option<Arc<Semaphore>>,
}

impl Default for ManifestRunnerConfig {
    fn default() -> Self {
        Self {
            concurrency: 12,
            split_video_concurrency: 8,
            split_audio_concurrency: 4,
            window_ahead: 48,
            max_ready_bytes: 96 * 1024 * 1024,
            split_max_ready_bytes: 48 * 1024 * 1024,
            max_retries: 3,
            hedge_min_delay: Duration::from_secs(3),
            global_permits: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct KeyCache {
    keys: Arc<Mutex<HashMap<String, [u8; 16]>>>,
}

impl KeyCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn get_or_fetch(
        &self,
        transport: &TransportPool,
        headers: &HeaderMap,
        key_uri: &str,
        max_retries: usize,
        cancel: &CancelToken,
    ) -> Result<[u8; 16], AppError> {
        let mut guard = self.keys.lock().await;
        if let Some(&k) = guard.get(key_uri) {
            return Ok(k);
        }

        let spec = SegmentSpec {
            url: key_uri.to_owned(),
            byte_range: None,
            encryption: None,
            sequence: 0,
        };
        let bytes = fetch_raw_segment(
            transport,
            0,
            headers,
            &spec,
            max_retries,
            false,
            cancel,
            None,
        )
        .await?;
        let key: [u8; 16] = bytes.try_into().map_err(|v: Vec<u8>| {
            AppError::Download(format!(
                "invalid AES-128 key length from '{key_uri}': expected 16 bytes, got {}",
                v.len()
            ))
        })?;

        guard.insert(key_uri.to_owned(), key);
        Ok(key)
    }
}

pub fn strip_disguised_ts_prefix(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }

    if bytes[0] == TS_SYNC_BYTE
        && (bytes.len() <= TS_PACKET_SIZE || bytes[TS_PACKET_SIZE] == TS_SYNC_BYTE)
    {
        return bytes;
    }

    let scan_end = bytes.len().min(TS_SCAN_LIMIT);
    for i in 1..scan_end {
        if bytes[i] != TS_SYNC_BYTE {
            continue;
        }
        let has_second =
            i + TS_PACKET_SIZE < bytes.len() && bytes[i + TS_PACKET_SIZE] == TS_SYNC_BYTE;
        let has_third =
            i + TS_PACKET_SIZE * 2 < bytes.len() && bytes[i + TS_PACKET_SIZE * 2] == TS_SYNC_BYTE;

        if has_third || (bytes.len() < TS_PACKET_SIZE * 3 && has_second) {
            return &bytes[i..];
        }
    }

    bytes
}

pub fn build_pipe_ffmpeg_args(temp_output_path: &Path) -> Vec<OsString> {
    vec![
        OsString::from("-y"),
        OsString::from("-hide_banner"),
        OsString::from("-loglevel"),
        OsString::from("error"),
        OsString::from("-f"),
        OsString::from("mpegts"),
        OsString::from("-fflags"),
        OsString::from("+genpts"),
        OsString::from("-i"),
        OsString::from("pipe:0"),
        OsString::from("-c"),
        OsString::from("copy"),
        temp_output_path.as_os_str().to_os_string(),
    ]
}

struct LatencyTracker {
    samples: VecDeque<Duration>,
}

impl LatencyTracker {
    fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(32),
        }
    }

    fn record(&mut self, d: Duration) {
        if self.samples.len() >= 32 {
            self.samples.pop_front();
        }
        self.samples.push_back(d);
    }

    fn hedge_threshold(&self, min_delay: Duration) -> Duration {
        if self.samples.len() < 4 {
            return min_delay;
        }
        let mut sorted: Vec<Duration> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        let idx = ((sorted.len() * 95) / 100).min(sorted.len() - 1);
        sorted[idx].saturating_mul(3).max(min_delay)
    }
}

struct SegmentResult {
    idx: usize,
    bytes: Vec<u8>,
    elapsed: Duration,
    is_hedge: bool,
}

enum SingleSink {
    Pipe {
        child: Child,
        stdin: ChildStdin,
        stderr_task: Option<JoinHandle<Vec<u8>>>,
    },
    BufferedDisk {
        writer: CoalescedDiskWriter,
        handle: DiskWriteHandle,
        buf: Vec<u8>,
        offset: u64,
        path: PathBuf,
    },
}

impl SingleSink {
    async fn init(
        has_init_segment: bool,
        first_clean_chunk: &[u8],
        ffmpeg_path: &str,
        temp_output_path: &Path,
        final_output_path: &Path,
    ) -> Result<Self, AppError> {
        if !has_init_segment && first_clean_chunk.first() == Some(&TS_SYNC_BYTE) {
            let args = build_pipe_ffmpeg_args(temp_output_path);
            let mut child = match crate::tools::new_background_command(ffmpeg_path)
                .args(&args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
            {
                Ok(child) => child,
                Err(err) => {
                    remove_file_if_exists(temp_output_path).await;
                    return Err(AppError::ExternalTool(format!(
                        "failed to spawn ffmpeg '{ffmpeg_path}': {err}"
                    )));
                }
            };

            let Some(stdin) = child.stdin.take() else {
                let _ = child.kill().await;
                let _ = child.wait().await;
                remove_file_if_exists(temp_output_path).await;
                return Err(AppError::ExternalTool(
                    "failed to open ffmpeg stdin pipe".into(),
                ));
            };

            let stderr_task = child.stderr.take().map(|mut stderr| {
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let _ = stderr.read_to_end(&mut buf).await;
                    buf
                })
            });

            Ok(Self::Pipe {
                child,
                stdin,
                stderr_task,
            })
        } else {
            let disk_path = make_temp_output_path(final_output_path, "manifest_raw")
                .with_extension("bin");
            remove_file_if_exists(&disk_path).await;
            let writer = CoalescedDiskWriter::create(&disk_path, None, false).await?;
            let handle = writer.handle();
            let buf = handle.pool().acquire(WRITE_COALESCE_SIZE).await;
            Ok(Self::BufferedDisk {
                writer,
                handle,
                buf,
                offset: 0,
                path: disk_path,
            })
        }
    }

    async fn write_chunk(&mut self, data: &[u8], cancel: &CancelToken) -> Result<(), AppError> {
        match self {
            Self::Pipe { stdin, .. } => tokio::select! {
                _ = cancel.cancelled() => Err(AppError::Canceled("manifest download canceled".into())),
                res = stdin.write_all(data) => res.map_err(|err| AppError::ExternalTool(format!("ffmpeg pipe write failed: {err}"))),
            },
            Self::BufferedDisk {
                handle,
                buf,
                offset,
                ..
            } => write_coalesced(handle, buf, offset, data).await,
        }
    }

    async fn abort_and_cleanup(self, temp_output_path: &Path) {
        match self {
            Self::Pipe {
                mut child,
                stdin,
                stderr_task,
            } => {
                drop(stdin);
                let _ = child.kill().await;
                let _ = child.wait().await;
                if let Some(task) = stderr_task {
                    task.abort();
                    let _ = task.await;
                }
                remove_file_if_exists(temp_output_path).await;
            }
            Self::BufferedDisk {
                writer,
                handle,
                buf,
                path,
                ..
            } => {
                handle.pool().release(buf);
                drop(handle);
                writer.abort().await;
                remove_file_if_exists(&path).await;
                remove_file_if_exists(temp_output_path).await;
            }
        }
    }

    async fn pipe_error_detail(self, temp_output_path: &Path, fallback_err: AppError) -> AppError {
        match self {
            Self::Pipe {
                mut child,
                stdin,
                stderr_task,
            } => {
                drop(stdin);
                let _ = tokio::time::timeout(BROKEN_PIPE_WAIT_TIMEOUT, child.wait()).await;
                let _ = child.kill().await;
                let _ = child.wait().await;
                let stderr_bytes = match stderr_task {
                    Some(task) => task.await.unwrap_or_default(),
                    None => Vec::new(),
                };
                remove_file_if_exists(temp_output_path).await;
                let excerpt = trim_stderr(&stderr_bytes);
                if excerpt.is_empty() {
                    fallback_err
                } else {
                    AppError::ExternalTool(format!("ffmpeg pipe failed: {excerpt}"))
                }
            }
            other => {
                other.abort_and_cleanup(temp_output_path).await;
                fallback_err
            }
        }
    }
}

async fn write_coalesced(
    handle: &DiskWriteHandle,
    buf: &mut Vec<u8>,
    offset: &mut u64,
    mut data: &[u8],
) -> Result<(), AppError> {
    while !data.is_empty() {
        let space = WRITE_COALESCE_SIZE.saturating_sub(buf.len());
        let take = space.min(data.len());
        buf.extend_from_slice(&data[..take]);
        data = &data[take..];
        if buf.len() >= WRITE_COALESCE_SIZE {
            let flush_len = buf.len() as u64;
            let to_flush = std::mem::replace(buf, handle.pool().acquire(WRITE_COALESCE_SIZE).await);
            handle.write_at(*offset, to_flush).await?;
            *offset = offset.saturating_add(flush_len);
        }
    }
    Ok(())
}

#[derive(Default)]
struct TrackProgressState {
    live_bytes: AtomicU64,
    completed_bytes: AtomicU64,
    completed_segs: AtomicU64,
    estimated_total: AtomicU64,
}

#[allow(clippy::too_many_arguments)]
pub async fn run_single_track(
    transport: &TransportPool,
    cfg: &ManifestRunnerConfig,
    ffmpeg_path: &str,
    headers: &HeaderMap,
    plan: TrackPlan,
    temp_output_path: &Path,
    final_output_path: &Path,
    cancel: CancelToken,
    on_progress: Option<ProgressCallback>,
    on_remux_start: Option<PhaseCallback>,
) -> Result<PathBuf, AppError> {
    if plan.segments.is_empty() {
        return Err(AppError::Download("manifest track has no segments".into()));
    }

    let key_cache = KeyCache::new();
    let total_segments = plan.segments.len();
    let state = Arc::new(TrackProgressState::default());

    let mut progress_task = on_progress.as_ref().map(|cb| {
        let cb = Arc::clone(cb);
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut estimator = SpeedEstimator::new();
            loop {
                ticker.tick().await;
                let dl = st.live_bytes.load(Ordering::Relaxed);
                let speed_bps = estimator.record(dl);
                let done = st.completed_segs.load(Ordering::Relaxed);
                let est_total = if done > 0 {
                    let done_bytes = st.completed_bytes.load(Ordering::Relaxed);
                    let scaled = (done_bytes as u128).saturating_mul(total_segments as u128)
                        / (done as u128);
                    Some((scaled.min(u64::MAX as u128) as u64).max(dl))
                } else {
                    None
                };
                cb(DownloadProgress {
                    downloaded_bytes: dl,
                    total_bytes: est_total,
                    speed_bps,
                });
            }
        })
    });

    let mut sink: Option<SingleSink> = None;
    let mut written_bytes = 0u64;

    let has_init = plan.init_segment.is_some();
    if let Some(init_spec) = plan.init_segment {
        let init_bytes = match fetch_and_decrypt_segment(
            transport,
            &key_cache,
            0,
            headers,
            &init_spec,
            cfg.max_retries,
            false,
            &cancel,
            Some(&state.live_bytes),
        )
        .await
        {
            Ok(b) => b,
            Err(err) => {
                abort_progress_task(&mut progress_task).await;
                return Err(err);
            }
        };

        let mut s = match SingleSink::init(
            true,
            &init_bytes,
            ffmpeg_path,
            temp_output_path,
            final_output_path,
        )
        .await
        {
            Ok(s) => s,
            Err(err) => {
                abort_progress_task(&mut progress_task).await;
                return Err(err);
            }
        };
        if let Err(err) = s.write_chunk(&init_bytes, &cancel).await {
            abort_progress_task(&mut progress_task).await;
            s.abort_and_cleanup(temp_output_path).await;
            return Err(err);
        }
        written_bytes = written_bytes.saturating_add(init_bytes.len() as u64);
        sink = Some(s);
    }

    let mut output = TrackOutput::Single {
        sink: &mut sink,
        has_init,
        ffmpeg_path,
        temp_output_path,
        final_output_path,
        written_bytes: &mut written_bytes,
    };

    let runner_res = run_sliding_window(
        transport,
        cfg,
        &key_cache,
        headers,
        Arc::new(plan.segments),
        cfg.concurrency,
        cfg.max_ready_bytes,
        !has_init,
        &cancel,
        Arc::clone(&state),
        &mut output,
    )
    .await;

    abort_progress_task(&mut progress_task).await;

    if let Err(err) = runner_res {
        if let Some(s) = sink.take() {
            s.abort_and_cleanup(temp_output_path).await;
        }
        return Err(err);
    }

    let Some(active_sink) = sink.take() else {
        return Err(AppError::Download("manifest had no segment data".into()));
    };

    if let Some(cb) = on_remux_start {
        cb();
    }

    match active_sink {
        SingleSink::Pipe {
            mut child,
            mut stdin,
            stderr_task,
        } => {
            if let Err(err) = stdin.flush().await {
                tracing::debug!("ffmpeg stdin flush error before EOF: {err}");
            }
            drop(stdin);

            wait_child_and_finalize(
                &mut child,
                stderr_task,
                PIPE_FINALIZE_TIMEOUT,
                temp_output_path,
                final_output_path,
                cancel,
                "HLS remux canceled",
                "ffmpeg pipe finalization",
            )
            .await?;
        }
        SingleSink::BufferedDisk {
            writer,
            handle,
            buf,
            offset,
            path,
        } => {
            if !buf.is_empty() {
                if let Err(err) = handle.write_at(offset, buf).await {
                    drop(handle);
                    writer.abort().await;
                    remove_file_if_exists(&path).await;
                    return Err(err);
                }
            } else {
                handle.pool().release(buf);
            }
            drop(handle);
            let final_len = written_bytes;
            if let Err(err) = writer.finish(final_len).await {
                remove_file_if_exists(&path).await;
                return Err(err);
            }

            let remux_args = vec![
                OsString::from("-y"),
                OsString::from("-hide_banner"),
                OsString::from("-loglevel"),
                OsString::from("error"),
                OsString::from("-i"),
                path.as_os_str().to_os_string(),
                OsString::from("-c"),
                OsString::from("copy"),
                temp_output_path.as_os_str().to_os_string(),
            ];
            let remux_res = run_ffmpeg_and_finalize(
                ffmpeg_path,
                &remux_args,
                temp_output_path,
                final_output_path,
                cancel,
            )
            .await;
            remove_file_if_exists(&path).await;
            remux_res?;
        }
    }

    if let Some(cb) = on_progress {
        let final_size = tokio::fs::metadata(final_output_path)
            .await
            .map(|m| m.len())
            .unwrap_or(written_bytes);
        cb(DownloadProgress {
            downloaded_bytes: final_size,
            total_bytes: Some(final_size),
            speed_bps: 0,
        });
    }

    Ok(final_output_path.to_path_buf())
}

#[allow(clippy::too_many_arguments)]
pub async fn run_split_tracks(
    transport: &TransportPool,
    cfg: &ManifestRunnerConfig,
    ffmpeg_path: &str,
    video_headers: &HeaderMap,
    audio_headers: &HeaderMap,
    video_plan: TrackPlan,
    audio_plan: TrackPlan,
    final_output_path: &Path,
    cancel: CancelToken,
    on_progress: Option<ProgressCallback>,
    on_remux_start: Option<PhaseCallback>,
) -> Result<PathBuf, AppError> {
    let video_temp = make_temp_output_path(final_output_path, "man_v").with_extension("raw");
    let audio_temp = make_temp_output_path(final_output_path, "man_a").with_extension("raw");
    remove_file_if_exists(&video_temp).await;
    remove_file_if_exists(&audio_temp).await;

    let key_cache = KeyCache::new();
    let v_state = Arc::new(TrackProgressState::default());
    let a_state = Arc::new(TrackProgressState::default());

    let mut progress_task = on_progress.as_ref().map(|cb| {
        let cb = Arc::clone(cb);
        let v_st = Arc::clone(&v_state);
        let a_st = Arc::clone(&a_state);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut estimator = SpeedEstimator::new();
            loop {
                ticker.tick().await;
                let v_dl = v_st.live_bytes.load(Ordering::Relaxed);
                let a_dl = a_st.live_bytes.load(Ordering::Relaxed);
                let v_tot = v_st.estimated_total.load(Ordering::Relaxed);
                let a_tot = a_st.estimated_total.load(Ordering::Relaxed);
                let total_dl = v_dl.saturating_add(a_dl);
                let est_total = if v_tot > 0 && a_tot > 0 {
                    Some(v_tot.saturating_add(a_tot))
                } else {
                    None
                };
                let speed_bps = estimator.record(total_dl);
                cb(DownloadProgress {
                    downloaded_bytes: total_dl,
                    total_bytes: est_total,
                    speed_bps,
                });
            }
        })
    });

    let dl_res = tokio::try_join!(
        write_track_to_disk(
            transport,
            cfg,
            &key_cache,
            video_headers,
            video_plan,
            &video_temp,
            cfg.split_video_concurrency,
            &cancel,
            Arc::clone(&v_state),
        ),
        write_track_to_disk(
            transport,
            cfg,
            &key_cache,
            audio_headers,
            audio_plan,
            &audio_temp,
            cfg.split_audio_concurrency,
            &cancel,
            Arc::clone(&a_state),
        ),
    );

    abort_progress_task(&mut progress_task).await;

    if let Err(err) = dl_res {
        remove_file_if_exists(&video_temp).await;
        remove_file_if_exists(&audio_temp).await;
        return Err(err);
    }

    if cancel.is_canceled() {
        remove_file_if_exists(&video_temp).await;
        remove_file_if_exists(&audio_temp).await;
        return Err(AppError::Canceled("manifest download canceled".into()));
    }

    if let Some(cb) = on_remux_start {
        cb();
    }

    let remux_res = remux_lossless(
        ffmpeg_path,
        RemuxRequest {
            video_path: video_temp.clone(),
            audio_path: audio_temp.clone(),
            output_path: final_output_path.to_path_buf(),
            delete_inputs: true,
            video_codec: None,
        },
        cancel,
    )
    .await;

    if let Err(err) = remux_res {
        remove_file_if_exists(&video_temp).await;
        remove_file_if_exists(&audio_temp).await;
        return Err(err);
    }

    if let Some(cb) = on_progress {
        let final_size = tokio::fs::metadata(final_output_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        cb(DownloadProgress {
            downloaded_bytes: final_size,
            total_bytes: Some(final_size),
            speed_bps: 0,
        });
    }

    remux_res
}

#[allow(clippy::too_many_arguments)]
async fn write_track_to_disk(
    transport: &TransportPool,
    cfg: &ManifestRunnerConfig,
    key_cache: &KeyCache,
    headers: &HeaderMap,
    plan: TrackPlan,
    dest_path: &Path,
    concurrency: usize,
    cancel: &CancelToken,
    state: Arc<TrackProgressState>,
) -> Result<u64, AppError> {
    let writer = CoalescedDiskWriter::create(dest_path, None, false).await?;
    let handle = writer.handle();
    let mut buf = handle.pool().acquire(WRITE_COALESCE_SIZE).await;
    let mut offset = 0u64;

    let has_init = plan.init_segment.is_some();
    if let Some(init_spec) = plan.init_segment {
        let init_bytes = match fetch_and_decrypt_segment(
            transport,
            key_cache,
            0,
            headers,
            &init_spec,
            cfg.max_retries,
            false,
            cancel,
            Some(&state.live_bytes),
        )
        .await
        {
            Ok(b) => b,
            Err(err) => {
                handle.pool().release(buf);
                drop(handle);
                writer.abort().await;
                return Err(err);
            }
        };
        if let Err(err) = write_coalesced(&handle, &mut buf, &mut offset, &init_bytes).await {
            handle.pool().release(buf);
            drop(handle);
            writer.abort().await;
            return Err(err);
        }
    }

    let mut output = TrackOutput::Disk {
        handle: &handle,
        buf: &mut buf,
        offset: &mut offset,
    };

    let runner_res = run_sliding_window(
        transport,
        cfg,
        key_cache,
        headers,
        Arc::new(plan.segments),
        concurrency,
        cfg.split_max_ready_bytes,
        !has_init,
        cancel,
        Arc::clone(&state),
        &mut output,
    )
    .await;

    if let Err(err) = runner_res {
        handle.pool().release(buf);
        drop(handle);
        writer.abort().await;
        return Err(err);
    }

    if !buf.is_empty() {
        let tail_len = buf.len() as u64;
        if let Err(err) = handle.write_at(offset, buf).await {
            drop(handle);
            writer.abort().await;
            return Err(err);
        }
        offset = offset.saturating_add(tail_len);
    } else {
        handle.pool().release(buf);
    }
    drop(handle);
    writer.finish(offset).await?;
    Ok(offset)
}

enum TrackOutput<'a> {
    Single {
        sink: &'a mut Option<SingleSink>,
        has_init: bool,
        ffmpeg_path: &'a str,
        temp_output_path: &'a Path,
        final_output_path: &'a Path,
        written_bytes: &'a mut u64,
    },
    Disk {
        handle: &'a DiskWriteHandle,
        buf: &'a mut Vec<u8>,
        offset: &'a mut u64,
    },
}

impl TrackOutput<'_> {
    async fn push(&mut self, clean: &[u8], cancel: &CancelToken) -> Result<(), AppError> {
        match self {
            Self::Single {
                sink,
                has_init,
                ffmpeg_path,
                temp_output_path,
                final_output_path,
                written_bytes,
            } => {
                if sink.is_none() {
                    **sink = Some(
                        SingleSink::init(
                            *has_init,
                            clean,
                            ffmpeg_path,
                            temp_output_path,
                            final_output_path,
                        )
                        .await?,
                    );
                }
                let active = sink.as_mut().expect("sink initialized");
                if let Err(err) = active.write_chunk(clean, cancel).await {
                    if let Some(s) = sink.take() {
                        if matches!(err, AppError::Canceled(_)) {
                            s.abort_and_cleanup(temp_output_path).await;
                            return Err(err);
                        }
                        return Err(s.pipe_error_detail(temp_output_path, err).await);
                    }
                    return Err(err);
                }
                **written_bytes = written_bytes.saturating_add(clean.len() as u64);
                Ok(())
            }
            Self::Disk {
                handle,
                buf,
                offset,
            } => write_coalesced(handle, buf, offset, clean).await,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_sliding_window(
    transport: &TransportPool,
    cfg: &ManifestRunnerConfig,
    key_cache: &KeyCache,
    headers: &HeaderMap,
    segments: Arc<Vec<SegmentSpec>>,
    concurrency: usize,
    max_ready_bytes: usize,
    strip_ts_prefix: bool,
    cancel: &CancelToken,
    state: Arc<TrackProgressState>,
    output: &mut TrackOutput<'_>,
) -> Result<(), AppError> {
    let total_segments = segments.len();
    let max_conc = concurrency.max(1);
    let mut join_set: JoinSet<Result<SegmentResult, (usize, bool, AppError)>> = JoinSet::new();
    let mut ready: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let mut inflight_started: HashMap<usize, Instant> = HashMap::new();
    let mut hedged_indices: HashSet<usize> = HashSet::new();
    let mut inflight_counts: HashMap<usize, usize> = HashMap::new();
    let mut latency = LatencyTracker::new();
    let mut ready_bytes = 0usize;
    let mut next_to_spawn = 0usize;
    let mut next_to_write = 0usize;
    let mut hedge_ticker = tokio::time::interval(HEDGE_TICK);
    hedge_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    while next_to_write < total_segments {
        if cancel.is_canceled() {
            abort_join_set(&mut join_set).await;
            return Err(AppError::Canceled("manifest download canceled".into()));
        }

        while next_to_spawn < total_segments
            && join_set.len() < max_conc
            && next_to_spawn < next_to_write + cfg.window_ahead
            && (ready_bytes < max_ready_bytes || next_to_spawn == next_to_write)
        {
            let permit: Option<OwnedSemaphorePermit> = match cfg.global_permits {
                Some(ref sem) if !inflight_started.is_empty() => {
                    match Arc::clone(sem).try_acquire_owned() {
                        Ok(p) => Some(p),
                        Err(_) => break,
                    }
                }
                _ => None,
            };

            let idx = next_to_spawn;
            next_to_spawn += 1;
            inflight_started.insert(idx, Instant::now());
            *inflight_counts.entry(idx).or_insert(0) += 1;

            let transport = transport.clone();
            let key_cache = key_cache.clone();
            let headers = headers.clone();
            let spec = segments[idx].clone();
            let cancel = cancel.clone();
            let max_retries = cfg.max_retries;
            let state_for_seg = Arc::clone(&state);
            let seg_start = Instant::now();

            join_set.spawn(async move {
                let _permit = permit;
                match fetch_and_decrypt_segment(
                    &transport,
                    &key_cache,
                    idx,
                    &headers,
                    &spec,
                    max_retries,
                    false,
                    &cancel,
                    Some(&state_for_seg.live_bytes),
                )
                .await
                {
                    Ok(bytes) => Ok(SegmentResult {
                        idx,
                        bytes,
                        elapsed: seg_start.elapsed(),
                        is_hedge: false,
                    }),
                    Err(err) => Err((idx, false, err)),
                }
            });
        }

        let joined = tokio::select! {
            _ = cancel.cancelled() => {
                abort_join_set(&mut join_set).await;
                return Err(AppError::Canceled("manifest download canceled".into()));
            }
            _ = hedge_ticker.tick() => {
                // Hedged Anti-HoL Retry: if `next_to_write` has been stalling, fire one duplicate on retry_http1.
                if let Some(&started) = inflight_started.get(&next_to_write)
                    && !hedged_indices.contains(&next_to_write)
                    && !ready.contains_key(&next_to_write)
                {
                    let threshold = latency.hedge_threshold(cfg.hedge_min_delay);
                    if started.elapsed() >= threshold {
                        let idx = next_to_write;
                        hedged_indices.insert(idx);
                        *inflight_counts.entry(idx).or_insert(0) += 1;

                        let transport = transport.clone();
                        let key_cache = key_cache.clone();
                        let headers = headers.clone();
                        let spec = segments[idx].clone();
                        let cancel = cancel.clone();
                        let max_retries = cfg.max_retries;
                        let seg_start = Instant::now();
                        tracing::debug!(idx, elapsed_ms = started.elapsed().as_millis() as u64, "firing hedged anti-HoL segment request");
                        join_set.spawn(async move {
                            match fetch_and_decrypt_segment(
                                &transport,
                                &key_cache,
                                idx,
                                &headers,
                                &spec,
                                max_retries,
                                true,
                                &cancel,
                                None,
                            )
                            .await
                            {
                                Ok(bytes) => Ok(SegmentResult {
                                    idx,
                                    bytes,
                                    elapsed: seg_start.elapsed(),
                                    is_hedge: true,
                                }),
                                Err(err) => Err((idx, true, err)),
                            }
                        });
                    }
                }
                continue;
            }
            next = join_set.join_next() => match next {
                Some(res) => res,
                None => break,
            }
        };

        let seg_res = match joined {
            Ok(Ok(ok)) => ok,
            Ok(Err((idx, _is_hedge, err))) => {
                if let Some(c) = inflight_counts.get_mut(&idx) {
                    *c = c.saturating_sub(1);
                }
                let remaining_attempts = inflight_counts.get(&idx).copied().unwrap_or(0);
                // Ignore a failed duplicate if the sibling request for the same segment is still running or already succeeded!
                if idx < next_to_write || ready.contains_key(&idx) || remaining_attempts > 0 {
                    continue;
                }
                abort_join_set(&mut join_set).await;
                return Err(err);
            }
            Err(join_err) => {
                abort_join_set(&mut join_set).await;
                return Err(AppError::Download(format!(
                    "manifest segment task failed: {join_err}"
                )));
            }
        };

        if let Some(c) = inflight_counts.get_mut(&seg_res.idx) {
            *c = c.saturating_sub(1);
        }
        inflight_started.remove(&seg_res.idx);

        // Discard duplicate completion if segment already arrived or was written.
        if seg_res.idx < next_to_write || ready.contains_key(&seg_res.idx) {
            continue;
        }

        if !seg_res.is_hedge {
            latency.record(seg_res.elapsed);
        } else {
            // Hedged requests do not stream into `live_bytes` to avoid double counting.
            state
                .live_bytes
                .fetch_add(seg_res.bytes.len() as u64, Ordering::Relaxed);
        }
        let seg_len = seg_res.bytes.len() as u64;
        state.completed_segs.fetch_add(1, Ordering::Relaxed);
        state.completed_bytes.fetch_add(seg_len, Ordering::Relaxed);
        let done_segs = state.completed_segs.load(Ordering::Relaxed);
        let done_bytes = state.completed_bytes.load(Ordering::Relaxed);
        let est = (done_bytes as u128).saturating_mul(total_segments as u128)
            / (done_segs.max(1) as u128);
        state
            .estimated_total
            .store(est.min(u64::MAX as u128) as u64, Ordering::Relaxed);

        ready_bytes = ready_bytes.saturating_add(seg_res.bytes.len());
        ready.insert(seg_res.idx, seg_res.bytes);

        while let Some(seg_bytes) = ready.remove(&next_to_write) {
            ready_bytes = ready_bytes.saturating_sub(seg_bytes.len());
            let clean = if strip_ts_prefix {
                strip_disguised_ts_prefix(&seg_bytes)
            } else {
                &seg_bytes
            };
            if let Err(err) = output.push(clean, cancel).await {
                abort_join_set(&mut join_set).await;
                return Err(err);
            }
            next_to_write += 1;
        }
    }

    if next_to_write != total_segments {
        abort_join_set(&mut join_set).await;
        return Err(AppError::Download(format!(
            "manifest download incomplete: wrote {next_to_write}/{total_segments} segments"
        )));
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn fetch_and_decrypt_segment(
    transport: &TransportPool,
    key_cache: &KeyCache,
    shard_hint: usize,
    headers: &HeaderMap,
    spec: &SegmentSpec,
    max_retries: usize,
    force_retry_client: bool,
    cancel: &CancelToken,
    live_bytes: Option<&AtomicU64>,
) -> Result<Vec<u8>, AppError> {
    let mut raw = fetch_raw_segment(
        transport,
        shard_hint,
        headers,
        spec,
        max_retries,
        force_retry_client,
        cancel,
        live_bytes,
    )
    .await?;

    match spec.encryption {
        Some(ref enc) => {
            let key = key_cache
                .get_or_fetch(transport, headers, &enc.uri, max_retries, cancel)
                .await?;
            let iv = enc
                .iv
                .unwrap_or_else(|| iv_from_media_sequence(spec.sequence));
            decrypt_aes128_cbc_in_place(&key, &iv, &mut raw)?;
            Ok(raw)
        }
        None => Ok(raw),
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch_raw_segment(
    transport: &TransportPool,
    shard_hint: usize,
    headers: &HeaderMap,
    spec: &SegmentSpec,
    max_retries: usize,
    force_retry_client: bool,
    cancel: &CancelToken,
    live_bytes: Option<&AtomicU64>,
) -> Result<Vec<u8>, AppError> {
    let mut last_err = String::new();
    let mut use_retry_client = force_retry_client;
    let mut pending_retry_after: Option<Duration> = None;
    let host = safe_url_host(&spec.url);

    for attempt in 0..=max_retries {
        if cancel.is_canceled() {
            return Err(AppError::Canceled("manifest download canceled".into()));
        }
        if attempt > 0 {
            sleep_retry_backoff(attempt, pending_retry_after.take(), cancel).await?;
        }

        let mut req_headers = headers.clone();
        if let Some(br) = spec.byte_range {
            if br.length == 0 {
                return Ok(Vec::new());
            }
            let end = br.offset.saturating_add(br.length - 1);
            let rv = format!("bytes={}-{end}", br.offset);
            if let Ok(val) = HeaderValue::from_str(&rv) {
                req_headers.insert(RANGE, val);
            }
        }

        if !use_retry_client
            && spec.url.starts_with("https://")
            && let (Some(h3_port), Some(h3)) = (transport.h3_port_for(host), transport.http3_pool())
        {
            match h3
                .fetch_get(
                    &spec.url,
                    h3_port,
                    &req_headers,
                    shard_hint,
                    spec.byte_range.map(|b| b.length),
                    FETCH_READ_TIMEOUT,
                    SEGMENT_BODY_MAX_DURATION,
                    cancel,
                    live_bytes,
                )
                .await?
            {
                H3FetchOutcome::Body { bytes, headers } => {
                    transport.observe_alt_svc(host, &headers);
                    transport.record_h3_success(host);
                    return Ok(bytes);
                }
                H3FetchOutcome::RetryableStatus {
                    status,
                    retry_after,
                } => {
                    pending_retry_after = retry_after;
                    last_err = format!("segment HTTP/3 {status}");
                    tracing::warn!(host, attempt = attempt + 1, %status, "manifest segment retryable HTTP/3 status");
                    continue;
                }
                H3FetchOutcome::FatalStatus { status } => {
                    if spec.byte_range.is_some() && status != StatusCode::PARTIAL_CONTENT {
                        return Err(AppError::Download(format!(
                            "expected HTTP 206 for byte-range manifest segment, got {status}"
                        )));
                    }
                    return Err(AppError::Download(format!(
                        "manifest segment returned HTTP {status}"
                    )));
                }
                H3FetchOutcome::FallbackToTcp(reason) => {
                    if reason != "redirect" {
                        transport.record_h3_failure(host);
                    }
                    tracing::debug!(host, %reason, "HTTP/3 fell back to TCP/H2");
                }
            }
        }

        let client = if use_retry_client {
            transport.retry_client()
        } else {
            transport.manifest_client_for(host, shard_hint)
        };

        let send_fut = client.get(&spec.url).headers(req_headers).send();
        let resp = match tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::Canceled("manifest download canceled".into())),
            res = tokio::time::timeout(FETCH_READ_TIMEOUT, send_fut) => res,
        } {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                last_err = format!("segment request error: {err}");
                if !use_retry_client {
                    transport.record_h2_failure(host);
                    use_retry_client = true;
                }
                tracing::warn!(host, attempt = attempt + 1, "{last_err}");
                continue;
            }
            Err(_) => {
                last_err = "segment request timed out".into();
                if !use_retry_client {
                    transport.record_h2_failure(host);
                }
                use_retry_client = true;
                tracing::warn!(host, attempt = attempt + 1, "{last_err}");
                continue;
            }
        };

        let status = resp.status();
        let version = resp.version();
        transport.observe_alt_svc(host, resp.headers());
        if status == StatusCode::REQUEST_TIMEOUT
            || status == StatusCode::TOO_MANY_REQUESTS
            || status.is_server_error()
        {
            pending_retry_after = parse_retry_after(resp.headers());
            last_err = format!("segment HTTP {status}");
            tracing::warn!(host, attempt = attempt + 1, ?version, %status, "manifest segment retryable status");
            continue;
        }
        if spec.byte_range.is_some() && status != StatusCode::PARTIAL_CONTENT {
            return Err(AppError::Download(format!(
                "expected HTTP 206 for byte-range manifest segment, got {status}"
            )));
        }
        if !status.is_success() {
            return Err(AppError::Download(format!(
                "manifest segment returned HTTP {status}"
            )));
        }

        let expected_len = spec
            .byte_range
            .map(|br| br.length)
            .or_else(|| resp.content_length());
        let initial_cap = expected_len.unwrap_or(0).min(MAX_PREALLOC_SEGMENT_BYTES) as usize;
        let mut buf = Vec::with_capacity(initial_cap);
        let mut attempt_bytes = 0u64;
        let body_deadline = Instant::now() + SEGMENT_BODY_MAX_DURATION;
        let mut resp = resp;

        let body_err: Option<String> = loop {
            let now = Instant::now();
            if now >= body_deadline {
                break Some("segment body exceeded max duration".into());
            }
            let chunk_timeout = FETCH_READ_TIMEOUT.min(body_deadline.saturating_duration_since(now));
            let chunk_res = tokio::select! {
                _ = cancel.cancelled() => {
                    if let Some(counter) = live_bytes {
                        subtract_atomic(counter, attempt_bytes);
                    }
                    return Err(AppError::Canceled("manifest download canceled".into()));
                }
                res = tokio::time::timeout(chunk_timeout, resp.chunk()) => res,
            };

            match chunk_res {
                Ok(Ok(Some(chunk))) => {
                    let chunk_len = chunk.len() as u64;
                    buf.extend_from_slice(&chunk);
                    attempt_bytes = attempt_bytes.saturating_add(chunk_len);
                    if let Some(counter) = live_bytes {
                        counter.fetch_add(chunk_len, Ordering::Relaxed);
                    }
                }
                Ok(Ok(None)) => {
                    if let Some(expected) = expected_len
                        && attempt_bytes != expected
                    {
                        break Some(format!(
                            "segment body truncated: expected {expected} bytes, got {attempt_bytes}"
                        ));
                    }
                    break None;
                }
                Ok(Err(err)) => break Some(format!("segment body error: {err}")),
                Err(_) => break Some("segment body timed out".into()),
            }
        };

        if let Some(err_msg) = body_err {
            if let Some(counter) = live_bytes {
                subtract_atomic(counter, attempt_bytes);
            }
            if !use_retry_client && version == reqwest::Version::HTTP_2 {
                transport.record_h2_failure(host);
            }
            use_retry_client = true;
            last_err = err_msg;
            tracing::warn!(host, attempt = attempt + 1, ?version, "{last_err}; retrying");
            continue;
        }

        if !use_retry_client && version == reqwest::Version::HTTP_2 {
            transport.record_h2_success(host);
        }
        return Ok(buf);
    }

    Err(AppError::Download(format!(
        "manifest segment failed after {} attempts: {last_err}",
        max_retries + 1
    )))
}

enum WaitOutcome {
    Canceled,
    TimedOut,
    Finished(std::io::Result<std::process::ExitStatus>),
}

#[allow(clippy::too_many_arguments)]
async fn wait_child_and_finalize(
    child: &mut Child,
    stderr_task: Option<JoinHandle<Vec<u8>>>,
    timeout: Duration,
    temp_output_path: &Path,
    final_output_path: &Path,
    cancel: CancelToken,
    cancel_msg: &str,
    timeout_label: &str,
) -> Result<(), AppError> {
    let outcome = tokio::select! {
        _ = cancel.cancelled() => WaitOutcome::Canceled,
        res = tokio::time::timeout(timeout, child.wait()) => match res {
            Ok(status_res) => WaitOutcome::Finished(status_res),
            Err(_) => WaitOutcome::TimedOut,
        },
    };

    match outcome {
        WaitOutcome::Canceled => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(task) = stderr_task {
                task.abort();
                let _ = task.await;
            }
            remove_file_if_exists(temp_output_path).await;
            return Err(AppError::Canceled(cancel_msg.into()));
        }
        WaitOutcome::TimedOut => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(task) = stderr_task {
                task.abort();
                let _ = task.await;
            }
            remove_file_if_exists(temp_output_path).await;
            return Err(AppError::ExternalTool(format!(
                "{timeout_label} timed out after {}s",
                timeout.as_secs()
            )));
        }
        WaitOutcome::Finished(Ok(status)) => {
            let stderr_bytes = match stderr_task {
                Some(task) => task.await.unwrap_or_default(),
                None => Vec::new(),
            };
            if !status.success() {
                remove_file_if_exists(temp_output_path).await;
                let excerpt = trim_stderr(&stderr_bytes);
                let detail = if excerpt.is_empty() {
                    format!("ffmpeg exited with status {status}")
                } else {
                    format!("ffmpeg exited with status {status}: {excerpt}")
                };
                return Err(AppError::ExternalTool(detail));
            }
        }
        WaitOutcome::Finished(Err(err)) => {
            if let Some(task) = stderr_task {
                task.abort();
                let _ = task.await;
            }
            remove_file_if_exists(temp_output_path).await;
            return Err(AppError::ExternalTool(format!(
                "failed waiting for ffmpeg: {err}"
            )));
        }
    }

    finalize_output_file(temp_output_path, final_output_path).await
}

pub async fn run_ffmpeg_and_finalize(
    ffmpeg_path: &str,
    args: &[OsString],
    temp_output_path: &Path,
    final_output_path: &Path,
    cancel: CancelToken,
) -> Result<PathBuf, AppError> {
    let mut child = match crate::tools::new_background_command(ffmpeg_path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            remove_file_if_exists(temp_output_path).await;
            return Err(AppError::ExternalTool(format!(
                "failed to spawn ffmpeg '{ffmpeg_path}': {err}"
            )));
        }
    };

    let stderr_task = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf).await;
            buf
        })
    });

    wait_child_and_finalize(
        &mut child,
        stderr_task,
        MANIFEST_FFMPEG_TIMEOUT,
        temp_output_path,
        final_output_path,
        cancel,
        "manifest download canceled",
        "ffmpeg manifest download",
    )
    .await?;

    Ok(final_output_path.to_path_buf())
}

async fn finalize_output_file(
    temp_output_path: &Path,
    final_output_path: &Path,
) -> Result<(), AppError> {
    match tokio::fs::remove_file(final_output_path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            remove_file_if_exists(temp_output_path).await;
            return Err(AppError::ExternalTool(format!(
                "failed to replace existing output file: {err}"
            )));
        }
    }

    if let Err(err) = tokio::fs::rename(temp_output_path, final_output_path).await {
        remove_file_if_exists(temp_output_path).await;
        return Err(AppError::ExternalTool(format!(
            "failed to finalize manifest output file: {err}"
        )));
    }

    Ok(())
}

async fn abort_join_set<T: 'static>(join_set: &mut JoinSet<T>) {
    join_set.abort_all();
    while join_set.join_next().await.is_some() {}
}

async fn abort_progress_task<T>(task_opt: &mut Option<JoinHandle<T>>) {
    if let Some(task) = task_opt.take() {
        task.abort();
        let _ = task.await;
    }
}

fn subtract_atomic(counter: &AtomicU64, amount: u64) {
    if amount == 0 {
        return;
    }
    let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
        Some(cur.saturating_sub(amount))
    });
}

pub fn make_temp_output_path(output_path: &Path, tag: &str) -> PathBuf {
    let parent = output_path.parent().unwrap_or_else(|| Path::new(""));
    let stem = output_path
        .file_stem()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| OsString::from("output"));
    let ext = output_path
        .extension()
        .filter(|e| !e.is_empty())
        .map(|e| e.to_os_string())
        .unwrap_or_else(|| OsString::from("mp4"));

    let mut filename = stem;
    filename.push(format!(".{tag}."));
    filename.push(ext);
    parent.join(filename)
}

fn trim_stderr(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_STDERR_CHARS {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(MAX_STDERR_CHARS).collect()
    }
}

pub async fn remove_file_if_exists(path: &Path) {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }
}
