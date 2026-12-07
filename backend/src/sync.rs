//! Live op-sync — a WebSocket per open file. Clients (the browser; other tools) connect to
//! `GET /ws/files/{*path}`, authenticate — with the session cookie, or `?token=` for anything that
//! can't send one — and attach to the file's session. Ops from any client (WS *or* MCP) funnel
//! through [`session::apply_ops`], which broadcasts them to every other subscriber — so the LLM's
//! edits appear on the canvas live, and vice-versa. Messages are [`SyncMsg`]s; a client ignores the
//! echo of its own `clientId`.

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{Path, Query, State};
use axum::http::request::Parts;
use axum::response::IntoResponse;
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;

use crate::AppState;
use crate::auth;
use crate::db::User;
use crate::session::{self, SyncMsg};

#[derive(Deserialize)]
pub struct WsAuth {
    /// Bearer token as a query param, for clients that can't send the session cookie (a
    /// cross-origin SPA, or anything that isn't a browser). Same-origin browsers authenticate
    /// with the cookie instead, which keeps the secret out of proxy logs and browser history.
    pub token: Option<String>,
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    Path(path): Path<String>,
    Query(q): Query<WsAuth>,
    State(st): State<AppState>,
    parts: Parts,
) -> impl IntoResponse {
    // Resolve before the upgrade so the caller is known by the time the socket opens.
    let user = resolve(&st, &parts, q.token.as_deref()).await;
    ws.on_upgrade(move |socket| handle_socket(socket, path, user, st))
}

pub(crate) async fn resolve(st: &AppState, parts: &Parts, token: Option<&str>) -> Option<User> {
    if let Ok(user) = auth::resolve(st, parts, auth::Tiers::SESSION).await {
        return Some(user);
    }
    match token {
        Some(t) => crate::db::user_by_token(&st.pool, t).await.ok().flatten(),
        None => None,
    }
}

/// Close with a real code + reason, so the SPA can tell a bad token from a missing file from a
/// server fault.
pub(crate) async fn reject(socket: &mut WebSocket, reason: &str) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code: close_code::POLICY,
            reason: reason.to_string().into(),
        })))
        .await;
}

async fn handle_socket(mut socket: WebSocket, path: String, user: Option<User>, st: AppState) {
    let Some(user) = user else {
        reject(&mut socket, "unauthorized").await;
        return;
    };
    let Ok(ws) = st.files.for_user(&user) else {
        reject(&mut socket, "files unavailable").await;
        return;
    };
    // Resolving the path against the caller's own folder is the access check.
    let sess = match session::open(&st.sessions, &ws, &path).await {
        Ok(s) => s,
        Err(e) => {
            reject(&mut socket, &e.to_string()).await;
            return;
        }
    };
    let mut rx = session::lock(&sess).tx.subscribe();

    loop {
        tokio::select! {
            // A broadcast (from another client, or MCP) → forward to this socket.
            bc = rx.recv() => match bc {
                Ok(msg) => {
                    let gone = msg.gone;
                    let Ok(txt) = serde_json::to_string(&msg) else { continue };
                    if socket.send(Message::Text(txt.into())).await.is_err() || gone {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => continue, // slow client dropped some — keep going
                Err(RecvError::Closed) => break,
            },
            // An op batch from this client → apply through the session funnel (writes + broadcasts).
            ws = socket.recv() => match ws {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(msg) = serde_json::from_str::<SyncMsg>(t.as_str()) {
                        // Undo is the document's, shared by every client: a step taken only in
                        // one browser would leave its canvas and the file disagreeing.
                        let _ = match msg.history.as_deref() {
                            Some(step) => session::step_history(
                                &sess, 1, step == "undo", &msg.client_id,
                            ),
                            None => session::apply_ops(&sess, msg.ops, &msg.client_id),
                        };
                    }
                }
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {}          // ignore ping/pong/binary
                Some(Err(_)) => break,
            },
        }
    }
}
