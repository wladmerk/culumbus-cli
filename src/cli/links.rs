//! Команды CLI: links.
use culumbus::{config, state};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use crate::cli::{args::*, commands::*, util::*};

pub(crate) fn tree_cmd_run(json: bool, path: Option<String>, depth: usize, files: bool, account: Option<String>) -> Result<u8, String> {
    let mut conn = db()?;
    need_login(&conn)?;
    let acc = config::resolve_account(&conn, account.as_deref())?;
    tree_cmd(&mut conn, acc, path, depth, files, json)?;
    Ok(0)
}

pub(crate) fn root_files_cmd(json: bool, action: String, account: Option<String>) -> Result<u8, String> {
    let mut conn = db()?;
    let acc = config::resolve_account(&conn, account.as_deref())?;
    if action == "status" {
        let l = config::root_files_link(&conn, acc)?;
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
    config::set_root_files(&conn, acc, action == "on")?;
    if action == "on" {
        if !json {
            println!("files of the Drive root are now synced; syncing now...");
        }
        return do_sync(&mut conn, None, false, false, json);
    }
    out(json, || "stopped: the files stay where they are".into(), || json!({"enabled": false}));
    Ok(0)
}

/// Whether `root set/show` addresses a per-account root (otherwise the shared `root` key).
fn use_per_account(account_given: bool, n_accounts: usize, has_own: bool) -> bool {
    account_given || n_accounts > 1 || has_own
}

/// True when the default account has its own `root.<id>`: the shared `root` key would be shadowed and ignored.
fn has_own_root(conn: &rusqlite::Connection) -> Result<bool, String> {
    // No accounts yet (root is set before sign-in): the shared key applies.
    let Ok(acc) = config::default_account(conn) else { return Ok(false) };
    Ok(config::get_raw(conn, &format!("root.{acc}"))?.is_some_and(|v| !v.is_empty()))
}

pub(crate) fn root_cmd(json: bool, action: RootCmd) -> Result<u8, String> {
    let conn = db()?;
    match action {
        RootCmd::Set { dir, account } => {
            // Per-account root when the flag is given or several accounts exist; otherwise the shared key.
            let per_account = use_per_account(account.is_some(), config::accounts(&conn)?.len(), has_own_root(&conn)?);
            let value = abs(&dir)?.to_string_lossy().into_owned();
            let (v, files_off) = if per_account {
                let acc = config::resolve_account(&conn, account.as_deref())?;
                config::set_root_for_ex(&conn, acc, &value)?
            } else {
                // The shared key is the root of the first Google account: keep its root-files link consistent.
                config::set_shared_root(&conn, &value)?
            };
            std::fs::create_dir_all(&v).map_err(|e| format!("{v}: {e}"))?;
            out(json, || format!("root: {v}"), || if files_off { json!({"root": v, "root_files_off": true}) } else { json!({"root": v}) });
            if files_off && !json {
                println!("note: \"files of the Drive root\" link was switched off because the root changed; enable it again in the Folders page or with `culumbus root-files on`");
            }
        }
        RootCmd::Show { account } => {
            let per_account = use_per_account(account.is_some(), config::accounts(&conn)?.len(), has_own_root(&conn)?);
            let v = if per_account {
                let acc = config::resolve_account(&conn, account.as_deref())?;
                config::root_for(&conn, acc)?
            } else {
                config::get(&conn, "root")?
            };
            out(json, || if v.is_empty() { "root is not set: `culumbus root set <dir>`".into() } else { format!("root: {v}") }, || json!({"root": v}));
        }
    }
    Ok(0)
}

pub(crate) fn add_cmd(json: bool, drive_path: String, to: Option<PathBuf>, exclude: Vec<String>, account: Option<String>) -> Result<u8, String> {
    let mut conn = db()?;
    need_login(&conn)?;
    let acc = config::resolve_account(&conn, account.as_deref())?;
    let dp = config::normalize_drive_path(&drive_path)?;
    let local = match to {
        Some(t) => abs(&t)?,
        None => {
            let root = config::root_for(&conn, acc)?;
            if root.is_empty() {
                return Err("no local folder: pass --to <dir> or set a root with `culumbus root set <dir>`".into());
            }
            Path::new(&root).join(&dp)
        }
    };
    // те же проверки, что в веб-API: нормализация пути и запрет пересечения с корнями других аккаунтов
    let local_s = config::normalize_local_dir(&local.to_string_lossy())?;
    config::check_local_vs_other_roots(&conn, &local_s, acc)?;
    let local = PathBuf::from(&local_s);
    check_drive_path(&mut conn, acc, &dp, true)?;
    // исключения проверяем до создания связи (опечатка не должна оставить половину сделанного)
    let mut rels: Vec<String> = vec![];
    for x in &exclude {
        let n = config::normalize_drive_path(x)?;
        let rel = n.strip_prefix(&format!("{dp}/")).unwrap_or(&n).to_string();
        check_drive_path(&mut conn, acc, &format!("{dp}/{rel}"), false)?;
        if !rels.contains(&rel) {
            rels.push(rel);
        }
    }
    std::fs::create_dir_all(&local).map_err(|e| format!("{}: {e}", local.display()))?;
    let (link, adopted) = config::add_link(&conn, acc, &dp, &local.to_string_lossy())?;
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

pub(crate) fn remove_cmd(json: bool, drive_path: String, account: Option<String>) -> Result<u8, String> {
    let conn = db()?;
    let acc = link_account(&conn, account.as_deref(), &drive_path)?;
    match config::remove_link(&conn, acc, &drive_path)? {
        Some(l) => out(json, || format!("removed link {} <-> {} (files untouched)", l.drive_path, l.local_dir), || json!({"removed": l.drive_path})),
        None => return Err(format!("no link for `{drive_path}`")),
    }
    Ok(0)
}

pub(crate) fn exclude_cmd(json: bool, drive_path: String, account: Option<String>) -> Result<u8, String> {
    let mut conn = db()?;
    let acc = account.as_deref().map(|a| config::resolve_account(&conn, Some(a))).transpose()?;
    let (link, rel) = config::locate_in(&conn, acc, &drive_path)?;
    // путь должен существовать на Диске или в локальной папке связи: опечатка не должна тихо ничего не значить
    if !Path::new(&link.local_dir).join(&rel).exists() {
        need_login(&conn)?;
        check_drive_path(&mut conn, link.account_id, &if link.drive_path == "/" { rel.clone() } else { format!("{}/{rel}", link.drive_path) }, false)?;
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

pub(crate) fn include_cmd(json: bool, drive_path: String, account: Option<String>) -> Result<u8, String> {
    let mut conn = db()?;
    need_login(&conn)?;
    let acc = account.as_deref().map(|a| config::resolve_account(&conn, Some(a))).transpose()?;
    let (link, rel) = config::locate_in(&conn, acc, &drive_path)?;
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

/// Аккаунт связи по пути Drive: указан `--account`; иначе единственный аккаунт; иначе тот, у кого такая связь одна.
fn link_account(conn: &rusqlite::Connection, account: Option<&str>, drive_path: &str) -> Result<i64, String> {
    if account.is_some() {
        return config::resolve_account(conn, account);
    }
    let dp = config::normalize_drive_path(drive_path)?;
    let mut owners: Vec<i64> = config::links(conn)?.into_iter().chain(config::pick_links(conn)?).filter(|l| l.drive_path == dp).map(|l| l.account_id).collect();
    owners.sort();
    owners.dedup();
    match owners.len() {
        1 => Ok(owners[0]),
        0 => config::resolve_account(conn, None),
        _ => Err(format!("`{dp}` is a link of several accounts: choose one with `--account`")),
    }
}

pub(crate) fn accounts_cmd(json: bool) -> Result<u8, String> {
    let conn = db()?;
    let dir = config::dir()?;
    let rows: Vec<Value> = config::accounts(&conn)?
        .iter()
        .map(|a| json!({"id": a.id, "provider": a.provider, "label": a.label, "email": a.email, "state": a.state, "root": config::root_for(&conn, a.id).unwrap_or_default(), "signed_in": config::has_token_in(&dir, a.id)}))
        .collect();
    if json {
        println!("{}", json!({"accounts": rows}));
    } else if rows.is_empty() {
        println!("no accounts: run `culumbus login`");
    } else {
        for r in &rows {
            let root = r["root"].as_str().filter(|s| !s.is_empty()).unwrap_or("(no root)");
            println!("{}: {:<8} {}  {}{}", r["id"], r["provider"].as_str().unwrap_or(""), r["label"].as_str().unwrap_or(""), root, if r["signed_in"] == true { "" } else { "   (signed out)" });
        }
    }
    Ok(0)
}

pub(crate) fn list_cmd(json: bool) -> Result<u8, String> {
    let conn = db()?;
    let mut links = config::links(&conn)?;
    links.extend(config::pick_links(&conn)?);
    let last: Option<Value> = config::get_raw(&conn, "last_pass")?.and_then(|s| serde_json::from_str(&s).ok());
    let accounts = config::accounts(&conn)?;
    let label = |id: i64| accounts.iter().find(|a| a.id == id).map(|a| a.label.clone()).unwrap_or_default();
    let rows: Vec<Value> = links
        .iter()
        .map(|l| {
            let n: i64 = conn.query_row("SELECT count(*) FROM nodes WHERE link_id=?1", [l.id], |r| r.get(0)).unwrap_or(0);
            let rep = last.as_ref().and_then(|v| v["reports"].as_array()).and_then(|a| a.iter().find(|r| r["link"] == l.drive_path.as_str()));
            let ex = config::exclusions(&conn, l.id).unwrap_or_default();
            let picked = if l.pick { config::picks(&conn, l.id).unwrap_or_default() } else { vec![] };
            json!({"account": l.account_id, "account_label": label(l.account_id), "drive_path": l.drive_path, "local_dir": l.local_dir, "synced_items": n, "excluded": ex,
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
            let who = if accounts.len() > 1 { format!("[{}] ", r["account_label"].as_str().unwrap_or("")) } else { String::new() };
            println!("{who}{} <-> {}   ({} items, {when})", r["drive_path"].as_str().unwrap_or(""), r["local_dir"].as_str().unwrap_or(""), r["synced_items"]);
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

#[cfg(test)]
mod root_tests {
    use super::*;

    #[test]
    fn per_account_decision() {
        assert!(!use_per_account(false, 0, false));
        assert!(!use_per_account(false, 1, false));
        assert!(use_per_account(false, 1, true));
        assert!(use_per_account(false, 2, false));
        assert!(use_per_account(true, 0, false));
    }

    #[test]
    fn no_accounts_means_no_own_root() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(culumbus::db::SCHEMA).unwrap();
        assert_eq!(has_own_root(&c), Ok(false));
    }
}
