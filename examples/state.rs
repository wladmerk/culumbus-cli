//! cargo run --example state -- baseline sync-test ~/GDriveTest 2>/dev/null
//! cargo run --example state -- status   sync-test ~/GDriveTest 2>/dev/null
//! baseline: записывает в ~/.config/culumbus/state.db всё, что есть и в облаке, и на диске, как «синхронизировано»
//! (без сверки содержимого - запускать сразу после pull). status: печатает план, ничего не применяет.
//! Ни Drive, ни локальные файлы не меняются.
use culumbus::{auth, drive, scan, state, tree};
use std::{collections::{BTreeMap, HashMap}, path::Path};

fn main() -> Result<(), String> {
    let mut a = std::env::args().skip(1);
    let usage = "usage: state <baseline|status> <drive subpath> <local dir>";
    let mode = a.next().ok_or(usage)?;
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
    let (local, _skipped) = scan::scan(Path::new(&local_dir)).map_err(|e| e.to_string())?;
    let mut conn = state::open_db(&format!("{dir}/state.db"))?;
    match mode.as_str() {
        "baseline" => {
            conn.execute(
                "INSERT OR IGNORE INTO accounts(id,email,root_dir,added_at) VALUES(1,'me',?1,0)",
                [&local_dir],
            )
            .map_err(|e| e.to_string())?;
            let rows: Vec<_> = tr
                .list
                .iter()
                .filter_map(|(i, p)| {
                    let rel = p.strip_prefix(pre.as_str())?;
                    Some((rel.to_string(), *i, local.get(rel)?))
                })
                .collect();
            state::record(&mut conn, 1, &rows)?;
            println!("baseline: recorded {}", rows.len());
        }
        "status" => {
            let base = state::load_base(&conn)?;
            let cloud: HashMap<String, &drive::Item> = tr
                .list
                .iter()
                .filter_map(|(i, p)| p.strip_prefix(pre.as_str()).map(|r| (r.to_string(), *i)))
                .collect();
            let plan = state::plan(&base, &cloud, &local);
            let mut n: BTreeMap<String, usize> = BTreeMap::new();
            for (_, a) in &plan {
                *n.entry(format!("{a:?}")).or_default() += 1;
            }
            let s: Vec<String> = n.iter().map(|(k, v)| format!("{k}: {v}")).collect();
            println!("ok: base {}, cloud {}, local {}; {}", base.len(), cloud.len(), local.len(), s.join(", "));
            for (p, a) in plan.iter().filter(|(_, a)| format!("{a:?}") != "Nothing").take(20) {
                println!("  {a:?}  {p}");
            }
        }
        _ => return Err(usage.into()),
    }
    Ok(())
}
