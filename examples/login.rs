//! Живая проверка входа: cargo run --example login
//! Читает ~/.config/culumbus/client.json, пишет ~/.config/culumbus/token.json (0600),
//! делает один запрос к Drive и печатает только число файлов на странице.
use culumbus::auth;
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt};

fn main() -> Result<(), String> {
    let dir = format!(
        "{}/.config/culumbus",
        std::env::var("HOME").map_err(|e| e.to_string())?
    );
    let json = fs::read_to_string(format!("{dir}/client.json")).map_err(|e| e.to_string())?;
    let c = auth::load_client(&json)?;
    let t = auth::login(&c, &culumbus::auth::LoginMode::Add)?;
    let rt = t
        .refresh
        .ok_or("no refresh_token (remove the app in your Google account permissions and retry)")?;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(format!("{dir}/token.json"))
        .map_err(|e| e.to_string())?;
    f.write_all(serde_json::json!({ "refresh_token": rt }).to_string().as_bytes())
        .map_err(|e| e.to_string())?;
    let r: serde_json::Value =
        ureq::get("https://www.googleapis.com/drive/v3/files?pageSize=1&fields=files(id)")
            .set("Authorization", &format!("Bearer {}", t.access))
            .call()
            .map_err(|e| e.to_string())?
            .into_json()
            .map_err(|e| e.to_string())?;
    println!(
        "ok: Drive answered, files on page: {}",
        r["files"].as_array().map_or(0, |a| a.len())
    );
    Ok(())
}
