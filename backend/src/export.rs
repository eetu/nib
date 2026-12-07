//! The one-time move off SQLite projects: at boot, every project not yet exported is written into
//! its owner's folder of files as `<name>.svg` (plus its sidecar, so node identity, live booleans
//! and the backdrop come along). Idempotent: a project is marked once its file is down, and a
//! sidecar records the project id, so a crash between the two doesn't write it twice.

use nib_core::Editor;
use sqlx::SqlitePool;

use crate::db::{self, User};
use crate::store::{Files, Workspace};

/// A file name from a project name: what a person would type, minus what a path can't hold.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_alphanumeric() || c == '_' {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out: String = out.trim_end_matches('-').chars().take(64).collect();
    if out.is_empty() {
        "untitled".to_string()
    } else {
        out
    }
}

/// Write one project into `ws`, returning the path it landed at.
fn write_project(ws: &Workspace, p: &db::Unexported) -> Result<String, String> {
    if let Some(rel) = ws.find_project(p.id) {
        return Ok(rel);
    }
    let mut editor = Editor::new();
    if p.model.is_empty() || editor.load_model_json(&p.model).is_err() {
        editor.load_source(&p.svg)?;
    }
    let base = slug(&p.name);
    let loc = (1..)
        .map(|n| match n {
            1 => format!("{base}.svg"),
            n => format!("{base}-{n}.svg"),
        })
        .find_map(|rel| ws.locate_new(&rel).ok())
        .expect("some suffix is free");
    let model = editor.to_model_json().unwrap_or_default();
    ws.write_document(&loc, &editor.to_svg(), &model, Some(p.id))
        .map_err(|e| e.to_string())?;
    Ok(loc.rel)
}

/// Export every project not yet exported. A project that can't be read is logged and left for the
/// next boot rather than failing it.
pub async fn export_projects(pool: &SqlitePool, files: &Files) -> Result<usize, sqlx::Error> {
    let mut done = 0;
    for p in db::unexported_projects(pool).await? {
        let owner = User {
            id: p.user_id,
            name: String::new(),
            token_hint: String::new(),
            email: None,
            sub: p.sub.clone(),
        };
        let ws = match files.for_user(&owner) {
            Ok(ws) => ws,
            Err(e) => {
                tracing::error!(project = p.id, error = %e, "can't open the owner's folder");
                continue;
            }
        };
        let id = p.id;
        let written = tokio::task::spawn_blocking(move || write_project(&ws, &p)).await;
        match written {
            Ok(Ok(rel)) => {
                db::mark_exported(pool, id).await?;
                tracing::info!(project = id, file = %rel, "project exported to a file");
                done += 1;
            }
            Ok(Err(e)) => tracing::error!(project = id, error = %e, "project not exported"),
            Err(e) => tracing::error!(project = id, error = %e, "export panicked"),
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_file_names() {
        assert_eq!(slug("My Logo (dark)"), "my-logo-dark");
        assert_eq!(slug("  Käpy  "), "käpy");
        assert_eq!(slug("../../etc"), "etc");
        assert_eq!(slug("!!!"), "untitled");
    }

    /// Exercised against a database that already holds rows from every earlier migration — the
    /// state a real deployment boots into.
    #[tokio::test]
    async fn projects_become_files_once() {
        let tag = std::process::id();
        let db_path = std::env::temp_dir().join(format!("nib-export-{tag}.db"));
        let files_root = std::env::temp_dir().join(format!("nib-export-files-{tag}"));
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_dir_all(&files_root);
        let pool = db::connect(&format!("sqlite:{}", db_path.display()))
            .await
            .unwrap();
        let user = db::resolve_user(&pool, "sub-a", "a@example.com", "a")
            .await
            .unwrap();
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="4" height="4" fill="#e11"/></svg>"##;
        for name in ["Logo", "Logo", "broken"] {
            sqlx::query("insert into projects (user_id, name, svg, model) values (?, ?, ?, '')")
                .bind(user.id)
                .bind(name)
                .bind(if name == "broken" { "<nope" } else { svg })
                .execute(&pool)
                .await
                .unwrap();
        }
        let files = Files::per_user(&files_root);

        assert_eq!(export_projects(&pool, &files).await.unwrap(), 2);
        let ws = files.for_user(&user).unwrap();
        let listed: Vec<String> = ws.list().into_iter().map(|f| f.path).collect();
        assert_eq!(listed, ["logo-2.svg", "logo.svg"]);
        assert!(
            ws.root()
                .starts_with(files_root.join("users").canonicalize().unwrap())
        );

        // A second boot writes nothing new; the unreadable one is still waiting, not lost.
        assert_eq!(export_projects(&pool, &files).await.unwrap(), 0);
        assert_eq!(ws.list().len(), 2);
        assert_eq!(db::unexported_projects(&pool).await.unwrap().len(), 1);

        pool.close().await;
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_dir_all(&files_root);
    }
}
