//! culumbus: двусторонняя синхронизация папок Google Drive (демон + CLI). Описание: docs/CLI-SPEC.md.
mod cli;
use cli::{args::*, commands::*, util::*};
use clap::Parser;
use culumbus::{
    auth, config, daemon, events, pending, state, tray,
};
use serde_json::{json, Value};
use std::{
    path::Path,
    process::ExitCode,
    time::Duration,
};


fn main() -> ExitCode {
    // `culumbus status | head`: закрытый конвейер не должен давать панику (Rust по умолчанию игнорирует SIGPIPE)
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    culumbus::crash::install_hook();
    let cli = Cli::parse();
    culumbus::legacy::migrate(); // следы прежнего имени gdsync: перенести настройки, убрать старые службы
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

fn run(cli: Cli) -> Result<u8, String> {
    let json = cli.json;
    if matches!(cli.cmd, Cmd::Pause | Cmd::Resume) {
        return set_pause(matches!(cli.cmd, Cmd::Pause), json);
    }
    match cli.cmd {
        Cmd::Daemon => daemon::run().map(|_| 0),
        Cmd::Stop => {
            daemon::request(&json!({"cmd": "stop"}), Duration::from_secs(30))?;
            println!("daemon stopped");
            Ok(0)
        }
        Cmd::Conflicts => {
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
        Cmd::Resolve { drive_path, keep } => {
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
        Cmd::Tray => tray::run().map(|_| 0),
        Cmd::Service { action } => service(action).map(|_| 0),
        Cmd::SelfUpdate { check } => self_update(check).map(|_| 0),
        Cmd::Login { client_file, no_login, manual } => {
            let conn = db()?;
            if let Some(f) = client_file {
                let text = std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
                auth::load_client(&text)?;
                write_private(&config::client_path()?, text.as_bytes())?;
                if no_login {
                    println!("OAuth client saved to {}", config::client_path()?.display());
                    return Ok(0);
                }
            }
            let cp = config::client_path()?;
            let text = std::fs::read_to_string(&cp).map_err(|_| {
                format!(
                    "no OAuth client at {}: create a Desktop app client in Google Cloud Console and run `culumbus login --client-file <file>`",
                    cp.display()
                )
            })?;
            let c = auth::load_client(&text)?;
            let t = if manual {
                let redirect = "http://127.0.0.1:1";
                let (url, verifier, state) = auth::begin(&c, redirect)?;
                println!("1. Open this address in a browser on any computer and sign in:\n\n{url}\n");
                println!("2. Google then sends the browser to an address that does not load (it starts with {redirect}/?code=). Copy the WHOLE address from the browser bar.");
                eprint!("3. Paste it here and press Enter: ");
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
                let (code, st) = culumbus::web::parse_redirect(&line)?;
                if st != state {
                    return Err("this address belongs to another sign-in attempt: run `culumbus login --manual` again and use the new address".into());
                }
                auth::finish(&c, &code, redirect, &verifier)?
            } else {
                auth::login(&c)?
            };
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
            if let Ok(conn) = db() {
                let _ = config::ensure_account(&conn, &email); // интерфейс показывает почту из базы
            }
            out(json, || format!("{name} <{email}>"), || json!({"email": email, "name": name}));
            Ok(0)
        }
        Cmd::Tree { path, depth, files } => {
            let mut conn = db()?;
            need_login(&conn)?;
            tree_cmd(&mut conn, path, depth, files, json)?;
            Ok(0)
        }
        Cmd::RootFiles { action } => {
            let mut conn = db()?;
            if action == "status" {
                let l = config::root_files_link(&conn)?;
                out(
                    json,
                    || match &l {
                        Some(l) => format!("on: files of the Drive root <-> {}", l.local_dir),
                        None => "off".into(),
                    },
                    || json!({"enabled": l.is_some(), "local_dir": l.as_ref().map(|l| l.local_dir.clone())}),
                );
                return Ok(0);
            }
            need_login(&conn)?;
            config::set_root_files(&conn, action == "on")?;
            if action == "on" {
                if !json {
                    println!("files of the Drive root are now synced; syncing now...");
                }
                return do_sync(&mut conn, None, false, false, json);
            }
            out(json, || "stopped: the files stay where they are".into(), || json!({"enabled": false}));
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
                    out(json, || if v.is_empty() { "root is not set: `culumbus root set <dir>`".into() } else { format!("root: {v}") }, || json!({"root": v}));
                }
            }
            Ok(0)
        }
        Cmd::Add { drive_path, to, exclude } => {
            let mut conn = db()?;
            need_login(&conn)?;
            let dp = config::normalize_drive_path(&drive_path)?;
            let local = match to {
                Some(t) => abs(&t)?,
                None => {
                    let root = config::get(&conn, "root")?;
                    if root.is_empty() {
                        return Err("no local folder: pass --to <dir> or set a root with `culumbus root set <dir>`".into());
                    }
                    Path::new(&root).join(&dp)
                }
            };
            check_drive_path(&mut conn, &dp, true)?;
            // исключения проверяем до создания связи (опечатка не должна оставить половину сделанного)
            let mut rels: Vec<String> = vec![];
            for x in &exclude {
                let n = config::normalize_drive_path(x)?;
                let rel = n.strip_prefix(&format!("{dp}/")).unwrap_or(&n).to_string();
                check_drive_path(&mut conn, &format!("{dp}/{rel}"), false)?;
                if !rels.contains(&rel) {
                    rels.push(rel);
                }
            }
            std::fs::create_dir_all(&local).map_err(|e| format!("{}: {e}", local.display()))?;
            let (link, adopted) = config::add_link(&conn, &dp, &local.to_string_lossy())?;
            for rel in &rels {
                config::add_exclusion(&conn, &link, rel)?;
            }
            if !json {
                println!("link: {} <-> {}", link.drive_path, link.local_dir);
                if !rels.is_empty() {
                    println!("  excluding: {}", rels.join(", "));
                }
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
        Cmd::Exclude { drive_path } => {
            let mut conn = db()?;
            let (link, rel) = config::locate(&conn, &drive_path)?;
            // путь должен существовать на Диске или в локальной папке связи: опечатка не должна тихо ничего не значить
            if !Path::new(&link.local_dir).join(&rel).exists() {
                need_login(&conn)?;
                check_drive_path(&mut conn, &if link.drive_path == "/" { rel.clone() } else { format!("{}/{rel}", link.drive_path) }, false)?;
            }
            config::add_exclusion(&conn, &link, &rel)?;
            let n = state::forget_under(&mut conn, link.id, &rel)?;
            let link = config::Link { drive_path: if link.drive_path == "/" { String::new() } else { link.drive_path.clone() }, ..link };
            out(
                json,
                || {
                    format!(
                        "excluded {}/{rel} (forgot {n} synced entries); files on disk and in Drive are untouched.\n\
                         The local copy stays where it is: delete it yourself if you do not need it. Undo: culumbus include \"{}/{rel}\"",
                        link.drive_path, link.drive_path
                    )
                },
                || json!({"link": link.drive_path, "excluded": rel, "forgotten": n}),
            );
            Ok(0)
        }
        Cmd::Include { drive_path } => {
            let mut conn = db()?;
            need_login(&conn)?;
            let (link, rel) = config::locate(&conn, &drive_path)?;
            if !config::remove_exclusion(&conn, &link, &rel)? {
                let ex = config::exclusions(&conn, link.id)?;
                return Err(match ex.iter().find(|e| config::is_excluded(&rel, std::slice::from_ref(e))) {
                    Some(e) => format!("`{}/{rel}` is inside the excluded `{}/{e}`: include that one instead", link.drive_path, link.drive_path),
                    None => format!("`{}/{rel}` is not excluded", link.drive_path),
                });
            }
            if !json {
                println!("included {}/{rel}; syncing it now...", if link.drive_path == "/" { "" } else { &link.drive_path });
            }
            do_sync(&mut conn, (link.drive_path != "/").then_some(link.drive_path), false, false, json)
        }
        Cmd::Pause | Cmd::Resume => unreachable!("handled below"),
        Cmd::Ui { print, start, tailscale } => {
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
            let url = format!("http://127.0.0.1:{port}/?token={}", culumbus::web::ensure_token()?);
            if start && !daemon::is_running() {
                start_daemon(&conn)?;
            }
            if !daemon::is_running() {
                eprintln!("note: the daemon is not running, start it first (`culumbus daemon` or `culumbus service install`)");
            }
            out(json, || url.clone(), || json!({"url": url}));
            if !print && !json {
                let _ = std::process::Command::new("xdg-open").arg(&url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
            }
            Ok(0)
        }
        Cmd::Report { title, note, with_paths, output, github, yes } => {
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
        Cmd::Log { limit, link, kind, problems, clear } => {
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
            let rows = events::list(&conn, &events::Filter { link, kind, problems, before_id: None, after_id: None, since_ts: None }, limit)?;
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
        Cmd::Ignore { action } => {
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
        Cmd::List => {
            let conn = db()?;
            let mut links = config::links(&conn)?;
            links.extend(config::pick_links(&conn)?);
            let last: Option<Value> = config::get_raw(&conn, "last_pass")?.and_then(|s| serde_json::from_str(&s).ok());
            let rows: Vec<Value> = links
                .iter()
                .map(|l| {
                    let n: i64 = conn.query_row("SELECT count(*) FROM nodes WHERE link_id=?1", [l.id], |r| r.get(0)).unwrap_or(0);
                    let rep = last.as_ref().and_then(|v| v["reports"].as_array()).and_then(|a| a.iter().find(|r| r["link"] == l.drive_path.as_str()));
                    let ex = config::exclusions(&conn, l.id).unwrap_or_default();
                    let picked = if l.pick { config::picks(&conn, l.id).unwrap_or_default() } else { vec![] };
                    json!({"drive_path": l.drive_path, "local_dir": l.local_dir, "synced_items": n, "excluded": ex,
                           "files_only": l.pick, "picked": picked, "last_pass": last.as_ref().map(|v| v["time"].clone()), "last_report": rep})
                })
                .collect();
            if json {
                println!("{}", json!({"links": rows}));
            } else if rows.is_empty() {
                println!("no links: add one with `culumbus add <drive path>`");
            } else {
                for r in &rows {
                    let when = r["last_pass"].as_u64().map(ago).unwrap_or_else(|| "never synced".into());
                    println!("{} <-> {}   ({} items, {when})", r["drive_path"].as_str().unwrap_or(""), r["local_dir"].as_str().unwrap_or(""), r["synced_items"]);
                    let pk: Vec<&str> = r["picked"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
                    if r["files_only"] == true {
                        println!("    only the selected files (no subfolders): {}", pk.join(", "));
                    }
                    let ex: Vec<&str> = r["excluded"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
                    if !ex.is_empty() {
                        println!("    excluding: {}", ex.join(", "));
                    }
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
                    if key == "tray" {
                        tray::apply(v == "on");
                    }
                    out(json, || format!("{key} = {v}"), || json!({key.clone(): v}));
                }
            }
            Ok(0)
        }
    }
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
            assert!(cfg.contains(key), "setting `{key}` is not described in `culumbus config --help`");
        }
    }
}
