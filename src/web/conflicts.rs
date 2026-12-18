//! API: сохранённые копии и решения по конфликтам.

use super::*;

/// Сохранённые копии проигравшей стороны: новые проходы первыми, не больше `limit` файлов.
pub(super) fn conflict_copies(root: &std::path::Path, limit: usize) -> Vec<Value> {
    fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<(String, u64)>, limit: usize) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut es: Vec<_> = rd.flatten().collect();
        es.sort_by_key(|e| e.file_name());
        for e in es {
            if out.len() >= limit {
                return;
            }
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&p, base, out, limit),
                Ok(t) if t.is_file() => {
                    let rel = p.strip_prefix(base).unwrap_or(&p).to_string_lossy().into_owned();
                    out.push((rel, e.metadata().map(|m| m.len()).unwrap_or(0)));
                }
                _ => {}
            }
        }
    }
    let mut stamps: Vec<_> = std::fs::read_dir(root).map(|r| r.flatten().collect()).unwrap_or_default();
    stamps.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
    let mut out = vec![];
    for s in stamps {
        let name = s.file_name().to_string_lossy().into_owned();
        let ts: i64 = name.strip_prefix("conflict-").and_then(|t| t.parse().ok()).unwrap_or(0);
        for side in ["local", "cloud"] {
            let base = s.path().join(side);
            let mut files = vec![];
            walk(&base, &base, &mut files, limit.saturating_sub(out.len()));
            for (rel, size) in files {
                let restorable = crate::sync::origin_of(&s.path(), side, &rel).is_some();
                out.push(json!({"ts": ts, "side": side, "path": rel, "size": size, "dir": base.to_string_lossy(), "restorable": restorable}));
            }
        }
        if out.len() >= limit {
            break;
        }
    }
    out
}

pub(super) fn api_conflicts(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let root = ctx.data.join("conflicts");
    let pending = crate::pending::list(&db(ctx)?).map_err(|e| (500, e))?;
    Ok(json!({"ok": true, "dir": root.to_string_lossy(), "copies": conflict_copies(&root, 30), "pending": pending}))
}

/// Решение по конфликту (`conflict=ask`): запоминаем выбор и ставим проход в очередь.
pub(super) fn api_conflict_resolve(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let (dp, choice) = (b["drive_path"].as_str().unwrap_or(""), b["choice"].as_str().unwrap_or(""));
    let conn = db(ctx)?;
    let (link_id, path) = crate::pending::locate(&conn, dp).map_err(|e| (404, e))?;
    crate::pending::set_choice(&conn, link_id, &path, choice).map_err(|e| (400, e))?;
    let queued = queue_sync(ctx, None, false)?;
    Ok(json!({"ok": true, "choice": choice, "queued": queued}))
}

/// The restore target must lie inside a linked folder and not pass through a symlink: nothing outside is written or read.
fn check_restore_dest(link_dirs: &[String], dest: &std::path::Path) -> Result<(), (u16, String)> {
    let root = link_dirs
        .iter()
        .filter(|d| dest.starts_with(d.as_str()))
        .max_by_key(|d| d.len())
        .ok_or((409, format!("{} is not inside any linked folder", dest.display())))?;
    crate::apply::check_inside(std::path::Path::new(root), dest).map_err(|e| (409, e))
}

/// Вернуть сохранённую копию на место: текущий файл сам уходит в новую копию (ничего не теряется), проход ставится в очередь.
pub(super) fn api_conflict_restore(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let ts = b["ts"].as_i64().ok_or((400, "ts?".to_string()))?;
    let side = b["side"].as_str().filter(|s| matches!(*s, "local" | "cloud")).ok_or((400, "side must be local or cloud".to_string()))?;
    let rel = b["path"].as_str().filter(|p| !p.is_empty() && !p.starts_with('/') && !p.split('/').any(|c| c == ".." || c.is_empty())).ok_or((400, "bad path".to_string()))?;
    let cdir = ctx.data.join("conflicts").join(format!("conflict-{ts}"));
    let src = cdir.join(side).join(rel);
    if !src.is_file() {
        return Err((404, "the copy is gone".into()));
    }
    let dest = std::path::PathBuf::from(crate::sync::origin_of(&cdir, side, rel).ok_or((409, "this copy is too old: its place was not recorded; take the file from the conflicts folder by hand".to_string()))?);
    let conn = db(ctx)?;
    // every kind of link can own the file: folders, picked files, root files
    let mut all = config::links(&conn).map_err(|e| (500, e))?;
    all.extend(config::pick_links(&conn).map_err(|e| (500, e))?);
    all.extend(config::root_files_links(&conn).map_err(|e| (500, e))?);
    let dirs: Vec<String> = all.into_iter().map(|l| l.local_dir).collect();
    check_restore_dest(&dirs, &dest)?;
    if dest.is_dir() {
        return Err((409, format!("{} is a folder", dest.display())));
    }
    let mut kept = None;
    if dest.is_file() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let ndir = ctx.data.join("conflicts").join(format!("conflict-{now}"));
        let to = ndir.join("local").join(rel);
        std::fs::create_dir_all(to.parent().unwrap_or(&ndir)).map_err(|e| (500, e.to_string()))?;
        std::fs::copy(&dest, &to).map_err(|e| (500, e.to_string()))?;
        crate::sync::record_dest(&ndir, "local", rel, &dest);
        kept = Some(to.to_string_lossy().into_owned());
    }
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d).map_err(|e| (500, e.to_string()))?;
    }
    std::fs::copy(&src, &dest).map_err(|e| (500, format!("{}: {e}", dest.display())))?;
    let _ = std::fs::remove_file(&src);
    let queued = queue_sync(ctx, None, false).unwrap_or(false);
    Ok(json!({"ok": true, "restored": dest.to_string_lossy(), "previous_saved": kept, "queued": queued}))
}

/// Копии проигравших версий уходят в корзину целиком (по папке конфликта); это файлы пользователя.
pub(super) fn api_conflicts_clear(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let root = ctx.data.join("conflicts");
    let mut n = 0;
    for e in std::fs::read_dir(&root).map(|r| r.flatten().collect::<Vec<_>>()).unwrap_or_default() {
        if !e.file_name().to_string_lossy().starts_with("conflict-") {
            continue;
        }
        trash::delete(e.path()).map_err(|er| (500, format!("{}: {er}", e.path().display())))?;
        n += 1;
    }
    Ok(json!({"ok": true, "removed": n}))
}


#[cfg(test)]
mod restore_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn restore_through_symlink_is_refused() {
        let base = std::env::temp_dir().join(format!("culumbus-restore-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, out) = (base.join("root"), base.join("out"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("ext.txt"), "orig").unwrap();
        std::os::unix::fs::symlink(out.join("ext.txt"), root.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(&out, root.join("dirlink")).unwrap();
        let dirs = vec![root.to_string_lossy().into_owned()];
        assert!(check_restore_dest(&dirs, &root.join("a/b.txt")).is_ok());
        assert_eq!(check_restore_dest(&dirs, &root.join("link.txt")).unwrap_err().0, 409);
        assert!(check_restore_dest(&dirs, &root.join("dirlink/new.txt")).is_err());
        assert!(check_restore_dest(&dirs, &out.join("ext.txt")).is_err(), "outside any link");
        assert_eq!(std::fs::read(out.join("ext.txt")).unwrap(), b"orig");
        assert!(!out.join("new.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
