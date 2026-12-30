use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use serde::Deserialize;
use serde::Serialize;
use tokio::sync::Semaphore;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::core::cancel::CancelHandle;
use crate::core::cancel::CancelToken;
use crate::core::cancel::cancel_pair;
use crate::core::error::AppError;
use crate::core::models::DirectMediaItem;
use crate::core::models::Job;
use crate::core::models::JobLane;
use crate::core::models::JobPatch;
use crate::core::models::JobStatus;
use crate::core::models::MediaKind;
use crate::core::models::NewJobRecord;
use crate::core::models::detect_platform;
use crate::downloaders::DownloadRequest;
use crate::downloaders::ManifestDownloadRequest;
use crate::downloaders::ProgressCallback;
use crate::downloaders::RemuxRequest;
use crate::downloaders::SegmentedDownloader;
use crate::downloaders::download_manifest_via_ffmpeg;
use crate::downloaders::remux_lossless;
use crate::extractors::CookieItem;
use crate::extractors::ExtractedMedia;
use crate::extractors::ExtractedTrack;
use crate::extractors::ExtractionResult;
use crate::extractors::TrackDelivery;
use crate::extractors::build_cookie_header_for_url;
use crate::extractors::extract_direct;
use crate::extractors::extract_with_gallery_dl;
use crate::extractors::extract_with_ytdlp;
use crate::storage::SqliteStore;

const EVENT_CHANNEL_CAPACITY: usize = 256;
const BROADCAST_INTERVAL: Duration = Duration::from_millis(250);
const PERSIST_INTERVAL: Duration = Duration::from_secs(1);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(25);
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobEvent {
    Snapshot { jobs: Vec<Job> },
    JobCreated { job: Job },
    JobUpdated { job: Job },
    JobDeleted { id: Uuid },
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateJobInput {
    pub source_url: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub direct_items: Option<Vec<DirectMediaItem>>,
    #[serde(default)]
    pub cookies: Option<Vec<CookieItem>>,
}

#[derive(Clone)]
pub struct JobManager {
    inner: Arc<JobManagerInner>,
}

struct ActiveRun {
    run_id: Uuid,
    cancel: CancelHandle,
}

struct JobManagerInner {
    config: AppConfig,
    store: SqliteStore,
    downloader: SegmentedDownloader,
    semaphore: Arc<Semaphore>,
    active_runs: Arc<Mutex<HashMap<Uuid, ActiveRun>>>,
    events_tx: broadcast::Sender<JobEvent>,
}

struct ActiveCancelGuard {
    job_id: Uuid,
    run_id: Uuid,
    active_runs: Arc<Mutex<HashMap<Uuid, ActiveRun>>>,
}

impl Drop for ActiveCancelGuard {
    fn drop(&mut self) {
        let mut guard = self.active_runs.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .get(&self.job_id)
            .is_some_and(|entry| entry.run_id == self.run_id)
        {
            guard.remove(&self.job_id);
        }
    }
}

struct TrackProgressAtomics {
    downloaded: AtomicU64,
    total: AtomicU64,
    speed: AtomicU64,
}

impl TrackProgressAtomics {
    fn new() -> Self {
        Self {
            downloaded: AtomicU64::new(0),
            total: AtomicU64::new(0),
            speed: AtomicU64::new(0),
        }
    }

    fn callback(self: &Arc<Self>) -> ProgressCallback {
        let atomics = Arc::clone(self);
        Arc::new(move |progress| {
            atomics
                .downloaded
                .store(progress.downloaded_bytes, Ordering::Relaxed);
            if let Some(total) = progress.total_bytes {
                atomics.total.store(total, Ordering::Relaxed);
            }
            atomics.speed.store(progress.speed_bps, Ordering::Relaxed);
        })
    }
}

impl JobManager {
    pub fn new(
        config: AppConfig,
        store: SqliteStore,
        downloader: SegmentedDownloader,
        max_concurrent: usize,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(JobManagerInner {
                config,
                store,
                downloader,
                semaphore: Arc::new(Semaphore::new(max_concurrent.max(1))),
                active_runs: Arc::new(Mutex::new(HashMap::new())),
                events_tx,
            }),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<JobEvent> {
        self.inner.events_tx.subscribe()
    }

    pub async fn list_jobs(&self, limit: usize, offset: usize) -> Result<Vec<Job>, AppError> {
        self.inner.store.list_jobs(limit, offset).await
    }

    pub async fn list_terminal_jobs_with_outputs(&self) -> Result<Vec<Job>, AppError> {
        self.inner.store.list_terminal_jobs_with_outputs().await
    }

    pub async fn clear_job_outputs(&self, id: Uuid) -> Result<Option<Job>, AppError> {
        match self
            .inner
            .store
            .update_job(
                id,
                JobPatch {
                    output_paths: Some(Vec::new()),
                    ..JobPatch::default()
                },
            )
            .await
        {
            Ok(updated) => {
                self.broadcast(JobEvent::JobUpdated {
                    job: updated.clone(),
                });
                Ok(Some(updated))
            }
            Err(AppError::NotFound(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub async fn get_job(&self, id: Uuid) -> Result<Job, AppError> {
        self.inner
            .store
            .get_job(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("job {id} not found")))
    }

    pub async fn submit_job(&self, input: CreateJobInput) -> Result<Job, AppError> {
        let source_url = input.source_url.trim().to_owned();
        if !(source_url.starts_with("http://") || source_url.starts_with("https://")) {
            return Err(AppError::BadRequest(
                "source_url must start with http:// or https://".to_owned(),
            ));
        }

        let has_direct_items = input.direct_items.as_ref().is_some_and(|v| !v.is_empty());
        let (lane, pre_extracted) = if has_direct_items {
            let items = input.direct_items.unwrap_or_default();
            let extracted = extract_direct(&source_url, input.title.clone(), items)?;
            (JobLane::Direct, Some(extracted))
        } else {
            (JobLane::Server, None)
        };

        let platform = detect_platform(&source_url);
        let media_kind = pre_extracted
            .as_ref()
            .map(|r| r.media_kind)
            .unwrap_or(MediaKind::Unknown);
        let title = pre_extracted
            .as_ref()
            .and_then(|r| r.title.clone())
            .or(input.title);

        let record = NewJobRecord {
            id: Uuid::new_v4(),
            source_url,
            platform,
            lane,
            media_kind,
            title,
        };

        let job = self.inner.store.insert_job(record).await?;
        let run_id = Uuid::new_v4();
        let (handle, token) = cancel_pair();
        self.register_run(job.id, run_id, handle);
        self.broadcast(JobEvent::JobCreated { job: job.clone() });

        let cookies = input.cookies;
        let inner = Arc::clone(&self.inner);
        let job_snapshot = job.clone();
        tokio::spawn(async move {
            run_job(inner, job_snapshot, pre_extracted, cookies, run_id, token).await;
        });

        Ok(job)
    }

    pub async fn cancel_job(&self, id: Uuid) -> Result<Job, AppError> {
        let job = self.get_job(id).await?;
        if is_terminal(job.status) {
            return Ok(job);
        }

        self.trigger_cancel(id);
        let updated = self
            .inner
            .store
            .update_job(
                id,
                JobPatch {
                    status: Some(JobStatus::Canceled),
                    speed_bps: Some(0),
                    error_message: Some(None),
                    ..JobPatch::default()
                },
            )
            .await?;
        self.broadcast(JobEvent::JobUpdated {
            job: updated.clone(),
        });
        Ok(updated)
    }

    pub async fn retry_job(&self, id: Uuid) -> Result<Job, AppError> {
        let job = self.get_job(id).await?;
        if !matches!(job.status, JobStatus::Failed | JobStatus::Canceled) {
            return Err(AppError::BadRequest(
                "only failed or canceled jobs can be retried".to_owned(),
            ));
        }
        if job.lane != JobLane::Server {
            return Err(AppError::BadRequest(
                "only server lane jobs can be retried".to_owned(),
            ));
        }

        let updated = self
            .inner
            .store
            .update_job(
                id,
                JobPatch {
                    status: Some(JobStatus::Queued),
                    progress_percent: Some(0.0),
                    downloaded_bytes: Some(0),
                    total_bytes: Some(None),
                    speed_bps: Some(0),
                    output_paths: Some(Vec::new()),
                    error_message: Some(None),
                    ..JobPatch::default()
                },
            )
            .await?;

        let run_id = Uuid::new_v4();
        let (handle, token) = cancel_pair();
        if let Some(prev) = self.register_run(id, run_id, handle) {
            prev.cancel.cancel();
        }
        self.broadcast(JobEvent::JobUpdated {
            job: updated.clone(),
        });

        let inner = Arc::clone(&self.inner);
        let job_snapshot = updated.clone();
        tokio::spawn(async move {
            run_job(inner, job_snapshot, None, None, run_id, token).await;
        });

        Ok(updated)
    }

    pub async fn delete_job(&self, id: Uuid, delete_files: bool) -> Result<(), AppError> {
        let job = self.get_job(id).await?;

        if let Some(run) = self.remove_run(id) {
            run.cancel.cancel();
        }

        if delete_files {
            delete_job_files(&self.inner.config.download_dir, &job.output_paths).await;
        }

        self.inner.store.delete_job(id).await?;
        self.broadcast(JobEvent::JobDeleted { id });
        Ok(())
    }

    pub async fn shutdown(&self) {
        {
            let guard = self
                .inner
                .active_runs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for entry in guard.values() {
                entry.cancel.cancel();
            }
        }

        let deadline = Instant::now() + SHUTDOWN_WAIT_TIMEOUT;
        while Instant::now() < deadline {
            let empty = {
                let guard = self
                    .inner
                    .active_runs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.is_empty()
            };
            if empty {
                break;
            }
            tokio::time::sleep(SHUTDOWN_POLL_INTERVAL).await;
        }

        let leftover: Vec<ActiveRun> = {
            let mut guard = self
                .inner
                .active_runs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.drain().map(|(_, run)| run).collect()
        };
        for run in leftover {
            run.cancel.cancel();
        }

        cleanup_temp_artifacts(&self.inner.config.download_dir).await;
    }

    fn register_run(&self, id: Uuid, run_id: Uuid, cancel: CancelHandle) -> Option<ActiveRun> {
        let mut guard = self
            .inner
            .active_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.insert(id, ActiveRun { run_id, cancel })
    }

    fn trigger_cancel(&self, id: Uuid) {
        let guard = self
            .inner
            .active_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get(&id) {
            entry.cancel.cancel();
        }
    }

    fn remove_run(&self, id: Uuid) -> Option<ActiveRun> {
        let mut guard = self
            .inner
            .active_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.remove(&id)
    }

    fn broadcast(&self, event: JobEvent) {
        let _ = self.inner.events_tx.send(event);
    }
}

fn is_current_run(inner: &JobManagerInner, job_id: Uuid, run_id: Uuid) -> bool {
    let guard = inner.active_runs.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get(&job_id)
        .is_some_and(|entry| entry.run_id == run_id)
}

async fn run_job(
    inner: Arc<JobManagerInner>,
    mut job: Job,
    pre_extracted: Option<ExtractionResult>,
    cookies: Option<Vec<CookieItem>>,
    run_id: Uuid,
    cancel: CancelToken,
) {
    let _guard = ActiveCancelGuard {
        job_id: job.id,
        run_id,
        active_runs: Arc::clone(&inner.active_runs),
    };

    let _permit = tokio::select! {
        _ = cancel.cancelled() => {
            mark_canceled(&inner, job.id, run_id).await;
            return;
        }
        permit = Arc::clone(&inner.semaphore).acquire_owned() => match permit {
            Ok(permit) => permit,
            Err(_) => {
                mark_failed(&inner, job.id, run_id, "worker queue semaphore closed".to_owned()).await;
                return;
            }
        },
    };

    if cancel.is_canceled() {
        mark_canceled(&inner, job.id, run_id).await;
        return;
    }

    if let Some(updated) = update_and_broadcast(
        &inner,
        job.id,
        run_id,
        JobPatch {
            status: Some(JobStatus::Extracting),
            speed_bps: Some(0),
            error_message: Some(None),
            ..JobPatch::default()
        },
    )
    .await
    {
        job = updated;
    } else {
        return;
    }

    let extracted_res = match pre_extracted {
        Some(mut res) => {
            if let Some(cookie_list) = cookies.as_deref() {
                attach_cookies_to_extraction(&mut res, cookie_list);
            }
            drop(cookies);
            Ok(res)
        }
        None => {
            let res = match extract_with_ytdlp(
                &inner.config.ytdlp_path,
                &job.source_url,
                cookies.as_deref(),
                cancel.clone(),
            )
            .await
            {
                Ok(res) => Ok(res),
                Err(err)
                    if !cancel.is_canceled()
                        && !matches!(err, AppError::Canceled(_) | AppError::BadRequest(_)) =>
                {
                    match extract_with_gallery_dl(
                        &inner.config.gallery_dl_path,
                        &job.source_url,
                        cookies.as_deref(),
                        cancel.clone(),
                    )
                    .await
                    {
                        Ok(res) => Ok(res),
                        Err(gdl_err) => {
                            if cancel.is_canceled() || matches!(gdl_err, AppError::Canceled(_)) {
                                Err(gdl_err)
                            } else {
                                Err(AppError::ExternalTool(format!(
                                    "yt-dlp failed: {err}; gallery-dl fallback failed: {gdl_err}"
                                )))
                            }
                        }
                    }
                }
                Err(err) => Err(err),
            };
            drop(cookies);
            res
        }
    };

    let extracted = match extracted_res {
        Ok(res) => res,
        Err(err) => {
            handle_job_error(&inner, job.id, run_id, &cancel, err).await;
            return;
        }
    };

    if cancel.is_canceled() {
        mark_canceled(&inner, job.id, run_id).await;
        return;
    }

    let title_patch = extracted.title.clone().map(Some);
    if let Some(updated) = update_and_broadcast(
        &inner,
        job.id,
        run_id,
        JobPatch {
            status: Some(JobStatus::Downloading),
            media_kind: Some(extracted.media_kind),
            title: title_patch,
            speed_bps: Some(0),
            ..JobPatch::default()
        },
    )
    .await
    {
        job = updated;
    } else {
        return;
    }

    let target_dir = inner.config.download_dir.join(job.platform.as_str());
    if let Err(err) = tokio::fs::create_dir_all(&target_dir).await {
        mark_failed(
            &inner,
            job.id,
            run_id,
            format!("failed to create download directory: {err}"),
        )
        .await;
        return;
    }

    let total_items = extracted.items.len().max(1);
    let mut output_paths = Vec::with_capacity(extracted.items.len());
    let short_id = short_job_id(job.id);

    for (idx, item) in extracted.items.into_iter().enumerate() {
        if cancel.is_canceled() {
            mark_canceled(&inner, job.id, run_id).await;
            return;
        }

        if job.status != JobStatus::Downloading {
            if let Some(updated) = update_and_broadcast(
                &inner,
                job.id,
                run_id,
                JobPatch {
                    status: Some(JobStatus::Downloading),
                    speed_bps: Some(0),
                    ..JobPatch::default()
                },
            )
            .await
            {
                job = updated;
            } else {
                return;
            }
        }

        let final_path = unique_file_path(&target_dir, &item.filename_stem, &item.output_ext);

        let result = if item.audio.is_some() {
            download_and_remux_item(
                &inner,
                &mut job,
                run_id,
                &target_dir,
                &short_id,
                idx,
                total_items,
                item,
                &final_path,
                &cancel,
            )
            .await
        } else {
            download_single_item(
                &inner,
                &job,
                run_id,
                idx,
                total_items,
                item,
                &final_path,
                &cancel,
            )
            .await
        };

        if let Err(err) = result {
            handle_job_error(&inner, job.id, run_id, &cancel, err).await;
            return;
        }

        output_paths.push(final_path.to_string_lossy().into_owned());
    }

    if cancel.is_canceled() {
        mark_canceled(&inner, job.id, run_id).await;
        return;
    }

    let _ = update_and_broadcast(
        &inner,
        job.id,
        run_id,
        JobPatch {
            status: Some(JobStatus::Completed),
            progress_percent: Some(100.0),
            speed_bps: Some(0),
            output_paths: Some(output_paths),
            error_message: Some(None),
            ..JobPatch::default()
        },
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn download_and_remux_item(
    inner: &Arc<JobManagerInner>,
    job: &mut Job,
    run_id: Uuid,
    target_dir: &Path,
    short_id: &str,
    idx: usize,
    total_items: usize,
    item: ExtractedMedia,
    final_path: &Path,
    cancel: &CancelToken,
) -> Result<(), AppError> {
    let Some(audio_track) = item.audio else {
        return Err(AppError::Internal(
            "missing audio track for remux".to_owned(),
        ));
    };

    let video_temp = target_dir.join(format!(".{short_id}_{idx}_v.{}", item.primary.ext));
    let audio_temp = target_dir.join(format!(".{short_id}_{idx}_a.{}", audio_track.ext));

    let v_atomics = Arc::new(TrackProgressAtomics::new());
    let a_atomics = Arc::new(TrackProgressAtomics::new());

    let emitter = spawn_progress_emitter(
        Arc::clone(inner),
        job.clone(),
        run_id,
        idx,
        total_items,
        Arc::clone(&v_atomics),
        Some(Arc::clone(&a_atomics)),
    );

    let v_req = DownloadRequest {
        url: item.primary.url,
        dest_path: video_temp.clone(),
        headers: item.primary.headers,
    };
    let a_req = DownloadRequest {
        url: audio_track.url,
        dest_path: audio_temp.clone(),
        headers: audio_track.headers,
    };

    let dl_res = tokio::try_join!(
        inner
            .downloader
            .download(v_req, cancel.clone(), Some(v_atomics.callback())),
        inner
            .downloader
            .download(a_req, cancel.clone(), Some(a_atomics.callback())),
    );

    emitter.abort();
    let _ = emitter.await;

    if let Err(err) = dl_res {
        remove_temp_with_part(&video_temp).await;
        remove_temp_with_part(&audio_temp).await;
        return Err(err);
    }

    if cancel.is_canceled() {
        remove_temp_with_part(&video_temp).await;
        remove_temp_with_part(&audio_temp).await;
        return Err(AppError::Canceled("download canceled".to_owned()));
    }

    if let Some(updated) = update_and_broadcast(
        inner,
        job.id,
        run_id,
        JobPatch {
            status: Some(JobStatus::Remuxing),
            speed_bps: Some(0),
            ..JobPatch::default()
        },
    )
    .await
    {
        *job = updated;
    } else {
        remove_temp_with_part(&video_temp).await;
        remove_temp_with_part(&audio_temp).await;
        return Err(AppError::NotFound("job deleted during remux".to_owned()));
    }

    let remux_res = remux_lossless(
        &inner.config.ffmpeg_path,
        RemuxRequest {
            video_path: video_temp.clone(),
            audio_path: audio_temp.clone(),
            output_path: final_path.to_path_buf(),
            delete_inputs: true,
        },
        cancel.clone(),
    )
    .await;

    if let Err(err) = remux_res {
        remove_temp_with_part(&video_temp).await;
        remove_temp_with_part(&audio_temp).await;
        return Err(err);
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn download_single_item(
    inner: &Arc<JobManagerInner>,
    job: &Job,
    run_id: Uuid,
    idx: usize,
    total_items: usize,
    item: ExtractedMedia,
    final_path: &Path,
    cancel: &CancelToken,
) -> Result<(), AppError> {
    if item.primary.delivery == TrackDelivery::ManifestFfmpeg {
        return download_manifest_via_ffmpeg(
            &inner.config.ffmpeg_path,
            ManifestDownloadRequest {
                url: item.primary.url,
                output_path: final_path.to_path_buf(),
                headers: item.primary.headers,
            },
            cancel.clone(),
        )
        .await
        .map(|_| ());
    }

    let atomics = Arc::new(TrackProgressAtomics::new());
    let emitter = spawn_progress_emitter(
        Arc::clone(inner),
        job.clone(),
        run_id,
        idx,
        total_items,
        Arc::clone(&atomics),
        None,
    );

    let req = DownloadRequest {
        url: item.primary.url,
        dest_path: final_path.to_path_buf(),
        headers: item.primary.headers,
    };

    let dl_res = inner
        .downloader
        .download(req, cancel.clone(), Some(atomics.callback()))
        .await;

    emitter.abort();
    let _ = emitter.await;

    dl_res.map(|_| ())
}

fn attach_cookies_to_extraction(res: &mut ExtractionResult, cookies: &[CookieItem]) {
    if cookies.is_empty() {
        return;
    }
    for item in &mut res.items {
        attach_cookie_header_to_track(&mut item.primary, cookies);
        if let Some(audio) = item.audio.as_mut() {
            attach_cookie_header_to_track(audio, cookies);
        }
    }
}

fn attach_cookie_header_to_track(track: &mut ExtractedTrack, cookies: &[CookieItem]) {
    let has_cookie = track
        .headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("cookie"));
    if has_cookie {
        return;
    }
    if let Some(cookie_header) = build_cookie_header_for_url(cookies, &track.url) {
        track.headers.insert("Cookie".to_owned(), cookie_header);
    }
}

fn spawn_progress_emitter(
    inner: Arc<JobManagerInner>,
    mut base_job: Job,
    run_id: Uuid,
    item_idx: usize,
    total_items: usize,
    primary: Arc<TrackProgressAtomics>,
    secondary: Option<Arc<TrackProgressAtomics>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(BROADCAST_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_persist = Instant::now();

        loop {
            ticker.tick().await;

            if !is_current_run(&inner, base_job.id, run_id) {
                break;
            }

            let p_dl = primary.downloaded.load(Ordering::Relaxed);
            let p_tot = primary.total.load(Ordering::Relaxed);
            let p_spd = primary.speed.load(Ordering::Relaxed);

            let (downloaded, total_opt, speed) = match &secondary {
                Some(sec) => {
                    let s_dl = sec.downloaded.load(Ordering::Relaxed);
                    let s_tot = sec.total.load(Ordering::Relaxed);
                    let s_spd = sec.speed.load(Ordering::Relaxed);
                    let total = if p_tot > 0 && s_tot > 0 {
                        Some(p_tot.saturating_add(s_tot))
                    } else {
                        None
                    };
                    (
                        p_dl.saturating_add(s_dl),
                        total,
                        p_spd.saturating_add(s_spd),
                    )
                }
                None => {
                    let total = if p_tot > 0 { Some(p_tot) } else { None };
                    (p_dl, total, p_spd)
                }
            };

            let item_fraction = match total_opt {
                Some(tot) if tot > 0 => (downloaded as f32 / tot as f32).clamp(0.0, 1.0),
                _ => 0.0,
            };
            let progress_percent =
                (((item_idx as f32 + item_fraction) / total_items.max(1) as f32) * 100.0)
                    .clamp(0.0, 100.0);

            base_job.downloaded_bytes = downloaded;
            base_job.total_bytes = total_opt;
            base_job.speed_bps = speed;
            base_job.progress_percent = progress_percent;

            if last_persist.elapsed() >= PERSIST_INTERVAL {
                last_persist = Instant::now();
                if !is_current_run(&inner, base_job.id, run_id) {
                    break;
                }
                if let Ok(updated) = inner
                    .store
                    .update_job(
                        base_job.id,
                        JobPatch {
                            progress_percent: Some(progress_percent),
                            downloaded_bytes: Some(downloaded),
                            total_bytes: Some(total_opt),
                            speed_bps: Some(speed),
                            ..JobPatch::default()
                        },
                    )
                    .await
                {
                    base_job = updated;
                }
            }

            if !is_current_run(&inner, base_job.id, run_id) {
                break;
            }
            let _ = inner.events_tx.send(JobEvent::JobUpdated {
                job: base_job.clone(),
            });
        }
    })
}

async fn update_and_broadcast(
    inner: &JobManagerInner,
    job_id: Uuid,
    run_id: Uuid,
    patch: JobPatch,
) -> Option<Job> {
    if !is_current_run(inner, job_id, run_id) {
        return None;
    }
    match inner.store.update_job(job_id, patch).await {
        Ok(updated) => {
            if !is_current_run(inner, job_id, run_id) {
                return None;
            }
            let _ = inner.events_tx.send(JobEvent::JobUpdated {
                job: updated.clone(),
            });
            Some(updated)
        }
        Err(_) => None,
    }
}

async fn handle_job_error(
    inner: &JobManagerInner,
    job_id: Uuid,
    run_id: Uuid,
    cancel: &CancelToken,
    err: AppError,
) {
    if !is_current_run(inner, job_id, run_id) {
        return;
    }
    if cancel.is_canceled() || matches!(err, AppError::Canceled(_)) {
        mark_canceled(inner, job_id, run_id).await;
    } else {
        mark_failed(inner, job_id, run_id, err.to_string()).await;
    }
}

async fn mark_canceled(inner: &JobManagerInner, job_id: Uuid, run_id: Uuid) {
    let _ = update_and_broadcast(
        inner,
        job_id,
        run_id,
        JobPatch {
            status: Some(JobStatus::Canceled),
            speed_bps: Some(0),
            error_message: Some(None),
            ..JobPatch::default()
        },
    )
    .await;
}

async fn mark_failed(inner: &JobManagerInner, job_id: Uuid, run_id: Uuid, message: String) {
    let _ = update_and_broadcast(
        inner,
        job_id,
        run_id,
        JobPatch {
            status: Some(JobStatus::Failed),
            speed_bps: Some(0),
            error_message: Some(Some(message)),
            ..JobPatch::default()
        },
    )
    .await;
}

fn is_terminal(status: JobStatus) -> bool {
    matches!(
        status,
        JobStatus::Completed | JobStatus::Failed | JobStatus::Canceled
    )
}

fn short_job_id(id: Uuid) -> String {
    let hex = id.simple().to_string();
    hex.chars().take(8).collect()
}

pub fn unique_file_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first_name = if ext.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem}.{ext}")
    };
    let first = dir.join(first_name);
    if !first.exists() {
        return first;
    }

    let mut counter: u32 = 2;
    loop {
        let candidate_name = if ext.is_empty() {
            format!("{stem}_{counter}")
        } else {
            format!("{stem}_{counter}.{ext}")
        };
        let candidate = dir.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
        counter = counter.saturating_add(1);
    }
}

async fn remove_temp_with_part(path: &Path) {
    remove_file_if_exists(path).await;
    let mut part: OsString = path.as_os_str().to_os_string();
    part.push(".part");
    remove_file_if_exists(Path::new(&part)).await;
}

async fn remove_file_if_exists(path: &Path) {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }
}

pub async fn cleanup_temp_artifacts(download_dir: &Path) -> usize {
    let Ok(mut entries) = tokio::fs::read_dir(download_dir).await else {
        return 0;
    };

    let mut removed = 0usize;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(ft) = entry.file_type().await else {
            continue;
        };
        let path = entry.path();
        if ft.is_file() {
            if is_temp_artifact_name(&entry.file_name().to_string_lossy())
                && tokio::fs::remove_file(&path).await.is_ok()
            {
                removed = removed.saturating_add(1);
            }
        } else if ft.is_dir() {
            let Ok(mut sub_entries) = tokio::fs::read_dir(&path).await else {
                continue;
            };
            while let Ok(Some(sub_entry)) = sub_entries.next_entry().await {
                let Ok(sub_ft) = sub_entry.file_type().await else {
                    continue;
                };
                if sub_ft.is_file()
                    && is_temp_artifact_name(&sub_entry.file_name().to_string_lossy())
                    && tokio::fs::remove_file(sub_entry.path()).await.is_ok()
                {
                    removed = removed.saturating_add(1);
                }
            }
        }
    }

    removed
}

pub(crate) fn is_temp_artifact_name(name: &str) -> bool {
    name.ends_with(".part")
        || name.contains(".remuxing.")
        || (name.starts_with('.') && (name.contains("_v.") || name.contains("_a.")))
}

async fn delete_job_files(download_dir: &Path, output_paths: &[String]) {
    let Ok(canon_root) = tokio::fs::canonicalize(download_dir).await else {
        return;
    };

    for raw in output_paths {
        let path = Path::new(raw);
        let Ok(canon_file) = tokio::fs::canonicalize(path).await else {
            continue;
        };
        if canon_file.starts_with(&canon_root) {
            remove_file_if_exists(&canon_file).await;
        }
    }
}
