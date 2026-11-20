//! Журнал событий: что программа сделала с файлами (для `culumbus log` и страницы «Журнал» веб-интерфейса).
//! Пишется после прохода одной транзакцией; хранится последние `KEEP` записей.
use rusqlite::{params, Connection};
use serde_json::{json, Value};

/// Сколько записей хранить.
pub const KEEP: i64 = 5000;

/// Виды событий: download, upload, trash_cloud, trash_local, rename, conflict, adopt, guard, error.
#[derive(Clone, Debug, PartialEq)]
pub struct Ev {
    pub ts: i64,
    pub link: String,
    pub kind: String,
    pub path: String,
    pub detail: String,
    /// "ok" | "warn" | "error"
    pub level: String,
    /// Аккаунт облака (0: не относится к аккаунту).
    pub account: i64,
}

impl Ev {
    pub fn new(ts: i64, link: &str, kind: &str, path: &str, detail: &str, level: &str) -> Ev {
        Ev { ts, link: link.into(), kind: kind.into(), path: path.into(), detail: detail.into(), level: level.into(), account: 1 }
    }

    pub fn for_account(mut self, account: i64) -> Ev {
        self.account = account;
        self
    }

    pub fn to_json(&self, id: i64) -> Value {
        json!({"id": id, "ts": self.ts, "link": self.link, "kind": self.kind, "path": self.path,
               "detail": self.detail, "level": self.level, "account": self.account})
    }
}

fn e(x: rusqlite::Error) -> String {
    x.to_string()
}

/// Записать события одной транзакцией и обрезать журнал до `KEEP` записей.
pub fn add_many(conn: &mut Connection, evs: &[Ev]) -> Result<(), String> {
    if evs.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction().map_err(e)?;
    for v in evs {
        tx.execute(
            "INSERT INTO events(ts,link,kind,path,detail,level,account_id) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![v.ts, v.link, v.kind, v.path, v.detail, v.level, v.account],
        )
        .map_err(e)?;
    }
    tx.execute("DELETE FROM events WHERE id <= (SELECT max(id) FROM events) - ?1", [KEEP]).map_err(e)?;
    tx.commit().map_err(e)
}

/// Свернуть однотипные события одного прохода: больше `max` ok-событий одного вида по одной связи заменяются
/// первыми `max` и одной сводкой. События с проблемами (warn, error) не сворачиваются.
pub fn compact(evs: Vec<Ev>, max: usize) -> Vec<Ev> {
    use std::collections::HashMap;
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    let mut out = Vec::with_capacity(evs.len().min(max * 8));
    let mut extra: Vec<((String, String), usize, i64)> = vec![];
    for v in evs {
        if v.level != "ok" {
            out.push(v);
            continue;
        }
        let k = (v.link.clone(), v.kind.clone());
        let n = seen.entry(k.clone()).or_insert(0);
        *n += 1;
        if *n <= max {
            out.push(v);
        } else if *n == max + 1 {
            extra.push((k, 0, v.ts));
        }
    }
    for (k, _, ts) in extra {
        let n = seen[&k] - max;
        out.push(Ev::new(ts, &k.0, &k.1, "", &format!("and {n} more of the same in this pass"), "ok"));
    }
    out
}

/// Записать проблему (ошибка прохода и т. п.), но не повторять ту же самую чаще, чем раз в 10 минут:
/// при долгом сбое сети журнал не должен зарастать одинаковыми строками.
pub fn log_problem(conn: &mut Connection, account: i64, link: &str, detail: &str) {
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let last: Option<(i64, String)> = conn
        .query_row(
            "SELECT ts,detail FROM events WHERE link=?1 AND account_id=?2 AND kind='error' AND path='' ORDER BY id DESC LIMIT 1",
            params![link, account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    if matches!(&last, Some((t, d)) if d == detail && ts - t < 600) {
        return;
    }
    let _ = add_many(conn, &[Ev::new(ts, link, "error", "", detail, "error").for_account(account)]);
}

/// Отбор событий для показа.
#[derive(Default, Clone)]
pub struct Filter {
    pub link: Option<String>,
    /// Один вид или несколько через запятую: "download,upload".
    pub kind: Option<String>,
    /// Только предупреждения и ошибки.
    pub problems: bool,
    /// Только события старше этого id (для постраничной выдачи).
    pub before_id: Option<i64>,
    /// Только события новее этого id (живое обновление страницы).
    pub after_id: Option<i64>,
    /// Только события не старше этого времени (секунды Unix).
    pub since_ts: Option<i64>,
    /// Только события этого аккаунта.
    pub account: Option<i64>,
}

/// Удалить события (все, либо только указанных видов, либо только предупреждения и ошибки); возвращает число удалённых.
/// Файлы на диске и синхронизация не затрагиваются.
pub fn clear(conn: &Connection, kind: Option<&str>, problems: bool) -> Result<usize, String> {
    conn.execute(
        "DELETE FROM events WHERE (?1 IS NULL OR instr(',' || ?1 || ',', ',' || kind || ',') > 0) AND (?2=0 OR level<>'ok')",
        params![kind, problems as i64],
    )
    .map_err(e)
}

/// Последние события, новые первыми: (id, событие).
pub fn list(conn: &Connection, f: &Filter, limit: usize) -> Result<Vec<(i64, Ev)>, String> {
    let mut st = conn
        .prepare(
            "SELECT id,ts,link,kind,path,detail,level,account_id FROM events
             WHERE (?8 IS NULL OR account_id=?8) AND (?1 IS NULL OR link=?1) AND (?2 IS NULL OR instr(',' || ?2 || ',', ',' || kind || ',') > 0) AND (?3=0 OR level<>'ok')
               AND (?4 IS NULL OR id<?4) AND (?6 IS NULL OR id>?6) AND (?7 IS NULL OR ts>=?7)
             ORDER BY id DESC LIMIT ?5",
        )
        .map_err(e)?;
    let rows = st
        .query_map(params![f.link, f.kind, f.problems as i64, f.before_id, limit as i64, f.after_id, f.since_ts, f.account], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                Ev { ts: r.get(1)?, link: r.get(2)?, kind: r.get(3)?, path: r.get(4)?, detail: r.get(5)?, level: r.get(6)?, account: r.get(7)? },
            ))
        })
        .map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        c
    }

    #[test]
    fn compaction_and_dedup() {
        let mut evs: Vec<Ev> = (0..45).map(|i| Ev::new(i, "A", "download", &format!("f{i}"), "", "ok")).collect();
        evs.push(Ev::new(50, "A", "error", "bad", "boom", "error"));
        evs.push(Ev::new(51, "B", "download", "x", "", "ok"));
        let c = compact(evs, 30);
        assert_eq!(c.iter().filter(|e| e.link == "A" && e.kind == "download").count(), 31, "30 + сводка");
        let summary = c.iter().find(|e| e.path.is_empty() && e.kind == "download").unwrap();
        assert!(summary.detail.starts_with("and 15 more"), "{}", summary.detail);
        assert!(c.iter().any(|e| e.kind == "error"), "проблемы не сворачиваются");
        assert_eq!(c.iter().filter(|e| e.link == "B").count(), 1);

        let mut db = mem();
        log_problem(&mut db, 1, "", "network down");
        log_problem(&mut db, 1, "", "network down");
        log_problem(&mut db, 1, "", "other");
        let n: i64 = db.query_row("SELECT count(*) FROM events", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2, "та же ошибка подряд пишется один раз");
    }

    #[test]
    fn add_list_filter_prune() {
        let mut c = mem();
        let evs = vec![
            Ev::new(100, "A", "download", "x.txt", "5 B", "ok"),
            Ev::new(101, "A", "upload", "y.txt", "", "ok"),
            Ev::new(102, "B", "error", "z.txt", "boom", "error"),
            Ev::new(103, "B", "guard", "", "too many", "warn"),
        ];
        add_many(&mut c, &evs).unwrap();
        add_many(&mut c, &[]).unwrap();
        let all = list(&c, &Filter::default(), 10).unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].1.kind, "guard", "новые первыми");
        assert_eq!(list(&c, &Filter { link: Some("A".into()), ..Default::default() }, 10).unwrap().len(), 2);
        assert_eq!(list(&c, &Filter { kind: Some("upload".into()), ..Default::default() }, 10).unwrap().len(), 1);
        assert_eq!(list(&c, &Filter { kind: Some("download,upload".into()), ..Default::default() }, 10).unwrap().len(), 2, "список видов");
        assert_eq!(list(&c, &Filter { kind: Some("load".into()), ..Default::default() }, 10).unwrap().len(), 0, "не подстрока");
        assert_eq!(list(&c, &Filter { problems: true, ..Default::default() }, 10).unwrap().len(), 2);
        // постранично
        let page1 = list(&c, &Filter::default(), 2).unwrap();
        let page2 = list(&c, &Filter { before_id: Some(page1[1].0), ..Default::default() }, 2).unwrap();
        assert_eq!((page1.len(), page2.len()), (2, 2));
        assert_eq!(page2[1].1.path, "x.txt");
        // живое обновление: только новее
        let top = page1[0].0;
        add_many(&mut c, &[Ev::new(200, "A", "download", "new.txt", "", "ok")]).unwrap();
        let fresh = list(&c, &Filter { after_id: Some(top), ..Default::default() }, 10).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].1.path, "new.txt");
        // свежие: только не старше границы времени
        assert_eq!(list(&c, &Filter { since_ts: Some(102), problems: true, ..Default::default() }, 10).unwrap().len(), 2);
        assert_eq!(list(&c, &Filter { since_ts: Some(103), problems: true, ..Default::default() }, 10).unwrap().len(), 1);
        // очистка: по видам, только проблемы, всё
        assert_eq!(clear(&c, Some("download,upload"), false).unwrap(), 3);
        assert_eq!(clear(&c, None, true).unwrap(), 2, "предупреждения и ошибки");
        assert_eq!(list(&c, &Filter::default(), 10).unwrap().len(), 0);
        // обрезка до KEEP
        let many: Vec<Ev> = (0..(KEEP + 50)).map(|i| Ev::new(i, "A", "download", &format!("f{i}"), "", "ok")).collect();
        add_many(&mut c, &many).unwrap();
        let n: i64 = c.query_row("SELECT count(*) FROM events", [], |r| r.get(0)).unwrap();
        assert_eq!(n, KEEP);
        let newest = list(&c, &Filter::default(), 1).unwrap();
        assert_eq!(newest[0].1.path, format!("f{}", KEEP + 49));
    }
}
