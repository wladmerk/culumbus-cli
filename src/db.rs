use crate::engine::Side;
use rusqlite::Connection;

pub const SCHEMA: &str = "
PRAGMA foreign_keys=ON;
CREATE TABLE accounts(id INTEGER PRIMARY KEY, provider TEXT NOT NULL DEFAULT 'google', email TEXT NOT NULL,
  label TEXT NOT NULL DEFAULT '', root_dir TEXT NOT NULL,
  doc_mode TEXT NOT NULL DEFAULT 'office' CHECK(doc_mode IN ('office','opendocument','none')),
  page_token TEXT, state TEXT NOT NULL DEFAULT 'ok', added_at INTEGER NOT NULL, UNIQUE(provider, email));
CREATE TABLE links(id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL DEFAULT 1 REFERENCES accounts(id) ON DELETE CASCADE,
  drive_path TEXT NOT NULL, local_dir TEXT NOT NULL UNIQUE, added_at INTEGER NOT NULL, pick INTEGER NOT NULL DEFAULT 0,
  UNIQUE(account_id, drive_path));
CREATE TABLE picks(link_id INTEGER NOT NULL REFERENCES links(id) ON DELETE CASCADE,
  path TEXT NOT NULL, PRIMARY KEY(link_id, path));
CREATE TABLE exclusions(link_id INTEGER NOT NULL REFERENCES links(id) ON DELETE CASCADE,
  path TEXT NOT NULL, PRIMARY KEY(link_id, path));
CREATE TABLE ignore_rules(pattern TEXT PRIMARY KEY, added_at INTEGER NOT NULL);
CREATE TABLE events(id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, link TEXT NOT NULL,
  kind TEXT NOT NULL, path TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '', level TEXT NOT NULL DEFAULT 'ok',
  account_id INTEGER NOT NULL DEFAULT 1);
CREATE INDEX events_ts ON events(ts);
CREATE TABLE pending_conflicts(link_id INTEGER NOT NULL REFERENCES links(id) ON DELETE CASCADE, path TEXT NOT NULL,
  kind TEXT NOT NULL, detected_at INTEGER NOT NULL, local_size INTEGER, local_mtime_ns INTEGER, cloud_size INTEGER,
  cloud_modified_ms INTEGER, choice TEXT, PRIMARY KEY(link_id, path));
CREATE TABLE nodes(id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL REFERENCES accounts ON DELETE CASCADE,
  parent_id INTEGER REFERENCES nodes(id) ON DELETE RESTRICT,
  sync INTEGER NOT NULL DEFAULT 0,
  link_id INTEGER REFERENCES links(id) ON DELETE CASCADE);
CREATE INDEX nodes_parent ON nodes(parent_id);
CREATE TABLE fs_items(node_id INTEGER PRIMARY KEY REFERENCES nodes ON DELETE CASCADE,
  name TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('file','dir')),
  mtime_ns INTEGER NOT NULL, size INTEGER NOT NULL, md5 TEXT, ino INTEGER);
CREATE TABLE cl_items(node_id INTEGER PRIMARY KEY REFERENCES nodes ON DELETE CASCADE,
  cl_id TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('folder','file','gdoc','shortcut','other')),
  mime TEXT NOT NULL, modified_ms INTEGER NOT NULL, version INTEGER, md5 TEXT, size INTEGER, rev_ms INTEGER);
CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

pub fn open(path: &str) -> rusqlite::Result<Connection> {
    let c = Connection::open(path)?;
    c.execute_batch("PRAGMA journal_mode=WAL;")?;
    c.execute_batch(SCHEMA)?;
    Ok(c)
}

/// Снимок диска: (mtime_ns, size). ponytail: без md5; для B добавить md5 при расхождении.
pub fn local_side(base: Option<(i64, i64)>, now: Option<(i64, i64)>) -> Side {
    match (base, now) {
        (_, None) => Side::Missing,
        (Some(b), Some(n)) if b == n => Side::Same,
        _ => Side::Changed,
    }
}

/// Облако: G сравнивается по modifiedTime (version растёт от просмотра в вебе), остальное по хешу провайдера (`Cl.hash`; в таблице колонка `md5`: унаследованное имя). Хеш экспорта G не использовать.
/// `rev_ms`: время головной ревизии G; у `now` заполняется вызывающим только когда modifiedTime разошёлся.
#[derive(Clone, PartialEq, Debug)]
pub struct Cl {
    pub gdoc: bool,
    pub modified_ms: i64,
    pub hash: Option<String>,
    pub rev_ms: Option<i64>,
}

/// Допуск сравнения времён G, мс (у Insync `threshold=1` с). Время файла и головной ревизии расходятся на 17-340 мс.
pub const TIME_TOLERANCE_MS: i64 = 1000;

fn close(a: i64, b: i64) -> bool {
    (a - b).abs() < TIME_TOLERANCE_MS
}

/// G не менялся: время файла в допуске, либо разошлось, но головная ревизия та же, что при синхронизации.
/// Нет данных о ревизии с любой стороны = изменён.
pub fn gdoc_same(b: &Cl, n: &Cl) -> bool {
    if close(b.modified_ms, n.modified_ms) {
        return true;
    }
    matches!((b.rev_ms, n.rev_ms), (Some(x), Some(y)) if close(x, y))
}

pub fn cloud_side(base: Option<&Cl>, now: Option<&Cl>) -> Side {
    match (base, now) {
        (_, None) => Side::Missing,
        (Some(b), Some(n)) => {
            let same = if n.gdoc { gdoc_same(b, n) } else { b.hash == n.hash };
            if same {
                Side::Same
            } else {
                Side::Changed
            }
        }
        (None, Some(_)) => Side::Changed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_and_sides() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        // неверный doc_mode отвергается
        assert!(c
            .execute(
                "INSERT INTO accounts(email,root_dir,doc_mode,added_at) VALUES('a','/r','x',0)",
                []
            )
            .is_err());
        c.execute("INSERT INTO accounts(email,root_dir,added_at) VALUES('a','/r',0)", [])
            .unwrap();
        c.execute("INSERT INTO nodes(account_id) VALUES(1)", []).unwrap();
        c.execute("INSERT INTO nodes(account_id,parent_id) VALUES(1,1)", []).unwrap();
        // родителя с детьми удалить нельзя (RESTRICT)
        assert!(c.execute("DELETE FROM nodes WHERE id=1", []).is_err());

        assert_eq!(local_side(Some((1, 2)), Some((1, 2))), Side::Same);
        assert_eq!(local_side(Some((1, 2)), Some((1, 3))), Side::Changed);
        assert_eq!(local_side(Some((1, 2)), None), Side::Missing);
        let g = |v| Cl { gdoc: true, modified_ms: v, hash: None, rev_ms: None };
        assert_eq!(cloud_side(Some(&g(1)), Some(&g(1))), Side::Same);
        assert_eq!(cloud_side(Some(&g(1)), Some(&g(5000))), Side::Changed);
        assert_eq!(cloud_side(Some(&g(1)), None), Side::Missing);
        // допуск 1 с: расхождение в сотни мс не считается правкой
        assert_eq!(cloud_side(Some(&g(10_000)), Some(&g(10_340))), Side::Same);
        assert_eq!(cloud_side(Some(&g(10_000)), Some(&g(11_000))), Side::Changed);
        // время файла ушло, но головная ревизия та же: правки нет
        let r = |m, rev| Cl { gdoc: true, modified_ms: m, hash: None, rev_ms: rev };
        assert_eq!(cloud_side(Some(&r(10_000, Some(10_050))), Some(&r(18_000, Some(10_050)))), Side::Same);
        // ревизия тоже ушла (настоящая новая ревизия) или данных нет: изменён
        assert_eq!(cloud_side(Some(&r(10_000, Some(10_050))), Some(&r(18_000, Some(18_000)))), Side::Changed);
        assert_eq!(cloud_side(Some(&r(10_000, None)), Some(&r(18_000, Some(18_000)))), Side::Changed);
        assert_eq!(cloud_side(Some(&r(10_000, Some(10_050))), Some(&r(18_000, None))), Side::Changed);
    }
}
