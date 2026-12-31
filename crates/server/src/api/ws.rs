use std::collections::HashSet;

use axum::extract::State;
use axum::extract::WebSocketUpgrade;
use axum::extract::ws::Message;
use axum::extract::ws::WebSocket;
use axum::response::IntoResponse;
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::api::jobs::ApiJob;
use crate::api::state::AppState;
use smf_core::core::error::AppError;
use smf_core::core::manager::JobEvent;

const MAX_SUBSCRIBED_IDS: usize = 200;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsClientMessage {
    Subscribe { ids: Vec<String> },
    Unsubscribe { ids: Vec<String> },
}

#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ApiJobEvent {
    JobUpdated { job: Box<ApiJob> },
    JobDeleted { id: Uuid },
    JobNotFound { id: String },
}

pub async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: AppState) {
    let mut rx = state.manager.subscribe();
    let mut subscribed_ids: HashSet<Uuid> = HashSet::new();

    loop {
        tokio::select! {
            recv = rx.recv() => match recv {
                Ok(JobEvent::JobUpdated { job }) => {
                    if subscribed_ids.contains(&job.id) {
                        let api_event = ApiJobEvent::JobUpdated {
                            job: Box::new(ApiJob::from(job)),
                        };
                        if !send_event(&mut socket, &api_event).await {
                            break;
                        }
                    }
                }
                Ok(JobEvent::JobDeleted { id }) => {
                    if subscribed_ids.remove(&id) {
                        let api_event = ApiJobEvent::JobDeleted { id };
                        if !send_event(&mut socket, &api_event).await {
                            break;
                        }
                    }
                }
                Ok(JobEvent::Snapshot { .. } | JobEvent::JobCreated { .. }) => {}
                Err(RecvError::Lagged(_)) => {
                    if !resync_subscribed(&mut socket, &state, &mut subscribed_ids).await {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    if !handle_client_text(&mut socket, &state, &mut subscribed_ids, &text).await {
                        break;
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            }
        }
    }
}

async fn handle_client_text(
    socket: &mut WebSocket,
    state: &AppState,
    subscribed_ids: &mut HashSet<Uuid>,
    text: &str,
) -> bool {
    let Ok(msg) = serde_json::from_str::<WsClientMessage>(text) else {
        return true;
    };

    match msg {
        WsClientMessage::Subscribe { ids } => {
            for raw_id in ids.into_iter().take(MAX_SUBSCRIBED_IDS) {
                let trimmed = raw_id.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(id) = Uuid::parse_str(trimmed) else {
                    let event = ApiJobEvent::JobNotFound {
                        id: trimmed.to_owned(),
                    };
                    if !send_event(socket, &event).await {
                        return false;
                    }
                    continue;
                };

                match state.manager.get_job(id).await {
                    Ok(job) => {
                        if subscribed_ids.len() < MAX_SUBSCRIBED_IDS || subscribed_ids.contains(&id)
                        {
                            subscribed_ids.insert(id);
                        }
                        let event = ApiJobEvent::JobUpdated {
                            job: Box::new(ApiJob::from(job)),
                        };
                        if !send_event(socket, &event).await {
                            return false;
                        }
                    }
                    Err(AppError::NotFound(_)) => {
                        subscribed_ids.remove(&id);
                        let event = ApiJobEvent::JobNotFound { id: id.to_string() };
                        if !send_event(socket, &event).await {
                            return false;
                        }
                    }
                    Err(_) => {}
                }
            }
        }
        WsClientMessage::Unsubscribe { ids } => {
            for raw_id in ids {
                if let Ok(id) = Uuid::parse_str(raw_id.trim()) {
                    subscribed_ids.remove(&id);
                }
            }
        }
    }
    true
}

async fn resync_subscribed(
    socket: &mut WebSocket,
    state: &AppState,
    subscribed_ids: &mut HashSet<Uuid>,
) -> bool {
    let ids: Vec<Uuid> = subscribed_ids.iter().copied().collect();
    for id in ids {
        match state.manager.get_job(id).await {
            Ok(job) => {
                let event = ApiJobEvent::JobUpdated {
                    job: Box::new(ApiJob::from(job)),
                };
                if !send_event(socket, &event).await {
                    return false;
                }
            }
            Err(AppError::NotFound(_)) => {
                subscribed_ids.remove(&id);
                let event = ApiJobEvent::JobNotFound { id: id.to_string() };
                if !send_event(socket, &event).await {
                    return false;
                }
            }
            Err(_) => {}
        }
    }
    true
}

async fn send_event(socket: &mut WebSocket, event: &ApiJobEvent) -> bool {
    let Ok(payload) = serde_json::to_string(event) else {
        return true;
    };
    socket.send(Message::Text(payload.into())).await.is_ok()
}
