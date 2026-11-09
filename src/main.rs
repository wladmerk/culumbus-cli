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

const TOP_HELP: &str = "\
QUICK START
  gdsync login --client-file client_secret.json   sign in (once; see `gdsync login --help`)
  gdsync tree --depth 2                           look at your Drive
  gdsync root set ~/GoogleDrive                   where synced folders will live
  gdsync add \"1.Project\"                          Drive 1.Project  <->  ~/GoogleDrive/1.Project
  gdsync add sync-test --to ~/GDriveTest          or choose the local folder yourself
  gdsync service install                          start the daemon at login (or run `gdsync daemon`)
  gdsync status                                   check on it

HOW IT WORKS
  A link is one Drive folder plus one local folder, kept identical in both directions.
  The daemon watches the local folders (inotify) and polls Drive every `poll-interval` seconds.
  Google Docs, Sheets and Slides appear on disk as .docx/.xlsx/.pptx (setting `docs-format`);
  editing the file uploads it back into the same Google document.
  Renames and moves are recognised and replayed on the other side; deletions only go to the
  trash (OS trash on disk, Drive trash in the cloud), nothing is destroyed.
  If the same file changed on both sides, the setting `conflict` decides who wins (cloud by
  default); the losing copy is first saved in ~/.local/share/gdsync/conflicts/.
  A pass that would delete more than 100 items, or more than 20% of a link (when more than 5),
  is stopped until you run `gdsync sync --allow-deletes`.

FILES
  ~/.config/gdsync/client.json   OAuth client (from Google Cloud Console)
  ~/.config/gdsync/token.json    saved sign-in (mode 0600)
  ~/.config/gdsync/state.db      links, settings and what was synced
  ~/.local/share/gdsync/conflicts/   copies of the losing side of conflicts
  $XDG_RUNTIME_DIR/gdsync.sock   how the CLI talks to the daemon

EXIT CODES
  0 ok   1 error   2 the pass finished with problems or the delete guard stopped a link

Details for a command: `gdsync help <command>`.";

#[derive(Parser)]
#[command(
    name = "gdsync",
    version,
    about = "Two-way sync of Google Drive folders (daemon + CLI)",
    long_about = "Two-way sync of Google Drive folders with local folders, as a background daemon \
                  and a command line client.",
    after_long_help = TOP_HELP
)]
struct Cli {
    /// Machine-readable output (JSON) for commands that print results
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon in the foreground (for `systemd --user`)
    #[command(
        long_about = "Run the sync loop in the foreground: poll Drive every `poll-interval` seconds, watch the \
                      local folders of all links (inotify) and run a pass after each change.\n\
                      Only one daemon can run at a time. Normally it is started by the systemd user service \
                      (`gdsync service install`). Logs go to stderr (under systemd: journalctl --user -u gdsync).",
        after_long_help = "Examples:\n  gdsync daemon            run in this terminal, stop with Ctrl+C\n  gdsync stop              stop it from another terminal"
    )]
    Daemon,
    /// Stop the running daemon
    #[command(
        long_about = "Ask the running daemon to exit. A pass that is already running finishes first.\n\
                      If the daemon runs as a systemd service it is not restarted by this (the exit is clean); \
                      use `systemctl --user stop gdsync` to also keep it stopped."
    )]
    Stop,
    /// Install or remove the systemd user service
    #[command(
        long_about = "install: write ~/.config/systemd/user/gdsync.service for THIS binary, enable it and (re)start it. \
                      Run it again after replacing the binary.\n\
                      uninstall: stop, disable and remove the service.\n\
                      The service runs while you are logged in; to keep it running without a session: \
                      loginctl enable-linger $USER.",
        after_long_help = "Examples:\n  gdsync service install\n  journalctl --user -u gdsync -f      follow the log\n  gdsync service uninstall"
    )]
    Service {
        #[command(subcommand)]
        action: ServiceCmd,
    },
    /// Sign in to Google (opens a browser)
    #[command(
        long_about = "Open the browser for the Google sign-in (OAuth, full Drive access) and save the refresh token \
                      in ~/.config/gdsync/token.json (mode 0600).\n\
                      You need an OAuth client of type \"Desktop app\" from Google Cloud Console (APIs & Services -> \
                      Credentials). Pass its JSON file once with --client-file; it is copied to \
                      ~/.config/gdsync/client.json. If Google returns no refresh token, remove the app in your Google \
                      account permissions and sign in again.",
        after_long_help = "Examples:\n  gdsync login --client-file ~/Downloads/client_secret_123.json\n  gdsync login                       later, with the client already saved"
    )]
    Login {
        /// Desktop OAuth client file from Google Cloud Console (copied to the config dir)
        #[arg(long)]
        client_file: Option<PathBuf>,
    },
    /// Forget the saved sign-in (links and files stay)
    #[command(long_about = "Remove ~/.config/gdsync/token.json. Links, settings and local files are kept; \
                            the daemon will report `needs_reauth` until you run `gdsync login` again.")]
    Logout,
    /// Show the signed-in account
    Whoami,
    /// Show the Drive folder tree; synced folders are marked with ●
    #[command(
        long_about = "Print the folder tree of your Drive (My Drive). Folders that belong to a link are marked with ●, \
                      the root of a link also shows its local folder.\n\
                      The first run reads the whole Drive (can take a minute or two); later runs only fetch changes.",
        after_long_help = "Examples:\n  gdsync tree                              top-level folders\n  gdsync tree --depth 3                    three levels\n  gdsync tree \"1.Project\" --files           one folder, with files"
    )]
    Tree {
        /// Start folder on Drive
        path: Option<String>,
        /// How many levels to show
        #[arg(long, default_value_t = 2)]
        depth: usize,
        /// Show files too
        #[arg(long)]
        files: bool,
    },
    /// Local root folder for `add` without --to
    #[command(
        long_about = "Set or show the local root folder. `gdsync add <drive path>` without --to keeps the folder under \
                      this root with the same path as on Drive. Any name works (no e-mail in the path).",
        after_long_help = "Examples:\n  gdsync root set ~/GoogleDrive\n  gdsync root show"
    )]
    Root {
        #[command(subcommand)]
        action: RootCmd,
    },
    /// Start syncing a Drive folder (does the first sync)
    #[command(
        long_about = "Create a link between a Drive folder and a local folder and run the first sync.\n\
                      Without --to the local folder is <root>/<drive path> (see `gdsync root set`); with --to you choose it.\n\
                      Links must not overlap: neither the Drive folders nor the local folders may contain one another.\n\
                      First sync: an empty local folder is filled from Drive. A file that exists on both sides is a \
                      conflict and is settled by the setting `conflict` (the losing copy is saved first).",
        after_long_help = "Examples:\n  gdsync add \"1.Project\"                      into <root>/1.Project\n  gdsync add \"1.Project/Docs\" --to ~/Docs      into a folder you choose\n  gdsync tree                                 find the Drive path"
    )]
    Add {
        /// Folder path on Drive, e.g. "1.Project/Docs"
        drive_path: String,
        /// Local folder (default: <root>/<drive path>)
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Stop syncing a Drive folder (local files and Drive stay as they are)
    #[command(
        long_about = "Remove the link and what gdsync remembers about it. Files on disk and in Drive are not touched.\n\
                      If you add the same folders again later, files present on both sides are treated as a conflict.",
        after_long_help = "Example:\n  gdsync remove \"1.Project\""
    )]
    Remove { drive_path: String },
    /// List links
    #[command(long_about = "List all links: Drive folder, local folder, number of synced items and the time of the last pass.")]
    List,
    /// Run a sync pass now (through the daemon if it is running)
    #[command(
        long_about = "Run a pass for all links (or one) right now. If the daemon is running the pass goes through it \
                      (passes are queued, never concurrent); otherwise it runs in this process.\n\
                      --dry-run only prints the plan and changes nothing.\n\
                      The delete guard stops a link that would delete more than 100 items, or more than 20% of it (when \
                      more than 5); check the plan, then use --allow-deletes. If the local folder of a link is missing \
                      (for example an unmounted disk) the link is skipped with an error instead of deleting everything.\n\
                      Exit code: 0 ok, 2 problems or the guard stopped a link, 1 error.",
        after_long_help = "Examples:\n  gdsync sync --dry-run            what would happen\n  gdsync sync                      do it now\n  gdsync sync \"1.Project\"           only this link\n  gdsync sync --allow-deletes      go on after the guard stopped a link"
    )]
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
    #[command(
        long_about = "Show whether you are signed in, whether the daemon runs (and how many folders it watches), the number \
                      of links, the main settings and the result of the last pass per link, including errors and \
                      skipped items. Works without the daemon, from the last saved result.\n\
                      Daemon states: idle, error (retrying with growing pauses), needs_reauth (run `gdsync login`)."
    )]
    Status,
    /// Settings: conflict, poll-interval, quiet-period, docs-format, root
    #[command(
        long_about = "Show or change settings. `config get` without a key lists all of them.",
        after_long_help = "\
SETTINGS
  conflict        cloud (default) | local   who wins when the same file changed on both sides;
                                            the losing copy is saved first
  poll-interval   5..3600, default 30       seconds between Drive polls (changes on disk are seen at once)
  quiet-period    0..600, default 30        seconds a Google Doc must be quiet in the cloud before we
                                            act on it (it may still be saving)
  docs-format     office (default) | opendocument
                                            Google Docs on disk as docx/xlsx/pptx or odt/ods/odp;
                                            can only be changed while there are no links
  root            a path                    local root for `gdsync add` without --to

Examples:
  gdsync config get
  gdsync config set conflict local
  gdsync config set poll-interval 12"
    )]
    Config {
        #[command(subcommand)]
        action: ConfigCmd,
    },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Install, enable and (re)start the service
    Install,
    /// Stop, disable and remove the service
    Uninstall,
}

#[derive(Subcommand)]
enum RootCmd {
    /// Set the root (created if missing)
    Set { dir: PathBuf },
    /// Show the root
    Show,
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Show one setting, or all
    Get { key: Option<String> },
    /// Change a setting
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn help_covers_everything() {
        let cmd = Cli::command();
        let top = cmd.clone().render_long_help().to_string();
        assert!(top.contains("QUICK START") && top.contains("EXIT CODES"));
        // у каждой команды есть описание, у каждой настройки есть строка в справке `config`
        for sc in cmd.get_subcommands().filter(|c| c.get_name() != "help") {
            assert!(sc.get_about().is_some(), "no description for `{}`", sc.get_name());
            assert!(top.contains(sc.get_name()), "`{}` missing from the top help", sc.get_name());
        }
        let cfg = cmd.find_subcommand("config").unwrap().clone().render_long_help().to_string();
        for (key, _, _) in config::KEYS {
            assert!(cfg.contains(key), "setting `{key}` is not described in `gdsync config --help`");
        }
    }
}
