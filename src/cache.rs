//! Кеш листинга Диска: полный листинг один раз, дальше только changes.list.
//! Токен изменений лежит в accounts.page_token и сдвигается в одной транзакции с записью кеша.
//! ponytail: при ошибке токена (протух) нужен ручной CULUMBUS_FULL=1; автоматического отката на полный листинг нет.
use crate::drive::{self, Change, Item};
use rusqlite::{params, Connection};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS drive_cache(id TEXT PRIMARY KEY, name TEXT NOT NULL,
  mime TEXT NOT NULL, parent TEXT, modified_ms INTEGER NOT NULL, version INTEGER, md5 TEXT, size INTEGER);";

fn e(x: rusqlite::Error) -> String {
    x.to_string()
}

pub fn ensure(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(SCHEMA).map_err(e)
}

fn put(conn: &Connection, i: &Item) -> Result<(), String> {
    conn.execute(
        "INSERT INTO drive_cache(id,name,mime,parent,modified_ms,version,md5,size) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(id) DO UPDATE SET name=?2,mime=?3,parent=?4,modified_ms=?5,version=?6,md5=?7,size=?8",
        params![i.id, i.name, i.mime, i.parent, i.modified_ms, i.version, i.md5, i.size],
    )
    .map_err(e)?;
    Ok(())
}

/// Внести в кеш элемент, который мы сами только что создали, обновили или переименовали в Drive.
/// Лента изменений Drive доставляет такие правки с задержкой в секунды; без этого следующий проход увидел бы
/// загруженный файл «пропавшим из облака» (и убрал бы его локальную копию), а переименованный на старом месте.
pub fn upsert(conn: &Connection, i: &Item) -> Result<(), String> {
    ensure(conn)?;
    put(conn, i)
}

/// Убрать из кеша элементы, которые мы сами только что убрали в корзину Drive (по той же причине).
pub fn forget(conn: &Connection, ids: &[String]) -> Result<(), String> {
    ensure(conn)?;
    for id in ids {
        conn.execute("DELETE FROM drive_cache WHERE id=?1", [id]).map_err(e)?;
    }
    Ok(())
}

/// Удалённое, не найденное и в корзине убирается из кеша; остальное записывается поверх.
pub fn apply_changes(conn: &Connection, ch: &[Change]) -> Result<(), String> {
    for c in ch {
        match &c.item {
            Some(i) if !c.removed && !i.trashed => put(conn, i)?,
            _ => {
                conn.execute("DELETE FROM drive_cache WHERE id=?1", [&c.id]).map_err(e)?;
            }
        }
    }
    Ok(())
}

fn token_get(conn: &Connection, acc: i64) -> Result<Option<String>, String> {
    conn.query_row("SELECT page_token FROM accounts WHERE id=?1", [acc], |r| r.get::<_, Option<String>>(0))
        .map_err(e)
}

fn token_set(conn: &Connection, acc: i64, t: &str) -> Result<(), String> {
    match conn.execute("UPDATE accounts SET page_token=?2 WHERE id=?1", params![acc, t]).map_err(e)? {
        1 => Ok(()),
        _ => Err(format!("account {acc} not found")),
    }
}

pub fn load(conn: &Connection) -> Result<Vec<Item>, String> {
    let mut st = conn
        .prepare("SELECT id,name,mime,parent,modified_ms,version,md5,size FROM drive_cache")
        .map_err(e)?;
    let rows = st
        .query_map([], |r| {
            Ok(Item {
                id: r.get(0)?,
                name: r.get(1)?,
                mime: r.get(2)?,
                parent: r.get(3)?,
                modified_ms: r.get(4)?,
                version: r.get(5)?,
                md5: r.get(6)?,
                size: r.get(7)?,
                trashed: false,
                head_rev_ms: None,
            })
        })
        .map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

fn full(conn: &mut Connection, access: &str, acc: i64) -> Result<(), String> {
    // токен берём ДО листинга: правки, сделанные во время него, придут в changes и применятся повторно без вреда
    let start = drive::start_token(access)?;
    let (mut all, mut page) = (vec![], None::<String>);
    loop {
        let (v, next) = drive::list_page(access, page.as_deref())?;
        all.extend(v);
        eprintln!("listed {}", all.len());
        match next {
            Some(n) => page = Some(n),
            None => break,
        }
    }
    let tx = conn.transaction().map_err(e)?;
    tx.execute("DELETE FROM drive_cache", []).map_err(e)?;
    for i in &all {
        put(&tx, i)?;
    }
    token_set(&tx, acc, &start)?;
    tx.commit().map_err(e)
}

/// Актуальный листинг Диска и как он получен ("full" или "changes").
pub fn refresh(conn: &mut Connection, access: &str, acc: i64, force_full: bool) -> Result<(Vec<Item>, &'static str), String> {
    ensure(conn)?;
    let cached: i64 = conn.query_row("SELECT count(*) FROM drive_cache", [], |r| r.get(0)).map_err(e)?;
    let tok = if force_full || cached == 0 { None } else { token_get(conn, acc)? };
    let how = match tok {
        None => {
            full(conn, access, acc)?;
            "full"
        }
        Some(mut t) => {
            loop {
                let ch = drive::changes_page(access, &t)?;
                let next = ch.next.clone().or(ch.new_start.clone()).ok_or("changes page without token")?;
                let tx = conn.transaction().map_err(e)?;
                apply_changes(&tx, &ch.changes)?;
                token_set(&tx, acc, &next)?;
                tx.commit().map_err(e)?;
                if ch.next.is_none() {
                    break;
                }
                t = next;
            }
            "changes"
        }
    };
    Ok((load(conn)?, how))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(id: &str, name: &str, trashed: bool) -> Item {
        Item {
            id: id.into(),
            name: name.into(),
            mime: "text/plain".into(),
            parent: Some("root".into()),
            modified_ms: 1,
            md5: None,
            size: Some(3),
            version: Some(2),
            trashed,
            head_rev_ms: None,
        }
    }
    fn up(i: Item) -> Change {
        Change { id: i.id.clone(), removed: false, item: Some(i) }
    }

    #[test]
    fn cache_and_token() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        ensure(&c).unwrap();
        ensure(&c).unwrap(); // повтор безопасен
        c.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(1,'a','/r',0)", []).unwrap();
        assert_eq!(token_get(&c, 1), Ok(None));
        token_set(&c, 1, "5").unwrap();
        assert_eq!(token_get(&c, 1), Ok(Some("5".to_string())));
        assert!(token_set(&c, 2, "x").is_err());

        apply_changes(&c, &[up(it("a", "A", false)), up(it("b", "B", false))]).unwrap();
        assert_eq!(load(&c).unwrap().len(), 2);
        apply_changes(&c, &[up(it("a", "A2", false))]).unwrap(); // правка поверх
        let v = load(&c).unwrap();
        assert_eq!((v.len(), v.iter().find(|i| i.id == "a").unwrap().name.as_str()), (2, "A2"));
        // удалён -> нет; в корзине -> нет; удалить то, чего нет, не ошибка
        apply_changes(&c, &[Change { id: "b".into(), removed: true, item: None }]).unwrap();
        assert_eq!(load(&c).unwrap().len(), 1);
        apply_changes(&c, &[up(it("a", "A2", true)), Change { id: "zzz".into(), removed: true, item: None }]).unwrap();
        assert!(load(&c).unwrap().is_empty());
    }
}
