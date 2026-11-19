//! cargo run --example plan [-- "Папка/Подпапка"]
//! Читает Диск (около минуты), печатает только счётчики по поддереву My Drive. Ничего не пишет.
use culumbus::{auth, drive, tree};
use std::collections::HashSet;

fn main() -> Result<(), String> {
    let sub = std::env::args().nth(1).unwrap_or_default();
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
    let inside = |p: &str| sub.is_empty() || p == sub || p.starts_with(&format!("{sub}/"));
    let (mut dirs, mut files, mut gdocs, mut bytes, mut longest) = (0, 0, 0, 0i64, 0);
    for (i, p) in tr.list.iter().filter(|(_, p)| inside(p)) {
        longest = longest.max(p.len());
        if i.is_folder() {
            dirs += 1
        } else if i.is_gdoc() {
            gdocs += 1
        } else {
            files += 1;
            bytes += i.size.unwrap_or(0)
        }
    }
    // Разбор сирот: без родителя / родитель не в листинге / родитель сам сирота.
    let all: HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let seen: HashSet<&str> = tr.list.iter().map(|(i, _)| i.id.as_str()).collect();
    let (mut no_parent, mut parent_unlisted, mut under_orphan, mut orphan_bytes) = (0, 0, 0, 0i64);
    for i in items.iter().filter(|i| !seen.contains(i.id.as_str())) {
        orphan_bytes += i.size.unwrap_or(0);
        match i.parent.as_deref() {
            None => no_parent += 1,
            Some(p) if !all.contains(p) => parent_unlisted += 1,
            Some(_) => under_orphan += 1,
        }
    }
    println!(
        "ok: under My Drive {}, renamed duplicates {}; subtree {:?}: dirs {dirs}, files {files}, gdocs {gdocs}, bytes {bytes}, longest path {longest}; orphans {}: no parent {no_parent}, parent not listed {parent_unlisted}, under another orphan {under_orphan}, orphan bytes {orphan_bytes}",
        tr.list.len(), tr.renamed, sub, tr.orphans
    );
    Ok(())
}
