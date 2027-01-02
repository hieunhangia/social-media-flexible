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

use crate::core::cancel::CancelHandle;
use crate::core::cancel::CancelToken;
use crate::core::cancel::cancel_pair;
use crate::core::error::AppError;
use crate::core::models::DirectMediaItem;
use crate::core::models::DownloadMode;
use crate::core::models::Job;
use crate::core::models::JobLane;
use crate::core::models::JobPatch;
use crate::core::models::JobStatus;
use crate::core::models::MediaKind;
use crate::core::models::NewJobRecord;
use crate::core::models::Platform;
use crate::core::models::StoredFile;
use crate::core::models::TrackDelivery;
use crate::core::models::detect_platform;
use crate::core::models::instagram_avatar_url;
use crate::core::models::is_facebook_photo_url;
use crate::core::models::is_facebook_post_url;
use crate::core::models::is_facebook_share_url;
use crate::core::models::is_instagram_gallery_preferred_url;
use crate::core::models::is_tiktok_photo_url;
use crate::core::models::now_epoch_ms;
use crate::core::zip_store::compute_file_size_and_crc32;
use crate::downloaders::DEFAULT_USER_AGENT;
use crate::downloaders::DownloadMirror;
use crate::downloaders::DownloadRequest;
use crate::downloaders::ManifestDownloadRequest;
use crate::downloaders::ManifestRunnerConfig;
use crate::downloaders::ProgressCallback;
use crate::downloaders::RemuxRequest;
use crate::downloaders::SegmentedDownloader;
use crate::downloaders::SplitManifestDownloadRequest;
use crate::downloaders::convert_to_mp3;
use crate::downloaders::convert_to_mp4;
use crate::downloaders::download_manifest;
use crate::downloaders::download_split_manifests;
use crate::downloaders::is_hevc_codec;
use crate::downloaders::is_mp4_compatible_vcodec;
use crate::downloaders::remux_lossless;
use crate::downloaders::remux_to_mp4;
use crate::downloaders::transport::TransportPool;
use crate::extractors::CookieItem;
use crate::extractors::ExtractedMedia;
use crate::extractors::ExtractedTrack;
use crate::extractors::ExtractionResult;
use crate::extractors::FormatOption;
use crate::extractors::FormatSelection;
use crate::extractors::InspectResult;
use crate::extractors::PreviewSourceKind;
use crate::extractors::YtdlpConfig;
use crate::extractors::build_cookie_header_for_url;
use crate::extractors::download_with_ytdlp_native;
use crate::extractors::extract_direct;
use crate::extractors::extract_with_gallery_dl;
use crate::extractors::extract_with_ytdlp;
use crate::extractors::inspect_with_ytdlp;
use crate::extractors::is_live_stream_error;
use crate::extractors::parse_ytdlp_json_with_selection;
use crate::extractors::sanitize_filename;
use crate::extractors::ytdlp::apply_download_mode_to_item;
use crate::storage::FileStorage;
use crate::storage::JobStore;

const EVENT_CHANNEL_CAPACITY: usize = 256;
const BROADCAST_INTERVAL: Duration = Duration::from_millis(250);
const PERSIST_INTERVAL: Duration = Duration::from_secs(1);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(25);
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const GLOBAL_CONNECTION_BUDGET: usize = 32;
const ALBUM_ITEM_CONCURRENCY: usize = 8;
const INSPECT_CACHE_TTL: Duration = Duration::from_secs(300);
const INSPECT_CACHE_MAX_ENTRIES: usize = 32;
const FB_SHARE_RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_STEM_LEN: usize = 80;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobEvent {
    Snapshot { jobs: Vec<Job> },
    JobCreated { job: Job },
    JobUpdated { job: Job },
    JobDeleted { id: Uuid, owner_id: Option<Uuid> },
}

#[derive(Debug, Clone, Deserialize)]
pub struct InspectInput {
    pub source_url: String,
    #[serde(default)]
    pub cookies: Option<Vec<CookieItem>>,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateJobInput {
    #[serde(default)]
    pub owner_id: Option<Uuid>,
    pub source_url: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub cookies: Option<Vec<CookieItem>>,
    #[serde(default)]
    pub video_format_id: Option<String>,
    #[serde(default)]
    pub audio_format_id: Option<String>,
    #[serde(default)]
    pub download_mode: Option<DownloadMode>,
}

struct CachedInspectEntry {
    raw_ytdlp_json: String,
    expires_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageLayout {
    /// `<job_id>/<idx:03>_<filename>` (server mode, 1h temp storage)
    JobScoped,
    /// `<filename>` or `<album>/<idx+1:02>_<filename>`, auto-deduped (desktop mode)
    DirectSave,
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub temp_dir: PathBuf,
    pub ytdlp_path: String,
    pub gallery_dl_path: String,
    pub ffmpeg_path: String,
    pub deno_path: String,
    pub ytdlp: YtdlpConfig,
    /// `None` keeps downloaded files permanently (desktop mode).
    pub file_ttl_seconds: Option<u64>,
    pub storage_layout: StorageLayout,
    pub compute_album_crc32: bool,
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
    config: EngineConfig,
    store: Arc<dyn JobStore>,
    file_storage: Arc<dyn FileStorage>,
    downloader: SegmentedDownloader,
    global_permits: Arc<Semaphore>,
    semaphore: Arc<Semaphore>,
    active_runs: Arc<Mutex<HashMap<Uuid, ActiveRun>>>,
    job_work_locks: Arc<Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>>,
    job_selections: Arc<Mutex<HashMap<Uuid, FormatSelection>>>,
    inspect_cache: Arc<Mutex<HashMap<String, CachedInspectEntry>>>,
    events_tx: broadcast::Sender<JobEvent>,
}

struct ScratchDirGuard {
    path: PathBuf,
    preserve: bool,
}

impl Drop for ScratchDirGuard {
    fn drop(&mut self) {
        if !self.preserve {
            let _ = std::fs::remove_dir_all(&self.path);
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
        config: EngineConfig,
        store: Arc<dyn JobStore>,
        file_storage: Arc<dyn FileStorage>,
        downloader: SegmentedDownloader,
        max_concurrent: usize,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let global_permits = Arc::new(Semaphore::new(GLOBAL_CONNECTION_BUDGET));
        let downloader = downloader.with_global_permits(Arc::clone(&global_permits));
        Self {
            inner: Arc::new(JobManagerInner {
                config,
                store,
                file_storage,
                downloader,
                global_permits,
                semaphore: Arc::new(Semaphore::new(max_concurrent.max(1))),
                active_runs: Arc::new(Mutex::new(HashMap::new())),
                job_work_locks: Arc::new(Mutex::new(HashMap::new())),
                job_selections: Arc::new(Mutex::new(HashMap::new())),
                inspect_cache: Arc::new(Mutex::new(HashMap::new())),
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

    pub async fn list_jobs_with_stored_files(&self) -> Result<Vec<Job>, AppError> {
        self.inner.store.list_jobs_with_stored_files().await
    }

    pub async fn list_active_stored_keys(&self) -> Result<Vec<String>, AppError> {
        self.inner.store.list_active_stored_keys().await
    }

    pub async fn list_terminal_jobs_without_files(&self) -> Result<Vec<Job>, AppError> {
        self.inner.store.list_terminal_jobs_without_files().await
    }

    pub async fn evict_pruned_job(
        &self,
        id: Uuid,
        broadcast_cleared: bool,
    ) -> Result<bool, AppError> {
        let is_active = self
            .inner
            .active_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&id);
        if is_active {
            return Ok(false);
        }

        let Some(job) = self.inner.store.get_job(id).await? else {
            return Ok(false);
        };
        if !is_terminal(job.status) {
            return Ok(false);
        }
        if !broadcast_cleared && !job.output_files.is_empty() {
            return Ok(false);
        }

        let work_dir = self
            .inner
            .config
            .temp_dir
            .join(format!("job_{}", short_uuid(id)));
        let removed_work_dir = work_dir.exists();
        let _ = tokio::fs::remove_dir_all(&work_dir).await;
        let removed_lock = self
            .inner
            .job_work_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
            .is_some();
        let removed_selection = self
            .inner
            .job_selections
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
            .is_some();

        if broadcast_cleared {
            let updated = self
                .inner
                .store
                .update_job(
                    id,
                    JobPatch {
                        output_files: Some(Vec::new()),
                        ..JobPatch::default()
                    },
                )
                .await?;
            self.broadcast(JobEvent::JobUpdated { job: updated });
            return Ok(true);
        }

        Ok(removed_work_dir || removed_lock || removed_selection)
    }

    pub async fn get_job(&self, id: Uuid) -> Result<Job, AppError> {
        self.inner
            .store
            .get_job(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("job {id} not found")))
    }

    pub async fn inspect_url(&self, input: InspectInput) -> Result<InspectResult, AppError> {
        let raw_input = input.source_url.trim().to_owned();
        if raw_input.is_empty() {
            return Err(AppError::BadRequest("source_url cannot be empty".to_owned()));
        }

        let effective_cookies = input
            .cookies
            .as_deref()
            .filter(|c| !c.is_empty())
            .or_else(|| {
                self.inner
                    .config
                    .ytdlp
                    .cookies
                    .as_deref()
                    .filter(|c| !c.is_empty())
            });

        // Fast-path: direct media or manifest URLs
        let built = crate::url_input::build_job_input_from_url(
            &raw_input,
            None,
            input.referer.clone(),
            input.origin.clone(),
        )?;
        if let Some(item) = crate::url_input::build_direct_item_from_url(
            &built.source_url,
            built.referer.as_deref(),
            built.origin.as_deref(),
        ) {
            let mut res = build_direct_inspect_result(&built.source_url, built.title, &item);
            ensure_inspect_thumbnail_cookie(&mut res, effective_cookies);
            return Ok(res);
        }

        let (_, cancel) = cancel_pair();
        let (effective_url, fb_share_login_redirect) = resolve_facebook_share_url(
            self.inner.downloader.transport(),
            &built.source_url,
            effective_cookies,
            &cancel,
        )
        .await;
        let platform = detect_platform(&effective_url);

        if let Some(avatar_url) = instagram_avatar_url(&effective_url) {
            let gdl_res = extract_with_gallery_dl(
                &self.inner.config.gallery_dl_path,
                &avatar_url,
                effective_cookies,
                &self.inner.config.ytdlp,
                cancel,
            )
            .await?;
            return Ok(build_gallery_dl_inspect_result(
                effective_url,
                platform,
                gdl_res,
            ));
        }

        if is_tiktok_photo_url(&effective_url)
            || is_instagram_gallery_preferred_url(&effective_url)
            || is_facebook_photo_url(&effective_url)
        {
            match extract_with_gallery_dl(
                &self.inner.config.gallery_dl_path,
                &effective_url,
                effective_cookies,
                &self.inner.config.ytdlp,
                cancel.clone(),
            )
            .await
            {
                Ok(gdl_res) => {
                    return Ok(build_gallery_dl_inspect_result(
                        effective_url,
                        platform,
                        gdl_res,
                    ));
                }
                Err(gdl_err) => {
                    if cancel.is_canceled() || matches!(gdl_err, AppError::Canceled(_)) {
                        return Err(gdl_err);
                    }
                    return match inspect_with_ytdlp(
                        &self.inner.config.ytdlp_path,
                        &self.inner.config.deno_path,
                        &effective_url,
                        effective_cookies,
                        &self.inner.config.ytdlp,
                        Some(self.inner.downloader.transport()),
                        cancel,
                    )
                    .await
                    {
                        Ok((res, raw_json)) => {
                            if effective_cookies.is_none() {
                                let cache_key = inspect_cache_key(&effective_url);
                                store_inspect_cache(&self.inner.inspect_cache, cache_key, raw_json);
                            }
                            Ok(res)
                        }
                        Err(yt_err) => {
                            if matches!(yt_err, AppError::Canceled(_)) {
                                Err(yt_err)
                            } else {
                                Err(AppError::ExternalTool(format!(
                                    "gallery-dl failed: {gdl_err}; yt-dlp fallback failed: {yt_err}"
                                )))
                            }
                        }
                    };
                }
            }
        }

        match inspect_with_ytdlp(
            &self.inner.config.ytdlp_path,
            &self.inner.config.deno_path,
            &effective_url,
            effective_cookies,
            &self.inner.config.ytdlp,
            Some(self.inner.downloader.transport()),
            cancel.clone(),
        )
        .await
        {
            Ok((mut res, raw_json)) => {
                let mut upgraded_to_gallery_dl = false;

                // TikTok photo slideshows return audio-only from yt-dlp; probe gallery-dl too
                // so the UI can offer downloading the full image album as well.
                if platform == Platform::Tiktok
                    && res.video_options.is_empty()
                    && res.media_kind == MediaKind::Audio
                    && let Ok(gdl_res) = extract_with_gallery_dl(
                        &self.inner.config.gallery_dl_path,
                        &effective_url,
                        effective_cookies,
                        &self.inner.config.ytdlp,
                        cancel.clone(),
                    )
                    .await
                    && (gdl_res.items.len() > 1
                        || gdl_res.items.iter().any(|i| i.kind == MediaKind::Image))
                {
                    res.media_kind = MediaKind::Album;
                    res.audio_options.clear();
                    res.default_audio_id = None;
                    res.item_count = gdl_res.items.len();
                    apply_gallery_dl_thumbnail_override(&mut res, &gdl_res);
                    upgraded_to_gallery_dl = true;
                }

                // Facebook /posts/ may mix images (missed by yt-dlp) and videos.
                if is_facebook_post_url(&effective_url)
                    && !upgraded_to_gallery_dl
                    && let Ok(gdl_res) = extract_with_gallery_dl(
                        &self.inner.config.gallery_dl_path,
                        &effective_url,
                        effective_cookies,
                        &self.inner.config.ytdlp,
                        cancel,
                    )
                    .await
                    && gdl_res.items.iter().any(|i| i.kind == MediaKind::Image)
                {
                    res.media_kind = MediaKind::Album;
                    res.video_options.clear();
                    res.audio_options.clear();
                    res.default_video_id = None;
                    res.default_audio_id = None;
                    res.item_count = if gdl_res.items.iter().any(|i| i.kind == MediaKind::Video) {
                        gdl_res.items.len()
                    } else {
                        gdl_res.items.len() + res.item_count
                    };
                    apply_gallery_dl_thumbnail_override(&mut res, &gdl_res);
                    upgraded_to_gallery_dl = true;
                }

                ensure_inspect_thumbnail_cookie(&mut res, effective_cookies);

                if effective_cookies.is_none() && !upgraded_to_gallery_dl {
                    let cache_key = inspect_cache_key(&effective_url);
                    store_inspect_cache(&self.inner.inspect_cache, cache_key, raw_json);
                }
                Ok(res)
            }
            Err(err)
                if platform != Platform::Youtube
                    && !is_live_stream_error(&err)
                    && !matches!(err, AppError::Canceled(_) | AppError::BadRequest(_)) =>
            {
                match extract_with_gallery_dl(
                    &self.inner.config.gallery_dl_path,
                    &effective_url,
                    effective_cookies,
                    &self.inner.config.ytdlp,
                    cancel,
                )
                .await
                {
                    Ok(gdl_res) => Ok(build_gallery_dl_inspect_result(
                        effective_url,
                        platform,
                        gdl_res,
                    )),
                    Err(gdl_err) => {
                        if matches!(gdl_err, AppError::Canceled(_)) {
                            Err(gdl_err)
                        } else {
                            Err(format_combined_fallback_error(
                                &err,
                                &gdl_err,
                                fb_share_login_redirect,
                            ))
                        }
                    }
                }
            }
            Err(err) => Err(err),
        }
    }

    pub async fn submit_job(&self, input: CreateJobInput) -> Result<Job, AppError> {
        let source_url = input.source_url.trim().to_owned();
        if !(source_url.starts_with("http://") || source_url.starts_with("https://")) {
            return Err(AppError::BadRequest(
                "source_url must start with http:// or https://".to_owned(),
            ));
        }

        let selection = FormatSelection {
            video_format_id: input.video_format_id,
            audio_format_id: input.audio_format_id,
            download_mode: input.download_mode.unwrap_or(DownloadMode::Auto),
        }
        .normalized();

        let (lane, pre_extracted) = if let Some(item) = crate::url_input::build_direct_item_from_url(
            &source_url,
            input.referer.as_deref(),
            input.origin.as_deref(),
        ) {
            let mut extracted = extract_direct(&source_url, input.title.clone(), item)?;
            apply_selection_to_direct_extraction(&mut extracted, &selection);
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
            owner_id: input.owner_id,
            source_url,
            platform,
            lane,
            media_kind,
            title,
        };

        let job = self.inner.store.insert_job(record).await?;
        if !selection.is_default() {
            self.inner
                .job_selections
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(job.id, selection.clone());
        }
        let run_id = Uuid::new_v4();
        let (handle, token) = cancel_pair();
        self.register_run(job.id, run_id, handle);
        self.broadcast(JobEvent::JobCreated { job: job.clone() });

        let cookies = input.cookies;
        let inner = Arc::clone(&self.inner);
        let job_snapshot = job.clone();
        tokio::spawn(async move {
            run_job(
                inner,
                job_snapshot,
                pre_extracted,
                cookies,
                selection,
                run_id,
                token,
            )
            .await;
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

    pub async fn retry_job(
        &self,
        id: Uuid,
        cookies: Option<Vec<CookieItem>>,
    ) -> Result<Job, AppError> {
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

        if !job.output_files.is_empty() {
            let old_keys: Vec<String> = job
                .output_files
                .iter()
                .map(|f| f.storage_key.clone())
                .collect();
            let _ = self.inner.file_storage.delete_files(&old_keys).await;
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
                    output_files: Some(Vec::new()),
                    expires_at_ms: Some(None),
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

        let selection = self
            .inner
            .job_selections
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
            .unwrap_or_default();

        let inner = Arc::clone(&self.inner);
        let job_snapshot = updated.clone();
        tokio::spawn(async move {
            run_job(inner, job_snapshot, None, cookies, selection, run_id, token).await;
        });

        Ok(updated)
    }

    pub async fn delete_job(&self, id: Uuid) -> Result<(), AppError> {
        let job = self.get_job(id).await?;
        let owner_id = job.owner_id;

        if let Some(run) = self.remove_run(id) {
            run.cancel.cancel();
        }

        if !job.output_files.is_empty() {
            let keys: Vec<String> = job
                .output_files
                .iter()
                .map(|f| f.storage_key.clone())
                .collect();
            if let Err(err) = self.inner.file_storage.delete_files(&keys).await {
                tracing::warn!("Failed to delete stored files for job {id}: {err}");
            }
        }

        let work_dir = self.inner.config.temp_dir.join(format!("job_{}", short_uuid(id)));
        let _ = tokio::fs::remove_dir_all(&work_dir).await;
        self.inner
            .job_work_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        self.inner
            .job_selections
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);

        self.inner.store.delete_job(id).await?;
        self.broadcast(JobEvent::JobDeleted { id, owner_id });
        Ok(())
    }

    pub async fn remove_job_record(&self, id: Uuid) -> Result<(), AppError> {
        let job = self.get_job(id).await?;
        let owner_id = job.owner_id;
        if let Some(run) = self.remove_run(id) {
            run.cancel.cancel();
        }
        let work_dir = self.inner.config.temp_dir.join(format!("job_{}", short_uuid(id)));
        let _ = tokio::fs::remove_dir_all(&work_dir).await;
        self.inner
            .job_work_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        self.inner
            .job_selections
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        self.inner.store.delete_job(id).await?;
        self.broadcast(JobEvent::JobDeleted { id, owner_id });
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

        cleanup_temp_dir(&self.inner.config.temp_dir).await;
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

async fn rollback_committed_files(inner: &JobManagerInner, keys: &[String]) {
    if keys.is_empty() {
        return;
    }
    if let Err(err) = inner.file_storage.delete_files(keys).await {
        tracing::warn!(
            "Failed to roll back {} committed file(s): {err}",
            keys.len()
        );
    }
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

struct OwnedJobWorkGuard {
    permit: Option<tokio::sync::OwnedMutexGuard<()>>,
    job_id: Uuid,
    locks: Arc<Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>>,
}

impl Drop for OwnedJobWorkGuard {
    fn drop(&mut self) {
        // Release the OwnedMutexGuard's Arc before checking strong_count == 1.
        drop(self.permit.take());
        let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        if map
            .get(&self.job_id)
            .is_some_and(|arc| Arc::strong_count(arc) == 1)
        {
            map.remove(&self.job_id);
        }
    }
}

async fn acquire_job_work_guard(
    inner: &JobManagerInner,
    job_id: Uuid,
    cancel: &CancelToken,
) -> Option<OwnedJobWorkGuard> {
    let lock = {
        let mut map = inner
            .job_work_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(job_id)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    };
    let permit = tokio::select! {
        _ = cancel.cancelled() => return None,
        g = lock.lock_owned() => g,
    };
    Some(OwnedJobWorkGuard {
        permit: Some(permit),
        job_id,
        locks: Arc::clone(&inner.job_work_locks),
    })
}

async fn run_job(
    inner: Arc<JobManagerInner>,
    mut job: Job,
    pre_extracted: Option<ExtractionResult>,
    cookies: Option<Vec<CookieItem>>,
    selection: FormatSelection,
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

    let cookies = cookies
        .filter(|c| !c.is_empty())
        .or_else(|| inner.config.ytdlp.cookies.clone().filter(|c| !c.is_empty()));

    let (extracted_res, fallback_cookies, extracted_by_ytdlp, effective_url, effective_platform) =
        match pre_extracted {
            Some(mut res) => {
                if let Some(cookie_list) = cookies.as_deref() {
                    attach_cookies_to_extraction(&mut res, cookie_list);
                }
                drop(cookies);
                (Ok(res), None, false, job.source_url.clone(), job.platform)
            }
            None => {
                let (effective_url, fb_share_login_redirect) = resolve_facebook_share_url(
                    inner.downloader.transport(),
                    &job.source_url,
                    cookies.as_deref(),
                    &cancel,
                )
                .await;
                let effective_platform = detect_platform(&effective_url);
                let has_explicit_format_ids =
                    selection.video_format_id.is_some() || selection.audio_format_id.is_some();
                let prefer_gallery_dl = !has_explicit_format_ids
                    && (is_tiktok_photo_url(&effective_url)
                        || is_instagram_gallery_preferred_url(&effective_url)
                        || is_facebook_photo_url(&effective_url));

                let mut used_ytdlp = false;
                let res = if let Some(avatar_url) = instagram_avatar_url(&effective_url) {
                    extract_with_gallery_dl(
                        &inner.config.gallery_dl_path,
                        &avatar_url,
                        cookies.as_deref(),
                        &inner.config.ytdlp,
                        cancel.clone(),
                    )
                    .await
                } else if prefer_gallery_dl {
                    match extract_with_gallery_dl(
                        &inner.config.gallery_dl_path,
                        &effective_url,
                        cookies.as_deref(),
                        &inner.config.ytdlp,
                        cancel.clone(),
                    )
                    .await
                    {
                        Ok(mut gdl_res) => {
                            apply_download_mode_to_extraction(&mut gdl_res, selection.download_mode);
                            Ok(gdl_res)
                        }
                        Err(gdl_err) => {
                            if cancel.is_canceled() || matches!(gdl_err, AppError::Canceled(_)) {
                                Err(gdl_err)
                            } else {
                                let yt_res = if has_explicit_format_ids {
                                    match inspect_with_ytdlp(
                                        &inner.config.ytdlp_path,
                                        &inner.config.deno_path,
                                        &effective_url,
                                        cookies.as_deref(),
                                        &inner.config.ytdlp,
                                        Some(inner.downloader.transport()),
                                        cancel.clone(),
                                    )
                                    .await
                                    {
                                        Ok((_, raw_json)) => parse_ytdlp_json_with_selection(
                                            &effective_url,
                                            &raw_json,
                                            &selection,
                                        ),
                                        Err(e) => Err(e),
                                    }
                                } else {
                                    extract_with_ytdlp(
                                        &inner.config.ytdlp_path,
                                        &inner.config.deno_path,
                                        &effective_url,
                                        cookies.as_deref(),
                                        &inner.config.ytdlp,
                                        Some(inner.downloader.transport()),
                                        cancel.clone(),
                                    )
                                    .await
                                    .map(|mut r| {
                                        apply_download_mode_to_extraction(
                                            &mut r,
                                            selection.download_mode,
                                        );
                                        r
                                    })
                                };
                                match yt_res {
                                    Ok(r) => {
                                        used_ytdlp = true;
                                        Ok(r)
                                    }
                                    Err(yt_err) => {
                                        if cancel.is_canceled()
                                            || matches!(yt_err, AppError::Canceled(_))
                                        {
                                            Err(yt_err)
                                        } else {
                                            Err(AppError::ExternalTool(format!(
                                                "gallery-dl failed: {gdl_err}; yt-dlp fallback failed: {yt_err}"
                                            )))
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    let has_cookies = cookies.as_deref().is_some_and(|c| !c.is_empty());
                    let cache_key = (!has_cookies).then(|| inspect_cache_key(&effective_url));
                    let cached_raw = cache_key
                        .as_deref()
                        .and_then(|key| load_inspect_cache(&inner.inspect_cache, key));

                    let yt_res = if has_explicit_format_ids {
                        if let Some(raw_json) = cached_raw {
                            used_ytdlp = true;
                            parse_ytdlp_json_with_selection(&effective_url, &raw_json, &selection)
                        } else {
                            match inspect_with_ytdlp(
                                &inner.config.ytdlp_path,
                                &inner.config.deno_path,
                                &effective_url,
                                cookies.as_deref(),
                                &inner.config.ytdlp,
                                Some(inner.downloader.transport()),
                                cancel.clone(),
                            )
                            .await
                            {
                                Ok((_, raw_json)) => {
                                    if let Some(key) = cache_key {
                                        store_inspect_cache(
                                            &inner.inspect_cache,
                                            key,
                                            raw_json.clone(),
                                        );
                                    }
                                    used_ytdlp = true;
                                    parse_ytdlp_json_with_selection(
                                        &effective_url,
                                        &raw_json,
                                        &selection,
                                    )
                                }
                                Err(err) => Err(err),
                            }
                        }
                    } else if let Some(raw_json) = cached_raw {
                        used_ytdlp = true;
                        crate::extractors::parse_ytdlp_json(&effective_url, &raw_json).map(
                            |mut res| {
                                apply_download_mode_to_extraction(
                                    &mut res,
                                    selection.download_mode,
                                );
                                res
                            },
                        )
                    } else {
                        match extract_with_ytdlp(
                            &inner.config.ytdlp_path,
                            &inner.config.deno_path,
                            &effective_url,
                            cookies.as_deref(),
                            &inner.config.ytdlp,
                            Some(inner.downloader.transport()),
                            cancel.clone(),
                        )
                        .await
                        {
                            Ok(mut res) => {
                                apply_download_mode_to_extraction(
                                    &mut res,
                                    selection.download_mode,
                                );
                                used_ytdlp = true;
                                Ok(res)
                            }
                            Err(err) => Err(err),
                        }
                    };

                    match yt_res {
                        Ok(res) => {
                            // TikTok photo slideshows shared via /video/ return audio-only from yt-dlp;
                            // try gallery-dl opportunistically to recover the full image album.
                            if effective_platform == Platform::Tiktok
                                && !has_explicit_format_ids
                                && selection.download_mode != DownloadMode::AudioOnly
                                && res.media_kind == MediaKind::Audio
                                && !cancel.is_canceled()
                            {
                                match extract_with_gallery_dl(
                                    &inner.config.gallery_dl_path,
                                    &effective_url,
                                    cookies.as_deref(),
                                    &inner.config.ytdlp,
                                    cancel.clone(),
                                )
                                .await
                                {
                                    Ok(gdl_res)
                                        if gdl_res.items.len() > 1
                                            || gdl_res
                                                .items
                                                .iter()
                                                .any(|i| i.kind == MediaKind::Image) =>
                                    {
                                        used_ytdlp = false;
                                        Ok(gdl_res)
                                    }
                                    _ => Ok(res),
                                }
                            } else if is_facebook_post_url(&effective_url)
                                && !has_explicit_format_ids
                                && !cancel.is_canceled()
                            {
                                match extract_with_gallery_dl(
                                    &inner.config.gallery_dl_path,
                                    &effective_url,
                                    cookies.as_deref(),
                                    &inner.config.ytdlp,
                                    cancel.clone(),
                                )
                                .await
                                {
                                    Ok(gdl_res)
                                        if gdl_res
                                            .items
                                            .iter()
                                            .any(|i| i.kind == MediaKind::Image) =>
                                    {
                                        used_ytdlp = false;
                                        Ok(merge_facebook_post_items(gdl_res, res))
                                    }
                                    _ => Ok(res),
                                }
                            } else {
                                Ok(res)
                            }
                        }
                        Err(err)
                            if !cancel.is_canceled()
                                && effective_platform != Platform::Youtube
                                && !is_live_stream_error(&err)
                                && !matches!(
                                    err,
                                    AppError::Canceled(_) | AppError::BadRequest(_)
                                ) =>
                        {
                            used_ytdlp = false;
                            match extract_with_gallery_dl(
                                &inner.config.gallery_dl_path,
                                &effective_url,
                                cookies.as_deref(),
                                &inner.config.ytdlp,
                                cancel.clone(),
                            )
                            .await
                            {
                                Ok(res) => Ok(res),
                                Err(gdl_err) => {
                                    if cancel.is_canceled()
                                        || matches!(gdl_err, AppError::Canceled(_))
                                    {
                                        Err(gdl_err)
                                    } else {
                                        Err(format_combined_fallback_error(
                                            &err,
                                            &gdl_err,
                                            fb_share_login_redirect,
                                        ))
                                    }
                                }
                            }
                        }
                        Err(err) => Err(err),
                    }
                };
                let kept = if job.lane == JobLane::Server
                    && used_ytdlp
                    && matches!(
                        effective_platform,
                        Platform::Youtube
                            | Platform::Tiktok
                            | Platform::Facebook
                            | Platform::Instagram
                    ) {
                    cookies
                } else {
                    drop(cookies);
                    None
                };
                (res, kept, used_ytdlp, effective_url, effective_platform)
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

    let short_id = short_uuid(job.id);
    let short_run = short_uuid(run_id);
    let resumable = job.lane == JobLane::Server;
    let work_dir = if resumable {
        inner.config.temp_dir.join(format!("job_{short_id}"))
    } else {
        inner
            .config
            .temp_dir
            .join(format!("run_{short_id}_{short_run}"))
    };
    let _dir_guard = if resumable {
        match acquire_job_work_guard(&inner, job.id, &cancel).await {
            Some(g) => Some(g),
            None => {
                mark_canceled(&inner, job.id, run_id).await;
                return;
            }
        }
    } else {
        None
    };

    if let Err(err) = tokio::fs::create_dir_all(&work_dir).await {
        mark_failed(
            &inner,
            job.id,
            run_id,
            format!("failed to create scratch directory: {err}"),
        )
        .await;
        return;
    }
    let mut scratch_guard = ScratchDirGuard {
        path: work_dir.clone(),
        preserve: false,
    };

    let items = extracted.items;
    let total_items = items.len().max(1);
    let want_inline_crc = inner.config.compute_album_crc32 && total_items > 1;
    let job_title = job.title.clone();

    let mut progress_slots: Vec<Arc<TrackProgressAtomics>> = Vec::with_capacity(total_items);
    for _ in 0..total_items {
        progress_slots.push(Arc::new(TrackProgressAtomics::new()));
    }
    let progress_slots = Arc::new(progress_slots);
    let remux_notify = Arc::new(tokio::sync::Notify::new());
    let emitter = spawn_job_progress_emitter(
        Arc::clone(&inner),
        job.clone(),
        run_id,
        Arc::clone(&progress_slots),
        (total_items == 1).then(|| Arc::clone(&remux_notify)),
    );

    let mut finished_files: Vec<(usize, StoredFile)> = Vec::with_capacity(items.len());
    let committed_keys: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::with_capacity(items.len())));
    let mut first_err: Option<(AppError, bool)> = None;

    if items.len() <= 1 {
        if let Some((idx, item)) = items.into_iter().enumerate().next() {
            match process_and_commit_item(
                Arc::clone(&inner),
                job.id,
                effective_url.clone(),
                effective_platform,
                job.lane,
                job_title.clone(),
                short_id.clone(),
                work_dir.clone(),
                idx,
                total_items,
                item,
                fallback_cookies,
                extracted_by_ytdlp,
                Some(selection.clone()),
                want_inline_crc,
                resumable,
                Arc::clone(&progress_slots[idx]),
                Arc::clone(&remux_notify),
                Arc::clone(&committed_keys),
                cancel.clone(),
            )
            .await
            {
                Ok(stored) => finished_files.push((idx, stored)),
                Err(pair) => first_err = Some(pair),
            }
        }
    } else {
        drop(fallback_cookies);
        let mut join_set: tokio::task::JoinSet<Result<(usize, StoredFile), (AppError, bool)>> =
            tokio::task::JoinSet::new();
        let mut iter = items.into_iter().enumerate();

        loop {
            while join_set.len() < ALBUM_ITEM_CONCURRENCY
                && let Some((idx, item)) = iter.next()
            {
                let inner_c = Arc::clone(&inner);
                let job_id = job.id;
                let source_url_c = effective_url.clone();
                let platform_c = effective_platform;
                let lane_c = job.lane;
                let title_c = job_title.clone();
                let short_c = short_id.clone();
                let work_c = work_dir.clone();
                let slot_c = Arc::clone(&progress_slots[idx]);
                let remux_c = Arc::clone(&remux_notify);
                let keys_c = Arc::clone(&committed_keys);
                let cancel_c = cancel.clone();
                let mode_selection = Some(FormatSelection {
                    download_mode: selection.download_mode,
                    ..Default::default()
                });

                join_set.spawn(async move {
                    let stored = process_and_commit_item(
                        inner_c,
                        job_id,
                        source_url_c,
                        platform_c,
                        lane_c,
                        title_c,
                        short_c,
                        work_c,
                        idx,
                        total_items,
                        item,
                        None,
                        extracted_by_ytdlp,
                        mode_selection,
                        want_inline_crc,
                        resumable,
                        slot_c,
                        remux_c,
                        keys_c,
                        cancel_c,
                    )
                    .await?;
                    Ok((idx, stored))
                });
            }

            let Some(joined) = join_set.join_next().await else {
                break;
            };
            match joined {
                Ok(Ok(pair)) => finished_files.push(pair),
                Ok(Err(err_pair)) => {
                    first_err = Some(err_pair);
                    break;
                }
                Err(join_err) => {
                    first_err = Some((
                        AppError::Internal(format!("album item task failed: {join_err}")),
                        false,
                    ));
                    break;
                }
            }
        }

        if first_err.is_some() {
            join_set.abort_all();
            while join_set.join_next().await.is_some() {}
        }
    }

    emitter.abort();
    let _ = emitter.await;

    let keys_snapshot: Vec<String> = committed_keys
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    if let Some((err, is_commit_failure)) = first_err {
        // CRITICAL CLEANUP INVARIANT: preserve checkpoints ONLY on non-canceled
        // resumable transfer failures; wipe completely on commit failure or cancel!
        let keep_checkpoint = resumable
            && !is_commit_failure
            && !cancel.is_canceled()
            && !matches!(err, AppError::Canceled(_) | AppError::BadRequest(_));
        scratch_guard.preserve = keep_checkpoint;
        rollback_committed_files(&inner, &keys_snapshot).await;
        drop(scratch_guard);
        handle_job_error(&inner, job.id, run_id, &cancel, err).await;
        return;
    }

    if cancel.is_canceled() {
        rollback_committed_files(&inner, &keys_snapshot).await;
        mark_canceled(&inner, job.id, run_id).await;
        return;
    }

    finished_files.sort_by_key(|(idx, _)| *idx);
    let mut total_stored_bytes = 0u64;
    let mut output_files = Vec::with_capacity(finished_files.len());
    for (_, sf) in finished_files {
        total_stored_bytes = total_stored_bytes.saturating_add(sf.size_bytes);
        output_files.push(sf);
    }

    drop(scratch_guard);
    let _ = tokio::fs::remove_dir_all(&work_dir).await;

    let expires_at_ms = inner.config.file_ttl_seconds.map(|secs| {
        let ttl_ms = i64::try_from(secs).unwrap_or(3600).saturating_mul(1000);
        now_epoch_ms().saturating_add(ttl_ms)
    });

    let updated = update_and_broadcast(
        &inner,
        job.id,
        run_id,
        JobPatch {
            status: Some(JobStatus::Completed),
            progress_percent: Some(100.0),
            downloaded_bytes: Some(total_stored_bytes),
            total_bytes: Some(Some(total_stored_bytes)),
            speed_bps: Some(0),
            output_files: Some(output_files),
            expires_at_ms: Some(expires_at_ms),
            error_message: Some(None),
            ..JobPatch::default()
        },
    )
    .await;

    if updated.is_none() {
        rollback_committed_files(&inner, &keys_snapshot).await;
    }
}

/// Downloads and commits a single media item. Error tuple is `(error, is_commit_failure)`
/// so callers preserve `.part`/`.meta` checkpoints only on retryable transfer errors.
#[allow(clippy::too_many_arguments)]
async fn process_and_commit_item(
    inner: Arc<JobManagerInner>,
    job_id: Uuid,
    source_url: String,
    platform: Platform,
    lane: JobLane,
    job_title: Option<String>,
    short_id: String,
    work_dir: PathBuf,
    idx: usize,
    total_items: usize,
    item: ExtractedMedia,
    fallback_cookies: Option<Vec<CookieItem>>,
    extracted_by_ytdlp: bool,
    selection: Option<FormatSelection>,
    want_inline_crc: bool,
    resumable: bool,
    atomics: Arc<TrackProgressAtomics>,
    remux_notify: Arc<tokio::sync::Notify>,
    committed_keys: Arc<Mutex<Vec<String>>>,
    cancel: CancelToken,
) -> Result<StoredFile, (AppError, bool)> {
    if cancel.is_canceled() {
        return Err((AppError::Canceled("download canceled".to_owned()), false));
    }

    let mode = selection
        .as_ref()
        .map(|s| s.download_mode)
        .unwrap_or(DownloadMode::Auto);
    let force_mp4 = matches!(mode, DownloadMode::VideoOnly | DownloadMode::Merged)
        && item.kind == MediaKind::Video;
    let force_mp3 = (mode == DownloadMode::AudioOnly && item.kind != MediaKind::Image)
        || (mode == DownloadMode::Merged && item.kind == MediaKind::Audio);

    let target_ext = if force_mp3 {
        "mp3"
    } else if force_mp4 {
        "mp4"
    } else {
        item.output_ext.as_str()
    };
    let source_ext = item.primary.ext.to_ascii_lowercase();
    let needs_strip_audio = item.strip_audio && item.audio.is_none();
    let needs_audio_convert = force_mp3 && item.audio.is_none() && source_ext != "mp3";
    let needs_mp4_codec_fix = force_mp4
        && item.audio.is_none()
        && (is_hevc_codec(item.primary.vcodec.as_deref())
            || !is_mp4_compatible_vcodec(item.primary.vcodec.as_deref(), &source_ext));
    let needs_video_convert = force_mp4
        && item.audio.is_none()
        && (needs_strip_audio || source_ext != "mp4" || needs_mp4_codec_fix);

    let filename_stem = item.filename_stem.clone();
    let mut display_filename = build_display_filename(&filename_stem, target_ext);
    let mut local_path = work_dir.join(format!("item_{idx:03}_{display_filename}"));
    let download_path = if item.audio.is_none() && (needs_audio_convert || needs_video_convert) {
        let dl_name = build_display_filename(&filename_stem, &source_ext);
        work_dir.join(format!(".{short_id}_{idx}_raw_{dl_name}"))
    } else {
        local_path.clone()
    };
    let supports_ytdlp_native = matches!(
        platform,
        Platform::Youtube | Platform::Tiktok | Platform::Facebook | Platform::Instagram
    );
    let can_use_ytdlp_native =
        supports_ytdlp_native && lane == JobLane::Server && extracted_by_ytdlp && total_items == 1;

    let mut used_native_ytdlp = false;
    let inline_crc: Option<u32> = if item.requires_ytdlp_downloader && can_use_ytdlp_native {
        used_native_ytdlp = true;
        let (new_name, new_path) = run_ytdlp_native_for_item(
            &inner,
            &source_url,
            &work_dir,
            idx,
            &filename_stem,
            target_ext,
            fallback_cookies.as_deref(),
            selection.as_ref(),
            item.force_keyframes_at_cuts,
            Arc::clone(&atomics),
            Arc::clone(&remux_notify),
            &cancel,
        )
        .await
        .map_err(|e| (e, false))?;
        display_filename = new_name;
        local_path = new_path;
        None
    } else {
        wait_until_available(item.available_at_epoch_secs, &cancel)
            .await
            .map_err(|e| (e, false))?;

        let tier1_res = if item.audio.is_some() {
            download_and_remux_item(
                &inner,
                &work_dir,
                &short_id,
                idx,
                item.clone(),
                &local_path,
                force_mp4,
                resumable,
                Arc::clone(&atomics),
                Arc::clone(&remux_notify),
                &cancel,
            )
            .await
            .map(|()| None)
        } else {
            download_single_item(
                &inner,
                item.clone(),
                &download_path,
                want_inline_crc && !needs_audio_convert && !needs_video_convert,
                resumable,
                Arc::clone(&atomics),
                Arc::clone(&remux_notify),
                &cancel,
            )
            .await
        };

        match tier1_res {
            Ok(crc) => crc,
            Err(err)
                if can_use_ytdlp_native && !cancel.is_canceled() && is_http_403_error(&err) =>
            {
                tracing::warn!(
                    job_id = %job_id,
                    platform = platform.as_str(),
                    %err,
                    "Tier-1 download returned HTTP 403; falling back to native yt-dlp"
                );
                cleanup_item_partials(&work_dir, &short_id, idx, &download_path, &item).await;
                atomics.downloaded.store(0, Ordering::Relaxed);
                atomics.total.store(0, Ordering::Relaxed);
                atomics.speed.store(0, Ordering::Relaxed);

                used_native_ytdlp = true;
                let (new_name, new_path) = run_ytdlp_native_for_item(
                    &inner,
                    &source_url,
                    &work_dir,
                    idx,
                    &filename_stem,
                    target_ext,
                    fallback_cookies.as_deref(),
                    selection.as_ref(),
                    item.force_keyframes_at_cuts,
                    Arc::clone(&atomics),
                    Arc::clone(&remux_notify),
                    &cancel,
                )
                .await
                .map_err(|e| (e, false))?;
                display_filename = new_name;
                local_path = new_path;
                None
            }
            Err(err) => return Err((err, false)),
        }
    };

    if cancel.is_canceled() {
        remove_file_if_exists(&download_path).await;
        remove_file_if_exists(&local_path).await;
        return Err((AppError::Canceled("download canceled".to_owned()), false));
    }

    let current_ext = local_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let mp3_title = item.title.as_deref().or(job_title.as_deref());
    let video_codec = item.primary.vcodec.as_deref();
    let native_needs_mp4_fix = is_hevc_codec(video_codec)
        || !is_mp4_compatible_vcodec(video_codec, &current_ext);
    let inline_crc = if used_native_ytdlp {
        if force_mp3 && current_ext != "mp3" {
            remux_notify.notify_one();
            let final_name = build_display_filename(&filename_stem, "mp3");
            let final_path = work_dir.join(format!("item_{idx:03}_{final_name}"));
            if let Err(err) = convert_to_mp3(
                &inner.config.ffmpeg_path,
                &local_path,
                &final_path,
                mp3_title,
                true,
                cancel.clone(),
            )
            .await
            {
                remove_file_if_exists(&local_path).await;
                remove_file_if_exists(&final_path).await;
                return Err((err, false));
            }
            display_filename = final_name;
            local_path = final_path;
            None
        } else if force_mp4
            && (needs_strip_audio || current_ext != "mp4" || native_needs_mp4_fix)
        {
            remux_notify.notify_one();
            let final_name = build_display_filename(&filename_stem, "mp4");
            let final_path = work_dir.join(format!("item_{idx:03}_{final_name}"));
            if let Err(err) = convert_to_mp4(
                &inner.config.ffmpeg_path,
                &local_path,
                &final_path,
                needs_strip_audio,
                video_codec,
                item.primary.acodec.as_deref(),
                true,
                cancel.clone(),
            )
            .await
            {
                remove_file_if_exists(&local_path).await;
                remove_file_if_exists(&final_path).await;
                return Err((err, false));
            }
            display_filename = final_name;
            local_path = final_path;
            None
        } else {
            inline_crc
        }
    } else if item.audio.is_none() && needs_audio_convert {
        remux_notify.notify_one();
        if let Err(err) = convert_to_mp3(
            &inner.config.ffmpeg_path,
            &download_path,
            &local_path,
            mp3_title,
            true,
            cancel.clone(),
        )
        .await
        {
            remove_file_if_exists(&download_path).await;
            remove_file_if_exists(&local_path).await;
            return Err((err, false));
        }
        None
    } else if item.audio.is_none() && needs_video_convert {
        remux_notify.notify_one();
        if let Err(err) = convert_to_mp4(
            &inner.config.ffmpeg_path,
            &download_path,
            &local_path,
            needs_strip_audio,
            video_codec,
            item.primary.acodec.as_deref(),
            true,
            cancel.clone(),
        )
        .await
        {
            remove_file_if_exists(&download_path).await;
            remove_file_if_exists(&local_path).await;
            return Err((err, false));
        }
        None
    } else {
        inline_crc
    };

    // Use inline parallel CRC32 when available (zero extra disk reads!).
    // Fall back to disk read only for remuxed/manifest/resumed album items.
    let crc32 = if want_inline_crc {
        match inline_crc {
            Some(c) => Some(c),
            None => match compute_file_size_and_crc32(&local_path).await {
                Ok((_, crc)) => Some(crc),
                Err(err) => {
                    remove_file_if_exists(&local_path).await;
                    return Err((err, true));
                }
            },
        }
    } else {
        None
    };

    let content_type = mime_guess::from_path(&display_filename)
        .first_or_octet_stream()
        .as_ref()
        .to_owned();

    let commit_res: Result<(String, u64), AppError> = match inner.config.storage_layout {
        StorageLayout::JobScoped => {
            let safe_key_name = sanitize_storage_key_segment(&display_filename);
            let storage_key = format!("{job_id}/{idx:03}_{safe_key_name}");
            inner
                .file_storage
                .commit_file(&storage_key, &local_path)
                .await
                .map(|size| (storage_key, size))
        }
        StorageLayout::DirectSave => {
            let preferred_key = if total_items == 1 {
                sanitize_windows_safe_filename(&display_filename)
            } else {
                let folder_raw = job_title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("album_{short_id}"));
                let folder = sanitize_windows_safe_filename(&folder_raw);
                format!(
                    "{folder}/{:02}_{}",
                    idx + 1,
                    sanitize_windows_safe_filename(&display_filename)
                )
            };
            inner
                .file_storage
                .commit_file_unique(&preferred_key, &local_path)
                .await
        }
    };

    let (storage_key, size_bytes) = match commit_res {
        Ok(pair) => pair,
        Err(err) => {
            remove_file_if_exists(&local_path).await;
            return Err((err, true));
        }
    };

    committed_keys
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(storage_key.clone());

    Ok(StoredFile {
        storage_key,
        filename: display_filename,
        content_type,
        size_bytes,
        crc32,
    })
}

#[allow(clippy::too_many_arguments)]
async fn download_and_remux_item(
    inner: &Arc<JobManagerInner>,
    target_dir: &Path,
    short_id: &str,
    idx: usize,
    item: ExtractedMedia,
    final_path: &Path,
    force_mp4: bool,
    resumable: bool,
    atomics: Arc<TrackProgressAtomics>,
    remux_notify: Arc<tokio::sync::Notify>,
    cancel: &CancelToken,
) -> Result<(), AppError> {
    let Some(audio_track) = item.audio else {
        return Err(AppError::Internal(
            "missing audio track for remux".to_owned(),
        ));
    };

    let dl = &inner.downloader;

    // Fast path for split manifests (e.g. YouTube visionos/web_safari HLS):
    // 1 ffmpeg pass instead of 3, balanced 8 video + 4 audio concurrency, native HTTP/3 QUIC+BBR.
    if item.primary.delivery == TrackDelivery::ManifestFfmpeg
        && audio_track.delivery == TrackDelivery::ManifestFfmpeg
    {
        let runner_cfg = ManifestRunnerConfig {
            global_permits: Some(Arc::clone(&inner.global_permits)),
            ..Default::default()
        };
        let notify = Arc::clone(&remux_notify);
        return download_split_manifests(
            dl.transport(),
            &runner_cfg,
            &inner.config.ffmpeg_path,
            SplitManifestDownloadRequest {
                video_url: item.primary.url,
                video_headers: item.primary.headers,
                audio_url: audio_track.url,
                audio_headers: audio_track.headers,
                output_path: final_path.to_path_buf(),
            },
            cancel.clone(),
            Some(atomics.callback()),
            Some(Arc::new(move || {
                notify.notify_one();
            })),
        )
        .await
        .map(|_| ());
    }

    let video_temp = target_dir.join(format!(".{short_id}_{idx}_v.{}", item.primary.ext));
    let audio_temp = target_dir.join(format!(".{short_id}_{idx}_a.{}", audio_track.ext));

    let v_dl = Arc::new(AtomicU64::new(0));
    let a_dl = Arc::new(AtomicU64::new(0));
    let v_tot = Arc::new(AtomicU64::new(0));
    let a_tot = Arc::new(AtomicU64::new(0));
    let v_spd = Arc::new(AtomicU64::new(0));
    let a_spd = Arc::new(AtomicU64::new(0));

    let make_cb = |my_dl: Arc<AtomicU64>,
                   my_tot: Arc<AtomicU64>,
                   my_spd: Arc<AtomicU64>,
                   other_dl: Arc<AtomicU64>,
                   other_tot: Arc<AtomicU64>,
                   other_spd: Arc<AtomicU64>,
                   agg: Arc<TrackProgressAtomics>|
     -> ProgressCallback {
        Arc::new(move |p| {
            my_dl.store(p.downloaded_bytes, Ordering::Relaxed);
            if let Some(t) = p.total_bytes {
                my_tot.store(t, Ordering::Relaxed);
            }
            my_spd.store(p.speed_bps, Ordering::Relaxed);

            let dl_sum = p
                .downloaded_bytes
                .saturating_add(other_dl.load(Ordering::Relaxed));
            agg.downloaded.store(dl_sum, Ordering::Relaxed);
            let t1 = my_tot.load(Ordering::Relaxed);
            let t2 = other_tot.load(Ordering::Relaxed);
            if t1 > 0 && t2 > 0 {
                agg.total.store(t1.saturating_add(t2), Ordering::Relaxed);
            }
            let spd_sum = p.speed_bps.saturating_add(other_spd.load(Ordering::Relaxed));
            agg.speed.store(spd_sum, Ordering::Relaxed);
        })
    };

    let v_cb = make_cb(
        Arc::clone(&v_dl),
        Arc::clone(&v_tot),
        Arc::clone(&v_spd),
        Arc::clone(&a_dl),
        Arc::clone(&a_tot),
        Arc::clone(&a_spd),
        Arc::clone(&atomics),
    );
    let a_cb = make_cb(
        Arc::clone(&a_dl),
        Arc::clone(&a_tot),
        Arc::clone(&a_spd),
        Arc::clone(&v_dl),
        Arc::clone(&v_tot),
        Arc::clone(&v_spd),
        Arc::clone(&atomics),
    );

    let video_codec = item.primary.vcodec.clone();
    let dl_res = tokio::try_join!(
        download_track_to_path(inner, dl, item.primary, &video_temp, resumable, v_cb, cancel),
        download_track_to_path(inner, dl, audio_track, &audio_temp, resumable, a_cb, cancel),
    );

    if let Err(err) = dl_res {
        if !resumable || cancel.is_canceled() || matches!(err, AppError::Canceled(_)) {
            remove_temp_with_part(&video_temp).await;
            remove_temp_with_part(&audio_temp).await;
        }
        return Err(err);
    }

    if cancel.is_canceled() {
        remove_temp_with_part(&video_temp).await;
        remove_temp_with_part(&audio_temp).await;
        return Err(AppError::Canceled("download canceled".to_owned()));
    }

    remux_notify.notify_one();

    let remux_req = RemuxRequest {
        video_path: video_temp.clone(),
        audio_path: audio_temp.clone(),
        output_path: final_path.to_path_buf(),
        delete_inputs: true,
        video_codec,
    };
    let remux_res = if force_mp4 {
        remux_to_mp4(&inner.config.ffmpeg_path, remux_req, cancel.clone()).await
    } else {
        remux_lossless(&inner.config.ffmpeg_path, remux_req, cancel.clone()).await
    };

    if let Err(err) = remux_res {
        remove_temp_with_part(&video_temp).await;
        remove_temp_with_part(&audio_temp).await;
        return Err(err);
    }

    Ok(())
}

async fn download_track_to_path(
    inner: &Arc<JobManagerInner>,
    dl: &SegmentedDownloader,
    track: ExtractedTrack,
    dest_path: &Path,
    resumable: bool,
    on_progress: ProgressCallback,
    cancel: &CancelToken,
) -> Result<(), AppError> {
    if track.delivery == TrackDelivery::ManifestFfmpeg {
        let runner_cfg = ManifestRunnerConfig {
            global_permits: Some(Arc::clone(&inner.global_permits)),
            ..Default::default()
        };
        download_manifest(
            dl.transport(),
            &runner_cfg,
            &inner.config.ffmpeg_path,
            ManifestDownloadRequest {
                url: track.url,
                output_path: dest_path.to_path_buf(),
                headers: track.headers,
            },
            cancel.clone(),
            Some(on_progress),
            None,
        )
        .await
        .map(|_| ())
    } else {
        let mirrors = track
            .mirrors
            .into_iter()
            .map(|m| DownloadMirror {
                url: m.url,
                headers: m.headers,
            })
            .collect();
        let req = DownloadRequest {
            url: track.url,
            dest_path: dest_path.to_path_buf(),
            headers: track.headers,
            compute_crc32: false,
            resume: resumable,
        };
        dl.download_with_mirrors(req, mirrors, cancel.clone(), Some(on_progress))
            .await
            .map(|_| ())
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_ytdlp_native_for_item(
    inner: &Arc<JobManagerInner>,
    source_url: &str,
    work_dir: &Path,
    idx: usize,
    filename_stem: &str,
    default_ext: &str,
    cookies: Option<&[CookieItem]>,
    selection: Option<&FormatSelection>,
    force_keyframes_at_cuts: bool,
    atomics: Arc<TrackProgressAtomics>,
    remux_notify: Arc<tokio::sync::Notify>,
    cancel: &CancelToken,
) -> Result<(String, PathBuf), AppError> {
    let sub_dir = work_dir.join(format!("ytdlp_{idx:03}"));
    let _ = tokio::fs::remove_dir_all(&sub_dir).await;
    let notify = Arc::clone(&remux_notify);

    let produced = download_with_ytdlp_native(
        &inner.config.ytdlp_path,
        &inner.config.deno_path,
        &inner.config.ffmpeg_path,
        source_url,
        &sub_dir,
        cookies,
        &inner.config.ytdlp,
        selection,
        force_keyframes_at_cuts,
        cancel.clone(),
        Some(atomics.callback()),
        Some(Arc::new(move || {
            notify.notify_one();
        })),
    )
    .await;

    let produced_path = match produced {
        Ok(path) => path,
        Err(err) => {
            let _ = tokio::fs::remove_dir_all(&sub_dir).await;
            return Err(err);
        }
    };

    let actual_ext = produced_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_ext.to_owned());

    let final_filename = build_display_filename(filename_stem, &actual_ext);
    let final_local_path = work_dir.join(format!("item_{idx:03}_{final_filename}"));
    remove_file_if_exists(&final_local_path).await;

    if let Err(err) = tokio::fs::rename(&produced_path, &final_local_path).await {
        let _ = tokio::fs::remove_dir_all(&sub_dir).await;
        return Err(AppError::Internal(format!(
            "failed to move yt-dlp output file: {err}"
        )));
    }
    let _ = tokio::fs::remove_dir_all(&sub_dir).await;
    Ok((final_filename, final_local_path))
}

async fn wait_until_available(
    available_at_epoch_secs: Option<i64>,
    cancel: &CancelToken,
) -> Result<(), AppError> {
    let Some(avail_secs) = available_at_epoch_secs else {
        return Ok(());
    };
    let now_secs = now_epoch_ms() / 1000;
    if avail_secs <= now_secs {
        return Ok(());
    }
    let wait_secs = (avail_secs - now_secs).saturating_add(1).min(120) as u64;
    tracing::info!(
        wait_secs,
        avail_secs,
        "Waiting for YouTube stream available_at pre-playback delay"
    );
    tokio::select! {
        _ = cancel.cancelled() => Err(AppError::Canceled("download canceled".to_owned())),
        _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => Ok(()),
    }
}

fn is_http_403_error(err: &AppError) -> bool {
    let AppError::Download(msg) = err else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    lower.contains("403") || lower.contains("forbidden")
}

async fn cleanup_item_partials(
    work_dir: &Path,
    short_id: &str,
    idx: usize,
    local_path: &Path,
    item: &ExtractedMedia,
) {
    remove_temp_with_part(local_path).await;
    let video_temp = work_dir.join(format!(".{short_id}_{idx}_v.{}", item.primary.ext));
    remove_temp_with_part(&video_temp).await;
    if let Some(ref audio) = item.audio {
        let audio_temp = work_dir.join(format!(".{short_id}_{idx}_a.{}", audio.ext));
        remove_temp_with_part(&audio_temp).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_single_item(
    inner: &Arc<JobManagerInner>,
    item: ExtractedMedia,
    final_path: &Path,
    compute_crc32: bool,
    resumable: bool,
    atomics: Arc<TrackProgressAtomics>,
    remux_notify: Arc<tokio::sync::Notify>,
    cancel: &CancelToken,
) -> Result<Option<u32>, AppError> {
    let dl = &inner.downloader;
    if item.primary.delivery == TrackDelivery::ManifestFfmpeg {
        let runner_cfg = ManifestRunnerConfig {
            global_permits: Some(Arc::clone(&inner.global_permits)),
            ..Default::default()
        };
        let notify = Arc::clone(&remux_notify);
        download_manifest(
            dl.transport(),
            &runner_cfg,
            &inner.config.ffmpeg_path,
            ManifestDownloadRequest {
                url: item.primary.url,
                output_path: final_path.to_path_buf(),
                headers: item.primary.headers,
            },
            cancel.clone(),
            Some(atomics.callback()),
            Some(Arc::new(move || {
                notify.notify_one();
            })),
        )
        .await
        .map(|_| None)
    } else {
        let mirrors = item
            .primary
            .mirrors
            .into_iter()
            .map(|m| DownloadMirror {
                url: m.url,
                headers: m.headers,
            })
            .collect();
        let req = DownloadRequest {
            url: item.primary.url,
            dest_path: final_path.to_path_buf(),
            headers: item.primary.headers,
            compute_crc32,
            resume: resumable,
        };

        dl.download_with_mirrors(req, mirrors, cancel.clone(), Some(atomics.callback()))
            .await
            .map(|res| res.crc32)
    }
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
    if !has_cookie
        && let Some(cookie_header) = build_cookie_header_for_url(cookies, &track.url)
    {
        track.headers.insert("Cookie".to_owned(), cookie_header);
    }
    for mirror in &mut track.mirrors {
        let mirror_has_cookie = mirror
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("cookie"));
        if !mirror_has_cookie
            && let Some(cookie_header) = build_cookie_header_for_url(cookies, &mirror.url)
        {
            mirror.headers.insert("Cookie".to_owned(), cookie_header);
        }
    }
}

fn spawn_job_progress_emitter(
    inner: Arc<JobManagerInner>,
    mut base_job: Job,
    run_id: Uuid,
    slots: Arc<Vec<Arc<TrackProgressAtomics>>>,
    remux_notify: Option<Arc<tokio::sync::Notify>>,
) -> tokio::task::JoinHandle<()> {
    let total_items = slots.len().max(1);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(BROADCAST_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_persist = Instant::now();

        loop {
            match &remux_notify {
                Some(notify) => {
                    tokio::select! {
                        _ = notify.notified() => {
                            let _ = update_and_broadcast(
                                &inner,
                                base_job.id,
                                run_id,
                                JobPatch {
                                    status: Some(JobStatus::Remuxing),
                                    progress_percent: Some(100.0),
                                    speed_bps: Some(0),
                                    ..JobPatch::default()
                                },
                            )
                            .await;
                            // Stop emitting Downloading snapshots once remuxing begins.
                            break;
                        }
                        _ = ticker.tick() => {}
                    }
                }
                None => {
                    ticker.tick().await;
                }
            }

            if !is_current_run(&inner, base_job.id, run_id) {
                break;
            }

            let mut downloaded = 0u64;
            let mut total_sum = 0u64;
            let mut all_known = true;
            let mut speed = 0u64;
            let mut frac_sum = 0.0f32;

            for slot in slots.iter() {
                let d = slot.downloaded.load(Ordering::Relaxed);
                let t = slot.total.load(Ordering::Relaxed);
                let s = slot.speed.load(Ordering::Relaxed);
                downloaded = downloaded.saturating_add(d);
                speed = speed.saturating_add(s);
                if t > 0 {
                    total_sum = total_sum.saturating_add(t);
                    frac_sum += (d as f32 / t as f32).clamp(0.0, 1.0);
                } else {
                    all_known = false;
                }
            }

            let total_opt = if all_known && total_sum > 0 {
                Some(total_sum)
            } else {
                None
            };
            let progress_percent = ((frac_sum / total_items as f32) * 100.0).clamp(0.0, 100.0);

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

fn short_uuid(id: Uuid) -> String {
    let hex = id.simple().to_string();
    hex.chars().take(8).collect()
}

fn build_display_filename(stem: &str, ext: &str) -> String {
    let cleaned_stem: String = stem
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed_stem = cleaned_stem.trim().trim_matches('.').trim();
    let base_stem = if trimmed_stem.is_empty() {
        "media".to_owned()
    } else {
        trimmed_stem.chars().take(120).collect()
    };
    let cleaned_ext: String = ext
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    if cleaned_ext.is_empty() {
        base_stem
    } else {
        format!("{base_stem}.{cleaned_ext}")
    }
}

fn sanitize_windows_safe_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    let limited: String = trimmed.chars().take(140).collect();
    if limited.is_empty() {
        "media".to_owned()
    } else if crate::extractors::types::is_windows_reserved_name(&limited) {
        format!("_{limited}")
    } else {
        limited
    }
}

fn sanitize_storage_key_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    let limited: String = trimmed.chars().take(120).collect();
    if limited.is_empty() {
        "media".to_owned()
    } else {
        limited
    }
}

async fn remove_temp_with_part(path: &Path) {
    remove_file_if_exists(path).await;
    let mut part: OsString = path.as_os_str().to_os_string();
    part.push(".part");
    let part_path = Path::new(&part);
    remove_file_if_exists(part_path).await;
    crate::downloaders::checkpoint::remove_checkpoint_if_exists(part_path).await;
}

async fn remove_file_if_exists(path: &Path) {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }
}

pub async fn cleanup_temp_dir(temp_dir: &Path) -> usize {
    let Ok(mut entries) = tokio::fs::read_dir(temp_dir).await else {
        return 0;
    };

    let mut removed = 0usize;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(ft) = entry.file_type().await else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            if tokio::fs::remove_dir_all(&path).await.is_ok() {
                removed = removed.saturating_add(1);
            }
        } else if tokio::fs::remove_file(&path).await.is_ok() {
            removed = removed.saturating_add(1);
        }
    }

    removed
}

fn inspect_cache_key(source_url: &str) -> String {
    source_url.trim().to_owned()
}

fn store_inspect_cache(
    cache: &Arc<Mutex<HashMap<String, CachedInspectEntry>>>,
    key: String,
    raw_ytdlp_json: String,
) {
    let now = Instant::now();
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|_, v| v.expires_at > now);
    if guard.len() >= INSPECT_CACHE_MAX_ENTRIES
        && let Some(oldest_key) = guard
            .iter()
            .min_by_key(|(_, v)| v.expires_at)
            .map(|(k, _)| k.clone())
    {
        guard.remove(&oldest_key);
    }
    guard.insert(
        key,
        CachedInspectEntry {
            raw_ytdlp_json,
            expires_at: now + INSPECT_CACHE_TTL,
        },
    );
}

fn load_inspect_cache(
    cache: &Arc<Mutex<HashMap<String, CachedInspectEntry>>>,
    key: &str,
) -> Option<String> {
    let now = Instant::now();
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.get(key) {
        if entry.expires_at > now {
            return Some(entry.raw_ytdlp_json.clone());
        }
        guard.remove(key);
    }
    None
}

fn build_direct_inspect_result(
    source_url: &str,
    title: Option<String>,
    item: &DirectMediaItem,
) -> InspectResult {
    let platform = detect_platform(source_url);
    let mut video_options = Vec::new();
    let mut audio_options = Vec::new();

    let is_manifest = item.delivery == TrackDelivery::ManifestFfmpeg;
    let inferred_ext =
        crate::extractors::types::infer_extension_from_url(&item.url, item.media_kind);
    match item.media_kind {
        MediaKind::Audio => {
            audio_options.push(FormatOption {
                id: "direct_audio_0".to_owned(),
                label: "Audio".to_owned(),
                ext: if is_manifest {
                    "m4a".to_owned()
                } else {
                    inferred_ext
                },
                height: None,
                width: None,
                fps: None,
                vcodec: None,
                acodec: None,
                tbr_kbps: None,
                abr_kbps: None,
                filesize_bytes: None,
                has_video: false,
                has_audio: true,
                protocol: Some(if is_manifest { "manifest" } else { "https" }.to_owned()),
                note: None,
                language: None,
                is_direct_fallback: true,
            });
        }
        MediaKind::Image => {}
        _ => {
            video_options.push(FormatOption {
                id: "direct_video_0".to_owned(),
                label: "Video".to_owned(),
                ext: if is_manifest {
                    "mp4".to_owned()
                } else {
                    inferred_ext
                },
                height: None,
                width: None,
                fps: None,
                vcodec: None,
                acodec: None,
                tbr_kbps: None,
                abr_kbps: None,
                filesize_bytes: None,
                has_video: true,
                has_audio: true,
                protocol: Some(if is_manifest { "manifest" } else { "https" }.to_owned()),
                note: None,
                language: None,
                is_direct_fallback: true,
            });
        }
    }

    let media_kind = if !video_options.is_empty() {
        MediaKind::Video
    } else if !audio_options.is_empty() {
        MediaKind::Audio
    } else {
        MediaKind::Image
    };

    let default_video_id = video_options.first().map(|o| o.id.clone());
    let default_audio_id = audio_options.first().map(|o| o.id.clone());

    let (thumbnail_url, thumbnail_kind, thumbnail_headers) = match media_kind {
        MediaKind::Image => (
            Some(item.url.clone()),
            PreviewSourceKind::Image,
            item.headers.clone(),
        ),
        MediaKind::Video => (
            Some(item.url.clone()),
            PreviewSourceKind::VideoStream,
            item.headers.clone(),
        ),
        _ => (None, PreviewSourceKind::Image, HashMap::new()),
    };

    InspectResult {
        source_url: source_url.to_owned(),
        platform,
        media_kind,
        title,
        duration_seconds: None,
        thumbnail_url,
        thumbnail_kind,
        thumbnail_fallback_urls: Vec::new(),
        thumbnail_headers,
        video_options,
        audio_options,
        default_video_id,
        default_audio_id,
        item_count: 1,
    }
}

fn apply_selection_to_direct_extraction(res: &mut ExtractionResult, selection: &FormatSelection) {
    if res.items.len() != 1 {
        return;
    }
    let item = &mut res.items[0];
    match selection.download_mode {
        DownloadMode::VideoOnly => {
            if item.kind == MediaKind::Video {
                item.strip_audio = true;
                item.output_ext = "mp4".to_owned();
            }
        }
        DownloadMode::AudioOnly => {
            res.media_kind = MediaKind::Audio;
            item.output_ext = "mp3".to_owned();
        }
        DownloadMode::Merged => {
            if item.kind == MediaKind::Video {
                item.output_ext = "mp4".to_owned();
            } else if item.kind == MediaKind::Audio {
                item.output_ext = "mp3".to_owned();
            }
        }
        DownloadMode::Auto => {}
    }
}

fn apply_download_mode_to_extraction(res: &mut ExtractionResult, mode: DownloadMode) {
    if mode == DownloadMode::Auto {
        return;
    }
    for item in &mut res.items {
        apply_download_mode_to_item(item, mode);
    }
    if res.items.len() == 1
        && mode == DownloadMode::AudioOnly
        && res.items[0].kind == MediaKind::Audio
    {
        res.media_kind = MediaKind::Audio;
    }
}

fn ensure_inspect_thumbnail_cookie(res: &mut InspectResult, cookies: Option<&[CookieItem]>) {
    let (Some(thumb_url), Some(cookie_list)) = (res.thumbnail_url.as_deref(), cookies) else {
        return;
    };
    if cookie_list.is_empty()
        || res
            .thumbnail_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("cookie"))
    {
        return;
    }
    if let Some(cookie_header) = build_cookie_header_for_url(cookie_list, thumb_url) {
        res.thumbnail_headers
            .insert("Cookie".to_owned(), cookie_header);
    }
}

fn apply_gallery_dl_thumbnail_override(res: &mut InspectResult, gdl_res: &ExtractionResult) {
    let old_primary = res.thumbnail_url.clone();
    let (new_primary, new_headers) = if let Some(ref url) = gdl_res.thumbnail_url {
        (Some(url.clone()), gdl_res.thumbnail_headers.clone())
    } else if let Some(first_image) = gdl_res.items.iter().find(|i| i.kind == MediaKind::Image) {
        (
            Some(first_image.primary.url.clone()),
            first_image.primary.headers.clone(),
        )
    } else {
        return;
    };

    let mut fallbacks = Vec::new();
    for item in &gdl_res.items {
        if item.kind != MediaKind::Image {
            continue;
        }
        let u = &item.primary.url;
        if new_primary.as_deref() != Some(u.as_str()) && !fallbacks.contains(u) {
            fallbacks.push(u.clone());
            if fallbacks.len() >= 2 {
                break;
            }
        }
    }
    if fallbacks.len() < 2
        && let Some(prev) = old_primary
        && new_primary.as_deref() != Some(prev.as_str())
        && !fallbacks.contains(&prev)
    {
        fallbacks.push(prev);
    }

    res.thumbnail_url = new_primary;
    res.thumbnail_headers = new_headers;
    res.thumbnail_fallback_urls = fallbacks;
}

fn build_gallery_dl_inspect_result(
    source_url: String,
    platform: Platform,
    gdl_res: ExtractionResult,
) -> InspectResult {
    let (thumbnail_url, thumbnail_headers) = if let Some(url) = gdl_res.thumbnail_url {
        (Some(url), gdl_res.thumbnail_headers)
    } else if let Some(first_image) = gdl_res.items.iter().find(|i| i.kind == MediaKind::Image) {
        (
            Some(first_image.primary.url.clone()),
            first_image.primary.headers.clone(),
        )
    } else {
        (None, HashMap::new())
    };

    let mut thumbnail_fallback_urls = Vec::new();
    for item in &gdl_res.items {
        if item.kind != MediaKind::Image {
            continue;
        }
        let u = &item.primary.url;
        if thumbnail_url.as_deref() != Some(u.as_str()) && !thumbnail_fallback_urls.contains(u) {
            thumbnail_fallback_urls.push(u.clone());
            if thumbnail_fallback_urls.len() >= 2 {
                break;
            }
        }
    }

    InspectResult {
        source_url,
        platform,
        media_kind: gdl_res.media_kind,
        title: gdl_res.title,
        duration_seconds: None,
        thumbnail_url,
        thumbnail_kind: PreviewSourceKind::Image,
        thumbnail_fallback_urls,
        thumbnail_headers,
        video_options: Vec::new(),
        audio_options: Vec::new(),
        default_video_id: None,
        default_audio_id: None,
        item_count: gdl_res.items.len(),
    }
}

fn merge_facebook_post_items(
    gdl: ExtractionResult,
    ytdlp: ExtractionResult,
) -> ExtractionResult {
    if gdl.items.iter().any(|i| i.kind == MediaKind::Video) {
        return gdl;
    }

    let title = gdl
        .title
        .filter(|t| !t.trim().is_empty())
        .or_else(|| ytdlp.title.filter(|t| !t.trim().is_empty()));
    let mut items = gdl.items;
    items.extend(ytdlp.items);

    let total_items = items.len();
    for (idx, item) in items.iter_mut().enumerate() {
        let base_title = item
            .title
            .as_deref()
            .or(title.as_deref())
            .unwrap_or("media");
        let sanitized = sanitize_filename(base_title, MAX_STEM_LEN);
        item.filename_stem = if total_items > 1 {
            format!("{sanitized}_{:02}", idx + 1)
        } else {
            sanitized
        };
    }

    let (thumbnail_url, thumbnail_headers) = if gdl.thumbnail_url.is_some() {
        (gdl.thumbnail_url, gdl.thumbnail_headers)
    } else {
        (ytdlp.thumbnail_url, ytdlp.thumbnail_headers)
    };

    ExtractionResult {
        platform: gdl.platform,
        lane: gdl.lane,
        media_kind: MediaKind::Album,
        title,
        thumbnail_url,
        thumbnail_headers,
        items,
    }
}

async fn resolve_facebook_share_url(
    transport: &TransportPool,
    url: &str,
    cookies: Option<&[CookieItem]>,
    cancel: &CancelToken,
) -> (String, bool) {
    if !is_facebook_share_url(url) {
        return (url.to_owned(), false);
    }
    let Some(final_url) = fetch_final_redirect_url(transport, url, cookies, cancel).await else {
        return (url.to_owned(), false);
    };
    match accept_facebook_resolved_url(&final_url) {
        Some(resolved) => (resolved, false),
        None => {
            let blocked_login = is_facebook_login_or_checkpoint_url(&final_url);
            (url.to_owned(), blocked_login)
        }
    }
}

fn format_combined_fallback_error(
    ytdlp_err: &AppError,
    gallery_dl_err: &AppError,
    fb_share_login_redirect: bool,
) -> AppError {
    let hint = if fb_share_login_redirect {
        "; facebook share url redirected to login"
    } else {
        ""
    };
    AppError::ExternalTool(format!(
        "yt-dlp failed: {ytdlp_err}; gallery-dl fallback failed: {gallery_dl_err}{hint}"
    ))
}

fn is_facebook_login_or_checkpoint_url(final_url: &str) -> bool {
    if detect_platform(final_url) != Platform::Facebook {
        return false;
    }
    let (path, _) = url_path_and_query(final_url);
    let path_lower = path.to_ascii_lowercase();
    path_lower.starts_with("/login") || path_lower.starts_with("/checkpoint")
}

async fn fetch_final_redirect_url(
    transport: &TransportPool,
    url: &str,
    cookies: Option<&[CookieItem]>,
    cancel: &CancelToken,
) -> Option<String> {
    let mut req = transport
        .retry_client()
        .get(url)
        .header(reqwest::header::USER_AGENT, DEFAULT_USER_AGENT)
        .timeout(FB_SHARE_RESOLVE_TIMEOUT);
    if let Some(cookie_list) = cookies
        && !cookie_list.is_empty()
        && let Some(cookie_header) = build_cookie_header_for_url(cookie_list, url)
    {
        req = req.header(reqwest::header::COOKIE, cookie_header);
    }

    let resp = tokio::select! {
        _ = cancel.cancelled() => return None,
        res = req.send() => res.ok()?,
    };
    let final_url = resp.url().as_str().to_owned();
    drop(resp);
    Some(final_url)
}

fn accept_facebook_resolved_url(final_url: &str) -> Option<String> {
    if detect_platform(final_url) != Platform::Facebook {
        return None;
    }
    let (path, query) = url_path_and_query(final_url);
    let path_lower = path.to_ascii_lowercase();
    let trimmed_path = path_lower.trim_end_matches('/');

    if matches!(trimmed_path, "/login" | "/login.php") {
        let next_raw = query?.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            k.eq_ignore_ascii_case("next").then_some(v)
        })?;
        let decoded = percent_decode_query_value(next_raw);
        let decoded_trimmed = decoded.trim();
        if !(decoded_trimmed.starts_with("http://") || decoded_trimmed.starts_with("https://")) {
            return None;
        }
        if detect_platform(decoded_trimmed) != Platform::Facebook {
            return None;
        }
        let (next_path, _) = url_path_and_query(decoded_trimmed);
        if is_facebook_blocked_redirect_path(&next_path.to_ascii_lowercase()) {
            return None;
        }
        return Some(decoded_trimmed.to_owned());
    }

    if is_facebook_blocked_redirect_path(&path_lower) {
        return None;
    }

    Some(final_url.to_owned())
}

fn is_facebook_blocked_redirect_path(path_lower: &str) -> bool {
    path_lower.starts_with("/login")
        || path_lower.starts_with("/checkpoint")
        || path_lower.starts_with("/cookie/consent")
        || path_lower.starts_with("/recover")
}

fn url_path_and_query(url: &str) -> (&str, Option<&str>) {
    let without_scheme = match url.split_once("://") {
        Some((_, rest)) => rest,
        None => url,
    };
    let after_auth = match without_scheme.find('/') {
        Some(idx) => &without_scheme[idx..],
        None => "/",
    };
    let without_frag = after_auth.split('#').next().unwrap_or(after_auth);
    match without_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_frag, None),
    }
}

fn percent_decode_query_value(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloaders::transport::TransportConfig;
    use axum::Router;
    use axum::http::HeaderMap;
    use axum::http::StatusCode;
    use axum::http::header;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use tokio::net::TcpListener;

    #[test]
    fn accept_facebook_resolved_url_handles_valid_blocked_and_login_next() {
        assert_eq!(
            accept_facebook_resolved_url("https://www.facebook.com/page/posts/12345"),
            Some("https://www.facebook.com/page/posts/12345".to_owned())
        );
        assert_eq!(
            accept_facebook_resolved_url(
                "https://www.facebook.com/login?next=https%3A%2F%2Fwww.facebook.com%2Fuser%2Fposts%2F999%3Fref%3Dshare"
            ),
            Some("https://www.facebook.com/user/posts/999?ref=share".to_owned())
        );
        assert_eq!(
            accept_facebook_resolved_url(
                "https://m.facebook.com/login.php/?ref=1&next=https%3A%2F%2Fwww.facebook.com%2Freel%2F42"
            ),
            Some("https://www.facebook.com/reel/42".to_owned())
        );
        assert_eq!(
            accept_facebook_resolved_url("https://www.facebook.com/login/"),
            None
        );
        assert_eq!(
            accept_facebook_resolved_url(
                "https://www.facebook.com/login?next=https%3A%2F%2Fwww.facebook.com%2Fcheckpoint%2F1"
            ),
            None
        );
        assert_eq!(
            accept_facebook_resolved_url(
                "https://www.facebook.com/login?next=https%3A%2F%2Fevil.example.com%2Fpost"
            ),
            None
        );
        assert_eq!(
            accept_facebook_resolved_url("https://www.facebook.com/checkpoint/123"),
            None
        );
        assert_eq!(
            accept_facebook_resolved_url("https://www.facebook.com/cookie/consent/"),
            None
        );
        assert_eq!(
            accept_facebook_resolved_url("https://www.facebook.com/recover/initiate"),
            None
        );
        assert_eq!(
            accept_facebook_resolved_url("https://example.com/page/posts/1"),
            None
        );
    }

    #[tokio::test]
    async fn fetch_final_redirect_url_follows_redirect_and_unwraps_login_next() {
        let saw_ua = Arc::new(Mutex::new(None::<String>));
        let saw_ua_c = Arc::clone(&saw_ua);
        let saw_cookie = Arc::new(Mutex::new(None::<String>));
        let saw_cookie_c = Arc::clone(&saw_cookie);

        let router = Router::new()
            .route(
                "/share/p/abc",
                get(move |headers: HeaderMap| {
                    let saw_ua_c = Arc::clone(&saw_ua_c);
                    let saw_cookie_c = Arc::clone(&saw_cookie_c);
                    async move {
                        *saw_ua_c.lock().unwrap_or_else(|e| e.into_inner()) = headers
                            .get(header::USER_AGENT)
                            .and_then(|v| v.to_str().ok())
                            .map(ToOwned::to_owned);
                        *saw_cookie_c.lock().unwrap_or_else(|e| e.into_inner()) = headers
                            .get(header::COOKIE)
                            .and_then(|v| v.to_str().ok())
                            .map(ToOwned::to_owned);
                        (
                            StatusCode::FOUND,
                            [(
                                header::LOCATION,
                                "/login?next=https%3A%2F%2Fwww.facebook.com%2Fpage%2Fposts%2F777",
                            )],
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/login",
                get(|| async { (StatusCode::OK, "login page").into_response() }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let transport = TransportPool::new(TransportConfig::default()).expect("transport");
        let cookies = vec![CookieItem {
            domain: "127.0.0.1".to_owned(),
            name: "c_user".to_owned(),
            value: "42".to_owned(),
            path: Some("/".to_owned()),
            secure: Some(false),
            expires: None,
            http_only: Some(true),
        }];
        let (_, cancel) = cancel_pair();

        let final_url = fetch_final_redirect_url(
            &transport,
            &format!("http://{addr}/share/p/abc"),
            Some(&cookies),
            &cancel,
        )
        .await
        .expect("redirect url");

        assert!(final_url.contains("/login?next="), "got {final_url}");
        let (path, query) = url_path_and_query(&final_url);
        let fb_equivalent = format!(
            "https://www.facebook.com{path}{}",
            query.map(|q| format!("?{q}")).unwrap_or_default()
        );
        assert_eq!(
            accept_facebook_resolved_url(&fb_equivalent),
            Some("https://www.facebook.com/page/posts/777".to_owned())
        );
        assert_eq!(
            saw_ua.lock().unwrap_or_else(|e| e.into_inner()).as_deref(),
            Some(DEFAULT_USER_AGENT)
        );
        assert_eq!(
            saw_cookie
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref(),
            Some("c_user=42")
        );

        server.abort();
    }

    #[test]
    fn merge_facebook_post_items_combines_images_and_video_or_prefers_gdl_with_video() {
        let make_item = |kind: MediaKind, title: &str, url: &str, ext: &str| ExtractedMedia {
            kind,
            title: Some(title.to_owned()),
            filename_stem: title.to_owned(),
            primary: ExtractedTrack {
                url: url.to_owned(),
                ext: ext.to_owned(),
                headers: HashMap::new(),
                delivery: TrackDelivery::DirectHttp,
                mirrors: Vec::new(),
                vcodec: None,
                acodec: None,
            },
            audio: None,
            output_ext: ext.to_owned(),
            available_at_epoch_secs: None,
            requires_ytdlp_downloader: false,
            strip_audio: false,
            force_keyframes_at_cuts: false,
        };

        let gdl_images = ExtractionResult {
            platform: Platform::Facebook,
            lane: JobLane::Server,
            media_kind: MediaKind::Album,
            title: Some("Mixed Post".to_owned()),
            thumbnail_url: None,
            thumbnail_headers: HashMap::new(),
            items: vec![
                make_item(MediaKind::Image, "Img One", "https://fb/1.jpg", "jpg"),
                make_item(MediaKind::Image, "Img Two", "https://fb/2.jpg", "jpg"),
            ],
        };
        let ytdlp_video = ExtractionResult {
            platform: Platform::Facebook,
            lane: JobLane::Server,
            media_kind: MediaKind::Video,
            title: Some("YT Video Title".to_owned()),
            thumbnail_url: None,
            thumbnail_headers: HashMap::new(),
            items: vec![make_item(
                MediaKind::Video,
                "Vid Three",
                "https://fb/3.mp4",
                "mp4",
            )],
        };

        let merged = merge_facebook_post_items(gdl_images, ytdlp_video.clone());
        assert_eq!(merged.media_kind, MediaKind::Album);
        assert_eq!(merged.title.as_deref(), Some("Mixed Post"));
        assert_eq!(merged.items.len(), 3);
        assert_eq!(merged.items[0].kind, MediaKind::Image);
        assert_eq!(merged.items[0].filename_stem, "Img_One_01");
        assert_eq!(merged.items[1].kind, MediaKind::Image);
        assert_eq!(merged.items[1].filename_stem, "Img_Two_02");
        assert_eq!(merged.items[2].kind, MediaKind::Video);
        assert_eq!(merged.items[2].filename_stem, "Vid_Three_03");

        let gdl_with_video = ExtractionResult {
            platform: Platform::Facebook,
            lane: JobLane::Server,
            media_kind: MediaKind::Album,
            title: Some("GDL Complete".to_owned()),
            thumbnail_url: None,
            thumbnail_headers: HashMap::new(),
            items: vec![
                make_item(MediaKind::Image, "Img", "https://fb/1.jpg", "jpg"),
                make_item(MediaKind::Video, "Vid", "https://fb/2.mp4", "mp4"),
            ],
        };
        let kept = merge_facebook_post_items(gdl_with_video.clone(), ytdlp_video);
        assert_eq!(kept, gdl_with_video);
    }

    #[test]
    fn apply_download_mode_to_extraction_video_only_strips_audio_and_skips_images() {
        let make_item = |kind: MediaKind, url: &str, ext: &str| ExtractedMedia {
            kind,
            title: Some("item".to_owned()),
            filename_stem: "item".to_owned(),
            primary: ExtractedTrack {
                url: url.to_owned(),
                ext: ext.to_owned(),
                headers: HashMap::new(),
                delivery: TrackDelivery::DirectHttp,
                mirrors: Vec::new(),
                vcodec: None,
                acodec: None,
            },
            audio: None,
            output_ext: ext.to_owned(),
            available_at_epoch_secs: None,
            requires_ytdlp_downloader: false,
            strip_audio: false,
            force_keyframes_at_cuts: false,
        };

        let mut single_video = ExtractionResult {
            platform: Platform::Tiktok,
            lane: JobLane::Server,
            media_kind: MediaKind::Video,
            title: Some("Solo".to_owned()),
            thumbnail_url: None,
            thumbnail_headers: HashMap::new(),
            items: vec![make_item(MediaKind::Video, "https://cdn/v.webm", "webm")],
        };
        apply_download_mode_to_extraction(&mut single_video, DownloadMode::VideoOnly);
        assert_eq!(single_video.items[0].kind, MediaKind::Video);
        assert!(single_video.items[0].strip_audio);
        assert_eq!(single_video.items[0].output_ext, "mp4");

        let mut mixed_album = ExtractionResult {
            platform: Platform::Instagram,
            lane: JobLane::Server,
            media_kind: MediaKind::Album,
            title: Some("Mix".to_owned()),
            thumbnail_url: None,
            thumbnail_headers: HashMap::new(),
            items: vec![
                make_item(MediaKind::Image, "https://cdn/p.jpg", "jpg"),
                make_item(MediaKind::Video, "https://cdn/v.mp4", "mp4"),
            ],
        };
        apply_download_mode_to_extraction(&mut mixed_album, DownloadMode::VideoOnly);
        assert_eq!(mixed_album.items[0].kind, MediaKind::Image);
        assert!(!mixed_album.items[0].strip_audio);
        assert_eq!(mixed_album.items[0].output_ext, "jpg");
        assert_eq!(mixed_album.items[1].kind, MediaKind::Video);
        assert!(mixed_album.items[1].strip_audio);
        assert_eq!(mixed_album.items[1].output_ext, "mp4");
    }

    #[test]
    fn sanitize_windows_safe_filename_prefixes_reserved_names() {
        assert_eq!(sanitize_windows_safe_filename("CON"), "_CON");
        assert_eq!(sanitize_windows_safe_filename("CON.mp4"), "_CON.mp4");
        assert_eq!(sanitize_windows_safe_filename("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_windows_safe_filename("aux.jpg"), "_aux.jpg");
        assert_eq!(sanitize_windows_safe_filename("NUL"), "_NUL");
        assert_eq!(sanitize_windows_safe_filename("normal.mp4"), "normal.mp4");
    }
}
