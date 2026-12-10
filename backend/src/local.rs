//! `nib serve <dir>`: nib on one folder, for the one person at this machine.
//!
//! There's no sign-in: reaching the loopback port is the credential, which makes what reaches it
//! the whole security question. Binding `127.0.0.1` keeps the network out; [`trust`] keeps out the
//! two ways a web page could still get in — a DNS name rebound to 127.0.0.1 (refused by `Host`),
//! and a cross-origin request from a page the browser happens to have open (refused by `Origin`
//! and `Sec-Fetch-Site`). An MCP client sends neither and passes.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum_extra::extract::cookie::Key;
use notify_debouncer_full::notify::{EventKind, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;

use crate::config::Config;
use crate::oidc::OidcLazy;
use crate::session::{self, Sessions};
use crate::store::Files;
use crate::tabs::{TabMsg, Tabs};
use crate::{AppState, db};

/// The port a local nib asks for first, so an MCP client configured once keeps working.
pub const DEFAULT_PORT: u16 = 3062;

/// What `nib serve` prints on stdout — one line, for whatever launched it (the Vite plugin) — and
/// keeps in `.nib/lock` for a second nib on the same folder to find.
#[derive(Serialize, Deserialize)]
pub struct Announce {
    pub url: String,
    pub mcp: String,
    pub port: u16,
    pub root: String,
    #[serde(default)]
    pub reused: bool,
}

/// Who holds a folder's `.nib/lock`.
pub enum Claim {
    /// This process, which may now serve the folder; the lock holds while the file is open.
    Mine(File),
    /// A running nib, and where it serves.
    Theirs(Announce),
}

/// The folder `dir` names, opened as a workspace.
pub fn open_folder(dir: &Path) -> Result<(PathBuf, Files), String> {
    let root = std::fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    let files = Files::local(&root).map_err(|e| format!("{}: {e}", root.display()))?;
    Ok((root, files))
}

/// One server per folder. Two would each think they own the files, and each would see the other's
/// writes as edits from outside, so a second nib on a folder points at the first instead.
pub fn claim(files: &Files, root: &Path) -> Result<Claim, String> {
    let Files::Local(ws) = files else {
        unreachable!("a local folder")
    };
    let mut lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(ws.nib_dir().join("lock"))
        .map_err(|e| format!("can't open .nib/lock: {e}"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Claim::Mine(lock)),
        Err(std::fs::TryLockError::WouldBlock) => {
            let mut held = String::new();
            let _ = lock.read_to_string(&mut held);
            serde_json::from_str(held.trim())
                .map(Claim::Theirs)
                .map_err(|_| format!("another nib is serving {} — stop it first", root.display()))
        }
        Err(std::fs::TryLockError::Error(e)) => Err(format!("can't lock .nib/lock: {e}")),
    }
}

/// A server that is listening, and the future that runs it until it's asked to stop.
pub type Running = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

pub async fn serve(dir: PathBuf, port: Option<u16>, dist: Option<PathBuf>) -> Result<(), String> {
    let (root, files) = open_folder(&dir)?;
    let lock = match claim(&files, &root)? {
        Claim::Mine(lock) => lock,
        Claim::Theirs(mut theirs) => {
            theirs.reused = true;
            println!("{}", serde_json::to_string(&theirs).unwrap_or_default());
            return Ok(());
        }
    };
    let (announce, running) = start(root, files, lock, port, dist).await?;
    println!("{}", serde_json::to_string(&announce).unwrap_or_default());
    let _ = std::io::stdout().flush();
    running.await
}

/// Bind and set up the server for a folder this process has claimed. Nothing is printed: stdout
/// belongs to the caller (`serve`'s launcher line, or `nib mcp`'s protocol).
pub async fn start(
    root: PathBuf,
    files: Files,
    mut lock: File,
    port: Option<u16>,
    dist: Option<PathBuf>,
) -> Result<(Announce, Running), String> {
    let listener = bind(port).await?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let announce = Announce {
        url: format!("http://127.0.0.1:{port}/"),
        mcp: format!("http://127.0.0.1:{port}/mcp"),
        port,
        root: root.display().to_string(),
        reused: false,
    };
    let line = serde_json::to_string(&announce).unwrap_or_default();
    let _ = lock.set_len(0);
    let _ = lock.rewind();
    let _ = lock.write_all(line.as_bytes());

    let pool = db::connect_memory().await.map_err(|e| e.to_string())?;
    let user = db::ensure_local_user(&pool)
        .await
        .map_err(|e| e.to_string())?;
    let cfg = Arc::new(Config::local(root.clone(), port, dist));
    let sessions = session::new_sessions();
    session::spawn_evictor(sessions.clone());
    let tabs = Tabs::default();
    let watcher = watch(&root, sessions.clone(), tabs.clone(), user.id)
        .inspect_err(|e| tracing::warn!("not watching {}: {e}", root.display()))
        .ok();
    let state = AppState {
        pool,
        sessions,
        tabs,
        files: Arc::new(files),
        cookie_key: Key::from(&hex::decode(&cfg.session_key).expect("hex")),
        oidc: Arc::new(OidcLazy::new(None)),
        cfg,
    };

    tracing::info!("nib on {} — editing {}", announce.url, root.display());
    let running = Box::pin(async move {
        axum::serve(listener, crate::app(state))
            .with_graceful_shutdown(stopped())
            .await
            .map_err(|e| e.to_string())?;
        drop(watcher);
        drop(lock);
        Ok(())
    });
    Ok((announce, running))
}

/// Resolves when whatever launched nib wants it gone: ^C, or the Vite plugin's SIGTERM, or a
/// closed terminal's SIGHUP.
async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut hup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
            _ = hup.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    // A graceful shutdown waits for every connection to end, and an open tab's socket and an MCP
    // client's stream never do. Give in-flight writes a moment, then go.
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        std::process::exit(0);
    });
}

async fn bind(port: Option<u16>) -> Result<TcpListener, String> {
    if let Some(p) = port {
        return TcpListener::bind(("127.0.0.1", p))
            .await
            .map_err(|e| format!("port {p}: {e}"));
    }
    match TcpListener::bind(("127.0.0.1", DEFAULT_PORT)).await {
        Ok(l) => Ok(l),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            tracing::warn!(
                "port {DEFAULT_PORT} is taken by {}, so nib took another — an MCP client set up \
                 for {DEFAULT_PORT} won't reach this one",
                holder().await
            );
            TcpListener::bind(("127.0.0.1", 0))
                .await
                .map_err(|e| e.to_string())
        }
        Err(e) => Err(format!("port {DEFAULT_PORT}: {e}")),
    }
}

#[derive(Deserialize)]
struct Status {
    root: String,
}

/// Who holds the default port: a nib on another folder says so on `/status`.
async fn holder() -> String {
    let status = async {
        reqwest::Client::new()
            .get(format!("http://127.0.0.1:{DEFAULT_PORT}/status"))
            .timeout(Duration::from_secs(1))
            .send()
            .await
            .ok()?
            .json::<Status>()
            .await
            .ok()
    };
    match status.await {
        Some(s) => format!("nib serving {}", s.root),
        None => "another program".to_string(),
    }
}

/// `GET /status`: that this is a nib, and which folder it serves.
pub async fn status(State(st): State<AppState>) -> Json<serde_json::Value> {
    let root = match st.files.as_ref() {
        Files::Local(ws) => ws.root().display().to_string(),
        Files::PerUser { .. } => String::new(),
    };
    Json(serde_json::json!({
        "nib": env!("CARGO_PKG_VERSION"),
        "root": root,
        "pid": std::process::id(),
    }))
}

/// Whether `host` (a `Host` header value) names this machine's loopback.
fn is_loopback(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    matches!(name, "localhost" | "127.0.0.1" | "::1")
}

/// Refuse what isn't the person at this machine. See the module docs.
pub async fn trust(req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !is_loopback(host) {
        return (StatusCode::FORBIDDEN, "nib only answers to localhost").into_response();
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let same = origin
            .to_str()
            .ok()
            .and_then(|o| o.strip_prefix("http://"))
            .is_some_and(|o| o == host);
        if !same {
            return (
                StatusCode::FORBIDDEN,
                "cross-origin requests aren't accepted",
            )
                .into_response();
        }
    }
    if headers
        .get("sec-fetch-site")
        .is_some_and(|v| v == "cross-site")
    {
        return (StatusCode::FORBIDDEN, "cross-site requests aren't accepted").into_response();
    }
    next.run(req).await
}

/// A path the watcher cares about: an SVG in the workspace, outside hidden and dependency folders.
fn watched(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    let hidden = rel.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        s.starts_with('.') || s == "node_modules" || s == "target"
    });
    !hidden
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

/// Watch the folder: a file changed outside nib reaches its open tab, and a file appearing or
/// disappearing refreshes every tab's listing. The debounce lets a `git checkout` finish writing
/// both a file and its sidecar before either is read.
fn watch(
    root: &Path,
    sessions: Sessions,
    tabs: Tabs,
    user_id: i64,
) -> Result<Debouncer<RecommendedWatcher, RecommendedCache>, String> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<DebounceEventResult>();
    let mut debouncer = new_debouncer(Duration::from_millis(250), None, move |res| {
        let _ = tx.send(res);
    })
    .map_err(|e| e.to_string())?;
    debouncer
        .watch(root, RecursiveMode::Recursive)
        .map_err(|e| e.to_string())?;
    let root = root.to_path_buf();
    tokio::spawn(async move {
        while let Some(res) = rx.recv().await {
            let Ok(events) = res else { continue };
            let mut changed = HashSet::new();
            let mut listing = false;
            for ev in events {
                let structural = matches!(
                    ev.event.kind,
                    EventKind::Create(_)
                        | EventKind::Remove(_)
                        | EventKind::Modify(
                            notify_debouncer_full::notify::event::ModifyKind::Name(_)
                        )
                );
                for p in &ev.event.paths {
                    if watched(&root, p) {
                        listing |= structural;
                        changed.insert(p.clone());
                    }
                }
            }
            for p in changed {
                session::external_change(&sessions, &p).await;
            }
            if listing {
                tabs.notify(user_id, TabMsg::Files);
            }
        }
    });
    Ok(debouncer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::get;
    use tower::ServiceExt;

    #[test]
    fn only_loopback_names_pass() {
        for ok in [
            "localhost:3062",
            "127.0.0.1:3062",
            "[::1]:3062",
            "localhost",
        ] {
            assert!(is_loopback(ok), "{ok}");
        }
        for no in [
            "evil.example:3062",
            "127.0.0.1.evil.example",
            "localhost.evil.example:3062",
            "",
        ] {
            assert!(!is_loopback(no), "{no}");
        }
    }

    async fn status_of(headers: &[(&str, &str)]) -> StatusCode {
        let app = axum::Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(trust));
        let mut req = Request::builder().uri("/");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        app.oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn a_web_page_cannot_reach_a_local_nib() {
        // An MCP client: no Origin, a loopback Host.
        assert_eq!(
            status_of(&[("host", "127.0.0.1:3062")]).await,
            StatusCode::OK
        );
        // nib's own page.
        assert_eq!(
            status_of(&[
                ("host", "127.0.0.1:3062"),
                ("origin", "http://127.0.0.1:3062"),
                ("sec-fetch-site", "same-origin"),
            ])
            .await,
            StatusCode::OK
        );
        // DNS rebinding: a hostile name resolved to 127.0.0.1.
        assert_eq!(
            status_of(&[("host", "rebind.example:3062")]).await,
            StatusCode::FORBIDDEN
        );
        // Another local dev server's page calling nib's API.
        assert_eq!(
            status_of(&[
                ("host", "127.0.0.1:3062"),
                ("origin", "http://localhost:5173"),
            ])
            .await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status_of(&[("host", "127.0.0.1:3062"), ("sec-fetch-site", "cross-site")]).await,
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn the_watcher_ignores_what_nib_keeps_and_dependencies() {
        let root = Path::new("/w");
        assert!(watched(root, Path::new("/w/logos/a.svg")));
        assert!(!watched(root, Path::new("/w/.nib/tmp/x.svg")));
        assert!(!watched(root, Path::new("/w/node_modules/p/i.svg")));
        assert!(!watched(root, Path::new("/w/a.png")));
        assert!(!watched(root, Path::new("/elsewhere/a.svg")));
    }
}
