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
    /// Построенное дерево Drive (пересобирается, когда меняется кеш листинга).
    pub tree: Mutex<Option<Arc<TreeData>>>,
    /// Каталог данных (копии проигравшей стороны конфликтов лежат в `conflicts/`).
    pub data: PathBuf,
    /// Порт, на котором слушает интерфейс (на него Google возвращает пользователя после входа).
    pub port: u16,
    /// Вход в Google, начатый из интерфейса и ещё не завершённый.
    pub oauth: Mutex<Option<Pending>>,
}

pub(crate) struct Pending {
    verifier: String,
    state: String,
    redirect: String,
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
        let report = reports.iter().find(|r| r["link"] == l.drive_path.as_str()).cloned();
        let picked = if l.pick { config::picks(&conn, l.id).map(|p| p.len() as i64).ok() } else { None };
        rows.push(json!({"id": l.id, "drive_path": l.drive_path, "local_dir": l.local_dir, "items": items, "size": size,
                         "excluded": excluded, "last": report, "files_only": l.pick, "picked": picked}));
    }
    let email: Option<String> = conn.query_row("SELECT email FROM accounts WHERE id=1", [], |r| r.get(0)).ok();
    let signed_in = ctx.dir.join("token.json").exists();
    let free = links.first().and_then(|l| disk_free(&l.local_dir));
    st["ok"] = json!(true);
    st["version"] = json!(env!("CARGO_PKG_VERSION"));
    st["links_list"] = json!(rows);
    st["totals"] = json!({"links": links.len(), "items": items_total, "size": size_total, "disk_free": free});
    st["pending_conflicts"] = json!(crate::pending::count(&conn));
    st["root_files"] = json!({"enabled": config::root_files_link(&conn).ok().flatten().map(|l| l.local_dir)});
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
        after_id: req.query.get("after").and_then(|v| v.parse().ok()),
        since_ts: req.query.get("since").and_then(|v| v.parse().ok()),
    };
    let limit = req.query.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(50).clamp(1, 500);
    let rows = events::list(&conn, &f, limit).map_err(|e| (500, e))?;
    let next = if rows.len() == limit { rows.last().map(|(id, _)| *id) } else { None };
    Ok(json!({"ok": true, "events": rows.iter().map(|(id, e)| e.to_json(*id)).collect::<Vec<_>>(), "next": next}))
}

fn api_log_clear(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let kind = b["kind"].as_str().filter(|s| !s.is_empty());
    let problems = b["problems"].as_bool().unwrap_or(false);
    let n = events::clear(&db(ctx)?, kind, problems).map_err(|e| (500, e))?;
    Ok(json!({"ok": true, "cleared": n}))
}

fn api_report(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let conn = db(ctx)?;
    let st = daemon::status_json(&daemon::lock(&ctx.shared), &ctx.live);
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
fn api_report_submit(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let st = daemon::status_json(&daemon::lock(&ctx.shared), &ctx.live);
    let r = crate::report::build(&db(ctx)?, Some(&st), b["title"].as_str().unwrap_or(""), b["note"].as_str().unwrap_or(""), b["with_paths"].as_bool().unwrap_or(false));
    let url = crate::report::submit_gh(&r).map_err(|e| (502, e))?;
    Ok(json!({"ok": true, "url": url}))
}

fn api_crash_dismiss() -> Result<Value, (u16, String)> {
    crate::crash::dismiss();
    Ok(json!({"ok": true}))
}

fn api_settings(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let mut m = serde_json::Map::new();
    for (k, _, help) in config::KEYS {
        m.insert(k.to_string(), json!({"value": config::get(&conn, k).unwrap_or_default(), "help": help}));
    }
    Ok(json!({"ok": true, "settings": m}))
}

// ---- дерево Drive и связи ----

pub(crate) struct TNode {
    name: String,
    path: String,
    folder: bool,
    /// Для папки: размер и число файлов внутри (рекурсивно).
    size: i64,
    files: i64,
}

pub(crate) struct TreeData {
    stamp: String,
    nodes: Vec<TNode>,
    /// Путь родителя ("" для верхнего уровня) -> номера детей по имени.
    kids: HashMap<String, Vec<usize>>,
    index: HashMap<String, usize>,
}

/// Дерево из кеша листинга (без сети). Кеш пересобирается только при изменении кеша или формата документов.
fn load_tree(ctx: &Ctx, conn: &rusqlite::Connection) -> Result<Arc<TreeData>, (u16, String)> {
    let _ = cache::ensure(conn);
    let c: (i64, i64, i64) = conn
        .query_row("SELECT count(*), coalesce(max(modified_ms),0), coalesce(sum(version),0) FROM drive_cache", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap_or((0, 0, 0));
    let mode = config::get(conn, "docs-format").map_err(|e| (500, e))?;
    let stamp = format!("{c:?}|{mode}");
    if let Some(t) = ctx.tree.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if t.stamp == stamp {
            return Ok(t.clone());
        }
    }
    let root = config::get_raw(conn, "drive_root")
        .map_err(|e| (500, e))?
        .ok_or_else(|| {
            let _ = queue_sync(ctx, None, false); // список Drive ещё не загружен: запустить загрузку
            (503, "the Drive list is loading, this can take a minute on the first run".to_string())
        })?;
    let items = cache::load(conn).map_err(|e| (500, e))?;
    let tr = tree::build(&items, &root, &mode);
    let mut nodes: Vec<TNode> = tr
        .list
        .iter()
        .map(|(it, p)| TNode {
            name: p.rsplit('/').next().unwrap_or(p).to_string(),
            path: p.clone(),
            folder: it.is_folder(),
            size: if it.is_folder() { 0 } else { it.size.unwrap_or(0) },
            files: if it.is_folder() { 0 } else { 1 },
        })
        .collect();
    let index: HashMap<String, usize> = nodes.iter().enumerate().map(|(i, n)| (n.path.clone(), i)).collect();
    let adds: Vec<(usize, i64, i64)> = nodes.iter().enumerate().filter(|(_, n)| !n.folder).map(|(i, n)| (i, n.size, n.files)).collect();
    for (i, sz, fc) in adds {
        let mut cur = nodes[i].path.clone();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if let Some(&j) = index.get(parent) {
                nodes[j].size += sz;
                nodes[j].files += fc;
            }
            cur = parent.to_string();
        }
    }
    let mut kids: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        kids.entry(n.path.rsplit_once('/').map_or(String::new(), |(p, _)| p.to_string())).or_default().push(i);
    }
    for v in kids.values_mut() {
        v.sort_by_key(|&i| nodes[i].name.to_lowercase());
    }
    let t = Arc::new(TreeData { stamp, nodes, kids, index });
    *ctx.tree.lock().unwrap_or_else(|e| e.into_inner()) = Some(t.clone());
    Ok(t)
}

struct LinkInfo {
    root: String,
    local: String,
    /// Исключения как полные пути Drive.
    excl: Vec<String>,
}

fn link_infos(conn: &rusqlite::Connection) -> Result<Vec<LinkInfo>, (u16, String)> {
    let mut out = vec![];
    for l in config::links(conn).map_err(|e| (500, e))? {
        let excl = config::exclusions(conn, l.id).map_err(|e| (500, e))?.into_iter().map(|r| format!("{}/{r}", l.drive_path)).collect();
        out.push(LinkInfo { root: l.drive_path, local: l.local_dir, excl });
    }
    Ok(out)
}

/// Связь «отмеченные файлы папки»: папка Drive, её локальная папка и отмеченные файлы (полные пути Drive).
struct PickInfo {
    root: String,
    local: String,
    picked: Vec<String>,
}

fn pick_infos(conn: &rusqlite::Connection) -> Result<Vec<PickInfo>, (u16, String)> {
    let mut out = vec![];
    for l in config::pick_links(conn).map_err(|e| (500, e))? {
        let picked = config::picks(conn, l.id).map_err(|e| (500, e))?.into_iter().map(|r| format!("{}/{r}", l.drive_path)).collect();
        out.push(PickInfo { root: l.drive_path, local: l.local_dir, picked });
    }
    Ok(out)
}

fn under(p: &str, dir: &str) -> bool {
    p.len() > dir.len() && p.starts_with(dir) && p.as_bytes()[dir.len()] == b'/'
}

/// Состояние папки относительно связей: synced | partial | excluded | none, плюс подробности для интерфейса.
fn node_state(path: &str, folder: bool, links: &[LinkInfo], picks: &[PickInfo]) -> Value {
    if let Some(l) = links.iter().find(|l| l.root == path || under(path, &l.root)) {
        let local = format!("{}{}", l.local, &path[l.root.len()..]);
        if config::is_excluded(path, &l.excl) {
            return json!({"state": "excluded", "link": l.root, "local": local, "exclusion_root": l.excl.iter().any(|e| e == path)});
        }
        let n = l.excl.iter().filter(|e| under(e, path)).count();
        return json!({"state": if n > 0 { "partial" } else { "synced" }, "link": l.root, "link_root": l.root == path, "local": local, "excluded_count": n});
    }
    // папка с отмеченными файлами: сама папка не подключается целиком, галочка у неё недоступна
    let pk = picks.iter().find(|p| p.root == path);
    if links.iter().any(|l| under(&l.root, path)) || pk.is_some() {
        let mut v = json!({"state": "partial", "contains_links": true});
        if let Some(pk) = pk {
            v["picked"] = json!(pk.picked.len());
            v["local"] = json!(pk.local);
        }
        return v;
    }
    // файл в папке с отмеченными файлами
    if !folder {
        if let Some(pk) = path.rsplit_once('/').and_then(|(par, _)| picks.iter().find(|p| p.root == par)) {
            let name = path.rsplit('/').next().unwrap_or(path);
            if pk.picked.iter().any(|f| f == path) {
                return json!({"state": "synced", "link": pk.root, "pick": true, "local": format!("{}/{name}", pk.local)});
            }
        }
    }
    json!({"state": "none"})
}

fn api_tree(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let t = load_tree(ctx, &conn)?;
    let path = req.query.get("path").map(|p| p.trim_matches('/').to_string()).unwrap_or_default();
    if !path.is_empty() && !t.index.get(&path).map_or(false, |&i| t.nodes[i].folder) {
        return Err((404, format!("no folder `{path}` on Drive")));
    }
    let links = link_infos(&conn)?;
    let picks = pick_infos(&conn)?;
    let files = req.query.get("files").map_or(false, |v| v == "1");
    let rows: Vec<Value> = t
        .kids
        .get(&path)
        .map(|v| v.as_slice())
        .unwrap_or(&[])
        .iter()
        .map(|&i| &t.nodes[i])
        .filter(|n| n.folder || files)
        .map(|n| {
            let mut v = node_state(&n.path, n.folder, &links, &picks);
            let has_children = t.kids.get(&n.path).map_or(false, |k| k.iter().any(|&j| t.nodes[j].folder));
            let has_files = t.kids.get(&n.path).map_or(false, |k| k.iter().any(|&j| !t.nodes[j].folder));
            v["name"] = json!(n.name);
            v["path"] = json!(n.path);
            v["folder"] = json!(n.folder);
            v["size"] = json!(n.size);
            v["files"] = json!(n.files);
            v["has_children"] = json!(has_children);
            v["has_files"] = json!(has_files);
            v
        })
        .collect();
    let free = links.first().and_then(|l| disk_free(&l.local)).or_else(|| config::get(&conn, "root").ok().and_then(|r| disk_free(&r)));
    let mut out = json!({"ok": true, "path": path, "children": rows, "disk_free": free, "root": config::get(&conn, "root").unwrap_or_default()});
    if path.is_empty() {
        // файлы прямо в корне Drive синхронизируются отдельной галочкой
        let (count, size) = t.nodes.iter().filter(|n| !n.folder && !n.path.contains('/')).fold((0i64, 0i64), |a, n| (a.0 + 1, a.1 + n.size));
        let link = config::root_files_link(&conn).map_err(|e| (500, e))?;
        let excluded = link.as_ref().map(|l| config::exclusions(&conn, l.id).unwrap_or_default()).unwrap_or_default();
        let mut files: Vec<Value> = t
            .nodes
            .iter()
            .filter(|n| !n.folder && !n.path.contains('/'))
            .map(|n| json!({"name": n.name, "path": n.path, "size": n.size, "excluded": config::is_excluded(&n.path, &excluded)}))
            .collect();
        files.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        out["root_files"] = json!({"enabled": link.is_some(), "local_dir": link.map(|l| l.local_dir), "count": count, "size": size, "files": files});
    }
    Ok(out)
}

fn api_root_files(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let on = body_json(req)?["enabled"].as_bool().ok_or((400, "enabled: true or false".to_string()))?;
    config::set_root_files(&db(ctx)?, on).map_err(|e| (400, e))?;
    let queued = if on { queue_sync(ctx, None, false)? } else { false };
    Ok(json!({"ok": true, "enabled": on, "queued": queued}))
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

fn req_path(b: &Value, key: &str) -> Result<String, (u16, String)> {
    config::normalize_drive_path(b[key].as_str().unwrap_or("")).map_err(|e| (400, e))
}

fn api_link_add(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let dp = req_path(&b, "drive_path")?;
    let mut conn = db(ctx)?;
    let t = load_tree(ctx, &conn)?;
    if !t.index.get(&dp).map_or(false, |&i| t.nodes[i].folder) {
        return Err((400, format!("no folder `{dp}` on Drive")));
    }
    let local = match b["local_dir"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => d.to_string(),
        None => {
            let root = config::get(&conn, "root").map_err(|e| (500, e))?;
            if root.is_empty() {
                return Err((400, "no local folder: set the root folder first, or choose a folder for this one".into()));
            }
            format!("{}/{dp}", root.trim_end_matches('/'))
        }
    };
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
        if config::overlaps(&l.drive_path, &dp) {
            return Err((400, format!("`{dp}` overlaps the link `{}`", l.drive_path)));
        }
        if config::overlaps(&l.local_dir, &local) {
            return Err((400, format!("`{local}` overlaps the local folder of the link `{}`", l.drive_path)));
        }
    }
    config::check_pick_overlap(&conn, &dp, &local).map_err(|e| (400, e))?;
    std::fs::create_dir_all(&local).map_err(|e| (400, format!("{local}: {e}")))?;
    let (link, _) = config::add_link(&conn, &dp, &local).map_err(|e| (400, e))?;
    for rel in &rels {
        config::add_exclusion(&conn, &link, rel).map_err(|e| (400, e))?;
    }
    let _ = &mut conn;
    let queued = queue_sync(ctx, Some(dp.clone()), false)?;
    Ok(json!({"ok": true, "link": {"drive_path": link.drive_path, "local_dir": link.local_dir}, "queued": queued}))
}

fn api_link_remove(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let dp = req_path(&body_json(req)?, "drive_path")?;
    let conn = db(ctx)?;
    match config::remove_link(&conn, &dp).map_err(|e| (500, e))? {
        Some(l) => Ok(json!({"ok": true, "removed": l.drive_path, "local_dir": l.local_dir})),
        None => Err((404, format!("no link for `{dp}`"))),
    }
}

fn api_exclude(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let dp = req_path(&body_json(req)?, "drive_path")?;
    let mut conn = db(ctx)?;
    let (link, rel) = config::locate(&conn, &dp).map_err(|e| (400, e))?;
    let t = load_tree(ctx, &conn).ok();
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
fn api_file_select(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let dp = req_path(&b, "drive_path")?;
    let on = b["on"].as_bool().ok_or((400, "on: true or false".to_string()))?;
    let mut conn = db(ctx)?;
    let t = load_tree(ctx, &conn)?;
    match t.index.get(&dp).map(|&i| t.nodes[i].folder) {
        Some(false) => {}
        Some(true) => return Err((400, format!("`{dp}` is a folder, not a file"))),
        None => return Err((400, format!("no file `{dp}` on Drive"))),
    }
    if config::locate(&conn, &dp).is_ok() {
        return if on { api_include(ctx, req) } else { api_exclude(ctx, req) };
    }
    let Some((folder, name)) = dp.rsplit_once('/') else {
        return Err((400, "this file lies in the Drive root: turn on «Файлы из корня диска» first".to_string()));
    };
    if on {
        let root = config::get(&conn, "root").map_err(|e| (500, e))?;
        if root.is_empty() {
            return Err((400, "set the root folder first (`culumbus root set <dir>`)".to_string()));
        }
        let local = format!("{}/{folder}", root.trim_end_matches('/'));
        std::fs::create_dir_all(&local).map_err(|e| (400, format!("{local}: {e}")))?;
        config::add_pick(&conn, folder, &local, name).map_err(|e| (400, e))?;
        let queued = queue_sync(ctx, Some(folder.to_string()), false)?;
        return Ok(json!({"ok": true, "picked": true, "queued": queued}));
    }
    let link = config::pick_links(&conn).map_err(|e| (500, e))?.into_iter().find(|l| l.drive_path == folder).ok_or((400, format!("`{dp}` is not selected")))?;
    state::forget_under(&mut conn, link.id, name).map_err(|e| (500, e))?;
    let removed = config::remove_pick(&conn, &link, name).map_err(|e| (500, e))?;
    Ok(json!({"ok": true, "picked": false, "link_removed": removed}))
}

/// Выбрать все файлы папки (имеющиеся сейчас; файлы, которые появятся позже, надо отмечать отдельно) или снять все отметки.
fn api_files_select_all(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let folder = req_path(&b, "folder")?;
    let on = b["on"].as_bool().ok_or((400, "on: true or false".to_string()))?;
    let conn = db(ctx)?;
    if !on {
        return match config::remove_link_pick(&conn, &folder).map_err(|e| (500, e))? {
            true => Ok(json!({"ok": true, "picked": 0})),
            false => Err((400, format!("no selected files in `{folder}`"))),
        };
    }
    let t = load_tree(ctx, &conn)?;
    if !t.index.get(&folder).map_or(false, |&i| t.nodes[i].folder) {
        return Err((404, format!("no folder `{folder}` on Drive")));
    }
    let files: Vec<String> = t.kids.get(&folder).map(|v| v.iter().map(|&i| &t.nodes[i]).filter(|n| !n.folder).map(|n| n.name.clone()).collect()).unwrap_or_default();
    if files.is_empty() {
        return Err((400, format!("no files directly in `{folder}`")));
    }
    let root = config::get(&conn, "root").map_err(|e| (500, e))?;
    if root.is_empty() {
        return Err((400, "set the root folder first (`culumbus root set <dir>`)".to_string()));
    }
    let local = format!("{}/{folder}", root.trim_end_matches('/'));
    std::fs::create_dir_all(&local).map_err(|e| (400, format!("{local}: {e}")))?;
    for f in &files {
        config::add_pick(&conn, &folder, &local, f).map_err(|e| (400, e))?;
    }
    let queued = queue_sync(ctx, Some(folder), false)?;
    Ok(json!({"ok": true, "picked": files.len(), "queued": queued}))
}

fn api_include(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let dp = req_path(&body_json(req)?, "drive_path")?;
    let conn = db(ctx)?;
    let (link, rel) = config::locate(&conn, &dp).map_err(|e| (400, e))?;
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

fn api_ignore(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    Ok(json!({"ok": true, "defaults": crate::rules::DEFAULTS, "defaults_on": config::get(&conn, "ignore-defaults").map_err(|e| (500, e))? == "on",
              "rules": config::ignore_rules(&conn).map_err(|e| (500, e))?}))
}

fn api_ignore_check(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let raw = req.query.get("path").cloned().unwrap_or_default();
    let is_dir = raw.ends_with('/');
    let rel = raw.trim_matches('/');
    let hit = config::rules(&conn).map_err(|e| (500, e))?.which(rel, is_dir);
    Ok(json!({"ok": true, "path": rel, "ignored": hit.is_some(), "rule": hit}))
}

/// Сохранённые копии проигравшей стороны: новые проходы первыми, не больше `limit` файлов.
fn conflict_copies(root: &std::path::Path, limit: usize) -> Vec<Value> {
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

fn api_conflicts(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let root = ctx.data.join("conflicts");
    let pending = crate::pending::list(&db(ctx)?).map_err(|e| (500, e))?;
    Ok(json!({"ok": true, "dir": root.to_string_lossy(), "copies": conflict_copies(&root, 30), "pending": pending}))
}

/// Решение по конфликту (`conflict=ask`): запоминаем выбор и ставим проход в очередь.
fn api_conflict_resolve(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let (dp, choice) = (b["drive_path"].as_str().unwrap_or(""), b["choice"].as_str().unwrap_or(""));
    let conn = db(ctx)?;
    let (link_id, path) = crate::pending::locate(&conn, dp).map_err(|e| (404, e))?;
    crate::pending::set_choice(&conn, link_id, &path, choice).map_err(|e| (400, e))?;
    let queued = queue_sync(ctx, None, false)?;
    Ok(json!({"ok": true, "choice": choice, "queued": queued}))
}

/// Вернуть сохранённую копию на место: текущий файл сам уходит в новую копию (ничего не теряется), проход ставится в очередь.
fn api_conflict_restore(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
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
fn api_conflicts_clear(ctx: &Ctx) -> Result<Value, (u16, String)> {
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

// ---- выбор папки на диске ----

fn api_fs(req: &Req) -> Result<Value, (u16, String)> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_string());
    let want = req.query.get("path").filter(|p| !p.is_empty()).cloned().unwrap_or_else(|| home.clone());
    let p = std::fs::canonicalize(&want).map_err(|e| (404, format!("{want}: {e}")))?;
    if !p.is_dir() {
        return Err((400, format!("{} is not a folder", p.display())));
    }
    let hidden = req.query.get("hidden").map_or(false, |v| v == "1");
    let mut dirs: Vec<(String, String)> = vec![];
    for e in std::fs::read_dir(&p).map_err(|e| (403, format!("{}: {e}", p.display())))?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if (!hidden && name.starts_with('.')) || !e.path().is_dir() {
            continue;
        }
        dirs.push((name, e.path().to_string_lossy().into_owned()));
    }
    dirs.sort_by_key(|(n, _)| n.to_lowercase());
    let writable = std::fs::metadata(&p).map(|m| !m.permissions().readonly()).unwrap_or(false);
    Ok(json!({
        "ok": true, "path": p.to_string_lossy(), "home": home, "writable": writable,
        "parent": p.parent().map(|x| x.to_string_lossy().into_owned()),
        "dirs": dirs.iter().map(|(n, d)| json!({"name": n, "path": d})).collect::<Vec<_>>(),
    }))
}

fn api_fs_mkdir(req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let (parent, name) = (b["path"].as_str().unwrap_or(""), b["name"].as_str().unwrap_or("").trim());
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err((400, "folder name: no slashes, not empty".to_string()));
    }
    let dir = std::path::Path::new(parent).join(name);
    if !std::path::Path::new(parent).is_dir() {
        return Err((400, format!("{parent} is not a folder")));
    }
    std::fs::create_dir(&dir).map_err(|e| (400, format!("{}: {e}", dir.display())))?;
    Ok(json!({"ok": true, "path": dir.to_string_lossy()}))
}

// ---- вход в Google ----

fn load_client(ctx: &Ctx) -> Result<crate::auth::Client, (u16, String)> {
    let text = std::fs::read_to_string(ctx.dir.join("client.json")).map_err(|_| (400, "Google keys are not set yet".to_string()))?;
    crate::auth::load_client(&text).map_err(|e| (400, e))
}

fn api_google(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let client = load_client(ctx).ok();
    let email: Option<String> = conn.query_row("SELECT email FROM accounts WHERE id=1", [], |r| r.get(0)).ok().filter(|e: &String| e.contains('@'));
    Ok(json!({"ok": true, "client": client.is_some(),
              "client_hint": client.map(|c| c.id.chars().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect::<String>()),
              "signed_in": ctx.dir.join("token.json").exists(), "email": email,
              "redirect": format!("http://127.0.0.1:{}", ctx.port)}))
}

/// Ключи Google: файл JSON целиком (`json`) или идентификатор с секретом (`client_id`, `client_secret`).
fn api_google_client(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let text = match b["json"].as_str() {
        Some(t) => t.to_string(),
        None => {
            let (id, secret) = (b["client_id"].as_str().unwrap_or("").trim(), b["client_secret"].as_str().unwrap_or("").trim());
            if id.is_empty() || secret.is_empty() {
                return Err((400, "enter both the client ID and the client secret, or upload the JSON file".into()));
            }
            json!({"installed": {"client_id": id, "client_secret": secret,
                    "auth_uri": "https://accounts.google.com/o/oauth2/v2/auth", "token_uri": "https://oauth2.googleapis.com/token",
                    "redirect_uris": ["http://localhost"]}})
            .to_string()
        }
    };
    let v: Value = serde_json::from_str(&text).map_err(|_| (400, "this is not a JSON file".to_string()))?;
    if v.get("installed").is_none() && v.get("web").is_some() {
        return Err((400, "this is a client of type «Web application»; create one of type «Desktop app» in Google Cloud Console".into()));
    }
    let c = crate::auth::load_client(&text).map_err(|e| (400, e))?;
    if c.id.trim().is_empty() || c.secret.trim().is_empty() {
        return Err((400, "the client ID or secret is empty".into()));
    }
    config::write_private(&ctx.dir.join("client.json"), text.as_bytes()).map_err(|e| (500, e))?;
    Ok(json!({"ok": true}))
}

fn api_google_start(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let c = load_client(ctx)?;
    // интерфейс открыт с другого устройства (Tailscale): Google вернёт браузер на ЕГО 127.0.0.1, а не на этот сервер.
    // Порт 8484 там мог бы занять собственный culumbus и «съесть» код, поэтому берём порт 1: там никто не слушает,
    // браузер покажет «страница недоступна» с полным адресом, который вставляют в окно входа
    let host = req.headers.get("host").map(|h| h.rsplit_once(':').map_or(h.as_str(), |(a, _)| a).trim_matches(|c| c == '[' || c == ']')).unwrap_or("");
    let local = matches!(host, "127.0.0.1" | "localhost" | "::1" | "");
    let redirect = if local { format!("http://127.0.0.1:{}", ctx.port) } else { "http://127.0.0.1:1".to_string() };
    let (url, verifier, state) = crate::auth::begin(&c, &redirect).map_err(|e| (500, e))?;
    *ctx.oauth.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending { verifier, state, redirect: redirect.clone(), at: std::time::Instant::now() });
    Ok(json!({"ok": true, "url": url, "redirect": redirect}))
}

/// code и state из адреса, на который Google вернул пользователя (целиком или только строка запроса).
pub fn parse_redirect(url: &str) -> Result<(String, String), String> {
    let q = url.trim().split_once('?').map_or(url.trim(), |(_, q)| q);
    let q = q.split('#').next().unwrap_or("");
    let m = parse_query(q);
    if let Some(e) = m.get("error") {
        return Err(if e == "access_denied" { "access was denied in the Google window".to_string() } else { format!("Google answered with an error: {e}") });
    }
    match (m.get("code"), m.get("state")) {
        (Some(c), Some(s)) if !c.is_empty() => Ok((c.clone(), s.clone())),
        _ => Err("the address has no `code` and `state`: copy the whole address from the browser bar after signing in".into()),
    }
}

/// Завершить вход: проверить `state`, обменять код на токены, сохранить refresh token, запомнить почту.
fn finish_login(ctx: &Ctx, code: &str, state: &str) -> Result<String, (u16, String)> {
    let p = ctx.oauth.lock().unwrap_or_else(|e| e.into_inner()).take().ok_or((400, "sign-in was not started: press the sign-in button first".to_string()))?;
    if !ct_eq(&p.state, state) {
        return Err((400, "the sign-in answer does not match the one that was started; press the button again".into()));
    }
    if p.at.elapsed() > Duration::from_secs(900) {
        return Err((400, "the sign-in took too long; press the button again".into()));
    }
    let c = load_client(ctx)?;
    let t = crate::auth::finish(&c, code, &p.redirect, &p.verifier).map_err(|e| (400, e))?;
    let rt = t.refresh.ok_or((400, "Google returned no refresh token: remove the app in your Google account permissions and sign in again".to_string()))?;
    config::write_private(&ctx.dir.join("token.json"), json!({"refresh_token": rt}).to_string().as_bytes()).map_err(|e| (500, e))?;
    let email = crate::drive::get(&t.access, "https://www.googleapis.com/drive/v3/about", &[("fields", "user(emailAddress)")])
        .ok()
        .and_then(|r| r.into_json::<Value>().ok())
        .and_then(|j| j["user"]["emailAddress"].as_str().map(String::from))
        .unwrap_or_default();
    if let Ok(conn) = db(ctx) {
        let _ = config::ensure_account(&conn, if email.is_empty() { "unknown" } else { &email });
    }
    let _ = queue_sync(ctx, None, false); // вход выполнен: проверить всё сразу
    Ok(email)
}

fn api_google_finish(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let url = body_json(req)?["redirect_url"].as_str().unwrap_or("").to_string();
    let (code, state) = parse_redirect(&url).map_err(|e| (400, e))?;
    let email = finish_login(ctx, &code, &state)?;
    Ok(json!({"ok": true, "email": email}))
}

fn api_google_logout(ctx: &Ctx) -> Result<Value, (u16, String)> {
    match std::fs::remove_file(ctx.dir.join("token.json")) {
        Ok(()) => Ok(json!({"ok": true})),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({"ok": true})),
        Err(e) => Err((500, e.to_string())),
    }
}

fn pct_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn route(ctx: &Ctx, req: &Req) -> Resp {
    let r: Result<Value, (u16, String)> = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/status") => api_status(ctx),
        ("GET", "/api/log") => api_log(ctx, req),
        ("GET", "/api/settings") => api_settings(ctx),
        ("GET", "/api/tree") => api_tree(ctx, req),
        ("GET", "/api/google") => api_google(ctx),
        ("POST", "/api/google/client") => api_google_client(ctx, req),
        ("POST", "/api/google/login/start") => api_google_start(ctx, req),
        ("POST", "/api/google/login/finish") => api_google_finish(ctx, req),
        ("POST", "/api/google/logout") => api_google_logout(ctx),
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
            let v = config::set(&conn, k, v).map_err(|e| (400, e))?;
            if k == "tray" {
                crate::tray::apply(v == "on");
            }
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
        // вход по ссылке с токеном: ставим cookie и убираем токен из адреса
        if let Some(t) = req.query.get("token") {
            if ct_eq(t, &ctx.token) {
                let cookie = format!("culumbus={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000", ctx.token);
                let mut rest: Vec<String> = req.query.iter().filter(|(k, _)| *k != "token").map(|(k, v)| format!("{k}={v}")).collect();
                rest.sort();
                let to = if rest.is_empty() { req.path.clone() } else { format!("{}?{}", req.path, rest.join("&")) };
                return (Resp::redirect(&to, Some(cookie)), false);
            }
        }
    }
    // Google вернул пользователя на этот адрес после входа: подлинность проверяет `state`, cookie не нужна
    // (вход мог быть начат в одном браузере, а закончен в другом)
    if req.method == "GET" && req.path == "/" && (req.query.contains_key("code") || req.query.contains_key("error")) {
        let r = match parse_redirect(&format!("?{}", req.query.iter().map(|(k, v)| format!("{}={}", pct_encode(k), pct_encode(v))).collect::<Vec<_>>().join("&"))) {
            Ok((code, state)) => finish_login(ctx, &code, &state).map_err(|(_, m)| m),
            Err(m) => Err(m),
        };
        let to = match r {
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
                    "<!doctype html><meta charset=utf-8><title>culumbus</title><body style=\"font-family:system-ui;max-width:34rem;margin:4rem auto;padding:0 1rem\"><h1>culumbus</h1><p>Нужна ссылка с токеном доступа. Выполните на этом компьютере:</p><pre>culumbus ui</pre><p>Команда откроет интерфейс.</p></body>",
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

    fn ctx(dir: &std::path::Path) -> (Arc<Ctx>, mpsc::Receiver<Msg>) {
        let (tx, rx) = mpsc::channel();
        std::fs::create_dir_all(dir).unwrap();
        (Arc::new(Ctx {
            shared: daemon::new_shared(),
            live: Arc::new(Live::default()),
            tx,
            token: "t".repeat(64),
            db: dir.join("state.db"),
            dir: dir.to_path_buf(),
            hosts: allowed_hosts("my-server.tail1234.ts.net"),
            tree: Default::default(),
            data: dir.join("data"),
            port: 8484,
            oauth: Default::default(),
        }), rx)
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
        let d = std::env::temp_dir().join(format!("culumbus-web-{}", std::process::id()));
        let (c, _rx) = ctx(&d);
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
        let ck = format!("culumbus={tok}");
        let (r, page) = handle(&c, &req("GET", "/", &[("cookie", &ck)]));
        assert_eq!((r.status, page), (200, true));
        // API: GET с токеном работает, POST без заголовка X-Culumbus отклоняется, с чужим Origin тоже
        assert_eq!(handle(&c, &req("GET", "/api/log", &[("cookie", &ck)])).0.status, 200);
        assert_eq!(handle(&c, &req("POST", "/api/pause", &[("cookie", &ck)])).0.status, 403);
        let evil = [("cookie", ck.as_str()), ("x-culumbus", "1"), ("origin", "http://evil.example.com")];
        assert_eq!(handle(&c, &req("POST", "/api/pause", &evil)).0.status, 403);
        let good = [("cookie", ck.as_str()), ("x-culumbus", "1"), ("origin", "http://127.0.0.1:8484")];
        assert_eq!(handle(&c, &req("POST", "/api/resume", &good)).0.status, 200);
        // заголовок Authorization: Bearer тоже годится
        let bearer = format!("Bearer {tok}");
        assert_eq!(handle(&c, &req("GET", "/api/log", &[("authorization", &bearer)])).0.status, 200);
        assert_eq!(handle(&c, &req("GET", "/api/nope", &[("cookie", &ck)])).0.status, 404);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn status_and_settings_api() {
        let d = std::env::temp_dir().join(format!("culumbus-web2-{}", std::process::id()));
        let (c, _rx) = ctx(&d);
        let ck = format!("culumbus={}", c.token);
        let hdr = [("cookie", ck.as_str()), ("x-culumbus", "1")];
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
        set.body = br#"{"key":"conflict","value":"both"}"#.to_vec();
        assert_eq!(handle(&c, &set).0.status, 400);
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        assert_eq!(config::get(&conn, "conflict").unwrap(), "local");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Тестовый Drive: R/{A/{a1, B/{b1}}, C/{c1}}; связь на A.
    fn fixture(c: &Ctx) {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        cache::ensure(&conn).unwrap();
        let rows = [
            ("A", "A", crate::drive::FOLDER, "R", None::<i64>),
            ("a1", "a1.txt", "text/plain", "A", Some(100)),
            ("B", "B", crate::drive::FOLDER, "A", None),
            ("b1", "b1.txt", "text/plain", "B", Some(50)),
            ("C", "c folder", crate::drive::FOLDER, "R", None),
            ("c1", "c1.txt", "text/plain", "C", Some(7)),
        ];
        for (id, name, mime, parent, size) in rows {
            conn.execute(
                "INSERT INTO drive_cache(id,name,mime,parent,modified_ms,version,md5,size) VALUES(?1,?2,?3,?4,1,1,NULL,?5)",
                rusqlite::params![id, name, mime, parent, size],
            )
            .unwrap();
        }
        config::put_raw(&conn, "drive_root", "R").unwrap();
        config::add_link(&conn, "A", "/tmp/culumbus-fixture/A").unwrap();
    }

    fn call(c: &Ctx, method: &str, path: &str, body: &str) -> (u16, Value) {
        let ck = format!("culumbus={}", c.token);
        let mut r = req(method, path, &[("cookie", &ck), ("x-culumbus", "1")]);
        r.body = body.as_bytes().to_vec();
        let (resp, _) = handle(c, &r);
        (resp.status, serde_json::from_slice(&resp.body).unwrap_or(Value::Null))
    }

    #[test]
    fn tree_and_link_api() {
        let d = std::env::temp_dir().join(format!("culumbus-web4-{}", std::process::id()));
        let (c, rx) = ctx(&d);
        // пока список Drive не загружен: понятная ошибка
        assert_eq!(call(&c, "GET", "/api/tree", "").0, 503);
        match rx.try_recv() {
            Ok(Msg::Sync(o, _)) => assert!(o.only.is_none() && !o.dry_run, "запрос дерева запускает загрузку списка Drive"),
            _ => panic!("ожидался Sync"),
        }
        fixture(&c);
        let (st, v) = call(&c, "GET", "/api/tree", "");
        assert_eq!(st, 200);
        let kids = v["children"].as_array().unwrap();
        assert_eq!(kids.iter().map(|k| k["name"].as_str().unwrap()).collect::<Vec<_>>(), ["A", "c folder"], "только папки, по имени");
        let a = &kids[0];
        assert_eq!((a["state"].as_str(), a["link_root"].as_bool(), a["files"].as_i64(), a["size"].as_i64()), (Some("synced"), Some(true), Some(2), Some(150)));
        assert_eq!(a["local"], "/tmp/culumbus-fixture/A");
        assert_eq!((kids[1]["state"].as_str(), kids[1]["size"].as_i64()), (Some("none"), Some(7)));
        // подпапка внутри связи наследует состояние, локальный путь строится от связи
        let (_, v) = call(&c, "GET", "/api/tree?path=A", "");
        let b = &v["children"][0];
        assert_eq!((b["name"].as_str(), b["state"].as_str(), b["local"].as_str()), (Some("B"), Some("synced"), Some("/tmp/culumbus-fixture/A/B")));
        assert_eq!(call(&c, "GET", "/api/tree?path=nope", "").0, 404);
        assert_eq!(v["children"][0]["has_files"], true, "в папке B есть файл");
        // файлы папки: по `files=1`; файл внутри связи исключается и возвращается
        let (_, v) = call(&c, "GET", "/api/tree?path=A&files=1", "");
        let a1 = v["children"].as_array().unwrap().iter().find(|k| k["name"] == "a1.txt").expect("файл виден");
        assert_eq!((a1["folder"].as_bool(), a1["state"].as_str()), (Some(false), Some("synced")));
        assert_eq!(call(&c, "POST", "/api/exclude", r#"{"drive_path":"A/a1.txt"}"#).0, 200);
        let (_, v) = call(&c, "GET", "/api/tree?path=A&files=1", "");
        let a1 = v["children"].as_array().unwrap().iter().find(|k| k["name"] == "a1.txt").unwrap();
        assert_eq!((a1["state"].as_str(), a1["exclusion_root"].as_bool()), (Some("excluded"), Some(true)));
        assert_eq!(call(&c, "POST", "/api/include", r#"{"drive_path":"A/a1.txt"}"#).0, 200);
        let _ = rx.try_recv();
        let (_, v) = call(&c, "GET", "/api/tree?path=c%20folder&files=1", "");
        assert_eq!(v["children"][0]["state"], "none", "файлы папки вне связей не выбраны");
        // отметка файла вне связей: нужна корневая папка, потом создаётся связь «отмеченные файлы» для его папки
        assert_eq!(call(&c, "POST", "/api/files/select", r#"{"drive_path":"c folder/c1.txt","on":true}"#).0, 400, "корень не задан");
        let root = d.join("root");
        {
            let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
            config::put_raw(&conn, "root", &root.to_string_lossy()).unwrap();
        }
        assert_eq!(call(&c, "POST", "/api/files/select", r#"{"drive_path":"c folder","on":true}"#).0, 400, "папка, не файл");
        let (st, v) = call(&c, "POST", "/api/files/select", r#"{"drive_path":"c folder/c1.txt","on":true}"#);
        assert_eq!((st, v["picked"].as_bool()), (200, Some(true)), "{v}");
        assert!(root.join("c folder").is_dir(), "локальная папка создана");
        let (_, v) = call(&c, "GET", "/api/tree?path=c%20folder&files=1", "");
        assert_eq!((v["children"][0]["state"].as_str(), v["children"][0]["pick"].as_bool()), (Some("synced"), Some(true)));
        let (_, v) = call(&c, "GET", "/api/tree", "");
        let cf = v["children"].as_array().unwrap().iter().find(|k| k["name"] == "c folder").unwrap();
        assert_eq!((cf["state"].as_str(), cf["picked"].as_i64(), cf["contains_links"].as_bool()), (Some("partial"), Some(1), Some(true)));
        let (_, v) = call(&c, "GET", "/api/status", "");
        let row = v["links_list"].as_array().unwrap().iter().find(|l| l["drive_path"] == "c folder").unwrap();
        assert_eq!((row["files_only"].as_bool(), row["picked"].as_i64()), (Some(true), Some(1)));
        assert_eq!(call(&c, "POST", "/api/links", r#"{"drive_path":"c folder"}"#).0, 400, "обычная связь не накроет отмеченные файлы");
        // снять отметку: связь исчезает вместе с последней отметкой, файлы остаются где были
        let (st, v) = call(&c, "POST", "/api/files/select", r#"{"drive_path":"c folder/c1.txt","on":false}"#);
        assert_eq!((st, v["link_removed"].as_bool()), (200, Some(true)), "{v}");
        let (_, v) = call(&c, "GET", "/api/tree?path=c%20folder&files=1", "");
        assert_eq!(v["children"][0]["state"], "none");
        // «отметить все» и «снять все»
        let (st, v) = call(&c, "POST", "/api/files/select-all", r#"{"folder":"c folder","on":true}"#);
        assert_eq!((st, v["picked"].as_i64()), (200, Some(1)), "{v}");
        assert_eq!(call(&c, "POST", "/api/files/select-all", r#"{"folder":"c folder","on":false}"#).0, 200);
        assert_eq!(call(&c, "POST", "/api/files/select-all", r#"{"folder":"c folder","on":false}"#).0, 400, "уже снято");
        // файл внутри обычной связи идёт по пути исключений
        let (st, _) = call(&c, "POST", "/api/files/select", r#"{"drive_path":"A/a1.txt","on":false}"#);
        assert_eq!(st, 200);
        assert_eq!(call(&c, "POST", "/api/files/select", r#"{"drive_path":"A/a1.txt","on":true}"#).0, 200);
        while rx.try_recv().is_ok() {}
        {
            let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
            config::put_raw(&conn, "root", "").unwrap(); // дальше тест исходит из незаданного корня
        }
        // исключение: подпапка исключена, связь частичная, файлы со статусом исключено
        let (st, v) = call(&c, "POST", "/api/exclude", r#"{"drive_path":"A/B"}"#);
        assert_eq!((st, v["excluded"].as_str()), (200, Some("B")));
        let (_, v) = call(&c, "GET", "/api/tree", "");
        assert_eq!((v["children"][0]["state"].as_str(), v["children"][0]["excluded_count"].as_i64()), (Some("partial"), Some(1)));
        let (_, v) = call(&c, "GET", "/api/tree?path=A", "");
        assert_eq!((v["children"][0]["state"].as_str(), v["children"][0]["exclusion_root"].as_bool()), (Some("excluded"), Some(true)));
        assert_eq!(call(&c, "POST", "/api/exclude", r#"{"drive_path":"A/B"}"#).0, 400, "повторно нельзя");
        assert_eq!(call(&c, "POST", "/api/exclude", r#"{"drive_path":"C"}"#).0, 400, "вне связей нельзя");
        assert_eq!(call(&c, "POST", "/api/exclude", r#"{"drive_path":"A/nope"}"#).0, 400, "несуществующий путь");
        // include: снимает исключение и ставит проход в очередь
        let (st, v) = call(&c, "POST", "/api/include", r#"{"drive_path":"A/B"}"#);
        assert_eq!((st, v["queued"].as_bool()), (200, Some(true)));
        match rx.try_recv() {
            Ok(Msg::Sync(o, _)) => assert_eq!(o.only.as_deref(), Some("A")),
            _ => panic!("ожидался Sync"),
        }
        assert_eq!(call(&c, "POST", "/api/include", r#"{"drive_path":"A/B"}"#).0, 400, "уже не исключена");
        // добавление связи: корень не задан, а папку не выбрали
        let (st, v) = call(&c, "POST", "/api/links", r#"{"drive_path":"c folder"}"#);
        assert_eq!(st, 400);
        assert!(v["error"].as_str().unwrap().contains("root"), "{v}");
        // свой путь, пересечения отвергаются, несуществующая папка Drive тоже
        let own = d.join("own-c");
        let body = format!(r#"{{"drive_path":"c folder","local_dir":"{}"}}"#, own.display());
        let (st, v) = call(&c, "POST", "/api/links", &body);
        assert_eq!((st, v["queued"].as_bool()), (200, Some(true)), "{v}");
        assert!(own.is_dir(), "локальная папка создана");
        assert_eq!(call(&c, "POST", "/api/links", &body).0, 400, "повтор: пересечение");
        assert_eq!(call(&c, "POST", "/api/links", r#"{"drive_path":"nope","local_dir":"/tmp/x"}"#).0, 400);
        assert_eq!(call(&c, "POST", "/api/links", r#"{"drive_path":"A/B","local_dir":"/tmp/culumbus-x/B"}"#).0, 400, "внутри связи A");
        // убрать связь
        let (st, v) = call(&c, "POST", "/api/links/remove", r#"{"drive_path":"c folder"}"#);
        assert_eq!((st, v["removed"].as_str()), (200, Some("c folder")));
        assert_eq!(call(&c, "POST", "/api/links/remove", r#"{"drive_path":"c folder"}"#).0, 404);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn journal_clear_live_and_fs_api() {
        let d = std::env::temp_dir().join(format!("culumbus-web6-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (c, _rx) = ctx(&d);
        let mut conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        events::add_many(
            &mut conn,
            &[
                events::Ev::new(1, "A", "download", "a", "", "ok"),
                events::Ev::new(2, "A", "conflict", "b", "", "warn"),
                events::Ev::new(3, "A", "error", "c", "boom", "error"),
            ],
        )
        .unwrap();
        let (_, v) = call(&c, "GET", "/api/log?limit=10", "");
        let top = v["events"][0]["id"].as_i64().unwrap();
        assert_eq!(call(&c, "GET", &format!("/api/log?after={top}"), "").1["events"].as_array().unwrap().len(), 0);
        events::add_many(&mut conn, &[events::Ev::new(4, "A", "upload", "d", "", "ok")]).unwrap();
        assert_eq!(call(&c, "GET", &format!("/api/log?after={top}"), "").1["events"].as_array().unwrap().len(), 1, "живое обновление");
        assert_eq!(call(&c, "GET", "/api/log?problems=1&since=3", "").1["events"].as_array().unwrap().len(), 1, "свежие проблемы");
        assert_eq!(call(&c, "GET", "/api/log?problems=1&since=9", "").1["events"].as_array().unwrap().len(), 0, "старые не показываются");
        assert_eq!(call(&c, "POST", "/api/log/clear", r#"{"problems":true}"#).1["cleared"], 2);
        assert_eq!(call(&c, "POST", "/api/log/clear", r#"{"kind":"download"}"#).1["cleared"], 1);
        assert_eq!(call(&c, "POST", "/api/log/clear", "{}").1["cleared"], 1);
        assert_eq!(call(&c, "GET", "/api/log", "").1["events"].as_array().unwrap().len(), 0);
        assert_eq!(call(&c, "POST", "/api/conflicts/clear", "").1["removed"], 0, "копий нет");

        // конфликты, ждущие решения
        config::add_link(&conn, "A", "/tmp/culumbus-web6-link/A").unwrap();
        let lid = config::links(&conn).unwrap()[0].id;
        crate::pending::upsert(&conn, lid, "dir/f.txt", "LocalEditCloudEdit", 100, None, None).unwrap();
        let (_, v) = call(&c, "GET", "/api/conflicts", "");
        assert_eq!(v["pending"].as_array().unwrap().len(), 1);
        assert_eq!(v["pending"][0]["drive_path"], "A/dir/f.txt");
        assert_eq!(call(&c, "GET", "/api/status", "").1["pending_conflicts"], 1);
        assert_eq!(call(&c, "POST", "/api/conflicts/resolve", r#"{"drive_path":"A/dir/f.txt","choice":"nope"}"#).0, 400);
        assert_eq!(call(&c, "POST", "/api/conflicts/resolve", r#"{"drive_path":"A/none","choice":"cloud"}"#).0, 404);
        let (st, v) = call(&c, "POST", "/api/conflicts/resolve", r#"{"drive_path":"A/dir/f.txt","choice":"local"}"#);
        assert_eq!((st, v["queued"].as_bool()), (200, Some(true)));
        assert_eq!(crate::pending::choice(&conn, lid, "dir/f.txt").as_deref(), Some("local"));
        assert!(matches!(_rx.try_recv(), Ok(Msg::Sync(..))), "решение запускает проход");

        // восстановление сохранённой копии
        let cdir = c.data.join("conflicts/conflict-100");
        let target = d.join("restore/dir/f.txt");
        std::fs::create_dir_all(cdir.join("cloud/dir")).unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(cdir.join("cloud/dir/f.txt"), "old").unwrap();
        std::fs::write(&target, "current").unwrap();
        let (_, v) = call(&c, "GET", "/api/conflicts", "");
        assert_eq!(v["copies"][0]["restorable"], false, "без записи о месте восстановить нельзя");
        assert_eq!(call(&c, "POST", "/api/conflicts/restore", r#"{"ts":100,"side":"cloud","path":"dir/f.txt"}"#).0, 409);
        crate::sync::record_dest(&cdir, "cloud", "dir/f.txt", &target);
        assert_eq!(call(&c, "GET", "/api/conflicts", "").1["copies"][0]["restorable"], true);
        assert_eq!(call(&c, "POST", "/api/conflicts/restore", r#"{"ts":100,"side":"cloud","path":"../x"}"#).0, 400);
        assert_eq!(call(&c, "POST", "/api/open-url", r#"{"url":"file:///etc/passwd"}"#).0, 502, "только http и https");
        assert_eq!(call(&c, "POST", "/api/report/save", r#"{"text":" "}"#).0, 400);
        let (st, v) = call(&c, "POST", "/api/conflicts/restore", r#"{"ts":100,"side":"cloud","path":"dir/f.txt"}"#);
        assert_eq!(st, 200, "{v}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(v["previous_saved"].as_str().unwrap()).unwrap(), "current", "текущий файл сохранён");
        assert!(!cdir.join("cloud/dir/f.txt").exists());
        assert_eq!(call(&c, "POST", "/api/conflicts/restore", r#"{"ts":100,"side":"cloud","path":"dir/f.txt"}"#).0, 404);

        // отчёт о проблеме
        let (st, v) = call(&c, "POST", "/api/report", r#"{"note":"не качается файл","title":"","with_paths":false}"#);
        assert_eq!(st, 200);
        assert!(v["body"].as_str().unwrap().contains("не качается файл"));
        assert!(v["url"].as_str().unwrap().starts_with("https://github.com/wladmerk/culumbus/issues/new?title="));

        // обзор папок
        let base = d.join("fs");
        std::fs::create_dir_all(base.join("alpha/inner")).unwrap();
        std::fs::create_dir_all(base.join(".hidden")).unwrap();
        std::fs::write(base.join("file.txt"), "x").unwrap();
        let enc = pct_encode(&base.to_string_lossy());
        let (st, v) = call(&c, "GET", &format!("/api/fs?path={enc}"), "");
        assert_eq!(st, 200);
        let names: Vec<&str> = v["dirs"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["alpha"], "только папки, скрытые не показываются");
        let (_, v) = call(&c, "GET", &format!("/api/fs?path={enc}&hidden=1"), "");
        assert_eq!(v["dirs"].as_array().unwrap().len(), 2);
        assert_eq!(call(&c, "GET", &format!("/api/fs?path={}", pct_encode(&base.join("file.txt").to_string_lossy())), "").0, 400, "файл не папка");
        assert_eq!(call(&c, "GET", "/api/fs?path=%2Fnope%2Fnothing", "").0, 404);
        let body = format!(r#"{{"path":{},"name":"new one"}}"#, serde_json::to_string(&base.to_string_lossy()).unwrap());
        assert_eq!(call(&c, "POST", "/api/fs/mkdir", &body).0, 200);
        assert!(base.join("new one").is_dir());
        let bad = format!(r#"{{"path":{},"name":"a/b"}}"#, serde_json::to_string(&base.to_string_lossy()).unwrap());
        assert_eq!(call(&c, "POST", "/api/fs/mkdir", &bad).0, 400);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ignore_and_conflict_api() {
        let d = std::env::temp_dir().join(format!("culumbus-web5-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (c, _rx) = ctx(&d);
        let (st, v) = call(&c, "GET", "/api/ignore", "");
        assert_eq!((st, v["defaults_on"].as_bool(), v["rules"].as_array().map(|a| a.len())), (200, Some(true), Some(0)));
        assert!(v["defaults"].as_array().unwrap().iter().any(|x| x == ".~lock.*#"));
        assert_eq!(call(&c, "POST", "/api/ignore", r#"{"pattern":"*.log"}"#).0, 200);
        assert_eq!(call(&c, "POST", "/api/ignore", r#"{"pattern":"*.log"}"#).0, 400, "дубль");
        assert_eq!(call(&c, "POST", "/api/ignore", r#"{"pattern":"{bad"}"#).0, 400, "неверный шаблон");
        let (_, v) = call(&c, "GET", "/api/ignore/check?path=docs%2Frun.log", "");
        assert_eq!((v["ignored"].as_bool(), v["rule"].as_str()), (Some(true), Some("*.log")));
        let (_, v) = call(&c, "GET", "/api/ignore/check?path=docs/.~lock.a.docx%23", "");
        assert_eq!(v["rule"], ".~lock.*#");
        let (_, v) = call(&c, "GET", "/api/ignore/check?path=docs/a.docx", "");
        assert_eq!(v["ignored"], false);
        assert_eq!(call(&c, "POST", "/api/ignore/remove", r#"{"pattern":"*.log"}"#).0, 200);
        assert_eq!(call(&c, "POST", "/api/ignore/remove", r#"{"pattern":"*.log"}"#).0, 404);
        // журнал: фильтр по нескольким видам
        let mut conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        events::add_many(&mut conn, &[
            events::Ev::new(1, "A", "download", "a", "", "ok"),
            events::Ev::new(2, "A", "upload", "b", "", "ok"),
            events::Ev::new(3, "A", "error", "c", "boom", "error"),
        ]).unwrap();
        let (_, v) = call(&c, "GET", "/api/log?kind=download,upload&limit=10", "");
        assert_eq!(v["events"].as_array().unwrap().len(), 2);
        let (_, v) = call(&c, "GET", "/api/log?problems=1", "");
        assert_eq!(v["events"][0]["kind"], "error");
        // копии конфликтов: новые первыми, обе стороны
        let base = c.data.join("conflicts");
        for (stamp, side, name) in [(100, "local", "x/old.txt"), (200, "cloud", "new.txt")] {
            let p = base.join(format!("conflict-{stamp}")).join(side).join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "12345").unwrap();
        }
        let (_, v) = call(&c, "GET", "/api/conflicts", "");
        let copies = v["copies"].as_array().unwrap();
        assert_eq!(copies.len(), 2);
        assert_eq!((copies[0]["ts"].as_i64(), copies[0]["side"].as_str(), copies[0]["path"].as_str(), copies[0]["size"].as_i64()), (Some(200), Some("cloud"), Some("new.txt"), Some(5)));
        assert_eq!(copies[1]["path"], "x/old.txt");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn google_keys_and_login_api() {
        let d = std::env::temp_dir().join(format!("culumbus-web6-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (c, _rx) = ctx(&d);
        let (_, v) = call(&c, "GET", "/api/google", "");
        assert_eq!((v["client"].as_bool(), v["signed_in"].as_bool()), (Some(false), Some(false)));
        // без ключей войти нельзя
        assert_eq!(call(&c, "POST", "/api/google/login/start", "").0, 400);
        // клиент не того типа: понятное объяснение
        let (st, v) = call(&c, "POST", "/api/google/client", &json!({"json": r#"{"web":{"client_id":"a","client_secret":"b"}}"#}).to_string());
        assert_eq!(st, 400);
        assert!(v["error"].as_str().unwrap().contains("Desktop"), "{v}");
        assert_eq!(call(&c, "POST", "/api/google/client", &json!({"json": "not json"}).to_string()).0, 400);
        assert_eq!(call(&c, "POST", "/api/google/client", r#"{"client_id":"only-id"}"#).0, 400, "нужны оба поля");
        // файл целиком
        let file = r#"{"installed":{"client_id":"123-abc.apps.googleusercontent.com","client_secret":"GOCSPX-test","auth_uri":"https://accounts.google.com/o/oauth2/auth","token_uri":"https://oauth2.googleapis.com/token"}}"#;
        assert_eq!(call(&c, "POST", "/api/google/client", &json!({"json": file}).to_string()).0, 200);
        let p = d.join("client.json");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), file);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600, "секрет только для владельца");
        // ввод вручную тоже собирает корректный файл
        let (st, _) = call(&c, "POST", "/api/google/client", r#"{"client_id":"id2.apps.googleusercontent.com","client_secret":"sec2"}"#);
        assert_eq!(st, 200);
        let (_, v) = call(&c, "GET", "/api/google", "");
        assert_eq!(v["client"], true);
        assert!(v["client_hint"].as_str().unwrap().ends_with("content.com") && !v.to_string().contains("sec2"), "секрет не показываем: {v}");
        // начало входа: адрес Google с PKCE и state, возврат на порт интерфейса
        let (st, v) = call(&c, "POST", "/api/google/login/start", "");
        assert_eq!(st, 200);
        let url = v["url"].as_str().unwrap();
        assert!(url.starts_with("https://accounts.google.com/") && url.contains("code_challenge_method=S256") && url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8484"), "{url}");
        // ответ с чужим state отвергается (даже с верным адресом возврата)
        let (st, v) = call(&c, "POST", "/api/google/login/finish", &json!({"redirect_url": "http://127.0.0.1:8484/?code=abc&state=WRONG"}).to_string());
        assert_eq!(st, 400);
        assert!(v["error"].as_str().unwrap().contains("does not match"), "{v}");
        // после неудачи начатый вход сброшен: повторная попытка требует новой кнопки
        let (st, v) = call(&c, "POST", "/api/google/login/finish", &json!({"redirect_url": "?code=abc&state=x"}).to_string());
        assert_eq!(st, 400);
        assert!(v["error"].as_str().unwrap().contains("not started"), "{v}");
        // выход убирает токен
        std::fs::write(d.join("token.json"), "{}").unwrap();
        assert_eq!(call(&c, "GET", "/api/google", "").1["signed_in"], true);
        assert_eq!(call(&c, "POST", "/api/google/logout", "").0, 200);
        assert!(!d.join("token.json").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn redirect_parsing_and_callback() {
        assert_eq!(parse_redirect("http://127.0.0.1:8484/?code=4%2F0Ab&state=S&scope=x").unwrap(), ("4/0Ab".into(), "S".into()));
        assert_eq!(parse_redirect("?code=c&state=s#frag").unwrap(), ("c".into(), "s".into()));
        assert!(parse_redirect("http://127.0.0.1:8484/?error=access_denied&state=s").unwrap_err().contains("denied"));
        assert!(parse_redirect("http://127.0.0.1:8484/").unwrap_err().contains("no `code`"));
        assert!(parse_redirect("garbage").is_err());
        // callback без cookie: проверяет state; чужой state приводит на экран с ошибкой, не к входу
        let d = std::env::temp_dir().join(format!("culumbus-web7-{}", std::process::id()));
        let (c, _rx) = ctx(&d);
        let (r, _) = handle(&c, &req("GET", "/?code=abc&state=nope", &[]));
        assert_eq!(r.status, 302);
        let loc = &r.headers.iter().find(|(k, _)| k == "Location").unwrap().1;
        assert!(loc.starts_with("/#/connect?error="), "{loc}");
        assert!(r.headers.iter().all(|(k, _)| k != "Set-Cookie"), "callback не выдаёт доступ к интерфейсу");
        let (r, _) = handle(&c, &req("GET", "/?error=access_denied", &[]));
        assert!(r.headers.iter().any(|(k, v)| k == "Location" && v.starts_with("/#/connect?error=")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn real_socket_roundtrip() {
        let d = std::env::temp_dir().join(format!("culumbus-web3-{}", std::process::id()));
        let (c, _rx) = ctx(&d);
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
        let page = ask("/", &format!("Cookie: culumbus={}\r\n", c.token));
        assert!(page.contains("Content-Security-Policy") && page.contains("X-Frame-Options: DENY"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
