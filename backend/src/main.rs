//! nib-backend — a rust-axum server that links `nib-core` **natively** (the same engine the browser
//! drives via WASM), serves the built SPA, and edits **files**: a document is an SVG file plus a
//! sidecar holding its native model (`store.rs`). Surfaces: a JSON `/api` (files), the MCP tool
//! surface at `/mcp`, and live op-sync over WebSocket — all editing the same in-memory sessions.
//!
//! Two ways to run: the deployed server (no subcommand), where signed-in users each get a folder
//! of files, and `nib serve <dir>` (`local.rs`), which edits one folder on this machine.
//! `nib mcp <dir>` (`stdio.rs`) is MCP on stdio for that folder, through its server.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{FromRef, RawQuery};
use axum::response::Redirect;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    routing::{get, post},
};
use axum_extra::extract::cookie::Key;
use clap::{Parser, Subcommand};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

mod auth;
mod config;
mod db;
mod export;
mod fonts;
mod local;
mod login;
mod mcp;
mod oidc;
mod session;
mod stdio;
mod store;
mod sync;
mod tabs;

use auth::{AuthSession, AuthUser};
use config::Config;
use oidc::OidcLazy;
use session::{ReplaceError, Sessions};
use store::{FileMeta, Files, StoreError, Workspace};
use tabs::TabMsg;

#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub sessions: Sessions,
    /// Each user's open browser tabs, which an MCP call can switch to a file.
    pub tabs: tabs::Tabs,
    /// Where each caller's files are.
    pub files: Arc<Files>,
    pub cfg: Arc<Config>,
    pub oidc: Arc<OidcLazy>,
    pub cookie_key: Key,
}

/// Lets handlers take a bare `SignedCookieJar` argument.
impl FromRef<AppState> for Key {
    fn from_ref(state: &AppState) -> Self {
        state.cookie_key.clone()
    }
}

type ApiError = (StatusCode, String);

fn ise<E: std::fmt::Display>(e: E) -> ApiError {
    tracing::error!(error = %e, "request failed");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
}

fn store_err(e: StoreError) -> ApiError {
    let status = match &e {
        StoreError::BadPath(_) => StatusCode::BAD_REQUEST,
        StoreError::NotFound(_) => StatusCode::NOT_FOUND,
        StoreError::Exists(_) | StoreError::NewerSchema(..) => StatusCode::CONFLICT,
        StoreError::Markup(..) => StatusCode::UNPROCESSABLE_ENTITY,
        StoreError::Io(_) => return ise(e),
    };
    (status, e.to_string())
}

fn replace_err(e: ReplaceError) -> ApiError {
    match e {
        ReplaceError::Stale(g) => (
            StatusCode::CONFLICT,
            format!("the file moved on: it is at generation {g} — re-open it and redo the import"),
        ),
        ReplaceError::Markup(e) => (StatusCode::BAD_REQUEST, e),
        ReplaceError::Store(e) => store_err(e),
    }
}

fn workspace(st: &AppState, user: &db::User) -> Result<Arc<Workspace>, ApiError> {
    st.files.for_user(user).map_err(ise)
}

#[derive(Serialize)]
struct Version {
    backend: String,
    core: String,
}

async fn version() -> Json<Version> {
    Json(Version {
        backend: env!("CARGO_PKG_VERSION").to_string(),
        core: nib_core::core_version(),
    })
}

#[derive(Serialize)]
struct Me {
    id: i64,
    name: String,
    email: Option<String>,
    /// The first characters of the caller's token, so the SPA can say *which* token a client is
    /// configured with. Not the token: only its hash is stored, so nothing can hand it back after
    /// the moment it was minted — `/api/token/rotate` returns a new one once, and that is the only
    /// time it exists outside the caller. The endpoint stays session-only anyway, since a leaked
    /// token must not be able to mint its replacement.
    #[serde(rename = "tokenHint")]
    token_hint: String,
    /// `nib serve`: no accounts, no tokens — the SPA hides what would only confuse.
    local: bool,
    /// The folder a local nib edits.
    #[serde(skip_serializing_if = "Option::is_none")]
    root: Option<String>,
    /// A local nib's MCP endpoint, on its own port whichever port the page came through.
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp: Option<String>,
    files: Vec<FileMeta>,
}

async fn list(ws: Arc<Workspace>) -> Result<Vec<FileMeta>, ApiError> {
    tokio::task::spawn_blocking(move || ws.list())
        .await
        .map_err(ise)
}

/// Who am I + my files (identity + a listing in one call for the SPA on connect).
async fn me(
    AuthSession(user): AuthSession,
    State(st): State<AppState>,
) -> Result<Json<Me>, ApiError> {
    let ws = workspace(&st, &user)?;
    let local = st.files.is_local();
    Ok(Json(Me {
        id: user.id,
        name: user.name,
        email: user.email.filter(|e| !e.is_empty()),
        token_hint: user.token_hint,
        local,
        root: local.then(|| ws.root().display().to_string()),
        mcp: local.then(|| format!("http://127.0.0.1:{}/mcp", st.cfg.port)),
        files: list(ws).await?,
    }))
}

/// Replace the caller's bearer token. Any MCP client configured with the old one starts failing
/// immediately — that's the point of the button.
async fn rotate_token(
    AuthSession(user): AuthSession,
    State(st): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let token = db::rotate_token(&st.pool, user.id).await.map_err(ise)?;
    tracing::info!(user = user.id, "bearer token rotated");
    Ok(Json(serde_json::json!({ "token": token })))
}

async fn list_files(
    AuthUser(user): AuthUser,
    State(st): State<AppState>,
) -> Result<Json<Vec<FileMeta>>, ApiError> {
    Ok(Json(list(workspace(&st, &user)?).await?))
}

#[derive(Deserialize)]
struct NewFile {
    path: String,
    #[serde(default)]
    svg: Option<String>,
}

fn file_ref(rel: &str) -> serde_json::Value {
    serde_json::json!({ "path": rel, "name": store::display_name(rel) })
}

async fn create_file(
    AuthUser(user): AuthUser,
    State(st): State<AppState>,
    Json(body): Json<NewFile>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let ws = workspace(&st, &user)?;
    let loc = session::create(&ws, body.path.trim(), body.svg.as_deref())
        .await
        .map_err(replace_err)?;
    st.tabs.notify(user.id, TabMsg::Files);
    Ok((StatusCode::CREATED, Json(file_ref(&loc.rel))))
}

/// An open file as the SPA loads it. `model` is the native model JSON (the source of truth); `svg`
/// its canonical export; `generation` what a `PUT` echoes back as `If-Match`.
#[derive(Serialize)]
struct FileDoc {
    path: String,
    name: String,
    model: String,
    svg: String,
    generation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<String>,
}

fn file_doc(sess: &Arc<std::sync::Mutex<session::FileSession>>) -> FileDoc {
    let mut s = session::lock(sess);
    FileDoc {
        path: s.loc.rel.clone(),
        name: store::display_name(&s.loc.rel),
        model: s.editor.to_model_json().unwrap_or_default(),
        svg: s.editor.to_svg(),
        generation: s.generation.clone(),
        notice: s.take_notice(),
    }
}

async fn get_file(
    AuthUser(user): AuthUser,
    State(st): State<AppState>,
    Path(path): Path<String>,
) -> Result<Json<FileDoc>, ApiError> {
    let ws = workspace(&st, &user)?;
    let sess = session::open(&st.sessions, &ws, &path)
        .await
        .map_err(store_err)?;
    Ok(Json(file_doc(&sess)))
}

/// Replace a file's document by importing a posted SVG, through its live session. Broken markup
/// never lands (BAD_REQUEST).
///
/// **`If-Match` carries the generation the caller believes it is replacing.** Sent and stale →
/// `409` naming the current one, so a second import can't land on top of one its author never
/// saw. Absent → forced, which is what a deliberate overwrite looks like.
async fn put_file(
    AuthUser(user): AuthUser,
    State(st): State<AppState>,
    Path(path): Path<String>,
    headers: axum::http::HeaderMap,
    body: String,
) -> Result<Json<FileDoc>, ApiError> {
    // A malformed If-Match is a caller bug, not a licence to force the write.
    let expected = match headers.get(axum::http::header::IF_MATCH) {
        None => None,
        Some(v) => Some(
            v.to_str()
                .ok()
                .map(|s| s.trim().trim_matches('"').to_string())
                .filter(|s| !s.is_empty())
                .ok_or((
                    StatusCode::BAD_REQUEST,
                    "If-Match must be the file's generation".to_string(),
                ))?,
        ),
    };
    let ws = workspace(&st, &user)?;
    session::replace(&st.sessions, &ws, &path, &body, expected.as_deref())
        .await
        .map_err(replace_err)?;
    let sess = session::open(&st.sessions, &ws, &path)
        .await
        .map_err(store_err)?;
    Ok(Json(file_doc(&sess)))
}

#[derive(Deserialize)]
struct MoveFile {
    to: String,
}

/// Rename (or move) a file. Separate from `put_file`, which replaces the *document* — overloading
/// one verb for "new name" and "new artwork" would make an accidental rename destroy the drawing.
async fn patch_file(
    AuthUser(user): AuthUser,
    State(st): State<AppState>,
    Path(path): Path<String>,
    Json(body): Json<MoveFile>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ws = workspace(&st, &user)?;
    let dst = session::rename(&st.sessions, &ws, &path, body.to.trim())
        .await
        .map_err(store_err)?;
    st.tabs.notify(user.id, TabMsg::Files);
    Ok(Json(file_ref(&dst.rel)))
}

/// Delete a file: it moves to `.nib/trash` with its sidecar, and any open session closes.
async fn delete_file(
    AuthUser(user): AuthUser,
    State(st): State<AppState>,
    Path(path): Path<String>,
) -> Result<StatusCode, ApiError> {
    let ws = workspace(&st, &user)?;
    session::delete(&st.sessions, &ws, &path)
        .await
        .map_err(store_err)?;
    st.tabs.notify(user.id, TabMsg::Files);
    Ok(StatusCode::NO_CONTENT)
}

/// `routes` with the SPA behind them. An SPA built for `base` asks for everything under it, so it is
/// served there with the routes beside it, and `/` leads to it; the routes answer at the root too,
/// where MCP clients are registered.
fn with_page(routes: Router<AppState>, spa: ServeDir<ServeFile>, base: &str) -> Router<AppState> {
    if base.is_empty() {
        return routes.fallback_service(spa);
    }
    let page = format!("{base}/");
    // `nest` answers `/base` and all below `/base/`, but not `/base/` itself.
    let router = Router::new()
        .route_service(&page, spa.clone())
        .nest(base, routes.clone().fallback_service(spa));
    let to_page = |RawQuery(query): RawQuery| async move {
        Redirect::temporary(&query.map_or(page.clone(), |q| format!("{page}?{q}")))
    };
    router.merge(routes).route("/", get(to_page))
}

/// Build the router. Split out of `main` so tests can drive the real HTTP surface — auth included —
/// with `tower::ServiceExt::oneshot` instead of poking at the modules underneath it.
pub fn app(state: AppState) -> Router {
    // Serve the SPA, falling back to index.html for client-side deep links (family contract).
    let dist = state.cfg.dist.clone();
    let spa = ServeDir::new(&dist).fallback(ServeFile::new(dist.join("index.html")));

    // MCP tool surface, nested at /mcp; each connection shares the process's file sessions.
    let mcp_state = state.clone();
    let mcp_service = StreamableHttpService::new(
        move || Ok(mcp::NibMcp::new(&mcp_state)),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default(),
    );

    // Request-scoped limits belong on the REST surface ONLY. A global timeout would cut the
    // WebSocket and MCP's Streamable-HTTP stream, both of which are long-lived by design — the
    // co-editing session IS the connection staying open.
    let api = Router::new()
        .route("/api/version", get(version))
        .route("/api/me", get(me))
        .route("/api/token/rotate", post(rotate_token))
        .route("/api/files", get(list_files).post(create_file))
        .route(
            "/api/files/{*path}",
            get(get_file)
                .put(put_file)
                .patch(patch_file)
                .delete(delete_file),
        )
        // A `PUT` carries a whole SVG. Axum's 2MB default rejects a real illustration with a bare
        // 413 and no hint, so the cap is raised to something a drawing can actually hit — but kept,
        // because an unbounded body is a memory-exhaustion lever on a 256MB container.
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(30),
        ));

    let router = api
        .route("/auth/login", get(login::login))
        .route("/auth/callback", get(login::callback))
        .route("/auth/logout", post(login::logout))
        .route("/ws/files/{*path}", get(sync::ws_handler))
        .route("/ws/me", get(tabs::ws_handler))
        .nest_service("/mcp", mcp_service);
    let router = with_page(router, spa, &state.cfg.base);

    // Permissive CORS exists only for the dev split (the :5173 SPA calling the :4321 API). In
    // production the SPA is same-origin, and a wide-open CORS policy alongside a session cookie is
    // how you get CSRF — so it is never applied there, and never to a local nib, whose trust layer
    // refuses cross-origin requests outright.
    let router = if state.cfg.local {
        router
            .route("/status", get(local::status))
            .layer(axum::middleware::from_fn(local::trust))
    } else if state.cfg.dev_auth {
        router.layer(CorsLayer::permissive())
    } else {
        router
    };

    // Outermost, so it covers every route including the SPA and MCP. A panic in one handler
    // becomes a 500 for that request instead of a dropped connection with no status and no log
    // line — and, with `session::lock` recovering poisoned guards, the file stays usable after.
    router
        .layer(CatchPanicLayer::new())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

#[derive(Parser)]
#[command(
    name = "nib",
    version,
    about = "nib — a direct-manipulation SVG editor"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Edit the SVG files in a folder, in the browser and over MCP, from this machine only.
    Serve {
        /// The folder to edit.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Port to listen on (default 3062, or a free one if that's taken).
        #[arg(long)]
        port: Option<u16>,
        #[command(flatten)]
        page: config::Page,
    },
    /// MCP on stdio for a folder: forwards to the nib serving it, or serves it for the session.
    Mcp {
        /// The folder to edit.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Port to serve on when no nib serves the folder yet (default 3062, or a free one).
        #[arg(long)]
        port: Option<u16>,
        #[command(flatten)]
        page: config::Page,
    },
}

#[tokio::main]
async fn main() {
    // Logs go to stderr: stdout is `nib serve`'s one line for its launcher, and `nib mcp`'s
    // protocol.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        // Colour only for a person: an MCP client or a launcher keeps stderr as plain text.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "nib_backend=info,tower_http=warn".into()),
        )
        .init();

    let result = match Cli::parse().cmd {
        Some(Cmd::Serve { dir, port, page }) => local::serve(dir, port, page).await,
        Some(Cmd::Mcp { dir, port, page }) => stdio::mcp(dir, port, page).await,
        None => serve_deployed().await,
    };
    if let Err(e) = result {
        tracing::error!("{e}");
        std::process::exit(1);
    }
}

async fn serve_deployed() -> Result<(), String> {
    let cfg = Arc::new(Config::from_env()?);
    if cfg.dev_auth {
        tracing::warn!("NIB_DEV_AUTH=1 — auth gate bypassed; do not use in production");
    }
    if !cfg.oidc.is_some() && !cfg.dev_auth {
        // The deploy-1 state: nib is up and healthy, but nobody can sign in until kanidm has
        // minted the client secret and the second deploy writes the OIDC_* block.
        tracing::warn!("no OIDC_* configured — sign-in is unavailable until it is");
    }

    let pool = db::connect(&cfg.db_url)
        .await
        .map_err(|e| format!("open database: {e}"))?;
    if cfg.dev_auth {
        db::ensure_dev_user(&pool, &cfg.dev_token)
            .await
            .map_err(|e| format!("seed dev user: {e}"))?;
    }
    let files = Files::per_user(&cfg.files_root);
    match export::export_projects(&pool, &files).await {
        Ok(0) => {}
        Ok(n) => tracing::info!("exported {n} project(s) to files"),
        Err(e) => tracing::error!(error = %e, "project export failed; it retries next boot"),
    }

    let sessions = session::new_sessions();
    session::spawn_evictor(sessions.clone());

    let state = AppState {
        pool,
        sessions,
        tabs: tabs::Tabs::default(),
        files: Arc::new(files),
        cookie_key: Key::from(
            &hex::decode(&cfg.session_key).map_err(|_| "SESSION_KEY is not hex".to_string())?,
        ),
        oidc: Arc::new(OidcLazy::new(cfg.oidc.clone())),
        cfg: cfg.clone(),
    };

    // Load the fonts at boot rather than on the first label: it costs milliseconds, and a runtime
    // with no faces (a `scratch` image built without the fonts stage, a mount that didn't land)
    // then says so in the startup log instead of surfacing much later as "no font found" from a
    // conversion the user was in the middle of.
    let faces = fonts::database().len();
    if faces == 0 {
        tracing::warn!("no fonts available — outlining text and rendering labels will not work");
    }

    let addr = SocketAddr::from(([127, 0, 0, 1], cfg.port));
    tracing::info!(
        "nib-backend on http://{addr} (db: {}, files: {}, dist: {}, fonts: {faces})",
        cfg.db_url,
        cfg.files_root.display(),
        cfg.dist.display()
    );
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;
    axum::serve(listener, app(state))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// A throwaway SQLite file. Named per test so the suite can run in parallel.
    async fn test_pool(tag: &str) -> (SqlitePool, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("nib-{tag}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let pool = db::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap();
        (pool, path)
    }

    /// Production-shaped state: dev auth **off**, so the tests exercise the real credential tiers
    /// rather than falling through to the synthetic identity. Each test gets its own files root.
    fn test_state(pool: SqlitePool) -> AppState {
        let session_key = config::random_hex(64);
        let files_root = std::env::temp_dir().join(format!("nib-files-{}", config::random_hex(6)));
        let cfg = Arc::new(Config {
            db_url: String::new(),
            dist: std::env::temp_dir(),
            base: String::new(),
            port: 0,
            files_root: files_root.clone(),
            local: false,
            dev_auth: false,
            dev_token: String::new(),
            session_key: session_key.clone(),
            oidc: None,
        });
        AppState {
            pool,
            sessions: session::new_sessions(),
            tabs: tabs::Tabs::default(),
            files: Arc::new(Files::per_user(&files_root)),
            cookie_key: Key::from(&hex::decode(&session_key).unwrap()),
            oidc: Arc::new(OidcLazy::new(None)),
            cfg,
        }
    }

    async fn get(state: &AppState, uri: &str, token: Option<&str>) -> (StatusCode, String) {
        call(state, "GET", uri, token, &[], Body::empty()).await
    }

    async fn call(
        state: &AppState,
        method: &str,
        uri: &str,
        token: Option<&str>,
        headers: &[(&str, &str)],
        body: Body,
    ) -> (StatusCode, String) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let res = app(state.clone())
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).to_string())
    }

    fn json_body(v: serde_json::Value) -> Body {
        Body::from(v.to_string())
    }

    const JSON: (&str, &str) = ("content-type", "application/json");

    #[tokio::test]
    async fn a_page_built_for_a_path_is_served_there() {
        let pool = db::connect_memory().await.unwrap();
        db::ensure_local_user(&pool).await.unwrap();
        let mut st = test_state(pool);
        let root = st.cfg.files_root.clone();
        let dist = root.join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("index.html"), "the editor").unwrap();
        st.files = Arc::new(Files::local(&root).unwrap());
        let page = config::Page {
            dist: Some(dist),
            base: "/__nib".to_string(),
        };
        st.cfg = Arc::new(Config::local(root.clone(), 3063, page));
        let host = [("host", "127.0.0.1:3063")];
        let at = |uri: &'static str| call(&st, "GET", uri, None, &host, Body::empty());

        for uri in ["/__nib", "/__nib/", "/__nib/?file=a.svg"] {
            assert_eq!(
                at(uri).await,
                (StatusCode::OK, "the editor".into()),
                "{uri}"
            );
        }
        for uri in ["/__nib/api/files", "/api/files"] {
            assert_eq!(at(uri).await, (StatusCode::OK, "[]".into()), "{uri}");
        }
        let (_, me) = at("/__nib/api/me").await;
        let me: serde_json::Value = serde_json::from_str(&me).unwrap();
        assert_eq!(me["mcp"], "http://127.0.0.1:3063/mcp");

        let req = Request::builder()
            .uri("/?file=a.svg")
            .header("host", "127.0.0.1:3063");
        let res = app(st.clone())
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(res.headers()["location"], "/__nib/?file=a.svg");
        let _ = std::fs::remove_dir_all(&root);
    }

    async fn user_with_token(pool: &SqlitePool, sub: &str) -> (db::User, String) {
        let user = db::resolve_user(pool, sub, &format!("{sub}@example.com"), sub)
            .await
            .unwrap();
        let token = db::rotate_token(pool, user.id).await.unwrap();
        (user, token)
    }

    #[tokio::test]
    async fn files_are_created_listed_opened_moved_and_deleted() {
        let (pool, path) = test_pool("files").await;
        let (user, token) = user_with_token(&pool, "sub-a").await;
        let st = test_state(pool);
        let t = Some(token.as_str());

        let (status, body) = call(
            &st,
            "POST",
            "/api/files",
            t,
            &[JSON],
            json_body(serde_json::json!({ "path": "logos/mark.svg" })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let (_, listed) = get(&st, "/api/files", t).await;
        assert!(listed.contains("logos/mark.svg"), "{listed}");

        let (status, doc) = get(&st, "/api/files/logos/mark.svg", t).await;
        assert_eq!(status, StatusCode::OK);
        let doc: serde_json::Value = serde_json::from_str(&doc).unwrap();
        assert_eq!(doc["name"], "mark");
        assert!(!doc["model"].as_str().unwrap().is_empty());

        // The same path again is refused, not overwritten.
        let (status, _) = call(
            &st,
            "POST",
            "/api/files",
            t,
            &[JSON],
            json_body(serde_json::json!({ "path": "logos/mark.svg" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        let (status, body) = call(
            &st,
            "PATCH",
            "/api/files/logos/mark.svg",
            t,
            &[JSON],
            json_body(serde_json::json!({ "to": "mark-dark.svg" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let ws = st.files.for_user(&user).unwrap();
        assert!(ws.root().join("mark-dark.svg").exists());
        assert!(
            session::lock(&st.sessions).contains_key(&ws.root().join("mark-dark.svg")),
            "the open session followed the file"
        );

        let (status, _) = call(
            &st,
            "DELETE",
            "/api/files/mark-dark.svg",
            t,
            &[],
            Body::empty(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!ws.root().join("mark-dark.svg").exists());
        assert!(session::lock(&st.sessions).is_empty());
        let (status, _) = get(&st, "/api/files/mark-dark.svg", t).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let _ = std::fs::remove_file(&path);
    }

    /// A user's paths resolve inside their own folder and nowhere else: another user's file is
    /// simply not there, and a path that tries to climb out is refused before it touches the disk.
    #[tokio::test]
    async fn a_user_only_ever_reaches_their_own_folder() {
        let (pool, path) = test_pool("tenancy").await;
        let (owner, owner_token) = user_with_token(&pool, "sub-owner").await;
        let (_, intruder_token) = user_with_token(&pool, "sub-intruder").await;
        let st = test_state(pool);
        let ws = st.files.for_user(&owner).unwrap();
        std::fs::write(ws.root().join("private.svg"), session::BLANK_SVG).unwrap();

        // The owner opens it — the file is now resident in the registry.
        let (status, _) = get(&st, "/api/files/private.svg", Some(&owner_token)).await;
        assert_eq!(status, StatusCode::OK);

        // The intruder asks for the same name and reaches their own (empty) folder.
        let (status, _) = get(&st, "/api/files/private.svg", Some(&intruder_token)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let dir = store::user_dir(&owner);
        for climb in [
            format!("/api/files/../{dir}/private.svg"),
            format!("/api/files/..%2F{dir}%2Fprivate.svg"),
            "/api/files/%2Fetc%2Fpasswd.svg".to_string(),
        ] {
            let (status, _) = get(&st, &climb, Some(&intruder_token)).await;
            assert!(
                status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
                "{climb} → {status}"
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    // A tree-structural op (groupNodes) replays as a plain op on every client: all clients load
    // the same native model, so the origin's node uids resolve identically on a peer.
    #[tokio::test]
    async fn structural_op_replays_as_op() {
        let (pool, path) = test_pool("struct").await;
        let (user, _) = user_with_token(&pool, "sub-a").await;
        let st = test_state(pool);
        let ws = st.files.for_user(&user).unwrap();
        session::create(&ws, "p.svg", None).await.ok().unwrap();
        let sess = session::open(&st.sessions, &ws, "p.svg").await.unwrap();

        for name in ["a", "b"] {
            let op = serde_json::json!({
                "type": "addShape", "id": name,
                "spec": { "shape": "rect", "x0": 0, "y0": 0, "x1": 10, "y1": 10 },
                "attributes": {}
            });
            session::apply_ops(&sess, vec![op], "t").unwrap();
        }
        let uids: Vec<String> = {
            let s = session::lock(&sess);
            let doc = s.editor.doc().unwrap();
            doc.paths
                .iter()
                .filter(|p| !p.deleted)
                .map(|p| p.uid.clone())
                .collect()
        };
        assert_eq!(uids.len(), 2);

        let mut rx = session::lock(&sess).tx.subscribe();
        let group = serde_json::json!({
            "type": "groupNodes", "uids": uids, "uid": "grp-1", "name": "pair"
        });
        assert_eq!(
            session::apply_ops(&sess, vec![group], "clientA").unwrap(),
            1
        );
        let msg = rx.recv().await.unwrap();
        assert_eq!(msg.client_id, "clientA");
        assert_eq!(msg.ops[0]["type"], "groupNodes");
        assert!(session::lock(&sess).editor.to_svg().contains("<g"));

        let _ = std::fs::remove_file(&path);
    }

    /// The bearer token is an *API* credential: good enough to drive files (that's what an MCP
    /// client does), never good enough to read itself back or mint its replacement.
    #[tokio::test]
    async fn bearer_drives_the_api_but_not_the_account() {
        let (pool, path) = test_pool("bearer").await;
        let (_, token) = user_with_token(&pool, "sub-a").await;
        let st = test_state(pool);

        let (status, _) = get(&st, "/api/files", Some(&token)).await;
        assert_eq!(status, StatusCode::OK, "bearer drives the files API");

        let (status, _) = get(&st, "/api/me", Some(&token)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "bearer can't read itself");

        let (status, _) = call(
            &st,
            "POST",
            "/api/token/rotate",
            Some(&token),
            &[],
            Body::empty(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "bearer can't mint its own replacement"
        );

        // …and no credential at all is a 401, not a fallthrough.
        let (status, _) = get(&st, "/api/files", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn rotate_invalidates_the_previous_token() {
        let (pool, path) = test_pool("rotate").await;
        let (user, old) = user_with_token(&pool, "sub-a").await;
        let fresh = db::rotate_token(&pool, user.id).await.unwrap();
        assert_ne!(fresh, old);

        let st = test_state(pool.clone());
        let (status, _) = get(&st, "/api/files", Some(&old)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "old token is dead");
        let (status, _) = get(&st, "/api/files", Some(&fresh)).await;
        assert_eq!(status, StatusCode::OK, "new token works");

        let _ = std::fs::remove_file(&path);
    }

    /// Importing into an *open* file has to reach the live session, so a browser (or the LLM over
    /// MCP) doesn't go on editing the previous document and write it back over the import.
    #[tokio::test]
    async fn importing_into_an_open_file_updates_the_live_session() {
        let (pool, path) = test_pool("import").await;
        let (user, token) = user_with_token(&pool, "sub-a").await;
        let st = test_state(pool);
        let ws = st.files.for_user(&user).unwrap();
        session::create(&ws, "target.svg", None).await.ok().unwrap();
        let sess = session::open(&st.sessions, &ws, "target.svg")
            .await
            .unwrap();
        let mut rx = session::lock(&sess).tx.subscribe();

        // r##…##: the colour literal contains `"#`, which would close an `r#"…"#` string early.
        let imported = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><circle cx="50" cy="50" r="30" fill="#e11"/></svg>"##;
        let (status, doc) = call(
            &st,
            "PUT",
            "/api/files/target.svg",
            Some(&token),
            &[],
            Body::from(imported),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{doc}");
        assert!(session::lock(&sess).editor.to_svg().contains("circle"));
        let msg = rx.recv().await.unwrap();
        assert!(msg.reload && msg.ops.is_empty(), "peers re-fetch");

        let _ = std::fs::remove_file(&path);
    }

    /// Two imports racing: the second must lose loudly rather than silently win.
    #[tokio::test]
    async fn a_stale_import_is_refused_instead_of_clobbering() {
        let (pool, path) = test_pool("conflict").await;
        let (user, token) = user_with_token(&pool, "sub-a").await;
        let st = test_state(pool);
        let ws = st.files.for_user(&user).unwrap();
        session::create(&ws, "target.svg", None).await.ok().unwrap();
        let t = Some(token.as_str());
        let generation = |doc: &str| {
            serde_json::from_str::<serde_json::Value>(doc).unwrap()["generation"]
                .as_str()
                .unwrap()
                .to_string()
        };

        let (_, doc) = get(&st, "/api/files/target.svg", t).await;
        let seen = generation(&doc);
        let first = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><circle cx="50" cy="50" r="30" fill="#e11"/></svg>"##;
        let second = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect x="10" y="10" width="20" height="20" fill="#11e"/></svg>"##;
        let put = |svg: &'static str, if_match: Option<String>| {
            let st = st.clone();
            let token = token.clone();
            async move {
                let headers: Vec<(&str, &str)> = match &if_match {
                    Some(g) => vec![("if-match", g.as_str())],
                    None => vec![],
                };
                call(
                    &st,
                    "PUT",
                    "/api/files/target.svg",
                    Some(&token),
                    &headers,
                    Body::from(svg),
                )
                .await
            }
        };

        assert_eq!(put(first, Some(seen.clone())).await.0, StatusCode::OK);
        let (status, _) = put(second, Some(seen.clone())).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (_, doc) = get(&st, "/api/files/target.svg", t).await;
        assert!(
            doc.contains("circle") && !doc.contains("<rect"),
            "first import survived"
        );

        // Re-read and retry: the guard is recoverable, not a wall.
        let (status, _) = put(second, Some(generation(&doc))).await;
        assert_eq!(status, StatusCode::OK);
        // No If-Match forces; an empty one is a caller bug.
        assert_eq!(put(first, None).await.0, StatusCode::OK);
        assert_eq!(
            put(first, Some("\"\"".into())).await.0,
            StatusCode::BAD_REQUEST
        );

        let _ = std::fs::remove_file(&path);
    }

    /// The pre-registration state: no `OIDC_*` yet, kanidm hasn't issued the client secret. nib
    /// must stay up and answer honestly rather than crash or let anyone in.
    #[tokio::test]
    async fn without_oidc_the_service_stays_up_and_closed() {
        let (pool, path) = test_pool("nooidc").await;
        let st = test_state(pool);

        let (status, _) = get(&st, "/api/version", None).await;
        assert_eq!(status, StatusCode::OK, "health check is unauthenticated");

        let (status, body) = get(&st, "/auth/login", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("auth not configured"), "actionable: {body}");

        let (status, _) = get(&st, "/api/me", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let _ = std::fs::remove_file(&path);
    }

    /// A migration has to apply to a database that already holds DATA, not just to a fresh file.
    ///
    /// This is the test whose absence let a broken migration reach the Pi. Every other test starts
    /// from an empty database, where `projects` has no rows — so 0006's original table rebuild
    /// dropped `users` without violating `projects.user_id`'s foreign key, passed everywhere, and
    /// then crash-looped the deployment on the first real row. Foreign keys are on (`db::connect`),
    /// which is what turned a latent rebuild into a hard failure.
    ///
    /// It drives the migration FILES rather than `db::connect`, because what has to be proven is
    /// that the SQL survives existing rows — and `_sqlx_migrations` bookkeeping would only get in
    /// the way of standing a pre-0006 database up by hand.
    #[tokio::test]
    async fn a_migration_applies_to_a_database_that_already_has_rows() {
        let path = std::env::temp_dir().join(format!("nib-mig-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}?mode=rwc", path.display()))
            .await
            .unwrap();
        // One connection for the whole test: `pragma foreign_keys` is per-connection, and the
        // point is to run the migration with it ON, the way the real pool does.
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query("pragma foreign_keys = on")
            .execute(&mut *conn)
            .await
            .unwrap();

        // The schema as it stood before token hashing, from the files themselves so this can't
        // drift from what a real deployment has on disk.
        for sql in [
            include_str!("../migrations/0001_init.sql"),
            include_str!("../migrations/0002_model.sql"),
            include_str!("../migrations/0003_oidc_users.sql"),
            include_str!("../migrations/0004_retire_the_shared_dev_token.sql"),
            include_str!("../migrations/0005_project_generation.sql"),
        ] {
            sqlx::raw_sql(sql).execute(&mut *conn).await.unwrap();
        }
        // A user, and a project pointing at it — the row that makes dropping `users` illegal.
        sqlx::query(
            "insert into users (name, token, sub) values ('someone', 'plain-secret', 's1')",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        sqlx::query(
            "insert into projects (user_id, name, svg, model) values (1, 'sketch', '<svg/>', '')",
        )
        .execute(&mut *conn)
        .await
        .unwrap();

        // …and the migration, wrapped in a transaction exactly as sqlx runs it. That wrapping is
        // load-bearing: it is why `pragma foreign_keys = off` is not an option inside a migration.
        sqlx::raw_sql(&format!(
            "begin;\n{}\ncommit;",
            include_str!("../migrations/0006_hash_tokens.sql")
        ))
        .execute(&mut *conn)
        .await
        .expect("0006 applies over existing rows");

        // The project survived, still attached to its user, with nothing dangling.
        let projects: i64 = sqlx::query_scalar("select count(*) from projects where user_id = 1")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(projects, 1, "the project kept its owner");
        let violations: i64 =
            sqlx::query_scalar("select count(*) from pragma_foreign_key_check('projects')")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        assert_eq!(violations, 0, "no dangling reference left behind");

        // The plaintext is destroyed, not merely hidden behind a renamed column.
        let plain: i64 =
            sqlx::query_scalar("select count(*) from users where retired_plaintext_token = ?")
                .bind("plain-secret")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        assert_eq!(plain, 0, "the stored secret was overwritten");
        drop(conn);
        assert!(
            db::user_by_token(&pool, "plain-secret")
                .await
                .unwrap()
                .is_none(),
            "and it no longer resolves to anyone"
        );

        // The user is still there and can mint a working credential again.
        let user = db::user_by_sub(&pool, "s1").await.unwrap().expect("kept");
        let fresh = db::rotate_token(&pool, user.id).await.unwrap();
        assert_eq!(
            db::user_by_token(&pool, &fresh).await.unwrap().unwrap().id,
            user.id
        );

        pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    /// Migration 0006 invalidates every stored token rather than converting it, and this is the
    /// half of that decision worth pinning: a credential that was readable in every backup must
    /// stop working, while the row that held it keeps its id — and therefore its projects.
    ///
    /// It subsumes migration 0004, which retired one *published* token. Nothing carried forward
    /// authenticates now, so the old row needs no special case.
    #[tokio::test]
    async fn no_token_survives_the_move_to_hashes() {
        let (pool, path) = test_pool("olddev").await;
        // A row as the pre-hash build left it: identified by `sub`, its token long since stored.
        let before = db::resolve_user(&pool, "sub-old", "old@example.com", "old")
            .await
            .unwrap();
        let known = db::rotate_token(&pool, before.id).await.unwrap();
        assert_eq!(
            db::user_by_token(&pool, &known).await.unwrap().unwrap().id,
            before.id,
            "it works before the tokens are cleared"
        );

        // What the migration does to every row: the hash goes, so nothing matches.
        sqlx::query("update users set token_hash = null, token_hint = ''")
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            db::user_by_token(&pool, &known).await.unwrap().is_none(),
            "a token stored before the move stops working"
        );
        // A NULL hash must not match a *presented* token either — SQL NULL comparison does the
        // right thing here, but silently, so it is asserted rather than assumed.
        assert!(
            db::user_by_token(&pool, "").await.unwrap().is_none(),
            "and an empty presented token matches no cleared row"
        );

        // The user is still there, and rotating gives them a working credential again.
        let after = db::user_by_sub(&pool, "sub-old")
            .await
            .unwrap()
            .expect("the row survived");
        assert_eq!(after.id, before.id, "same row, so same projects");
        let fresh = db::rotate_token(&pool, before.id).await.unwrap();
        assert_eq!(
            db::user_by_token(&pool, &fresh).await.unwrap().unwrap().id,
            before.id
        );
        assert!(
            after.token_hint.is_empty(),
            "nothing is shown for a cleared token"
        );
        assert_eq!(
            db::user_by_sub(&pool, "sub-old")
                .await
                .unwrap()
                .unwrap()
                .token_hint,
            db::token_hint(&fresh),
            "and the hint identifies the new one"
        );

        // Seeding the dev identity still works on top of all that — a dev restarts all day.
        let dev = db::ensure_dev_user(&pool, db::DEV_TOKEN_DEFAULT)
            .await
            .unwrap();
        db::ensure_dev_user(&pool, db::DEV_TOKEN_DEFAULT)
            .await
            .unwrap();
        assert_eq!(
            db::user_by_token(&pool, db::DEV_TOKEN_DEFAULT)
                .await
                .unwrap()
                .expect("the dev token resolves")
                .id,
            dev.id
        );

        pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    /// The seed also has to survive the state that caused the panic in the first place: something
    /// *else* holding the token it is about to claim.
    #[tokio::test]
    async fn seeding_takes_the_dev_token_from_whoever_holds_it() {
        let (pool, path) = test_pool("takedev").await;
        let other = db::resolve_user(&pool, "someone-else", "them@example.com", "them")
            .await
            .unwrap();
        db::set_token(&pool, other.id, db::DEV_TOKEN_DEFAULT)
            .await
            .unwrap();

        let dev = db::ensure_dev_user(&pool, db::DEV_TOKEN_DEFAULT)
            .await
            .unwrap();
        let holder = db::user_by_token(&pool, db::DEV_TOKEN_DEFAULT)
            .await
            .unwrap()
            .expect("someone holds it");
        assert_eq!(holder.id, dev.id, "the dev identity ends up with it");
        // The other user keeps working — with a token of their own, not a shared one.
        let them = db::user_by_sub(&pool, "someone-else")
            .await
            .unwrap()
            .expect("still there");
        assert_eq!(them.id, other.id);
        // They no longer hold the dev token — that is what  proves — and a
        // fresh one still authenticates them, so being displaced did not lock them out. The token
        // itself is unreadable now (only its hash is stored), so this checks the behaviour rather
        // than the stored value.
        let theirs = db::rotate_token(&pool, other.id).await.unwrap();
        assert!(theirs.starts_with("nib_"));
        assert_eq!(
            db::user_by_token(&pool, &theirs).await.unwrap().unwrap().id,
            other.id
        );

        pool.close().await;
        let _ = std::fs::remove_file(&path);
    }
}
