use std::sync::Arc;

use axum::Extension;
use axum::Json;
use axum::body::Body;
use axum::body::Bytes;
use axum::extract::Path;
use axum::extract::Query;
use axum::extract::Request;
use axum::extract::State;
use axum::http::HeaderValue;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::Response;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use crate::ApiError;
use crate::api::account::load_user_cookies;
use crate::api::auth::AuthUser;
use crate::api::state::AppState;
use crate::signed_link::LinkTarget;
use crate::signed_link::sign_link;
use crate::signed_link::verify_link;
use crate::zip_stream::stream_zip_archive_from_storage;
use smf_core::core::error::AppError;
use smf_core::core::manager::CreateJobInput;
use smf_core::core::manager::InspectInput;
use smf_core::core::models::DownloadMode;
use smf_core::core::models::Job;
use smf_core::core::models::JobStatus;
use smf_core::core::models::detect_platform;
use smf_core::core::models::now_epoch_ms;
use smf_core::core::zip_store::prepare_zip_entries_from_stored_files;
use smf_core::extractors::CookieItem;
use smf_core::extractors::InspectResult;
use smf_core::extractors::decode_cookie_code;
use smf_core::storage::build_content_disposition_string;

#[derive(Debug, Deserialize)]
pub struct InspectRequest {
    pub source_url: String,
    #[serde(default)]
    pub cookie_code: Option<String>,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateJobRequest {
    pub source_url: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub cookie_code: Option<String>,
    #[serde(default)]
    pub video_format_id: Option<String>,
    #[serde(default)]
    pub audio_format_id: Option<String>,
    #[serde(default)]
    pub download_mode: Option<DownloadMode>,
}

fn decode_optional_cookie_code(raw: Option<&str>) -> Result<Option<Vec<CookieItem>>, AppError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    decode_cookie_code(trimmed).map(Some)
}

async fn resolve_cookies(
    state: &AppState,
    user_id: Uuid,
    explicit_cookie_code: Option<&str>,
) -> Result<Option<Vec<CookieItem>>, AppError> {
    if let Some(items) = decode_optional_cookie_code(explicit_cookie_code)? {
        return Ok(Some(items));
    }
    Ok(load_user_cookies(state, user_id).await)
}

async fn get_owned_job(state: &AppState, user_id: Uuid, id: Uuid) -> Result<Job, AppError> {
    let job = state.manager.get_job(id).await?;
    if job.owner_id != Some(user_id) {
        return Err(AppError::NotFound(format!("job {id} not found")));
    }
    Ok(job)
}

#[derive(Debug, Default, Deserialize)]
pub struct RetryJobRequest {
    #[serde(default)]
    pub cookie_code: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiJob {
    #[serde(flatten)]
    pub job: Job,
    pub error_code: Option<&'static str>,
    pub user_error_message: Option<String>,
    pub requires_cookie: bool,
}

impl From<Job> for ApiJob {
    fn from(job: Job) -> Self {
        let (error_code, user_error_message, requires_cookie) = if job.status == JobStatus::Failed {
            let user_err = smf_core::format_job_error(
                job.platform,
                job.error_message.as_deref(),
                smf_core::ClientSurface::Web,
            );
            (
                Some(user_err.code),
                Some(user_err.message),
                user_err.requires_cookie,
            )
        } else {
            (None, None, false)
        };
        Self {
            job,
            error_code,
            user_error_message,
            requires_cookie,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct DeleteJobResponse {
    pub deleted: bool,
    pub id: Uuid,
}

#[derive(Debug, Serialize)]
pub struct ClearHistoryResponse {
    pub deleted_count: usize,
}

#[derive(Debug, Deserialize)]
pub struct SignedDownloadQuery {
    pub exp: i64,
    pub sig: String,
}

#[derive(Debug, Serialize)]
pub struct DownloadLinkResponse {
    pub url: String,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: u64,
    pub expires_at_ms: i64,
    pub expires_in_seconds: u64,
}

pub async fn list_jobs(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Result<Json<Vec<ApiJob>>, ApiError> {
    let jobs = state.db.list_jobs_for_user(user.id, 200, 0).await?;
    Ok(Json(jobs.into_iter().map(ApiJob::from).collect()))
}

pub async fn clear_job_history(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Result<Json<ClearHistoryResponse>, ApiError> {
    let terminal_jobs = state.db.list_terminal_jobs_for_user(user.id).await?;
    let mut deleted_count = 0usize;
    for job in terminal_jobs {
        match state.manager.delete_job(job.id).await {
            Ok(()) => deleted_count = deleted_count.saturating_add(1),
            Err(AppError::NotFound(_)) => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(Json(ClearHistoryResponse { deleted_count }))
}

pub async fn inspect_media(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<InspectRequest>,
) -> Result<Json<InspectResult>, ApiError> {
    let platform = detect_platform(&req.source_url);
    let cookies = resolve_cookies(&state, user.id, req.cookie_code.as_deref())
        .await
        .map_err(|err| ApiError::with_platform(err, platform))?;
    let input = InspectInput {
        source_url: req.source_url,
        cookies,
        referer: req.referer,
        origin: req.origin,
    };
    let mut result = state
        .manager
        .inspect_url(input)
        .await
        .map_err(|err| ApiError::with_platform(err, platform))?;
    if let Some(raw_thumb) = result.thumbnail_url.take() {
        let fallback_urls = std::mem::take(&mut result.thumbnail_fallback_urls);
        let headers = std::mem::take(&mut result.thumbnail_headers);
        let token = state.preview_store.register(
            user.id,
            result.thumbnail_kind,
            raw_thumb,
            fallback_urls,
            headers,
        );
        result.thumbnail_url = Some(format!("/api/inspect/thumbnail/{token}"));
    }
    Ok(Json(result))
}

pub async fn get_inspect_thumbnail(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(token): Path<String>,
) -> Result<Response, ApiError> {
    let target = state
        .preview_store
        .get_for_owner(&token, user.id)
        .ok_or_else(|| AppError::NotFound("thumbnail preview not found or expired".to_owned()))?;

    let image = if let Some(cached) = target.cached_image {
        cached
    } else {
        let _video_permit = if target.kind == smf_core::PreviewSourceKind::VideoStream {
            state.preview_store.acquire_video_permit().await
        } else {
            None
        };
        let opts = smf_core::preview::PreviewFetchOptions {
            allow_private_ips: state.allow_private_preview_hosts,
            ffmpeg_path: Some(state.config.ffmpeg_path.clone()),
            temp_dir: Some(state.config.temp_dir.clone()),
            transcode_avif_to_jpeg: false,
            ..Default::default()
        };
        let fetched = smf_core::preview::fetch_preview(
            target.kind,
            &target.primary_url,
            &target.fallback_urls,
            &target.headers,
            &opts,
        )
        .await?;
        state
            .preview_store
            .put_cached_image(&token, user.id, fetched.clone());
        fetched
    };

    let mut response = Response::new(Body::from(image.bytes));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(image.content_type),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    response.headers_mut().insert(
        header::HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=300"),
    );
    Ok(response)
}

pub async fn create_job(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<CreateJobRequest>,
) -> Result<(StatusCode, Json<ApiJob>), ApiError> {
    let platform = detect_platform(&req.source_url);
    let cookies = resolve_cookies(&state, user.id, req.cookie_code.as_deref())
        .await
        .map_err(|err| ApiError::with_platform(err, platform))?;
    let input = CreateJobInput {
        owner_id: Some(user.id),
        source_url: req.source_url,
        title: req.title,
        referer: req.referer,
        origin: req.origin,
        cookies,
        video_format_id: req.video_format_id,
        audio_format_id: req.audio_format_id,
        download_mode: req.download_mode,
    };
    let job = state
        .manager
        .submit_job(input)
        .await
        .map_err(|err| ApiError::with_platform(err, platform))?;
    Ok((StatusCode::CREATED, Json(ApiJob::from(job))))
}

pub async fn get_job(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiJob>, ApiError> {
    let job = get_owned_job(&state, user.id, id).await?;
    Ok(Json(ApiJob::from(job)))
}

pub async fn cancel_job(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiJob>, ApiError> {
    let _ = get_owned_job(&state, user.id, id).await?;
    let job = state.manager.cancel_job(id).await?;
    Ok(Json(ApiJob::from(job)))
}

pub async fn retry_job(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<Uuid>,
    body: Bytes,
) -> Result<Json<ApiJob>, ApiError> {
    let _ = get_owned_job(&state, user.id, id).await?;
    let explicit_cookie = if body.is_empty() {
        None
    } else {
        let req: RetryJobRequest = serde_json::from_slice(&body)
            .map_err(|e| AppError::BadRequest(format!("invalid JSON body: {e}")))?;
        req.cookie_code
    };
    let cookies = resolve_cookies(&state, user.id, explicit_cookie.as_deref()).await?;
    let job = state.manager.retry_job(id, cookies).await?;
    Ok(Json(ApiJob::from(job)))
}

pub async fn delete_job(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<Uuid>,
) -> Result<Json<DeleteJobResponse>, ApiError> {
    let _ = get_owned_job(&state, user.id, id).await?;
    state.manager.delete_job(id).await?;
    Ok(Json(DeleteJobResponse { deleted: true, id }))
}

pub async fn get_job_file_link(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path((id, index)): Path<(Uuid, usize)>,
) -> Result<Json<DownloadLinkResponse>, ApiError> {
    let job = get_owned_job(&state, user.id, id).await?;
    let (expires_at_ms, remaining_secs) =
        ensure_job_not_expired(&job, state.config.file_ttl_seconds)?;
    let file = job
        .output_files
        .get(index)
        .ok_or_else(|| AppError::NotFound("file not available".to_owned()))?;

    let exp_secs = compute_exp_secs(expires_at_ms);
    let sig = sign_link(
        &state.config.session_secret,
        LinkTarget::File { job_id: id, index },
        exp_secs,
    );
    let url = format_signed_url(
        state.config.public_base_url.as_deref(),
        &format!("/dl/file/{id}/{index}"),
        exp_secs,
        &sig,
    );

    Ok(Json(DownloadLinkResponse {
        url,
        filename: file.filename.clone(),
        content_type: file.content_type.clone(),
        size_bytes: file.size_bytes,
        expires_at_ms,
        expires_in_seconds: remaining_secs,
    }))
}

pub async fn get_job_archive_link(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<Uuid>,
) -> Result<Json<DownloadLinkResponse>, ApiError> {
    let job = get_owned_job(&state, user.id, id).await?;
    let (expires_at_ms, remaining_secs) =
        ensure_job_not_expired(&job, state.config.file_ttl_seconds)?;
    let (_, content_length) = prepare_zip_entries_from_stored_files(&job.output_files)?;
    let archive_name = build_archive_name(&job, id);

    let exp_secs = compute_exp_secs(expires_at_ms);
    let sig = sign_link(
        &state.config.session_secret,
        LinkTarget::Archive { job_id: id },
        exp_secs,
    );
    let url = format_signed_url(
        state.config.public_base_url.as_deref(),
        &format!("/dl/archive/{id}"),
        exp_secs,
        &sig,
    );

    Ok(Json(DownloadLinkResponse {
        url,
        filename: archive_name,
        content_type: "application/zip".to_owned(),
        size_bytes: content_length,
        expires_at_ms,
        expires_in_seconds: remaining_secs,
    }))
}

pub async fn download_signed_file(
    State(state): State<AppState>,
    Path((id, index)): Path<(Uuid, usize)>,
    Query(query): Query<SignedDownloadQuery>,
    req: Request,
) -> Result<Response, ApiError> {
    verify_link(
        &state.config.session_secret,
        LinkTarget::File { job_id: id, index },
        query.exp,
        &query.sig,
    )?;
    let range_header = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok());

    let job = state.manager.get_job(id).await?;
    ensure_job_not_expired(&job, state.config.file_ttl_seconds)?;
    let file = job
        .output_files
        .get(index)
        .ok_or_else(|| AppError::NotFound("file not available".to_owned()))?;

    let opened = state
        .file_storage
        .open_file(&file.storage_key, range_header)
        .await?;

    let mut response = Response::new(Body::from_stream(opened.stream));
    *response.status_mut() = if opened.is_partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };

    if let Ok(ct) = HeaderValue::from_str(&file.content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, ct);
    }
    if let Ok(len_header) = HeaderValue::from_str(&opened.content_length.to_string()) {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, len_header);
    }
    if let Some(ref cr) = opened.content_range
        && let Ok(cr_header) = HeaderValue::from_str(cr)
    {
        response
            .headers_mut()
            .insert(header::CONTENT_RANGE, cr_header);
    }
    if let Some(ref etag_val) = opened.etag
        && let Ok(etag_header) = HeaderValue::from_str(etag_val)
    {
        response.headers_mut().insert(header::ETAG, etag_header);
    }
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));

    let disp_str = build_content_disposition_string(&file.filename);
    if let Ok(disposition) = HeaderValue::from_str(&disp_str) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, disposition);
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );

    Ok(response)
}

pub async fn download_signed_archive(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<SignedDownloadQuery>,
) -> Result<Response, ApiError> {
    verify_link(
        &state.config.session_secret,
        LinkTarget::Archive { job_id: id },
        query.exp,
        &query.sig,
    )?;

    let job = state.manager.get_job(id).await?;
    ensure_job_not_expired(&job, state.config.file_ttl_seconds)?;

    let mut resolved_files = job.output_files.clone();
    for file in &mut resolved_files {
        if file.crc32.is_none() && !file.storage_key.trim().is_empty() {
            let crc = state.file_storage.compute_crc32(&file.storage_key).await?;
            file.crc32 = Some(crc);
        }
    }

    let (entries, content_length) = prepare_zip_entries_from_stored_files(&resolved_files)?;
    let archive_name = build_archive_name(&job, id);

    let body = stream_zip_archive_from_storage(Arc::clone(&state.file_storage), entries);
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(len_header) = HeaderValue::from_str(&content_length.to_string()) {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, len_header);
    }
    let disp_str = build_content_disposition_string(&archive_name);
    if let Ok(disposition) = HeaderValue::from_str(&disp_str) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, disposition);
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );

    Ok(response)
}

fn ensure_job_not_expired(job: &Job, file_ttl_seconds: u64) -> Result<(i64, u64), AppError> {
    let Some(expires_at_ms) = job.expires_at_ms else {
        return Err(AppError::NotFound("file not available".to_owned()));
    };
    let now = now_epoch_ms();
    if now >= expires_at_ms {
        return Err(AppError::Gone(
            "file and download link have expired".to_owned(),
        ));
    }
    let remaining_ms = expires_at_ms.saturating_sub(now);
    let remaining_secs = ((remaining_ms + 999) / 1000).max(1) as u64;
    let clamped = remaining_secs.min(file_ttl_seconds.max(1));
    Ok((expires_at_ms, clamped))
}

fn compute_exp_secs(expires_at_ms: i64) -> i64 {
    let ceil_secs = (expires_at_ms.saturating_add(999)) / 1000;
    ceil_secs.max((now_epoch_ms() / 1000).saturating_add(1))
}

fn format_signed_url(base: Option<&str>, path: &str, exp_secs: i64, sig: &str) -> String {
    match base {
        Some(origin) => format!("{origin}{path}?exp={exp_secs}&sig={sig}"),
        None => format!("{path}?exp={exp_secs}&sig={sig}"),
    }
}

fn build_archive_name(job: &Job, id: Uuid) -> String {
    let archive_stem = job
        .title
        .as_deref()
        .map(sanitize_archive_stem)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let short_id: String = id.simple().to_string().chars().take(8).collect();
            format!("album_{short_id}")
        });
    format!("{archive_stem}.zip")
}

fn sanitize_archive_stem(raw: &str) -> String {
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
    cleaned
        .trim()
        .trim_matches('.')
        .trim()
        .chars()
        .take(120)
        .collect()
}
