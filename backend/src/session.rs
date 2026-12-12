//! Open documents. Each open file has ONE authoritative `nib_core::Editor`, keyed by the file's
//! absolute path and shared by every client editing it (the MCP connection + the browser over
//! WebSocket). All edits funnel through [`apply_ops`]: mutate the editor, broadcast the ops to the
//! file's other subscribers, and schedule a write of the file + its sidecar.
//!
//! **Writes are latest-wins.** Each edit bumps a sequence number and spawns a writer; a writer
//! that reaches the I/O lock and finds a newer number queued behind it does nothing, since that
//! one will write a document that includes this edit. A drag that fires sixty ops writes the file
//! a handful of times, and never out of order. Rename and delete take the same I/O lock, so no
//! write lands at a path the file has just left.
//!
//! **The disk is checked before every write.** The file there should be the one nib last wrote or
//! read (`on_disk`); anything else was written by someone else — an editor, a formatter, `git
//! checkout` — and the disk wins: the session reloads from it, and the version that was about to be
//! written is kept in `.nib/trash` instead of overwriting theirs. Only the latest version counts:
//! a `git restore` to a version nib wrote an hour ago is as much someone else's change as any
//! other, and remembering older hashes is exactly what would let a save write over it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use nib_core::Editor;
use nib_core::ops::Op;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::store::{self, Located, StoreError, Workspace};

pub type Sessions = Arc<Mutex<HashMap<PathBuf, Arc<Mutex<FileSession>>>>>;

pub fn new_sessions() -> Sessions {
    Arc::new(Mutex::new(HashMap::new()))
}

/// Lock a mutex, ignoring poisoning.
///
/// Poisoning is the wrong failure model here. A `std::sync::Mutex` is marked poisoned forever once
/// a thread panics while holding it, so `lock().unwrap()` turns *one* panic — a malformed op that
/// trips an assert deep in the core, say — into that file being permanently unopenable for the
/// life of the process, by everyone. The editor behind the lock is a plain document model, not an
/// invariant-carrying structure that a half-finished mutation leaves dangerous to read; the worst
/// a recovered guard exposes is an edit that didn't complete, which the next op overwrites and
/// undo can take back. Staying up and serving that is strictly better than bricking the file.
pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A message to a file's subscribers. `client_id` is the origin, so a client ignores the echo of
/// its own edits. Ops replay cleanly on every client because all clients load the **same native
/// model** (node `uid`s are shared identity carried by the model).
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct SyncMsg {
    #[serde(rename = "clientId")]
    pub client_id: String,
    #[serde(default)]
    pub ops: Vec<serde_json::Value>,
    /// The whole document was replaced (an import, undo, a change made outside nib) rather than
    /// edited. Ops can't express that, so peers re-fetch the file instead of replaying anything.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reload: bool,
    /// The file was renamed to this path; peers follow it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved: Option<String>,
    /// The file was deleted (or vanished from disk); peers detach.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
    /// Something the human should be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    /// From a client: step the document's history (`undo` / `redo`) instead of applying ops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<String>,
}

/// Stamp a fresh globally-unique `uid` (or `uids`, for `releaseCompound`) onto a create-op that
/// lacks one — so the node's identity is minted once and carried, never re-invented by a peer
/// replaying the op. A no-op for non-create ops and for ops that already carry a uid.
fn ensure_create_uid(op: &mut serde_json::Value) {
    let Some(ty) = op.get("type").and_then(|t| t.as_str()) else {
        return;
    };
    match ty {
        "releaseCompound" => {
            let n = op
                .get("ids")
                .and_then(|v| v.as_array())
                .map_or(0, |a| a.len());
            let has = op
                .get("uids")
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty());
            if n > 0 && !has {
                let uids: Vec<String> = (0..n).map(|_| nib_core::model::tree::new_id()).collect();
                op["uids"] = serde_json::json!(uids);
            }
        }
        "createComponent" => {
            for key in ["uid", "useUid", "defsUid"] {
                if op.get(key).and_then(|v| v.as_str()).is_none() {
                    op[key] = serde_json::json!(nib_core::model::tree::new_id());
                }
            }
        }
        "detachInstance" => {
            // The baked wrapper <g>'s uid; its descendants derive deterministically from it.
            if op.get("gUid").and_then(|v| v.as_str()).is_none() {
                op["gUid"] = serde_json::json!(nib_core::model::tree::new_id());
            }
        }
        "duplicateNode" => {
            // The copy's uid; its descendants' derive from it.
            if op.get("newUid").and_then(|v| v.as_str()).is_none() {
                op["newUid"] = serde_json::json!(nib_core::model::tree::new_id());
            }
        }
        "addPath" | "addShape" | "booleanOp" | "combinePaths" | "outlineStroke" | "offsetPath"
        | "stampInstance" | "setDropShadow" | "addText"
            if op.get("uid").and_then(|v| v.as_str()).is_none() =>
        {
            op["uid"] = serde_json::json!(nib_core::model::tree::new_id());
        }
        _ => {}
    }
}

/// A document's generation names one wholesale replacement of it, so `PUT`'s `If-Match` can refuse
/// a replacement that would land on top of one its author never saw. In memory only: the prefix
/// changes per process, so a client holding a generation from before a restart is stale rather than
/// accidentally matching a counter that started over.
static BOOT: LazyLock<String> = LazyLock::new(|| crate::config::random_hex(3));
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn next_generation() -> String {
    format!(
        "{}-{}",
        *BOOT,
        GENERATION.fetch_add(1, Ordering::Relaxed) + 1
    )
}

#[derive(Default)]
struct Writer {
    seq: AtomicU64,
    io: tokio::sync::Mutex<()>,
}

/// The authoritative in-memory session for one open file.
pub struct FileSession {
    pub ws: Arc<Workspace>,
    /// Where the file is now — a rename moves it.
    pub loc: Located,
    pub editor: Editor,
    pub tx: broadcast::Sender<SyncMsg>,
    /// When this session was last opened or edited — drives idle eviction.
    pub last_touched: Instant,
    pub generation: String,
    pub project_id: Option<i64>,
    /// Told to the next reader (how the file opened, a change from outside).
    notice: Option<String>,
    /// The sidecar didn't match the file; the first write moves it to the trash.
    stale_sidecar: bool,
    /// A sidecar taken from a moved file; the first write retires it.
    adopted: Option<PathBuf>,
    /// The hash of the file as nib last wrote or read it.
    on_disk: String,
    closed: bool,
    writer: Arc<Writer>,
}

impl FileSession {
    /// The notice waiting for the next reader, if any.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// The waiting notice, left for the human's tab to take.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    fn send(&self, msg: SyncMsg) {
        let _ = self.tx.send(msg);
    }
}

fn blocking_err(e: tokio::task::JoinError) -> StoreError {
    StoreError::Io(std::io::Error::other(e))
}

/// Get (or load from disk) the session for `rel` in `ws`. The path is resolved against the
/// workspace on every call — that resolution IS the access check, since a user's workspace is the
/// only folder their paths can name.
pub async fn open(
    sessions: &Sessions,
    ws: &Arc<Workspace>,
    rel: &str,
) -> Result<Arc<Mutex<FileSession>>, StoreError> {
    let loc = ws.locate(rel)?;
    if let Some(s) = lock(sessions).get(&loc.abs).cloned() {
        lock(&s).last_touched = Instant::now();
        return Ok(s);
    }
    let (ws2, loc2) = (ws.clone(), loc.clone());
    let loaded = tokio::task::spawn_blocking(move || ws2.load(&loc2))
        .await
        .map_err(blocking_err)??;
    let mut map = lock(sessions);
    if let Some(s) = map.get(&loc.abs) {
        return Ok(s.clone()); // someone else opened it while this one was reading
    }
    let (tx, _rx) = broadcast::channel(256);
    let session = FileSession {
        ws: ws.clone(),
        loc: loc.clone(),
        editor: loaded.editor,
        tx,
        last_touched: Instant::now(),
        generation: next_generation(),
        project_id: loaded.project_id,
        notice: loaded.notice,
        stale_sidecar: loaded.stale_sidecar,
        adopted: loaded.adopted,
        on_disk: loaded.svg_hash,
        closed: false,
        writer: Arc::default(),
    };
    let session = Arc::new(Mutex::new(session));
    map.insert(loc.abs, session.clone());
    Ok(session)
}

/// What a writer found.
enum Outcome {
    Written(String),
    /// The file on disk isn't one nib wrote or read: someone else changed it.
    External,
    /// The file is gone from disk.
    Gone,
}

struct WriteJob {
    ws: Arc<Workspace>,
    loc: Located,
    svg: String,
    model: String,
    project_id: Option<i64>,
    stale_sidecar: bool,
    adopted: Option<PathBuf>,
    on_disk: String,
}

impl WriteJob {
    fn run(self) -> std::io::Result<Outcome> {
        match std::fs::read(&self.loc.abs) {
            Ok(bytes) if store::hash(&bytes) != self.on_disk => {
                // Theirs stays; ours goes where it can still be found.
                self.ws.keep_in_trash(&self.loc.rel, self.svg.as_bytes())?;
                return Ok(Outcome::External);
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Outcome::Gone),
            Err(e) => return Err(e),
        }
        if self.stale_sidecar {
            self.ws.retire_sidecar(&self.loc.rel)?;
        }
        if let Some(orphan) = &self.adopted {
            self.ws.retire(orphan, &self.loc.rel)?;
        }
        self.ws
            .write_document(&self.loc, &self.svg, &self.model, self.project_id)
            .map(Outcome::Written)
    }
}

/// Write the session's document to disk, soon. See the module docs for the ordering rules.
fn schedule_write(session: &Arc<Mutex<FileSession>>) {
    let writer = lock(session).writer.clone();
    let seq = writer.seq.fetch_add(1, Ordering::SeqCst) + 1;
    let session = session.clone();
    tokio::spawn(async move {
        let _io = writer.io.lock().await;
        if writer.seq.load(Ordering::SeqCst) != seq {
            return; // a newer write is queued behind this one and will carry this edit
        }
        let job = {
            let mut s = lock(&session);
            if s.closed {
                return;
            }
            WriteJob {
                ws: s.ws.clone(),
                loc: s.loc.clone(),
                svg: s.editor.to_svg(),
                model: s.editor.to_model_json().unwrap_or_default(),
                project_id: s.project_id,
                stale_sidecar: std::mem::take(&mut s.stale_sidecar),
                adopted: s.adopted.take(),
                on_disk: s.on_disk.clone(),
            }
        };
        let rel = job.loc.rel.clone();
        match tokio::task::spawn_blocking(move || job.run()).await {
            Ok(Ok(Outcome::Written(hash))) => lock(&session).on_disk = hash,
            Ok(Ok(Outcome::External)) => {
                reload_from_disk(
                    &session,
                    format!(
                        "{rel} was changed outside nib, so it reloaded from the file; the version \
                         nib was about to save is in .nib/trash"
                    ),
                )
                .await;
            }
            Ok(Ok(Outcome::Gone)) => mark_gone(&session),
            Ok(Err(e)) => {
                tracing::error!(file = %rel, error = %e, "write failed");
                lock(&session).send(SyncMsg {
                    notice: Some(format!("couldn't save {rel}: {e}")),
                    ..SyncMsg::default()
                });
            }
            Err(e) => tracing::error!(file = %rel, error = %e, "writer panicked"),
        }
    });
}

/// Replace the session's document with what's on disk, and tell every client. The caller holds
/// the writer's I/O lock (or is the writer).
async fn reload_from_disk(session: &Arc<Mutex<FileSession>>, notice: String) {
    let (ws, loc) = {
        let s = lock(session);
        (s.ws.clone(), s.loc.clone())
    };
    let loaded = tokio::task::spawn_blocking(move || ws.load(&loc)).await;
    let mut s = lock(session);
    match loaded {
        Ok(Ok(l)) => {
            s.editor = l.editor;
            s.stale_sidecar = l.stale_sidecar;
            s.adopted = l.adopted;
            s.project_id = l.project_id.or(s.project_id);
            s.on_disk = l.svg_hash;
            s.generation = next_generation();
            s.send(SyncMsg {
                reload: true,
                notice: Some(notice),
                ..SyncMsg::default()
            });
        }
        // Unparseable from outside (a half-written file, a merge conflict): keep what's in memory
        // and say so, rather than dropping the document.
        Ok(Err(e)) => s.send(SyncMsg {
            notice: Some(format!(
                "{} changed outside nib, but nib can't read it ({e}); editing paused on the \
                 version you see",
                s.loc.rel
            )),
            ..SyncMsg::default()
        }),
        Err(e) => tracing::error!(error = %e, "reload panicked"),
    }
}

fn mark_gone(session: &Arc<Mutex<FileSession>>) {
    let mut s = lock(session);
    s.closed = true;
    s.send(SyncMsg {
        gone: true,
        ..SyncMsg::default()
    });
}

/// A file changed on disk (the local watcher saw it). Ignored when it's a write nib made; reloads
/// the session when it isn't; detaches everyone when the file is gone.
pub async fn external_change(sessions: &Sessions, abs: &Path) {
    let Some(sess) = lock(sessions).get(abs).cloned() else {
        return;
    };
    let writer = lock(&sess).writer.clone();
    let _io = writer.io.lock().await;
    let (on_disk, rel) = {
        let s = lock(&sess);
        if s.closed {
            return;
        }
        (s.on_disk.clone(), s.loc.rel.clone())
    };
    match std::fs::read(abs) {
        Ok(bytes) if store::hash(&bytes) == on_disk => {}
        Ok(_) => {
            reload_from_disk(
                &sess,
                format!("{rel} was changed outside nib; showing the new version"),
            )
            .await;
        }
        Err(_) => {
            mark_gone(&sess);
            lock(sessions).remove(abs);
        }
    }
}

/// Why a replacement didn't land.
pub enum ReplaceError {
    /// The caller's generation is stale; carries the current one.
    Stale(String),
    Markup(String),
    Store(StoreError),
}

/// Replace a file's whole document with `source` (an import, MCP `write_file`). `expected` is the
/// generation the caller believes it is replacing (`None` forces). The outgoing version is kept in
/// the trash: a replacement resets undo, so the trash is the only way back. Returns the new
/// generation.
pub async fn replace(
    sessions: &Sessions,
    ws: &Arc<Workspace>,
    rel: &str,
    source: &str,
    expected: Option<&str>,
) -> Result<String, ReplaceError> {
    let sess = open(sessions, ws, rel).await.map_err(ReplaceError::Store)?;
    let (generation, outgoing) = {
        let mut s = lock(&sess);
        if let Some(g) = expected
            && g != s.generation
        {
            return Err(ReplaceError::Stale(s.generation.clone()));
        }
        let outgoing = s.editor.to_svg();
        s.editor.load_source(source).map_err(ReplaceError::Markup)?;
        s.generation = next_generation();
        s.last_touched = Instant::now();
        s.send(SyncMsg {
            reload: true,
            ..SyncMsg::default()
        });
        (s.generation.clone(), outgoing)
    };
    let (ws2, rel2) = (ws.clone(), rel.to_string());
    let _ =
        tokio::task::spawn_blocking(move || ws2.keep_in_trash(&rel2, outgoing.as_bytes())).await;
    schedule_write(&sess);
    Ok(generation)
}

/// Create a file holding `source` (blank when `None`). Written as given — the first edit through
/// nib re-emits it canonically.
pub async fn create(
    ws: &Arc<Workspace>,
    rel: &str,
    source: Option<&str>,
) -> Result<Located, ReplaceError> {
    let svg = source.unwrap_or(BLANK_SVG).to_string();
    Editor::new()
        .load_source(&svg)
        .map_err(ReplaceError::Markup)?;
    let ws = ws.clone();
    let rel = rel.to_string();
    tokio::task::spawn_blocking(move || {
        let loc = ws.locate_new(&rel)?;
        ws.write_atomic(&loc.abs, svg.as_bytes())?;
        Ok(loc)
    })
    .await
    .map_err(|e| ReplaceError::Store(blocking_err(e)))?
    .map_err(ReplaceError::Store)
}

pub const BLANK_SVG: &str =
    "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\">\n</svg>\n";

/// Move a file (and its sidecar). An open session follows it: its pending write is let finish at
/// the old path first, and its clients are told the new one.
pub async fn rename(
    sessions: &Sessions,
    ws: &Arc<Workspace>,
    from: &str,
    to: &str,
) -> Result<Located, StoreError> {
    let src = ws.locate(from)?;
    let dst = ws.locate_new(to)?;
    let live = lock(sessions).get(&src.abs).cloned();
    let Some(sess) = live else {
        ws.rename(&src, &dst)?;
        return Ok(dst);
    };
    let writer = lock(&sess).writer.clone();
    let _io = writer.io.lock().await;
    // The registry stays locked across the move so no `open` sees the file at neither path.
    let mut map = lock(sessions);
    ws.rename(&src, &dst)?;
    map.remove(&src.abs);
    map.insert(dst.abs.clone(), sess.clone());
    let mut s = lock(&sess);
    s.loc = dst.clone();
    s.send(SyncMsg {
        moved: Some(dst.rel.clone()),
        ..SyncMsg::default()
    });
    Ok(dst)
}

/// Delete a file: it and its sidecar move to `.nib/trash`. An open session is closed and its
/// clients detach.
pub async fn delete(sessions: &Sessions, ws: &Arc<Workspace>, rel: &str) -> Result<(), StoreError> {
    let loc = ws.locate(rel)?;
    let live = lock(sessions).get(&loc.abs).cloned();
    let Some(sess) = live else {
        return ws.trash(&loc).map_err(StoreError::Io);
    };
    let writer = lock(&sess).writer.clone();
    let _io = writer.io.lock().await;
    let mut map = lock(sessions);
    ws.trash(&loc)?;
    map.remove(&loc.abs);
    mark_gone(&sess);
    Ok(())
}

/// How long a file with no live subscribers stays resident before being dropped.
const IDLE_EVICT: Duration = Duration::from_secs(15 * 60);
const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// Periodically drop idle sessions: no WebSocket attached, untouched for a while, and nothing else
/// holding the session (a pending writer holds a clone, so a session is never dropped with a write
/// still to land).
pub fn spawn_evictor(sessions: Sessions) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP_EVERY);
        loop {
            tick.tick().await;
            lock(&sessions).retain(|_, sess| {
                if Arc::strong_count(sess) > 1 {
                    return true;
                }
                let s = lock(sess);
                !(s.tx.receiver_count() == 0 && s.last_touched.elapsed() > IDLE_EVICT)
            });
        }
    });
}

/// Step the document's undo history, then tell every client to reload.
///
/// Undo cannot be broadcast as an op. Peers replay ops against their own copy, and "undo" is a
/// statement about *this* document's history rather than a change anyone else can replay — so the
/// sync message carries `reload` and clients re-read the model, the same door a wholesale document
/// replacement goes through. Note the history is the DOCUMENT's, shared with whoever else is
/// editing: this can take back their step, not only the caller's.
pub fn step_history(
    session: &Arc<Mutex<FileSession>>,
    steps: usize,
    undo: bool,
    origin: &str,
) -> Result<usize, String> {
    let done = {
        let mut s = lock(session);
        let mut done = 0usize;
        for _ in 0..steps.clamp(1, 100) {
            let stepped = if undo {
                s.editor.undo()
            } else {
                s.editor.redo()
            };
            if !stepped {
                break; // ran out of history — report how far it got
            }
            done += 1;
        }
        if done == 0 {
            return Ok(0);
        }
        s.last_touched = Instant::now();
        s.send(SyncMsg {
            client_id: origin.to_string(),
            reload: true,
            ..SyncMsg::default()
        });
        done
    };
    schedule_write(session);
    Ok(done)
}

/// Apply a batch of JSON ops to a file's session: mutate the editor (one undo step), broadcast the
/// ops to the other subscribers, and schedule the write. Returns how many ops applied.
pub fn apply_ops(
    session: &Arc<Mutex<FileSession>>,
    ops: Vec<serde_json::Value>,
    origin: &str,
) -> Result<usize, String> {
    apply_ops_with(session, origin, |_| ops)
}

/// [`apply_ops`], with the batch built under the session's lock — for ops that address what the
/// document holds at that instant (the index the next added path will take), which a peer's edit
/// landing in between would otherwise change.
pub fn apply_ops_with(
    session: &Arc<Mutex<FileSession>>,
    origin: &str,
    build: impl FnOnce(&Editor) -> Vec<serde_json::Value>,
) -> Result<usize, String> {
    let applied = {
        let mut s = lock(session);
        if s.closed {
            return Err(format!("{} was deleted", s.loc.rel));
        }
        let mut ops = build(&s.editor);
        // A create-op mints a new node's identity; stamp a uid if the caller didn't (the LLM's raw
        // apply_op, an MCP wrapper), so the applied + broadcast op carries it and every client
        // agrees.
        for op in ops.iter_mut() {
            ensure_create_uid(op);
        }
        let parsed: Vec<Op> = ops
            .iter()
            .map(|v| serde_json::from_value(v.clone()).map_err(|e| format!("invalid op: {e}")))
            .collect::<Result<_, _>>()?;
        let mut applied = 0usize;
        for op in &parsed {
            if s.editor.apply(op) {
                applied += 1;
            }
        }
        if applied == 0 {
            return Ok(0);
        }
        s.last_touched = Instant::now();
        s.editor.commit();
        s.send(SyncMsg {
            client_id: origin.to_string(),
            ops,
            ..SyncMsg::default()
        });
        applied
    };
    schedule_write(session);
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="4" height="4"/></svg>"#;

    fn temp_ws(tag: &str) -> Arc<Workspace> {
        let dir = std::env::temp_dir().join(format!("nib-sess-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Arc::new(Workspace::open(&dir).unwrap())
    }

    fn rect_op() -> serde_json::Value {
        serde_json::json!({
            "type": "addShape", "id": "r1",
            "spec": { "shape": "rect", "x0": 0, "y0": 0, "x1": 3, "y1": 3 },
            "attributes": { "fill": "#e11" }
        })
    }

    /// Wait for the session's writers to settle.
    async fn settle(sess: &Arc<Mutex<FileSession>>) {
        for _ in 0..200 {
            if Arc::strong_count(sess) <= 2 {
                let writer = lock(sess).writer.clone();
                let _io = writer.io.lock().await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("writer never settled");
    }

    #[test]
    fn a_poisoned_lock_still_opens() {
        // The failure this prevents: one panic while holding the lock used to mark the mutex
        // poisoned forever, so `lock().unwrap()` made that file permanently unopenable — for
        // every user, for the life of the process — long after the request that panicked was gone.
        let m = Arc::new(Mutex::new(7u32));
        let m2 = m.clone();
        let panicked = std::thread::spawn(move || {
            let _g = lock(&m2);
            panic!("boom while holding the lock");
        })
        .join();
        assert!(panicked.is_err(), "the thread really did panic");
        assert!(m.lock().is_err(), "...and really did poison the mutex");
        assert_eq!(*lock(&m), 7);
        *lock(&m) = 9;
        assert_eq!(*lock(&m), 9);
    }

    #[tokio::test]
    async fn an_edit_reaches_the_file_and_its_peers() {
        let ws = temp_ws("edit");
        std::fs::write(ws.root().join("a.svg"), SVG).unwrap();
        let sessions = new_sessions();
        let sess = open(&sessions, &ws, "a.svg").await.unwrap();
        let mut rx = lock(&sess).tx.subscribe();

        assert_eq!(apply_ops(&sess, vec![rect_op()], "clientA").unwrap(), 1);
        let msg = rx.recv().await.unwrap();
        assert_eq!(msg.client_id, "clientA");
        assert!(
            msg.ops[0]["uid"].as_str().is_some_and(|u| !u.is_empty()),
            "a create-op is broadcast carrying a minted uid"
        );

        settle(&sess).await;
        let on_disk = std::fs::read_to_string(ws.root().join("a.svg")).unwrap();
        assert!(on_disk.contains("#e11"), "{on_disk}");
        assert!(ws.sidecar_path("a.svg").exists());

        // A second session (after a restart) gets the same node identity back from the sidecar.
        let uid = lock(&sess).editor.doc().unwrap().paths[1].uid.clone();
        let fresh = open(&new_sessions(), &ws, "a.svg").await.unwrap();
        assert_eq!(lock(&fresh).editor.doc().unwrap().paths[1].uid, uid);
    }

    #[tokio::test]
    async fn a_change_from_outside_wins_and_ours_goes_to_the_trash() {
        let ws = temp_ws("external");
        std::fs::write(ws.root().join("a.svg"), SVG).unwrap();
        let sessions = new_sessions();
        let sess = open(&sessions, &ws, "a.svg").await.unwrap();
        let mut rx = lock(&sess).tx.subscribe();

        // Someone else writes the file, then nib tries to save an edit over it.
        let theirs = SVG.replace("width=\"4\"", "width=\"9\"");
        std::fs::write(ws.root().join("a.svg"), &theirs).unwrap();
        apply_ops(&sess, vec![rect_op()], "c").unwrap();
        settle(&sess).await;

        assert_eq!(
            std::fs::read_to_string(ws.root().join("a.svg")).unwrap(),
            theirs,
            "their file was not overwritten"
        );
        let _ops = rx.recv().await.unwrap();
        let reload = rx.recv().await.unwrap();
        assert!(reload.reload && reload.notice.is_some());
        let trashed: Vec<_> = std::fs::read_dir(ws.nib_dir().join("trash"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(trashed.len(), 1, "nib's version was kept");
    }

    /// `git restore` puts back a version nib itself wrote or read earlier. That is still someone
    /// else's change, so it shows, and the next save doesn't write over it.
    #[tokio::test]
    async fn a_restore_to_an_earlier_version_is_seen_and_kept() {
        let ws = temp_ws("restore");
        let file = ws.root().join("a.svg");
        std::fs::write(&file, SVG).unwrap();
        let sessions = new_sessions();
        let sess = open(&sessions, &ws, "a.svg").await.unwrap();
        let shapes = |s: &Arc<Mutex<FileSession>>| lock(s).editor.doc().unwrap().paths.len();
        apply_ops(&sess, vec![rect_op()], "c").unwrap();
        settle(&sess).await;
        assert_eq!(shapes(&sess), 2);

        // The watcher sees the restore: the canvas goes back to it.
        let mut rx = lock(&sess).tx.subscribe();
        std::fs::write(&file, SVG).unwrap();
        external_change(&sessions, &file).await;
        assert!(rx.recv().await.unwrap().reload);
        assert_eq!(shapes(&sess), 1);

        // A save racing the watcher: the restore stays, nib's version goes to the trash.
        apply_ops(&sess, vec![rect_op()], "c").unwrap();
        settle(&sess).await;
        std::fs::write(&file, SVG).unwrap();
        apply_ops(
            &sess,
            vec![
                serde_json::json!({"type": "setStyle", "path": 1, "key": "fill", "value": "#0f0"}),
            ],
            "c",
        )
        .unwrap();
        settle(&sess).await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), SVG);
        assert_eq!(shapes(&sess), 1);
    }

    #[tokio::test]
    async fn rename_and_delete_go_through_the_open_session() {
        let ws = temp_ws("move");
        std::fs::write(ws.root().join("a.svg"), SVG).unwrap();
        let sessions = new_sessions();
        let sess = open(&sessions, &ws, "a.svg").await.unwrap();
        let mut rx = lock(&sess).tx.subscribe();

        rename(&sessions, &ws, "a.svg", "dir/b.svg").await.unwrap();
        assert_eq!(rx.recv().await.unwrap().moved.as_deref(), Some("dir/b.svg"));
        // An edit after the move lands at the new path, not the old one.
        apply_ops(&sess, vec![rect_op()], "c").unwrap();
        let _ = rx.recv().await;
        settle(&sess).await;
        assert!(!ws.root().join("a.svg").exists());
        assert!(
            std::fs::read_to_string(ws.root().join("dir/b.svg"))
                .unwrap()
                .contains("#e11")
        );

        delete(&sessions, &ws, "dir/b.svg").await.unwrap();
        assert!(rx.recv().await.unwrap().gone);
        assert!(apply_ops(&sess, vec![rect_op()], "c").is_err());
        assert!(lock(&sessions).is_empty());
    }

    #[tokio::test]
    async fn a_stale_replacement_is_refused() {
        let ws = temp_ws("replace");
        std::fs::write(ws.root().join("a.svg"), SVG).unwrap();
        let sessions = new_sessions();
        let seen = lock(&open(&sessions, &ws, "a.svg").await.unwrap())
            .generation
            .clone();
        let circle = r#"<svg xmlns="http://www.w3.org/2000/svg"><circle r="3"/></svg>"#;
        let next = replace(&sessions, &ws, "a.svg", circle, Some(&seen))
            .await
            .ok()
            .unwrap();
        assert_ne!(next, seen);
        assert!(matches!(
            replace(&sessions, &ws, "a.svg", SVG, Some(&seen)).await,
            Err(ReplaceError::Stale(g)) if g == next
        ));
        assert!(matches!(
            replace(&sessions, &ws, "a.svg", "<nope", None).await,
            Err(ReplaceError::Markup(_))
        ));
    }
}
