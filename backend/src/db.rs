//! SQLite persistence via `sqlx`: users and their tokens. Documents are files (see `store`); the
//! `projects` table survives only until `export` has written each row out as one. Queries are
//! runtime-checked (`query_as`), so there's no build-time database dependency.

use std::str::FromStr;
use std::time::Duration;

use sqlx::FromRow;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};

/// The dev token if `NIB_DEV_TOKEN` is unset — so `just dev` + a local MCP client work with zero
/// setup. Seeded **only** under `NIB_DEV_AUTH`; a production deploy never creates this user, and
/// real users mint their own token on first OIDC login.
pub const DEV_TOKEN_DEFAULT: &str = "nib-dev-token";

/// The OIDC subject of the synthetic dev identity. Sharing one `sub` between the dev-auth cookie
/// tier and the seeded dev token means both resolve to the *same* row — otherwise `just dev` would
/// silently give the browser and the MCP client two different users with two folders of files.
pub const DEV_SUB: &str = "dev";

/// The one user of `nib serve`: whoever can reach its loopback port.
pub const LOCAL_SUB: &str = "local";

#[derive(Clone, FromRow)]
pub struct User {
    pub id: i64,
    pub name: String,
    /// The first characters of the bearer token, in the clear — enough to tell one token from
    /// another in the UI, worth nothing as a credential. The token itself is only ever held as a
    /// hash, so nothing can hand it back after the moment it was minted.
    pub token_hint: String,
    /// `None` only for rows predating OIDC (and never in a fresh deployment).
    pub email: Option<String>,
    /// The OIDC subject; names the user's folder of files (`store::user_dir`).
    pub sub: Option<String>,
}

/// The columns a `User` is built from. Spelled once: every lookup must select the same set, and
/// `token` is deliberately not among them.
const USER_COLS: &str = "id, name, token_hint, email, sub";

/// Mint a fresh bearer token. Prefixed so it's recognisable in a config file or a paste.
pub fn mint_token() -> String {
    format!("nib_{}", crate::config::random_hex(32))
}

/// A token's stored form. See `migrations/0006` for why this is a bare SHA-256 and not a KDF.
pub fn hash_token(token: &str) -> String {
    use std::fmt::Write;

    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(token.as_bytes());
    h.finalize()
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// The part of a token safe to show. `nib_` plus 8 of the 64 hex characters: enough to recognise
/// which token a client is configured with, 56 characters short of being usable.
pub fn token_hint(token: &str) -> String {
    token.chars().take(12).collect()
}

/// Open (creating if missing) the SQLite database at `url` and run migrations.
///
/// The journal mode is the load-bearing setting. SQLite's default rollback journal takes a lock
/// that excludes *readers* for the whole write, so with a pool of connections a co-editing session
/// — the human's `PUT`, the LLM's op, and a page load all landing together — produces
/// `database is locked` under ordinary use rather than under stress. WAL lets readers run
/// alongside the writer, and `busy_timeout` makes the one remaining case (two writers) wait its
/// turn instead of failing instantly.
pub async fn connect(url: &str) -> Result<SqlitePool, sqlx::Error> {
    let opts = SqliteConnectOptions::from_str(url)?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        // NORMAL is the documented companion to WAL: durable across a process crash, and only a
        // very recent commit is at risk if the machine loses power. FULL fsyncs every commit,
        // which on the Pi's SD card is the difference between an edit landing and a visible stall.
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(opts)
        .await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

/// A database that lives only as long as the process — `nib serve`'s, which keeps nothing but its
/// one user. One connection, because every connection to `:memory:` is a separate database, and
/// never expired, because the database goes with it (by default a pool closes one after 10 min
/// idle, or 30 min in all).
pub async fn connect_memory() -> Result<SqlitePool, sqlx::Error> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true))
        .await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

/// The local user, created on first call.
pub async fn ensure_local_user(pool: &SqlitePool) -> Result<User, sqlx::Error> {
    resolve_user(pool, LOCAL_SUB, "", "you").await
}

/// A project not yet written out as a file (`migrations/0008`).
#[derive(FromRow)]
pub struct Unexported {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub model: String,
    pub svg: String,
    pub sub: Option<String>,
}

pub async fn unexported_projects(pool: &SqlitePool) -> Result<Vec<Unexported>, sqlx::Error> {
    sqlx::query_as::<_, Unexported>(
        "select p.id, p.user_id, p.name, p.model, p.svg, u.sub from projects p \
         join users u on u.id = p.user_id where p.exported_at is null order by p.id",
    )
    .fetch_all(pool)
    .await
}

pub async fn mark_exported(pool: &SqlitePool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("update projects set exported_at = datetime('now') where id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Look up (or create) the user behind a verified OIDC subject, refreshing the mutable profile
/// bits. Identity is the `sub` — an issuer-stable id — so a rename or a changed email address
/// follows the same account instead of forking a new one.
///
/// A brand-new user gets a freshly minted bearer token here, at creation: that's the credential
/// the UI shows in Settings and the user pastes into an MCP client.
pub async fn resolve_user(
    pool: &SqlitePool,
    sub: &str,
    email: &str,
    name: &str,
) -> Result<User, sqlx::Error> {
    let token = mint_token();
    sqlx::query_as::<_, User>(&format!(
        // `retired_plaintext_token` is migration 0006's renamed corpse of the old column: kept
        // because dropping it would mean rebuilding the table, still `not null unique`, so every
        // row needs a distinct meaningless value. Nothing ever reads it.
        "insert into users (name, retired_plaintext_token, token_hash, token_hint, sub, email) \
         values (?, lower(hex(randomblob(16))), ?, ?, ?, ?) \
         on conflict(sub) do update set email = excluded.email, name = excluded.name \
         returning {USER_COLS}",
    ))
    .bind(name)
    .bind(hash_token(&token))
    .bind(token_hint(&token))
    .bind(sub)
    .bind(email)
    .fetch_one(pool)
    .await
}

/// Ensure the synthetic `developer` user exists and carries `token` (idempotent — dev bootstrap).
/// Only called under `NIB_DEV_AUTH`.
///
/// It *takes* the token rather than assuming it's free: `token` is unique, and a database that
/// predates OIDC has a row holding the very token this seeds (see migration 0004). Whoever else has
/// it gets a fresh one — under dev auth the token is how the developer authenticates, so the seed
/// has to win, and the alternative is what used to happen: a unique-constraint error that panics
/// the process before it can serve anything.
pub async fn ensure_dev_user(pool: &SqlitePool, token: &str) -> Result<User, sqlx::Error> {
    let user = resolve_user(pool, DEV_SUB, "dev@localhost", "developer").await?;
    let mut tx = pool.begin().await?;
    // Whoever else holds this token gets a fresh (unguessable) one. Matched on the hash, since
    // that is now the only form stored.
    sqlx::query(
        "update users set token_hash = lower(hex(randomblob(32))), token_hint = '', \
         token_rotated_at = datetime('now') where token_hash = ? and id <> ?",
    )
    .bind(hash_token(token))
    .bind(user.id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "update users set token_hash = ?, token_hint = ?, \
         token_rotated_at = datetime('now') where id = ?",
    )
    .bind(hash_token(token))
    .bind(token_hint(token))
    .bind(user.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(User {
        token_hint: token_hint(token),
        ..user
    })
}

/// Replace a user's bearer token. Every surface re-resolves the token per request, so the old one
/// stops working immediately — except on already-established WebSockets, which authenticate at
/// connect time only.
pub async fn set_token(pool: &SqlitePool, user_id: i64, token: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update users set token_hash = ?, token_hint = ?, \
         token_rotated_at = datetime('now') where id = ?",
    )
    .bind(hash_token(token))
    .bind(token_hint(token))
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Mint a new bearer for `user_id` and return it.
pub async fn rotate_token(pool: &SqlitePool, user_id: i64) -> Result<String, sqlx::Error> {
    let token = mint_token();
    set_token(pool, user_id, &token).await?;
    Ok(token)
}

/// Resolve a presented bearer token. The hash is what's compared, so the database never holds the
/// value an attacker would need — and the comparison stays one indexed read.
pub async fn user_by_token(pool: &SqlitePool, token: &str) -> Result<Option<User>, sqlx::Error> {
    sqlx::query_as::<_, User>(&format!(
        "select {USER_COLS} from users where token_hash = ?"
    ))
    .bind(hash_token(token))
    .fetch_optional(pool)
    .await
}

/// Look up a user by OIDC subject — the read behind the session cookie.
pub async fn user_by_sub(pool: &SqlitePool, sub: &str) -> Result<Option<User>, sqlx::Error> {
    sqlx::query_as::<_, User>(&format!("select {USER_COLS} from users where sub = ?"))
        .bind(sub)
        .fetch_optional(pool)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_memory_database_never_expires() {
        let pool = connect_memory().await.unwrap();
        assert_eq!(pool.options().get_idle_timeout(), None);
        assert_eq!(pool.options().get_max_lifetime(), None);
    }
}
