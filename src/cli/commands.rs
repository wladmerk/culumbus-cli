//! Команды с собственной логикой: status, tree, self-update, service.
use culumbus::{
    cache, config, daemon,
    tray, tree,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    time::Duration,
};
use crate::cli::{args::*, util::*};

/// Путь есть на Диске (папка, а при `folder_only == false` и файл)? Подсказывает ближайшее имя, если нет.
pub(crate) fn check_drive_path(conn: &mut Connection, acc: i64, dp: &str, folder_only: bool) -> Result<(), String> {
    let prov = culumbus::provider::open(conn, acc)?;
    let mode = config::get(conn, "docs-format")?;
    let root = prov.root_id()?;
    let (items, _) = cache::refresh(conn, prov.as_ref(), acc, false)?;
    let tr = tree::build(&items, &root, &mode);
    if tr.list.iter().any(|(i, p)| p == dp && (!folder_only || i.is_folder())) {
        return Ok(());
    }
    let top = dp.split('/').next().unwrap_or("");
    let near: Vec<&str> = tr.list.iter().filter(|(i, p)| i.is_folder() && !p.contains('/') && p.to_lowercase().contains(&top.to_lowercase())).map(|(_, p)| p.as_str()).take(5).collect();
    Err(format!("no folder `{dp}` on Drive{}", if near.is_empty() { String::new() } else { format!(" (similar: {})", near.join(", ")) }))
}

pub(crate) fn tree_cmd(conn: &mut Connection, acc: i64, path: Option<String>, depth: usize, files: bool, json: bool) -> Result<(), String> {
    let prov = culumbus::provider::open(conn, acc)?;
    let mode = config::get(conn, "docs-format")?;
    let root = prov.root_id()?;
    let _ = config::put_raw(conn, "drive_root", &root); // интерфейс строит дерево по этому корню
    let _ = config::put_raw(conn, &format!("drive_root.{acc}"), &root);
    let (items, _) = cache::refresh(conn, prov.as_ref(), acc, false)?;
    let tr = tree::build(&items, &root, &mode);
    let base = match &path {
        Some(p) => config::normalize_drive_path(p)?,
        None => String::new(),
    };
    if !base.is_empty() && !tr.list.iter().any(|(i, p)| *p == base && i.is_folder()) {
        return Err(format!("no folder `{base}` on Drive"));
    }
    let links = config::links(conn)?;
    // исключённые подпапки как полные пути Диска
    let mut ex_abs: Vec<String> = vec![];
    for l in &links {
        for rel in config::exclusions(conn, l.id)? {
            ex_abs.push(format!("{}/{rel}", l.drive_path));
        }
    }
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
        let v: Vec<Value> = rows
            .iter()
            .map(|(p, f)| {
                let ex = config::is_excluded(p, &ex_abs);
                json!({"path": p, "folder": f, "synced": mark(p).is_some() && !ex, "excluded": ex})
            })
            .collect();
        println!("{}", json!({"items": v}));
        return Ok(());
    }
    for (p, folder) in rows {
        let rel = if base.is_empty() { p.as_str() } else { &p[base.len() + 1..] };
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let indent = "  ".repeat(rel.matches('/').count());
        let tag = if config::is_excluded(p, &ex_abs) {
            if ex_abs.iter().any(|e| *e == *p) { "  ✗ excluded".to_string() } else { "  ✗".to_string() }
        } else {
            match mark(p) {
                Some(l) if l.drive_path == *p => format!("  ● {}", l.local_dir),
                Some(_) => "  ●".to_string(),
                None => String::new(),
            }
        };
        println!("{indent}{name}{}{tag}", if folder { "/" } else { "" });
    }
    Ok(())
}

/// `accounts paused: N of M`, only when at least one account is paused.
pub(crate) fn accounts_paused_line(counts: (i64, i64)) -> Option<String> {
    (counts.0 > 0).then(|| format!("accounts paused: {} of {}", counts.0, counts.1))
}

pub(crate) fn status(conn: &Connection, json: bool) -> Result<(), String> {
    let live = daemon::request(&json!({"cmd": "status"}), Duration::from_secs(5)).ok();
    let last: Option<Value> = config::get_raw(conn, "last_pass")?.and_then(|s| serde_json::from_str(&s).ok());
    let mut links = config::links(conn)?;
    links.extend(config::pick_links(conn)?);
    let signed_in = config::dir().map(|d| config::any_token_in(&d)).unwrap_or(false);
    // Accounts paused on their own (`culumbus pause --account N`); the global pause is shown separately.
    let paused_accounts: Vec<(i64, String)> = config::accounts(conn)?
        .into_iter()
        .filter(|a| config::is_account_paused(conn, a.id))
        .map(|a| (a.id, a.label))
        .collect();
    let counts = config::account_pause_counts(conn);
    if json {
        println!(
            "{}",
            json!({"signed_in": signed_in, "daemon": live, "links": links.len(), "last_pass": last,
                   "conflict": config::get(conn, "conflict")?, "poll_interval": config::get(conn, "poll-interval")?,
                   "paused_accounts": paused_accounts.iter().map(|(id, _)| *id).collect::<Vec<i64>>(),
                   "accounts_paused": counts.0, "accounts_total": counts.1})
        );
        return Ok(());
    }
    println!("account : {}", if signed_in { "signed in" } else { "not signed in (run `culumbus login`)" });
    let paused_flag = config::is_paused(conn);
    match &live {
        Some(d) => println!(
            "daemon  : running (pid {}, {}, up {} min, {} passes, watching {} folders)",
            d["pid"], d["state"].as_str().unwrap_or("?"), d["uptime_s"].as_u64().unwrap_or(0) / 60, d["passes"], d["watching"]
        ),
        None => println!("daemon  : not running (`culumbus daemon`, or `culumbus service install`)"),
    }
    if let Some(d) = &live {
        let p = &d["progress"];
        if p["active"] == true {
            let cur = p["current"].as_str().unwrap_or("");
            println!(
                "  now     : {} {} {}",
                p["phase"].as_str().unwrap_or(""),
                p["link"].as_str().unwrap_or(""),
                if p["total"].as_u64().unwrap_or(0) > 0 { format!("{}/{} {cur}", p["done"], p["total"]) } else { cur.to_string() }
            );
        } else if let Some(s) = d["next_poll_in_s"].as_u64() {
            println!("  next    : check of Drive in {s} s");
        }
    }
    if paused_flag {
        println!("  PAUSED  : nothing syncs until `culumbus resume`{}", if live.is_none() { " (applies when the daemon starts)" } else { "" });
    }
    if let Some(l) = accounts_paused_line(counts) {
        println!("  {l}");
    }
    for (id, label) in &paused_accounts {
        println!("  paused  : account {id}{}", if label.is_empty() { String::new() } else { format!(" ({label})") });
    }
    if let Some(f) = live.as_ref().and_then(|d| d["watch_failed"].as_array()).filter(|a| !a.is_empty()) {
        println!("  no live watching (polling only): {}", f.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "));
    }
    if let Some(u) = live.as_ref().map(|d| &d["update"]).filter(|u| u["available"] == true) {
        println!("update available: {} (run: culumbus update)", u["latest"].as_str().unwrap_or("?"));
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

/// `culumbus update [--check]`: exit code 0 up to date / installed, 10 update available (`--check`), 1 error.
pub(crate) fn update_cmd(check: bool) -> Result<u8, String> {
    use culumbus::update as up;
    let (info, rel) = up::check_now(&up::Net::check())?;
    if !info.available {
        println!("up to date ({})", info.current);
        return Ok(0);
    }
    if check {
        println!("update available: {} (installed: {})", info.latest, info.current);
        return Ok(10);
    }
    let kind = up::pkg_kind(&up::read_os_release()).ok_or("cannot tell the package type (/etc/os-release is not Debian-, Ubuntu-, Fedora- or RHEL-like)")?;
    let (pkg, sha) = up::pick_asset(&rel, kind, std::env::consts::ARCH)
        .ok_or_else(|| format!("release {} has no package for this system", info.latest))?;
    let installer = up::installer_for(kind).ok_or("/usr/bin/apt (deb) or /usr/bin/dnf (rpm) not found: install the package by hand")?;
    let root = unsafe { libc::geteuid() } == 0;
    let sudo = if root { None } else { Some(up::exe(&["/usr/bin/sudo"]).ok_or("/usr/bin/sudo not found: run this command as root")?) };
    if unsafe { libc::isatty(0) } != 1 {
        return Err("`culumbus update` asks for confirmation and a password: run it in a terminal".into());
    }
    let base = up::cache_base(std::env::var("XDG_CACHE_HOME").ok().as_deref(), std::env::var("HOME").ok().as_deref())
        .ok_or("HOME is not set to an absolute path")?;
    up::remove_stale(&base, Duration::from_secs(86400));
    let tmp = up::TempDir::create_in(&base)?; // removed on every way out except Ctrl-C (see remove_stale)
    println!("Downloading {} ...", pkg.name);
    let (path, sha_text) = up::download_verified(&up::Net::download(), &rel.tag, pkg, sha, &tmp.0)?;
    let meta = up::read_meta(kind, &path)?;
    up::check_meta(&meta, kind, &rel, std::env::consts::ARCH, &info.current)?;
    println!("Checksum and package metadata ok. Installed: {}, new: {}.", info.current, info.latest);
    print!("Install {} with sudo? [y/N] ", info.latest);
    std::io::Write::flush(&mut std::io::stdout()).map_err(|e| e.to_string())?;
    let mut ans = String::new();
    std::io::stdin().read_line(&mut ans).map_err(|e| e.to_string())?;
    if !matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        println!("Cancelled.");
        return Ok(0);
    }
    up::verify_file(&path, &sha_text)?; // read again right before the install
    let cmd = up::install_command(installer, sudo, &path)?;
    let st = std::process::Command::new(&cmd[0]).args(&cmd[1..]).status().map_err(|e| format!("{}: {e}", cmd[0]))?;
    if !st.success() {
        return Err(format!("{installer} install failed ({st})"));
    }
    println!("Updated to {}. Restart the window to use the new version.", info.latest);
    Ok(0)
}

pub(crate) fn self_update(check: bool) -> Result<(), String> {
    let marker = config::dir()?.join("source-dir");
    let dir = PathBuf::from(
        std::fs::read_to_string(&marker)
            .map_err(|_| format!("{} not found: this copy was not installed with install.sh from a clone", marker.display()))?
            .trim(),
    );
    if !dir.join("install.sh").is_file() {
        return Err(format!("{} has no install.sh any more; run install.sh from your clone again", dir.display()));
    }
    let git = |args: &[&str]| -> Result<String, String> {
        let o = std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().map_err(|e| format!("git: {e}"))?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
        } else {
            Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()))
        }
    };
    git(&["fetch", "--quiet"])?;
    let behind: u32 = git(&["rev-list", "--count", "HEAD..@{u}"])
        .map_err(|_| format!("{} has no upstream branch (no GitHub remote yet): set one with `git push -u origin master`", dir.display()))?
        .parse().map_err(|_| "cannot count new commits".to_string())?;
    if behind == 0 {
        println!("already up to date ({})", git(&["rev-parse", "--short", "HEAD"])?);
        return Ok(());
    }
    println!("{behind} new commit(s) available");
    if check {
        return Ok(());
    }
    git(&["pull", "--ff-only", "--quiet"])?;
    let st = std::process::Command::new(dir.join("install.sh")).arg("--update").status().map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("install.sh --update failed".into());
    }
    println!("updated to {}", git(&["rev-parse", "--short", "HEAD"])?);
    Ok(())
}

pub(crate) fn service(action: ServiceCmd) -> Result<(), String> {
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    let unit_dir = PathBuf::from(&home).join(".config/systemd/user");
    let unit = unit_dir.join("culumbus.service");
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
            // a fresh install has no config dir yet; the daemon must find it and the database
            let dir = config::dir()?;
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
                println!("hint: no user session bus; log in again or run: sudo loginctl enable-linger $USER");
            }
            let exe = config::service_exe()?;
            let packaged = std::path::Path::new(PACKAGED_UNIT).is_file();
            if use_packaged_unit(&exe, packaged) {
                // the package ships the unit: a copy in ~/.config would shadow it
                ctl(&["daemon-reload"])?;
                ctl(&["enable", "--now", "culumbus.service"])?;
                println!("installed and started: packaged unit {PACKAGED_UNIT} (logs: journalctl --user -u culumbus)");
            } else {
                culumbus::desktop::write_daemon_unit()?;
                ctl(&["daemon-reload"])?;
                ctl(&["enable", "culumbus.service"])?;
                ctl(&["restart", "culumbus.service"])?; // уже работающая служба должна подхватить новый бинарник
                println!("installed and started: {} (logs: journalctl --user -u culumbus)", unit.display());
            }
            enable_linger();
            if db().ok().map_or(false, |c| config::get(&c, "tray").map_or(false, |v| v == "on")) {
                tray::apply(true); // значок на новом бинарнике
            }
        }
        ServiceCmd::Uninstall => {
            tray::remove_unit();
            let _ = ctl(&["disable", "--now", "culumbus.service"]);
            let _ = std::fs::remove_file(&unit);
            ctl(&["daemon-reload"])?;
            println!("service removed");
        }
    }
    Ok(())
}


/// Unit shipped by the Debian/RPM packages.
const PACKAGED_UNIT: &str = "/usr/lib/systemd/user/culumbus.service";

/// Use the packaged unit (no copy in ~/.config) only when the package is installed and the service runs the
/// packaged binary; a development or AppImage binary keeps the generated unit.
fn use_packaged_unit(exe: &std::path::Path, packaged_exists: bool) -> bool {
    packaged_exists && exe == std::path::Path::new("/usr/bin/culumbus")
}

/// Ask systemd to keep the user manager, and so the daemon, running after logout. Never fails the command.
fn enable_linger() {
    let out = match std::process::Command::new("loginctl").args(["enable-linger", &linger_user()]).output() {
        Ok(o) if o.status.success() => {
            println!("linger: enabled (the daemon keeps running after logout)");
            return;
        }
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            if err.is_empty() { format!("exit status {}", o.status) } else { err }
        }
        Err(e) => format!("loginctl: {e}"),
    };
    println!("linger: not enabled ({out}); on a server run: sudo loginctl enable-linger $USER");
}

/// The current user's name: $USER, else `id -un` (no environment changes).
fn linger_user() -> String {
    if let Some(u) = std::env::var("USER").ok().filter(|u| !u.is_empty()) {
        return u;
    }
    std::process::Command::new("id")
        .arg("-un")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod service_tests {
    use super::use_packaged_unit;
    use std::path::Path;

    #[test]
    fn packaged_unit_only_for_packaged_binary() {
        assert!(use_packaged_unit(Path::new("/usr/bin/culumbus"), true));
        assert!(!use_packaged_unit(Path::new("/usr/bin/culumbus"), false));
        assert!(!use_packaged_unit(Path::new("/home/u/.local/share/culumbus/bin/culumbus"), true));
        assert!(!use_packaged_unit(Path::new("/home/u/Projects/culumbus/target/debug/culumbus"), true));
    }
}

#[cfg(test)]
mod pause_tests {
    use super::accounts_paused_line;

    #[test]
    fn accounts_paused_line_only_when_paused() {
        assert_eq!(accounts_paused_line((0, 3)), None);
        assert_eq!(accounts_paused_line((0, 0)), None);
        assert_eq!(accounts_paused_line((2, 3)).as_deref(), Some("accounts paused: 2 of 3"));
    }
}
