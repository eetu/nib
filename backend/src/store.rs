//! The workspace: a folder of SVG files, each one document.
//!
//! A document is its SVG file **plus a sidecar** at `.nib/models/<path>.json` holding the native
//! model — node uids, live booleans, backdrop, box angles, locks — which SVG has no way to carry.
//! The sidecar records the hash of the SVG it was written beside, and that hash decides which wins
//! on open: equal, the model loads; different (a hand edit, a formatter, a `git checkout`), **the
//! SVG wins** and the stale sidecar is set aside in `.nib/trash/` rather than erased.
//!
//! Paths are the identity, so the path rules here are the security boundary. Everything that
//! names a file — REST, WebSocket, MCP — goes through [`Workspace::locate`] or
//! [`Workspace::locate_new`].

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use nib_core::Editor;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db::User;
use crate::session::lock;

/// Bumped when the sidecar's own shape changes (the model inside carries its own version).
pub const SIDECAR_SCHEMA: u32 = 1;

/// What nib keeps beside a workspace's files.
const NIB_DIR: &str = ".nib";

/// `.nib/.gitignore`: everything in `.nib/` is this machine's.
const GITIGNORE: &str = "# nib's model of each file is rebuilt from its SVG when missing, and holds only while\n\
                         # the SVG is unchanged, so it stays out of git. Remove models/ to commit it anyway.\n\
                         models/\ntrash/\ntmp/\nlock\n";

/// The `.gitignore` nib wrote before 0.2.1, which left the models in git.
const OLD_GITIGNORE: &str = "trash/\ntmp/\nlock\n";

/// Folders a listing never descends into: dependencies and VCS internals hold thousands of SVGs
/// nobody means to edit here.
const SKIP_DIRS: [&str; 2] = ["node_modules", "target"];

/// How many files a listing returns at most.
const LIST_CAP: usize = 5000;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    BadPath(String),
    #[error("no such file: {0}")]
    NotFound(String),
    #[error("{0} already exists")]
    Exists(String),
    #[error(
        "{0} was last saved by a newer nib (its model is schema {1}, this nib reads up to {2}) — \
         upgrade nib to open it; opening it here would erase what the newer version stored"
    )]
    NewerSchema(String, u32, u32),
    #[error("{0} is not an SVG nib can open: {1}")]
    Markup(String, String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A file in a listing.
#[derive(Clone, Debug, Serialize)]
pub struct FileMeta {
    /// Workspace-relative, forward slashes — the file's identity.
    pub path: String,
    /// The file name without `.svg`, for display.
    pub name: String,
    /// Last modified, RFC 3339 UTC.
    pub modified: String,
}

/// A resolved file: the path as named, and where it is on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    pub rel: String,
    pub abs: PathBuf,
}

/// The sidecar beside a file.
#[derive(Serialize, Deserialize)]
pub struct Sidecar {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    /// SHA-256 (hex) of the SVG this model was written beside.
    #[serde(rename = "svgHash")]
    pub svg_hash: String,
    /// The SQLite project this file was exported from (the one-time move off projects), so a
    /// re-run of the export recognises what it already wrote.
    #[serde(rename = "projectId", default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<i64>,
    pub model: serde_json::Value,
}

/// A document read from disk.
pub struct Loaded {
    pub editor: Editor,
    /// Hash of the SVG on disk when it was read.
    pub svg_hash: String,
    /// The sidecar beside the file didn't match it and was not used; the first write moves it to
    /// the trash (a read changes nothing on disk).
    pub stale_sidecar: bool,
    /// A sidecar found under another path (the file was moved outside nib) whose hash matched;
    /// the first write retires it.
    pub adopted: Option<PathBuf>,
    pub project_id: Option<i64>,
    /// Something the human should be told about how it opened.
    pub notice: Option<String>,
}

/// A file's name for display: its last segment without `.svg`.
pub fn display_name(rel: &str) -> String {
    let leaf = rel.rsplit('/').next().unwrap_or(rel);
    leaf.get(..leaf.len().saturating_sub(4))
        .filter(|_| leaf.to_ascii_lowercase().ends_with(".svg"))
        .unwrap_or(leaf)
        .to_string()
}

pub fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn utc(t: SystemTime) -> String {
    time::OffsetDateTime::from(t)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// Check a workspace-relative path and split it into segments. Syntax only — [`Workspace`]
/// checks it against the disk.
pub fn segments(rel: &str) -> Result<Vec<&str>, StoreError> {
    let bad = |why: &str| StoreError::BadPath(format!("{rel:?}: {why}"));
    if rel.is_empty() {
        return Err(StoreError::BadPath("a file path is required".into()));
    }
    if rel.len() > 1024 {
        return Err(bad("too long"));
    }
    if rel.starts_with('/') || rel.contains('\\') || rel.contains('\0') {
        return Err(bad(
            "use a path relative to the workspace, with forward slashes",
        ));
    }
    let segs: Vec<&str> = rel.split('/').collect();
    for s in &segs {
        if s.is_empty() || *s == "." || *s == ".." {
            return Err(bad("empty, '.' and '..' segments aren't allowed"));
        }
        if s.starts_with('.') {
            return Err(bad("names starting with '.' are reserved"));
        }
        if s.len() > 255 || s.contains(':') || s.chars().any(char::is_control) {
            return Err(bad("not a valid file name"));
        }
    }
    let leaf = segs[segs.len() - 1];
    if leaf.len() <= 4 || !leaf[leaf.len() - 4..].eq_ignore_ascii_case(".svg") {
        return Err(bad("only .svg files"));
    }
    Ok(segs)
}

/// The entry in `dir` named exactly `name`, or the one it was probably meant to be.
enum Entry {
    Exact,
    Near(String),
    Missing,
}

fn entry(dir: &Path, name: &str) -> io::Result<Entry> {
    let mut near = None;
    for e in fs::read_dir(dir)? {
        let e = e?;
        let n = e.file_name();
        if n == name {
            return Ok(Entry::Exact);
        }
        if let Some(n) = n.to_str()
            && n.to_lowercase() == name.to_lowercase()
        {
            near = Some(n.to_string());
        }
    }
    Ok(near.map_or(Entry::Missing, Entry::Near))
}

pub struct Workspace {
    root: PathBuf,
}

impl Workspace {
    /// Open (creating if needed) the workspace at `root`.
    pub fn open(root: &Path) -> io::Result<Workspace> {
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        for sub in ["models", "trash", "tmp"] {
            fs::create_dir_all(root.join(NIB_DIR).join(sub))?;
        }
        // A sidecar only holds while its SVG is byte-identical, and a merge or a formatter run
        // changes the SVG, so committing it buys little and every save rewrites it: out of git
        // by default. A file still holding the earlier default (which left the sidecars in) is
        // upgraded; one somebody edited is theirs.
        let ignore = root.join(NIB_DIR).join(".gitignore");
        let current = fs::read_to_string(&ignore).ok();
        if current.is_none() || current.as_deref() == Some(OLD_GITIGNORE) {
            fs::write(ignore, GITIGNORE)?;
        }
        Ok(Workspace { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn nib_dir(&self) -> PathBuf {
        self.root.join(NIB_DIR)
    }

    /// Walk `segs` from the root, each segment matching a directory entry byte-for-byte and none a
    /// symlink. `allow_missing_from`: segments from this index on may not exist yet (a new file's
    /// folders). A case or normalization mismatch is an error naming the entry that does exist:
    /// on a case-insensitive disk `Logo.svg` would open `logo.svg` under a second identity, and two
    /// sessions writing one file is how edits get lost.
    fn walk(&self, rel: &str, segs: &[&str], allow_missing: bool) -> Result<PathBuf, StoreError> {
        let mut dir = self.root.clone();
        let mut missing = false;
        // The path as it's spelled on disk, once a segment turns out to be a near miss.
        let mut fixed: Vec<String> = segs.iter().map(|s| s.to_string()).collect();
        let mut near = false;
        for (i, seg) in segs.iter().enumerate() {
            let last = i + 1 == segs.len();
            let mut name = seg.to_string();
            if !missing {
                match entry(&dir, seg) {
                    Ok(Entry::Exact) => {}
                    Ok(Entry::Near(actual)) => {
                        near = true;
                        fixed[i] = actual.clone();
                        name = actual;
                    }
                    Ok(Entry::Missing) | Err(_) if allow_missing && !near => missing = true,
                    Ok(Entry::Missing) | Err(_) => {
                        return Err(StoreError::NotFound(rel.to_string()));
                    }
                }
                if !missing {
                    let m = fs::symlink_metadata(dir.join(&name))?;
                    if m.file_type().is_symlink() {
                        return Err(StoreError::BadPath(format!(
                            "{rel}: symlinks aren't followed — nib only opens what's inside its folder"
                        )));
                    }
                    if last && !m.is_file() || !last && !m.is_dir() {
                        return Err(StoreError::NotFound(rel.to_string()));
                    }
                }
            }
            dir = dir.join(name);
        }
        if near {
            return Err(StoreError::BadPath(format!(
                "no {rel} — did you mean {}?",
                fixed.join("/")
            )));
        }
        Ok(dir)
    }

    /// An existing file.
    pub fn locate(&self, rel: &str) -> Result<Located, StoreError> {
        let segs = segments(rel)?;
        let abs = self.walk(rel, &segs, false)?;
        Ok(Located {
            rel: rel.to_string(),
            abs,
        })
    }

    /// Where a new file would go; refused if it (or a case-variant of it) exists.
    pub fn locate_new(&self, rel: &str) -> Result<Located, StoreError> {
        let segs = segments(rel)?;
        let abs = self.walk(rel, &segs, true)?;
        if abs.exists() {
            return Err(StoreError::Exists(rel.to_string()));
        }
        Ok(Located {
            rel: rel.to_string(),
            abs,
        })
    }

    /// Every `.svg` under the root, sorted by path.
    pub fn list(&self) -> Vec<FileMeta> {
        let mut out = Vec::new();
        self.list_in(&self.root, "", &mut out);
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    fn list_in(&self, dir: &Path, prefix: &str, out: &mut Vec<FileMeta>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            if out.len() >= LIST_CAP {
                return;
            }
            let Some(name) = e.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            let rel = format!("{prefix}{name}");
            if ft.is_dir() {
                self.list_in(&e.path(), &format!("{rel}/"), out);
            } else if ft.is_file() && segments(&rel).is_ok() {
                let modified = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .map(utc)
                    .unwrap_or_default();
                out.push(FileMeta {
                    name: display_name(&name),
                    path: rel,
                    modified,
                });
            }
        }
    }

    pub fn sidecar_path(&self, rel: &str) -> PathBuf {
        self.nib_dir().join("models").join(format!("{rel}.json"))
    }

    /// Write `bytes` to `target` atomically: a temp file in `.nib/tmp/` (so a dev server's glob
    /// imports never see half a file), fsync'd, then renamed over the target.
    pub fn write_atomic(&self, target: &Path, bytes: &[u8]) -> io::Result<()> {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = self
            .nib_dir()
            .join("tmp")
            .join(format!("{}.tmp", crate::config::random_hex(8)));
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, target).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }

    /// Write a document: the SVG first, then its sidecar. A crash between the two leaves a hash
    /// mismatch, and the SVG winning then keeps the edit; the other order would lose it.
    pub fn write_document(
        &self,
        loc: &Located,
        svg: &str,
        model: &str,
        project_id: Option<i64>,
    ) -> io::Result<String> {
        let svg_hash = hash(svg.as_bytes());
        self.write_atomic(&loc.abs, svg.as_bytes())?;
        let model: serde_json::Value = serde_json::from_str(model).unwrap_or_default();
        let sidecar = Sidecar {
            schema_version: SIDECAR_SCHEMA,
            svg_hash: svg_hash.clone(),
            project_id,
            model,
        };
        let json = serde_json::to_vec_pretty(&sidecar).map_err(io::Error::other)?;
        self.write_atomic(&self.sidecar_path(&loc.rel), &json)?;
        Ok(svg_hash)
    }

    /// Move a file into the trash.
    fn trash_one(&self, from: &Path, rel: &str, suffix: &str) -> io::Result<PathBuf> {
        let to = self.trash_name(rel, suffix);
        fs::rename(from, &to)?;
        Ok(to)
    }

    /// Keep `bytes` in the trash as a version of `rel` that something replaced.
    pub fn keep_in_trash(&self, rel: &str, bytes: &[u8]) -> io::Result<()> {
        fs::write(self.trash_name(rel, ""), bytes)
    }

    /// Move a sidecar that belonged to `rel` (wherever it sits) into the trash.
    pub fn retire(&self, sidecar: &Path, rel: &str) -> io::Result<()> {
        if sidecar.exists() {
            self.trash_one(sidecar, rel, ".json")?;
        }
        Ok(())
    }

    /// A fresh name in the trash, keeping the file's path readable in it.
    fn trash_name(&self, rel: &str, suffix: &str) -> PathBuf {
        let t = time::OffsetDateTime::now_utc();
        let stamp = format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second()
        );
        self.nib_dir().join("trash").join(format!(
            "{stamp}-{}-{}{suffix}",
            crate::config::random_hex(2),
            rel.replace('/', "__")
        ))
    }

    /// Set a stale sidecar aside, so what only it held (live booleans, backdrop, locks) can still
    /// be recovered by hand.
    pub fn retire_sidecar(&self, rel: &str) -> io::Result<()> {
        self.retire(&self.sidecar_path(rel), rel)
    }

    /// Delete a file: it and its sidecar move to the trash.
    pub fn trash(&self, loc: &Located) -> io::Result<()> {
        self.trash_one(&loc.abs, &loc.rel, "")?;
        self.retire_sidecar(&loc.rel)?;
        self.prune_empty(&loc.rel);
        Ok(())
    }

    /// Move a file and its sidecar.
    pub fn rename(&self, from: &Located, to: &Located) -> io::Result<()> {
        if let Some(parent) = to.abs.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&from.abs, &to.abs)?;
        let side = self.sidecar_path(&from.rel);
        if side.exists() {
            let dest = self.sidecar_path(&to.rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(side, dest)?;
        }
        self.prune_empty(&from.rel);
        Ok(())
    }

    /// Remove the folders `rel` sat in, and their sidecar twins, while they're empty — so moving
    /// the last file out of a folder doesn't leave the folder behind.
    fn prune_empty(&self, rel: &str) {
        let models = self.nib_dir().join("models");
        for base in [&self.root, &models] {
            let mut dir = base.join(rel);
            while dir.pop() && dir != *base && dir.starts_with(base) {
                if fs::remove_dir(&dir).is_err() {
                    break; // not empty (or not ours to remove)
                }
            }
        }
    }

    /// Empty the trash of anything older than `age`.
    pub fn prune_trash(&self, age: Duration) {
        let Ok(rd) = fs::read_dir(self.nib_dir().join("trash")) else {
            return;
        };
        for e in rd.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|d| d > age);
            if old {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    /// Read a sidecar, if there is one that parses. `Err` only for one from a newer nib.
    fn read_sidecar(&self, path: &Path, rel: &str) -> Result<Option<Sidecar>, StoreError> {
        let Ok(bytes) = fs::read(path) else {
            return Ok(None);
        };
        let Ok(side) = serde_json::from_slice::<Sidecar>(&bytes) else {
            return Ok(None); // a merge conflict, a truncated write: as good as none
        };
        let model_schema = side
            .model
            .get("schemaVersion")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        if side.schema_version > SIDECAR_SCHEMA || model_schema > nib_core::SCHEMA_VERSION {
            return Err(StoreError::NewerSchema(
                rel.to_string(),
                side.schema_version.max(model_schema),
                nib_core::SCHEMA_VERSION,
            ));
        }
        Ok(Some(side))
    }

    /// Every sidecar under `.nib/models/`, with the file path it belongs to.
    fn sidecars(&self) -> Vec<(PathBuf, String)> {
        let models = self.nib_dir().join("models");
        let mut out = Vec::new();
        let mut stack = vec![models.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Some(rel) = p
                    .strip_prefix(&models)
                    .ok()
                    .and_then(|r| r.to_str())
                    .and_then(|r| r.strip_suffix(".json"))
                {
                    let rel = rel.replace(std::path::MAIN_SEPARATOR, "/");
                    out.push((p, rel));
                }
            }
        }
        out
    }

    /// The file exported from SQLite project `id`, if it was.
    pub fn find_project(&self, id: i64) -> Option<String> {
        self.sidecars().into_iter().find_map(|(p, rel)| {
            let side = self.read_sidecar(&p, &rel).ok()??;
            (side.project_id == Some(id) && self.root.join(&rel).exists()).then_some(rel)
        })
    }

    /// A sidecar under `.nib/models/` whose file is gone and whose hash is `svg_hash` — what a
    /// `git mv` or a Finder rename leaves behind.
    fn find_orphan(&self, svg_hash: &str) -> Option<(PathBuf, Sidecar)> {
        self.sidecars().into_iter().find_map(|(p, rel)| {
            if self.root.join(&rel).exists() {
                return None;
            }
            let side = self.read_sidecar(&p, &rel).ok()??;
            (side.svg_hash == svg_hash).then_some((p, side))
        })
    }

    /// Read a document. Changes nothing on disk: a stale or adopted sidecar is dealt with by the
    /// first write.
    pub fn load(&self, loc: &Located) -> Result<Loaded, StoreError> {
        let bytes = fs::read(&loc.abs)?;
        let svg = String::from_utf8(bytes)
            .map_err(|_| StoreError::Markup(loc.rel.clone(), "not UTF-8 text".into()))?;
        let svg_hash = hash(svg.as_bytes());
        let side_path = self.sidecar_path(&loc.rel);
        let side = self.read_sidecar(&side_path, &loc.rel)?;
        let had_sidecar = side_path.exists();

        let mut editor = Editor::new();
        if let Some(side) = side.as_ref().filter(|s| s.svg_hash == svg_hash)
            && editor.load_model_json(&side.model.to_string()).is_ok()
        {
            return Ok(Loaded {
                editor,
                svg_hash,
                stale_sidecar: false,
                adopted: None,
                project_id: side.project_id,
                notice: None,
            });
        }
        if !had_sidecar
            && let Some((orphan, side)) = self.find_orphan(&svg_hash)
            && editor.load_model_json(&side.model.to_string()).is_ok()
        {
            return Ok(Loaded {
                editor,
                svg_hash,
                stale_sidecar: false,
                adopted: Some(orphan),
                project_id: side.project_id,
                notice: None,
            });
        }
        editor
            .load_source(&svg)
            .map_err(|e| StoreError::Markup(loc.rel.clone(), e))?;
        Ok(Loaded {
            editor,
            svg_hash,
            stale_sidecar: had_sidecar,
            adopted: None,
            project_id: None,
            notice: had_sidecar.then(|| {
                format!(
                    "{} changed outside nib, so it opened from the file; what only nib keeps \
                     (live booleans, backdrop, locks) was set aside in .nib/trash",
                    loc.rel
                )
            }),
        })
    }
}

/// How long deleted and replaced files stay in a workspace's trash.
const TRASH_KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Where each caller's files are.
pub enum Files {
    /// `nib serve <dir>`: the one folder is the workspace.
    Local(Arc<Workspace>),
    /// The deployed server: each user's files live in their own folder under `root/users/`.
    PerUser {
        root: PathBuf,
        open: Mutex<HashMap<String, Arc<Workspace>>>,
    },
}

/// A user's folder name: a digest of their OIDC subject, so the subject itself (an email address,
/// at some issuers) never appears on disk, and a rename at the issuer keeps the same folder.
pub fn user_dir(user: &User) -> String {
    let key = user
        .sub
        .clone()
        .unwrap_or_else(|| format!("id:{}", user.id));
    hash(key.as_bytes())[..16].to_string()
}

impl Files {
    pub fn local(root: &Path) -> io::Result<Files> {
        let ws = Workspace::open(root)?;
        ws.prune_trash(TRASH_KEEP);
        Ok(Files::Local(Arc::new(ws)))
    }

    pub fn per_user(root: &Path) -> Files {
        Files::PerUser {
            root: root.to_path_buf(),
            open: Mutex::default(),
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Files::Local(_))
    }

    pub fn for_user(&self, user: &User) -> io::Result<Arc<Workspace>> {
        match self {
            Files::Local(ws) => Ok(ws.clone()),
            Files::PerUser { root, open } => {
                let dir = user_dir(user);
                if let Some(ws) = lock(open).get(&dir) {
                    return Ok(ws.clone());
                }
                let ws = Workspace::open(&root.join("users").join(&dir))?;
                ws.prune_trash(TRASH_KEEP);
                let ws = Arc::new(ws);
                lock(open).insert(dir, ws.clone());
                Ok(ws)
            }
        }
    }

    /// Where files live, in words an ack can carry: the folder for a local server, which is the
    /// caller's own; nothing a deployed server's caller could use.
    pub fn describe(&self, ws: &Workspace) -> String {
        match self {
            Files::Local(_) => ws.root().display().to_string(),
            Files::PerUser { .. } => "your nib files".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="4" height="4"/></svg>"#;

    fn temp_ws(tag: &str) -> Workspace {
        let dir = std::env::temp_dir().join(format!("nib-ws-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Workspace::open(&dir).unwrap()
    }

    #[test]
    fn models_stay_out_of_git_unless_the_ignore_file_was_edited() {
        let ws = temp_ws("ignore");
        let ignore = ws.root().join(NIB_DIR).join(".gitignore");
        let read = || fs::read_to_string(&ignore).unwrap();
        assert_eq!(read(), GITIGNORE);

        // The earlier default, untouched: upgraded.
        fs::write(&ignore, OLD_GITIGNORE).unwrap();
        Workspace::open(ws.root()).unwrap();
        assert_eq!(read(), GITIGNORE);

        // Edited by someone: left alone.
        fs::write(&ignore, "trash/\ntmp/\nlock\nexports/\n").unwrap();
        Workspace::open(ws.root()).unwrap();
        assert_eq!(read(), "trash/\ntmp/\nlock\nexports/\n");
    }

    #[test]
    fn paths_stay_inside_and_name_svg_files() {
        for bad in [
            "",
            "/etc/x.svg",
            "../x.svg",
            "a/../x.svg",
            "a//x.svg",
            "./x.svg",
            ".nib/models/x.svg",
            "a\\x.svg",
            "x.png",
            ".svg",
            "c:x.svg",
        ] {
            assert!(segments(bad).is_err(), "{bad:?} was accepted");
        }
        assert_eq!(segments("logos/a b.SVG").unwrap(), ["logos", "a b.SVG"]);
    }

    #[test]
    fn a_path_must_match_its_entry_exactly() {
        let ws = temp_ws("case");
        fs::create_dir_all(ws.root().join("Logos")).unwrap();
        fs::write(ws.root().join("Logos/umpio.svg"), SVG).unwrap();
        assert!(ws.locate("Logos/umpio.svg").is_ok());
        let err = ws.locate("logos/Umpio.svg").unwrap_err().to_string();
        assert!(err.contains("did you mean Logos/umpio.svg"), "{err}");
        // A new file can't shadow an existing one by case either.
        assert!(ws.locate_new("Logos/UMPIO.svg").is_err());
        assert!(ws.locate_new("Logos/other.svg").is_ok());
        assert!(ws.locate_new("new/dir/x.svg").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_followed() {
        let ws = temp_ws("link");
        let outside = std::env::temp_dir().join(format!("nib-outside-{}", std::process::id()));
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.svg"), SVG).unwrap();
        std::os::unix::fs::symlink(&outside, ws.root().join("out")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.svg"), ws.root().join("leaf.svg")).unwrap();
        assert!(ws.locate("out/secret.svg").is_err());
        assert!(ws.locate("leaf.svg").is_err());
        assert!(ws.list().is_empty(), "a listing skips them too");
    }

    #[test]
    fn the_model_survives_until_the_file_changes_under_it() {
        let ws = temp_ws("side");
        fs::write(ws.root().join("a.svg"), SVG).unwrap();
        let loc = ws.locate("a.svg").unwrap();

        // Never opened by nib: the file is the document, and reading it writes nothing.
        let first = ws.load(&loc).unwrap();
        assert!(!first.stale_sidecar && first.notice.is_none());
        assert!(!ws.sidecar_path("a.svg").exists());

        // Edited and written: the model (and its uids) come back on the next open.
        let mut ed = first.editor;
        ed.apply(&nib_core::ops::Op::SetBackdrop {
            color: Some("#14161a".into()),
        });
        let uid = ed.doc().unwrap().paths[0].uid.clone();
        ws.write_document(&loc, &ed.to_svg(), &ed.to_model_json().unwrap(), None)
            .unwrap();
        let again = ws.load(&loc).unwrap();
        assert_eq!(again.editor.doc().unwrap().paths[0].uid, uid);
        assert_eq!(
            again.editor.doc().unwrap().backdrop.as_deref(),
            Some("#14161a")
        );

        // Changed outside nib: the SVG wins, and the sidecar is marked for the trash, not erased.
        fs::write(ws.root().join("a.svg"), SVG.replace("4", "5")).unwrap();
        let after = ws.load(&loc).unwrap();
        assert!(after.stale_sidecar);
        assert!(after.notice.unwrap().contains("changed outside nib"));
        assert_eq!(after.editor.doc().unwrap().backdrop, None);
        assert!(ws.sidecar_path("a.svg").exists(), "a read changed nothing");
    }

    #[test]
    fn a_moved_file_finds_its_sidecar() {
        let ws = temp_ws("orphan");
        fs::write(ws.root().join("a.svg"), SVG).unwrap();
        let loc = ws.locate("a.svg").unwrap();
        let ed = ws.load(&loc).unwrap().editor;
        let uid = ed.doc().unwrap().paths[0].uid.clone();
        let svg = ed.to_svg();
        ws.write_document(&loc, &svg, &ed.to_model_json().unwrap(), None)
            .unwrap();
        // `git mv a.svg b.svg`: the file moves, its sidecar doesn't.
        fs::rename(ws.root().join("a.svg"), ws.root().join("b.svg")).unwrap();
        let moved = ws.load(&ws.locate("b.svg").unwrap()).unwrap();
        assert_eq!(moved.editor.doc().unwrap().paths[0].uid, uid);
        assert!(moved.adopted.is_some());
    }

    #[test]
    fn a_sidecar_from_a_newer_nib_is_not_overwritten() {
        let ws = temp_ws("newer");
        fs::write(ws.root().join("a.svg"), SVG).unwrap();
        let side = ws.sidecar_path("a.svg");
        fs::create_dir_all(side.parent().unwrap()).unwrap();
        fs::write(
            &side,
            r#"{"schemaVersion":99,"svgHash":"x","model":{"schemaVersion":1}}"#,
        )
        .unwrap();
        let err = ws.load(&ws.locate("a.svg").unwrap()).err().unwrap();
        assert!(matches!(err, StoreError::NewerSchema(..)), "{err}");
    }

    #[test]
    fn delete_and_rename_carry_the_sidecar() {
        let ws = temp_ws("move");
        fs::write(ws.root().join("a.svg"), SVG).unwrap();
        let loc = ws.locate("a.svg").unwrap();
        let ed = ws.load(&loc).unwrap().editor;
        ws.write_document(&loc, &ed.to_svg(), &ed.to_model_json().unwrap(), None)
            .unwrap();
        let to = ws.locate_new("dir/b.svg").unwrap();
        ws.rename(&loc, &to).unwrap();
        assert!(ws.sidecar_path("dir/b.svg").exists());
        assert!(!ws.sidecar_path("a.svg").exists());
        ws.trash(&to).unwrap();
        assert!(!to.abs.exists());
        assert!(
            !ws.root().join("dir").exists(),
            "the emptied folder went too"
        );
        assert!(ws.nib_dir().join("models").exists(), "but not nib's own");
        let trashed = fs::read_dir(ws.nib_dir().join("trash")).unwrap().count();
        assert_eq!(trashed, 2, "the file and its sidecar");
    }
}
