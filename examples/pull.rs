//! cargo run --example pull -- sync-test ~/GDriveTest 2>/dev/null
//! Скачивает поддерево Drive в локальную папку. Drive не меняет. Существующие файлы не трогает.
//! Токен доступа живёт около часа: для больших деревьев не годится (демон будет обновлять).
use culumbus::{apply, auth, drive, tree};
use std::path::Path;

fn main() -> Result<(), String> {
    let mut a = std::env::args().skip(1);
    let usage = "usage: pull <drive subpath> <local dir>";
    let sub = a.next().ok_or(usage)?;
    let local = a.next().ok_or(usage)?;
    let dir = format!("{}/.config/culumbus", std::env::var("HOME").map_err(|e| e.to_string())?);
    let rd = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).map_err(|e| e.to_string());
    let c = auth::load_client(&rd("client.json")?)?;
    let t: serde_json::Value = serde_json::from_str(&rd("token.json")?).map_err(|e| e.to_string())?;
    let access = auth::refresh(&c, t["refresh_token"].as_str().ok_or("no refresh_token")?)?;
    let root = tree::root_id(&access)?;
    let (mut items, mut page) = (vec![], None::<String>);
    loop {
        let (v, next) = drive::list_page(&access, page.as_deref())?;
        items.extend(v);
        eprintln!("listed {}", items.len());
        match next {
            Some(n) => page = Some(n),
            None => break,
        }
    }
    let tr = tree::build(&items, &root, "office");
    let pre = format!("{sub}/");
    let (mut dirs, mut ok, mut bytes, mut skipped) = (0, 0, 0u64, 0);
    let mut errs: Vec<String> = vec![];
    for (it, p) in &tr.list {
        let Some(rel) = p.strip_prefix(pre.as_str()) else { continue };
        let dest = Path::new(&local).join(rel);
        if it.is_folder() {
            std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
            dirs += 1;
            continue;
        }
        let id = it.id.as_str();
        let r = if let Some(m) = drive::export_mime(&it.mime, "office") {
            apply::store(&dest, id, it.modified_ms, None, culumbus::hash::HashKind::Md5, |w| drive::export(&access, id, m, w))
        } else if it.mime.starts_with("application/vnd.google-apps.") {
            skipped += 1;
            continue;
        } else {
            apply::store(&dest, id, it.modified_ms, it.hash.as_deref(), culumbus::hash::HashKind::Md5, |w| {
                drive::download(&access, id, w)
            })
        };
        match r {
            Ok(n) => {
                ok += 1;
                bytes += n
            }
            Err(e) => errs.push(format!("{rel}: {e}")),
        }
    }
    println!(
        "done: dirs {dirs}, files written {ok} ({bytes} B), skipped (unsupported google types) {skipped}, errors {}",
        errs.len()
    );
    for e in errs.iter().take(3) {
        println!("error: {e}");
    }
    Ok(())
}
