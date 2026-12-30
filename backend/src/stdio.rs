//! `nib mcp <dir>`: nib's MCP surface on stdio, for a client that starts its own servers — the
//! kind of config a repo commits (`.mcp.json`).
//!
//! It forwards each message to the nib holding the folder's `.nib/lock`, wherever that one
//! listens, and serves the folder itself when no nib does. So the config names a folder rather
//! than a port: it reaches the right files in every checkout, and a second project's nib on 3062
//! can't intercept it. A server started here lasts as long as the client's session; a `nib serve`
//! or the Vite plugin started meanwhile on the same folder finds it and shares it. When the nib it
//! forwards to goes away (a `just` recipe stopped), the next message finds or starts another and
//! reopens the session there, replaying the client's `initialize`.
//!
//! stdout carries the protocol, one JSON-RPC message per line; logs go to stderr.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;
use tokio::task::JoinSet;

use crate::config::Page;
use crate::local::{self, Claim};

const SESSION: &str = "mcp-session-id";
const PROTOCOL: &str = "mcp-protocol-version";

/// Where messages go, and the MCP session open there.
#[derive(Clone)]
struct Link {
    url: String,
    session: Option<String>,
    protocol: Option<String>,
    /// Bumped by every reconnect, so failures racing each other reconnect once.
    epoch: u64,
}

struct Proxy {
    dir: PathBuf,
    port: Option<u16>,
    page: Page,
    http: reqwest::Client,
    link: Mutex<Link>,
    /// The client's `initialize`, replayed to open a session on a nib that replaced the first.
    init: Mutex<Option<String>>,
    out: Mutex<tokio::io::Stdout>,
    /// This process serves the folder, so it lets the last write land before exiting.
    serving: AtomicBool,
}

pub async fn mcp(dir: PathBuf, port: Option<u16>, page: Page) -> Result<(), String> {
    let http = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(2))
        .build()
        .map_err(|e| e.to_string())?;
    let proxy = Arc::new(Proxy {
        dir,
        port,
        page,
        http,
        link: Mutex::new(Link {
            url: String::new(),
            session: None,
            protocol: None,
            epoch: 0,
        }),
        init: Mutex::new(None),
        out: Mutex::new(tokio::io::stdout()),
        serving: AtomicBool::new(false),
    });
    let url = proxy.resolve().await?;
    proxy.link.lock().await.url = url;

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut requests = JoinSet::new();
    while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
        if line.trim().is_empty() {
            continue;
        }
        // Requests run concurrently, since one can take a while (a render). Everything else is
        // forwarded in order: `initialize` has to open the session before the next message uses
        // it, and the `initialized` notification has to reach the server before any request.
        let is_request = serde_json::from_str::<Value>(&line).is_ok_and(|m| {
            m.get("id").is_some()
                && m.get("method")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name != "initialize")
        });
        if is_request {
            requests.spawn(proxy.clone().forward(line));
        } else {
            proxy.clone().forward(line).await;
        }
    }
    while requests.join_next().await.is_some() {}

    let link = proxy.link.lock().await.clone();
    if let Some(session) = link.session {
        let _ = proxy
            .http
            .delete(&link.url)
            .header(SESSION, session)
            .send()
            .await;
    }
    if proxy.serving.load(Ordering::SeqCst) {
        // An edit's write is already under way when its reply goes out; give it a moment to land.
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(())
}

impl Proxy {
    /// The MCP address of the nib serving the folder, starting one here when none is.
    async fn resolve(&self) -> Result<String, String> {
        let (root, files) = local::open_folder(&self.dir)?;
        match local::claim(&files, &root)? {
            Claim::Theirs(nib) => {
                tracing::info!("forwarding to the nib serving {} at {}", nib.root, nib.url);
                Ok(nib.mcp)
            }
            Claim::Mine(lock) => {
                let (nib, running) =
                    local::start(root, files, lock, self.port, self.page.clone()).await?;
                tokio::spawn(async move {
                    if let Err(e) = running.await {
                        tracing::error!("nib stopped: {e}");
                    }
                });
                self.serving.store(true, Ordering::SeqCst);
                Ok(nib.mcp)
            }
        }
    }

    async fn post(&self, link: &Link, body: &str) -> reqwest::Result<reqwest::Response> {
        let mut req = self
            .http
            .post(&link.url)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(body.to_string());
        if let Some(s) = &link.session {
            req = req.header(SESSION, s);
        }
        if let Some(p) = &link.protocol {
            req = req.header(PROTOCOL, p);
        }
        req.send().await
    }

    /// Forward one message from the client and relay what comes back.
    async fn forward(self: Arc<Self>, body: String) {
        let parsed: Option<Value> = serde_json::from_str(&body).ok();
        let method = parsed
            .as_ref()
            .and_then(|m| m.get("method"))
            .and_then(Value::as_str);
        let initialize = method == Some("initialize");
        // Only a request gets a reply, so only a request can be told that forwarding failed.
        let id = parsed
            .as_ref()
            .filter(|_| method.is_some())
            .and_then(|m| m.get("id"))
            .cloned();

        let mut retried = false;
        loop {
            let link = self.link.lock().await.clone();
            let res = self.post(&link, &body).await;
            // The nib went away, or it's a different one that never heard of this session.
            let lost = match &res {
                Err(e) => e.is_connect(),
                Ok(r) => r.status() == StatusCode::NOT_FOUND && link.session.is_some(),
            };
            if lost && !retried && !initialize {
                retried = true;
                if let Err(e) = self.reconnect(link.epoch).await {
                    self.fail(id.as_ref(), e).await;
                    return;
                }
                continue;
            }
            let resp = match res {
                Ok(r) => r,
                Err(e) => {
                    let why = format!("no nib answering at {}: {e}", link.url);
                    self.fail(id.as_ref(), why).await;
                    return;
                }
            };
            let session = header_value(&resp, SESSION);
            let status = resp.status();
            if status == StatusCode::ACCEPTED {
                return;
            }
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                self.fail(
                    id.as_ref(),
                    format!("nib answered {status}: {}", text.trim()),
                )
                .await;
                return;
            }
            let messages = match messages(resp).await {
                Ok(m) => m,
                Err(e) => {
                    self.fail(id.as_ref(), e).await;
                    return;
                }
            };
            if initialize {
                let mut link = self.link.lock().await;
                link.session = session;
                link.protocol = protocol_of(&messages);
                *self.init.lock().await = Some(body.clone());
            }
            self.write(&messages).await;
            return;
        }
    }

    /// Point the link at whichever nib serves the folder now, and open a session there.
    async fn reconnect(&self, seen: u64) -> Result<(), String> {
        let mut link = self.link.lock().await;
        if link.epoch != seen {
            return Ok(()); // another message already reconnected
        }
        let init = self
            .init
            .lock()
            .await
            .clone()
            .ok_or("the nib went away before a session opened")?;
        let mut fresh = Link {
            url: self.resolve().await?,
            session: None,
            protocol: None,
            epoch: seen + 1,
        };
        let resp = self
            .post(&fresh, &init)
            .await
            .map_err(|e| format!("no nib answering at {}: {e}", fresh.url))?;
        fresh.session = header_value(&resp, SESSION);
        fresh.protocol = protocol_of(&messages(resp).await?);
        let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let _ = self.post(&fresh, &ready.to_string()).await;
        tracing::info!("reconnected to {}", fresh.url);
        *link = fresh;
        Ok(())
    }

    async fn write(&self, messages: &[String]) {
        let mut out = self.out.lock().await;
        for m in messages {
            let _ = out.write_all(m.as_bytes()).await;
            let _ = out.write_all(b"\n").await;
        }
        let _ = out.flush().await;
    }

    async fn fail(&self, id: Option<&Value>, why: String) {
        tracing::warn!("{why}");
        if let Some(id) = id {
            let err = json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32603, "message": why },
            });
            self.write(&[err.to_string()]).await;
        }
    }
}

fn header_value(resp: &reqwest::Response, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// The protocol version an `initialize` reply settled on.
fn protocol_of(messages: &[String]) -> Option<String> {
    messages.iter().find_map(|m| {
        let v: Value = serde_json::from_str(m).ok()?;
        v.pointer("/result/protocolVersion")?
            .as_str()
            .map(str::to_string)
    })
}

/// The JSON-RPC messages in a reply: its body, or each event of an SSE stream. A reply to a POST
/// ends once it has answered, so reading it whole is fine.
async fn messages(resp: reqwest::Response) -> Result<Vec<String>, String> {
    let sse = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.starts_with("text/event-stream"));
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let bodies = if sse { sse_data(&text) } else { vec![text] };
    Ok(bodies.iter().filter_map(|b| one_line(b)).collect())
}

/// The `data` of each event in an SSE stream.
fn sse_data(stream: &str) -> Vec<String> {
    stream
        .replace("\r\n", "\n")
        .split("\n\n")
        .map(|event| {
            event
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(|d| d.strip_prefix(' ').unwrap_or(d))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect()
}

/// A message as one line of stdout; `None` for an empty one (an SSE event that only primes).
fn one_line(body: &str) -> Option<String> {
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    if !body.contains('\n') {
        return Some(body.to_string());
    }
    serde_json::from_str::<Value>(body)
        .map(|v| v.to_string())
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_sse_reply_yields_one_line_per_message() {
        let stream = "id: 0\ndata:\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\
                      \"result\":{}}\n\r\ndata: {\"a\":\ndata: 1}\n\n";
        let lines: Vec<String> = sse_data(stream)
            .iter()
            .filter_map(|b| one_line(b))
            .collect();
        assert_eq!(
            lines,
            vec![
                r#"{"jsonrpc":"2.0","id":1,"result":{}}"#.to_string(),
                r#"{"a":1}"#.to_string(),
            ]
        );
    }

    #[test]
    fn the_protocol_comes_from_the_initialize_reply() {
        let reply = r#"{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-06-18"}}"#;
        assert_eq!(
            protocol_of(&[reply.to_string()]).as_deref(),
            Some("2025-06-18")
        );
    }
}
