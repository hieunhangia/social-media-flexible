use axum::extract::State;
use axum::extract::WebSocketUpgrade;
use axum::extract::ws::Message;
use axum::extract::ws::WebSocket;
use axum::response::IntoResponse;
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::api::jobs::ApiJob;
use crate::api::state::AppState;
use smf_core::core::manager::JobEvent;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ApiJobEvent {
    Snapshot { jobs: Vec<ApiJob> },
    JobCreated { job: ApiJob },
    JobUpdated { job: ApiJob },
    JobDeleted { id: Uuid },
}

impl From<JobEvent> for ApiJobEvent {
    fn from(event: JobEvent) -> Self {
        match event {
            JobEvent::Snapshot { jobs } => Self::Snapshot {
                jobs: jobs.into_iter().map(ApiJob::from).collect(),
            },
            JobEvent::JobCreated { job } => Self::JobCreated {
                job: ApiJob::from(job),
            },
            JobEvent::JobUpdated { job } => Self::JobUpdated {
                job: ApiJob::from(job),
            },
            JobEvent::JobDeleted { id } => Self::JobDeleted { id },
        }
    }
}

pub async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: AppState) {
    let mut rx = state.manager.subscribe();

    if !send_snapshot(&mut socket, &state).await {
        return;
    }

    loop {
        tokio::select! {
            recv = rx.recv() => match recv {
                Ok(event) => {
                    let api_event = ApiJobEvent::from(event);
                    if !send_event(&mut socket, &api_event).await {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    if !send_snapshot(&mut socket, &state).await {
                        break;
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

async fn send_snapshot(socket: &mut WebSocket, state: &AppState) -> bool {
    let Ok(jobs) = state.manager.list_jobs(100, 0).await else {
        return false;
    };
    let event = ApiJobEvent::Snapshot {
        jobs: jobs.into_iter().map(ApiJob::from).collect(),
    };
    send_event(socket, &event).await
}

async fn send_event(socket: &mut WebSocket, event: &ApiJobEvent) -> bool {
    let Ok(payload) = serde_json::to_string(event) else {
        return true;
    };
    socket.send(Message::Text(payload.into())).await.is_ok()
}
