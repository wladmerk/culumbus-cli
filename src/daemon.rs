//! Демон и связь с ним. Протокол: Unix-сокет, один запрос и один ответ, по одной строке JSON.
//! Запросы: {"cmd":"status"} | {"cmd":"pause"} | {"cmd":"resume"} | {"cmd":"sync","path":?,"dry_run":?,"allow_deletes":?}
//! | {"cmd":"reload"} | {"cmd":"stop"} | {"cmd":"ui-code","ttl":?} (одноразовый код входа в веб-интерфейс).
//! `status`, `pause` и `resume` отвечает поток соединения сам, мгновенно, даже когда идёт долгий проход.
//! Остальное идёт в главный поток: проходы выполняются в нём строго по очереди, `sync` ждёт своей очереди
//! и получает итог прохода.
//! ponytail: SIGTERM убивает процесс как есть (запись безопасна: временные файлы, база после действий);
//! устаревший файл сокета после этого убирается при следующем запуске.
use crate::{
    config,
    rules::{Filter, Rules},
    state,
    sync::{self, CycleOpts, Live, Report},
    watch::Watch,
    web,
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::{UnixListener, UnixStream}},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc, Mutex, MutexGuard, RwLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// ЧЧ:ММ:СС по UTC для журнала (journald под systemd добавляет своё время).
fn hms(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600 % 24, secs / 60 % 60, secs % 60)
}

fn log(msg: &str) {
    eprintln!("[{} UTC] {msg}", hms(now()));
}

/// Запрос к работающему демону. `Err` с "not running": демона нет.
pub fn request(req: &Value, timeout: Duration) -> Result<Value, String> {
    let path = config::socket_path()?;
    let mut s = UnixStream::connect(&path).map_err(|e| format!("daemon is not running ({}: {e})", path.display()))?;
    s.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    s.write_all(format!("{req}\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).map_err(|e| format!("no answer from daemon: {e}"))?;
    serde_json::from_str(&line).map_err(|e| format!("bad answer from daemon: {e}"))
}

pub fn is_running() -> bool {
    config::socket_path().ok().map_or(false, |p| UnixStream::connect(p).is_ok())
}

pub(crate) enum Msg {
    /// Событие inotify в папке связи или просьба проверить «сейчас» (после `resume`).
    DiskEvent,
    Sync(CycleOpts, Sender<Value>),
    Reload(Sender<Value>),
    Stop(Sender<Value>),
}

/// Что видно снаружи; обновляет главный поток, читают потоки соединений.
pub(crate) struct Status {
    started: Instant,
    passes: u64,
    state: &'static str,
    last: Option<Value>,
    failures: u32,
    watching: usize,
    watch_failed: Vec<String>,
    poll_interval: u64,
    links: usize,
    /// Когда ожидается следующий проход по таймеру (секунды с начала эпохи).
    next_poll_epoch: u64,
}

pub(crate) type Shared = Arc<Mutex<Status>>;

pub(crate) fn new_shared() -> Shared {
    Arc::new(Mutex::new(Status {
        started: Instant::now(),
        passes: 0,
        state: "starting",
        last: None,
        failures: 0,
        watching: 0,
        watch_failed: vec![],
        poll_interval: 30,
        links: 0,
        next_poll_epoch: now(),
    }))
}

pub(crate) fn lock(s: &Shared) -> MutexGuard<'_, Status> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn status_json(st: &Status, live: &Live) -> Value {
    json!({
        "ok": true,
        "running": true,
        "pid": std::process::id(),
        "state": if live.is_paused() { "paused" } else { st.state },
        "paused": live.is_paused(),
        "uptime_s": st.started.elapsed().as_secs(),
        "passes": st.passes,
        "poll_interval": st.poll_interval,
        "next_poll_in_s": st.next_poll_epoch.saturating_sub(now()),
        "links": st.links,
        "watching": st.watching,
        "watch_failed": st.watch_failed,
        "progress": live.snapshot(),
        "last_pass": st.last,
        "crash": crate::crash::brief(),
    })
}

fn persist_paused(paused: bool) {
    if let Ok(p) = config::db_path() {
        if let Ok(c) = state::open_db(&p.to_string_lossy()) {
            let _ = config::set_paused(&c, paused);
        }
    }
}

/// Команды, на которые поток соединения отвечает сам, не дожидаясь главного потока.
pub(crate) fn direct(cmd: &str, shared: &Shared, live: &Live, tx: &Sender<Msg>) -> Option<Value> {
    match cmd {
        "status" => Some(status_json(&lock(shared), live)),
        "pause" => {
            live.set_paused(true);
            persist_paused(true);
            log("paused");
            Some(json!({"ok": true, "paused": true}))
        }
        "resume" => {
            live.set_paused(false);
            persist_paused(false);
            log("resumed");
            let _ = tx.send(Msg::DiskEvent); // проверить сразу, не дожидаясь таймера
            Some(json!({"ok": true, "paused": false}))
        }
        _ => None,
    }
}

fn parse(req: &Value, reply: Sender<Value>) -> Result<Msg, String> {
    Ok(match req["cmd"].as_str().ok_or("no cmd")? {
        "reload" => Msg::Reload(reply),
        "stop" => Msg::Stop(reply),
        "sync" => Msg::Sync(
            CycleOpts {
                only: req["path"].as_str().map(String::from),
                dry_run: req["dry_run"].as_bool().unwrap_or(false),
                allow_deletes: req["allow_deletes"].as_bool().unwrap_or(false),
            },
            reply,
        ),
        other => return Err(format!("unknown cmd `{other}`")),
    })
}

fn serve(stream: UnixStream, tx: Sender<Msg>, shared: Shared, live: Arc<Live>) {
    let mut line = String::new();
    if BufReader::new(&stream).read_line(&mut line).is_err() {
        return;
    }
    let req = serde_json::from_str::<Value>(&line).map_err(|e| e.to_string());
    let answer = match req {
        Err(e) => json!({"ok": false, "error": e}),
        // одноразовый код входа в веб-интерфейс: только здесь, по сокету (0600), в веб-API такой команды нет
        Ok(r) if r["cmd"].as_str() == Some("ui-code") => match crate::web::issue_login_code(r["ttl"].as_u64()) {
            Ok(code) => json!({"ok": true, "code": code}),
            Err(e) => json!({"ok": false, "error": e}),
        },
        Ok(r) => match r["cmd"].as_str().and_then(|c| direct(c, &shared, &live, &tx)) {
            Some(v) => v,
            None => {
                let (rtx, rrx) = mpsc::channel();
                match parse(&r, rtx) {
                    Err(e) => json!({"ok": false, "error": e}),
                    Ok(m) => {
                        if tx.send(m).is_err() {
                            json!({"ok": false, "error": "daemon is stopping"})
                        } else {
                            rrx.recv_timeout(Duration::from_secs(3600)).unwrap_or_else(|_| json!({"ok": false, "error": "timeout"}))
                        }
                    }
                }
            }
        },
    };
    let _ = (&stream).write_all(format!("{answer}\n").as_bytes());
}

fn passed(result: &Result<Vec<Report>, String>) -> Value {
    match result {
        Ok(r) => json!({"ok": true, "reports": r.iter().map(Report::to_json).collect::<Vec<_>>()}),
        Err(e) => json!({"ok": false, "error": e}),
    }
}

/// Запускает проход, обновляет состояние и журнал. Второй результат: нужен ли быстрый повтор
/// (файл на диске ещё пишут, загрузку отложили).
/// Проход, который не роняет демон: паника записывается (`crash.json`), демон отвечает ошибкой и живёт дальше.
fn run_cycle(conn: &mut rusqlite::Connection, shared: &Shared, live: &Live, c: &CycleOpts) -> (Value, bool) {
    match crate::crash::guarded(|| run_cycle_inner(conn, shared, live, c)) {
        Ok(r) => r,
        Err(msg) => {
            log(&format!("the pass crashed: {msg} (see the web interface, `culumbus report`)"));
            {
                let mut st = lock(shared);
                st.state = "error";
                st.failures = st.failures.saturating_add(1);
            }
            live.end();
            (json!({"ok": false, "error": format!("internal error: {msg}")}), false)
        }
    }
}

fn run_cycle_inner(conn: &mut rusqlite::Connection, shared: &Shared, live: &Live, c: &CycleOpts) -> (Value, bool) {
    if c.dry_run {
        // пробный проход ничего не меняет: не считается проходом, не трогает состояние демона и расписание
        let result = sync::cycle(conn, c, live);
        return (passed(&result), false);
    }
    lock(shared).state = "syncing";
    let result = sync::cycle(conn, c, live);
    if !c.dry_run {
        sync::record_pass(conn, &result);
    }
    let mut retry = false;
    let mut state_now = "idle";
    let mut failed = false;
    match &result {
        Ok(reports) => {
            retry = reports.iter().any(|r| r.hot > 0);
            for r in reports.iter().filter(|r| !r.ok() || r.moves > 0 || r.recorded > 0 || r.deleted > 0 || r.conflicts > 0 || !r.skipped.is_empty()) {
                log(&r.summary());
                for e in r.skipped.iter().take(5) {
                    log(&format!("  skipped: {e}"));
                }
                for e in r.errors.iter().take(5) {
                    log(&format!("  error: {e}"));
                }
            }
        }
        Err(e) => {
            failed = true;
            state_now = if e.contains("invalid_grant") { "needs_reauth" } else { "error" };
            log(&format!("pass failed ({state_now}): {e}"));
        }
    }
    let v = passed(&result);
    let mut st = lock(shared);
    st.passes += 1;
    st.failures = if failed { st.failures + 1 } else { 0 };
    st.state = state_now;
    st.last = Some(json!({"time": now(), "result": v}));
    (v, retry)
}

fn start_ui(conn: &rusqlite::Connection, shared: &Shared, live: &Arc<Live>, tx: &Sender<Msg>, port: u16) -> Result<std::net::SocketAddr, String> {
    let listen: std::net::IpAddr = config::get(conn, "ui-listen")?.parse().map_err(|_| "bad ui-listen".to_string())?;
    let ctx = Arc::new(web::Ctx {
        shared: shared.clone(),
        live: live.clone(),
        tx: tx.clone(),
        token: web::ensure_token()?,
        db: config::db_path()?,
        dir: config::dir()?,
        hosts: web::allowed_hosts(&config::get(conn, "ui-hosts")?),
        tree: Default::default(),
        data: config::data_dir()?,
        port,
        oauth: Default::default(),
    });
    web::start(ctx, listen, port)
}

/// Занять сокет: если по нему уже отвечают, демон работает; устаревший файл убирается.
fn bind() -> Result<UnixListener, String> {
    let path = config::socket_path()?;
    if UnixStream::connect(&path).is_ok() {
        return Err(format!("daemon is already running ({})", path.display()));
    }
    let _ = std::fs::remove_file(&path);
    // сокет сразу создаётся с правами 0600: между bind и chmod к нему не успеет подключиться чужой пользователь
    // SAFETY: umask только меняет маску процесса и возвращает прежнюю.
    let old = unsafe { libc::umask(0o177) };
    let bound = UnixListener::bind(&path);
    unsafe { libc::umask(old) };
    let l = bound.map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    Ok(l)
}

/// Привести общий фильтр слежения (корни связей и игнор-правила) к тому, что в базе. `last`: отпечаток прошлого состояния.
fn refresh_filter(conn: &rusqlite::Connection, filter: &RwLock<Filter>, last: &mut String) {
    let links = config::links(conn).unwrap_or_default();
    let user = config::ignore_rules(conn).unwrap_or_default();
    let defaults = config::get(conn, "ignore-defaults").map_or(true, |v| v == "on");
    let fp = format!("{:?}|{:?}|{defaults}", links.iter().map(|l| &l.local_dir).collect::<Vec<_>>(), user);
    if fp == *last {
        return;
    }
    *last = fp;
    let rules = Rules::build(&user, defaults).unwrap_or_else(|e| {
        log(&format!("bad ignore rule ({e}); using the built-in list only"));
        Rules::default()
    });
    if let Ok(mut f) = filter.write() {
        *f = Filter { roots: links.into_iter().map(|l| l.local_dir.into()).collect(), rules };
    }
}

/// Тишина после последнего события на диске, после которой запускается проход.
const DEBOUNCE: Duration = Duration::from_millis(500);
/// Но не позже этого от первого события, если события не прекращаются.
const MAX_BATCH: Duration = Duration::from_secs(5);
/// Повтор прохода, если загрузку файла отложили из-за того, что его ещё пишут.
const RETRY_HOT: Duration = Duration::from_millis(2500);

/// Главный цикл демона. Возвращается после команды stop.
///
/// Проход запускается: по таймеру `poll-interval` (облако), после события на диске (inotify, с задержкой
/// `DEBOUNCE`), по команде CLI и повтором, если файл ещё пишут. Проходы идут строго по очереди в этом потоке.
/// На паузе автоматические проходы не запускаются, идущий проход останавливается между действиями.
pub fn run() -> Result<(), String> {
    let listener = bind()?;
    let sock = config::socket_path()?;
    let mut conn = state::open_db(&config::db_path()?.to_string_lossy())?;
    let live = Arc::new(Live::new(config::is_paused(&conn)));
    let shared: Shared = new_shared();
    let (tx, rx): (Sender<Msg>, Receiver<Msg>) = mpsc::channel();
    {
        let (tx2, shared2, live2) = (tx.clone(), shared.clone(), live.clone());
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let (t, sh, lv) = (tx2.clone(), shared2.clone(), live2.clone());
                std::thread::spawn(move || serve(s, t, sh, lv));
            }
        });
    }
    // службы, записанные старой версией из AppImage, указывают на исчезнувшее временное монтирование
    {
        let tray_on = config::get(&conn, "tray").map_or(false, |v| v == "on");
        std::thread::spawn(move || crate::desktop::heal_units(tray_on));
    }
    // веб-интерфейс (порт 0 в настройке `ui-port`: выключен); сбой запуска демону не мешает
    match config::get(&conn, "ui-port").ok().and_then(|v| v.parse::<u16>().ok()).unwrap_or(8484) {
        0 => {}
        port => match start_ui(&conn, &shared, &live, &tx, port) {
            Ok(a) => log(&format!("web interface: http://{a}/ (open it with `culumbus ui`)")),
            Err(e) => log(&format!("web interface is off: {e}")),
        },
    }
    let txw = tx.clone();
    let filter = Arc::new(RwLock::new(Filter::default()));
    let mut filter_fp = String::new();
    let mut watch = match Watch::new(
        move || {
            let _ = txw.send(Msg::DiskEvent);
        },
        filter.clone(),
    ) {
        Ok(w) => Some(w),
        Err(e) => {
            log(&format!("inotify is unavailable ({e}); polling only"));
            None
        }
    };
    log(&format!(
        "daemon started (pid {}), socket {}{}",
        std::process::id(),
        sock.display(),
        if live.is_paused() { ", PAUSED" } else { "" }
    ));
    let mut next_poll = Instant::now(); // первый проход сразу
    let mut dirty: Option<(Instant, Instant)> = None; // (первое, последнее) событие на диске
    let mut retry_at: Option<Instant> = None;
    loop {
        refresh_filter(&conn, &filter, &mut filter_fp);
        {
            let mut st = lock(&shared);
            st.poll_interval = config::get(&conn, "poll-interval").ok().and_then(|v| v.parse().ok()).unwrap_or(30);
            st.links = config::links(&conn).map(|l| l.len()).unwrap_or(0) + config::pick_links(&conn).map(|l| l.len()).unwrap_or(0);
            if let Some(w) = watch.as_mut() {
                drop(st);
                let dirs: Vec<String> = config::links(&conn).unwrap_or_default().into_iter().map(|l| l.local_dir).collect();
                for m in w.sync_dirs(&dirs) {
                    log(&m);
                }
                let mut flat: Vec<String> = config::root_files_links(&conn).unwrap_or_default().into_iter().map(|l| l.local_dir).collect();
                flat.extend(config::pick_links(&conn).unwrap_or_default().into_iter().map(|l| l.local_dir));
                for m in w.sync_flat(&flat) {
                    log(&m);
                }
                let mut st = lock(&shared);
                st.watching = w.count();
                st.watch_failed = w.failed.clone();
            }
        }
        let deadline = [
            Some(next_poll),
            dirty.map(|(first, last)| (last + DEBOUNCE).min(first + MAX_BATCH)),
            retry_at,
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(next_poll);
        let mut ran = false;
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                let t = Instant::now();
                let due = t >= next_poll
                    || dirty.map_or(false, |(first, last)| t >= (last + DEBOUNCE).min(first + MAX_BATCH))
                    || retry_at.map_or(false, |r| t >= r);
                if due {
                    if live.is_paused() {
                        lock(&shared).state = "paused";
                        retry_at = None;
                    } else {
                        let (_, retry) = run_cycle(&mut conn, &shared, &live, &CycleOpts::default());
                        retry_at = retry.then(|| Instant::now() + RETRY_HOT);
                    }
                    ran = true;
                }
            }
            Ok(Msg::DiskEvent) => {
                if !live.is_paused() {
                    let t = Instant::now();
                    dirty = Some(dirty.map_or((t, t), |(first, _)| (first, t)));
                }
            }
            Ok(Msg::Sync(c, reply)) => {
                if live.is_paused() && !c.dry_run {
                    let _ = reply.send(json!({"ok": false, "error": "synchronization is paused: run `culumbus resume`"}));
                } else {
                    let (v, retry) = run_cycle(&mut conn, &shared, &live, &c);
                    if !c.dry_run {
                        // настоящий проход разобрал и накопившиеся события; пробный расписание не трогает
                        ran = true;
                        retry_at = retry.then(|| Instant::now() + RETRY_HOT);
                    }
                    let _ = reply.send(v);
                }
            }
            Ok(Msg::Reload(reply)) => {
                if live.is_paused() {
                    let _ = reply.send(json!({"ok": false, "error": "synchronization is paused"}));
                } else {
                    // связи и настройки читаются из базы на каждом проходе: достаточно запустить проход сейчас
                    let (v, retry) = run_cycle(&mut conn, &shared, &live, &CycleOpts::default());
                    ran = true;
                    retry_at = retry.then(|| Instant::now() + RETRY_HOT);
                    let _ = reply.send(v);
                }
            }
            Ok(Msg::Stop(reply)) => {
                let _ = reply.send(json!({"ok": true}));
                break;
            }
        }
        if ran {
            dirty = None;
            // после сбоя пауза растёт вдвое (до 16 раз), чтобы не долбить сеть
            let (base, failures) = {
                let st = lock(&shared);
                (st.poll_interval, st.failures)
            };
            let wait = Duration::from_secs(base * (1u64 << failures.min(4)));
            next_poll = Instant::now() + wait;
            lock(&shared).next_poll_epoch = now() + wait.as_secs();
        }
    }
    let _ = std::fs::remove_file(&sock);
    log("daemon stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hms_format() {
        assert_eq!(hms(0), "00:00:00");
        assert_eq!(hms(3661), "01:01:01");
        assert_eq!(hms(86_400 + 5), "00:00:05");
    }

    #[test]
    fn parse_requests() {
        let (tx, _rx) = mpsc::channel();
        match parse(&json!({"cmd": "sync", "path": "a/b", "dry_run": true}), tx.clone()) {
            Ok(Msg::Sync(c, _)) => assert_eq!((c.only.as_deref(), c.dry_run, c.allow_deletes), (Some("a/b"), true, false)),
            _ => panic!("sync"),
        }
        assert!(matches!(parse(&json!({"cmd": "reload"}), tx.clone()), Ok(Msg::Reload(_))));
        assert!(matches!(parse(&json!({"cmd": "stop"}), tx.clone()), Ok(Msg::Stop(_))));
        // status, pause, resume отвечает поток соединения, до главного потока они не доходят
        assert!(parse(&json!({"cmd": "status"}), tx.clone()).is_err());
        assert!(parse(&json!({"cmd": "dance"}), tx.clone()).is_err());
        assert!(parse(&json!({}), tx).is_err());
    }

    #[test]
    fn daemon_roundtrip() {
        let d = std::env::temp_dir().join(format!("culumbus-daemon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::env::set_var("CULUMBUS_DIR", &d);
        std::env::set_var("CULUMBUS_SOCK", d.join("t.sock"));
        {
            // веб-интерфейс в этом тесте не нужен (и не должен занимать настоящий порт)
            let c = state::open_db(&config::db_path().unwrap().to_string_lossy()).unwrap();
            config::set(&c, "ui-port", "0").unwrap();
        }
        let h = std::thread::spawn(run);
        let t0 = Instant::now();
        while !is_running() {
            assert!(t0.elapsed() < Duration::from_secs(10), "daemon did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        let t = Duration::from_secs(10);
        let s = request(&json!({"cmd": "status"}), t).unwrap();
        assert_eq!((s["running"].as_bool(), s["links"].as_u64(), s["paused"].as_bool()), (Some(true), Some(0), Some(false)));
        assert_eq!(s["progress"]["active"], false);
        // одноразовый код входа выдаётся по сокету
        let c = request(&json!({"cmd": "ui-code"}), t).unwrap();
        assert_eq!(c["ok"], true);
        assert_eq!(c["code"].as_str().map(str::len), Some(32), "{c}");
        // без связей проход не ходит в сеть и возвращает пустой итог
        let r = request(&json!({"cmd": "sync"}), t).unwrap();
        assert_eq!((r["ok"].as_bool(), r["reports"].as_array().map(|a| a.len())), (Some(true), Some(0)));
        // пауза: мгновенно, видна в статусе, переживает перезапуск (флаг в базе), настоящий sync отклоняется
        let p = request(&json!({"cmd": "pause"}), t).unwrap();
        assert_eq!(p["paused"], true);
        let s = request(&json!({"cmd": "status"}), t).unwrap();
        assert_eq!((s["paused"].as_bool(), s["state"].as_str()), (Some(true), Some("paused")));
        let c = state::open_db(&config::db_path().unwrap().to_string_lossy()).unwrap();
        assert!(config::is_paused(&c));
        let r = request(&json!({"cmd": "sync"}), t).unwrap();
        assert_eq!(r["ok"], false);
        assert!(r["error"].as_str().unwrap().contains("paused"));
        assert_eq!(request(&json!({"cmd": "sync", "dry_run": true}), t).unwrap()["ok"], true, "план можно и на паузе");
        let r = request(&json!({"cmd": "resume"}), t).unwrap();
        assert_eq!(r["paused"], false);
        assert!(!config::is_paused(&c));
        assert_eq!(request(&json!({"cmd": "status"}), t).unwrap()["paused"], false);
        // второй демон не стартует
        assert!(run().unwrap_err().contains("already running"));
        assert_eq!(request(&json!({"cmd": "dance"}), t).unwrap()["ok"], false);
        assert_eq!(request(&json!({"cmd": "stop"}), t).unwrap()["ok"], true);
        h.join().unwrap().unwrap();
        assert!(!is_running());
        assert!(!d.join("t.sock").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
