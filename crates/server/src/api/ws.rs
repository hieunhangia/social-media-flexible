use axum::Extension;
use axum::extract::State;
use axum::extract::WebSocketUpgrade;
use axum::extract::ws::Message;
use axum::extract::ws::WebSocket;
use axum::response::IntoResponse;
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::api::auth::AuthUser;
use crate::api::jobs::ApiJob;
use crate::api::state::AppState;
use smf_core::core::manager::JobEvent;

#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ApiJobEvent {
    Snapshot { jobs: Vec<ApiJob> },
    JobCreated { job: Box<ApiJob> },
    JobUpdated { job: Box<ApiJob> },
    JobDeleted { id: Uuid },
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state, user.id))
}

async fn handle_socket(mut socket: WebSocket, state: AppState, user_id: Uuid) {
    let mut rx = state.manager.subscribe();

    loop {
        tokio::select! {
            recv = rx.recv() => match recv {
                Ok(JobEvent::JobCreated { job }) => {
                    if job.owner_id == Some(user_id) {
                        let api_event = ApiJobEvent::JobCreated {
                            job: Box::new(ApiJob::from(job)),
                        };
                        if !send_event(&mut socket, &api_event).await {
                            break;
                        }
                    }
                }
                Ok(JobEvent::JobUpdated { job }) => {
                    if job.owner_id == Some(user_id) {
                        let api_event = ApiJobEvent::JobUpdated {
                            job: Box::new(ApiJob::from(job)),
                        };
                        if !send_event(&mut socket, &api_event).await {
                            break;
                        }
                    }
                }
                Ok(JobEvent::JobDeleted { id, owner_id }) => {
                    if owner_id == Some(user_id) {
                        let api_event = ApiJobEvent::JobDeleted { id };
                        if !send_event(&mut socket, &api_event).await {
                            break;
                        }
                    }
                }
                Ok(JobEvent::Snapshot { .. }) => {}
                Err(RecvError::Lagged(_)) => {
                    if let Ok(jobs) = state.db.list_jobs_for_user(user_id, 200, 0).await {
                        let api_event = ApiJobEvent::Snapshot {
                            jobs: jobs.into_iter().map(ApiJob::from).collect(),
                        };
                        if !send_event(&mut socket, &api_event).await {
                            break;
                        }
                    }
                }
                Err(RecvError::Closed) => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            }
        }
    }
}

async fn send_event(socket: &mut WebSocket, event: &ApiJobEvent) -> bool {
    let Ok(payload) = serde_json::to_string(event) else {
        return true;
    };
    socket.send(Message::Text(payload.into())).await.is_ok()
}
