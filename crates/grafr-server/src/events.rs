//! Real-time `WS /api/v1/events` WebSocket stream holding an `ActivityTracker` session guard.

use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::IntoResponse,
};
use tokio::sync::broadcast::error::RecvError;

use crate::ServerState;

pub async fn ws_events_handler(
    ws: WebSocketUpgrade,
    State(state): State<ServerState>,
) -> impl IntoResponse {
    let handle = state.handle.clone();
    ws.on_upgrade(move |socket| stream_daemon_events(socket, handle))
}

async fn stream_daemon_events(
    mut socket: WebSocket,
    handle: grafr_core::daemon::server::DaemonHandle,
) {
    // Hold an active daemon session guard for the full lifetime of this WebSocket connection
    // so the background worktree daemon never idle-exits while a Studio tab is connected.
    let _ws_session_guard = handle.enter_activity_session();
    let mut events_rx = handle.subscribe_events();
    let mut shutdown_rx = handle.subscribe_shutdown();
    if *shutdown_rx.borrow() {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
            }
            recv_res = events_rx.recv() => {
                match recv_res {
                    Ok(ev) => {
                        let Ok(serialized) = serde_json::to_string(&ev) else {
                            continue;
                        };
                        if socket.send(Message::Text(serialized.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        let resync_ev = grafr_core::daemon::protocol::ControlPlaneEvent {
                            event: "resync_required".to_string(),
                            sequence: 0,
                            payload: serde_json::json!({ "skipped": skipped }),
                        };
                        if let Ok(serialized) = serde_json::to_string(&resync_ev)
                            && socket.send(Message::Text(serialized.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Ping(payload))) => {
                        handle.touch_activity();
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        handle.touch_activity();
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {
                        handle.touch_activity();
                    }
                }
            }
        }
    }
}
