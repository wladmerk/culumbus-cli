//! Команды CLI: links.
use culumbus::{config, state};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use crate::cli::{args::*, commands::*, util::*};

pub(crate) fn tree_cmd_run(json: bool, path: Option<String>, depth: usize, files: bool) -> Result<u8, String> {
    let mut conn = db()?;
    need_login(&conn)?;
    tree_cmd(&mut conn, path, depth, files, json)?;
    Ok(0)
}

pub(crate) fn root_files_cmd(json: bool, action: String) -> Result<u8, String> {
    let mut conn = db()?;
    if action == "status" {
        let l = config::root_files_link(&conn)?;
        out(
            json,
            || match &l {
                Some(l) => format!("on: files of the Drive root <-> {}", l.local_dir),
                None => "off".into(),
            },
            || json!({"enabled": l.is_some(), "local_dir": l.as_ref().map(|l| l.local_dir.clone())}),
        );
        return Ok(0);
    }
    need_login(&conn)?;
    config::set_root_files(&conn, action == "on")?;
    if action == "on" {
        if !json {
            println!("files of the Drive root are now synced; syncing now...");
        }
        return do_sync(&mut conn, None, false, false, json);
    }
    out(json, || "stopped: the files stay where they are".into(), || json!({"enabled": false}));
    Ok(0)
}

pub(crate) fn root_cmd(json: bool, action: RootCmd) -> Result<u8, String> {
    let conn = db()?;
    match action {
        RootCmd::Set { dir } => {
            let v = config::set(&conn, "root", &abs(&dir)?.to_string_lossy())?;
            std::fs::create_dir_all(&v).map_err(|e| format!("{v}: {e}"))?;
            out(json, || format!("root: {v}"), || json!({"root": v}));
        }
        RootCmd::Show => {
            let v = config::get(&conn, "root")?;
            out(json, || if v.is_empty() { "root is not set: `culumbus root set <dir>`".into() } else { format!("root: {v}") }, || json!({"root": v}));
        }
    }
    Ok(0)
}

pub(crate) fn add_cmd(json: bool, drive_path: String, to: Option<PathBuf>, exclude: Vec<String>) -> Result<u8, String> {
    let mut conn = db()?;
    need_login(&conn)?;
    let dp = config::normalize_drive_path(&drive_path)?;
    let local = match to {
        Some(t) => abs(&t)?,
        None => {
            let root = config::get(&conn, "root")?;
            if root.is_empty() {
                return Err("no local folder: pass --to <dir> or set a root with `culumbus root set <dir>`".into());
            }
            Path::new(&root).join(&dp)
        }
    };
    check_drive_path(&mut conn, &dp, true)?;
    // исключения проверяем до создания связи (опечатка не должна оставить половину сделанного)
    let mut rels: Vec<String> = vec![];
    for x in &exclude {
        let n = config::normalize_drive_path(x)?;
        let rel = n.strip_prefix(&format!("{dp}/")).unwrap_or(&n).to_string();
        check_drive_path(&mut conn, &format!("{dp}/{rel}"), false)?;
        if !rels.contains(&rel) {
            rels.push(rel);
        }
    }
    std::fs::create_dir_all(&local).map_err(|e| format!("{}: {e}", local.display()))?;
    let (link, adopted) = config::add_link(&conn, &dp, &local.to_string_lossy())?;
    for rel in &rels {
        config::add_exclusion(&conn, &link, rel)?;
    }
    if !json {
        println!("link: {} <-> {}", link.drive_path, link.local_dir);
        if !rels.is_empty() {
            println!("  excluding: {}", rels.join(", "));
        }
        if adopted > 0 {
            println!("  kept {adopted} earlier synced entries as the starting point");
        }
        println!("first sync...");
    }
    do_sync(&mut conn, Some(dp), false, false, json)
}

pub(crate) fn remove_cmd(json: bool, drive_path: String) -> Result<u8, String> {
    let conn = db()?;
    match config::remove_link(&conn, &drive_path)? {
        Some(l) => out(json, || format!("removed link {} <-> {} (files untouched)", l.drive_path, l.local_dir), || json!({"removed": l.drive_path})),
        None => return Err(format!("no link for `{drive_path}`")),
    }
    Ok(0)
}

pub(crate) fn exclude_cmd(json: bool, drive_path: String) -> Result<u8, String> {
    let mut conn = db()?;
    let (link, rel) = config::locate(&conn, &drive_path)?;
    // путь должен существовать на Диске или в локальной папке связи: опечатка не должна тихо ничего не значить
    if !Path::new(&link.local_dir).join(&rel).exists() {
        need_login(&conn)?;
        check_drive_path(&mut conn, &if link.drive_path == "/" { rel.clone() } else { format!("{}/{rel}", link.drive_path) }, false)?;
    }
    config::add_exclusion(&conn, &link, &rel)?;
    let n = state::forget_under(&mut conn, link.id, &rel)?;
    let link = config::Link { drive_path: if link.drive_path == "/" { String::new() } else { link.drive_path.clone() }, ..link };
    out(
        json,
        || {
            format!(
                "excluded {}/{rel} (forgot {n} synced entries); files on disk and in Drive are untouched.\n\
                 The local copy stays where it is: delete it yourself if you do not need it. Undo: culumbus include \"{}/{rel}\"",
                link.drive_path, link.drive_path
            )
        },
        || json!({"link": link.drive_path, "excluded": rel, "forgotten": n}),
    );
    Ok(0)
}

pub(crate) fn include_cmd(json: bool, drive_path: String) -> Result<u8, String> {
    let mut conn = db()?;
    need_login(&conn)?;
    let (link, rel) = config::locate(&conn, &drive_path)?;
    if !config::remove_exclusion(&conn, &link, &rel)? {
        let ex = config::exclusions(&conn, link.id)?;
        return Err(match ex.iter().find(|e| config::is_excluded(&rel, std::slice::from_ref(e))) {
            Some(e) => format!("`{}/{rel}` is inside the excluded `{}/{e}`: include that one instead", link.drive_path, link.drive_path),
            None => format!("`{}/{rel}` is not excluded", link.drive_path),
        });
    }
    if !json {
        println!("included {}/{rel}; syncing it now...", if link.drive_path == "/" { "" } else { &link.drive_path });
    }
    do_sync(&mut conn, (link.drive_path != "/").then_some(link.drive_path), false, false, json)
}

pub(crate) fn list_cmd(json: bool) -> Result<u8, String> {
    let conn = db()?;
    let mut links = config::links(&conn)?;
    links.extend(config::pick_links(&conn)?);
    let last: Option<Value> = config::get_raw(&conn, "last_pass")?.and_then(|s| serde_json::from_str(&s).ok());
    let rows: Vec<Value> = links
        .iter()
        .map(|l| {
            let n: i64 = conn.query_row("SELECT count(*) FROM nodes WHERE link_id=?1", [l.id], |r| r.get(0)).unwrap_or(0);
            let rep = last.as_ref().and_then(|v| v["reports"].as_array()).and_then(|a| a.iter().find(|r| r["link"] == l.drive_path.as_str()));
            let ex = config::exclusions(&conn, l.id).unwrap_or_default();
            let picked = if l.pick { config::picks(&conn, l.id).unwrap_or_default() } else { vec![] };
            json!({"drive_path": l.drive_path, "local_dir": l.local_dir, "synced_items": n, "excluded": ex,
                   "files_only": l.pick, "picked": picked, "last_pass": last.as_ref().map(|v| v["time"].clone()), "last_report": rep})
        })
        .collect();
    if json {
        println!("{}", json!({"links": rows}));
    } else if rows.is_empty() {
        println!("no links: add one with `culumbus add <drive path>`");
    } else {
        for r in &rows {
            let when = r["last_pass"].as_u64().map(ago).unwrap_or_else(|| "never synced".into());
            println!("{} <-> {}   ({} items, {when})", r["drive_path"].as_str().unwrap_or(""), r["local_dir"].as_str().unwrap_or(""), r["synced_items"]);
            let pk: Vec<&str> = r["picked"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
            if r["files_only"] == true {
                println!("    only the selected files (no subfolders): {}", pk.join(", "));
            }
            let ex: Vec<&str> = r["excluded"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
            if !ex.is_empty() {
                println!("    excluding: {}", ex.join(", "));
            }
        }
    }
    Ok(0)
}
