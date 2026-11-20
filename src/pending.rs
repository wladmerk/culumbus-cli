//! Конфликты, ожидающие решения пользователя (настройка `conflict=ask`).
//! Спорный файл проход не трогает ни с одной стороны; строка здесь хранит сведения для показа и выбор пользователя
//! (`cloud` | `local` | `both`), который применится при следующем проходе. Строки живут, пока конфликт остаётся.
use crate::{drive::Item, scan::Local};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashSet;

fn e(x: rusqlite::Error) -> String {
    x.to_string()
}

pub const CHOICES: [&str; 3] = ["cloud", "local", "both"];

/// Записывает (или обновляет сведения, сохраняя выбор) спорный файл. true: конфликт новый.
pub fn upsert(conn: &Connection, link_id: i64, path: &str, kind: &str, now: i64, local: Option<&Local>, cloud: Option<&Item>) -> Result<bool, String> {
    let had: i64 = conn
        .query_row("SELECT count(*) FROM pending_conflicts WHERE link_id=?1 AND path=?2", params![link_id, path], |r| r.get(0))
        .map_err(e)?;
    conn.execute(
        "INSERT INTO pending_conflicts(link_id,path,kind,detected_at,local_size,local_mtime_ns,cloud_size,cloud_modified_ms)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(link_id,path) DO UPDATE SET kind=?3, local_size=?5, local_mtime_ns=?6, cloud_size=?7, cloud_modified_ms=?8",
        params![link_id, path, kind, now, local.map(|l| l.size), local.map(|l| l.mtime_ns), cloud.and_then(|c| c.size), cloud.map(|c| c.modified_ms)],
    )
    .map_err(e)?;
    Ok(had == 0)
}

/// Выбор пользователя по файлу, если он уже сделан.
pub fn choice(conn: &Connection, link_id: i64, path: &str) -> Option<String> {
    conn.query_row("SELECT choice FROM pending_conflicts WHERE link_id=?1 AND path=?2", params![link_id, path], |r| r.get::<_, Option<String>>(0))
        .ok()
        .flatten()
}

/// Запоминает выбор. false: такого ожидающего конфликта нет.
pub fn set_choice(conn: &Connection, link_id: i64, path: &str, choice: &str) -> Result<bool, String> {
    if !CHOICES.contains(&choice) {
        return Err("choice: cloud, local or both".into());
    }
    Ok(conn.execute("UPDATE pending_conflicts SET choice=?3 WHERE link_id=?1 AND path=?2", params![link_id, path, choice]).map_err(e)? > 0)
}

pub fn clear(conn: &Connection, link_id: i64, path: &str) -> Result<(), String> {
    conn.execute("DELETE FROM pending_conflicts WHERE link_id=?1 AND path=?2", params![link_id, path]).map_err(e)?;
    Ok(())
}

/// Убирает строки связи, которых нет среди `keep` (конфликт ушёл: файл правили вручную, удалили, совпал по содержимому).
pub fn retain_only(conn: &Connection, link_id: i64, keep: &HashSet<String>) -> Result<(), String> {
    let mut st = conn.prepare("SELECT path FROM pending_conflicts WHERE link_id=?1").map_err(e)?;
    let all: Vec<String> = st.query_map([link_id], |r| r.get(0)).map_err(e)?.collect::<Result<_, _>>().map_err(e)?;
    for p in all.into_iter().filter(|p| !keep.contains(p)) {
        clear(conn, link_id, &p)?;
    }
    Ok(())
}

pub fn count(conn: &Connection) -> i64 {
    conn.query_row("SELECT count(*) FROM pending_conflicts", [], |r| r.get(0)).unwrap_or(0)
}

/// Все ожидающие конфликты: с именем связи ("/" для файлов корня), самые старые первыми.
pub fn list(conn: &Connection) -> Result<Vec<Value>, String> {
    let mut st = conn
        .prepare(
            "SELECT l.drive_path, p.path, p.kind, p.detected_at, p.local_size, p.local_mtime_ns, p.cloud_size, p.cloud_modified_ms, p.choice
             FROM pending_conflicts p JOIN links l ON l.id=p.link_id ORDER BY p.detected_at, p.path",
        )
        .map_err(e)?;
    let rows = st
        .query_map([], |r| {
            let (dp, path): (String, String) = (r.get(0)?, r.get(1)?);
            let full = if dp == "/" { path.clone() } else { format!("{dp}/{path}") };
            Ok(json!({
                "link": dp, "path": path, "drive_path": full, "kind": r.get::<_, String>(2)?, "detected_at": r.get::<_, i64>(3)?,
                "local_size": r.get::<_, Option<i64>>(4)?, "local_mtime": r.get::<_, Option<i64>>(5)?.map(|n| n / 1_000_000_000),
                "cloud_size": r.get::<_, Option<i64>>(6)?, "cloud_modified": r.get::<_, Option<i64>>(7)?.map(|m| m / 1000),
                "choice": r.get::<_, Option<String>>(8)?,
            }))
        })
        .map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

/// Находит (id связи, путь внутри связи) по полному пути Drive файла: обычные связи и «файлы корня».
pub fn locate(conn: &Connection, drive_path: &str) -> Result<(i64, String), String> {
    let dp = drive_path.trim_matches('/');
    let mut st = conn.prepare("SELECT l.id, l.drive_path, p.path FROM pending_conflicts p JOIN links l ON l.id=p.link_id").map_err(e)?;
    let rows: Vec<(i64, String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(e)?.collect::<Result<_, _>>().map_err(e)?;
    rows.into_iter()
        .find(|(_, l, p)| if l == "/" { p == dp } else { format!("{l}/{p}") == dp })
        .map(|(id, _, p)| (id, p))
        .ok_or_else(|| format!("no conflict is waiting for `{dp}`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_lifecycle() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        c.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(1,'a','/r',0)", []).unwrap();
        c.execute("INSERT INTO links(id,drive_path,local_dir,added_at) VALUES(1,'A','/a',0),(2,'/','/r',0)", []).unwrap();
        let l = Local { mtime_ns: 5_000_000_000, size: 10, dir: false, ino: 1 };
        assert!(upsert(&c, 1, "x/f.txt", "LocalEditCloudEdit", 100, Some(&l), None).unwrap(), "новый");
        assert!(!upsert(&c, 1, "x/f.txt", "LocalEditCloudEdit", 200, Some(&l), None).unwrap(), "повтор не новый");
        assert!(upsert(&c, 2, "root.docx", "LocalEditCloudEdit", 100, None, None).unwrap());
        assert_eq!(count(&c), 2);
        assert_eq!(choice(&c, 1, "x/f.txt"), None);
        assert!(set_choice(&c, 1, "x/f.txt", "local").unwrap());
        assert!(set_choice(&c, 1, "x/f.txt", "nope").is_err());
        assert!(!set_choice(&c, 1, "missing", "cloud").unwrap());
        assert_eq!(choice(&c, 1, "x/f.txt").as_deref(), Some("local"));
        upsert(&c, 1, "x/f.txt", "LocalEditCloudEdit", 300, Some(&l), None).unwrap();
        assert_eq!(choice(&c, 1, "x/f.txt").as_deref(), Some("local"), "обновление сведений не стирает выбор");
        let rows = list(&c).unwrap();
        let f = rows.iter().find(|r| r["drive_path"] == "A/x/f.txt").unwrap();
        assert_eq!((f["local_mtime"].as_i64(), f["choice"].as_str()), (Some(5), Some("local")));
        assert!(rows.iter().any(|r| r["drive_path"] == "root.docx"), "файлы корня без имени связи");
        assert_eq!(locate(&c, "A/x/f.txt").unwrap(), (1, "x/f.txt".into()));
        assert_eq!(locate(&c, "/root.docx").unwrap(), (2, "root.docx".into()));
        assert!(locate(&c, "A/none").is_err());
        retain_only(&c, 1, &HashSet::new()).unwrap();
        assert_eq!(count(&c), 1, "ушедший конфликт убран, чужая связь осталась");
        clear(&c, 2, "root.docx").unwrap();
        assert_eq!(count(&c), 0);
    }
}
