//! API окна: JSON по unix-сокету демона (`culumbus-ui.sock`, права 0600) и вход в Google.
//! Постоянного TCP-сервера и веб-страницы нет (решение владельца): демон не слушает ни одного TCP-порта.
//! На время входа в Google открывается временный порт (`google::sign_in_listener`), он закрывается по окончании входа.
//! Защита одна: права сокета 0600, подключиться может только тот же пользователь.
use crate::{
    cache, config,
    daemon::{self, Msg, Shared},
    events, state,
    sync::{CycleOpts, Live},
    tree,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::PathBuf,
    sync::{mpsc, mpsc::Sender, Arc, Mutex},
    time::Duration,
};

mod conflicts;
mod fs;
mod google;
mod http;
mod links;
mod status;
#[cfg(test)]
mod tests;
mod drive_tree;

pub use google::parse_redirect;
use {conflicts::*, fs::*, google::*, http::*, links::*, status::*, drive_tree::*};

const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_HEAD: usize = 64 * 1024;

pub(crate) struct Ctx {
    pub shared: Shared,
    pub live: Arc<Live>,
    pub tx: Sender<Msg>,
    /// Файл базы и каталог настроек: передаются явно, чтобы тесты не зависели от переменных окружения.
    pub db: PathBuf,
    pub dir: PathBuf,
    /// Дерево Drive по аккаунтам (собирается из кеша листинга).
    pub tree: Mutex<HashMap<i64, Arc<TreeData>>>,
    /// Каталог данных (копии проигравшей стороны конфликтов лежат в `conflicts/`).
    pub data: PathBuf,
    /// Вход в Google, начатый из окна и ещё не завершённый (его порт открыт только на время входа).
    pub oauth: Mutex<Option<Pending>>,
    /// Итог последнего завершённого входа (`email`, `already_added`); сбрасывается при начале нового входа.
    /// Окно узнаёт о входе, завершённом в браузере (Google вернул пользователя на временный порт входа), из `GET /api/google`.
    pub login_result: Mutex<Option<Value>>,
    /// Номер последней попытки входа (увеличивается на каждом `login/start`, с 0). Окно принимает итог только своей попытки.
    pub login_seq: Mutex<u64>,
}

pub(crate) struct Pending {
    verifier: String,
    state: String,
    redirect: String,
    /// Вход начат как «добавить аккаунт» (тот же аккаунт в итоге = «уже подключён»).
    add: bool,
    /// Номер попытки (см. `Ctx::login_seq`), попадает в `login_result`.
    attempt: u64,
    at: std::time::Instant,
}


fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}
// ---- данные ----

fn db(ctx: &Ctx) -> Result<rusqlite::Connection, (u16, String)> {
    state::open_db(&ctx.db.to_string_lossy()).map_err(|e| (500, e))
}


fn body_json(req: &Req) -> Result<Value, (u16, String)> {
    if req.body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&req.body).map_err(|e| (400, format!("bad JSON: {e}")))
}

/// Поставить проход в очередь (если не пауза); ответа не ждём, ход виден в `progress`.
fn queue_sync(ctx: &Ctx, only: Option<String>, allow_deletes: bool) -> Result<bool, (u16, String)> {
    queue_cycle(ctx, CycleOpts { only, dry_run: false, allow_deletes, allow_max: None, account: None })
}

fn queue_cycle(ctx: &Ctx, opts: CycleOpts) -> Result<bool, (u16, String)> {
    if ctx.live.is_paused() {
        return Ok(false);
    }
    let (rtx, rrx) = mpsc::channel();
    ctx.tx
        .send(Msg::Sync(opts, rtx))
        .map_err(|_| (500, "daemon is stopping".to_string()))?;
    std::thread::spawn(move || {
        let _ = rrx.recv_timeout(Duration::from_secs(3600));
    });
    Ok(true)
}

/// Аккаунт из тела запроса (`account`: номер, метка, почта или облако) или из строки запроса. Не указан: единственный.
fn acc_arg(conn: &rusqlite::Connection, v: Option<&Value>) -> Result<i64, (u16, String)> {
    let arg = match v {
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::String(s)) => Some(s.clone()),
        None | Some(Value::Null) => None,
        Some(_) => return Err((400, "account: number or string".to_string())),
    };
    config::resolve_account(conn, arg.as_deref()).map_err(|e| (400, e))
}

fn acc_query(conn: &rusqlite::Connection, req: &Req) -> Result<i64, (u16, String)> {
    config::resolve_account(conn, req.query.get("account").map(String::as_str)).map_err(|e| (400, e))
}

/// Аккаунт связи по пути Drive: указан явно, иначе единственный, иначе тот, у кого такая связь одна.
fn acc_for_path(conn: &rusqlite::Connection, b: &Value, dp: &str) -> Result<i64, (u16, String)> {
    if b.get("account").map_or(false, |v| !v.is_null()) {
        return acc_arg(conn, b.get("account"));
    }
    config::locate_in(conn, None, dp).map(|(l, _)| l.account_id).or_else(|_| acc_arg(conn, None)).map_err(|(c, e)| (c, e))
}

fn req_path(b: &Value, key: &str) -> Result<String, (u16, String)> {
    config::normalize_drive_path(b[key].as_str().unwrap_or("")).map_err(|e| (400, e))
}

fn route(ctx: &Arc<Ctx>, req: &Req) -> Resp {
    let r: Result<Value, (u16, String)> = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/status") => api_status(ctx),
        ("GET", "/api/log") => api_log(ctx, req),
        ("GET", "/api/settings") => api_settings(ctx, req),
        ("GET", "/api/tree") => api_tree(ctx, req),
        ("GET", "/api/google") => api_google(ctx),
        ("POST", "/api/google/client") => api_google_client(ctx, req),
        ("POST", "/api/google/login/start") => api_google_start(ctx, req),
        ("POST", "/api/google/login/finish") => api_google_finish(ctx, req),
        ("POST", "/api/google/logout") => api_google_logout(ctx, req),
        ("GET", "/api/ignore") => api_ignore(ctx),
        ("GET", "/api/ignore/check") => api_ignore_check(ctx, req),
        ("GET", "/api/conflicts") => api_conflicts(ctx),
        ("POST", "/api/conflicts/clear") => api_conflicts_clear(ctx),
        ("POST", "/api/conflicts/restore") => api_conflict_restore(ctx, req),
        ("POST", "/api/conflicts/resolve") => api_conflict_resolve(ctx, req),
        ("POST", "/api/log/clear") => api_log_clear(ctx, req),
        ("POST", "/api/report") => api_report(ctx, req),
        ("POST", "/api/crash/dismiss") => api_crash_dismiss(),
        ("POST", "/api/open-url") => (|| {
            let u = body_json(req)?["url"].as_str().unwrap_or("").to_string();
            crate::desktop::open_url(&u).map_err(|e| (502, e))?;
            Ok(json!({"ok": true}))
        })(),
        ("POST", "/api/report/submit") => api_report_submit(ctx, req),
        ("POST", "/api/report/save") => (|| {
            let t = body_json(req)?["text"].as_str().unwrap_or("").to_string();
            if t.trim().is_empty() {
                return Err((400, "пустой отчёт".to_string()));
            }
            let p = crate::desktop::save_report(&t).map_err(|e| (500, e))?;
            Ok(json!({"ok": true, "path": p.to_string_lossy()}))
        })(),
        ("GET", "/api/autostart") => Ok(json!({"ok": true, "enabled": crate::desktop::autostart_enabled()})),
        ("POST", "/api/autostart") => (|| {
            let on = body_json(req)?["enabled"].as_bool().ok_or((400, "enabled: true or false".to_string()))?;
            crate::desktop::set_autostart(on).map_err(|e| (500, e))?;
            Ok(json!({"ok": true, "enabled": crate::desktop::autostart_enabled()}))
        })(),
        ("GET", "/api/fs") => api_fs(req),
        ("POST", "/api/fs/mkdir") => api_fs_mkdir(req),
        ("POST", "/api/ignore") => (|| {
            let p = body_json(req)?["pattern"].as_str().unwrap_or("").to_string();
            let added = config::add_ignore(&db(ctx)?, &p).map_err(|e| (400, e))?;
            Ok(json!({"ok": true, "added": added}))
        })(),
        ("POST", "/api/ignore/remove") => (|| {
            let p = body_json(req)?["pattern"].as_str().unwrap_or("").to_string();
            if !config::remove_ignore(&db(ctx)?, &p).map_err(|e| (500, e))? {
                return Err((404, format!("no rule `{}`", p.trim())));
            }
            Ok(json!({"ok": true, "removed": p.trim()}))
        })(),
        ("POST", "/api/rootfiles") => api_root_files(ctx, req),
        ("POST", "/api/links") => api_link_add(ctx, req),
        ("POST", "/api/links/remove") => api_link_remove(ctx, req),
        ("POST", "/api/links/restore") => api_link_restore(ctx, req),
        ("POST", "/api/files/select") => api_file_select(ctx, req),
        ("POST", "/api/files/select-all") => api_files_select_all(ctx, req),
        ("POST", "/api/exclude") => api_exclude(ctx, req),
        ("POST", "/api/include") => api_include(ctx, req),
        ("POST", "/api/settings") => (|| {
            let b = body_json(req)?;
            let (k, v) = (b["key"].as_str().unwrap_or(""), b["value"].as_str().unwrap_or(""));
            let conn = db(ctx)?;
            let mut root_files_off = false;
            let v = if k == "root" {
                // Before the first sign-in there are no accounts: the root is the global one, as before.
                if config::accounts(&conn).map_err(|e| (500, e))?.is_empty() {
                    config::set(&conn, k, v).map_err(|e| (400, e))?
                } else {
                    // With accounts the root always belongs to one of them (never the shared value silently).
                    if !v.is_empty() && !v.starts_with('/') {
                        return Err((400, "root: absolute path required".to_string()));
                    }
                    let acc = acc_arg(&conn, b.get("account"))?;
                    let (nv, off) = config::set_root_for_ex(&conn, acc, v).map_err(|e| (400, e))?;
                    root_files_off = off;
                    nv
                }
            } else {
                config::set(&conn, k, v).map_err(|e| (400, e))?
            };
            if k == "tray" {
                crate::tray::apply(v == "on");
            }
            let mut out = json!({"ok": true, "key": k, "value": v});
            if root_files_off {
                out["root_files_off"] = json!(true);
            }
            Ok(out)
        })(),
        ("POST", "/api/pause") | ("POST", "/api/resume") => (|| {
            let cmd = if req.path.ends_with("pause") { "pause" } else { "resume" };
            // A body with `account` pauses only that account; otherwise the global pause as before.
            let b = body_json(req)?;
            if b.get("account").map_or(false, |v| !v.is_null()) {
                let conn = db(ctx)?;
                let acc = acc_arg(&conn, b.get("account"))?;
                let paused = cmd == "pause";
                config::set_account_paused(&conn, acc, paused).map_err(|e| (400, e))?;
                if !paused {
                    // Wake the daemon now, as the global resume does.
                    let _ = ctx.tx.send(Msg::DiskEvent);
                }
                return Ok(json!({"ok": true, "paused": paused, "account": acc}));
            }
            Ok(daemon::direct(cmd, &ctx.shared, &ctx.live, &ctx.tx).unwrap_or(json!({"ok": false})))
        })(),
        ("POST", "/api/sync") => (|| {
            if ctx.live.is_paused() {
                return Err((409, "synchronization is paused".to_string()));
            }
            let b = body_json(req)?;
            // Optional `account` narrows the pass to that account's links (one path may exist in several accounts).
            let account = if b.get("account").map_or(false, |v| !v.is_null()) {
                Some(acc_arg(&db(ctx)?, b.get("account"))?)
            } else {
                None
            };
            queue_cycle(
                ctx,
                CycleOpts {
                    only: b["path"].as_str().map(String::from),
                    dry_run: false,
                    allow_deletes: b["allow_deletes"].as_bool().unwrap_or(false),
                    allow_max: b["allow_max_deletes"].as_u64().map(|n| n as usize),
                    account,
                },
            )?;
            Ok(json!({"ok": true, "queued": true}))
        })(),
        _ => return err(404, "no such endpoint"),
    };
    match r {
        Ok(v) => Resp::json(200, v),
        Err((s, m)) => err(s, &m),
    }
}

/// Сокет окна: JSON-API (`/api/...`). Защита: права сокета 0600 (подключиться может только тот же пользователь).
/// Всё, что не `/api/...`, отвечает 404: страниц демон не отдаёт.
pub(crate) fn handle_unix(ctx: &Arc<Ctx>, req: &Req) -> Resp {
    if req.path.starts_with("/api/") {
        return route(ctx, req);
    }
    err(404, "not found")
}

fn serve_unix(mut stream: std::os::unix::net::UnixStream, ctx: Arc<Ctx>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
    match read_request(&mut stream) {
        Ok(req) => write_response(&mut stream, &handle_unix(&ctx, &req)),
        Err((s, m)) => write_response(&mut stream, &err(s, &m)),
    }
}

/// Слушать сокет окна (см. `handle_unix`). Старый файл убирается, если на него никто не отвечает; если отвечает другой
/// демон, это ошибка. Вызывается из демона; при остановке файл удаляет сам демон.
pub(crate) fn start_unix(ctx: Arc<Ctx>, path: &std::path::Path) -> Result<(), String> {
    use std::os::unix::{fs::PermissionsExt, net::{UnixListener, UnixStream}};
    if path.symlink_metadata().is_ok() {
        if UnixStream::connect(path).is_ok() {
            return Err(format!("another daemon already listens on {}", path.display()));
        }
        let _ = std::fs::remove_file(path);
    }
    // права сразу при создании (umask 0177), затем явно 0600: как у основного сокета демона
    // SAFETY: umask только меняет маску процесса и возвращает прежнюю.
    let old = unsafe { libc::umask(0o177) };
    let bound = UnixListener::bind(path);
    unsafe { libc::umask(old) };
    let l = bound.map_err(|e| format!("{}: {e}", path.display()))?;
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        let _ = std::fs::remove_file(path);
        return Err(e.to_string());
    }
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let c = ctx.clone();
            std::thread::spawn(move || serve_unix(s, c));
        }
    });
    Ok(())
}
