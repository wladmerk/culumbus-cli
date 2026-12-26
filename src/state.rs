//! Снимки «последнее синхронизированное» в SQLite и план относительно них (путь = ключ).
//! ponytail: идентификатор облака - cl_id; rename/move как отдельное событие не распознаём (виден как Trash+Upload/Download).
use crate::{
    db::{self, Cl},
    drive::{self, Item},
    engine::{decide, Action},
    scan::Local,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeSet, HashMap};

pub struct Base {
    pub node: i64,
    pub cl_id: String,
    pub fs: (i64, i64),
    pub cl: Cl,
    /// inode на момент синхронизации (старые записи без него: None).
    pub ino: Option<u64>,
    pub dir: bool,
}

fn e(x: rusqlite::Error) -> String {
    x.to_string()
}

/// Подпись локального элемента: для папок (0,0), mtime папки меняется от чужих файлов.
pub fn fs_sig(l: &Local) -> (i64, i64) {
    if l.dir {
        (0, 0)
    } else {
        (l.mtime_ns, l.size)
    }
}

pub fn cl_of(i: &Item) -> Cl {
    Cl { gdoc: i.is_gdoc(), modified_ms: i.modified_ms, hash: i.hash.clone(), rev_ms: i.head_rev_ms }
}

/// Версия схемы: 1 = первая; 2 = fs_items.ino и cl_items.rev_ms (переименования и ревизии документов);
/// 3 = таблица links и nodes.link_id (несколько связей); 4 = таблица exclusions (исключённые подпапки);
/// 5 = таблица ignore_rules (игнор-правила); 6 = таблица events (журнал событий);
/// 7 = таблица pending_conflicts (конфликты, ожидающие решения);
/// 8 = связи «отмеченные файлы» (`links.pick`, `picks`);
/// 9 = несколько аккаунтов и облаков: `accounts.provider/label`, `links.account_id`, `events.account_id`, `drive_cache.account_id`.
/// 10 = пути в кеше листинга (`drive_cache.path`, `parent_path`): родитель по пути для Dropbox.
/// 11 = Dropbox убран из программы: аккаунты Dropbox, их связи, кеш, события и настройки удаляются (файлы не трогаются).
const SCHEMA_VERSION: i64 = 11;

/// Creates the directory that will hold the database file (a fresh install has no `~/.config/culumbus` yet).
fn ensure_parent(path: &std::path::Path) -> Result<(), String> {
    match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => std::fs::create_dir_all(d).map_err(|x| format!("{}: {x}", d.display())),
        _ => Ok(()),
    }
}

pub fn open_db(path: &str) -> Result<Connection, String> {
    ensure_parent(std::path::Path::new(path))?;
    let c = Connection::open(path).map_err(e)?;
    let _: String = c.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)).map_err(e)?;
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(e)?;
    if v > 0 && v < SCHEMA_VERSION {
        backup_before_migration(&c, path)?;
    }
    if v == 0 {
        c.execute_batch(db::SCHEMA).map_err(e)?;
    } else {
        c.execute_batch("PRAGMA foreign_keys=ON;").map_err(e)?;
        if v == 1 {
            c.execute_batch("ALTER TABLE fs_items ADD COLUMN ino INTEGER; ALTER TABLE cl_items ADD COLUMN rev_ms INTEGER;")
                .map_err(e)?;
        }
        if v < 3 {
            c.execute_batch(
                "CREATE TABLE links(id INTEGER PRIMARY KEY, drive_path TEXT NOT NULL UNIQUE, local_dir TEXT NOT NULL UNIQUE,
                   added_at INTEGER NOT NULL);
                 ALTER TABLE nodes ADD COLUMN link_id INTEGER REFERENCES links(id) ON DELETE CASCADE;",
            )
            .map_err(e)?;
        }
        if v < 4 {
            c.execute_batch(
                "CREATE TABLE exclusions(link_id INTEGER NOT NULL REFERENCES links(id) ON DELETE CASCADE,
                   path TEXT NOT NULL, PRIMARY KEY(link_id, path));",
            )
            .map_err(e)?;
        }
        if v < 5 {
            c.execute_batch("CREATE TABLE ignore_rules(pattern TEXT PRIMARY KEY, added_at INTEGER NOT NULL);").map_err(e)?;
        }
        if v < 6 {
            c.execute_batch(
                "CREATE TABLE events(id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, link TEXT NOT NULL,
                   kind TEXT NOT NULL, path TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '', level TEXT NOT NULL DEFAULT 'ok');
                 CREATE INDEX events_ts ON events(ts);",
            )
            .map_err(e)?;
        }
        if v < 7 {
            c.execute_batch(
                "CREATE TABLE pending_conflicts(link_id INTEGER NOT NULL REFERENCES links(id) ON DELETE CASCADE, path TEXT NOT NULL,
                   kind TEXT NOT NULL, detected_at INTEGER NOT NULL, local_size INTEGER, local_mtime_ns INTEGER, cloud_size INTEGER,
                   cloud_modified_ms INTEGER, choice TEXT, PRIMARY KEY(link_id, path));",
            )
            .map_err(e)?;
        }
        if v < 8 {
            // связь «отмеченные файлы папки» (pick=1): синхронизирует только перечисленные в picks файлы прямо в папке
            c.execute_batch(
                "ALTER TABLE links ADD COLUMN pick INTEGER NOT NULL DEFAULT 0;
                 CREATE TABLE picks(link_id INTEGER NOT NULL REFERENCES links(id) ON DELETE CASCADE,
                   path TEXT NOT NULL, PRIMARY KEY(link_id, path));",
            )
            .map_err(e)?;
        }
        if v < 9 {
            migrate_v9(&c)?;
        }
        if v < 10 {
            // кеш листинга создаётся при первом обращении; существующему добавляем колонки путей
            let has: bool = c
                .query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name='drive_cache'", [], |r| r.get::<_, i64>(0))
                .map_err(e)?
                > 0;
            if has {
                c.execute_batch(
                    "ALTER TABLE drive_cache ADD COLUMN path TEXT; ALTER TABLE drive_cache ADD COLUMN parent_path TEXT;
                     CREATE INDEX IF NOT EXISTS drive_cache_path ON drive_cache(account_id, path);",
                )
                .map_err(e)?;
            }
        }
        if v < 11 {
            migrate_v11(&c)?;
        }
    }
    if v < SCHEMA_VERSION {
        c.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION};")).map_err(e)?;
    }
    Ok(c)
}

/// Копия базы перед миграцией схемы: `state.db.bak-before-schemaN` рядом с базой (последовательная, `VACUUM INTO`, поэтому
/// цела и при включённом WAL). Уже есть копия с этим именем: ничего не делаем (самая первая копия самая ценная).
fn backup_before_migration(c: &Connection, path: &str) -> Result<(), String> {
    let bak = format!("{path}.bak-before-schema{SCHEMA_VERSION}");
    if std::path::Path::new(&bak).exists() {
        return Ok(());
    }
    c.execute("VACUUM INTO ?1", [&bak]).map_err(|x| format!("cannot back up the database before the migration to {bak}: {x}"))?;
    Ok(())
}

/// v9: несколько аккаунтов. Таблицы `accounts` и `links` пересоздаются (в SQLite нельзя убрать `UNIQUE` на `email` и `drive_path`),
/// существующие строки получают провайдера `google` и аккаунт связи (единственный прежний). Всё в одной транзакции.
/// Значения по умолчанию оставлены, чтобы более старая версия программы, открыв такую базу, не ломалась на вставках.
fn migrate_v9(c: &Connection) -> Result<(), String> {
    let has_cache: bool = c
        .query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name='drive_cache'", [], |r| r.get::<_, i64>(0))
        .map_err(e)?
        > 0;
    let acc: i64 = c.query_row("SELECT coalesce(min(id),1) FROM accounts", [], |r| r.get(0)).map_err(e)?;
    c.execute_batch("PRAGMA foreign_keys=OFF;").map_err(e)?;
    let sql = format!(
        "BEGIN;
         CREATE TABLE accounts_new(id INTEGER PRIMARY KEY, provider TEXT NOT NULL DEFAULT 'google', email TEXT NOT NULL,
           label TEXT NOT NULL DEFAULT '', root_dir TEXT NOT NULL,
           doc_mode TEXT NOT NULL DEFAULT 'office' CHECK(doc_mode IN ('office','opendocument','none')),
           page_token TEXT, state TEXT NOT NULL DEFAULT 'ok', added_at INTEGER NOT NULL, UNIQUE(provider, email));
         INSERT INTO accounts_new(id,provider,email,label,root_dir,doc_mode,page_token,state,added_at)
           SELECT id,'google',email,email,root_dir,doc_mode,page_token,state,added_at FROM accounts;
         DROP TABLE accounts;
         ALTER TABLE accounts_new RENAME TO accounts;
         CREATE TABLE links_new(id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL DEFAULT 1 REFERENCES accounts(id) ON DELETE CASCADE,
           drive_path TEXT NOT NULL, local_dir TEXT NOT NULL UNIQUE, added_at INTEGER NOT NULL, pick INTEGER NOT NULL DEFAULT 0,
           UNIQUE(account_id, drive_path));
         INSERT INTO links_new(id,account_id,drive_path,local_dir,added_at,pick)
           SELECT id,{acc},drive_path,local_dir,added_at,pick FROM links;
         DROP TABLE links;
         ALTER TABLE links_new RENAME TO links;
         ALTER TABLE events ADD COLUMN account_id INTEGER NOT NULL DEFAULT 1;
         INSERT OR IGNORE INTO settings(key,value) SELECT 'drive_root.{acc}', value FROM settings WHERE key='drive_root';
         {cache}
         COMMIT;",
        cache = if has_cache {
            format!(
                "CREATE TABLE drive_cache_new(account_id INTEGER NOT NULL DEFAULT 1, id TEXT NOT NULL, name TEXT NOT NULL,
                   mime TEXT NOT NULL, parent TEXT, modified_ms INTEGER NOT NULL, version INTEGER, md5 TEXT, size INTEGER,
                   PRIMARY KEY(account_id, id));
                 INSERT INTO drive_cache_new(account_id,id,name,mime,parent,modified_ms,version,md5,size)
                   SELECT {acc},id,name,mime,parent,modified_ms,version,md5,size FROM drive_cache;
                 DROP TABLE drive_cache;
                 ALTER TABLE drive_cache_new RENAME TO drive_cache;"
            )
        } else {
            String::new()
        }
    );
    let r = c.execute_batch(&sql);
    if r.is_err() {
        let _ = c.execute_batch("ROLLBACK;");
    }
    c.execute_batch("PRAGMA foreign_keys=ON;").map_err(e)?;
    r.map_err(|x| format!("database migration to schema 9 failed (the database is unchanged, a copy is next to it): {x}"))?;
    let bad: i64 = c.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).map_err(e)?;
    if bad > 0 {
        return Err(format!("database migration to schema 9 left {bad} broken references"));
    }
    Ok(())
}

/// v11: Dropbox убран. Удаляются аккаунты Dropbox вместе со связями, узлами, кешем листинга, событиями и настройками
/// (`root.<id>`, `drive_root.<id>`, `dropbox-key`). Ни локальные файлы, ни файлы в облаке не затрагиваются.
/// Внешние ключи на время выключены (у `nodes.parent_id` стоит RESTRICT, каскад упёрся бы в порядок «родитель раньше детей»),
/// поэтому всё удаляется явно, а целостность проверяется в конце.
fn migrate_v11(c: &Connection) -> Result<(), String> {
    let has_cache: bool = c
        .query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name='drive_cache'", [], |r| r.get::<_, i64>(0))
        .map_err(e)?
        > 0;
    let ids: Vec<i64> = c
        .prepare("SELECT id FROM accounts WHERE provider='dropbox'")
        .map_err(e)?
        .query_map([], |r| r.get(0))
        .map_err(e)?
        .collect::<Result<_, _>>()
        .map_err(e)?;
    c.execute_batch("PRAGMA foreign_keys=OFF; BEGIN;").map_err(e)?;
    let r = (|| -> Result<(), rusqlite::Error> {
        for id in &ids {
            let by_node = "node_id IN (SELECT id FROM nodes WHERE account_id=?1)";
            let by_link = "link_id IN (SELECT id FROM links WHERE account_id=?1)";
            c.execute(&format!("DELETE FROM fs_items WHERE {by_node}"), [id])?;
            c.execute(&format!("DELETE FROM cl_items WHERE {by_node}"), [id])?;
            c.execute("DELETE FROM nodes WHERE account_id=?1", [id])?;
            for t in ["picks", "exclusions", "pending_conflicts"] {
                c.execute(&format!("DELETE FROM {t} WHERE {by_link}"), [id])?;
            }
            c.execute("DELETE FROM links WHERE account_id=?1", [id])?;
            if has_cache {
                c.execute("DELETE FROM drive_cache WHERE account_id=?1", [id])?;
            }
            c.execute("DELETE FROM events WHERE account_id=?1", [id])?;
            c.execute("DELETE FROM settings WHERE key IN (?1, ?2, ?3)", [format!("root.{id}"), format!("drive_root.{id}"), format!("paused.{id}")])?;
            c.execute("DELETE FROM accounts WHERE id=?1", [id])?;
        }
        c.execute("DELETE FROM settings WHERE key='dropbox-key'", [])?;
        Ok(())
    })();
    let done = match r {
        Ok(()) => c.execute_batch("COMMIT;"),
        Err(x) => {
            let _ = c.execute_batch("ROLLBACK;");
            Err(x)
        }
    };
    c.execute_batch("PRAGMA foreign_keys=ON;").map_err(e)?;
    done.map_err(|x| format!("database migration to schema 11 failed (the database is unchanged, a copy is next to it): {x}"))?;
    let bad: i64 = c.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).map_err(e)?;
    if bad > 0 {
        return Err(format!("database migration to schema 11 left {bad} broken references"));
    }
    Ok(())
}

/// Записывает «синхронизировано» для строк (путь, облако, диск). Родители раньше детей.
pub fn record(conn: &mut Connection, acc: i64, rows: &[(String, &Item, &Local)]) -> Result<(), String> {
    record_in(conn, acc, None, rows)
}

/// То же для связи `link` (None: узлы вне связей, как у старых примеров).
pub fn record_in(
    conn: &mut Connection,
    acc: i64,
    link: Option<i64>,
    rows: &[(String, &Item, &Local)],
) -> Result<(), String> {
    let tx = conn.transaction().map_err(e)?;
    let mut ids: HashMap<String, i64> = HashMap::new();
    for (rel, it, l) in rows {
        let parent = rel.rsplit_once('/').and_then(|(p, _)| ids.get(p).copied());
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let existing: Option<i64> = tx
            .query_row("SELECT node_id FROM cl_items WHERE cl_id=?1", params![it.id], |r| r.get(0))
            .optional()
            .map_err(e)?;
        let node = match existing {
            Some(n) => {
                tx.execute("UPDATE nodes SET parent_id=?1 WHERE id=?2", params![parent, n]).map_err(e)?;
                n
            }
            None => {
                tx.execute(
                    "INSERT INTO nodes(account_id,parent_id,sync,link_id) VALUES(?1,?2,1,?3)",
                    params![acc, parent, link],
                )
                .map_err(e)?;
                tx.last_insert_rowid()
            }
        };
        let (m, s) = fs_sig(l);
        tx.execute(
            "INSERT INTO fs_items(node_id,name,kind,mtime_ns,size,md5,ino) VALUES(?1,?2,?3,?4,?5,NULL,?6)
             ON CONFLICT(node_id) DO UPDATE SET name=?2,kind=?3,mtime_ns=?4,size=?5,ino=?6",
            params![node, name, if l.dir { "dir" } else { "file" }, m, s, l.ino as i64],
        )
        .map_err(e)?;
        let ck = if it.is_folder() {
            "folder"
        } else if it.is_gdoc() {
            "gdoc"
        } else if it.mime == drive::SHORTCUT {
            "shortcut"
        } else {
            "file"
        };
        tx.execute(
            "INSERT INTO cl_items(node_id,cl_id,name,kind,mime,modified_ms,version,md5,size,rev_ms)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(node_id) DO UPDATE SET cl_id=?2,name=?3,kind=?4,mime=?5,modified_ms=?6,version=?7,md5=?8,size=?9,rev_ms=?10",
            params![node, it.id, it.name, ck, it.mime, it.modified_ms, it.version, it.hash, it.size, it.head_rev_ms],
        )
        .map_err(e)?;
        ids.insert(rel.clone(), node);
    }
    tx.commit().map_err(e)
}

pub fn load_base(conn: &Connection) -> Result<HashMap<String, Base>, String> {
    load_base_in(conn, None)
}

/// База одной связи (None: все узлы).
pub fn load_base_in(conn: &Connection, link: Option<i64>) -> Result<HashMap<String, Base>, String> {
    let mut st = conn
        .prepare(
            "SELECT n.id,n.parent_id,f.name,f.mtime_ns,f.size,c.cl_id,c.kind,c.modified_ms,c.md5,f.ino,f.kind,c.rev_ms
             FROM nodes n JOIN fs_items f ON f.node_id=n.id JOIN cl_items c ON c.node_id=n.id
             WHERE (?1 IS NULL OR n.link_id=?1)",
        )
        .map_err(e)?;
    type Row = (i64, Option<i64>, String, i64, i64, String, String, i64, Option<String>, Option<i64>, String, Option<i64>);
    let rows: Vec<Row> = st
        .query_map([link], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
            ))
        })
        .map_err(e)?
        .collect::<Result<_, _>>()
        .map_err(e)?;
    let up: HashMap<i64, (Option<i64>, &str)> = rows.iter().map(|r| (r.0, (r.1, r.2.as_str()))).collect();
    let mut out = HashMap::new();
    for r in &rows {
        let (mut parts, mut cur, mut depth) = (vec![r.2.as_str()], r.1, 0);
        while let Some(p) = cur {
            let Some((pp, n)) = up.get(&p) else { break };
            parts.push(n);
            cur = *pp;
            depth += 1;
            if depth > 4096 {
                return Err("parent loop in db".into());
            }
        }
        parts.reverse();
        out.insert(
            parts.join("/"),
            Base {
                node: r.0,
                cl_id: r.5.clone(),
                fs: (r.3, r.4),
                cl: Cl { gdoc: r.6 == "gdoc", modified_ms: r.7, hash: r.8.clone(), rev_ms: r.11 },
                ino: r.9.map(|i| i as u64),
                dir: r.10 == "dir",
            },
        );
    }
    Ok(out)
}

/// План по всем путям: база x диск x облако. Только решение, ничего не применяет.
pub fn plan(
    base: &HashMap<String, Base>,
    cloud: &HashMap<String, &Item>,
    local: &HashMap<String, Local>,
) -> Vec<(String, Action)> {
    let keys: BTreeSet<&String> = base.keys().chain(cloud.keys()).chain(local.keys()).collect();
    keys.into_iter()
        .map(|p| {
            let (b, c, l) = (base.get(p), cloud.get(p), local.get(p));
            if b.is_none() && l.map_or(false, |l| l.dir) && c.map_or(false, |c| c.is_folder()) {
                return (p.clone(), Action::Nothing);
            }
            let cl = c.map(|i| cl_of(i));
            let ls = db::local_side(b.map(|b| b.fs), l.map(fs_sig));
            let cs = db::cloud_side(b.map(|b| &b.cl), cl.as_ref());
            (p.clone(), decide(b.is_some(), true, ls, cs))
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MoveSide {
    /// Переименовано/перемещено на диске: повторить в облаке.
    Local,
    /// Переименовано/перемещено в облаке: повторить на диске.
    Cloud,
}

/// Переименование или перемещение одного узла (пути относительно папки связи). Содержимое тут не копируется.
#[derive(Clone, Debug, PartialEq)]
pub struct Move {
    pub side: MoveSide,
    pub from: String,
    pub to: String,
    pub node: i64,
}

fn depth(p: &str) -> usize {
    p.matches('/').count()
}

/// `p` лежит внутри папки `dir` (не равен ей).
fn under(p: &str, dir: &str) -> bool {
    p.len() > dir.len() && p.starts_with(dir) && p.as_bytes()[dir.len()] == b'/'
}

/// Переносит ключ `from` и всё под ним на `to`.
pub fn rekey<T>(map: &mut HashMap<String, T>, from: &str, to: &str) {
    let keys: Vec<String> = map.keys().filter(|k| k.as_str() == from || under(k, from)).cloned().collect();
    let moved: Vec<(String, T)> =
        keys.iter().filter_map(|k| map.remove(k).map(|v| (format!("{to}{}", &k[from.len()..]), v))).collect();
    map.extend(moved);
}

/// Находит переименования и перемещения. Узел опознаётся не по пути: в облаке по `cl_id`, на диске по inode.
/// Осторожно: облачное переносим на диск, только если файл на диске на месте и не менялся; локальное в облако,
/// только если файл в облаке остался на старом месте. Всё сомнительное (оба переехали, inode неоднозначен, mtime не тот)
/// не возвращается, план увидит это как удаление и создание.
/// Дети перенесённой папки отдельно не возвращаются: они едут вместе с ней.
pub fn detect_moves(
    base: &HashMap<String, Base>,
    cloud: &HashMap<String, &Item>,
    local: &HashMap<String, Local>,
) -> Vec<Move> {
    let by_id: HashMap<&str, &str> = cloud.iter().map(|(p, i)| (i.id.as_str(), p.as_str())).collect();
    let mut fresh: HashMap<u64, Vec<&str>> = HashMap::new();
    for (p, l) in local {
        if !base.contains_key(p) {
            fresh.entry(l.ino).or_default().push(p.as_str());
        }
    }
    let mut out: Vec<Move> = vec![];
    for (p, b) in base {
        match by_id.get(b.cl_id.as_str()).copied() {
            Some(q) if q != p.as_str() => {
                let free = !base.contains_key(q) && !local.contains_key(q);
                let intact = local.get(p).map_or(false, |l| l.dir == b.dir && (b.dir || state_sig(l) == b.fs));
                if free && intact {
                    out.push(Move { side: MoveSide::Cloud, from: p.clone(), to: q.into(), node: b.node });
                }
            }
            Some(_) if !local.contains_key(p) => {
                let Some(ino) = b.ino else { continue };
                let cands: Vec<&str> = fresh
                    .get(&ino)
                    .map(|v| v.as_slice())
                    .unwrap_or(&[])
                    .iter()
                    .copied()
                    .filter(|q| {
                        let l = &local[*q];
                        l.dir == b.dir && (b.dir || state_sig(l) == b.fs) && !cloud.contains_key(*q)
                    })
                    .collect();
                if let [q] = cands[..] {
                    // номера inode переиспользуются: для папки требуем, чтобы дети остались теми же
                    let kids_ok = !b.dir || {
                        let kids: Vec<(&String, &Base)> = base.iter().filter(|(k, _)| under(k, p)).collect();
                        kids.is_empty()
                            || kids.iter().any(|(k, kb)| {
                                kb.ino.is_some()
                                    && local.get(&format!("{q}{}", &k[p.len()..])).map(|l| l.ino as u64) == kb.ino
                            })
                    };
                    if kids_ok {
                        out.push(Move { side: MoveSide::Local, from: p.clone(), to: q.into(), node: b.node });
                    }
                }
            }
            _ => {}
        }
    }
    let all = out.clone();
    out.retain(|m| {
        !all.iter().any(|a| {
            a.side == m.side && under(&m.from, &a.from) && m.to == format!("{}{}", a.to, &m.from[a.from.len()..])
        })
    });
    out.sort_by(|a, b| (depth(&a.from), &a.from).cmp(&(depth(&b.from), &b.from)));
    out
}

fn state_sig(l: &Local) -> (i64, i64) {
    (l.mtime_ns, l.size)
}

/// Забыть в базе связи всё, что лежит по пути `rel` (сам путь и всё под ним). Файлы на диске и в облаке не трогаются.
/// Возвращает число забытых узлов.
pub fn forget_under(conn: &mut Connection, link: i64, rel: &str) -> Result<usize, String> {
    let base = load_base_in(conn, Some(link))?;
    let ids: Vec<i64> =
        base.iter().filter(|(k, _)| k.as_str() == rel || under(k, rel)).map(|(_, b)| b.node).collect();
    let tx = conn.transaction().map_err(e)?;
    tx.execute_batch("PRAGMA defer_foreign_keys=ON;").map_err(e)?;
    for id in &ids {
        tx.execute("DELETE FROM nodes WHERE id=?1", [id]).map_err(e)?;
    }
    tx.commit().map_err(e)?;
    Ok(ids.len())
}

/// Forgets the whole base of a link (every node), leaving files on disk and in the cloud alone. Returns the number of nodes.
pub fn forget_link(conn: &mut Connection, link: i64) -> Result<usize, String> {
    let base = load_base_in(conn, Some(link))?;
    let tx = conn.transaction().map_err(e)?;
    tx.execute_batch("PRAGMA defer_foreign_keys=ON;").map_err(e)?;
    let mut n = 0;
    for b in base.values() {
        n += tx.execute("DELETE FROM nodes WHERE id=?1", [b.node]).map_err(e)?;
    }
    tx.commit().map_err(e)?;
    Ok(n)
}

/// Записи, сделанные до схемы 2, без inode: заполняем для тех, что на диске совпадают с базой.
pub fn backfill_inodes(
    conn: &Connection,
    base: &mut HashMap<String, Base>,
    local: &HashMap<String, Local>,
) -> Result<usize, String> {
    let mut n = 0;
    for (p, b) in base.iter_mut() {
        if b.ino.is_some() {
            continue;
        }
        if let Some(l) = local.get(p) {
            if l.dir == b.dir && (b.dir || state_sig(l) == b.fs) {
                conn.execute("UPDATE fs_items SET ino=?1 WHERE node_id=?2 AND ino IS NULL", params![l.ino as i64, b.node])
                    .map_err(e)?;
                b.ino = Some(l.ino);
                n += 1;
            }
        }
    }
    Ok(n)
}

/// Записывает перенос в базу: родитель, имена и inode. Подписи (mtime, size, время и md5 облака) не трогаем,
/// чтобы правка, сделанная одновременно с переименованием, осталась видна плану.
pub fn apply_move(
    conn: &Connection,
    node: i64,
    parent: Option<i64>,
    fs_name: &str,
    cl_name: &str,
    ino: Option<u64>,
    cl_sig: Option<&Item>,
) -> Result<(), String> {
    conn.execute("UPDATE nodes SET parent_id=?1 WHERE id=?2", params![parent, node]).map_err(e)?;
    conn.execute(
        "UPDATE fs_items SET name=?1, ino=COALESCE(?2, ino) WHERE node_id=?3",
        params![fs_name, ino.map(|i| i as i64), node],
    )
    .map_err(e)?;
    conn.execute("UPDATE cl_items SET name=?1 WHERE node_id=?2", params![cl_name, node]).map_err(e)?;
    // `cl_sig`: облачное время и ревизия после нашего же переименования (Drive сдвигает modifiedTime документа сам).
    // Передавать только когда содержимое до переименования было синхронизировано.
    if let Some(it) = cl_sig {
        conn.execute(
            "UPDATE cl_items SET modified_ms=?1, version=?2, rev_ms=COALESCE(?3, rev_ms) WHERE node_id=?4",
            params![it.modified_ms, it.version, it.head_rev_ms, node],
        )
        .map_err(e)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_db_creates_missing_parent_dirs() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!("culumbus-opendb-{}-{}-{}", std::process::id(), n, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let db = base.join("a/b/state.db");
        assert!(!base.exists());
        let r = open_db(&db.to_string_lossy());
        assert!(r.is_ok(), "open_db failed: {:?}", r.err());
        assert!(db.is_file());
        drop(r);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn it(id: &str, name: &str, mime: &str, md5: Option<&str>, version: Option<i64>) -> Item {
        Item {
            id: id.into(),
            name: name.into(),
            mime: mime.into(),
            parent: None,
            modified_ms: version.unwrap_or(0) * 10_000,
            hash: md5.map(String::from),
            size: None,
            version,
            trashed: false,
            head_rev_ms: None,
            path: None,
        }
    }

    fn acts(base: &HashMap<String, Base>, cloud: &[(&str, &Item)], local: &[(&str, &Local)]) -> Vec<(String, Action)> {
        let c = cloud.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        let l = local.iter().map(|(k, v)| (k.to_string(), (*v).clone())).collect();
        plan(base, &c, &l).into_iter().filter(|(_, a)| *a != Action::Nothing).collect()
    }


    fn bs(node: i64, cl_id: &str, fs: (i64, i64), ino: Option<u64>, dir: bool) -> Base {
        Base {
            node,
            cl_id: cl_id.into(),
            fs,
            cl: Cl { gdoc: false, modified_ms: 0, hash: None, rev_ms: None },
            ino,
            dir,
        }
    }
    fn cloud_it(id: &str) -> Item {
        it(id, "n", "text/plain", None, None)
    }
    fn lo(mtime_ns: i64, size: i64, dir: bool, ino: u64) -> Local {
        Local { mtime_ns, size, dir, ino }
    }

    #[test]
    fn moves() {
        let base: HashMap<String, Base> = [
            ("d".to_string(), bs(1, "D", (0, 0), Some(10), true)),
            ("d/a.txt".to_string(), bs(2, "A", (5, 3), Some(11), false)),
            ("b.txt".to_string(), bs(3, "B", (6, 4), Some(12), false)),
        ]
        .into();
        let (ca, cb, cd) = (cloud_it("A"), cloud_it("B"), cloud_it("D"));
        let cloud_same: HashMap<String, &Item> =
            [("d".to_string(), &cd), ("d/a.txt".to_string(), &ca), ("b.txt".to_string(), &cb)].into();
        let local_same: HashMap<String, Local> = [
            ("d".to_string(), lo(1, 1, true, 10)),
            ("d/a.txt".to_string(), lo(5, 3, false, 11)),
            ("b.txt".to_string(), lo(6, 4, false, 12)),
        ]
        .into();
        assert!(detect_moves(&base, &cloud_same, &local_same).is_empty());

        // облако: b.txt переименован в c.txt, на диске не менялся
        let cloud_ren: HashMap<String, &Item> =
            [("d".to_string(), &cd), ("d/a.txt".to_string(), &ca), ("c.txt".to_string(), &cb)].into();
        let m = detect_moves(&base, &cloud_ren, &local_same);
        assert_eq!(m, [Move { side: MoveSide::Cloud, from: "b.txt".into(), to: "c.txt".into(), node: 3 }]);
        // на диске файл тем временем правили: не двигаем, пусть решает план
        let mut edited = local_same.clone();
        edited.insert("b.txt".into(), lo(99, 4, false, 12));
        assert!(detect_moves(&base, &cloud_ren, &edited).is_empty());

        // диск: b.txt -> e.txt (тот же inode, mtime, size); в облаке на месте
        let mut renamed = local_same.clone();
        let l = renamed.remove("b.txt").unwrap();
        renamed.insert("e.txt".into(), l);
        let m = detect_moves(&base, &cloud_same, &renamed);
        assert_eq!(m, [Move { side: MoveSide::Local, from: "b.txt".into(), to: "e.txt".into(), node: 3 }]);
        // inode переиспользован новым файлом с другим mtime: это не переименование
        let mut reused = local_same.clone();
        reused.remove("b.txt");
        reused.insert("e.txt".into(), lo(777, 4, false, 12));
        assert!(detect_moves(&base, &cloud_same, &reused).is_empty());
        // два кандидата с одним inode (жёсткие ссылки): неоднозначно
        let mut two = renamed.clone();
        two.insert("f.txt".into(), lo(6, 4, false, 12));
        assert!(detect_moves(&base, &cloud_same, &two).is_empty());
        // файл переехал и на диске, и в облаке: не трогаем
        assert!(detect_moves(&base, &cloud_ren, &renamed).is_empty());

        // переименована папка на диске: возвращается только она, дети едут с ней
        let mut dren: HashMap<String, Local> = HashMap::new();
        dren.insert("x".into(), lo(1, 1, true, 10));
        dren.insert("x/a.txt".into(), lo(5, 3, false, 11));
        dren.insert("b.txt".into(), lo(6, 4, false, 12));
        let m = detect_moves(&base, &cloud_same, &dren);
        assert_eq!(m, [Move { side: MoveSide::Local, from: "d".into(), to: "x".into(), node: 1 }]);
        // папка в облаке
        let cloud_d: HashMap<String, &Item> =
            [("y".to_string(), &cd), ("y/a.txt".to_string(), &ca), ("b.txt".to_string(), &cb)].into();
        let m = detect_moves(&base, &cloud_d, &local_same);
        assert_eq!(m, [Move { side: MoveSide::Cloud, from: "d".into(), to: "y".into(), node: 1 }]);
    }

    #[test]
    fn forget_under_subtree() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(db::SCHEMA).unwrap();
        c.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(1,'a','/r',0)", []).unwrap();
        c.execute("INSERT INTO links(id,drive_path,local_dir,added_at) VALUES(1,'L','/l',0)", []).unwrap();
        let (d, f, g) = (
            it("d", "dir", drive::FOLDER, None, None),
            it("f", "a.txt", "text/plain", Some("m"), None),
            it("g", "keep.txt", "text/plain", Some("n"), None),
        );
        let (ld, lf) = (lo(5, 0, true, 1), lo(10, 3, false, 2));
        record_in(&mut c, 1, Some(1), &[("dir".into(), &d, &ld), ("dir/a.txt".into(), &f, &lf), ("keep.txt".into(), &g, &lf)]).unwrap();
        assert_eq!(forget_under(&mut c, 1, "dir").unwrap(), 2);
        let left = load_base_in(&c, Some(1)).unwrap();
        assert_eq!(left.keys().collect::<Vec<_>>(), ["keep.txt"]);
        // чужая связь и несуществующий путь не затрагиваются
        assert_eq!(forget_under(&mut c, 2, "keep.txt").unwrap(), 0);
        assert_eq!(forget_under(&mut c, 1, "nope").unwrap(), 0);
    }

    #[test]
    fn rekey_subtree() {
        let mut m: HashMap<String, i32> =
            [("d".to_string(), 1), ("d/a".to_string(), 2), ("d2".to_string(), 3), ("d/x/y".to_string(), 4)].into();
        rekey(&mut m, "d", "z/d");
        let mut k: Vec<_> = m.keys().cloned().collect();
        k.sort();
        assert_eq!(k, ["d2", "z/d", "z/d/a", "z/d/x/y"]);
        assert_eq!(m["z/d/x/y"], 4);
    }

    #[test]
    fn apply_move_keeps_signatures() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(db::SCHEMA).unwrap();
        c.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(1,'a','/r',0)", []).unwrap();
        let d = it("d", "dir", drive::FOLDER, None, None);
        let f = it("f", "a.txt", "text/plain", Some("m1"), None);
        let (ld, lf) = (lo(5, 0, true, 1), lo(10, 3, false, 2));
        record(&mut c, 1, &[("dir".into(), &d, &ld), ("a.txt".into(), &f, &lf)]).unwrap();
        let base = load_base(&c).unwrap();
        // a.txt переехал в dir и стал b.txt
        apply_move(&c, base["a.txt"].node, Some(base["dir"].node), "b.txt", "b.txt", Some(2), None).unwrap();
        let after = load_base(&c).unwrap();
        assert!(!after.contains_key("a.txt"));
        assert_eq!(after["dir/b.txt"].fs, (10, 3));
        assert_eq!(after["dir/b.txt"].cl_id, "f");
        assert_eq!(after["dir/b.txt"].ino, Some(2));
    }

    #[test]
    fn plan_with_base() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(db::SCHEMA).unwrap();
        c.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(1,'a','/r',0)", []).unwrap();
        let gd = "application/vnd.google-apps.document";
        let d = it("d", "dir", drive::FOLDER, None, None);
        let f = it("f", "a.txt", "text/plain", Some("m1"), None);
        let g = it("g", "Doc", gd, None, Some(1));
        let ld = Local { mtime_ns: 5, size: 4096, dir: true, ino: 1 };
        let lf = Local { mtime_ns: 10, size: 3, dir: false, ino: 2 };
        let lg = Local { mtime_ns: 20, size: 100, dir: false, ino: 3 };
        let rows = vec![("dir".to_string(), &d, &ld), ("dir/a.txt".to_string(), &f, &lf), ("Doc.docx".to_string(), &g, &lg)];
        record(&mut c, 1, &rows).unwrap();
        record(&mut c, 1, &rows).unwrap(); // повтор не дублирует
        let base = load_base(&c).unwrap();
        assert_eq!(base.len(), 3);
        assert_eq!(base["dir/a.txt"].fs, (10, 3));
        let cl = [("dir", &d), ("dir/a.txt", &f), ("Doc.docx", &g)];
        let lo = [("dir", &ld), ("dir/a.txt", &lf), ("Doc.docx", &lg)];
        assert!(acts(&base, &cl, &lo).is_empty());
        // правка файла на диске
        let lf2 = Local { mtime_ns: 11, ..lf.clone() };
        let lo2 = [("dir", &ld), ("dir/a.txt", &lf2), ("Doc.docx", &lg)];
        assert_eq!(acts(&base, &cl, &lo2), [("dir/a.txt".to_string(), Action::Upload)]);
        // новая версия документа в облаке
        let g2 = it("g", "Doc", gd, None, Some(2));
        let cl2 = [("dir", &d), ("dir/a.txt", &f), ("Doc.docx", &g2)];
        assert_eq!(acts(&base, &cl2, &lo), [("Doc.docx".to_string(), Action::Download)]);
        // файл удалён на диске -> корзина облака; новый файл на диске -> Upload
        let lnew = Local { mtime_ns: 1, size: 1, dir: false, ino: 9 };
        let lo3 = [("dir", &ld), ("Doc.docx", &lg), ("new.txt", &lnew)];
        assert_eq!(
            acts(&base, &cl, &lo3),
            [("dir/a.txt".to_string(), Action::TrashCloud), ("new.txt".to_string(), Action::Upload)]
        );
    }

    /// Схема версии 8 (до нескольких аккаунтов): то, что лежит у пользователей.
    const V8: &str = "
        CREATE TABLE accounts(id INTEGER PRIMARY KEY, email TEXT NOT NULL UNIQUE, root_dir TEXT NOT NULL,
          doc_mode TEXT NOT NULL DEFAULT 'office' CHECK(doc_mode IN ('office','opendocument','none')),
          page_token TEXT, state TEXT NOT NULL DEFAULT 'ok', added_at INTEGER NOT NULL);
        CREATE TABLE links(id INTEGER PRIMARY KEY, drive_path TEXT NOT NULL UNIQUE, local_dir TEXT NOT NULL UNIQUE,
          added_at INTEGER NOT NULL, pick INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE picks(link_id INTEGER NOT NULL REFERENCES links(id) ON DELETE CASCADE, path TEXT NOT NULL, PRIMARY KEY(link_id, path));
        CREATE TABLE exclusions(link_id INTEGER NOT NULL REFERENCES links(id) ON DELETE CASCADE, path TEXT NOT NULL, PRIMARY KEY(link_id, path));
        CREATE TABLE ignore_rules(pattern TEXT PRIMARY KEY, added_at INTEGER NOT NULL);
        CREATE TABLE events(id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, link TEXT NOT NULL,
          kind TEXT NOT NULL, path TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '', level TEXT NOT NULL DEFAULT 'ok');
        CREATE TABLE pending_conflicts(link_id INTEGER NOT NULL REFERENCES links(id) ON DELETE CASCADE, path TEXT NOT NULL,
          kind TEXT NOT NULL, detected_at INTEGER NOT NULL, local_size INTEGER, local_mtime_ns INTEGER, cloud_size INTEGER,
          cloud_modified_ms INTEGER, choice TEXT, PRIMARY KEY(link_id, path));
        CREATE TABLE nodes(id INTEGER PRIMARY KEY AUTOINCREMENT, account_id INTEGER NOT NULL REFERENCES accounts ON DELETE CASCADE,
          parent_id INTEGER REFERENCES nodes(id) ON DELETE RESTRICT, sync INTEGER NOT NULL DEFAULT 0,
          link_id INTEGER REFERENCES links(id) ON DELETE CASCADE);
        CREATE TABLE fs_items(node_id INTEGER PRIMARY KEY REFERENCES nodes ON DELETE CASCADE, name TEXT NOT NULL,
          kind TEXT NOT NULL, mtime_ns INTEGER NOT NULL, size INTEGER NOT NULL, md5 TEXT, ino INTEGER);
        CREATE TABLE cl_items(node_id INTEGER PRIMARY KEY REFERENCES nodes ON DELETE CASCADE, cl_id TEXT NOT NULL UNIQUE,
          name TEXT NOT NULL, kind TEXT NOT NULL, mime TEXT NOT NULL, modified_ms INTEGER NOT NULL, version INTEGER, md5 TEXT,
          size INTEGER, rev_ms INTEGER);
        CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE drive_cache(id TEXT PRIMARY KEY, name TEXT NOT NULL, mime TEXT NOT NULL, parent TEXT,
          modified_ms INTEGER NOT NULL, version INTEGER, md5 TEXT, size INTEGER);
        PRAGMA user_version=8;";

    #[test]
    fn migration_to_schema_9_keeps_data_and_leaves_a_backup() {
        let d = std::env::temp_dir().join(format!("culumbus-mig9-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("state.db").to_string_lossy().to_string();
        {
            let c = Connection::open(&p).unwrap();
            c.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
            c.execute_batch(V8).unwrap();
            c.execute_batch(
                "INSERT INTO accounts(id,email,root_dir,page_token,added_at) VALUES(1,'me@x.com','','tok7',5);
                 INSERT INTO links(id,drive_path,local_dir,added_at,pick) VALUES(1,'Docs','/d',1,0),(2,'/','/r',1,0),(3,'Arch',  '/a',1,1);
                 INSERT INTO picks(link_id,path) VALUES(3,'f.pdf');
                 INSERT INTO exclusions(link_id,path) VALUES(1,'Docs/old');
                 INSERT INTO events(ts,link,kind,path) VALUES(1,'Docs','upload','a.txt');
                 INSERT INTO nodes(account_id,link_id) VALUES(1,1);
                 INSERT INTO settings(key,value) VALUES('drive_root','ROOT1'),('conflict','ask');
                 INSERT INTO drive_cache(id,name,mime,modified_ms) VALUES('a','A','text/plain',1),('b','B','text/plain',2);",
            )
            .unwrap();
        }
        let c = open_db(&p).unwrap();
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        // копия до миграции: прежняя схема и данные
        let bak = Connection::open(format!("{p}.bak-before-schema{SCHEMA_VERSION}")).unwrap();
        assert_eq!(bak.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 8);
        assert_eq!(bak.query_row("SELECT count(*) FROM links", [], |r| r.get::<_, i64>(0)).unwrap(), 3);
        // данные на месте, связи принадлежат единственному аккаунту, провайдер google
        let a: (String, String, String, Option<String>) = c.query_row("SELECT provider,email,label,page_token FROM accounts WHERE id=1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!(a, ("google".into(), "me@x.com".into(), "me@x.com".into(), Some("tok7".into())));
        let ls: Vec<(i64, i64, String, i64)> = c.prepare("SELECT id,account_id,drive_path,pick FROM links ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(|x| x.unwrap()).collect();
        assert_eq!(ls, vec![(1, 1, "Docs".into(), 0), (2, 1, "/".into(), 0), (3, 1, "Arch".into(), 1)]);
        let cnt = |q: &str| c.query_row(q, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!((cnt("SELECT count(*) FROM picks"), cnt("SELECT count(*) FROM exclusions"), cnt("SELECT count(*) FROM events WHERE account_id=1"), cnt("SELECT count(*) FROM nodes")), (1, 1, 1, 1));
        assert_eq!(cnt("SELECT count(*) FROM drive_cache WHERE account_id=1"), 2);
        assert_eq!(cnt("SELECT count(*) FROM drive_cache WHERE path IS NULL AND parent_path IS NULL"), 2, "колонки путей добавлены (v10)");
        assert_eq!(c.query_row("SELECT value FROM settings WHERE key='drive_root.1'", [], |r| r.get::<_, String>(0)).unwrap(), "ROOT1");
        assert_eq!(cnt("SELECT count(*) FROM pragma_foreign_key_check"), 0);
        // теперь один путь Drive может быть у двух аккаунтов, а одна почта у двух облаков
        c.execute("INSERT INTO accounts(id,provider,email,label,root_dir,added_at) VALUES(2,'dropbox','me@x.com','me@x.com','',0)", []).unwrap();
        c.execute("INSERT INTO links(account_id,drive_path,local_dir,added_at) VALUES(2,'Docs','/d2',1)", []).unwrap();
        assert!(c.execute("INSERT INTO links(account_id,drive_path,local_dir,added_at) VALUES(2,'Docs','/d3',1)", []).is_err(), "в пределах аккаунта путь уникален");
        // повторное открытие ничего не меняет и копию не перезаписывает
        drop(c);
        let c2 = open_db(&p).unwrap();
        assert_eq!(c2.query_row("SELECT count(*) FROM links", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn migration_to_schema_11_removes_dropbox_and_keeps_google() {
        let d = std::env::temp_dir().join(format!("culumbus-mig11-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("state.db").to_string_lossy().to_string();
        {
            let c = open_db(&p).unwrap();
            c.execute_batch(
                "INSERT INTO accounts(id,provider,email,label,root_dir,added_at) VALUES(1,'google','g@x.com','g@x.com','',0),(2,'dropbox','d@x.com','d@x.com','',0);
                 INSERT INTO links(id,account_id,drive_path,local_dir,added_at) VALUES(1,1,'Docs','/g/Docs',1),(2,2,'Test','/d/Test',1);
                 INSERT INTO exclusions(link_id,path) VALUES(2,'Test/old');
                 INSERT INTO nodes(id,account_id,link_id,parent_id) VALUES(1,1,1,NULL),(2,2,2,NULL),(3,2,2,2),(4,2,2,3);
                 INSERT INTO fs_items(node_id,name,kind,mtime_ns,size) VALUES(3,'x','dir',1,0),(4,'y','file',1,1);
                 INSERT INTO cl_items(node_id,cl_id,name,kind,mime,modified_ms) VALUES(4,'c4','y','file','text/plain',1);
                 INSERT INTO events(ts,link,kind,path,account_id) VALUES(1,'Docs','upload','a',1),(1,'Test','download','b',2);
                 INSERT INTO settings(key,value) VALUES('drive_root.1','G'),('drive_root.2','D'),('root.2','/d'),('dropbox-key','abc123XYZ'),('conflict','ask');
                 PRAGMA user_version=10;",
            )
            .unwrap();
            c.execute_batch(
                "CREATE TABLE drive_cache(account_id INTEGER NOT NULL DEFAULT 1, id TEXT NOT NULL, name TEXT NOT NULL,
                   mime TEXT NOT NULL, parent TEXT, modified_ms INTEGER NOT NULL, version INTEGER, md5 TEXT, size INTEGER, path TEXT, parent_path TEXT,
                   PRIMARY KEY(account_id, id));
                 INSERT INTO drive_cache(account_id,id,name,mime,modified_ms) VALUES(1,'a','A','text/plain',1),(2,'b','B','text/plain',2);",
            )
            .unwrap();
        }
        let c = open_db(&p).unwrap();
        let cnt = |q: &str| c.query_row(q, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(cnt("PRAGMA user_version"), SCHEMA_VERSION);
        assert!(std::path::Path::new(&format!("{p}.bak-before-schema{SCHEMA_VERSION}")).exists(), "копия базы до миграции");
        assert_eq!((cnt("SELECT count(*) FROM accounts"), cnt("SELECT count(*) FROM accounts WHERE provider='google'")), (1, 1));
        assert_eq!((cnt("SELECT count(*) FROM links"), cnt("SELECT count(*) FROM links WHERE account_id=1")), (1, 1));
        assert_eq!((cnt("SELECT count(*) FROM exclusions"), cnt("SELECT count(*) FROM nodes"), cnt("SELECT count(*) FROM events")), (0, 1, 1));
        assert_eq!((cnt("SELECT count(*) FROM fs_items"), cnt("SELECT count(*) FROM cl_items")), (0, 0), "цепочка родитель-потомок удалена целиком");
        assert_eq!(cnt("SELECT count(*) FROM drive_cache WHERE account_id=2"), 0);
        assert_eq!(cnt("SELECT count(*) FROM drive_cache WHERE account_id=1"), 1, "кеш Google цел");
        let keys: Vec<String> = c.prepare("SELECT key FROM settings ORDER BY key").unwrap().query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
        assert_eq!(keys, vec!["conflict", "drive_root.1"]);
        assert_eq!(cnt("SELECT count(*) FROM pragma_foreign_key_check"), 0);
        let _ = std::fs::remove_dir_all(&d);
    }
}
