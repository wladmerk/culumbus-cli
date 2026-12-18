//! cargo run --example dryrun -- sync-test ~/GDriveTest 2>/dev/null
//! Сухой прогон первого прохода (без базы): облако поддерева против локальной папки.
//! Ничего не пишет и не скачивает. Печатает только счётчики действий и байты.
use culumbus::{
    auth, drive,
    engine::{decide, Action, Side},
    scan, tree,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

fn main() -> Result<(), String> {
    let mut a = std::env::args().skip(1);
    let usage = "usage: dryrun <drive subpath> <local dir>";
    let sub = a.next().ok_or(usage)?;
    let local_dir = a.next().ok_or(usage)?;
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
    let cloud: HashMap<&str, &drive::Item> = tr
        .list
        .iter()
        .filter_map(|(i, p)| p.strip_prefix(pre.as_str()).map(|r| (r, *i)))
        .collect();
    let (local, skipped) = scan::scan(Path::new(&local_dir)).map_err(|e| format!("{local_dir}: {e}"))?;
    let keys: BTreeSet<&str> = cloud.keys().copied().chain(local.keys().map(|s| s.as_str())).collect();
    let mut counts: BTreeMap<String, (usize, i64)> = BTreeMap::new();
    for &p in &keys {
        let (l, c) = (local.get(p), cloud.get(p));
        let act = match (l, c) {
            (Some(l), Some(c)) if l.dir && c.is_folder() => Action::Nothing,
            _ => decide(
                false,
                true,
                if l.is_some() { Side::Changed } else { Side::Missing },
                if c.is_some() { Side::Changed } else { Side::Missing },
            ),
        };
        let bytes = match act {
            Action::Download => c.and_then(|c| c.size).unwrap_or(0),
            Action::Upload => l.map_or(0, |l| l.size),
            _ => 0,
        };
        let e = counts.entry(format!("{act:?}")).or_default();
        e.0 += 1;
        e.1 += bytes;
    }
    let s: Vec<String> = counts.iter().map(|(k, (n, b))| format!("{k}: {n} ({b} B)")).collect();
    println!("ok: cloud {}, local {}, symlinks skipped {}; {}", cloud.len(), local.len(), skipped.len(), s.join(", "));
    Ok(())
}
