//! Общие помощники команд: база, вывод, вход, проход синхронизации.
use culumbus::{
    config, daemon, state,
    sync::{self, CycleOpts, Report},
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) fn db() -> Result<Connection, String> {
    let dir = config::dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    state::open_db(&config::db_path()?.to_string_lossy())
}

/// Поднимает остановленный демон: службой systemd, если она установлена, иначе процессом `culumbus daemon`; ждёт до 15 секунд.
/// Ссылка для доступа через Tailscale: имя этого узла, `tailscale serve` на порт интерфейса, имя в `ui-hosts`.
/// Интерфейс остаётся на 127.0.0.1: наружу его выставляет только Tailscale, и только для вашей сети.
pub(crate) fn tailscale_link(conn: &rusqlite::Connection, port: &str) -> Result<String, String> {
    let ts = |args: &[&str]| std::process::Command::new("tailscale").args(args).stdin(std::process::Stdio::null()).output();
    let st = ts(&["status", "--json"]).map_err(|e| format!("tailscale is not installed or not in PATH ({e}): https://tailscale.com/download"))?;
    let v: Value = serde_json::from_slice(&st.stdout).map_err(|_| "tailscale is not running: start it with `sudo tailscale up`".to_string())?;
    if v["BackendState"].as_str() != Some("Running") {
        return Err(format!("tailscale is not connected (state: {}): run `sudo tailscale up`", v["BackendState"].as_str().unwrap_or("unknown")));
    }
    let name = v["Self"]["DNSName"].as_str().unwrap_or("").trim_end_matches('.').to_string();
    if name.is_empty() {
        return Err("tailscale gave no name for this machine: enable MagicDNS and HTTPS in the Tailscale admin console".into());
    }
    // публикация порта интерфейса в сети tailnet по https
    let status = ts(&["serve", "status"]).map(|o| String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr)).unwrap_or_default();
    if !status.contains(&format!("127.0.0.1:{port}")) && !status.contains(&format!("localhost:{port}")) {
        if !status.contains("No serve config") {
            return Err(format!("tailscale serve is already used for something else:\n{status}\nadd it by hand: tailscale serve --bg --https=8443 http://127.0.0.1:{port}"));
        }
        let r = ts(&["serve", "--bg", &format!("http://127.0.0.1:{port}")]).map_err(|e| e.to_string())?;
        if !r.status.success() {
            return Err(format!(
                "tailscale serve failed: {}\nIf it asks for permission: sudo tailscale set --operator=$USER; if HTTPS is off, enable it in the Tailscale admin console (DNS, HTTPS Certificates)",
                String::from_utf8_lossy(&r.stderr).trim()
            ));
        }
    }
    // имя должно быть в списке разрешённых, иначе демон ответит 421; список он читает при старте
    let hosts = config::get(conn, "ui-hosts")?;
    if !hosts.split(',').any(|h| h.trim() == name) {
        let new = if hosts.is_empty() { name.clone() } else { format!("{hosts},{name}") };
        config::set(conn, "ui-hosts", &new)?;
        let unit = std::env::var("HOME").map(|h| Path::new(&h).join(".config/systemd/user/culumbus.service").is_file()).unwrap_or(false);
        let restarted = unit
            && std::process::Command::new("systemctl").args(["--user", "restart", "culumbus.service"]).status().map_or(false, |s| s.success());
        if restarted {
            let t = std::time::Instant::now();
            while !daemon::is_running() && t.elapsed() < Duration::from_secs(15) {
                std::thread::sleep(Duration::from_millis(200));
            }
            eprintln!("note: the name {name} was added to ui-hosts and the daemon restarted");
        } else {
            // код живёт в памяти демона и пропадёт при перезапуске: выдавать его до перезапуска бессмысленно
            return Err(format!("the name {name} was added to ui-hosts: restart the daemon (`culumbus stop`, then `culumbus daemon`) and run `culumbus ui --tailscale` again"));
        }
    }
    // код действует 10 минут: ссылку надо успеть передать на другое устройство; сработает один раз
    culumbus::web::login_url(&format!("https://{name}"), 600)
}

pub(crate) fn start_daemon(conn: &rusqlite::Connection) -> Result<(), String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let unit = |n: &str| Path::new(&home).join(".config/systemd/user").join(n).is_file();
    let quiet = |c: &mut std::process::Command| c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().ok();
    if unit("culumbus.service") {
        quiet(std::process::Command::new("systemctl").args(["--user", "start", "culumbus.service"]));
    } else {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        std::process::Command::new(exe)
            .arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("could not start the daemon: {e}"))?;
    }
    if unit("culumbus-tray.service") && config::get(conn, "tray").map_or(false, |v| v == "on") {
        quiet(std::process::Command::new("systemctl").args(["--user", "start", "culumbus-tray.service"]));
    }
    let t = std::time::Instant::now();
    while !daemon::is_running() {
        if t.elapsed() > Duration::from_secs(15) {
            return Err("the daemon did not start in 15 seconds: see `journalctl --user -u culumbus`".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

pub(crate) fn out(json: bool, human: impl FnOnce() -> String, v: impl FnOnce() -> Value) {
    if json {
        println!("{}", v());
    } else {
        println!("{}", human());
    }
}

pub(crate) fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(data).map_err(|e| e.to_string())
}

pub(crate) fn abs(p: &Path) -> Result<PathBuf, String> {
    Ok(if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().map_err(|e| e.to_string())?.join(p) })
}

pub(crate) fn ago(t: u64) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let d = now.saturating_sub(t);
    match d {
        0..=89 => format!("{d}s ago"),
        90..=5399 => format!("{} min ago", d / 60),
        _ => format!("{} h ago", d / 3600),
    }
}

pub(crate) fn about(access: &str) -> Result<(String, String), String> {
    use culumbus::provider::Provider;
    culumbus::provider::Google::new(access.to_string()).whoami()
}

pub(crate) fn need_login(conn: &Connection) -> Result<(), String> {
    let n: i64 = conn.query_row("SELECT count(*) FROM accounts", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if n == 0 {
        Err("not signed in: run `culumbus login`".into())
    } else {
        Ok(())
    }
}

/// Печать итогов прохода. Код возврата: 0 всё хорошо, 2 есть ошибки или сработала защита.
pub(crate) fn print_reports(reports: &[Report], json: bool, dry: bool) -> u8 {
    if json {
        println!("{}", json!({"ok": reports.iter().all(Report::ok), "reports": reports.iter().map(Report::to_json).collect::<Vec<_>>()}));
    } else if reports.is_empty() {
        println!("no links: add one with `culumbus add <drive path>`");
    } else {
        for r in reports {
            println!("{}", r.summary());
            for l in &r.lines {
                println!("  {l}");
            }
            for s in r.skipped.iter().take(10) {
                println!("  skipped: {s}");
            }
            for e in r.errors.iter().take(10) {
                println!("  error: {e}");
            }
            if let Some(d) = &r.conflict_dir {
                println!("  conflict copies: {d}");
            }
        }
        if dry {
            println!("(dry run: nothing was changed)");
        }
    }
    if reports.iter().all(Report::ok) {
        0
    } else {
        2
    }
}

/// Проход: через демона, если он работает (проходы идут по очереди), иначе в этом процессе.
pub(crate) fn do_sync(conn: &mut Connection, only: Option<String>, dry_run: bool, allow_deletes: bool, json: bool) -> Result<u8, String> {
    if !dry_run && config::is_paused(conn) {
        return Err("synchronization is paused: run `culumbus resume` (a dry run still works)".into());
    }
    let reports = if daemon::is_running() {
        let r = daemon::request(
            &json!({"cmd": "sync", "path": only, "dry_run": dry_run, "allow_deletes": allow_deletes}),
            Duration::from_secs(3600),
        )?;
        if r["ok"].as_bool() != Some(true) {
            return Err(r["error"].as_str().unwrap_or("sync failed").to_string());
        }
        r["reports"]
            .as_array()
            .map(|a| a.iter().map(report_from_json).collect())
            .unwrap_or_default()
    } else {
        let res = sync::cycle(conn, &CycleOpts { only, dry_run, allow_deletes }, &sync::Live::default());
        if !dry_run {
            sync::record_pass(conn, &res);
        }
        res?
    };
    Ok(print_reports(&reports, json, dry_run))
}

pub(crate) fn report_from_json(v: &Value) -> Report {
    let strs = |k: &str| -> Vec<String> {
        v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    Report {
        link: v["link"].as_str().unwrap_or("").into(),
        account: v["account"].as_i64().unwrap_or(0),
        counts: v["counts"]
            .as_object()
            .map(|o| o.iter().map(|(k, n)| (k.clone(), n.as_u64().unwrap_or(0) as usize)).collect())
            .unwrap_or_default(),
        lines: strs("lines"),
        moves: v["moves"].as_u64().unwrap_or(0) as usize,
        applied: v["applied"].as_bool().unwrap_or(false),
        recorded: v["recorded"].as_u64().unwrap_or(0) as usize,
        deleted: v["deleted"].as_u64().unwrap_or(0) as usize,
        skipped: strs("skipped"),
        errors: strs("errors"),
        conflicts: v["conflicts"].as_u64().unwrap_or(0) as usize,
        pending: v["pending"].as_u64().unwrap_or(0) as usize,
        unsupported: v["unsupported"].as_u64().unwrap_or(0) as usize,
        hot: v["hot"].as_u64().unwrap_or(0) as usize,
        adopted: v["adopted"].as_u64().unwrap_or(0) as usize,
        ignored: v["ignored"].as_u64().unwrap_or(0) as usize,
        conflict_dir: v["conflict_dir"].as_str().map(String::from),
        guard: v["guard"].as_str().map(String::from),
        error: v["error"].as_str().map(String::from),
    }
}

pub(crate) fn set_pause(paused: bool, json: bool, account: Option<String>) -> Result<u8, String> {
    let conn = db()?;
    if let Some(arg) = account {
        // Per-account pause is a setting in the database: the daemon reads it on every pass.
        let acc = config::resolve_account(&conn, Some(&arg))?;
        config::set_account_paused(&conn, acc, paused)?;
        // Resuming one account does not lift a global pause: say so.
        let global_on = !paused && config::is_paused(&conn);
        out(
            json,
            || {
                format!(
                    "{}: account {acc}{}",
                    if paused { "paused" } else { "resumed" },
                    if global_on { " (global pause is still on)" } else { "" }
                )
            },
            || json!({"paused": paused, "account": acc}),
        );
        return Ok(0);
    }
    if daemon::is_running() {
        let r = daemon::request(&json!({"cmd": if paused { "pause" } else { "resume" }}), Duration::from_secs(30))?;
        if r["ok"].as_bool() != Some(true) {
            return Err(r["error"].as_str().unwrap_or("failed").to_string());
        }
    } else {
        config::set_paused(&conn, paused)?; // демон прочтёт флаг при запуске
    }
    out(
        json,
        || if paused { "paused: nothing syncs until `culumbus resume`".to_string() } else { "resumed".to_string() },
        || json!({"paused": paused}),
    );
    Ok(0)
}

/// Дата и время по местному часовому поясу.
pub(crate) fn fmt_local(ts: i64) -> String {
    // SAFETY: localtime_r пишет только в переданный tm; нулевой tm допустим как начальное значение.
    unsafe {
        let t: libc::time_t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

