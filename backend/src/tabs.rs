//! The per-user channel, `GET /ws/me`: every connected-mode browser tab holds one, so something
//! that isn't one of a file's own sockets — an MCP call — can reach the human's screen. It
//! carries `show`, which switches the tab to a file ("open the logo we just made in nib"), and
//! `files`, which tells it the listing changed.
//!
//! A `show` nobody receives is kept for a few minutes and handed to the next tab that connects,
//! because the natural order is to ask first and open nib second.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::request::Parts;
use axum::response::IntoResponse;
use serde::Serialize;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

use crate::AppState;
use crate::db::User;
use crate::session::lock;
use crate::sync::{self, WsAuth};

/// How long an undelivered `show` waits for a tab. Long enough to open a browser and sign in; short
/// enough that loading nib tomorrow doesn't jump to whatever was asked for today.
const PENDING_FOR: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum TabMsg {
    /// Open the file at `path` in the tab.
    Show { path: String, name: String },
    /// Files appeared, moved or went away: refresh the listing.
    Files,
}

#[derive(Default)]
struct UserTabs {
    tx: Option<broadcast::Sender<TabMsg>>,
    pending: Option<(TabMsg, Instant)>,
}

#[derive(Clone, Default)]
pub struct Tabs(Arc<Mutex<HashMap<i64, UserTabs>>>);

impl Tabs {
    /// Send `msg` to every tab `user_id` has open, and say how many got it. With none open it's
    /// kept for the next tab to connect (see the module docs) and the answer is 0.
    pub fn send(&self, user_id: i64, msg: TabMsg) -> usize {
        let mut map = lock(&self.0);
        let tabs = map.entry(user_id).or_default();
        let delivered = tabs
            .tx
            .as_ref()
            .and_then(|tx| tx.send(msg.clone()).ok())
            .unwrap_or(0);
        tabs.pending = (delivered == 0).then(|| (msg, Instant::now()));
        delivered
    }

    /// Send `msg` to whichever tabs are open now, keeping nothing for later — for news only worth
    /// having while it is current.
    pub fn notify(&self, user_id: i64, msg: TabMsg) {
        if let Some(tx) = lock(&self.0).get(&user_id).and_then(|t| t.tx.as_ref()) {
            let _ = tx.send(msg);
        }
    }

    /// A receiver for a newly connected tab, plus anything still waiting for one.
    fn subscribe(&self, user_id: i64) -> (broadcast::Receiver<TabMsg>, Option<TabMsg>) {
        let mut map = lock(&self.0);
        let tabs = map.entry(user_id).or_default();
        let rx = tabs
            .tx
            .get_or_insert_with(|| broadcast::channel(16).0)
            .subscribe();
        let pending = tabs
            .pending
            .take()
            .filter(|(_, at)| at.elapsed() < PENDING_FOR)
            .map(|(msg, _)| msg);
        (rx, pending)
    }
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    Query(q): Query<WsAuth>,
    State(st): State<AppState>,
    parts: Parts,
) -> impl IntoResponse {
    let user = sync::resolve(&st, &parts, q.token.as_deref()).await;
    ws.on_upgrade(move |socket| handle_socket(socket, user, st))
}

async fn send(socket: &mut WebSocket, msg: &TabMsg) -> bool {
    let Ok(txt) = serde_json::to_string(msg) else {
        return true;
    };
    socket.send(Message::Text(txt.into())).await.is_ok()
}

async fn handle_socket(mut socket: WebSocket, user: Option<User>, st: AppState) {
    let Some(user) = user else {
        sync::reject(&mut socket, "unauthorized").await;
        return;
    };
    let (mut rx, pending) = st.tabs.subscribe(user.id);
    if let Some(msg) = pending
        && !send(&mut socket, &msg).await
    {
        return;
    }
    loop {
        tokio::select! {
            bc = rx.recv() => match bc {
                Ok(msg) => {
                    if !send(&mut socket, &msg).await {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            },
            // The tab sends nothing; reading is how a closed socket is noticed.
            ws = socket.recv() => match ws {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(id: i64) -> TabMsg {
        TabMsg::Show {
            path: format!("p{id}.svg"),
            name: format!("p{id}"),
        }
    }

    #[test]
    fn a_show_reaches_every_open_tab_of_that_user_only() {
        let tabs = Tabs::default();
        let (mut a, _) = tabs.subscribe(1);
        let (mut b, _) = tabs.subscribe(1);
        let (mut other, _) = tabs.subscribe(2);
        assert_eq!(tabs.send(1, show(7)), 2);
        assert_eq!(a.try_recv().unwrap(), show(7));
        assert_eq!(b.try_recv().unwrap(), show(7));
        assert!(other.try_recv().is_err());
        // Delivered, so nothing is left waiting for the next tab.
        assert_eq!(tabs.subscribe(1).1, None);
    }

    #[test]
    fn a_show_with_no_tab_open_waits_for_the_next_one_once() {
        let tabs = Tabs::default();
        assert_eq!(tabs.send(1, show(3)), 0);
        assert_eq!(tabs.send(1, show(4)), 0);
        assert_eq!(tabs.subscribe(1).1, Some(show(4)));
        assert_eq!(tabs.subscribe(1).1, None);
    }

    #[test]
    fn a_tab_that_closed_counts_as_no_tab() {
        let tabs = Tabs::default();
        drop(tabs.subscribe(1));
        assert_eq!(tabs.send(1, show(5)), 0);
        assert_eq!(tabs.subscribe(1).1, Some(show(5)));
    }
}
