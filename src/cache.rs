//! Кеш листинга Диска: полный листинг один раз, дальше только changes.list.
//! Токен изменений лежит в accounts.page_token и сдвигается в одной транзакции с записью кеша.
//! ponytail: при ошибке токена (протух) нужен ручной CULUMBUS_FULL=1; автоматического отката на полный листинг нет.
use crate::drive::{Change, Item};
use crate::provider::Provider;
use rusqlite::{params, Connection};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS drive_cache(account_id INTEGER NOT NULL DEFAULT 1, id TEXT NOT NULL, name TEXT NOT NULL,
  mime TEXT NOT NULL, parent TEXT, modified_ms INTEGER NOT NULL, version INTEGER, md5 TEXT, size INTEGER, path TEXT, parent_path TEXT,
  PRIMARY KEY(account_id, id));
  CREATE INDEX IF NOT EXISTS drive_cache_path ON drive_cache(account_id, path);";

/// Номер корня для облаков, где родитель задаётся путём: верхний уровень (`/файл`) лежит в «корне».
pub const PATH_ROOT: &str = "root:";

/// Префикс «номера» удалённого элемента, о котором облако сообщило только путь (Dropbox: запись об удалении без id).
pub const BY_PATH: &str = "path:";

/// Путь родителя: `/a/b` -> `/a`, `/a` -> `` (корень).
pub fn parent_of_path(p: &str) -> String {
    p.rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default()
}

fn e(x: rusqlite::Error) -> String {
    x.to_string()
}

pub fn ensure(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(SCHEMA).map_err(e)
}

fn id_by_path(conn: &Connection, acc: i64, path: &str) -> Result<Option<String>, String> {
    conn.query_row("SELECT id FROM drive_cache WHERE account_id=?1 AND path=?2 LIMIT 1", params![acc, path], |r| r.get(0))
        .map(Some)
        .or_else(|x| if x == rusqlite::Error::QueryReturnedNoRows { Ok(None) } else { Err(e(x)) })
}

/// Папка переименована или перенесена: пути всего её содержимого в кеше сдвигаются на новый префикс (номера и родители детей прежние).
fn rebase_descendants(conn: &Connection, acc: i64, old: &str, new: &str) -> Result<(), String> {
    let (op, olen) = (format!("{old}/"), old.chars().count() as i64);
    conn.execute(
        "UPDATE drive_cache SET path=?2 || substr(path, ?3 + 1) WHERE account_id=?1 AND substr(path,1,?3 + 1)=?4",
        params![acc, new, olen, op],
    )
    .map_err(e)?;
    conn.execute(
        "UPDATE drive_cache SET parent_path=?2 || substr(parent_path, ?3 + 1) WHERE account_id=?1 AND (parent_path=?5 OR substr(parent_path,1,?3 + 1)=?4)",
        params![acc, new, olen, op, old],
    )
    .map_err(e)?;
    Ok(())
}

fn put(conn: &Connection, acc: i64, i: &Item) -> Result<(), String> {
    // облако с путями (Dropbox): родитель по пути; родитель, ещё не попавший в кеш, доопределяет `fix_parents`
    let (parent, parent_path) = match &i.path {
        Some(p) => {
            let pp = parent_of_path(p);
            let par = if pp.is_empty() { Some(PATH_ROOT.to_string()) } else { id_by_path(conn, acc, &pp)? };
            (par, Some(pp))
        }
        None => (i.parent.clone(), None),
    };
    if let Some(newp) = &i.path {
        let old: Option<String> = conn
            .query_row("SELECT path FROM drive_cache WHERE account_id=?1 AND id=?2", params![acc, i.id], |r| r.get(0))
            .ok()
            .flatten();
        if let Some(old) = old.filter(|o| i.is_folder() && o != newp) {
            rebase_descendants(conn, acc, &old, newp)?;
        }
    }
    conn.execute(
        "INSERT INTO drive_cache(account_id,id,name,mime,parent,modified_ms,version,md5,size,path,parent_path) VALUES(?9,?1,?2,?3,?4,?5,?6,?7,?8,?10,?11)
         ON CONFLICT(account_id,id) DO UPDATE SET name=?2,mime=?3,parent=?4,modified_ms=?5,version=?6,md5=?7,size=?8,path=?10,parent_path=?11",
        params![i.id, i.name, i.mime, parent, i.modified_ms, i.version, i.hash, i.size, acc, i.path, parent_path],
    )
    .map_err(e)?;
    Ok(())
}

/// Родители элементов, пришедших раньше своей папки: по пути родителя. Уже определённых не трогает.
fn fix_parents(conn: &Connection, acc: i64) -> Result<(), String> {
    conn.execute(
        "UPDATE drive_cache SET parent=(SELECT p.id FROM drive_cache p WHERE p.account_id=drive_cache.account_id AND p.path=drive_cache.parent_path LIMIT 1)
         WHERE account_id=?1 AND parent IS NULL AND parent_path IS NOT NULL AND parent_path<>''",
        [acc],
    )
    .map_err(e)?;
    Ok(())
}

fn delete_by_path(conn: &Connection, acc: i64, path: &str) -> Result<(), String> {
    let pre = format!("{path}/");
    conn.execute(
        "DELETE FROM drive_cache WHERE account_id=?1 AND (path=?2 OR substr(path,1,?3)=?4)",
        params![acc, path, pre.chars().count() as i64, pre],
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
            _ => match c.id.strip_prefix(BY_PATH) {
                Some(path) => delete_by_path(conn, acc, path)?,
                None => {
                    conn.execute("DELETE FROM drive_cache WHERE account_id=?1 AND id=?2", params![acc, &c.id]).map_err(e)?;
                }
            },
        }
    }
    fix_parents(conn, acc)?;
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
        .prepare("SELECT id,name,mime,parent,modified_ms,version,md5,size,path FROM drive_cache WHERE account_id=?1")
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
                path: r.get(8)?,
            })
        })
        .map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

/// Accounts whose full listing is running now -> items received so far (read by the web API for the window).
static LISTING: std::sync::Mutex<Vec<(i64, usize)>> = std::sync::Mutex::new(Vec::new());

fn listing_set(acc: i64, n: Option<usize>) {
    let mut v = LISTING.lock().unwrap_or_else(|x| x.into_inner());
    v.retain(|(a, _)| *a != acc);
    if let Some(n) = n {
        v.push((acc, n));
    }
}

/// Removes the account from `LISTING` on every exit path of `full` (also on errors).
struct ListingGuard(i64);
impl Drop for ListingGuard {
    fn drop(&mut self) {
        listing_set(self.0, None);
    }
}

/// Items received so far while the full listing of `acc` is running; None when none is running.
pub fn listing_progress(acc: i64) -> Option<usize> {
    LISTING.lock().unwrap_or_else(|x| x.into_inner()).iter().find(|(a, _)| *a == acc).map(|(_, n)| *n)
}

/// The Drive list of `acc` was never loaded (empty cache and no change token): the first listing is pending or running.
pub fn never_listed(conn: &Connection, acc: i64) -> bool {
    let n: i64 = conn.query_row("SELECT count(*) FROM drive_cache WHERE account_id=?1", [acc], |r| r.get(0)).unwrap_or(0);
    n == 0 && token_get(conn, acc).ok().flatten().is_none()
}

fn full(conn: &mut Connection, p: &dyn Provider, acc: i64) -> Result<(), String> {
    let _guard = ListingGuard(acc);
    listing_set(acc, Some(0));
    // токен берём ДО листинга: правки, сделанные во время него, придут в changes и применятся повторно без вреда
    let start = p.start_token()?;
    let (mut all, mut page) = (vec![], None::<String>);
    loop {
        let (v, next) = p.list_page(page.as_deref())?;
        all.extend(v);
        eprintln!("listed {}", all.len());
        listing_set(acc, Some(all.len()));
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
    fix_parents(&tx, acc)?;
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
                let ch = match p.changes_page(&t) {
                    Ok(c) => c,
                    // курсор Dropbox сброшен (`path/reset`): листинг с начала
                    Err(x) if x.contains("reset") => {
                        full(conn, p, acc)?;
                        return Ok((load(conn, acc)?, "full"));
                    }
                    Err(x) => return Err(x),
                };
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
            path: None,
        }
    }
    fn up(i: Item) -> Change {
        Change { id: i.id.clone(), removed: false, item: Some(i) }
    }

    #[test]
    fn never_listed_and_progress() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        ensure(&c).unwrap();
        c.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(1,'a','/r',0)", []).unwrap();
        assert!(never_listed(&c, 1), "fresh account: nothing listed yet");
        assert_eq!(listing_progress(901), None);
        listing_set(901, Some(7));
        assert_eq!(listing_progress(901), Some(7));
        {
            let _g = ListingGuard(901);
        }
        assert_eq!(listing_progress(901), None, "the guard clears the progress");
        token_set(&c, 1, "5").unwrap();
        assert!(!never_listed(&c, 1), "a change token means the list was loaded once");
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

    fn pit(id: &str, name: &str, path: &str, folder: bool) -> Item {
        Item {
            id: id.into(),
            name: name.into(),
            mime: if folder { crate::drive::FOLDER.into() } else { "application/octet-stream".into() },
            parent: None,
            modified_ms: 1,
            hash: None,
            size: if folder { None } else { Some(3) },
            version: None,
            trashed: false,
            head_rev_ms: None,
            path: Some(path.into()),
        }
    }

    fn parents(c: &Connection) -> std::collections::BTreeMap<String, Option<String>> {
        load(c, 7).unwrap().into_iter().map(|i| (i.id, i.parent)).collect()
    }

    #[test]
    fn path_based_parents_renames_and_deletes() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        ensure(&c).unwrap();
        c.execute("INSERT INTO accounts(id,provider,email,root_dir,added_at) VALUES(7,'dropbox','d','/r',0)", []).unwrap();
        // ребёнок пришёл раньше папки: родитель доопределяется после пачки
        apply_changes(&c, 7, &[up(pit("id:f1", "x.txt", "/a/x.txt", false)), up(pit("id:a", "A", "/a", true)), up(pit("id:t", "top.txt", "/top.txt", false))]).unwrap();
        let p = parents(&c);
        assert_eq!(p["id:f1"].as_deref(), Some("id:a"));
        assert_eq!(p["id:a"].as_deref(), Some(PATH_ROOT), "верхний уровень в корне");
        assert_eq!(p["id:t"].as_deref(), Some(PATH_ROOT));
        // вложенная папка и файл в ней
        apply_changes(&c, 7, &[up(pit("id:s", "sub", "/a/sub", true)), up(pit("id:f2", "y.txt", "/a/sub/y.txt", false))]).unwrap();
        assert_eq!(parents(&c)["id:f2"].as_deref(), Some("id:s"));
        // папка переименована: у детей номера и родители прежние, пути сдвинулись, новый файл находит родителя по новому пути
        apply_changes(&c, 7, &[up(pit("id:a", "B", "/b", true))]).unwrap();
        apply_changes(&c, 7, &[up(pit("id:f3", "z.txt", "/b/sub/z.txt", false))]).unwrap();
        let p = parents(&c);
        assert_eq!((p["id:f1"].as_deref(), p["id:s"].as_deref(), p["id:f2"].as_deref()), (Some("id:a"), Some("id:a"), Some("id:s")));
        assert_eq!(p["id:f3"].as_deref(), Some("id:s"), "родитель найден по новому пути подпапки");
        let paths: std::collections::BTreeMap<String, Option<String>> = load(&c, 7).unwrap().into_iter().map(|i| (i.id, i.path)).collect();
        assert_eq!(paths["id:f2"].as_deref(), Some("/b/sub/y.txt"));
        assert_eq!(paths["id:s"].as_deref(), Some("/b/sub"));
        // «a» не задет префиксом: папка /bb не трогается переименованием /b
        apply_changes(&c, 7, &[up(pit("id:bb", "bb", "/bb", true)), up(pit("id:bbf", "q", "/bb/q", false))]).unwrap();
        apply_changes(&c, 7, &[up(pit("id:a", "C", "/c", true))]).unwrap();
        let paths: std::collections::BTreeMap<String, Option<String>> = load(&c, 7).unwrap().into_iter().map(|i| (i.id, i.path)).collect();
        assert_eq!((paths["id:bbf"].as_deref(), paths["id:f1"].as_deref()), (Some("/bb/q"), Some("/c/x.txt")));
        // удаление по пути (запись об удалении без номера): поддерево уходит, соседи остаются
        apply_changes(&c, 7, &[Change { id: format!("{BY_PATH}/c/sub"), removed: true, item: None }]).unwrap();
        let ids: Vec<String> = load(&c, 7).unwrap().into_iter().map(|i| i.id).collect();
        assert!(!ids.contains(&"id:s".to_string()) && !ids.contains(&"id:f2".to_string()) && !ids.contains(&"id:f3".to_string()));
        assert!(ids.contains(&"id:f1".to_string()) && ids.contains(&"id:bbf".to_string()));
        // другой аккаунт тех же путей не видит
        assert!(load(&c, 8).unwrap().is_empty());
    }
}
