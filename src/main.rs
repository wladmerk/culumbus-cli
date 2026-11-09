//! gdsync: двусторонняя синхронизация папок Google Drive (демон + CLI). Описание: docs/CLI-SPEC.md.
use clap::{Parser, Subcommand};
use gdsync::{
    auth, cache, config, daemon, drive, state,
    sync::{self, CycleOpts, Report},
    tree,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Parser)]
#[command(name = "gdsync", version, about = "Two-way sync of Google Drive folders (daemon + CLI)")]
struct Cli {
    /// Machine-readable output
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon in the foreground (for `systemd --user`)
    Daemon,
    /// Stop the running daemon
    Stop,
    /// Install or remove the systemd user service
    Service {
        #[command(subcommand)]
        action: ServiceCmd,
    },
    /// Sign in to Google (opens a browser)
    Login {
        /// Desktop OAuth client file from Google Cloud Console (copied to the config dir)
        #[arg(long)]
        client_file: Option<PathBuf>,
    },
    /// Forget the saved sign-in (links and files stay)
    Logout,
    /// Show the signed-in account
    Whoami,
    /// Show the Drive folder tree; synced folders are marked with ●
    Tree {
        /// Start folder on Drive
        path: Option<String>,
        #[arg(long, default_value_t = 2)]
        depth: usize,
        /// Show files too
        #[arg(long)]
        files: bool,
    },
    /// Local root folder for `add` without --to
    Root {
        #[command(subcommand)]
        action: RootCmd,
    },
    /// Start syncing a Drive folder (does the first sync)
    Add {
        /// Folder path on Drive, e.g. "1.Project/Docs"
        drive_path: String,
        /// Local folder (default: <root>/<drive path>)
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Stop syncing a Drive folder (local files and Drive stay as they are)
    Remove { drive_path: String },
    /// List links
    List,
    /// Run a sync pass now (through the daemon if it is running)
    Sync {
        /// Only this link (Drive path)
        path: Option<String>,
        /// Only show the plan
        #[arg(long)]
        dry_run: bool,
        /// Continue although the mass-delete guard stopped a link
        #[arg(long)]
        allow_deletes: bool,
    },
    /// Daemon state, last pass and problems
    Status,
    /// Settings: conflict, poll-interval, quiet-period, docs-format, root
    Config {
        #[command(subcommand)]
        action: ConfigCmd,
    },
}

#[derive(Subcommand)]
enum ServiceCmd {
    Install,
    Uninstall,
}

#[derive(Subcommand)]
enum RootCmd {
    Set { dir: PathBuf },
    Show,
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Show one setting, or all
    Get { key: Option<String> },
    Set { key: String, value: String },
}

fn main() -> ExitCode {
    // `gdsync status | head`: закрытый конвейер не должен давать панику (Rust по умолчанию игнорирует SIGPIPE)
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

fn db() -> Result<Connection, String> {
    let dir = config::dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    state::open_db(&config::db_path()?.to_string_lossy())
}

fn out(json: bool, human: impl FnOnce() -> String, v: impl FnOnce() -> Value) {
    if json {
        println!("{}", v());
    } else {
        println!("{}", human());
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(data).map_err(|e| e.to_string())
}

fn abs(p: &Path) -> Result<PathBuf, String> {
    Ok(if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().map_err(|e| e.to_string())?.join(p) })
}

fn ago(t: u64) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let d = now.saturating_sub(t);
    match d {
        0..=89 => format!("{d}s ago"),
        90..=5399 => format!("{} min ago", d / 60),
        _ => format!("{} h ago", d / 3600),
    }
}

fn about(access: &str) -> Result<(String, String), String> {
    let r = drive::get(access, "https://www.googleapis.com/drive/v3/about", &[("fields", "user(emailAddress,displayName)")])?;
    let j: Value = r.into_json().map_err(|e| e.to_string())?;
    let g = |k: &str| j["user"][k].as_str().unwrap_or("").to_string();
    Ok((g("emailAddress"), g("displayName")))
}

fn need_login(conn: &Connection) -> Result<(), String> {
    let n: i64 = conn.query_row("SELECT count(*) FROM accounts WHERE id=1", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if n == 0 {
        Err("not signed in: run `gdsync login`".into())
    } else {
        Ok(())
    }
}

/// Печать итогов прохода. Код возврата: 0 всё хорошо, 2 есть ошибки или сработала защита.
fn print_reports(reports: &[Report], json: bool, dry: bool) -> u8 {
    if json {
        println!("{}", json!({"ok": reports.iter().all(Report::ok), "reports": reports.iter().map(Report::to_json).collect::<Vec<_>>()}));
    } else if reports.is_empty() {
        println!("no links: add one with `gdsync add <drive path>`");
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
fn do_sync(conn: &mut Connection, only: Option<String>, dry_run: bool, allow_deletes: bool, json: bool) -> Result<u8, String> {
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
        let res = sync::cycle(conn, &CycleOpts { only, dry_run, allow_deletes });
        if !dry_run {
            sync::record_pass(conn, &res);
        }
        res?
    };
    Ok(print_reports(&reports, json, dry_run))
}

fn report_from_json(v: &Value) -> Report {
    let strs = |k: &str| -> Vec<String> {
        v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    Report {
        link: v["link"].as_str().unwrap_or("").into(),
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
        unsupported: v["unsupported"].as_u64().unwrap_or(0) as usize,
        hot: v["hot"].as_u64().unwrap_or(0) as usize,
        conflict_dir: v["conflict_dir"].as_str().map(String::from),
        guard: v["guard"].as_str().map(String::from),
        error: v["error"].as_str().map(String::from),
    }
}

fn run(cli: Cli) -> Result<u8, String> {
    let json = cli.json;
    match cli.cmd {
        Cmd::Daemon => daemon::run().map(|_| 0),
        Cmd::Stop => {
            daemon::request(&json!({"cmd": "stop"}), Duration::from_secs(30))?;
            println!("daemon stopped");
            Ok(0)
        }
        Cmd::Service { action } => service(action).map(|_| 0),
        Cmd::Login { client_file } => {
            let conn = db()?;
            if let Some(f) = client_file {
                let text = std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
                auth::load_client(&text)?;
                write_private(&config::client_path()?, text.as_bytes())?;
            }
            let cp = config::client_path()?;
            let text = std::fs::read_to_string(&cp).map_err(|_| {
                format!(
                    "no OAuth client at {}: create a Desktop app client in Google Cloud Console and run `gdsync login --client-file <file>`",
                    cp.display()
                )
            })?;
            let c = auth::load_client(&text)?;
            let t = auth::login(&c)?;
            let rt = t
                .refresh
                .ok_or("Google returned no refresh token: remove the app in your Google account permissions and retry")?;
            write_private(&config::token_path()?, json!({ "refresh_token": rt }).to_string().as_bytes())?;
            let (email, name) = about(&t.access)?;
            config::ensure_account(&conn, &email)?;
            if daemon::is_running() {
                let _ = daemon::request(&json!({"cmd": "reload"}), Duration::from_secs(3600));
            }
            out(json, || format!("signed in as {name} <{email}>"), || json!({"email": email, "name": name}));
            Ok(0)
        }
        Cmd::Logout => {
            let p = config::token_path()?;
            match std::fs::remove_file(&p) {
                Ok(()) => println!("signed out (token removed); links and files are untouched"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("not signed in"),
                Err(e) => return Err(format!("{}: {e}", p.display())),
            }
            Ok(0)
        }
        Cmd::Whoami => {
            let access = config::access_token()?;
            let (email, name) = about(&access)?;
            out(json, || format!("{name} <{email}>"), || json!({"email": email, "name": name}));
            Ok(0)
        }
        Cmd::Tree { path, depth, files } => {
            let mut conn = db()?;
            need_login(&conn)?;
            tree_cmd(&mut conn, path, depth, files, json)?;
            Ok(0)
        }
        Cmd::Root { action } => {
            let conn = db()?;
            match action {
                RootCmd::Set { dir } => {
                    let v = config::set(&conn, "root", &abs(&dir)?.to_string_lossy())?;
                    std::fs::create_dir_all(&v).map_err(|e| format!("{v}: {e}"))?;
                    out(json, || format!("root: {v}"), || json!({"root": v}));
                }
                RootCmd::Show => {
                    let v = config::get(&conn, "root")?;
                    out(json, || if v.is_empty() { "root is not set: `gdsync root set <dir>`".into() } else { format!("root: {v}") }, || json!({"root": v}));
                }
            }
            Ok(0)
        }
        Cmd::Add { drive_path, to } => {
            let mut conn = db()?;
            need_login(&conn)?;
            let dp = config::normalize_drive_path(&drive_path)?;
            let local = match to {
                Some(t) => abs(&t)?,
                None => {
                    let root = config::get(&conn, "root")?;
                    if root.is_empty() {
                        return Err("no local folder: pass --to <dir> or set a root with `gdsync root set <dir>`".into());
                    }
                    Path::new(&root).join(&dp)
                }
            };
            check_drive_folder(&mut conn, &dp)?;
            std::fs::create_dir_all(&local).map_err(|e| format!("{}: {e}", local.display()))?;
            let (link, adopted) = config::add_link(&conn, &dp, &local.to_string_lossy())?;
            if !json {
                println!("link: {} <-> {}", link.drive_path, link.local_dir);
                if adopted > 0 {
                    println!("  kept {adopted} earlier synced entries as the starting point");
                }
                println!("first sync...");
            }
            do_sync(&mut conn, Some(dp), false, false, json)
        }
        Cmd::Remove { drive_path } => {
            let conn = db()?;
            match config::remove_link(&conn, &drive_path)? {
                Some(l) => out(json, || format!("removed link {} <-> {} (files untouched)", l.drive_path, l.local_dir), || json!({"removed": l.drive_path})),
                None => return Err(format!("no link for `{drive_path}`")),
            }
            Ok(0)
        }
        Cmd::List => {
            let conn = db()?;
            let links = config::links(&conn)?;
            let last: Option<Value> = config::get_raw(&conn, "last_pass")?.and_then(|s| serde_json::from_str(&s).ok());
            let rows: Vec<Value> = links
                .iter()
                .map(|l| {
                    let n: i64 = conn.query_row("SELECT count(*) FROM nodes WHERE link_id=?1", [l.id], |r| r.get(0)).unwrap_or(0);
                    let rep = last.as_ref().and_then(|v| v["reports"].as_array()).and_then(|a| a.iter().find(|r| r["link"] == l.drive_path.as_str()));
                    json!({"drive_path": l.drive_path, "local_dir": l.local_dir, "synced_items": n,
                           "last_pass": last.as_ref().map(|v| v["time"].clone()), "last_report": rep})
                })
                .collect();
            if json {
                println!("{}", json!({"links": rows}));
            } else if rows.is_empty() {
                println!("no links: add one with `gdsync add <drive path>`");
            } else {
                for r in &rows {
                    let when = r["last_pass"].as_u64().map(ago).unwrap_or_else(|| "never synced".into());
                    println!("{} <-> {}   ({} items, {when})", r["drive_path"].as_str().unwrap_or(""), r["local_dir"].as_str().unwrap_or(""), r["synced_items"]);
                }
            }
            Ok(0)
        }
        Cmd::Sync { path, dry_run, allow_deletes } => {
            let mut conn = db()?;
            need_login(&conn)?;
            do_sync(&mut conn, path, dry_run, allow_deletes, json)
        }
        Cmd::Status => {
            let conn = db()?;
            status(&conn, json).map(|_| 0)
        }
        Cmd::Config { action } => {
            let conn = db()?;
            match action {
                ConfigCmd::Get { key: Some(k) } => {
                    let v = config::get(&conn, &k)?;
                    out(json, || v.clone(), || json!({k.clone(): v}));
                }
                ConfigCmd::Get { key: None } => {
                    let all: Vec<(&str, String, &str)> =
                        config::KEYS.iter().map(|(k, _, h)| (*k, config::get(&conn, k).unwrap_or_default(), *h)).collect();
                    if json {
                        println!("{}", Value::Object(all.iter().map(|(k, v, _)| (k.to_string(), json!(v))).collect()));
                    } else {
                        for (k, v, h) in &all {
                            println!("{k:14} = {v:<12} # {h}");
                        }
                    }
                }
                ConfigCmd::Set { key, value } => {
                    let v = config::set(&conn, &key, &value)?;
                    out(json, || format!("{key} = {v}"), || json!({key.clone(): v}));
                }
            }
            Ok(0)
        }
    }
}

/// Папка есть на Диске? Подсказывает ближайшее имя, если нет.
fn check_drive_folder(conn: &mut Connection, dp: &str) -> Result<(), String> {
    let access = config::access_token()?;
    let mode = config::get(conn, "docs-format")?;
    let root = tree::root_id(&access)?;
    let (items, _) = cache::refresh(conn, &access, 1, false)?;
    let tr = tree::build(&items, &root, &mode);
    if tr.list.iter().any(|(i, p)| p == dp && i.is_folder()) {
        return Ok(());
    }
    let top = dp.split('/').next().unwrap_or("");
    let near: Vec<&str> = tr.list.iter().filter(|(i, p)| i.is_folder() && !p.contains('/') && p.to_lowercase().contains(&top.to_lowercase())).map(|(_, p)| p.as_str()).take(5).collect();
    Err(format!("no folder `{dp}` on Drive{}", if near.is_empty() { String::new() } else { format!(" (similar: {})", near.join(", ")) }))
}

fn tree_cmd(conn: &mut Connection, path: Option<String>, depth: usize, files: bool, json: bool) -> Result<(), String> {
    let access = config::access_token()?;
    let mode = config::get(conn, "docs-format")?;
    let root = tree::root_id(&access)?;
    let (items, _) = cache::refresh(conn, &access, 1, false)?;
    let tr = tree::build(&items, &root, &mode);
    let base = match &path {
        Some(p) => config::normalize_drive_path(p)?,
        None => String::new(),
    };
    if !base.is_empty() && !tr.list.iter().any(|(i, p)| *p == base && i.is_folder()) {
        return Err(format!("no folder `{base}` on Drive"));
    }
    let links = config::links(conn)?;
    let mut rows: Vec<(&String, bool)> = tr
        .list
        .iter()
        .filter(|(i, p)| {
            let rel = if base.is_empty() { Some(p.as_str()) } else { p.strip_prefix(&format!("{base}/")) };
            rel.map_or(false, |r| (files || i.is_folder()) && r.matches('/').count() < depth)
        })
        .map(|(i, p)| (p, i.is_folder()))
        .collect();
    rows.sort_by_key(|(p, _)| p.to_lowercase());
    let mark = |p: &str| links.iter().find(|l| config::overlaps(&l.drive_path, p) && (l.drive_path == p || p.starts_with(&format!("{}/", l.drive_path))));
    if json {
        let v: Vec<Value> = rows.iter().map(|(p, f)| json!({"path": p, "folder": f, "synced": mark(p).is_some()})).collect();
        println!("{}", json!({"items": v}));
        return Ok(());
    }
    for (p, folder) in rows {
        let rel = if base.is_empty() { p.as_str() } else { &p[base.len() + 1..] };
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let indent = "  ".repeat(rel.matches('/').count());
        let tag = match mark(p) {
            Some(l) if l.drive_path == *p => format!("  ● {}", l.local_dir),
            Some(_) => "  ●".to_string(),
            None => String::new(),
        };
        println!("{indent}{name}{}{tag}", if folder { "/" } else { "" });
    }
    Ok(())
}

fn status(conn: &Connection, json: bool) -> Result<(), String> {
    let live = daemon::request(&json!({"cmd": "status"}), Duration::from_secs(5)).ok();
    let last: Option<Value> = config::get_raw(conn, "last_pass")?.and_then(|s| serde_json::from_str(&s).ok());
    let links = config::links(conn)?;
    let signed_in = config::token_path().map(|p| p.exists()).unwrap_or(false);
    if json {
        println!(
            "{}",
            json!({"signed_in": signed_in, "daemon": live, "links": links.len(), "last_pass": last,
                   "conflict": config::get(conn, "conflict")?, "poll_interval": config::get(conn, "poll-interval")?})
        );
        return Ok(());
    }
    println!("account : {}", if signed_in { "signed in" } else { "not signed in (run `gdsync login`)" });
    match &live {
        Some(d) => println!(
            "daemon  : running (pid {}, {}, up {} min, {} passes, watching {} folders)",
            d["pid"], d["state"].as_str().unwrap_or("?"), d["uptime_s"].as_u64().unwrap_or(0) / 60, d["passes"], d["watching"]
        ),
        None => println!("daemon  : not running (`gdsync daemon`, or `gdsync service install`)"),
    }
    if let Some(f) = live.as_ref().and_then(|d| d["watch_failed"].as_array()).filter(|a| !a.is_empty()) {
        println!("  no live watching (polling only): {}", f.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "));
    }
    println!("links   : {}", links.len());
    println!("settings: conflict={}, poll-interval={}s", config::get(conn, "conflict")?, config::get(conn, "poll-interval")?);
    match last {
        Some(v) => {
            println!("last pass: {}", v["time"].as_u64().map(ago).unwrap_or_default());
            if let Some(e) = v["error"].as_str() {
                println!("  error: {e}");
            }
            for r in v["reports"].as_array().into_iter().flatten() {
                println!("  {}", report_from_json(r).summary());
                for e in r["errors"].as_array().into_iter().flatten().take(3) {
                    println!("    error: {}", e.as_str().unwrap_or(""));
                }
            }
        }
        None => println!("last pass: never"),
    }
    Ok(())
}

fn service(action: ServiceCmd) -> Result<(), String> {
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    let unit_dir = PathBuf::from(&home).join(".config/systemd/user");
    let unit = unit_dir.join("gdsync.service");
    let ctl = |args: &[&str]| -> Result<(), String> {
        let st = std::process::Command::new("systemctl").arg("--user").args(args).status().map_err(|e| format!("systemctl: {e}"))?;
        if st.success() {
            Ok(())
        } else {
            Err(format!("systemctl --user {} failed", args.join(" ")))
        }
    };
    match action {
        ServiceCmd::Install => {
            let exe = std::env::current_exe().and_then(std::fs::canonicalize).map_err(|e| e.to_string())?;
            std::fs::create_dir_all(&unit_dir).map_err(|e| e.to_string())?;
            let text = format!(
                "[Unit]\nDescription=gdsync Google Drive sync daemon\nAfter=network-online.target\nWants=network-online.target\n\n\
                 [Service]\nExecStart={} daemon\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",
                exe.display()
            );
            std::fs::write(&unit, text).map_err(|e| format!("{}: {e}", unit.display()))?;
            ctl(&["daemon-reload"])?;
            ctl(&["enable", "gdsync.service"])?;
            ctl(&["restart", "gdsync.service"])?; // уже работающая служба должна подхватить новый бинарник
            println!("installed and started: {} (logs: journalctl --user -u gdsync)", unit.display());
        }
        ServiceCmd::Uninstall => {
            let _ = ctl(&["disable", "--now", "gdsync.service"]);
            let _ = std::fs::remove_file(&unit);
            ctl(&["daemon-reload"])?;
            println!("service removed");
        }
    }
    Ok(())
}
