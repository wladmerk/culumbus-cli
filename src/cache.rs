//! Кеш листинга Диска: полный листинг один раз, дальше только changes.list.
//! Токен изменений лежит в accounts.page_token и сдвигается в одной транзакции с записью кеша.
//! ponytail: при ошибке токена (протух) нужен ручной CULUMBUS_FULL=1; автоматического отката на полный листинг нет.
use crate::drive::{Change, Item};
use crate::provider::Provider;
use rusqlite::{params, Connection};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS drive_cache(account_id INTEGER NOT NULL DEFAULT 1, id TEXT NOT NULL, name TEXT NOT NULL,
  mime TEXT NOT NULL, parent TEXT, modified_ms INTEGER NOT NULL, version INTEGER, md5 TEXT, size INTEGER, PRIMARY KEY(account_id, id));";

fn e(x: rusqlite::Error) -> String {
    x.to_string()
}

pub fn ensure(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(SCHEMA).map_err(e)
}

fn put(conn: &Connection, acc: i64, i: &Item) -> Result<(), String> {
    conn.execute(
        "INSERT INTO drive_cache(account_id,id,name,mime,parent,modified_ms,version,md5,size) VALUES(?9,?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(account_id,id) DO UPDATE SET name=?2,mime=?3,parent=?4,modified_ms=?5,version=?6,md5=?7,size=?8",
        params![i.id, i.name, i.mime, i.parent, i.modified_ms, i.version, i.hash, i.size, acc],
    )
    .map_err(e)?;
    Ok(())
}

/// Внести в кеш элемент, который мы сами только что создали, обновили или переименовали в Drive.
/// Лента изменений Drive доставляет такие правки с задержкой в секунды; без этого следующий проход увидел бы
/// загруженный файл «пропавшим из облака» (и убрал бы его локальную копию), а переименованный на старом месте.
pub fn upsert(conn: &Connection, acc: i64, i: &Item) -> Result<(), String> {
    ensure(conn)?;
    put(conn, acc, i)
}

/// Убрать из кеша элементы, которые мы сами только что убрали в корзину Drive (по той же причине).
pub fn forget(conn: &Connection, acc: i64, ids: &[String]) -> Result<(), String> {
    ensure(conn)?;
    for id in ids {
        conn.execute("DELETE FROM drive_cache WHERE account_id=?1 AND id=?2", params![acc, id]).map_err(e)?;
    }
    Ok(())
}

/// Удалённое, не найденное и в корзине убирается из кеша; остальное записывается поверх.
pub fn apply_changes(conn: &Connection, acc: i64, ch: &[Change]) -> Result<(), String> {
    for c in ch {
        match &c.item {
            Some(i) if !c.removed && !i.trashed => put(conn, acc, i)?,
            _ => {
                conn.execute("DELETE FROM drive_cache WHERE account_id=?1 AND id=?2", params![acc, &c.id]).map_err(e)?;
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

pub fn load(conn: &Connection, acc: i64) -> Result<Vec<Item>, String> {
    let mut st = conn
        .prepare("SELECT id,name,mime,parent,modified_ms,version,md5,size FROM drive_cache WHERE account_id=?1")
        .map_err(e)?;
    let rows = st
        .query_map([acc], |r| {
            Ok(Item {
                id: r.get(0)?,
                name: r.get(1)?,
                mime: r.get(2)?,
                parent: r.get(3)?,
                modified_ms: r.get(4)?,
                version: r.get(5)?,
                hash: r.get(6)?,
                size: r.get(7)?,
                trashed: false,
                head_rev_ms: None,
            })
        })
        .map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

fn full(conn: &mut Connection, p: &dyn Provider, acc: i64) -> Result<(), String> {
    // токен берём ДО листинга: правки, сделанные во время него, придут в changes и применятся повторно без вреда
    let start = p.start_token()?;
    let (mut all, mut page) = (vec![], None::<String>);
    loop {
        let (v, next) = p.list_page(page.as_deref())?;
        all.extend(v);
        eprintln!("listed {}", all.len());
        match next {
            Some(n) => page = Some(n),
            None => break,
        }
    }
    let tx = conn.transaction().map_err(e)?;
    tx.execute("DELETE FROM drive_cache WHERE account_id=?1", [acc]).map_err(e)?;
    for i in &all {
        put(&tx, acc, i)?;
    }
    token_set(&tx, acc, &start)?;
    tx.commit().map_err(e)
}

/// Актуальный листинг Диска и как он получен ("full" или "changes").
pub fn refresh(conn: &mut Connection, p: &dyn Provider, acc: i64, force_full: bool) -> Result<(Vec<Item>, &'static str), String> {
    ensure(conn)?;
    let cached: i64 = conn.query_row("SELECT count(*) FROM drive_cache WHERE account_id=?1", [acc], |r| r.get(0)).map_err(e)?;
    let tok = if force_full || cached == 0 { None } else { token_get(conn, acc)? };
    let how = match tok {
        None => {
            full(conn, p, acc)?;
            "full"
        }
        Some(mut t) => {
            loop {
                let ch = p.changes_page(&t)?;
                let next = ch.next.clone().or(ch.new_start.clone()).ok_or("changes page without token")?;
                let tx = conn.transaction().map_err(e)?;
                apply_changes(&tx, acc, &ch.changes)?;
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
    Ok((load(conn, acc)?, how))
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
            hash: None,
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

        apply_changes(&c, 1, &[up(it("a", "A", false)), up(it("b", "B", false))]).unwrap();
        assert_eq!(load(&c, 1).unwrap().len(), 2);
        apply_changes(&c, 1, &[up(it("a", "A2", false))]).unwrap(); // правка поверх
        let v = load(&c, 1).unwrap();
        assert_eq!((v.len(), v.iter().find(|i| i.id == "a").unwrap().name.as_str()), (2, "A2"));
        // удалён -> нет; в корзине -> нет; удалить то, чего нет, не ошибка
        apply_changes(&c, 1, &[Change { id: "b".into(), removed: true, item: None }]).unwrap();
        assert_eq!(load(&c, 1).unwrap().len(), 1);
        apply_changes(&c, 1, &[up(it("a", "A2", true)), Change { id: "zzz".into(), removed: true, item: None }]).unwrap();
        assert!(load(&c, 1).unwrap().is_empty());
        // второй аккаунт: свой кеш, полная перезапись одного не трогает другой
        c.execute("INSERT INTO accounts(id,provider,email,root_dir,added_at) VALUES(2,'dropbox','d','/r',0)", []).unwrap();
        apply_changes(&c, 1, &[up(it("a", "mine", false))]).unwrap();
        apply_changes(&c, 2, &[up(it("a", "theirs", false)), up(it("z", "Z", false))]).unwrap();
        assert_eq!((load(&c, 1).unwrap().len(), load(&c, 2).unwrap().len()), (1, 2));
        assert_eq!(load(&c, 1).unwrap()[0].name, "mine", "одинаковый id у разных аккаунтов не смешивается");
        forget(&c, 2, &["a".to_string()]).unwrap();
        assert_eq!((load(&c, 1).unwrap().len(), load(&c, 2).unwrap().len()), (1, 1));
    }
}
