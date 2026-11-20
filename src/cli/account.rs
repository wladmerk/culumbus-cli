//! Команды CLI: account.
use culumbus::{auth, config, daemon};
use serde_json::json;
use std::{path::PathBuf, time::Duration};
use crate::cli::util::*;

pub(crate) fn login_cmd(json: bool, client_file: Option<PathBuf>, no_login: bool, manual: bool) -> Result<u8, String> {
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
    let (email, name) = about(&t.access)?;
    if email.is_empty() {
        return Err("Google did not tell which account this is: try again".into());
    }
    let id = config::ensure_account(&conn, &email)?;
    config::save_token_in(&config::dir()?, id, &rt)?;
    if daemon::is_running() {
        let _ = daemon::request(&json!({"cmd": "reload"}), Duration::from_secs(3600));
    }
    out(json, || format!("signed in as {name} <{email}>"), || json!({"email": email, "name": name}));
    Ok(0)
}

/// Вход в Dropbox: адрес входа печатается, адрес после входа вставляется обратно (как `login --manual` у Google).
pub(crate) fn login_dropbox_cmd(json: bool) -> Result<u8, String> {
    let conn = db()?;
    let key = config::get(&conn, "dropbox-key")?;
    if key.is_empty() {
        return Err("set the Dropbox app key first: `culumbus config set dropbox-key <App key>` (create the app: docs/PROVIDERS.md)".into());
    }
    let redirect = "http://127.0.0.1:1/";
    let (url, verifier, state) = culumbus::dropbox::begin(&key, redirect)?;
    println!("1. Open this address in a browser on any computer and sign in to Dropbox:\n\n{url}\n");
    println!("2. Dropbox then sends the browser to an address that does not load (it starts with {redirect}?code=). Copy the WHOLE address from the browser bar.");
    eprint!("3. Paste it here and press Enter: ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    let (code, st) = culumbus::web::parse_redirect(&line)?;
    if st != state {
        return Err("this address belongs to another sign-in attempt: run `culumbus login --cloud dropbox` again and use the new address".into());
    }
    let (access, refresh) = culumbus::dropbox::finish(&key, &code, redirect, &verifier)?;
    use culumbus::provider::Provider;
    let (email, name) = culumbus::dropbox::Dropbox::new(access).whoami()?;
    if email.is_empty() {
        return Err("Dropbox did not tell which account this is: try again".into());
    }
    let id = config::find_or_add_account(&conn, "dropbox", &email)?;
    config::save_token_in(&config::dir()?, id, &refresh)?;
    if daemon::is_running() {
        let _ = daemon::request(&json!({"cmd": "reload"}), Duration::from_secs(3600));
    }
    out(json, || format!("signed in to Dropbox as {name} <{email}> (account {id})"), || json!({"account": id, "email": email, "name": name}));
    Ok(0)
}

pub(crate) fn logout_cmd(account: Option<String>) -> Result<u8, String> {
    let id = match db() {
        Ok(c) => config::resolve_account(&c, account.as_deref()).or_else(|e| if account.is_some() { Err(e) } else { Ok(1) })?,
        Err(_) => 1,
    };
    if config::remove_token_in(&config::dir()?, id)? {
        println!("signed out (token removed); links and files are untouched");
    } else {
        println!("not signed in");
    }
    Ok(0)
}

pub(crate) fn whoami_cmd(json: bool) -> Result<u8, String> {
    let id = db().ok().and_then(|c| config::default_account(&c).ok()).unwrap_or(1);
    let access = config::access_token_for(id)?;
    let (email, name) = about(&access)?;
    if let Ok(conn) = db() {
        let _ = config::ensure_account(&conn, &email); // интерфейс показывает почту из базы
    }
    out(json, || format!("{name} <{email}>"), || json!({"email": email, "name": name}));
    Ok(0)
}
