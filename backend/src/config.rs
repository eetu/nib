//! Boot configuration, read once from the environment.
//!
//! The load-bearing rule here is that **OIDC is all-four-or-nothing**. A client secret is issued
//! by a *running* kanidm, so on a fresh fleet install there is a window where the other three
//! variables can be composed and that one cannot: a present-but-empty `OIDC_CLIENT_SECRET` must
//! therefore yield `None` — the service stays up and closed — rather than a half-configured client
//! that fails at the first login. (`../keel` deploys nib; a sealed environment there fails by name
//! until the secret is in the vault, so this is the safety net under that bootstrap, not a stage
//! of it.)

use std::path::PathBuf;

/// The four env vars that make up a usable OIDC client. Absent (or any one empty) = not configured.
#[derive(Clone)]
pub struct OidcSettings {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_url: String,
}

impl OidcSettings {
    /// All four or `None` — the `?` on each `filter` short-circuits the whole `Option`.
    fn from_env() -> Option<Self> {
        let issuer = env_nonempty("OIDC_ISSUER")?;
        let client_id = env_nonempty("OIDC_CLIENT_ID")?;
        let client_secret = env_nonempty("OIDC_CLIENT_SECRET")?;
        let redirect_url = env_nonempty("OIDC_REDIRECT_URL")?;
        Some(Self {
            issuer,
            client_id,
            client_secret,
            redirect_url,
        })
    }
}

/// The built SPA a local nib serves.
#[derive(clap::Args, Clone, Default)]
pub struct Page {
    /// The built SPA to serve (default: `NIB_DIST`, else ../frontend/dist).
    #[arg(long)]
    pub dist: Option<PathBuf>,
    /// The path the SPA was built to live under (its `BASE_PATH`), such as /__nib (default: the root).
    #[arg(long, default_value = "", hide_default_value = true, value_parser = base_path)]
    pub base: String,
}

/// A path to nest routes under: a leading slash, no trailing one, and nothing a router would read
/// as a pattern.
fn base_path(given: &str) -> Result<String, String> {
    let base = given.trim_end_matches('/');
    let plain = |c: char| c.is_ascii_alphanumeric() || "/-_.".contains(c);
    if base.is_empty() || (base.starts_with('/') && base.chars().all(plain)) {
        Ok(base.to_string())
    } else {
        Err("expected a path such as /__nib".to_string())
    }
}

pub struct Config {
    pub db_url: String,
    pub dist: PathBuf,
    /// The path the SPA in `dist` was built to live under, such as `/__nib`; empty for the root.
    pub base: String,
    pub port: u16,
    /// Where documents live: each user's folder of files under `users/`. `NIB_FILES`, else
    /// `files/` beside the database, which puts it inside whatever volume holds the database.
    pub files_root: PathBuf,
    /// `nib serve <dir>`: one folder, one implicit user, loopback only (see `local.rs`).
    pub local: bool,
    /// Local-dev bypass: synthesize an identity instead of requiring a login. Never set in prod.
    pub dev_auth: bool,
    /// Token seeded for the dev user under `dev_auth` — lets `just dev` + a local MCP client work
    /// with zero setup. Not seeded at all in production; real users mint their own on first login.
    pub dev_token: String,
    /// Hex, ≥64 bytes decoded — the signing key for the session cookie.
    pub session_key: String,
    pub oidc: Option<OidcSettings>,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|s| !s.trim().is_empty())
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let dev_auth = env_nonempty("NIB_DEV_AUTH").is_some_and(|v| v != "0");
        let db_url = env_nonempty("NIB_DB").unwrap_or_else(|| "sqlite:nib.db".to_string());
        Ok(Self {
            files_root: env_nonempty("NIB_FILES")
                .map(PathBuf::from)
                .unwrap_or_else(|| beside_db(&db_url).join("files")),
            db_url,
            dist: default_dist(),
            base: String::new(),
            port: env_nonempty("NIB_PORT")
                .and_then(|p| p.parse().ok())
                .unwrap_or(4321),
            local: false,
            dev_auth,
            dev_token: env_nonempty("NIB_DEV_TOKEN")
                .unwrap_or_else(|| crate::db::DEV_TOKEN_DEFAULT.to_string()),
            session_key: resolve_session_key(dev_auth)?,
            oidc: OidcSettings::from_env(),
        })
    }

    /// `nib serve`: the folder is the workspace and the only user is whoever reaches the port.
    pub fn local(root: PathBuf, port: u16, page: Page) -> Self {
        Self {
            db_url: "sqlite::memory:".to_string(),
            dist: page.dist.unwrap_or_else(default_dist),
            base: page.base,
            port,
            files_root: root,
            local: true,
            dev_auth: false,
            dev_token: String::new(),
            session_key: random_hex(64),
            oidc: None,
        }
    }
}

fn default_dist() -> PathBuf {
    PathBuf::from(env_nonempty("NIB_DIST").unwrap_or_else(|| "../frontend/dist".to_string()))
}

/// The directory holding the SQLite file a `sqlite:` URL names.
fn beside_db(url: &str) -> PathBuf {
    let path = url
        .strip_prefix("sqlite:")
        .unwrap_or(url)
        .trim_start_matches("//");
    let path = path.split('?').next().unwrap_or_default();
    PathBuf::from(path)
        .parent()
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Fail closed in production, random-ephemeral under dev auth.
///
/// A missing key in prod is not recoverable by guessing: every session cookie the process signs
/// would be invalidated on the next restart, silently logging everyone out in a loop. Better to
/// refuse to boot and let the deploy show the error.
fn resolve_session_key(dev_auth: bool) -> Result<String, String> {
    match env_nonempty("SESSION_KEY") {
        Some(k) => {
            let decoded = hex::decode(&k)
                .map_err(|_| "SESSION_KEY must be hex (128 chars = 64 bytes)".to_string())?;
            if decoded.len() < 64 {
                return Err(format!(
                    "SESSION_KEY too short: {} bytes decoded, need >=64 (128 hex chars). \
                     Generate one with `openssl rand -hex 64`",
                    decoded.len()
                ));
            }
            Ok(k)
        }
        None if dev_auth => {
            tracing::warn!(
                "SESSION_KEY unset; using a random ephemeral key (dev auth only). Sessions drop on restart."
            );
            Ok(random_hex(64))
        }
        None => Err("SESSION_KEY is required when NIB_DEV_AUTH is off. \
                     Generate one with `openssl rand -hex 64`"
            .to_string()),
    }
}

/// `n` random bytes, hex-encoded.
pub fn random_hex(n: usize) -> String {
    use rand::Rng;
    let mut bytes = vec![0u8; n];
    rand::rng().fill(&mut bytes[..]);
    hex::encode(bytes)
}
