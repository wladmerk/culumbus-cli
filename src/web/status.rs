//! API: состояние, журнал, отчёт, настройки.

use super::*;

pub(super) fn disk_free(path: &str) -> Option<u64> {
    let c = std::ffi::CString::new(path).ok()?;
    // SAFETY: statvfs пишет только в переданную структуру; нулевое начальное значение допустимо.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
    }
}

pub(super) fn api_status(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let mut st = daemon::status_json(&ctx.shared, &ctx.live);
    let reports: Vec<Value> = st["last_pass"]["result"]["reports"].as_array().cloned().unwrap_or_default();
    let mut links = config::links(&conn).map_err(|e| (500, e))?;
    links.extend(config::pick_links(&conn).map_err(|e| (500, e))?);
    let mut rows = vec![];
    let (mut items_total, mut size_total) = (0i64, 0i64);
    for l in &links {
        let items: i64 = conn.query_row("SELECT count(*) FROM nodes WHERE link_id=?1", [l.id], |r| r.get(0)).unwrap_or(0);
        let size: i64 = conn
            .query_row(
                "SELECT coalesce(sum(c.size),0) FROM nodes n JOIN cl_items c ON c.node_id=n.id WHERE n.link_id=?1",
                [l.id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        items_total += items;
        size_total += size;
        let excluded = config::exclusions(&conn, l.id).unwrap_or_default();
        let report = find_report(&reports, &l.drive_path, l.account_id);
        let picked = if l.pick { config::picks(&conn, l.id).map(|p| p.len() as i64).ok() } else { None };
        rows.push(json!({"id": l.id, "account": l.account_id, "drive_path": l.drive_path, "local_dir": l.local_dir, "items": items, "size": size,
                         "excluded": excluded, "last": report, "files_only": l.pick, "picked": picked}));
    }
    let email: Option<String> = conn.query_row("SELECT email FROM accounts ORDER BY id LIMIT 1", [], |r| r.get(0)).ok();
    let signed_in = config::any_token_in(&ctx.dir);
    let accounts: Vec<Value> = config::accounts(&conn)
        .unwrap_or_default()
        .iter()
        .map(|a| {
            json!({"id": a.id, "provider": a.provider, "email": a.email, "label": a.label, "state": a.state,
                   "signed_in": config::has_token_in(&ctx.dir, a.id),
                   "root": config::root_for(&conn, a.id).unwrap_or_default(),
                   "links": links.iter().filter(|l| l.account_id == a.id).count(),
                   "paused": config::is_account_paused(&conn, a.id)})
        })
        .collect();
    let free = links.first().and_then(|l| disk_free(&l.local_dir));
    st["ok"] = json!(true);
    st["version"] = json!(env!("CARGO_PKG_VERSION"));
    st["lang"] = json!(config::get(&conn, "lang").unwrap_or_else(|_| "auto".into()));
    st["links_list"] = json!(rows);
    st["totals"] = json!({"links": links.len(), "items": items_total, "size": size_total, "disk_free": free});
    st["pending_conflicts"] = json!(crate::pending::count(&conn));
    st["root_files"] = json!({"enabled": config::root_files_links(&conn).ok().and_then(|v| v.into_iter().next()).map(|l| l.local_dir)});
    st["account"] = json!({"signed_in": signed_in, "email": email, "client": config::has_client_in(&ctx.dir),
                          "client_builtin": crate::auth::builtin_client().is_some() && !ctx.dir.join("client.json").exists()});
    st["accounts"] = json!(accounts);
    st["settings"] = json!({"conflict": config::get(&conn, "conflict").ok(), "poll_interval": config::get(&conn, "poll-interval").ok(),
                            "root": config::get(&conn, "root").ok()});
    Ok(st)
}

pub(super) fn api_log(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let f = events::Filter {
        link: req.query.get("link").filter(|s| !s.is_empty()).cloned(),
        kind: req.query.get("kind").filter(|s| !s.is_empty()).cloned(),
        problems: req.query.get("problems").map_or(false, |v| v == "1"),
        before_id: req.query.get("before").and_then(|v| v.parse().ok()),
        after_id: req.query.get("after").and_then(|v| v.parse().ok()),
        since_ts: req.query.get("since").and_then(|v| v.parse().ok()),
        account: req.query.get("account").and_then(|v| v.parse().ok()),
    };
    let limit = req.query.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(50).clamp(1, 500);
    let rows = events::list(&conn, &f, limit).map_err(|e| (500, e))?;
    let next = if rows.len() == limit { rows.last().map(|(id, _)| *id) } else { None };
    Ok(json!({"ok": true, "events": rows.iter().map(|(id, e)| e.to_json(*id)).collect::<Vec<_>>(), "next": next}))
}

pub(super) fn api_log_clear(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let kind = b["kind"].as_str().filter(|s| !s.is_empty());
    let problems = b["problems"].as_bool().unwrap_or(false);
    let n = events::clear(&db(ctx)?, kind, problems).map_err(|e| (500, e))?;
    Ok(json!({"ok": true, "cleared": n}))
}

pub(super) fn api_report(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let conn = db(ctx)?;
    let st = daemon::status_json(&ctx.shared, &ctx.live);
    let r = crate::report::build(
        &conn,
        Some(&st),
        b["title"].as_str().unwrap_or(""),
        b["note"].as_str().unwrap_or(""),
        b["with_paths"].as_bool().unwrap_or(false),
    );
    Ok(json!({"ok": true, "title": r.title, "body": r.body, "url": crate::report::new_issue_url(&r), "repo": crate::report::REPO, "gh": crate::report::gh_ready()}))
}

/// Создаёт обращение через `gh`: только по нажатию кнопки, текст тот же, что человек видел в окне.
pub(super) fn api_report_submit(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let st = daemon::status_json(&ctx.shared, &ctx.live);
    let r = crate::report::build(&db(ctx)?, Some(&st), b["title"].as_str().unwrap_or(""), b["note"].as_str().unwrap_or(""), b["with_paths"].as_bool().unwrap_or(false));
    let url = crate::report::submit_gh(&r).map_err(|e| (502, e))?;
    Ok(json!({"ok": true, "url": url}))
}

pub(super) fn api_crash_dismiss() -> Result<Value, (u16, String)> {
    crate::crash::dismiss();
    Ok(json!({"ok": true}))
}

pub(super) fn api_settings(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    // With `?account=`, `root` is that account's own root folder (see config::root_for).
    let acc = if req.query.contains_key("account") { Some(acc_query(&conn, req)?) } else { None };
    let mut m = serde_json::Map::new();
    for (k, _, help) in config::KEYS {
        let value = match (*k, acc) {
            ("root", Some(a)) => config::root_for(&conn, a).map_err(|e| (500, e))?,
            _ => config::get(&conn, k).unwrap_or_default(),
        };
        m.insert(k.to_string(), json!({"value": value, "help": help}));
    }
    Ok(json!({"ok": true, "settings": m}))
}


/// Report of a link: same path and same account (reports without `account` match by path only).
fn find_report(reports: &[Value], path: &str, account: i64) -> Option<Value> {
    reports.iter().find(|r| r["link"] == path && r["account"].as_i64().map_or(true, |a| a == account)).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_match_by_account_too() {
        let rs = vec![json!({"link": "Docs", "account": 1, "n": 1}), json!({"link": "Docs", "account": 2, "n": 2}), json!({"link": "Old", "n": 3})];
        assert_eq!(find_report(&rs, "Docs", 2).unwrap()["n"], 2);
        assert_eq!(find_report(&rs, "Docs", 1).unwrap()["n"], 1);
        assert_eq!(find_report(&rs, "Old", 5).unwrap()["n"], 3);
        assert!(find_report(&rs, "Docs", 3).is_none());
    }
}
