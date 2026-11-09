//! Веб-интерфейс: небольшой HTTP-сервер внутри демона (стандартная библиотека + httparse).
//! Страница и скрипты вшиты в бинарник (`web/`), данные отдаёт JSON API под `/api/`.
//!
//! Защита (интерфейс даёт доступ ко всем файлам Drive):
//! - слушает только адрес из `ui-listen` (по умолчанию 127.0.0.1);
//! - токен доступа в `~/.config/gdsync/ui-token` (0600): страница и API без него отвечают 401;
//!   `gdsync ui` открывает адрес с токеном, сервер ставит cookie (HttpOnly, SameSite=Strict) и убирает токен из адреса;
//! - заголовок Host должен быть из списка (localhost, 127.0.0.1, ::1 и `ui-hosts`): защита от DNS rebinding;
//! - запросы, меняющие состояние, требуют заголовок `X-GDSync: 1`, а Origin (если есть) должен совпадать с Host.
use crate::{
    config,
    daemon::{self, Msg, Shared},
    events, state,
    sync::{CycleOpts, Live},
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{IpAddr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{mpsc, mpsc::Sender, Arc},
    time::Duration,
};

const INDEX: &str = include_str!("../web/index.html");
const CSS: &str = include_str!("../web/app.css");
const JS: &str = include_str!("../web/app.js");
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

// ---- HTTP ----

pub(crate) struct Req {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

pub(crate) struct Resp {
    pub status: u16,
    pub ctype: &'static str,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
}

impl Resp {
    fn json(status: u16, v: Value) -> Resp {
        Resp { status, ctype: "application/json; charset=utf-8", body: v.to_string().into_bytes(), headers: vec![("Cache-Control".into(), "no-store".into())] }
    }
    fn text(status: u16, ctype: &'static str, body: &str) -> Resp {
        Resp { status, ctype, body: body.as_bytes().to_vec(), headers: vec![] }
    }
    fn redirect(to: &str, cookie: Option<String>) -> Resp {
        let mut h = vec![("Location".to_string(), to.to_string())];
        if let Some(c) = cookie {
            h.push(("Set-Cookie".into(), c));
        }
        Resp { status: 302, ctype: "text/plain", body: vec![], headers: h }
    }
}

fn err(status: u16, msg: &str) -> Resp {
    Resp::json(status, json!({"ok": false, "error": msg}))
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() + 0 && b.len() >= i + 3 => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(q: &str) -> HashMap<String, String> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (pct_decode(k), pct_decode(v)),
            None => (pct_decode(p), String::new()),
        })
        .collect()
}

fn read_request(stream: &mut TcpStream) -> Result<Req, (u16, String)> {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    loop {
        let n = stream.read(&mut tmp).map_err(|e| (400, e.to_string()))?;
        if n == 0 {
            return Err((400, "connection closed".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
        let mut hs = [httparse::EMPTY_HEADER; 64];
        let mut r = httparse::Request::new(&mut hs);
        match r.parse(&buf) {
            Ok(httparse::Status::Complete(head)) => {
                let method = r.method.unwrap_or("").to_string();
                let target = r.path.unwrap_or("/").to_string();
                let headers: HashMap<String, String> = r
                    .headers
                    .iter()
                    .map(|h| (h.name.to_ascii_lowercase(), String::from_utf8_lossy(h.value).trim().to_string()))
                    .collect();
                let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                if len > MAX_BODY {
                    return Err((413, "body too large".into()));
                }
                let mut body = buf[head..].to_vec();
                while body.len() < len {
                    let n = stream.read(&mut tmp).map_err(|e| (400, e.to_string()))?;
                    if n == 0 {
                        return Err((400, "body cut short".into()));
                    }
                    body.extend_from_slice(&tmp[..n]);
                }
                body.truncate(len);
                let (path, query) = match target.split_once('?') {
                    Some((p, q)) => (pct_decode(p), parse_query(q)),
                    None => (pct_decode(&target), HashMap::new()),
                };
                return Ok(Req { method, path, query, headers, body });
            }
            Ok(httparse::Status::Partial) => {
                if buf.len() > MAX_HEAD {
                    return Err((431, "headers too large".into()));
                }
            }
            Err(e) => return Err((400, e.to_string())),
        }
    }
}

fn write_response(stream: &mut TcpStream, r: &Resp, is_page: bool) {
    let reason = match r.status {
        200 => "OK",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        421 => "Misdirected Request",
        _ => "Error",
    };
    let mut head = format!("HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n", r.status, r.ctype, r.body.len());
    head.push_str("X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n");
    if is_page {
        head.push_str("Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'\r\n");
    }
    for (k, v) in &r.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&r.body);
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
    c.split(';').filter_map(|p| p.trim().strip_prefix("gdsync=")).next().map(String::from)
}

fn authed(ctx: &Ctx, req: &Req) -> bool {
    let bearer = req.headers.get("authorization").and_then(|a| a.strip_prefix("Bearer ")).map(|s| s.trim().to_string());
    [cookie_token(req), bearer].into_iter().flatten().any(|t| ct_eq(&t, &ctx.token))
}

/// Запрос, меняющий состояние, пришёл со страницы интерфейса, а не со стороннего сайта.
fn csrf_ok(req: &Req) -> bool {
    if req.headers.get("x-gdsync").map(String::as_str) != Some("1") {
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

fn disk_free(path: &str) -> Option<u64> {
    let c = std::ffi::CString::new(path).ok()?;
    // SAFETY: statvfs пишет только в переданную структуру; нулевое начальное значение допустимо.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
    }
}

fn body_json(req: &Req) -> Result<Value, (u16, String)> {
    if req.body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&req.body).map_err(|e| (400, format!("bad JSON: {e}")))
}

fn api_status(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let mut st = daemon::status_json(&daemon::lock(&ctx.shared), &ctx.live);
    let reports: Vec<Value> = st["last_pass"]["result"]["reports"].as_array().cloned().unwrap_or_default();
    let links = config::links(&conn).map_err(|e| (500, e))?;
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
        let report = reports.iter().find(|r| r["link"] == l.drive_path.as_str()).cloned();
        rows.push(json!({"id": l.id, "drive_path": l.drive_path, "local_dir": l.local_dir, "items": items, "size": size,
                         "excluded": excluded, "last": report}));
    }
    let email: Option<String> = conn.query_row("SELECT email FROM accounts WHERE id=1", [], |r| r.get(0)).ok();
    let signed_in = ctx.dir.join("token.json").exists();
    let free = links.first().and_then(|l| disk_free(&l.local_dir));
    st["ok"] = json!(true);
    st["links_list"] = json!(rows);
    st["totals"] = json!({"links": links.len(), "items": items_total, "size": size_total, "disk_free": free});
    st["account"] = json!({"signed_in": signed_in, "email": email, "client": ctx.dir.join("client.json").exists()});
    st["settings"] = json!({"conflict": config::get(&conn, "conflict").ok(), "poll_interval": config::get(&conn, "poll-interval").ok(),
                            "root": config::get(&conn, "root").ok()});
    Ok(st)
}

fn api_log(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let f = events::Filter {
        link: req.query.get("link").filter(|s| !s.is_empty()).cloned(),
        kind: req.query.get("kind").filter(|s| !s.is_empty()).cloned(),
        problems: req.query.get("problems").map_or(false, |v| v == "1"),
        before_id: req.query.get("before").and_then(|v| v.parse().ok()),
    };
    let limit = req.query.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(50).clamp(1, 500);
    let rows = events::list(&conn, &f, limit).map_err(|e| (500, e))?;
    let next = if rows.len() == limit { rows.last().map(|(id, _)| *id) } else { None };
    Ok(json!({"ok": true, "events": rows.iter().map(|(id, e)| e.to_json(*id)).collect::<Vec<_>>(), "next": next}))
}

fn api_settings(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let mut m = serde_json::Map::new();
    for (k, _, help) in config::KEYS {
        m.insert(k.to_string(), json!({"value": config::get(&conn, k).unwrap_or_default(), "help": help}));
    }
    Ok(json!({"ok": true, "settings": m}))
}

fn route(ctx: &Ctx, req: &Req) -> Resp {
    let r: Result<Value, (u16, String)> = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/status") => api_status(ctx),
        ("GET", "/api/log") => api_log(ctx, req),
        ("GET", "/api/settings") => api_settings(ctx),
        ("POST", "/api/settings") => (|| {
            let b = body_json(req)?;
            let (k, v) = (b["key"].as_str().unwrap_or(""), b["value"].as_str().unwrap_or(""));
            let conn = db(ctx)?;
            let v = config::set(&conn, k, v).map_err(|e| (400, e))?;
            Ok(json!({"ok": true, "key": k, "value": v}))
        })(),
        ("POST", "/api/pause") | ("POST", "/api/resume") => {
            let cmd = if req.path.ends_with("pause") { "pause" } else { "resume" };
            Ok(daemon::direct(cmd, &ctx.shared, &ctx.live, &ctx.tx).unwrap_or(json!({"ok": false})))
        }
        ("POST", "/api/sync") => (|| {
            if ctx.live.is_paused() {
                return Err((409, "synchronization is paused".to_string()));
            }
            let b = body_json(req)?;
            let c = CycleOpts {
                only: b["path"].as_str().map(String::from),
                dry_run: false,
                allow_deletes: b["allow_deletes"].as_bool().unwrap_or(false),
            };
            let (rtx, rrx) = mpsc::channel();
            ctx.tx.send(Msg::Sync(c, rtx)).map_err(|_| (500, "daemon is stopping".to_string()))?;
            // ответа прохода не ждём: ход виден в `progress` состояния
            std::thread::spawn(move || {
                let _ = rrx.recv_timeout(Duration::from_secs(3600));
            });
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
        return (err(421, "unknown host name: add it with `gdsync config set ui-hosts <name>`"), false);
    }
    // статика без секретов: отдаётся и без токена (страница сама загрузится только с токеном)
    if req.method == "GET" {
        match req.path.as_str() {
            "/app.css" => return (Resp::text(200, "text/css; charset=utf-8", CSS), false),
            "/app.js" => return (Resp::text(200, "text/javascript; charset=utf-8", JS), false),
            _ => {}
        }
        // вход по ссылке с токеном: ставим cookie и убираем токен из адреса
        if let Some(t) = req.query.get("token") {
            if ct_eq(t, &ctx.token) {
                let cookie = format!("gdsync={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000", ctx.token);
                let mut rest: Vec<String> = req.query.iter().filter(|(k, _)| *k != "token").map(|(k, v)| format!("{k}={v}")).collect();
                rest.sort();
                let to = if rest.is_empty() { req.path.clone() } else { format!("{}?{}", req.path, rest.join("&")) };
                return (Resp::redirect(&to, Some(cookie)), false);
            }
        }
    }
    let ok = authed(ctx, req);
    if req.path.starts_with("/api/") {
        if !ok {
            return (err(401, "not signed in: open the interface with `gdsync ui`"), false);
        }
        if req.method != "GET" && !csrf_ok(req) {
            return (err(403, "bad request origin"), false);
        }
        return (route(ctx, req), false);
    }
    if req.method == "GET" && (req.path == "/" || req.path == "/index.html") {
        return if ok {
            (Resp::text(200, "text/html; charset=utf-8", INDEX), true)
        } else {
            (
                Resp::text(
                    401,
                    "text/html; charset=utf-8",
                    "<!doctype html><meta charset=utf-8><title>gdsync</title><body style=\"font-family:system-ui;max-width:34rem;margin:4rem auto;padding:0 1rem\"><h1>gdsync</h1><p>Нужна ссылка с токеном доступа. Выполните на этом компьютере:</p><pre>gdsync ui</pre><p>Команда откроет интерфейс.</p></body>",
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(dir: &std::path::Path) -> Arc<Ctx> {
        let (tx, _rx) = mpsc::channel();
        std::fs::create_dir_all(dir).unwrap();
        Arc::new(Ctx {
            shared: daemon::new_shared(),
            live: Arc::new(Live::default()),
            tx,
            token: "t".repeat(64),
            db: dir.join("state.db"),
            dir: dir.to_path_buf(),
            hosts: allowed_hosts("my-server.tail1234.ts.net"),
        })
    }

    fn req(method: &str, path: &str, headers: &[(&str, &str)]) -> Req {
        let (p, q) = match path.split_once('?') {
            Some((p, q)) => (p.to_string(), parse_query(q)),
            None => (path.to_string(), HashMap::new()),
        };
        let mut h: HashMap<String, String> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        h.entry("host".into()).or_insert("127.0.0.1:8484".into());
        Req { method: method.into(), path: p, query: q, headers: h, body: vec![] }
    }

    #[test]
    fn helpers() {
        assert_eq!(pct_decode("a%20b+c%D0%B6%"), "a b cж%");
        assert_eq!(parse_query("a=1&b=x%2Fy&c").get("b").map(String::as_str), Some("x/y"));
        assert_eq!(host_name("127.0.0.1:8484"), "127.0.0.1");
        assert_eq!(host_name("[::1]:8484"), "::1");
        assert_eq!(host_name("my.ts.net"), "my.ts.net");
        assert!(ct_eq("abc", "abc") && !ct_eq("abc", "abd") && !ct_eq("abc", "ab"));
        assert!(allowed_hosts("A.ts.net:443, b").contains(&"a.ts.net".to_string()));
    }

    #[test]
    fn access_rules() {
        let d = std::env::temp_dir().join(format!("gdsync-web-{}", std::process::id()));
        let c = ctx(&d);
        let tok = c.token.clone();
        // чужое имя хоста (DNS rebinding): отказ
        let (r, _) = handle(&c, &req("GET", "/", &[("host", "evil.example.com")]));
        assert_eq!(r.status, 421);
        // имя из ui-hosts разрешено (но токен всё равно нужен)
        let (r, _) = handle(&c, &req("GET", "/api/status", &[("host", "my-server.tail1234.ts.net")]));
        assert_eq!(r.status, 401);
        // без токена: страница и API закрыты, статика открыта
        assert_eq!(handle(&c, &req("GET", "/", &[])).0.status, 401);
        assert_eq!(handle(&c, &req("GET", "/api/status", &[])).0.status, 401);
        assert_eq!(handle(&c, &req("GET", "/app.js", &[])).0.status, 200);
        // неверный токен в адресе не даёт cookie
        assert_eq!(handle(&c, &req("GET", "/?token=nope", &[])).0.status, 401);
        // верный токен: cookie и перенаправление без токена
        let (r, _) = handle(&c, &req("GET", &format!("/?token={tok}"), &[]));
        assert_eq!(r.status, 302);
        let cookie = r.headers.iter().find(|(k, _)| k == "Set-Cookie").unwrap().1.clone();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        assert!(r.headers.iter().any(|(k, v)| k == "Location" && v == "/"));
        // с cookie страница открыта
        let ck = format!("gdsync={tok}");
        let (r, page) = handle(&c, &req("GET", "/", &[("cookie", &ck)]));
        assert_eq!((r.status, page), (200, true));
        // API: GET с токеном работает, POST без заголовка X-GDSync отклоняется, с чужим Origin тоже
        assert_eq!(handle(&c, &req("GET", "/api/log", &[("cookie", &ck)])).0.status, 200);
        assert_eq!(handle(&c, &req("POST", "/api/pause", &[("cookie", &ck)])).0.status, 403);
        let evil = [("cookie", ck.as_str()), ("x-gdsync", "1"), ("origin", "http://evil.example.com")];
        assert_eq!(handle(&c, &req("POST", "/api/pause", &evil)).0.status, 403);
        let good = [("cookie", ck.as_str()), ("x-gdsync", "1"), ("origin", "http://127.0.0.1:8484")];
        assert_eq!(handle(&c, &req("POST", "/api/resume", &good)).0.status, 200);
        // заголовок Authorization: Bearer тоже годится
        let bearer = format!("Bearer {tok}");
        assert_eq!(handle(&c, &req("GET", "/api/log", &[("authorization", &bearer)])).0.status, 200);
        assert_eq!(handle(&c, &req("GET", "/api/nope", &[("cookie", &ck)])).0.status, 404);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn status_and_settings_api() {
        let d = std::env::temp_dir().join(format!("gdsync-web2-{}", std::process::id()));
        let c = ctx(&d);
        let ck = format!("gdsync={}", c.token);
        let hdr = [("cookie", ck.as_str()), ("x-gdsync", "1")];
        let (r, _) = handle(&c, &req("GET", "/api/status", &hdr));
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!((r.status, v["ok"].as_bool()), (200, Some(true)));
        assert_eq!((v["paused"].as_bool(), v["account"]["signed_in"].as_bool()), (Some(false), Some(false)));
        assert_eq!(v["totals"]["links"], 0);
        // настройки: чтение, запись, отказ на неверное значение
        let (r, _) = handle(&c, &req("GET", "/api/settings", &hdr));
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["settings"]["conflict"]["value"], "cloud");
        let mut set = req("POST", "/api/settings", &hdr);
        set.body = br#"{"key":"conflict","value":"local"}"#.to_vec();
        assert_eq!(handle(&c, &set).0.status, 200);
        set.body = br#"{"key":"conflict","value":"ask"}"#.to_vec();
        assert_eq!(handle(&c, &set).0.status, 400);
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        assert_eq!(config::get(&conn, "conflict").unwrap(), "local");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn real_socket_roundtrip() {
        let d = std::env::temp_dir().join(format!("gdsync-web3-{}", std::process::id()));
        let c = ctx(&d);
        let addr = start(c.clone(), "127.0.0.1".parse().unwrap(), 0).unwrap();
        let ask = |path: &str, extra: &str| -> String {
            let mut s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{extra}\r\n", addr.port()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        assert!(ask("/api/status", "").starts_with("HTTP/1.1 401"));
        let ok = ask("/api/status", &format!("Authorization: Bearer {}\r\n", c.token));
        assert!(ok.starts_with("HTTP/1.1 200") && ok.contains("\"ok\":true"), "{ok}");
        let page = ask("/", &format!("Cookie: gdsync={}\r\n", c.token));
        assert!(page.contains("Content-Security-Policy") && page.contains("X-Frame-Options: DENY"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
