use axum::Json;
use axum::extract::Path;
use axum::extract::Query;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use crate::api::state::AppState;
use crate::core::error::AppError;
use crate::core::manager::CreateJobInput;
use crate::core::models::Job;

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
