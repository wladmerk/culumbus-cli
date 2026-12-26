//! API: связи, исключения, отмеченные файлы, игнор-правила.

use super::*;

pub(super) fn api_link_add(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let dp = req_path(&b, "drive_path")?;
    let mut conn = db(ctx)?;
    let acc = acc_arg(&conn, b.get("account"))?;
    let t = load_tree(ctx, &conn, acc)?;
    if !t.index.get(&dp).map_or(false, |&i| t.nodes[i].folder) {
        return Err((400, format!("no folder `{dp}` on Drive")));
    }
    let local = match b["local_dir"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => d.to_string(),
        None => {
            let root = config::root_for(&conn, acc).map_err(|e| (500, e))?;
            if root.is_empty() {
                return Err((400, "no local folder: set the root folder first, or choose a folder for this one".into()));
            }
            format!("{}/{dp}", root.trim_end_matches('/'))
        }
    };
    let local = config::normalize_local_dir(&local).map_err(|e| (400, e))?;
    config::check_local_vs_other_roots(&conn, &local, acc).map_err(|e| (400, e))?;
    let mut rels: Vec<String> = vec![];
    for x in b["exclude"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        let n = config::normalize_drive_path(x.as_str().unwrap_or("")).map_err(|e| (400, e))?;
        let rel = n.strip_prefix(&format!("{dp}/")).unwrap_or(&n).to_string();
        if !t.index.contains_key(&format!("{dp}/{rel}")) {
            return Err((400, format!("no `{rel}` inside `{dp}` on Drive")));
        }
        if !rels.contains(&rel) {
            rels.push(rel);
        }
    }
    // проверка пересечений и пути до создания папки: ошибка не должна оставлять лишнюю папку
    for l in config::links(&conn).map_err(|e| (500, e))? {
        if l.account_id == acc && config::overlaps(&l.drive_path, &dp) {
            return Err((400, format!("`{dp}` overlaps the link `{}`", l.drive_path)));
        }
        if config::overlaps(&l.local_dir, &local) {
            return Err((400, format!("`{local}` overlaps the local folder of the link `{}`", l.drive_path)));
        }
    }
    config::check_pick_overlap(&conn, acc, &dp, &local).map_err(|e| (400, e))?;
    config::create_checked_dir(&local).map_err(|e| (400, e))?;
    let (link, _) = config::add_link(&conn, acc, &dp, &local).map_err(|e| (400, e))?;
    for rel in &rels {
        config::add_exclusion(&conn, &link, rel).map_err(|e| (400, e))?;
    }
    let _ = &mut conn;
    let queued = queue_sync(ctx, Some(dp.clone()), false)?;
    Ok(json!({"ok": true, "link": {"drive_path": link.drive_path, "local_dir": link.local_dir}, "queued": queued}))
}

pub(super) fn api_link_remove(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let dp = req_path(&b, "drive_path")?;
    let conn = db(ctx)?;
    let acc = acc_for_path(&conn, &b, &dp)?;
    match config::remove_link(&conn, acc, &dp).map_err(|e| (500, e))? {
        Some(l) => Ok(json!({"ok": true, "removed": l.drive_path, "local_dir": l.local_dir})),
        None => Err((404, format!("no link for `{dp}`"))),
    }
}

/// "Download again" for a link whose local folder is gone while the Drive folder is there (an unplugged disk, a folder
/// deleted by hand): creates the local folder and forgets the link's base, so the next pass sees an empty disk against
/// the cloud and downloads everything. Without forgetting the base the empty folder would look like a mass deletion.
/// Nothing is deleted on either side.
pub(super) fn api_link_restore(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    // the root-files link is "/" (which `req_path` refuses as a folder path)
    let dp = if b["drive_path"].as_str().map(str::trim) == Some(config::ROOT_FILES) { config::ROOT_FILES.to_string() } else { req_path(&b, "drive_path")? };
    let mut conn = db(ctx)?;
    let acc = if dp == config::ROOT_FILES { acc_arg(&conn, b.get("account"))? } else { acc_for_path(&conn, &b, &dp)? };
    // no pass may run while the base is cleared and the folder appears: both happen under the pass lock
    let _passes = ctx.live.lock_passes(Duration::from_secs(15)).ok_or((409, "a sync pass is running: try again in a moment".to_string()))?;
    let link = crate::sync::all_links(&conn)
        .map_err(|e| (500, e))?
        .into_iter()
        .find(|l| l.account_id == acc && l.drive_path == dp)
        .ok_or((404, format!("no link for `{dp}`")))?;
    if std::path::Path::new(&link.local_dir).is_dir() {
        return Err((409, format!("the local folder `{}` exists: nothing to restore", link.local_dir)));
    }
    if ctx.live.missing_json().iter().any(|m| m["link"] == dp.as_str() && m["account"].as_i64() == Some(acc) && m["missing"] != "local") {
        return Err((409, "the folder is gone from Drive too: there is nothing to download, remove the link instead".into()));
    }
    let n = restore_steps(|| state::forget_link(&mut conn, link.id), || config::create_checked_dir(&link.local_dir))?;
    ctx.live.missing_clear(acc, &dp);
    drop(_passes);
    let queued = queue_sync(ctx, Some(dp.clone()), false)?;
    Ok(json!({"ok": true, "restored": link.drive_path, "local_dir": link.local_dir, "forgotten": n, "queued": queued}))
}

/// The base is forgotten first and the folder created only after that worked: a failed clean-up leaves no folder behind
/// (an empty folder against a non-empty base would look like a mass deletion).
fn restore_steps(forget: impl FnOnce() -> Result<usize, String>, make_dir: impl FnOnce() -> Result<(), String>) -> Result<usize, (u16, String)> {
    let n = forget().map_err(|e| (500, e))?;
    make_dir().map_err(|e| (400, e))?;
    Ok(n)
}

pub(super) fn api_exclude(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let dp = req_path(&b, "drive_path")?;
    let mut conn = db(ctx)?;
    let acc = acc_for_path(&conn, &b, &dp)?;
    let (link, rel) = config::locate_in(&conn, Some(acc), &dp).map_err(|e| (400, e))?;
    let t = load_tree(ctx, &conn, acc).ok();
    let known = t.map_or(false, |t| t.index.contains_key(&dp)) || std::path::Path::new(&link.local_dir).join(&rel).exists();
    if !known {
        return Err((400, format!("no `{rel}` inside `{}`", link.drive_path)));
    }
    config::add_exclusion(&conn, &link, &rel).map_err(|e| (400, e))?;
    let n = state::forget_under(&mut conn, link.id, &rel).map_err(|e| (500, e))?;
    Ok(json!({"ok": true, "excluded": rel, "forgotten": n}))
}

/// Галочка у файла. Файл внутри обычной связи или «файлов корня»: исключить или вернуть. Иначе файл отмечается как
/// «синхронизировать» (при первой отметке создаётся связь «отмеченные файлы» для его папки) или отметка снимается.
pub(super) fn api_file_select(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let dp = req_path(&b, "drive_path")?;
    let on = b["on"].as_bool().ok_or((400, "on: true or false".to_string()))?;
    let mut conn = db(ctx)?;
    let acc = acc_arg(&conn, b.get("account"))?;
    let t = load_tree(ctx, &conn, acc)?;
    match t.index.get(&dp).map(|&i| t.nodes[i].folder) {
        Some(false) => {}
        Some(true) => return Err((400, format!("`{dp}` is a folder, not a file"))),
        None => return Err((400, format!("no file `{dp}` on Drive"))),
    }
    if config::locate_in(&conn, Some(acc), &dp).is_ok() {
        return if on { api_include(ctx, req) } else { api_exclude(ctx, req) };
    }
    let Some((folder, name)) = dp.rsplit_once('/') else {
        return Err((400, "this file lies in the Drive root: turn on «Файлы из корня диска» first".to_string()));
    };
    if on {
        let root = config::root_for(&conn, acc).map_err(|e| (500, e))?;
        if root.is_empty() {
            return Err((400, "set the root folder first (`culumbus root set <dir>`)".to_string()));
        }
        let local = format!("{}/{folder}", root.trim_end_matches('/'));
        config::create_checked_dir(&local).map_err(|e| (400, e))?;
        config::add_pick(&conn, acc, folder, &local, name).map_err(|e| (400, e))?;
        let queued = queue_sync(ctx, Some(folder.to_string()), false)?;
        return Ok(json!({"ok": true, "picked": true, "queued": queued}));
    }
    let link = config::pick_links(&conn).map_err(|e| (500, e))?.into_iter().find(|l| l.account_id == acc && l.drive_path == folder).ok_or((400, format!("`{dp}` is not selected")))?;
    state::forget_under(&mut conn, link.id, name).map_err(|e| (500, e))?;
    let removed = config::remove_pick(&conn, &link, name).map_err(|e| (500, e))?;
    Ok(json!({"ok": true, "picked": false, "link_removed": removed}))
}

/// Выбрать все файлы папки (имеющиеся сейчас; файлы, которые появятся позже, надо отмечать отдельно) или снять все отметки.
pub(super) fn api_files_select_all(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let folder = req_path(&b, "folder")?;
    let on = b["on"].as_bool().ok_or((400, "on: true or false".to_string()))?;
    let conn = db(ctx)?;
    let acc = acc_arg(&conn, b.get("account"))?;
    if !on {
        return match config::remove_link_pick(&conn, acc, &folder).map_err(|e| (500, e))? {
            true => Ok(json!({"ok": true, "picked": 0})),
            false => Err((400, format!("no selected files in `{folder}`"))),
        };
    }
    let t = load_tree(ctx, &conn, acc)?;
    if !t.index.get(&folder).map_or(false, |&i| t.nodes[i].folder) {
        return Err((404, format!("no folder `{folder}` on Drive")));
    }
    let files: Vec<String> = t.kids.get(&folder).map(|v| v.iter().map(|&i| &t.nodes[i]).filter(|n| !n.folder).map(|n| n.name.clone()).collect()).unwrap_or_default();
    if files.is_empty() {
        return Err((400, format!("no files directly in `{folder}`")));
    }
    let root = config::root_for(&conn, acc).map_err(|e| (500, e))?;
    if root.is_empty() {
        return Err((400, "set the root folder first (`culumbus root set <dir>`)".to_string()));
    }
    let local = format!("{}/{folder}", root.trim_end_matches('/'));
    config::create_checked_dir(&local).map_err(|e| (400, e))?;
    for f in &files {
        config::add_pick(&conn, acc, &folder, &local, f).map_err(|e| (400, e))?;
    }
    let queued = queue_sync(ctx, Some(folder), false)?;
    Ok(json!({"ok": true, "picked": files.len(), "queued": queued}))
}

pub(super) fn api_include(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let dp = req_path(&b, "drive_path")?;
    let conn = db(ctx)?;
    let acc = acc_for_path(&conn, &b, &dp)?;
    let (link, rel) = config::locate_in(&conn, Some(acc), &dp).map_err(|e| (400, e))?;
    if !config::remove_exclusion(&conn, &link, &rel).map_err(|e| (500, e))? {
        let ex = config::exclusions(&conn, link.id).map_err(|e| (500, e))?;
        return Err((
            400,
            match ex.iter().find(|e| config::is_excluded(&rel, std::slice::from_ref(e))) {
                Some(e) => format!("`{dp}` is inside the excluded `{}/{e}`: include that one instead", link.drive_path),
                None => format!("`{dp}` is not excluded"),
            },
        ));
    }
    let queued = queue_sync(ctx, (link.drive_path != "/").then(|| link.drive_path.clone()), false)?;
    Ok(json!({"ok": true, "included": rel, "queued": queued}))
}

// ---- игнор-правила и копии конфликтов ----

pub(super) fn api_ignore(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    Ok(json!({"ok": true, "defaults": crate::rules::DEFAULTS, "defaults_on": config::get(&conn, "ignore-defaults").map_err(|e| (500, e))? == "on",
              "rules": config::ignore_rules(&conn).map_err(|e| (500, e))?}))
}

pub(super) fn api_ignore_check(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let raw = req.query.get("path").cloned().unwrap_or_default();
    let is_dir = raw.ends_with('/');
    let rel = raw.trim_matches('/');
    let hit = config::rules(&conn).map_err(|e| (500, e))?.which(rel, is_dir);
    Ok(json!({"ok": true, "path": rel, "ignored": hit.is_some(), "rule": hit}))
}


#[cfg(test)]
mod restore_tests {
    use super::restore_steps;
    use std::cell::RefCell;

    #[test]
    fn forgetting_comes_first_and_a_failure_creates_no_folder() {
        let log = RefCell::new(vec![]);
        let n = restore_steps(|| { log.borrow_mut().push("forget"); Ok(3) }, || { log.borrow_mut().push("mkdir"); Ok(()) }).unwrap();
        assert_eq!((n, log.borrow().clone()), (3, vec!["forget", "mkdir"]));
        let log = RefCell::new(vec![]);
        let e = restore_steps(|| { log.borrow_mut().push("forget"); Err("db busy".into()) }, || { log.borrow_mut().push("mkdir"); Ok(()) }).unwrap_err();
        assert_eq!(e.0, 500);
        assert_eq!(log.borrow().clone(), vec!["forget"], "no folder after a failed clean-up");
    }
}
