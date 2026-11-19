//! Живая проверка чтения: cargo run --example probe
//! Нужен token.json от примера login. Печатает только счётчики (прогресс в stderr), имена не выводит.
use culumbus::{auth, drive};

fn main() -> Result<(), String> {
    let dir = format!(
        "{}/.config/culumbus",
        std::env::var("HOME").map_err(|e| e.to_string())?
    );
    let c = auth::load_client(
        &std::fs::read_to_string(format!("{dir}/client.json")).map_err(|e| e.to_string())?,
    )?;
    let t: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(format!("{dir}/token.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let access = auth::refresh(&c, t["refresh_token"].as_str().ok_or("no refresh_token")?)?;
    eprintln!("token refreshed");
    let start = std::time::Instant::now();
    let (mut folders, mut gdocs, mut other, mut pages) = (0, 0, 0, 0);
    let mut page: Option<String> = None;
    loop {
        let (items, next) = drive::list_page(&access, page.as_deref())?;
        pages += 1;
        for i in &items {
            if i.is_folder() {
                folders += 1
            } else if i.is_gdoc() {
                gdocs += 1
            } else {
                other += 1
            }
        }
        eprintln!(
            "page {pages}: total {} items, {:?}",
            folders + gdocs + other,
            start.elapsed()
        );
        match next {
            Some(n) => page = Some(n),
            None => break,
        }
    }
    let tok = drive::start_token(&access)?;
    let ch = drive::changes_page(&access, &tok)?;
    println!(
        "ok: {pages} pages, folders {folders}, gdocs {gdocs}, other {other}, {:?}; changes since now: {}",
        start.elapsed(),
        ch.changes.len()
    );
    Ok(())
}
