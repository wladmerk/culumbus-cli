//! Веб-интерфейс: небольшой HTTP-сервер внутри демона (стандартная библиотека + httparse).
//! Страница и скрипты вшиты в бинарник (`web/`), данные отдаёт JSON API под `/api/`.
//!
//! Защита (интерфейс даёт доступ ко всем файлам Drive):
//! - слушает только адрес из `ui-listen` (по умолчанию 127.0.0.1);
//! - токен доступа в `~/.config/culumbus/ui-token` (0600): страница и API без него отвечают 401;
//!   `culumbus ui` открывает адрес с токеном, сервер ставит cookie (HttpOnly, SameSite=Strict) и убирает токен из адреса;
//! - заголовок Host должен быть из списка (localhost, 127.0.0.1, ::1 и `ui-hosts`): защита от DNS rebinding;
//! - запросы, меняющие состояние, требуют заголовок `X-Culumbus: 1`, а Origin (если есть) должен совпадать с Host.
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
    net::{IpAddr, SocketAddr, TcpListener, TcpStream},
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

const INDEX: &str = include_str!("../../web/index.html");
const CSS: &str = include_str!("../../web/app.css");
/// Скрипт интерфейса склеен из частей `web/js/` по порядку: все они лежат в одной области видимости (одно замыкание
/// открывается в первой части и закрывается в последней).
const JS: &str = concat!(
    include_str!("../../web/js/00-i18n.js"),
    include_str!("../../web/js/i18n-en.js"),
    include_str!("../../web/js/i18n-de.js"),
    include_str!("../../web/js/01-core.js"),
    include_str!("../../web/js/02-status.js"),
    include_str!("../../web/js/03-folders.js"),
    include_str!("../../web/js/04-redraw.js"),
    include_str!("../../web/js/05-journal.js"),
    include_str!("../../web/js/06-settings.js"),
    include_str!("../../web/js/07-connect.js"),
    include_str!("../../web/js/08-help.js"),
    include_str!("../../web/js/09-main.js"),
);
const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_HEAD: usize = 64 * 1024;

pub(crate) struct Ctx {
    pub shared: Shared,
    pub live: Arc<Live>,
    pub tx: Sender<Msg>,
    pub token: String,
    /// Файл базы и каталог настроек: передаются явно, чтобы тесты не зависели от переменных окружения.
    pub db: PathBuf,
    pub dir: PathBuf,
    /// Имена, на которые отвечает интерфейс (без порта): localhost, 127.0.0.1, ::1 и `ui-hosts`.
    pub hosts: Vec<String>,
    /// Построенное дерево Drive (пересобирается, когда меняется кеш листинга).
    /// Дерево Drive по аккаунтам (собирается из кеша листинга).
    pub tree: Mutex<HashMap<i64, Arc<TreeData>>>,
    /// Каталог данных (копии проигравшей стороны конфликтов лежат в `conflicts/`).
    pub data: PathBuf,
    /// Порт, на котором слушает интерфейс (на него Google возвращает пользователя после входа).
    pub port: u16,
    /// Вход в Google, начатый из интерфейса и ещё не завершённый.
    pub oauth: Mutex<Option<Pending>>,
    /// Итог последнего завершённого входа (`email`, `already_added`); сбрасывается при начале нового входа.
    /// Окно узнаёт о входе, завершённом в браузере (Google вернул пользователя на порт демона), из `GET /api/google`.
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

// ---- токен ----

pub fn token_path() -> Result<PathBuf, String> {
    Ok(config::dir()?.join("ui-token"))
}

/// Токен доступа: читает файл или создаёт новый (0600).
pub fn ensure_token() -> Result<String, String> {
    let p = token_path()?;
    if let Ok(t) = std::fs::read_to_string(&p) {
        let t = t.trim().to_string();
        if t.len() >= 32 {
            // файл мог быть создан вручную или прежней версией с широкими правами: токен даёт доступ ко всему Drive
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(&p).map_or(false, |m| m.permissions().mode() & 0o077 != 0) {
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
            }
            return Ok(t);
        }
    }
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| e.to_string())?;
    let t: String = b.iter().map(|x| format!("{x:02x}")).collect();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    f.write_all(t.as_bytes()).map_err(|e| e.to_string())?;
    Ok(t)
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

// ---- одноразовые коды входа ----

/// Срок жизни кода по умолчанию и пределы, секунды.
const CODE_TTL: u64 = 60;
const CODE_TTL_MAX: u64 = 900;
const CODES_KEPT: usize = 16;

/// Выданные и ещё не использованные коды входа (в памяти демона; после перезапуска пропадают).
static CODES: Mutex<Vec<(String, std::time::Instant)>> = Mutex::new(Vec::new());

/// Новый одноразовый код входа на `ttl` секунд (по умолчанию 60). Выдаётся только через сокет демона (права 0600).
pub fn issue_login_code(ttl: Option<u64>) -> Result<String, String> {
    let ttl = ttl.unwrap_or(CODE_TTL).clamp(10, CODE_TTL_MAX);
    issue_code_for(Duration::from_secs(ttl))
}

fn issue_code_for(ttl: Duration) -> Result<String, String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| e.to_string())?;
    let code: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let now = std::time::Instant::now();
    let mut v = CODES.lock().unwrap_or_else(|e| e.into_inner());
    v.retain(|(_, until)| *until > now);
    if v.len() >= CODES_KEPT {
        v.remove(0);
    }
    v.push((code.clone(), now + ttl));
    Ok(code)
}

/// Принимает код один раз: использованный или просроченный код не подходит.
fn take_login_code(code: &str) -> bool {
    let now = std::time::Instant::now();
    let mut v = CODES.lock().unwrap_or_else(|e| e.into_inner());
    v.retain(|(_, until)| *until > now);
    match v.iter().position(|(c, _)| ct_eq(c, code)) {
        Some(i) => {
            v.remove(i);
            true
        }
        None => false,
    }
}

/// Адрес входа в интерфейс с одноразовым кодом: код выдаёт работающий демон. `base`: `http://127.0.0.1:8484` и т. п.
pub fn login_url(base: &str, ttl: u64) -> Result<String, String> {
    let r = daemon::request(&json!({"cmd": "ui-code", "ttl": ttl}), Duration::from_secs(3))?;
    let code = r["code"].as_str().ok_or_else(|| r["error"].as_str().unwrap_or("the daemon gave no login code").to_string())?;
    Ok(format!("{}/?login={code}", base.trim_end_matches('/')))
}

// ---- проверки ----

/// Имя хоста из заголовка Host без порта (`[::1]:8484` -> `::1`).
fn host_name(h: &str) -> String {
    if let Some(rest) = h.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("").to_string();
    }
    h.rsplit_once(':').map_or(h, |(n, p)| if p.chars().all(|c| c.is_ascii_digit()) { n } else { h }).to_string()
}

fn host_ok(ctx: &Ctx, req: &Req) -> bool {
    req.headers.get("host").map_or(false, |h| {
        let n = host_name(h).to_ascii_lowercase();
        ctx.hosts.iter().any(|a| *a == n)
    })
}

fn cookie_token(req: &Req) -> Option<String> {
    let c = req.headers.get("cookie")?;
    c.split(';').filter_map(|p| p.trim().strip_prefix("culumbus=")).next().map(String::from)
}

fn authed(ctx: &Ctx, req: &Req) -> bool {
    let bearer = req.headers.get("authorization").and_then(|a| a.strip_prefix("Bearer ")).map(|s| s.trim().to_string());
    [cookie_token(req), bearer].into_iter().flatten().any(|t| ct_eq(&t, &ctx.token))
}

/// Запрос, меняющий состояние, пришёл со страницы интерфейса, а не со стороннего сайта.
fn csrf_ok(req: &Req) -> bool {
    if req.headers.get("x-culumbus").map(String::as_str) != Some("1") {
        return false;
    }
    match (req.headers.get("origin"), req.headers.get("host")) {
        (Some(o), Some(h)) => o.split("://").nth(1).map_or(false, |oh| oh.eq_ignore_ascii_case(h)),
        _ => true,
    }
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
    if ctx.live.is_paused() {
        return Ok(false);
    }
    let (rtx, rrx) = mpsc::channel();
    ctx.tx
        .send(Msg::Sync(CycleOpts { only, dry_run: false, allow_deletes }, rtx))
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

fn route(ctx: &Ctx, req: &Req) -> Resp {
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
            queue_sync(ctx, b["path"].as_str().map(String::from), b["allow_deletes"].as_bool().unwrap_or(false))?;
            Ok(json!({"ok": true, "queued": true}))
        })(),
        _ => return err(404, "no such endpoint"),
    };
    match r {
        Ok(v) => Resp::json(200, v),
        Err((s, m)) => err(s, &m),
    }
}

/// Обработка одного запроса (без сокетов: это удобно проверять тестами).
pub(crate) fn handle(ctx: &Ctx, req: &Req) -> (Resp, bool) {
    if !host_ok(ctx, req) {
        return (err(421, "unknown host name: add it with `culumbus config set ui-hosts <name>`"), false);
    }
    // статика без секретов: отдаётся и без токена (страница сама загрузится только с токеном)
    if req.method == "GET" {
        match req.path.as_str() {
            // без кеша: после обновления программы браузер сразу берёт новые страницу и скрипты
            "/app.css" | "/app.js" => {
                let (ct, body) = if req.path == "/app.css" { ("text/css; charset=utf-8", CSS) } else { ("text/javascript; charset=utf-8", JS) };
                let mut r = Resp::text(200, ct, body);
                r.headers.push(("Cache-Control".into(), "no-cache".into()));
                return (r, false);
            }
            _ => {}
        }
        // вход по одноразовому коду (`?login=`, его выдаёт демон по сокету) или по постоянному токену (`?token=`, прежний
        // способ: старые закладки и ссылки): ставим cookie и убираем параметр из адреса
        let by_code = req.query.get("login").map_or(false, |c| take_login_code(c));
        let by_token = req.query.get("token").map_or(false, |t| ct_eq(t, &ctx.token));
        if by_code || by_token {
            let cookie = format!("culumbus={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000", ctx.token);
            let mut rest: Vec<String> = req.query.iter().filter(|(k, _)| *k != "token" && *k != "login").map(|(k, v)| format!("{}={}", pct_encode(k), pct_encode(v))).collect();
            rest.sort();
            let path = pct_encode_path(&req.path);
            let to = if rest.is_empty() { path } else { format!("{path}?{}", rest.join("&")) };
            return (Resp::redirect(&to, Some(cookie)), false);
        }
    }
    // Google вернул пользователя на этот адрес после входа: подлинность проверяет `state`, cookie не нужна
    // (вход мог быть начат в одном браузере, а закончен в другом)
    if req.method == "GET" && req.path == "/" && (req.query.contains_key("code") || req.query.contains_key("error")) {
        let r = match parse_redirect(&format!("?{}", req.query.iter().map(|(k, v)| format!("{}={}", pct_encode(k), pct_encode(v))).collect::<Vec<_>>().join("&"))) {
            Ok((code, state)) => finish_login(ctx, &code, &state, true).map_err(|(_, m)| m),
            Err(m) => Err(m),
        };
        let to = match r {
            Ok(o) if o.already_added => format!("/#/connect?error={}", pct_encode(&already_added_text(&o.email))),
            Ok(_) => "/#/connect?done=1".to_string(),
            Err(m) => format!("/#/connect?error={}", pct_encode(&m)),
        };
        return (Resp::redirect(&to, None), false);
    }
    let ok = authed(ctx, req);
    if req.path.starts_with("/api/") {
        if !ok {
            return (err(401, "not signed in: open the interface with `culumbus ui`"), false);
        }
        if req.method != "GET" && !csrf_ok(req) {
            return (err(403, "bad request origin"), false);
        }
        return (route(ctx, req), false);
    }
    if req.method == "GET" && (req.path == "/" || req.path == "/index.html") {
        return if ok {
            let mut r = Resp::text(200, "text/html; charset=utf-8", INDEX);
            r.headers.push(("Cache-Control".into(), "no-cache".into()));
            (r, true)
        } else {
            (
                Resp::text(
                    401,
                    "text/html; charset=utf-8",
                    "<!doctype html><meta charset=utf-8><title>culumbus</title><body style=\"font-family:system-ui;max-width:34rem;margin:4rem auto;padding:0 1rem\"><h1>culumbus</h1><p>Нужна свежая ссылка входа (она одноразовая и действует недолго). Выполните на этом компьютере:</p><pre>culumbus ui</pre><p>Команда откроет интерфейс.</p></body>",
                ),
                true,
            )
        };
    }
    (err(404, "not found"), false)
}

fn serve(mut stream: TcpStream, ctx: Arc<Ctx>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
    match read_request(&mut stream) {
        Ok(req) => {
            let (resp, page) = handle(&ctx, &req);
            write_response(&mut stream, &resp, page);
        }
        Err((s, m)) => write_response(&mut stream, &err(s, &m), false),
    }
}

/// Имена, на которые отвечает интерфейс: локальные и из `ui-hosts`.
pub fn allowed_hosts(extra: &str) -> Vec<String> {
    let mut v: Vec<String> = ["localhost", "127.0.0.1", "::1"].iter().map(|s| s.to_string()).collect();
    v.extend(extra.split(',').map(|h| host_name(h.trim()).to_ascii_lowercase()).filter(|h| !h.is_empty()));
    v
}

/// Сокет окна: тот же JSON-API, что и на TCP, но без cookie, токена и проверок host/csrf. Защита одна: права сокета 0600
/// (на него может подключиться только тот же пользователь). Всё, кроме `/api/...`, здесь не отдаётся.
pub(crate) fn handle_unix(ctx: &Ctx, req: &Req) -> Resp {
    if req.path.starts_with("/api/") {
        return route(ctx, req);
    }
    err(404, "not found")
}

fn serve_unix(mut stream: std::os::unix::net::UnixStream, ctx: Arc<Ctx>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
    match read_request(&mut stream) {
        Ok(req) => write_response(&mut stream, &handle_unix(&ctx, &req), false),
        Err((s, m)) => write_response(&mut stream, &err(s, &m), false),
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

/// Запустить сервер в отдельном потоке. Возвращает адрес, на котором он слушает (порт 0: любой свободный, для тестов).
pub(crate) fn start(ctx: Arc<Ctx>, listen: IpAddr, port: u16) -> Result<SocketAddr, String> {
    let l = TcpListener::bind((listen, port)).map_err(|e| format!("{listen}:{port}: {e}"))?;
    let addr = l.local_addr().map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let c = ctx.clone();
            std::thread::spawn(move || serve(s, c));
        }
    });
    Ok(addr)
}

