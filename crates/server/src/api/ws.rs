use axum::extract::State;
use axum::extract::WebSocketUpgrade;
use axum::extract::ws::Message;
use axum::extract::ws::WebSocket;
use axum::response::IntoResponse;
use tokio::sync::broadcast::error::RecvError;

use crate::api::state::AppState;
use smf_core::core::manager::JobEvent;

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
                    if !send_event(&mut socket, &event).await {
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
    send_event(socket, &JobEvent::Snapshot { jobs }).await
}

async fn send_event(socket: &mut WebSocket, event: &JobEvent) -> bool {
    let Ok(payload) = serde_json::to_string(event) else {
        return true;
    };
    socket.send(Message::Text(payload.into())).await.is_ok()
}
