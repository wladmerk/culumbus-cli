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
    // stops of links that are gone or changed are dropped; the root-files link ("/") counts as a link
    let mut every = links.clone();
    every.extend(config::root_files_links(&conn).map_err(|e| (500, e))?);
    ctx.live.guards_retain(&every);
    // an account that is signed out (no token) or needs a new login cannot sync: its stops are not shown as actionable
    let usable: Vec<i64> = config::accounts(&conn).unwrap_or_default().iter().filter(|a| a.state != "needs_reauth" && config::has_token_in(&ctx.dir, a.id)).map(|a| a.id).collect();
    let guards: Vec<Value> = ctx.live.guards_json().into_iter().filter(|g| g["account"].as_i64().map_or(false, |a| usable.contains(&a))).collect();
    st["guards"] = json!(guards);
    // links waiting for the user's answer because a folder is gone (both / local / cloud)
    let missing: Vec<Value> = ctx.live.missing_json().into_iter().filter(|g| g["account"].as_i64().map_or(false, |a| usable.contains(&a))).collect();
    st["missing"] = json!(missing);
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

/// Создаёт обращение через `gh`: только по нажатию кнопки. Если окно прислало `body` (и `title`), уходит именно этот текст,
/// заново очищенный от секретов; без `body` отчёт собирается заново, как раньше. Обращение публичное (репозиторий открытый).
pub(super) fn api_report_submit(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let conn = db(ctx)?;
    let r = submit_report(&conn, &b, || daemon::status_json(&ctx.shared, &ctx.live))?;
    let url = crate::report::submit_gh(&r).map_err(|e| (502, e))?;
    Ok(json!({"ok": true, "url": url}))
}

/// A string field of a JSON object: absent gives "", any other type (including null) is a 400.
fn str_field<'a>(b: &'a Value, key: &str) -> Result<&'a str, (u16, String)> {
    match b.get(key) {
        None => Ok(""),
        Some(Value::String(t)) => Ok(t.as_str()),
        Some(_) => Err((400, format!("{key}: string"))),
    }
}

/// The report to publish: the submitted text (scrubbed again, limited) when `body` is present, otherwise (legacy
/// form, only for an object without a `body` key) a fresh build. Anything else is a 400.
fn submit_report(conn: &rusqlite::Connection, b: &Value, status: impl FnOnce() -> Value) -> Result<crate::report::Report, (u16, String)> {
    use crate::report::{SUBMIT_BODY_MAX, SUBMIT_TITLE_MAX};
    let obj = b.as_object().ok_or((400, "body must be a JSON object".to_string()))?;
    if obj.contains_key("body") {
        let body = str_field(b, "body")?;
        let title = str_field(b, "title")?;
        return crate::report::prepare_submitted(conn, title, body).map_err(|e| (400, e));
    }
    let title = str_field(b, "title")?;
    let note = str_field(b, "note")?;
    let with_paths = match obj.get("with_paths") {
        None => false,
        Some(Value::Bool(v)) => *v,
        Some(_) => return Err((400, "with_paths: boolean".into())),
    };
    if title.chars().count() > SUBMIT_TITLE_MAX {
        return Err((400, format!("title is longer than {SUBMIT_TITLE_MAX} characters")));
    }
    if note.chars().count() > SUBMIT_BODY_MAX {
        return Err((400, format!("note is longer than {SUBMIT_BODY_MAX} characters")));
    }
    let st = status();
    let r = crate::report::build(conn, Some(&st), title, note, with_paths);
    crate::report::check_limits(&r).map_err(|e| (400, e))?;
    Ok(r)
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
        m.insert(k.to_string(), json!({"value": value, "help": help, "set": config::is_set(&conn, k)}));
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
    fn submit_sends_given_text_scrubbed_and_limits_length() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        let no_status = || -> Value { panic!("must not rebuild when body is given") };
        let r = submit_report(&c, &json!({"title": "T", "body": "my text ya29.A0AbCdEf_ghij tail"}), no_status).unwrap();
        assert_eq!((r.title.as_str(), r.body.contains("my text") && r.body.contains("tail")), ("T", true));
        assert!(!r.body.contains("ya29"), "{}", r.body);
        let long = "x ".repeat(crate::report::SUBMIT_BODY_MAX);
        assert_eq!(submit_report(&c, &json!({"title": "T", "body": long}), no_status).unwrap_err().0, 400);
        let long_t = "t".repeat(crate::report::SUBMIT_TITLE_MAX + 1);
        assert_eq!(submit_report(&c, &json!({"title": long_t, "body": "b"}), no_status).unwrap_err().0, 400);
        assert_eq!(submit_report(&c, &json!({"body": " "}), no_status).unwrap_err().0, 400);
        assert_eq!(submit_report(&c, &json!({"body": 5}), no_status).unwrap_err().0, 400);
        for bad in [json!({"body": null}), json!({"body": null, "note": "x"}), json!({"body": ["a"]}), json!([]), json!(null), json!(7), json!("s"), json!({"body": "b", "title": 3}), json!({"body": "b", "title": null})] {
            assert_eq!(submit_report(&c, &bad, no_status).unwrap_err().0, 400, "{bad}");
        }
        // legacy form: wrong field types are errors, not defaults
        let st = || -> Value { panic!("must fail before building") };
        for bad in [json!({"title": 1}), json!({"note": []}), json!({"with_paths": "yes"}), json!({"note": null}), json!({"with_paths": 1})] {
            assert_eq!(submit_report(&c, &bad, st).unwrap_err().0, 400, "{bad}");
        }
        // legacy limits: before the build and on the result
        assert_eq!(submit_report(&c, &json!({"title": "t".repeat(crate::report::SUBMIT_TITLE_MAX + 1)}), st).unwrap_err().0, 400);
        assert_eq!(submit_report(&c, &json!({"note": "n".repeat(crate::report::SUBMIT_BODY_MAX + 1)}), st).unwrap_err().0, 400);
        let big = "ghp_x ".repeat(crate::report::SUBMIT_BODY_MAX / 6 - 100);
        assert_eq!(submit_report(&c, &json!({"note": big}), || json!({"state": "idle"})).unwrap_err().0, 400);
        // multibyte body within the character limit is accepted
        assert!(submit_report(&c, &json!({"body": "ж".repeat(crate::report::SUBMIT_BODY_MAX)}), no_status).is_ok());
        // body given as a string, but the object also has legacy fields: body wins
        assert!(submit_report(&c, &json!({"body": "b", "note": 5}), no_status).is_ok());
        // legacy form without body: rebuilt on the server
        let r = submit_report(&c, &json!({"note": "legacy note"}), || json!({"state": "idle", "passes": 0})).unwrap();
        assert!(r.body.contains("legacy note"));
    }

    #[test]
    fn reports_match_by_account_too() {
        let rs = vec![json!({"link": "Docs", "account": 1, "n": 1}), json!({"link": "Docs", "account": 2, "n": 2}), json!({"link": "Old", "n": 3})];
        assert_eq!(find_report(&rs, "Docs", 2).unwrap()["n"], 2);
        assert_eq!(find_report(&rs, "Docs", 1).unwrap()["n"], 1);
        assert_eq!(find_report(&rs, "Old", 5).unwrap()["n"], 3);
        assert!(find_report(&rs, "Docs", 3).is_none());
    }
}
