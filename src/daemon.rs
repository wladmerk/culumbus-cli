//! Демон и связь с ним. Протокол: Unix-сокет, один запрос и один ответ, по одной строке JSON.
//! Запросы: {"cmd":"status"} | {"cmd":"sync","path":?,"dry_run":?,"allow_deletes":?} | {"cmd":"reload"} | {"cmd":"stop"}.
//! Все проходы выполняются в одном потоке по очереди: запрос `sync` ждёт своей очереди и получает итог прохода.
//! ponytail: SIGTERM убивает процесс как есть (запись безопасна: временные файлы, база после действий);
//! устаревший файл сокета после этого убирается при следующем запуске.
use crate::{
    config, state,
    sync::{self, CycleOpts, Report},
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::{UnixListener, UnixStream}},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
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

enum Msg {
    Sync(CycleOpts, Sender<Value>),
    Status(Sender<Value>),
    Reload(Sender<Value>),
    Stop(Sender<Value>),
}

fn parse(req: &Value, reply: Sender<Value>) -> Result<Msg, String> {
    Ok(match req["cmd"].as_str().ok_or("no cmd")? {
        "status" => Msg::Status(reply),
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

fn serve(stream: UnixStream, tx: Sender<Msg>) {
    let mut line = String::new();
    if BufReader::new(&stream).read_line(&mut line).is_err() {
        return;
    }
    let (rtx, rrx) = mpsc::channel();
    let answer = match serde_json::from_str::<Value>(&line).map_err(|e| e.to_string()).and_then(|r| parse(&r, rtx)) {
        Ok(m) => {
            if tx.send(m).is_err() {
                json!({"ok": false, "error": "daemon is stopping"})
            } else {
                rrx.recv_timeout(Duration::from_secs(3600)).unwrap_or_else(|_| json!({"ok": false, "error": "timeout"}))
            }
        }
        Err(e) => json!({"ok": false, "error": e}),
    };
    let _ = (&stream).write_all(format!("{answer}\n").as_bytes());
}

struct Status {
    started: Instant,
    passes: u64,
    state: &'static str,
    last: Option<Value>,
    failures: u32,
}

fn passed(result: &Result<Vec<Report>, String>) -> Value {
    match result {
        Ok(r) => json!({"ok": true, "reports": r.iter().map(Report::to_json).collect::<Vec<_>>()}),
        Err(e) => json!({"ok": false, "error": e}),
    }
}

/// Запускает проход, обновляет состояние и журнал.
fn run_cycle(conn: &mut rusqlite::Connection, st: &mut Status, c: &CycleOpts) -> Value {
    let result = sync::cycle(conn, c);
    if !c.dry_run {
        sync::record_pass(conn, &result);
    }
    st.passes += 1;
    match &result {
        Ok(reports) => {
            st.failures = 0;
            st.state = "idle";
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
            st.failures += 1;
            st.state = if e.contains("invalid_grant") { "needs_reauth" } else { "error" };
            log(&format!("pass failed ({}): {e}", st.state));
        }
    }
    let v = passed(&result);
    st.last = Some(json!({"time": now(), "result": v}));
    v
}

fn status_json(conn: &rusqlite::Connection, st: &Status) -> Value {
    json!({
        "ok": true,
        "running": true,
        "pid": std::process::id(),
        "state": st.state,
        "uptime_s": st.started.elapsed().as_secs(),
        "passes": st.passes,
        "poll_interval": config::get(conn, "poll-interval").ok(),
        "links": config::links(conn).map(|l| l.len()).unwrap_or(0),
        "last_pass": st.last,
    })
}

/// Занять сокет: если по нему уже отвечают, демон работает; устаревший файл убирается.
fn bind() -> Result<UnixListener, String> {
    let path = config::socket_path()?;
    if UnixStream::connect(&path).is_ok() {
        return Err(format!("daemon is already running ({})", path.display()));
    }
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    Ok(l)
}

/// Главный цикл демона. Возвращается после команды stop.
pub fn run() -> Result<(), String> {
    let listener = bind()?;
    let sock = config::socket_path()?;
    let mut conn = state::open_db(&config::db_path()?.to_string_lossy())?;
    let (tx, rx): (Sender<Msg>, Receiver<Msg>) = mpsc::channel();
    let tx2 = tx.clone();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let t = tx2.clone();
            std::thread::spawn(move || serve(s, t));
        }
    });
    log(&format!("daemon started (pid {}), socket {}", std::process::id(), sock.display()));
    let mut st = Status { started: Instant::now(), passes: 0, state: "starting", last: None, failures: 0 };
    let mut first = true;
    loop {
        // после сбоя пауза растёт вдвое (до 16 раз), чтобы не долбить сеть
        let base = config::get(&conn, "poll-interval").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(30);
        let wait = if first { Duration::ZERO } else { Duration::from_secs(base * (1u64 << st.failures.min(4))) };
        first = false;
        match rx.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => {
                run_cycle(&mut conn, &mut st, &CycleOpts::default());
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Ok(Msg::Sync(c, reply)) => {
                let v = run_cycle(&mut conn, &mut st, &c);
                let _ = reply.send(v);
            }
            Ok(Msg::Status(reply)) => {
                let _ = reply.send(status_json(&conn, &st));
                // запрос статуса не должен сдвигать расписание: следующий проход через полный интервал
            }
            Ok(Msg::Reload(reply)) => {
                // связи и настройки читаются из базы на каждом проходе: достаточно запустить проход сейчас
                let v = run_cycle(&mut conn, &mut st, &CycleOpts::default());
                let _ = reply.send(v);
            }
            Ok(Msg::Stop(reply)) => {
                let _ = reply.send(json!({"ok": true}));
                break;
            }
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
        assert!(matches!(parse(&json!({"cmd": "status"}), tx.clone()), Ok(Msg::Status(_))));
        match parse(&json!({"cmd": "sync", "path": "a/b", "dry_run": true}), tx.clone()) {
            Ok(Msg::Sync(c, _)) => assert_eq!((c.only.as_deref(), c.dry_run, c.allow_deletes), (Some("a/b"), true, false)),
            _ => panic!("sync"),
        }
        assert!(parse(&json!({"cmd": "dance"}), tx.clone()).is_err());
        assert!(parse(&json!({}), tx).is_err());
    }

    #[test]
    fn daemon_roundtrip() {
        let d = std::env::temp_dir().join(format!("gdsync-daemon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::env::set_var("GDSYNC_DIR", &d);
        std::env::set_var("GDSYNC_SOCK", d.join("t.sock"));
        let h = std::thread::spawn(run);
        let t0 = Instant::now();
        while !is_running() {
            assert!(t0.elapsed() < Duration::from_secs(10), "daemon did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        let t = Duration::from_secs(10);
        let s = request(&json!({"cmd": "status"}), t).unwrap();
        assert_eq!((s["running"].as_bool(), s["links"].as_u64()), (Some(true), Some(0)));
        // без связей проход не ходит в сеть и возвращает пустой итог
        let r = request(&json!({"cmd": "sync"}), t).unwrap();
        assert_eq!((r["ok"].as_bool(), r["reports"].as_array().map(|a| a.len())), (Some(true), Some(0)));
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
