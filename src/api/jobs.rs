use std::path::Path as StdPath;

use axum::Json;
use axum::body::Body;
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
use tower_http::services::ServeFile;
use uuid::Uuid;

use crate::api::state::AppState;
use crate::core::error::AppError;
use crate::core::manager::CreateJobInput;
use crate::core::models::Job;
use crate::core::zip_store::prepare_zip_entries;
use crate::core::zip_store::stream_zip_archive;

#[derive(Debug, Deserialize)]
pub struct ListJobsQuery {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct ListJobsResponse {
    pub jobs: Vec<Job>,
}

#[derive(Debug, Deserialize)]
pub struct DeleteJobQuery {
    pub delete_files: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct DeleteJobResponse {
    pub deleted: bool,
    pub id: Uuid,
}

pub async fn create_job(
    State(state): State<AppState>,
    Json(input): Json<CreateJobInput>,
) -> Result<(StatusCode, Json<Job>), AppError> {
    let job = state.manager.submit_job(input).await?;
    Ok((StatusCode::CREATED, Json(job)))
}

pub async fn list_jobs(
    State(state): State<AppState>,
    Query(query): Query<ListJobsQuery>,
) -> Result<Json<ListJobsResponse>, AppError> {
    let limit = query.limit.unwrap_or(50);
    let offset = query.offset.unwrap_or(0);
    let jobs = state.manager.list_jobs(limit, offset).await?;
    Ok(Json(ListJobsResponse { jobs }))
}

pub async fn get_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Job>, AppError> {
    let job = state.manager.get_job(id).await?;
    Ok(Json(job))
}

pub async fn cancel_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Job>, AppError> {
    let job = state.manager.cancel_job(id).await?;
    Ok(Json(job))
}

pub async fn retry_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Job>, AppError> {
    let job = state.manager.retry_job(id).await?;
    Ok(Json(job))
}

pub async fn delete_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<DeleteJobQuery>,
) -> Result<Json<DeleteJobResponse>, AppError> {
    let delete_files = query.delete_files.unwrap_or(false);
    state.manager.delete_job(id, delete_files).await?;
    Ok(Json(DeleteJobResponse { deleted: true, id }))
}

pub async fn download_job_file(
    State(state): State<AppState>,
    Path((id, index)): Path<(Uuid, usize)>,
    req: Request,
) -> Result<Response, AppError> {
    let job = state.manager.get_job(id).await?;
    let raw_path = job
        .output_paths
        .get(index)
        .ok_or_else(|| AppError::NotFound("file not available".to_string()))?;

    let canon_root = tokio::fs::canonicalize(&state.config.download_dir)
        .await
        .map_err(|_| AppError::NotFound("file not available".to_string()))?;
    let canon_file = tokio::fs::canonicalize(StdPath::new(raw_path))
        .await
        .map_err(|_| AppError::NotFound("file not available".to_string()))?;

    if !canon_file.starts_with(&canon_root) {
        return Err(AppError::NotFound("file not available".to_string()));
    }

    let is_file = tokio::fs::metadata(&canon_file)
        .await
        .map(|m| m.is_file())
        .unwrap_or(false);
    if !is_file {
        return Err(AppError::NotFound("file not available".to_string()));
    }

    let mut service = ServeFile::new(&canon_file);
    let res = service
        .try_call(req)
        .await
        .map_err(|err| AppError::Internal(format!("failed to stream file: {err}")))?;

    let mut response = res.map(Body::new);
    if response.status().is_success() {
        let raw_name = canon_file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download");
        if let Some(disposition) = build_content_disposition(raw_name) {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, disposition);
        }
        response.headers_mut().insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
    }

    Ok(response)
}

pub async fn download_job_archive(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let job = state.manager.get_job(id).await?;
    let (entries, content_length) =
        prepare_zip_entries(&state.config.download_dir, &job.output_paths).await?;

    let archive_stem = job
        .title
        .as_deref()
        .map(sanitize_archive_stem)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let short_id: String = id.simple().to_string().chars().take(8).collect();
            format!("album_{short_id}")
        });
    let archive_name = format!("{archive_stem}.zip");

    let body = stream_zip_archive(entries);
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
    if let Some(disposition) = build_content_disposition(&archive_name) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, disposition);
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );

    Ok(response)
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

fn build_content_disposition(raw_name: &str) -> Option<HeaderValue> {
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
    let value = format!("attachment; filename=\"{ascii_safe}\"; filename*=UTF-8''{encoded}");
    HeaderValue::from_str(&value).ok()
}

fn percent_encode_rfc5987(input: &str) -> String {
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
