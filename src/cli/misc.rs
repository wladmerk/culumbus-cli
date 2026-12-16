//! Команды CLI: misc.
use culumbus::{config, daemon, events, pending, tray};
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};
use crate::cli::{args::*, util::*};

pub(crate) fn stop_cmd(_json: bool) -> Result<u8, String> {
    daemon::request(&json!({"cmd": "stop"}), Duration::from_secs(30))?;
    println!("daemon stopped");
    Ok(0)
}

pub(crate) fn conflicts_cmd(json: bool) -> Result<u8, String> {
    let conn = db()?;
    let rows = pending::list(&conn)?;
    if json {
        println!("{}", json!({"conflicts": rows}));
    } else if rows.is_empty() {
        println!("no conflicts are waiting for a decision");
    } else {
        for r in &rows {
            let t = |k: &str| r[k].as_i64().map_or("-".to_string(), fmt_local);
            let sz = |k: &str| r[k].as_i64().map_or("-".to_string(), |n| format!("{n} B"));
            println!(
                "{}\n    this computer: {} {}   cloud: {} {}{}",
                r["drive_path"].as_str().unwrap_or(""),
                sz("local_size"),
                t("local_mtime"),
                sz("cloud_size"),
                t("cloud_modified"),
                r["choice"].as_str().map_or(String::new(), |c| format!("   decided: {c}, applied at the next pass"))
            );
        }
    }
    Ok(0)
}

pub(crate) fn resolve_cmd(json: bool, drive_path: String, keep: Keep) -> Result<u8, String> {
    let conn = db()?;
    let (link_id, path) = pending::locate(&conn, &drive_path)?;
    let choice = match keep {
        Keep::Cloud => "cloud",
        Keep::Local => "local",
        Keep::Both => "both",
    };
    pending::set_choice(&conn, link_id, &path, choice)?;
    if daemon::is_running() {
        let _ = daemon::request(&json!({"cmd": "sync"}), Duration::from_secs(3600));
    }
    out(json, || format!("{drive_path}: keeping {choice}"), || json!({"drive_path": drive_path, "keep": choice}));
    Ok(0)
}

pub(crate) fn ui_cmd(json: bool, print: bool, start: bool, tailscale: bool) -> Result<u8, String> {
    let conn = db()?;
    let port = config::get(&conn, "ui-port")?;
    if port == "0" {
        return Err("the web interface is off: culumbus config set ui-port 8484, then restart the daemon".into());
    }
    if tailscale {
        if start && !daemon::is_running() {
            start_daemon(&conn)?;
        }
        let url = tailscale_link(&conn, &port)?;
        out(json, || url.clone(), || json!({"url": url}));
        return Ok(0);
    }
    if start && !daemon::is_running() {
        start_daemon(&conn)?;
    }
    let base = format!("http://127.0.0.1:{port}");
    let url = if daemon::is_running() {
        // одноразовый код на 60 секунд вместо постоянного токена: адрес попадает в список процессов и в историю
        culumbus::web::login_url(&base, 60)?
    } else if print {
        // для окна: адрес и порт нужны до запуска демона, код оно возьмёт повторным вызовом, когда демон поднимется
        eprintln!("note: the daemon is not running, so this address has no login code yet");
        format!("{base}/")
    } else {
        return Err("the daemon is not running: start it (`culumbus daemon` or `culumbus service install`), or use `culumbus ui --start`".into());
    };
    out(json, || url.clone(), || json!({"url": url}));
    if !print && !json {
        let _ = std::process::Command::new("xdg-open").arg(&url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
    }
    Ok(0)
}

pub(crate) fn report_cmd(json: bool, title: Option<String>, note: Option<String>, with_paths: bool, output: Option<PathBuf>, github: bool, yes: bool) -> Result<u8, String> {
    let conn = db()?;
    let st = daemon::request(&json!({"cmd": "status"}), std::time::Duration::from_secs(2)).ok();
    let r = culumbus::report::build(&conn, st.as_ref(), title.as_deref().unwrap_or(""), note.as_deref().unwrap_or(""), with_paths);
    if json {
        println!("{}", json!({"title": r.title, "body": r.body, "url": culumbus::report::new_issue_url(&r)}));
        return Ok(0);
    }
    if let Some(f) = &output {
        write_private(f, format!("# {}\n\n{}", r.title, r.body).as_bytes())?;
        eprintln!("report saved to {}", f.display());
    } else {
        println!("# {}\n\n{}", r.title, r.body);
    }
    if github {
        if !yes {
            eprint!("\nSend this as an issue to github.com/{}? [y/N] ", culumbus::report::REPO);
            let mut a = String::new();
            std::io::stdin().read_line(&mut a).map_err(|e| e.to_string())?;
            if !matches!(a.trim().to_lowercase().as_str(), "y" | "yes" | "д" | "да") {
                eprintln!("not sent");
                return Ok(0);
            }
        }
        if culumbus::report::gh_ready() {
            println!("{}", culumbus::report::submit_gh(&r)?);
        } else {
            eprintln!("`gh` is not installed or not signed in (`gh auth login`); open this address and press \"Submit new issue\":");
            println!("{}", culumbus::report::new_issue_url(&r));
        }
    }
    Ok(0)
}

pub(crate) fn log_cmd(json: bool, limit: usize, link: Option<String>, kind: Option<String>, problems: bool, clear: bool) -> Result<u8, String> {
    let conn = db()?;
    let link = link.map(|l| config::normalize_drive_path(&l)).transpose()?;
    if clear {
        if link.is_some() {
            return Err("--clear does not take --link".into());
        }
        let n = events::clear(&conn, kind.as_deref(), problems)?;
        out(json, || format!("cleared {n} event(s)"), || json!({"cleared": n}));
        return Ok(0);
    }
    let rows = events::list(&conn, &events::Filter { link, kind, problems, before_id: None, after_id: None, since_ts: None, account: None }, limit)?;
    if json {
        println!("{}", json!({"events": rows.iter().map(|(id, e)| e.to_json(*id)).collect::<Vec<_>>()}));
    } else if rows.is_empty() {
        println!("no events yet");
    } else {
        for (_, e) in &rows {
            let mark = match e.level.as_str() {
                "error" => "!!",
                "warn" => " !",
                _ => "  ",
            };
            let place = if e.path.is_empty() { e.link.clone() } else { format!("{}/{}", e.link, e.path) };
            println!("{} {mark} {:<13} {place}{}", fmt_local(e.ts), e.kind, if e.detail.is_empty() { String::new() } else { format!("  ({})", e.detail) });
        }
    }
    Ok(0)
}

pub(crate) fn ignore_cmd(json: bool, action: IgnoreCmd) -> Result<u8, String> {
    let conn = db()?;
    match action {
        IgnoreCmd::Add { pattern } => {
            let p = config::add_ignore(&conn, &pattern)?;
            out(
                json,
                || format!("ignoring `{p}` from now on; files already synced stay where they are (Drive and disk), they are just no longer synced"),
                || json!({"added": p}),
            );
        }
        IgnoreCmd::Remove { pattern } => {
            if !config::remove_ignore(&conn, &pattern)? {
                return Err(format!(
                    "no rule `{}` (see `culumbus ignore list`; the built-in list is switched off with `culumbus config set ignore-defaults off`)",
                    pattern.trim()
                ));
            }
            out(json, || format!("removed `{}`; matching files are synced again from the next pass", pattern.trim()), || json!({"removed": pattern.trim()}));
        }
        IgnoreCmd::List => {
            let defaults_on = config::get(&conn, "ignore-defaults")? == "on";
            let mine = config::ignore_rules(&conn)?;
            if json {
                println!("{}", json!({"defaults_on": defaults_on, "defaults": culumbus::rules::DEFAULTS, "rules": mine}));
            } else {
                if defaults_on {
                    println!("built-in (ignore-defaults = on): {}", culumbus::rules::DEFAULTS.join("  "));
                } else {
                    println!("built-in list is off (culumbus config set ignore-defaults on)");
                }
                if mine.is_empty() {
                    println!("your rules: none (culumbus ignore add <pattern>)");
                } else {
                    println!("your rules:");
                    for r in &mine {
                        println!("  {r}");
                    }
                }
            }
        }
        IgnoreCmd::Check { path } => {
            let rules = config::rules(&conn)?;
            let is_dir = path.ends_with('/');
            let rel = path.trim_end_matches('/');
            let hit = rules.which(rel, is_dir);
            out(
                json,
                || match &hit {
                    Some(p) => format!("ignored by `{p}`"),
                    None => "not ignored".to_string(),
                },
                || json!({"path": rel, "ignored": hit.is_some(), "rule": hit}),
            );
        }
    }
    Ok(0)
}

pub(crate) fn sync_cmd(json: bool, path: Option<String>, dry_run: bool, allow_deletes: bool) -> Result<u8, String> {
    let mut conn = db()?;
    need_login(&conn)?;
    do_sync(&mut conn, path, dry_run, allow_deletes, json)
}

pub(crate) fn config_cmd(json: bool, action: ConfigCmd) -> Result<u8, String> {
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
            let (v, files_off) = if key == "root" { config::set_shared_root(&conn, &value)? } else { (config::set(&conn, &key, &value)?, false) };
            if key == "tray" {
                tray::apply(v == "on");
            }
            out(json, || format!("{key} = {v}"), || if files_off { json!({key.clone(): v, "root_files_off": true}) } else { json!({key.clone(): v}) });
            if files_off && !json {
                println!("note: \"files of the Drive root\" link was switched off because the root changed; enable it again in the Folders page or with `culumbus root-files on`");
            }
        }
    }
    Ok(0)
}
