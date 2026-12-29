//! Проход синхронизации: цикл по связям (`cycle`) и проход одной связи (`run_link`).
//! Порядок на связь: листинг облака (общий, из кеша) -> скан диска -> переименования -> план (база x диск x облако)
//! -> защита от массовых удалений -> применение -> запись в базу.
//! ponytail: один процесс на базу (демон держит сокет); аккаунт id 1; конфликты папок не решаются.
use crate::{
    hash::{hash_file, HashKind},
    provider::Provider,
    apply, cache,
    config::{self, Link},
    conflict::{self, Policy, Step},
    db, drive,
    engine::{Action, Kind},
    events::{self, Ev},
    pending, scan, state, tree,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Файл, изменённый на диске позже, чем N нс назад, ещё пишут: загрузку откладываем.
const LOCAL_QUIET_NS: i64 = 2_000_000_000;
/// Защита от массовых удалений: больше этого числа, либо больше 20% базы (при числе больше `GUARD_MIN`).
const GUARD_MAX: usize = 100;
const GUARD_MIN: usize = 5;
/// Сколько действий плана выводить построчно.
const LINES: usize = 50;

/// Общее состояние, которое видят другие потоки (демон отвечает на `status`, пока идёт проход):
/// пауза и прогресс текущего прохода.
#[derive(Default)]
pub struct Live {
    paused: AtomicBool,
    prog: Mutex<Prog>,
    /// Links the mass-deletion guard is stopping right now: (account, link) -> what it said.
    guards: Mutex<std::collections::BTreeMap<(i64, String), GuardInfo>>,
    /// Symlink refusals already written to the journal: (account, link) -> the link row and the `path|kind` keys.
    symlinks: Mutex<std::collections::BTreeMap<(i64, String), SymState>>,
    /// Links whose local and/or Drive folder is gone and wait for the user's answer: (account, link) -> what is missing.
    missing: Mutex<std::collections::BTreeMap<(i64, String), MissInfo>>,
    /// Held for the whole of a `cycle`; the "download again" answer takes it too, so it never changes a link's base mid-pass.
    pass_lock: Mutex<()>,
}

/// One link that waits for an answer because a folder is gone (see `classify_missing`).
#[derive(Clone, Debug, PartialEq)]
pub struct MissInfo {
    /// "both" | "local" | "cloud"
    pub kind: String,
    pub ts: i64,
    /// The link row this question belongs to; a removed or re-created link must not inherit it.
    link_id: i64,
    local_dir: String,
}

/// Which folder of a link is gone: "both", "local" (the disk side) or "cloud"; `None` when both exist.
pub fn classify_missing(local_exists: bool, cloud_exists: bool) -> Option<&'static str> {
    match (local_exists, cloud_exists) {
        (false, false) => Some("both"),
        (false, true) => Some("local"),
        (true, false) => Some("cloud"),
        (true, true) => None,
    }
}

/// Journalled symlink notices of one link (see `Live::symlink_is_new`).
#[derive(Default)]
struct SymState {
    link_id: i64,
    local_dir: String,
    keys: BTreeSet<String>,
}

/// One current stop of the mass-deletion guard.
#[derive(Clone, Debug, PartialEq)]
pub struct GuardInfo {
    pub detail: String,
    /// Number of planned deletions (the leading number of `detail`).
    pub dels: Option<i64>,
    pub ts: i64,
    /// The link row this stop belongs to; a removed or re-created link must not inherit it.
    link_id: i64,
    local_dir: String,
}

#[derive(Default, Clone)]
struct Prog {
    active: bool,
    phase: String,
    link: String,
    done: usize,
    total: usize,
    current: String,
    started: u64,
}

impl Live {
    pub fn new(paused: bool) -> Live {
        Live { paused: AtomicBool::new(paused), prog: Mutex::new(Prog::default()), guards: Default::default(), symlinks: Default::default(), missing: Default::default(), pass_lock: Default::default() }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, v: bool) {
        self.paused.store(v, Ordering::SeqCst);
    }

    /// Records that the guard stops this link. True when the stop is new or its text changed, or the link is another
    /// row / another folder than the one stopped before (the journal gets one `guard` event then; a repeated pass
    /// with the same text adds none). The caller writes the event first and calls `guard_commit` only when that worked.
    pub fn guard_is_new(&self, link: &Link, detail: &str) -> bool {
        let g = self.guards.lock().unwrap_or_else(|e| e.into_inner());
        g.get(&(link.account_id, link.drive_path.clone())).map_or(true, |o| o.detail != detail || o.link_id != link.id || o.local_dir != link.local_dir)
    }

    /// Stores the stop of this link (after its journal event was written, or when there was nothing to write).
    pub fn guard_commit(&self, link: &Link, detail: &str) {
        let info = GuardInfo {
            detail: detail.to_string(),
            dels: detail.split_whitespace().next().and_then(|n| n.parse().ok()),
            ts: now() as i64,
            link_id: link.id,
            local_dir: link.local_dir.clone(),
        };
        self.guards.lock().unwrap_or_else(|e| e.into_inner()).insert((link.account_id, link.drive_path.clone()), info);
    }

    /// True when this symlink notice (`path|kind`) of the link was not journalled yet. Like `guard_is_new`: the caller
    /// writes the event first and calls `symlink_commit` only when that worked.
    pub fn symlink_is_new(&self, link: &Link, key: &str) -> bool {
        let g = self.symlinks.lock().unwrap_or_else(|e| e.into_inner());
        g.get(&(link.account_id, link.drive_path.clone()))
            .map_or(true, |s| s.link_id != link.id || s.local_dir != link.local_dir || !s.keys.contains(key))
    }

    /// Remembers exactly the notices of this pass (after the journal write worked): new ones are added, those that
    /// vanished from the pass are dropped, so a symlink that comes back later is journalled again.
    /// With `merge` (a paused pass, which may have skipped steps) nothing is forgotten, new keys are only added.
    pub fn symlink_commit(&self, link: &Link, current: &BTreeSet<String>, merge: bool) {
        let mut g = self.symlinks.lock().unwrap_or_else(|e| e.into_inner());
        let k = (link.account_id, link.drive_path.clone());
        if merge {
            let st = g.entry(k).or_default();
            if st.link_id != link.id || st.local_dir != link.local_dir {
                *st = SymState { link_id: link.id, local_dir: link.local_dir.clone(), keys: BTreeSet::new() };
            }
            st.keys.extend(current.iter().cloned());
        } else if current.is_empty() {
            g.remove(&k);
        } else {
            g.insert(k, SymState { link_id: link.id, local_dir: link.local_dir.clone(), keys: current.clone() });
        }
    }

    /// Known limits: a link removed and re-created with the same id, path and folder between two status/pass calls keeps
    /// its stop, and the check runs per status call, not at the moment of removal (rare races, accepted).
    /// Drops stops of links that are gone or changed (removed link, other folder, signed-out account).
    pub fn guards_retain(&self, links: &[Link]) {
        self.guards.lock().unwrap_or_else(|e| e.into_inner()).retain(|(a, p), i| {
            links.iter().any(|l| l.account_id == *a && l.drive_path == *p && l.id == i.link_id && l.local_dir == i.local_dir)
        });
        self.symlinks.lock().unwrap_or_else(|e| e.into_inner()).retain(|(a, p), i| {
            links.iter().any(|l| l.account_id == *a && l.drive_path == *p && l.id == i.link_id && l.local_dir == i.local_dir)
        });
        self.missing.lock().unwrap_or_else(|e| e.into_inner()).retain(|(a, p), i| {
            links.iter().any(|l| l.account_id == *a && l.drive_path == *p && l.id == i.link_id && l.local_dir == i.local_dir)
        });
    }

    /// True when this "folder is gone" question was not journalled yet (new, other kind, or another link row / folder).
    /// Like `guard_is_new`: the caller writes the event first and calls `missing_commit` only when that worked.
    pub fn missing_is_new(&self, link: &Link, kind: &str) -> bool {
        let g = self.missing.lock().unwrap_or_else(|e| e.into_inner());
        g.get(&(link.account_id, link.drive_path.clone())).map_or(true, |o| o.kind != kind || o.link_id != link.id || o.local_dir != link.local_dir)
    }

    pub fn missing_commit(&self, link: &Link, kind: &str) {
        let mut g = self.missing.lock().unwrap_or_else(|e| e.into_inner());
        let k = (link.account_id, link.drive_path.clone());
        // `ts` is the generation of the question: it stays the same while the same question is asked again on every pass
        let ts = g.get(&k).filter(|o| o.kind == kind && o.link_id == link.id && o.local_dir == link.local_dir).map_or(now() as i64, |o| o.ts);
        g.insert(k, MissInfo { kind: kind.to_string(), ts, link_id: link.id, local_dir: link.local_dir.clone() });
    }

    /// Both folders are back (or the user answered): the link is no longer waiting.
    pub fn missing_clear(&self, account: i64, link: &str) {
        self.missing.lock().unwrap_or_else(|e| e.into_inner()).remove(&(account, link.to_string()));
    }

    /// Current questions as JSON for `/api/status`: `[{link, account, missing, ts}]`.
    pub fn missing_json(&self) -> Vec<Value> {
        let g = self.missing.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().map(|((a, l), i)| json!({"link": l, "account": a, "missing": i.kind, "ts": i.ts})).collect()
    }

    /// The link passed its guard check (or was allowed): it is no longer stopped.
    pub fn guard_clear(&self, account: i64, link: &str) {
        self.guards.lock().unwrap_or_else(|e| e.into_inner()).remove(&(account, link.to_string()));
    }

    /// Current stops as JSON for `/api/status`: `[{link, account, detail, dels, ts}]`.
    pub fn guards_json(&self) -> Vec<Value> {
        let g = self.guards.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().map(|((a, l), i)| json!({"link": l, "account": a, "detail": i.detail, "dels": i.dels, "ts": i.ts})).collect()
    }

    fn with(&self, f: impl FnOnce(&mut Prog)) {
        f(&mut self.prog.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// Waits up to `wait` for the running pass to end and returns the guard; `None` when it did not end in time.
    pub fn lock_passes(&self, wait: Duration) -> Option<std::sync::MutexGuard<'_, ()>> {
        let end = Instant::now() + wait;
        loop {
            match self.pass_lock.try_lock() {
                Ok(g) => return Some(g),
                Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => return None,
            }
        }
    }

    pub fn begin(&self) {
        self.with(|p| *p = Prog { active: true, started: now(), ..Default::default() });
    }

    /// Новая стадия: `listing` (список Drive), `scanning`, `applying`.
    pub fn phase(&self, phase: &str, link: &str) {
        self.with(|p| {
            p.phase = phase.into();
            p.link = link.into();
            p.done = 0;
            p.total = 0;
            p.current.clear();
        });
    }

    pub fn total(&self, n: usize) {
        self.with(|p| p.total = n);
    }

    pub fn current(&self, path: &str) {
        self.with(|p| p.current = path.into());
    }

    pub fn inc(&self) {
        self.with(|p| p.done += 1);
    }

    pub fn end(&self) {
        self.with(|p| *p = Prog::default());
    }

    pub fn snapshot(&self) -> Value {
        let p = self.prog.lock().unwrap_or_else(|e| e.into_inner()).clone();
        json!({"active": p.active, "phase": p.phase, "link": p.link, "done": p.done, "total": p.total,
               "current": p.current, "started": p.started})
    }
}

pub struct Opts {
    pub policy: Policy,
    pub apply: bool,
    pub allow_deletes: bool,
    /// With `allow_deletes`: the number of deletions the user confirmed; more planned deletions stop the link again.
    pub allow_max: Option<usize>,
    pub quiet_ms: i64,
    /// "office" | "opendocument"
    pub doc_mode: String,
    /// Игнор-правила (встроенные и пользователя).
    pub rules: crate::rules::Rules,
}

#[derive(Default, Debug, Clone)]
pub struct Report {
    pub link: String,
    /// Аккаунт связи (0 у отчётов без аккаунта).
    pub account: i64,
    pub counts: BTreeMap<String, usize>,
    pub lines: Vec<String>,
    pub moves: usize,
    pub applied: bool,
    pub recorded: usize,
    pub deleted: usize,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
    pub conflicts: usize,
    /// Конфликты, ждущие решения пользователя (`conflict=ask`).
    pub pending: usize,
    /// Google Drawings, Forms, ярлыки и т. п.: в стадии 1 пропускаются.
    pub unsupported: usize,
    /// Файлов на диске, загрузку которых отложили: их ещё пишут. Демон повторит проход вскоре.
    pub hot: usize,
    /// Файлы, которые есть с обеих сторон с одинаковым содержимым (md5): приняты без пересылки.
    pub adopted: usize,
    /// Пути (на диске и в облаке), попавшие под игнор-правила: в проходе не участвуют.
    pub ignored: usize,
    /// Synced paths replaced by a local symlink: frozen, nothing is downloaded, uploaded or deleted for them.
    pub symlinks: usize,
    /// Synced paths frozen because of a local symlink (the paths themselves and everything below them).
    pub frozen: HashSet<String>,
    /// Journal notices about symlinks of this pass as (`path|kind`, event); written once per appearance by `write_events`.
    pub sym_events: Vec<(String, Ev)>,
    pub conflict_dir: Option<String>,
    /// Сработала защита: проход связи не выполнен.
    pub guard: Option<String>,
    /// Связь не удалось обработать вообще (сеть, ...).
    pub error: Option<String>,
    /// A folder of the link is gone: "both" | "local" | "cloud". The pass did nothing; the user decides (see `classify_missing`).
    pub missing: Option<String>,
}

impl Report {
    pub fn to_json(&self) -> Value {
        json!({
            "link": self.link, "account": self.account, "counts": self.counts, "lines": self.lines, "moves": self.moves,
            "applied": self.applied, "recorded": self.recorded, "deleted": self.deleted,
            "skipped": self.skipped, "errors": self.errors, "conflicts": self.conflicts, "pending": self.pending,
            "unsupported": self.unsupported, "hot": self.hot, "adopted": self.adopted, "ignored": self.ignored, "symlinks": self.symlinks, "conflict_dir": self.conflict_dir, "guard": self.guard, "error": self.error, "missing": self.missing,
        })
    }

    pub fn ok(&self) -> bool {
        self.error.is_none() && self.guard.is_none() && self.missing.is_none() && self.errors.is_empty()
    }

    /// Одна строка для людей.
    pub fn summary(&self) -> String {
        if let Some(e) = &self.error {
            return format!("{}: error: {e}", self.link);
        }
        if let Some(g) = &self.guard {
            return format!("{}: stopped: {g}", self.link);
        }
        if let Some(m) = &self.missing {
            let what = match m.as_str() {
                "both" => "the folder is gone both on this computer and in Drive",
                "local" => "the folder is missing on this computer",
                _ => "the folder is gone from Drive",
            };
            return format!("{}: waiting for your decision: {what}", self.link);
        }
        let mut parts: Vec<String> =
            self.counts.iter().filter(|(k, _)| k.as_str() != "Nothing").map(|(k, v)| format!("{k} {v}")).collect();
        if self.moves > 0 {
            parts.push(format!("moves {}", self.moves));
        }
        let what = if parts.is_empty() { "up to date".to_string() } else { parts.join(", ") };
        let tail = if self.applied {
            format!("; applied: recorded {}, removed from base {}", self.recorded, self.deleted)
        } else {
            "; dry run".into()
        };
        let errs = if self.errors.is_empty() { String::new() } else { format!(", errors {}", self.errors.len()) };
        let skip = if self.applied && !self.skipped.is_empty() { format!(", skipped {}", self.skipped.len()) } else { String::new() };
        let adopted = if self.adopted > 0 { format!(", adopted {} identical", self.adopted) } else { String::new() };
        let ign = if self.ignored > 0 { format!(", {} ignored", self.ignored) } else { String::new() };
        let uns = if self.unsupported > 0 { format!(", {} unsupported skipped", self.unsupported) } else { String::new() };
        let sym = if self.symlinks > 0 { format!(", {} replaced by symlink (left alone)", self.symlinks) } else { String::new() };
        let pend = if self.pending > 0 { format!(", {} conflict(s) waiting for your decision", self.pending) } else { String::new() };
        format!("{}: {what}{tail}{errs}{skip}{adopted}{ign}{uns}{sym}{pend}", self.link)
    }
}

/// Запоминает, откуда взята сохранённая копия (для «Восстановить»): строка JSON в `origins.jsonl` папки конфликта.
pub fn record_origin(cdir: &Path, side: &str, rel: &str, local_dir: &str) {
    record_dest(cdir, side, rel, &Path::new(local_dir).join(rel));
}

pub fn record_dest(cdir: &Path, side: &str, rel: &str, dest: &Path) {
    use std::io::Write;
    let line = json!({"side": side, "path": rel, "dest": dest.to_string_lossy()});
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(cdir.join("origins.jsonl")) {
        let _ = writeln!(f, "{line}");
    }
}

/// Куда восстанавливать копию `side/rel` из папки конфликта `cdir`.
pub fn origin_of(cdir: &Path, side: &str, rel: &str) -> Option<String> {
    let text = std::fs::read_to_string(cdir.join("origins.jsonl")).ok()?;
    text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).rev().find_map(|v| {
        (v["side"] == side && v["path"] == rel).then(|| v["dest"].as_str().map(String::from)).flatten()
    })
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Положить элемент Drive в `dest` (папка, экспорт Google-документа или обычный файл). false = тип не поддержан.
fn fetch(p: &dyn Provider, it: &drive::Item, dest: &Path, mode: &str) -> Result<bool, String> {
    if it.is_folder() {
        std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    } else if let Some(m) = p.export_mime(&it.mime, mode) {
        apply::store_over(dest, &it.id, it.modified_ms, None, p.hash_kind(), |w| p.export(&it.id, m, w))?;
    } else if it.mime.starts_with("application/vnd.google-apps.") {
        return Ok(false);
    } else {
        apply::store_over(dest, &it.id, it.modified_ms, it.hash.as_deref(), p.hash_kind(), |w| p.download(&it.id, w))?;
    }
    Ok(true)
}

/// Файл с обеих сторон одинаков: размер и хеш (алгоритм облака) совпали. Только обычные файлы: у Google-документа в облаке нет хеша.
fn same_content(kind: HashKind, dir: &str, p: &str, c: Option<&drive::Item>, l: Option<&scan::Local>) -> bool {
    let (Some(c), Some(l)) = (c, l) else { return false };
    if l.dir || c.is_folder() || c.is_gdoc() {
        return false;
    }
    let (Some(hash), Some(size)) = (c.hash.as_deref(), c.size) else { return false };
    l.size == size && hash_file(kind, &Path::new(dir).join(p)).as_deref() == Some(hash)
}

/// Время головной ревизии документа. Ревизия не может быть новее файла: если новее (больше допуска), документ
/// успели изменить после листинга, и записывать её нельзя, иначе эта правка осталась бы незамеченной.
/// Старше файла бывает (переименование сдвигает время файла, ревизию не трогает), это нормально.
fn rev_for(p: &dyn Provider, it: &drive::Item) -> Result<Option<i64>, String> {
    if !it.is_gdoc() {
        return Ok(None);
    }
    Ok(p.head_revision_ms(&it.id)?.filter(|r| *r <= it.modified_ms + db::TIME_TOLERANCE_MS))
}

/// Переименование/перемещение: делает его на другой стороне, обновляет базу и подгоняет пути в памяти,
/// чтобы дальше план видел уже новые пути. `false`: перенести нельзя, решает обычный план (удаление + создание).
/// Без `apply_it` ничего не меняет, только подгоняет пути (для показа плана).
#[allow(clippy::too_many_arguments)]
fn do_move(
    p: &dyn Provider,
    acc: i64,
    conn: &Connection,
    m: &state::Move,
    base: &mut HashMap<String, state::Base>,
    cloud: &mut HashMap<String, drive::Item>,
    local: &mut HashMap<String, scan::Local>,
    sub_id: &str,
    local_dir: &str,
    mode: &str,
    apply_it: bool,
) -> Result<bool, String> {
    let (pp, name) = match m.to.rsplit_once('/') {
        Some((pp, n)) => (pp, n),
        None => ("", m.to.as_str()),
    };
    let parent_node = if pp.is_empty() {
        None
    } else {
        match base.get(pp) {
            Some(b) => Some(b.node),
            None => return Ok(false), // новая папка, ещё не синхронизированная
        }
    };
    match m.side {
        state::MoveSide::Local => {
            let item = cloud.get(&m.from).ok_or("no cloud item")?.clone();
            let Some(cname) = tree::cloud_name(&item, name, mode) else { return Ok(false) };
            let new_parent = if pp.is_empty() {
                sub_id.to_string()
            } else {
                match cloud.get(pp) {
                    Some(p) => p.id.clone(),
                    None => return Ok(false),
                }
            };
            let old_parent = item.parent.clone().unwrap_or_default();
            // документ в облаке до переименования совпадал с базой: после него записываем новое время и ревизию,
            // иначе сдвиг modifiedTime от самого переименования выглядел бы как чужая правка
            let synced = item.is_gdoc()
                && base.get(&m.from).map_or(false, |b| (b.cl.modified_ms - item.modified_ms).abs() < db::TIME_TOLERANCE_MS);
            let base_mod = base.get(&m.from).map_or(0, |b| b.cl.modified_ms);
            let mut sig = None;
            let moved = if apply_it {
                let changed = !old_parent.is_empty() && new_parent != old_parent;
                let (add, rem) = if changed { (Some(new_parent.as_str()), Some(old_parent.as_str())) } else { (None, None) };
                let mut new = p.rename_move(&item.id, &cname, add, rem)?;
                cache::upsert(conn, acc, &new)?;
                if synced {
                    new.head_rev_ms =
                        p.head_revision_ms(&new.id)?.filter(|r| *r <= base_mod + db::TIME_TOLERANCE_MS);
                    sig = Some(new.clone());
                }
                state::apply_move(conn, m.node, parent_node, name, &new.name, local.get(&m.to).map(|l| l.ino), sig.as_ref())?;
                new
            } else {
                item
            };
            state::rekey(base, &m.from, &m.to);
            state::rekey(cloud, &m.from, &m.to);
            if let (Some(n), Some(b)) = (&sig, base.get_mut(&m.to)) {
                b.cl = state::cl_of(n);
            }
            cloud.insert(m.to.clone(), moved);
        }
        state::MoveSide::Cloud => {
            if apply_it {
                let to = Path::new(local_dir).join(&m.to);
                apply::check_inside(Path::new(local_dir), &Path::new(local_dir).join(&m.from))?;
                apply::check_inside(Path::new(local_dir), &to)?;
                if let Some(d) = to.parent() {
                    std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
                }
                if to.symlink_metadata().is_ok() {
                    return Err(format!("exists: {}", to.display()));
                }
                std::fs::rename(Path::new(local_dir).join(&m.from), &to).map_err(|e| e.to_string())?;
                let cname = cloud.get(&m.to).map(|i| i.name.clone()).ok_or("no cloud item")?;
                state::apply_move(conn, m.node, parent_node, name, &cname, None, None)?;
            }
            state::rekey(base, &m.from, &m.to);
            state::rekey(local, &m.from, &m.to);
        }
    }
    Ok(true)
}

/// Событие для журнала по успешно выполненному шагу: (вид, подробности).
fn step_event(s: &Step, dest: &Path) -> Option<(&'static str, String)> {
    let size = || match std::fs::metadata(dest) {
        Ok(m) if m.is_dir() => "folder".to_string(),
        Ok(m) => human_size(m.len()),
        Err(_) => String::new(),
    };
    Some(match s {
        Step::Download => ("download", size()),
        Step::Upload => ("upload", size()),
        Step::TrashCloud => ("trash_cloud", "moved to the Drive trash".into()),
        Step::TrashLocal => ("trash_local", "moved to the system trash".into()),
        Step::SaveCloud | Step::SaveLocal => ("conflict_copy", "copy of the losing side saved".into()),
        Step::RenameLocal => ("conflict_copy", "local file renamed aside".into()),
        Step::Forget => return None,
    })
}

/// 1234567 -> "1.2 MB".
pub fn human_size(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// Сработала бы защита от массовых удалений при `dels` удалений и базе из `base_len` узлов?
pub fn guard_trips(dels: usize, base_len: usize) -> bool {
    dels > GUARD_MAX || (dels > GUARD_MIN && dels * 5 > base_len)
}

/// Неизменяемые данные одного прохода связи.
struct Pass<'a> {
    p: &'a dyn Provider,
    link: &'a Link,
    o: &'a Opts,
    live: &'a Live,
    t_now: i64,
    mode: &'a str,
}

/// Три стороны связи в памяти: облако, диск и база (ключ: путь внутри связи).
struct Sides {
    sub_id: String,
    cloud: HashMap<String, drive::Item>,
    local: HashMap<String, scan::Local>,
    base: HashMap<String, state::Base>,
}

/// План, раскрытый в шаги: (путь, действие, шаги).
type Job = (String, String, Vec<Step>);

struct Jobs {
    jobs: Vec<Job>,
    skipped: Vec<String>,
    /// Файлы, спор по которым ждёт решения или уже решён.
    ask_paths: HashSet<String>,
    /// Конфликты, решённые самим пользователем: в журнале не предупреждение.
    chosen: HashSet<String>,
}

/// Что сделало применение: по этому пишем базу и кеш.
struct Applied {
    touched: Vec<String>,
    gone: Vec<i64>,
    /// Пути, убранные в корзину облака за этот проход: по ним решаем, можно ли убрать объемлющую папку.
    trashed_cloud: BTreeSet<String>,
    sig: HashMap<String, scan::Local>,
    errs: Vec<String>,
    stamp: u64,
    cdir: std::path::PathBuf,
}

/// Проход одной связи. `items`: актуальный листинг Диска, `root`: id корня Диска.
pub fn run_link(
    p: &dyn Provider,
    conn: &mut Connection,
    link: &Link,
    items: &[drive::Item],
    root: &str,
    o: &Opts,
    live: &Live,
) -> Result<Report, String> {
    let mut rep = Report { link: link.drive_path.clone(), account: link.account_id, applied: o.apply, ..Default::default() };
    let mut evs: Vec<Ev> = vec![];
    let cx = Pass { p, link, o, live, t_now: now() as i64, mode: o.doc_mode.as_str() };
    live.phase("scanning", &link.drive_path);
    let Some(mut sides) = gather(&cx, conn, items, root, &mut rep)? else {
        // a folder is gone: nothing is planned or deleted; the question is journalled once and the user answers it
        if o.apply {
            let kind = rep.missing.clone().unwrap_or_default();
            if live.missing_is_new(link, &kind) {
                let what = match kind.as_str() {
                    "both" => format!("the folder is gone both on this computer ({}) and in Drive: nothing to sync, remove the link to stop this", link.local_dir),
                    "local" => format!("local folder is missing: {} (is the disk connected?); nothing is synced until you decide", link.local_dir),
                    _ => format!("the folder is gone from Drive: {}; nothing is synced until you decide", link.drive_path),
                };
                events::add_many(conn, &[Ev::new(cx.t_now, &rep.link, "missing", "", &what, "warn").for_account(link.account_id)])?;
            }
            live.missing_commit(link, &kind);
            live.guard_clear(link.account_id, &rep.link); // a stale "allow deletions" stop must not sit beside the folder question
        }
        return Ok(rep);
    };
    if o.apply {
        live.missing_clear(link.account_id, &rep.link); // both folders exist again
    }
    replay_moves(&cx, conn, &mut sides, &mut rep, &mut evs)?;
    let (plan, adopt) = make_plan(&cx, &sides, &mut rep);
    let Jobs { jobs, mut skipped, ask_paths, chosen } = build_jobs(&cx, conn, &sides, &plan, &mut rep, &mut evs)?;
    let (t_now, base) = (cx.t_now, &sides.base);
    let dels = jobs
        .iter()
        .flat_map(|(_, _, s)| s)
        .filter(|s| matches!(s, Step::TrashCloud | Step::TrashLocal))
        .count();
    // allowed with a confirmed number: more deletions than that stop the link again
    let over_confirmed = o.allow_deletes && o.allow_max.map_or(false, |m| dels > m);
    if over_confirmed || (!o.allow_deletes && guard_trips(dels, base.len())) {
        rep.guard = Some(format!(
            "{dels} deletions planned against {} synced items; check the folders, then run `culumbus sync --allow-deletes`",
            base.len()
        ));
        rep.skipped = skipped;
        // the guard repeats on every pass until deletions are allowed: log it once per stop (or when its text changes)
        let text = rep.guard.as_deref().unwrap_or("");
        if o.apply {
            let new = live.guard_is_new(link, text);
            if new {
                evs.push(Ev::new(t_now, &rep.link, "guard", "", text, "warn"));
            }
            // Known limit: symlink notices from apply steps are not produced on a guard-stopped pass (nothing is applied);
            // only the frozen-path notices of the scan are written here.
            write_events(conn, live, link, rep.sym_events.drain(..).collect(), evs)?;
            // remembered only after the journal write worked: a failed write must not silence the event for good
            live.guard_commit(link, text);
        }
        return Ok(rep);
    }
    if o.apply {
        live.guard_clear(link.account_id, &rep.link); // the guard no longer stops this link
    }
    if !o.apply {
        rep.skipped = skipped;
        return Ok(rep);
    }

    // удаления идут после остального и от самых глубоких путей к корню: папку убираем, когда её содержимое уже обработано
    let (mut deletes, rest): (Vec<_>, Vec<_>) = jobs
        .into_iter()
        .partition(|(_, _, st)| st.iter().any(|s| matches!(s, Step::TrashCloud | Step::TrashLocal)));
    deletes.sort_by(|a, b| b.0.cmp(&a.0));
    let jobs: Vec<_> = rest.into_iter().chain(deletes).collect();
    if o.apply {
        // a path frozen as a symlink has no plan entry in this pass: its pending decision stays until the symlink is gone
        // Known limit: only paths present in base or cloud are frozen, a pending row for any other path is still cleaned.
        let mut keep = ask_paths.clone();
        keep.extend(rep.frozen.iter().cloned());
        pending::retain_only(conn, link.id, &keep)?; // конфликт ушёл (правка вручную, совпало): строку убираем
    }

    let applied = apply_jobs(&cx, &mut sides, &jobs, &adopt, &chosen, &mut skipped, &mut rep, &mut evs)?;
    commit(&cx, conn, &sides, &jobs, &adopt, applied, skipped, &mut rep, evs)?;
    Ok(rep)
}

/// Облако, диск и база связи, очищенные от неподдерживаемого, исключённого, неотмеченного и игнорируемого.
fn gather(cx: &Pass, conn: &Connection, items: &[drive::Item], root: &str, rep: &mut Report) -> Result<Option<Sides>, String> {
    let (link, o, mode) = (cx.link, cx.o, cx.mode);
    let (sub, local_dir) = (link.drive_path.as_str(), link.local_dir.as_str());
    let tr = tree::build(items, root, mode);
    let pre = format!("{sub}/");
    let is_root = link.drive_path == config::ROOT_FILES; // «файлы корня»: только файлы прямо в корне Drive
    let flat = is_root || link.pick; // без подпапок: на диске смотрим только файлы прямо в папке
    let sub_id_cloud = if is_root { Some(root.to_string()) } else { tr.list.iter().find(|(i, p)| *p == sub && i.is_folder()).map(|(i, _)| i.id.clone()) };
    // a folder is gone (unplugged disk, deleted by hand or in Drive): everything would look like a deletion, so the
    // pass does not go on; the user is asked (`Report.missing`)
    if let Some(kind) = classify_missing(Path::new(local_dir).is_dir(), sub_id_cloud.is_some()) {
        rep.missing = Some(kind.to_string());
        return Ok(None);
    }
    let (sub_id, mut cloud): (String, HashMap<String, drive::Item>) = if is_root {
        (
            root.to_string(),
            tr.list.iter().filter(|(i, p)| !i.is_folder() && !p.contains('/')).map(|(i, p)| (p.clone(), (*i).clone())).collect(),
        )
    } else {
        let sub_id = sub_id_cloud.unwrap_or_default();
        let inside = tr.list.iter().filter_map(|(i, p)| p.strip_prefix(pre.as_str()).map(|r| (r.to_string(), (*i).clone())));
        (sub_id, if link.pick { inside.filter(|(r, i)| !i.is_folder() && !r.contains('/')).collect() } else { inside.collect() })
    };
    // Drawings, Forms, ярлыки: ни скачать, ни выгрузить; в план не берём, чтобы не повторять пропуск на каждом проходе
    let before = cloud.len();
    cloud.retain(|_, it| it.is_folder() || it.is_gdoc() || !it.mime.starts_with("application/vnd.google-apps."));
    rep.unsupported = before - cloud.len();
    // исключённые подпапки выпадают из синхронизации целиком, с обеих сторон и из базы: ничего не скачивается,
    // не загружается и не удаляется
    let ex = config::exclusions(conn, link.id)?;
    if !ex.is_empty() {
        cloud.retain(|k, _| !config::is_excluded(k, &ex));
    }
    // игнор-правила: то же самое, но по шаблонам (замки редакторов, временные файлы, правила пользователя)
    let n0 = cloud.len();
    cloud.retain(|k, it| !o.rules.is_ignored(k, it.is_folder()));
    rep.ignored = n0 - cloud.len();
    let (mut local, links) = if flat { scan::scan_flat(Path::new(local_dir)) } else { scan::scan(Path::new(local_dir)) }.map_err(|e| e.to_string())?;
    let mut base = state::load_base_in(conn, Some(link.id))?;
    if link.pick {
        // «отмеченные файлы»: всё, что не отмечено, выпадает из синхронизации с обеих сторон, как исключённое
        let pk: HashSet<String> = config::picks(conn, link.id)?.into_iter().collect();
        cloud.retain(|k, _| pk.contains(k));
        local.retain(|k, _| pk.contains(k));
        base.retain(|k, _| pk.contains(k));
    }
    if !ex.is_empty() {
        local.retain(|k, _| !config::is_excluded(k, &ex));
        base.retain(|k, _| !config::is_excluded(k, &ex));
    }
    // a synced path replaced by a symlink looks locally absent: freeze it (and its descendants) on both sides
    let base_ids: Vec<(String, String)> = if links.is_empty() { vec![] } else { base.iter().map(|(k, b)| (k.clone(), b.cl_id.clone())).collect() };
    rep.frozen = frozen_set(&base, &cloud, &links);
    rep.symlinks = freeze_symlinked(&mut base, &mut cloud, &links);
    if rep.symlinks > 0 {
        let mut shown: Vec<&String> = links.iter().filter(|l| rep.frozen.iter().any(|f| f == *l || f.starts_with(&format!("{l}/")))).collect();
        shown.sort();
        for l in shown {
            let ev = Ev::new(cx.t_now, &rep.link, "symlink", l, "replaced by a symlink: left alone, nothing is synced for it until it is a regular file or folder again", "warn");
            rep.sym_events.push((format!("{l}|frozen"), ev));
        }
        // the same cloud object under a new name (renamed in the cloud meanwhile) must stay frozen too, else the
        // planner would download it as new and `record_in` would re-point the old node at the new path
        let ids: HashSet<&str> = base_ids.iter().filter(|(k, _)| !base.contains_key(k)).map(|(_, id)| id.as_str()).collect();
        cloud.retain(|_, it| !ids.contains(it.id.as_str()));
    }
    let n1 = local.len();
    local.retain(|k, l| !o.rules.is_ignored(k, l.dir));
    rep.ignored += n1 - local.len();
    base.retain(|k, b| !o.rules.is_ignored(k, b.dir));
    state::backfill_inodes(conn, &mut base, &local)?;
    // документ, у которого время разошлось с базой: уточняем по головной ревизии (запрос только для таких)
    for (p, it) in cloud.iter_mut() {
        if let Some(b) = base.get(p) {
            if it.is_gdoc() && (b.cl.modified_ms - it.modified_ms).abs() >= db::TIME_TOLERANCE_MS {
                it.head_rev_ms = cx.p.head_revision_ms(&it.id)?;
            }
        }
    }
    Ok(Some(Sides { sub_id, cloud, local, base }))
}

/// Drops every path equal to or below a local symlink from `base` and `cloud`, so the planner never sees
/// a synced path as "deleted locally" just because a symlink took its place. Returns the number of distinct frozen paths.
fn freeze_symlinked<B, C>(base: &mut HashMap<String, B>, cloud: &mut HashMap<String, C>, links: &[String]) -> usize {
    let frozen = frozen_set(base, cloud, links);
    base.retain(|k, _| !frozen.contains(k));
    cloud.retain(|k, _| !frozen.contains(k));
    frozen.len()
}

/// Paths of `base` and `cloud` equal to or below a local symlink.
fn frozen_set<B, C>(base: &HashMap<String, B>, cloud: &HashMap<String, C>, links: &[String]) -> HashSet<String> {
    if links.is_empty() {
        return HashSet::new();
    }
    let set: HashSet<&str> = links.iter().map(String::as_str).collect();
    let hit = |p: &str| set.contains(p) || p.match_indices('/').any(|(i, _)| set.contains(&p[..i]));
    base.keys().chain(cloud.keys()).filter(|p| hit(p)).cloned().collect()
}

/// Переименования и перемещения идут до плана: узел опознан по cl_id/inode, это не «удалить + создать».
/// Both ends of a move replayed on disk must lie inside the linked folder without passing through a symlink.
fn check_cloud_move(local_dir: &str, m: &state::Move) -> Result<(), String> {
    let root = Path::new(local_dir);
    apply::check_inside(root, &root.join(&m.from))?;
    apply::check_inside(root, &root.join(&m.to))
}

fn replay_moves(cx: &Pass, conn: &Connection, s: &mut Sides, rep: &mut Report, evs: &mut Vec<Ev>) -> Result<(), String> {
    let (p, o, mode, t_now) = (cx.p, cx.o, cx.mode, cx.t_now);
    let local_dir = cx.link.local_dir.as_str();
    let moves = {
        let cref: HashMap<String, &drive::Item> = s.cloud.iter().map(|(k, v)| (k.clone(), v)).collect();
        state::detect_moves(&s.base, &cref, &s.local)
    };
    for m in &moves {
        rep.lines.push(format!("Move({:?}) {} -> {}", m.side, m.from, m.to));
        // a cloud-side move that would go through a symlink is refused for this path only: log it, go on with the rest
        if o.apply && matches!(m.side, state::MoveSide::Cloud) {
            if let Err(e) = check_cloud_move(local_dir, m) {
                rep.lines.push(format!("  refused: {e}"));
                let ev = Ev::new(t_now, &rep.link, "error", &m.to, &format!("move {} -> {}: {e}", m.from, m.to), "error");
                if e.starts_with(apply::SYMLINK_REFUSAL) {
                    rep.sym_events.push((format!("{}|move", m.to), ev)); // journalled once, not on every pass
                } else {
                    evs.push(ev);
                }
                continue;
            }
        }
        // ошибка прерывает проход: откат к «удалить + создать» после сбоя сети мог бы выбросить документ в корзину
        if do_move(p, cx.link.account_id, conn, m, &mut s.base, &mut s.cloud, &mut s.local, &s.sub_id, local_dir, mode, o.apply)? {
            rep.moves += 1;
            if o.apply {
                let how = match m.side {
                    state::MoveSide::Local => "renamed on disk, replayed in the cloud",
                    state::MoveSide::Cloud => "renamed in the cloud, replayed on disk",
                };
                evs.push(Ev::new(t_now, &rep.link, "rename", &m.to, &format!("{} -> {} ({how})", m.from, m.to), "ok"));
            }
        } else {
            rep.lines.push("  not movable here, left to the plan".into());
        }
    }
    Ok(())
}

/// План (база x диск x облако) и список файлов, принимаемых без пересылки (одинаковое содержимое).
fn make_plan(cx: &Pass, s: &Sides, rep: &mut Report) -> (Vec<(String, Action)>, Vec<String>) {
    let local_dir = cx.link.local_dir.as_str();
    let plan = {
        let cref: HashMap<String, &drive::Item> = s.cloud.iter().map(|(k, v)| (k.clone(), v)).collect();
        state::plan(&s.base, &cref, &s.local)
    };
    // файл есть с обеих сторон, базы нет, а содержимое одинаково (md5): принимаем без пересылки
    // (добавили папку, где файлы уже лежат, например от Insync, или вернули исключённую подпапку)
    let mut adopt: Vec<String> = vec![];
    let plan: Vec<(String, Action)> = plan
        .into_iter()
        .filter_map(|(p, a)| {
            if !matches!(a, Action::Conflict(Kind::LocalEditCloudEdit)) || s.base.contains_key(&p) {
                return Some((p, a));
            }
            if same_content(cx.p.hash_kind(), local_dir, &p, s.cloud.get(&p), s.local.get(&p)) {
                adopt.push(p);
                return None;
            }
            // пустой файл без истории (недокачанная заготовка) не правка: облако его просто заменит, копия не нужна
            let empty_local = s.local.get(&p).map_or(false, |l| !l.dir && l.size == 0);
            if empty_local && s.cloud.get(&p).map_or(false, |c| !c.is_folder()) {
                return Some((p, Action::Download));
            }
            Some((p, a))
        })
        .collect();
    rep.adopted = adopt.len();
    for p in adopt.iter().take(LINES) {
        rep.lines.push(format!("Adopt {p} (same content)"));
    }
    for (_, a) in &plan {
        let name = match a {
            Action::Conflict(k) => format!("Conflict({k:?})"),
            other => format!("{other:?}"),
        };
        *rep.counts.entry(name).or_default() += 1;
    }
    (plan, adopt)
}

/// Действие плана -> шаги. Конфликт раскрывается политикой; пустые шаги = пропуск.
fn build_jobs(cx: &Pass, conn: &Connection, s: &Sides, plan: &[(String, Action)], rep: &mut Report, evs: &mut Vec<Ev>) -> Result<Jobs, String> {
    let (link, o, t_now) = (cx.link, cx.o, cx.t_now);
    let quiet_ms = o.quiet_ms;
    let now_ms = now() as i64 * 1000;
    let now_ns = now_ms * 1_000_000;
    let mut skipped: Vec<String> = vec![];
    let mut jobs: Vec<Job> = vec![];
    let mut ask_paths: HashSet<String> = HashSet::new();
    let mut chosen: HashSet<String> = HashSet::new();
    for (p, a) in plan {
        if matches!(a, Action::Nothing) {
            continue;
        }
        // документ в облаке, правленый совсем недавно, ещё досохраняется: действия над ним откладываем
        let quiet = !matches!(a, Action::Upload)
            && s.cloud.get(p).map_or(false, |it| it.is_gdoc() && now_ms - it.modified_ms < quiet_ms);
        // файл на диске, изменённый только что, ещё пишут
        let hot = matches!(a, Action::Upload | Action::Conflict(_))
            && s.local.get(p).map_or(false, |l| !l.dir && now_ns - l.mtime_ns < LOCAL_QUIET_NS);
        let st = match a {
            Action::Nothing => continue,
            Action::Download => vec![Step::Download],
            Action::Upload => vec![Step::Upload],
            Action::TrashCloud => vec![Step::TrashCloud],
            Action::TrashLocal => vec![Step::TrashLocal],
            Action::Forget => vec![Step::Forget],
            Action::Conflict(Kind::LocalEditUnsync) => vec![],
            Action::Conflict(_) => {
                // «спрашивать»: решение пользователя по этому файлу, если оно уже есть, иначе файл не трогаем
                let pol = if o.policy == Policy::Ask {
                    let pol = match pending::choice(conn, link.id, p).as_deref() {
                        Some("local") => Policy::KeepLocal,
                        Some("cloud") => Policy::KeepCloud,
                        Some("both") => Policy::KeepBoth,
                        _ => Policy::Ask,
                    };
                    if pol != Policy::Ask {
                        chosen.insert(p.clone());
                    }
                    pol
                } else {
                    o.policy
                };
                conflict::steps(pol, s.local.contains_key(p), s.cloud.contains_key(p))
            }
        };
        let st = if quiet || hot { vec![] } else { st };
        if let (Policy::Ask, Action::Conflict(k)) = (o.policy, a) {
            if !matches!(k, Kind::LocalEditUnsync) {
                ask_paths.insert(p.clone());
                if st.is_empty() && !quiet && !hot && o.apply {
                    rep.pending += 1;
                    if pending::upsert(conn, link.id, p, &format!("{k:?}"), t_now, s.local.get(p), s.cloud.get(p))? {
                        evs.push(Ev::new(t_now, &rep.link, "conflict", p, "waiting for your decision: keep the cloud version, this computer's, or both", "warn"));
                    }
                }
            }
        }
        if hot {
            rep.hot += 1;
        }
        if st.is_empty() {
            skipped.push(if quiet {
                format!("{p}: {a:?} (document still changing, next pass)")
            } else if hot {
                format!("{p}: {a:?} (file is being written, next pass)")
            } else {
                format!("{p}: {a:?} (policy {:?})", o.policy)
            });
        }
        jobs.push((p.clone(), format!("{a:?}"), st));
    }
    for (p, a, st) in jobs.iter().take(LINES) {
        rep.lines.push(if st.is_empty() { format!("{a} {p} -> skip") } else { format!("{a} {p} -> {st:?}") });
    }
    if jobs.len() > LINES {
        rep.lines.push(format!("... and {} more", jobs.len() - LINES));
    }
    Ok(Jobs { jobs, skipped, ask_paths, chosen })
}

/// Выполняет шаги: после сбоя сохранения копии разрушающие шаги не выполняются. Возвращает, что сделано.
#[allow(clippy::too_many_arguments)]
fn apply_jobs(
    cx: &Pass,
    sd: &mut Sides,
    jobs: &[Job],
    adopt: &[String],
    chosen: &HashSet<String>,
    skipped: &mut Vec<String>,
    rep: &mut Report,
    evs: &mut Vec<Ev>,
) -> Result<Applied, String> {
    let (live, t_now) = (cx.live, cx.t_now);
    let local_dir = cx.link.local_dir.as_str();
    live.phase("applying", &cx.link.drive_path);
    live.total(jobs.len());
    let stamp = now();
    let cdir = config::data_dir()?.join("conflicts").join(format!("conflict-{stamp}"));
    let mut ap = Applied {
        touched: adopt.to_vec(), // принятые без пересылки: только запись в базу
        gone: vec![],
        trashed_cloud: BTreeSet::new(),
        sig: HashMap::new(),
        errs: vec![],
        stamp,
        cdir,
    };
    for (p, a, steps) in jobs {
        // пауза действует сразу: остаток откладывается на следующий проход, сделанное записывается как обычно
        if live.is_paused() {
            skipped.push(format!("paused: {} action(s) left for the next pass", jobs.len() - live.snapshot()["done"].as_u64().unwrap_or(0) as usize));
            break;
        }
        live.current(p);
        let dest = Path::new(local_dir).join(p);
        if a.starts_with("Conflict") && !steps.is_empty() {
            rep.conflicts += 1;
            let winner = if steps.contains(&Step::RenameLocal) {
                "both kept"
            } else if steps.contains(&Step::Upload) || steps.contains(&Step::TrashCloud) {
                "this computer wins"
            } else {
                "the cloud wins"
            };
            let level = if chosen.contains(p) { "ok" } else { "warn" };
            evs.push(Ev::new(t_now, &rep.link, "conflict", p, &format!("{a}: {winner}; the losing copy is saved first"), level));
        }
        for s in steps {
            let sk0 = skipped.len();
            // why an upload happens: what the disk and the cloud looked like against the base (read before the step changes them)
            let why = if matches!(s, Step::Upload) { upload_reason(sd, p) } else { String::new() };
            let r = exec_step(cx, sd, &mut ap, skipped, steps, p, s, &dest);
            match r {
                Ok(()) => {
                    // шаг, который сам себя пропустил (папка не пуста и т. п.), событием не считаем
                    if skipped.len() == sk0 {
                        if let Some((kind, mut detail)) = step_event(s, &dest) {
                            if !why.is_empty() {
                                detail = format!("{detail} ({why})");
                            }
                            evs.push(Ev::new(t_now, &rep.link, kind, p, &detail, "ok"));
                        }
                    }
                }
                Err(e) => {
                    let ev = Ev::new(t_now, &rep.link, "error", p, &format!("{s:?}: {e}"), "error");
                    if e.starts_with(apply::SYMLINK_REFUSAL) {
                        rep.sym_events.push((format!("{p}|{s:?}"), ev)); // journalled once, not on every pass
                    } else {
                        evs.push(ev);
                    }
                    ap.errs.push(format!("{p}: {s:?}: {e}"));
                    break; // после сбоя сохранения копии разрушающие шаги не выполняем
                }
            }
        }
        live.inc();
    }
    Ok(ap)
}

/// Short text for the journal: how the file on disk and in the cloud differ from the base that made it an upload.
fn upload_reason(sd: &Sides, p: &str) -> String {
    let (Some(l), b) = (sd.local.get(p), sd.base.get(p)) else { return String::new() };
    let local = format!("disk mtime {} ms size {}", l.mtime_ns / 1_000_000, l.size);
    match b {
        None => format!("{local}; no base"),
        Some(b) => format!(
            "{local}; base mtime {} ms size {}; cloud hash base {} now {}",
            b.fs.0 / 1_000_000,
            b.fs.1,
            b.cl.hash.as_deref().map_or("-", |h| &h[..h.len().min(8)]),
            sd.cloud.get(p).and_then(|c| c.hash.as_deref()).map_or("-", |h| &h[..h.len().min(8)]),
        ),
    }
}

/// Один шаг над одним путём.
#[allow(clippy::too_many_arguments)]
fn exec_step(cx: &Pass, sd: &mut Sides, ap: &mut Applied, skipped: &mut Vec<String>, steps: &[Step], p: &String, s: &Step, dest: &Path) -> Result<(), String> {
    let (pr, mode) = (cx.p, cx.mode);
    let local_dir = cx.link.local_dir.as_str();
    // never write, replace, rename or delete through a symlink inside the linked folder
    match s {
        Step::Download | Step::RenameLocal | Step::TrashLocal => apply::check_inside(Path::new(local_dir), dest)?,
        _ => {}
    }
    if let Step::RenameLocal = s {
        apply::check_inside(Path::new(local_dir), &Path::new(local_dir).join(conflict::conflict_name(p, ap.stamp)))?;
    }
    match s {
        Step::Download => {
            let mut it = sd.cloud.get(p).ok_or("no cloud item")?.clone();
            // ревизию читаем ДО скачивания: правка между запросами тогда даст лишнюю перекачку, а не потерянную правку
            if it.head_rev_ms.is_none() {
                it.head_rev_ms = rev_for(pr, &it)?;
            }
            if fetch(pr, &it, &dest, mode)? {
                sd.cloud.insert(p.clone(), it);
                ap.touched.push(p.clone());
            } else {
                skipped.push(format!("{p}: unsupported google type"));
            }
        }
        Step::SaveCloud => {
            let it = sd.cloud.get(p).ok_or("no cloud item")?.clone();
            fetch(pr, &it, &ap.cdir.join("cloud").join(p), mode)?;
            record_origin(&ap.cdir, "cloud", p, local_dir);
        }
        Step::SaveLocal => {
            if dest.is_dir() {
                return Err("folder conflict not handled".into());
            }
            let to = ap.cdir.join("local").join(p);
            if let Some(d) = to.parent() {
                std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            std::fs::copy(&dest, &to).map_err(|e| e.to_string())?;
            record_origin(&ap.cdir, "local", p, local_dir);
        }
        Step::RenameLocal => {
            let to = Path::new(local_dir).join(conflict::conflict_name(p, ap.stamp));
            std::fs::rename(&dest, &to).map_err(|e| e.to_string())?;
        }
        Step::Upload => {
            let l = sd.local.get(p).ok_or("local item vanished")?;
            let (pp, name) = match p.rsplit_once('/') {
                Some((pp, n)) => (pp, n),
                None => ("", p.as_str()),
            };
            let parent_id = if pp.is_empty() {
                sd.sub_id.clone()
            } else {
                sd.cloud.get(pp).ok_or("cloud parent missing")?.id.clone()
            };
            let item = if l.dir {
                pr.create_folder(name, &parent_id)?
            } else {
                match sd.cloud.get(p).cloned() {
                    Some(e) => {
                        // список Drive мог отстать: если файл в облаке только что правили, поверх него не пишем
                        // (обычная загрузка; при «оставить моё» копию облака уже сохранили шагом SaveCloud)
                        if !steps.contains(&Step::SaveCloud) {
                            let now_item = pr.get_item(&e.id)?;
                            if (now_item.modified_ms - e.modified_ms).abs() >= db::TIME_TOLERANCE_MS {
                                skipped.push(format!("{p}: the cloud copy changed meanwhile, next pass decides"));
                                return Ok(());
                            }
                        }
                        pr.update_content(&e.id, &dest)?
                    }
                    None => {
                        // облачный файл удалён, база помнит старый узел: заменяем новым
                        if let Some(b) = sd.base.get(p) {
                            ap.gone.push(b.node);
                        }
                        pr.create_file(name, &parent_id, &dest)?
                    }
                }
            };
            let mut item = item;
            item.head_rev_ms = rev_for(pr, &item)?;
            sd.cloud.insert(p.clone(), item);
            ap.sig.insert(p.clone(), l.clone());
            ap.touched.push(p.clone());
        }
        Step::TrashCloud => {
            let it = sd.cloud.get(p).ok_or("no cloud item")?.clone();
            if it.is_folder() {
                // папка уходит в корзину Drive вместе со всем внутри: только если внутри нет ничего,
                // что мы не убрали сами (например, файл, появившийся в облаке после последней синхронизации)
                let pre = format!("{p}/");
                let left = sd.cloud.keys().filter(|k| k.starts_with(&pre) && !ap.trashed_cloud.contains(*k)).count();
                if left > 0 {
                    skipped.push(format!("{p}: folder kept in the cloud: {left} item(s) inside were not deleted locally"));
                    return Ok(());
                }
            }
            pr.trash(&it.id)?;
            ap.trashed_cloud.insert(p.clone());
            ap.gone.push(sd.base.get(p).ok_or("no base")?.node);
        }
        Step::TrashLocal => {
            let is_dir = dest.symlink_metadata().map_or(false, |m| m.is_dir());
            if is_dir {
                // пустая папка уходит; если внутри осталось своё (ещё не синхронизированное), оставляем всё
                if let Err(e) = std::fs::remove_dir(&dest) {
                    skipped.push(format!("{p}: folder kept on disk ({e}): it still has local items not in the cloud"));
                    return Ok(());
                }
            } else {
                trash::delete(&dest).map_err(|e| e.to_string())?;
            }
            ap.gone.push(sd.base.get(p).ok_or("no base")?.node);
        }
        Step::Forget => {
            if let Some(b) = sd.base.get(p) {
                ap.gone.push(b.node);
            }
        }
    }
    Ok(())
}

/// База, кеш листинга, события и итог в отчёте.
#[allow(clippy::too_many_arguments)]
fn commit(cx: &Pass, conn: &mut Connection, sd: &Sides, jobs: &[Job], adopt: &[String], ap: Applied, skipped: Vec<String>, rep: &mut Report, mut evs: Vec<Ev>) -> Result<(), String> {
    let (o, live, link, t_now) = (cx.o, cx.live, cx.link, cx.t_now);
    let local_dir = link.local_dir.as_str();
    let cloud = &sd.cloud;
    let Applied { touched, gone, trashed_cloud, sig, errs, cdir, .. } = ap;
    if o.apply && o.policy == Policy::Ask && !live.is_paused() {
        for (p, a, steps) in jobs {
            if a.starts_with("Conflict") && !steps.is_empty() && !errs.iter().any(|x| x.starts_with(&format!("{p}: "))) {
                pending::clear(conn, link.id, p)?; // решение применено
            }
        }
    }
    if !gone.is_empty() {
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute_batch("PRAGMA defer_foreign_keys=ON;").map_err(|e| e.to_string())?;
        for id in &gone {
            tx.execute("DELETE FROM nodes WHERE id=?1", [id]).map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
    }
    let (local2, _links) = scan::scan(Path::new(local_dir)).map_err(|e| e.to_string())?;
    let mut need: BTreeSet<String> = BTreeSet::new();
    for p in &touched {
        let mut acc = String::new();
        for part in p.split('/') {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(part);
            need.insert(acc.clone());
        }
    }
    let rows: Vec<_> = need
        .iter()
        .filter_map(|p| Some((p.clone(), cloud.get(p)?, sig.get(p).or_else(|| local2.get(p))?)))
        .collect();
    state::record_in(conn, link.account_id, Some(link.id), &rows)?;
    // кеш листинга Drive отстаёт от наших изменений: вносим их сами (загрузки) и убираем убранное (с содержимым папок)
    for p in &touched {
        if let Some(it) = cloud.get(p) {
            cache::upsert(conn, link.account_id, it)?;
        }
    }
    let mut dead: Vec<String> = vec![];
    for p in &trashed_cloud {
        let pre = format!("{p}/");
        dead.extend(cloud.iter().filter(|(k, _)| *k == p || k.starts_with(&pre)).map(|(_, it)| it.id.clone()));
    }
    cache::forget(conn, link.account_id, &dead)?;
    rep.recorded = touched.len();
    rep.deleted = gone.len();
    rep.skipped = skipped;
    rep.errors = errs;
    if cdir.exists() {
        rep.conflict_dir = Some(cdir.display().to_string());
    }
    if adopt.len() > 20 {
        evs.push(Ev::new(t_now, &rep.link, "adopt", "", &format!("{} files already identical on both sides: nothing transferred", adopt.len()), "ok"));
    } else {
        for p in adopt {
            evs.push(Ev::new(t_now, &rep.link, "adopt", p, "identical on both sides: nothing transferred", "ok"));
        }
    }
    write_events(conn, live, link, std::mem::take(&mut rep.sym_events), evs)
}

/// Writes the pass events plus the symlink notices that are new for this link (a notice that was journalled on an
/// earlier pass and is still present adds nothing). Symlink state is updated only after the write worked; on a paused
/// pass it is only extended (skipped steps would look like vanished notices).
fn write_events(conn: &mut Connection, live: &Live, link: &Link, sym: Vec<(String, Ev)>, mut evs: Vec<Ev>) -> Result<(), String> {
    let mut current = BTreeSet::new();
    for (key, ev) in sym {
        if live.symlink_is_new(link, &key) {
            evs.push(ev);
        }
        current.insert(key);
    }
    events::add_many(conn, &events::compact(evs, 30).into_iter().map(|e| e.for_account(link.account_id)).collect::<Vec<_>>())?;
    // events are in the journal now: remember them whatever the pause says; a paused pass only adds keys
    live.symlink_commit(link, &current, live.is_paused());
    Ok(())
}

// ---- цикл по связям ----

#[derive(Default, Clone)]
pub struct CycleOpts {
    /// Только эта связь (путь на Диске).
    pub only: Option<String>,
    pub dry_run: bool,
    pub allow_deletes: bool,
    /// With `allow_deletes`: the confirmed number of deletions (`allow_max_deletes` in the API); more stops the link again.
    pub allow_max: Option<usize>,
    /// Only links of this account (`accounts.id`); `None`: all accounts.
    pub account: Option<i64>,
}

pub fn opts_from_settings(conn: &Connection, c: &CycleOpts) -> Result<Opts, String> {
    Ok(Opts {
        policy: match config::get(conn, "conflict")?.as_str() {
            "local" => Policy::KeepLocal,
            "ask" => Policy::Ask,
            _ => Policy::KeepCloud,
        },
        apply: !c.dry_run,
        allow_deletes: c.allow_deletes,
        allow_max: c.allow_max,
        quiet_ms: config::get(conn, "quiet-period")?.parse::<i64>().map_err(|e| e.to_string())? * 1000,
        doc_mode: config::get(conn, "docs-format")?,
        rules: config::rules(conn)?,
    })
}

/// Один проход по всем связям (или по одной). Без связей в сеть не ходит. Ошибка одной связи не мешает остальным:
/// она попадает в `Report.error`. Общая ошибка (вход, листинг Диска) возвращается как `Err`.
pub fn cycle(conn: &mut Connection, c: &CycleOpts, live: &Live) -> Result<Vec<Report>, String> {
    let _passes = live.pass_lock.lock().unwrap_or_else(|e| e.into_inner());
    live.begin();
    let r = cycle_inner(conn, c, live);
    live.end();
    r
}

fn cycle_inner(conn: &mut Connection, c: &CycleOpts, live: &Live) -> Result<Vec<Report>, String> {
    live.guards_retain(&all_links(conn)?);
    cycle_in(conn, c, live, &config::dir()?)
}

/// Every link row of every kind (folders, picked files, root files).
pub fn all_links(conn: &Connection) -> Result<Vec<config::Link>, String> {
    let mut all = config::links(conn)?;
    all.extend(config::pick_links(conn)?);
    all.extend(config::root_files_links(conn)?);
    Ok(all)
}

/// Links a pass works on. `only` is a Drive path (`/` is the root-files link), `account` narrows to one account.
fn select_links(conn: &Connection, c: &CycleOpts) -> Result<Vec<config::Link>, String> {
    let mut all = config::links(conn)?;
    all.extend(config::pick_links(conn)?); // отмеченные файлы папок идут после обычных связей
    if let Some(only) = &c.only {
        if only.trim() == config::ROOT_FILES {
            all = config::root_files_links(conn)?; // the root-files link, one per account
        } else {
            let only = config::normalize_drive_path(only)?;
            all.retain(|l| l.drive_path == only);
        }
    } else {
        all.extend(config::root_files_links(conn)?); // файлы корня идут последними
    }
    if let Some(acc) = c.account {
        all.retain(|l| l.account_id == acc);
    }
    if all.is_empty() && (c.only.is_some() || c.account.is_some()) {
        return Err(match &c.only {
            Some(only) => format!("no link for `{}`", only.trim()),
            None => format!("no links for account {}", c.account.unwrap_or(0)),
        });
    }
    Ok(all)
}

/// Same as `cycle_inner` but with an explicit config dir (lets tests avoid the process-wide env var).
fn cycle_in(conn: &mut Connection, c: &CycleOpts, live: &Live, dir: &std::path::Path) -> Result<Vec<Report>, String> {
    let all = select_links(conn, c)?;
    let mut out = vec![];
    let mut failed: Vec<(config::Account, String, Vec<config::Link>)> = vec![];
    let mut o: Option<Opts> = None;
    let mut succeeded = 0;
    for acc in config::accounts(conn)? {
        if !config::has_token_in(dir, acc.id) {
            continue; // нет входа в этот аккаунт
        }
        // The global pause and the per-account pause work independently; no network, account state untouched.
        if account_skipped(conn, acc.id, c.dry_run) {
            if c.only.is_some() && all.iter().any(|l| l.account_id == acc.id) {
                return Err(format!("account {} is paused", acc.id));
            }
            continue;
        }
        let links: Vec<config::Link> = all.iter().filter(|l| l.account_id == acc.id).cloned().collect();
        if links.is_empty() && (c.only.is_some() || c.dry_run) {
            continue;
        }
        if o.is_none() && !links.is_empty() {
            o = Some(opts_from_settings(conn, c)?);
        }
        match run_account(conn, c, live, &acc, &links, o.as_ref()) {
            Ok(mut r) => {
                succeeded += 1;
                out.append(&mut r);
                if !c.dry_run {
                    let _ = conn.execute("UPDATE accounts SET state='ok' WHERE id=?1", [acc.id]);
                }
            }
            Err(e) => {
                if !c.dry_run {
                    let st = if crate::auth::is_reauth_error(&e) { "needs_reauth" } else { "error" };
                    let _ = conn.execute("UPDATE accounts SET state=?2 WHERE id=?1", rusqlite::params![acc.id, st]);
                }
                failed.push((acc, e, links))
            }
        }
        if live.is_paused() && !c.dry_run {
            break;
        }
    }
    if succeeded == 0 && !failed.is_empty() {
        return Err(failed.remove(0).1); // единственный аккаунт (или все упали): общая ошибка, как и раньше
    }
    for (acc, e, links) in failed {
        if o.as_ref().map_or(false, |o| o.apply) {
            events::log_problem(conn, acc.id, &acc.label, &e);
        }
        for l in links {
            out.push(Report { link: l.drive_path.clone(), account: l.account_id, error: Some(e.clone()), ..Default::default() });
        }
    }
    Ok(out)
}

/// An account on pause is skipped by a real pass; a dry run changes nothing, so it still shows the plan.
fn account_skipped(conn: &Connection, acc_id: i64, dry_run: bool) -> bool {
    !dry_run && config::is_account_paused(conn, acc_id)
}

/// Проход по связям одного аккаунта. `Err`: сбой аккаунта целиком (вход, листинг облака); сбой связи попадает в её отчёт.
fn run_account(
    conn: &mut Connection,
    c: &CycleOpts,
    live: &Live,
    acc: &config::Account,
    links: &[config::Link],
    o: Option<&Opts>,
) -> Result<Vec<Report>, String> {
    live.phase("listing", "");
    let prov = crate::provider::open(conn, acc.id)?;
    let root = prov.root_id()?;
    let _ = config::put_raw(conn, &format!("drive_root.{}", acc.id), &root); // дерево в веб-интерфейсе строится по кешу без сети
    if config::default_account(conn).ok() == Some(acc.id) {
        let _ = config::put_raw(conn, "drive_root", &root);
    }
    let force_full = std::env::var_os("CULUMBUS_FULL").is_some();
    let (items, _how) = cache::refresh(conn, prov.as_ref(), acc.id, force_full && !links.is_empty())?;
    let Some(o) = o.filter(|_| !links.is_empty()) else { return Ok(vec![]) }; // связей нет: достаточно загрузить список облака
    let mut out = vec![];
    for l in links {
        if live.is_paused() && !c.dry_run {
            break;
        }
        out.push(match run_link(prov.as_ref(), conn, l, &items, &root, o, live) {
            Ok(r) => r,
            Err(e) => {
                if o.apply {
                    events::log_problem(conn, l.account_id, &l.drive_path, &e);
                }
                Report { link: l.drive_path.clone(), account: l.account_id, error: Some(e), ..Default::default() }
            }
        });
    }
    Ok(out)
}

/// Запоминает итог прохода в настройках: `culumbus status` показывает его и без демона.
pub fn record_pass(conn: &mut Connection, result: &Result<Vec<Report>, String>) {
    if let Err(e) = result {
        events::log_problem(conn, 0, "", e);
    }
    let v = match result {
        Ok(r) => json!({ "time": now(), "reports": r.iter().map(Report::to_json).collect::<Vec<_>>(), "error": null }),
        Err(e) => json!({ "time": now(), "reports": [], "error": e }),
    };
    let _ = config::put_raw(conn, "last_pass", &v.to_string());
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symlinked_paths_are_frozen_on_both_sides() {
        let m = |ks: &[&str]| ks.iter().map(|k| (k.to_string(), ())).collect::<HashMap<String, ()>>();
        let keys = |h: &HashMap<String, ()>| {
            let mut v: Vec<_> = h.keys().cloned().collect();
            v.sort();
            v
        };
        // a file replaced by a symlink: frozen in base and cloud, counted once
        let (mut b, mut c) = (m(&["f.txt", "g.txt"]), m(&["f.txt", "g.txt"]));
        assert_eq!(freeze_symlinked(&mut b, &mut c, &["f.txt".into()]), 1);
        assert_eq!((keys(&b), keys(&c)), (vec!["g.txt".to_string()], vec!["g.txt".to_string()]));
        // a directory replaced by a symlink: all descendants frozen; the prefix trap `ab` stays
        let all = ["a", "a/x", "a/y/z", "ab", "ab/q", "b/a"];
        let (mut b, mut c) = (m(&all), m(&["a", "a/x", "ab"]));
        assert_eq!(freeze_symlinked(&mut b, &mut c, &["a".into()]), 3);
        assert_eq!(keys(&b), ["ab", "ab/q", "b/a"]);
        assert_eq!(keys(&c), ["ab"]);
        // a foreign symlink that is neither synced nor under a synced path changes nothing
        let (mut b, mut c) = (m(&["a"]), m(&["a"]));
        assert_eq!(freeze_symlinked(&mut b, &mut c, &["other".into(), "other/deep".into()]), 0);
        assert_eq!((b.len(), c.len()), (1, 1));
        // nested symlink inside a synced directory freezes only its subtree
        let (mut b, mut c) = (m(&["d", "d/l", "d/l/k", "d/m"]), m(&["d", "d/l/k"]));
        assert_eq!(freeze_symlinked(&mut b, &mut c, &["d/l".into()]), 2);
        assert_eq!(keys(&b), ["d", "d/m"]);
        assert_eq!(keys(&c), ["d"]);
    }

    #[test]
    fn account_pause_skips_only_real_passes() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(crate::db::SCHEMA).unwrap();
        conn.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(2,'b','',0)", []).unwrap();
        assert!(!account_skipped(&conn, 2, false));
        config::set_paused(&conn, true).unwrap();
        assert!(!account_skipped(&conn, 2, false), "global pause is separate");
        config::set_paused(&conn, false).unwrap();
        config::set_account_paused(&conn, 2, true).unwrap();
        assert!(account_skipped(&conn, 2, false));
        assert!(!account_skipped(&conn, 2, true), "dry run still plans");
    }

    #[test]
    fn paused_account_is_skipped_by_the_cycle_and_keeps_its_state() {
        let d = tmp("paused-cycle");
        let cfg = d.join("cfg");
        let mut conn = state::open_db(&d.join("state.db").to_string_lossy()).unwrap();
        config::ensure_account(&conn, "t@example.com").unwrap();
        config::save_token_in(&cfg, 1, "x").unwrap();
        // The token exists, so a skip below can only be caused by the pause.
        assert!(config::has_token_in(&cfg, 1));
        let loc = d.join("loc");
        std::fs::create_dir_all(&loc).unwrap();
        config::add_link(&conn, 1, "sub", &loc.to_string_lossy()).unwrap();
        conn.execute("UPDATE accounts SET state='needs_reauth' WHERE id=1", []).unwrap();
        config::set_account_paused(&conn, 1, true).unwrap();
        let r = cycle_in(&mut conn, &CycleOpts::default(), &Live::default(), &cfg).unwrap();
        assert!(r.is_empty());
        let st: String = conn.query_row("SELECT state FROM accounts WHERE id=1", [], |r| r.get(0)).unwrap();
        assert_eq!(st, "needs_reauth");
        let only = CycleOpts { only: Some("sub".into()), ..Default::default() };
        assert!(cycle_in(&mut conn, &only, &Live::default(), &cfg).unwrap_err().contains("paused"));
    }

    #[test]
    fn select_links_by_account_and_root_files() {
        let d = tmp("select-links");
        let conn = state::open_db(&d.join("state.db").to_string_lossy()).unwrap();
        config::ensure_account(&conn, "a@example.com").unwrap();
        conn.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(2,'b@example.com','',0)", []).unwrap();
        for (acc, dir) in [(1, "l1"), (2, "l2")] {
            let loc = d.join(dir);
            std::fs::create_dir_all(&loc).unwrap();
            config::add_link(&conn, acc, "sub", &loc.to_string_lossy()).unwrap();
        }
        conn.execute("INSERT INTO links(drive_path,local_dir,pick,account_id,added_at) VALUES('/','/tmp/x1',0,1,0),('/','/tmp/x2',0,2,0)", []).unwrap();
        let ids = |c: &CycleOpts| select_links(&conn, c).map(|v| v.iter().map(|l| (l.account_id, l.drive_path.clone())).collect::<Vec<_>>());
        let sub = |a| CycleOpts { only: Some("sub".into()), account: a, ..Default::default() };
        assert_eq!(ids(&sub(None)).unwrap(), vec![(1, "sub".into()), (2, "sub".into())]);
        assert_eq!(ids(&sub(Some(2))).unwrap(), vec![(2, "sub".into())]);
        assert!(ids(&sub(Some(3))).is_err());
        let root = |a| CycleOpts { only: Some("/".into()), account: a, ..Default::default() };
        assert_eq!(ids(&root(Some(1))).unwrap(), vec![(1, "/".into())]);
        assert_eq!(ids(&root(None)).unwrap().len(), 2);
        let acc_only = CycleOpts { account: Some(2), ..Default::default() };
        assert_eq!(ids(&acc_only).unwrap(), vec![(2, "sub".into()), (2, "/".into())]);
        assert!(ids(&CycleOpts { account: Some(9), ..Default::default() }).is_err());
        assert_eq!(ids(&CycleOpts::default()).unwrap().len(), 4);
    }

    #[test]
    fn guard() {
        assert!(!guard_trips(0, 0));
        assert!(!guard_trips(2, 9), "малая база: 2 удаления не тревога");
        assert!(!guard_trips(5, 10), "до порога GUARD_MIN не срабатывает");
        assert!(guard_trips(6, 20), "больше 20% базы");
        assert!(!guard_trips(6, 30), "ровно 20% можно");
        assert!(guard_trips(101, 10_000), "больше 100 файлов");
        assert!(!guard_trips(100, 10_000));
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(human_size(5 * 1024 * 1024 * 1024), "5.0 GB");
    }

    #[test]
    fn report_text() {
        let mut r = Report { link: "a".into(), applied: true, ..Default::default() };
        assert_eq!(r.summary(), "a: up to date; applied: recorded 0, removed from base 0");
        r.counts.insert("Upload".into(), 2);
        r.counts.insert("Nothing".into(), 7);
        r.moves = 1;
        assert!(r.summary().starts_with("a: Upload 2, moves 1; applied"));
        r.guard = Some("x".into());
        assert_eq!(r.summary(), "a: stopped: x");
        assert!(!r.ok());
    }

    // ---- проход одной связи без сети (dry run): фиксирует план до и после рефакторинга `run_link` ----

    use crate::{rules::Rules, scan};
    use std::time::Duration;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("culumbus-sync-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn item(id: &str, name: &str, parent: &str, ms: i64, md5: &str, size: i64) -> drive::Item {
        drive::Item {
            id: id.into(),
            name: name.into(),
            mime: if md5.is_empty() { drive::FOLDER.into() } else { "text/plain".into() },
            parent: Some(parent.into()),
            modified_ms: ms,
            hash: (!md5.is_empty()).then(|| md5.to_string()),
            size: (!md5.is_empty()).then_some(size),
            version: None,
            trashed: false,
            head_rev_ms: None,
            path: None,
        }
    }

    /// Файл на диске с давним временем изменения (иначе его сочтут «ещё пишут»).
    fn put(dir: &std::path::Path, rel: &str, body: &str, secs: u64) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    }

    fn opts(policy: Policy, user_rules: &[String]) -> Opts {
        Opts { policy, apply: false, allow_deletes: false, allow_max: None, quiet_ms: 0, doc_mode: "office".into(), rules: Rules::build(user_rules, false).unwrap() }
    }

    /// Папка `sub` на Диске (id F, корень R) и связь с локальной папкой `loc`.
    fn setup(name: &str) -> (Connection, Link, std::path::PathBuf, Vec<drive::Item>) {
        let d = tmp(name);
        let conn = state::open_db(&d.join("state.db").to_string_lossy()).unwrap();
        let loc = d.join("loc");
        std::fs::create_dir_all(&loc).unwrap();
        config::ensure_account(&conn, "t@example.com").unwrap();
        let (link, _) = config::add_link(&conn, 1, "sub", &loc.to_string_lossy()).unwrap();
        (conn, link, loc, vec![item("F", "sub", "R", 1, "", 0)])
    }

    fn lines(r: &Report) -> String {
        r.lines.join("\n")
    }

    /// Drive stand-in: uploads succeed and come back like the real API answers (md5 of the body, a fresh modifiedTime).
    struct FakeDrive {
        next: std::cell::Cell<u32>,
        uploaded: std::cell::RefCell<Vec<drive::Item>>,
    }
    impl FakeDrive {
        fn answer(&self, id: String, name: &str, parent: &str, path: &Path) -> drive::Item {
            let body = std::fs::read(path).unwrap();
            let mut it = item(&id, name, parent, 50_000_000 + self.next.get() as i64 * 1000, "0123456789abcdef0123456789abcdef", body.len() as i64);
            it.mime = "application/vnd.openxmlformats-officedocument.wordprocessingml.document".into();
            it.version = Some(self.next.get() as i64);
            self.next.set(self.next.get() + 1);
            self.uploaded.borrow_mut().retain(|x| x.id != it.id);
            self.uploaded.borrow_mut().push(it.clone());
            it
        }
    }
    impl Provider for FakeDrive {
        fn kind(&self) -> &'static str { "google" }
        fn hash_kind(&self) -> crate::hash::HashKind { crate::hash::HashKind::Md5 }
        fn whoami(&self) -> Result<(String, String), String> { unimplemented!() }
        fn root_id(&self) -> Result<String, String> { unimplemented!() }
        fn start_token(&self) -> Result<String, String> { unimplemented!() }
        fn list_page(&self, _: Option<&str>) -> Result<(Vec<drive::Item>, Option<String>), String> { unimplemented!() }
        fn changes_page(&self, _: &str) -> Result<drive::Changes, String> { unimplemented!() }
        fn download(&self, _: &str, _: &mut dyn std::io::Write) -> Result<u64, String> { Err("download".into()) }
        fn export_mime(&self, _: &str, _: &str) -> Option<&'static str> { None }
        fn export(&self, _: &str, _: &str, _: &mut dyn std::io::Write) -> Result<u64, String> { unimplemented!() }
        fn head_revision_ms(&self, _: &str) -> Result<Option<i64>, String> { Ok(None) }
        fn create_folder(&self, _: &str, _: &str) -> Result<drive::Item, String> { unimplemented!() }
        fn create_file(&self, name: &str, parent: &str, path: &Path) -> Result<drive::Item, String> {
            Ok(self.answer(format!("new{}", self.next.get()), name, parent, path))
        }
        fn update_content(&self, id: &str, path: &Path) -> Result<drive::Item, String> {
            let cur = self.uploaded.borrow().iter().find(|x| x.id == id).cloned().ok_or("no such item")?;
            Ok(self.answer(id.to_string(), &cur.name, "F", path))
        }
        fn rename_move(&self, _: &str, _: &str, _: Option<&str>, _: Option<&str>) -> Result<drive::Item, String> { unimplemented!() }
        fn get_item(&self, id: &str) -> Result<drive::Item, String> {
            self.uploaded.borrow().iter().find(|x| x.id == id).cloned().ok_or("no such item".into())
        }
        fn trash(&self, _: &str) -> Result<(), String> { unimplemented!() }
    }

    /// After an upload the next passes must see the file as synced, not upload it again.
    #[test]
    fn an_uploaded_docx_is_not_uploaded_again() {
        let (mut conn, link, loc, mut items) = setup("reupload");
        put(&loc, "06_Learning/German/Victor AI Methodology.docx", "body body body", 1_000_000);
        items.push(item("D1", "06_Learning", "F", 1, "", 0));
        items.push(item("D2", "German", "D1", 1, "", 0));
        let fake = FakeDrive { next: std::cell::Cell::new(1), uploaded: Default::default() };
        let mut o = opts(Policy::KeepCloud, &[]);
        o.apply = true;
        let live = Live::default();
        for pass in 0..4 {
            let mut now_items = items.clone();
            now_items.extend(fake.uploaded.borrow().iter().cloned().map(|mut i| {
                i.parent = Some("D2".into());
                i
            }));
            let r = run_link(&fake, &mut conn, &link, &now_items, "R", &o, &live).unwrap();
            let up = r.counts.get("Upload").copied().unwrap_or(0);
            eprintln!("pass {pass}: {:?} errors={:?} lines={:?}", r.counts, r.errors, r.lines);
            assert_eq!(up, usize::from(pass == 0), "pass {pass}: {r:?}");
        }
    }

    fn passes(conn: &mut Connection, link: &Link, items: &[drive::Item], fake: &FakeDrive, n: usize) -> Vec<usize> {
        let mut o = opts(Policy::KeepCloud, &[]);
        o.apply = true;
        let live = Live::default();
        let mut out = vec![];
        for _ in 0..n {
            let mut now_items = items.to_vec();
            now_items.extend(fake.uploaded.borrow().iter().cloned().map(|mut i| {
                i.parent = Some("D2".into());
                i
            }));
            let r = run_link(fake, conn, link, &now_items, "R", &o, &live).unwrap();
            eprintln!("{:?} errors={:?} lines={:?}", r.counts, r.errors, r.lines);
            out.push(r.counts.get("Upload").copied().unwrap_or(0));
        }
        out
    }

    #[test]
    fn a_picked_docx_is_not_uploaded_again() {
        let (mut conn, _l, _loc, mut items) = setup("reupload-pick");
        conn.execute("DELETE FROM links", []).unwrap();
        items.push(item("D1", "06_Learning", "F", 1, "", 0));
        items.push(item("D2", "German", "D1", 1, "", 0));
        let d = tmp("reupload-pick-dir");
        let pdir = d.join("german");
        put(&pdir, "Victor AI Methodology.docx", "body body body", 1_000_000);
        let link = config::add_pick(&conn, 1, "sub/06_Learning/German", &pdir.to_string_lossy(), "Victor AI Methodology.docx").unwrap();
        let fake = FakeDrive { next: std::cell::Cell::new(1), uploaded: Default::default() };
        assert_eq!(passes(&mut conn, &link, &items, &fake, 4), [1, 0, 0, 0]);
    }

    #[test]
    fn an_edited_synced_docx_is_uploaded_once() {
        let (mut conn, link, loc, mut items) = setup("reupload-edit");
        items.push(item("D1", "06_Learning", "F", 1, "", 0));
        items.push(item("D2", "German", "D1", 1, "", 0));
        put(&loc, "06_Learning/German/V.docx", "v1", 1_000_000);
        let fake = FakeDrive { next: std::cell::Cell::new(1), uploaded: Default::default() };
        assert_eq!(passes(&mut conn, &link, &items, &fake, 2), [1, 0]);
        put(&loc, "06_Learning/German/V.docx", "version two", 1_000_100);
        assert_eq!(passes(&mut conn, &link, &items, &fake, 3), [1, 0, 0]);
    }

    #[test]
    fn dry_run_new_files_on_both_sides() {
        let (mut conn, link, loc, mut items) = setup("new");
        put(&loc, "up.txt", "abc", 1_000_000);
        items.push(item("c1", "down.txt", "F", 5_000, "900150983cd24fb0d6963f7d28e17f72", 3));
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &[]), &Live::default()).unwrap();
        assert_eq!(r.counts.get("Upload"), Some(&1), "{r:?}");
        assert_eq!(r.counts.get("Download"), Some(&1), "{r:?}");
        let l = lines(&r);
        assert!(l.contains("Upload up.txt -> [Upload]"), "{l}");
        assert!(l.contains("Download down.txt -> [Download]"), "{l}");
        assert!(r.ok() && !r.applied && r.hot == 0 && r.skipped.is_empty(), "{r:?}");
    }

    #[test]
    fn dry_run_fresh_file_is_hot() {
        let (mut conn, link, loc, items) = setup("hot");
        std::fs::write(loc.join("now.txt"), "x").unwrap();
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &[]), &Live::default()).unwrap();
        assert_eq!(r.hot, 1, "{r:?}");
        assert!(r.skipped.iter().any(|s| s.contains("now.txt") && s.contains("being written")), "{r:?}");
        assert!(lines(&r).contains("Upload now.txt -> skip"), "{r:?}");
    }

    #[test]
    fn dry_run_adopts_identical_files() {
        let (mut conn, link, loc, mut items) = setup("adopt");
        put(&loc, "same.txt", "hello", 1_000_000);
        items.push(item("c1", "same.txt", "F", 5_000, "5d41402abc4b2a76b9719d911017c592", 5));
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &[]), &Live::default()).unwrap();
        assert_eq!(r.adopted, 1, "{r:?}");
        assert!(lines(&r).contains("Adopt same.txt (same content)"), "{r:?}");
        assert!(r.counts.is_empty(), "{r:?}");
    }

    #[test]
    fn dry_run_ignored_and_excluded_paths_do_not_take_part() {
        let (mut conn, link, loc, mut items) = setup("skip");
        put(&loc, "a.skip", "1", 1_000_000);
        put(&loc, "ex/inner.txt", "2", 1_000_000);
        items.push(item("c1", "b.skip", "F", 5_000, "c4ca4238a0b923820dcc509a6f75849b", 1));
        config::add_exclusion(&conn, &link, "ex").unwrap();
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &["*.skip".to_string()]), &Live::default()).unwrap();
        assert_eq!(r.ignored, 2, "{r:?}");
        assert!(r.counts.is_empty() && r.lines.is_empty(), "{r:?}");
    }

    #[test]
    fn dry_run_missing_local_folder_is_an_error() {
        let (mut conn, link, loc, items) = setup("missing");
        std::fs::remove_dir_all(&loc).unwrap();
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &[]), &Live::default()).unwrap();
        assert_eq!(r.missing.as_deref(), Some("local"), "{r:?}");
        assert!(r.counts.is_empty() && r.error.is_none() && !r.ok(), "{r:?}");
    }

    #[test]
    fn dry_run_unknown_drive_folder_is_an_error() {
        let (mut conn, mut link, _loc, items) = setup("nofolder");
        link.drive_path = "other".into();
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &[]), &Live::default()).unwrap();
        assert_eq!(r.missing.as_deref(), Some("cloud"), "{r:?}");
        assert!(r.counts.is_empty() && r.error.is_none(), "{r:?}");
    }

    #[test]
    fn classify_missing_covers_every_case() {
        assert_eq!(classify_missing(false, false), Some("both"));
        assert_eq!(classify_missing(false, true), Some("local"));
        assert_eq!(classify_missing(true, false), Some("cloud"));
        assert_eq!(classify_missing(true, true), None);
    }

    #[test]
    fn folder_gone_on_both_sides_is_reported_as_both() {
        let (mut conn, link, loc, _items) = setup("gone-both");
        std::fs::remove_dir_all(&loc).unwrap();
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &[], "R", &opts(Policy::KeepCloud, &[]), &Live::default()).unwrap();
        assert_eq!(r.missing.as_deref(), Some("both"), "{r:?}");
        assert_eq!(r.to_json()["missing"], "both");
        assert!(r.summary().contains("waiting for your decision"), "{}", r.summary());
    }

    /// A synced file, then a folder disappears: a real (applying) pass must delete nothing, journal the question once
    /// and keep the base, so answering "restore" can download everything again.
    #[test]
    fn missing_folder_pass_deletes_nothing_and_journals_once() {
        for case in ["local", "cloud", "both"] {
            let (mut conn, link, loc, mut items) = setup(&format!("gone-{case}"));
            put(&loc, "keep.txt", "one", 1_000_000);
            let it = item("c1", "keep.txt", "F", 2_000, "f97c5d29941bfb1b2fdab0874906ab82", 3);
            let (local, _) = scan::scan(&loc).unwrap();
            state::record_in(&mut conn, 1, Some(link.id), &[("keep.txt".to_string(), &it, &local["keep.txt"])]).unwrap();
            items.push(it);
            let before = state::load_base_in(&conn, Some(link.id)).unwrap().len();
            assert!(before > 0);
            if case != "cloud" {
                std::fs::remove_dir_all(&loc).unwrap();
            }
            if case != "local" {
                items.clear(); // the Drive folder is gone
            }
            let mut o = opts(Policy::KeepCloud, &[]);
            o.apply = true;
            let live = Live::default();
            let p = crate::provider::Google::new(String::new());
            for _ in 0..3 {
                let r = run_link(&p, &mut conn, &link, &items, "R", &o, &live).unwrap();
                assert_eq!(r.missing.as_deref(), Some(case), "{r:?}");
                assert!(r.counts.is_empty() && r.deleted == 0 && r.error.is_none(), "{r:?}");
            }
            assert_eq!(state::load_base_in(&conn, Some(link.id)).unwrap().len(), before, "{case}: base untouched");
            if case == "cloud" {
                assert!(loc.join("keep.txt").exists(), "local file untouched");
            }
            let evs = events::list(&conn, &events::Filter::default(), 50).unwrap();
            let n = evs.iter().filter(|(_, e)| e.kind == "missing").count();
            assert_eq!(n, 1, "{case}: one journal event for three passes: {evs:?}");
            assert_eq!(live.missing_json().len(), 1);
            assert_eq!(live.missing_json()[0]["missing"], case);
            // the folders are back: the question goes away
            if case != "cloud" {
                std::fs::create_dir_all(&loc).unwrap();
            }
            if case == "local" {
                // base is still there, local is empty: the planner would see deletions, so this is what `restore` must prevent
            } else {
                items = vec![item("F", "sub", "R", 1, "", 0)];
                let r = run_link(&p, &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &[]), &live).unwrap();
                assert!(r.missing.is_none(), "{r:?}");
            }
        }
    }

    #[test]
    fn a_stale_guard_is_dropped_when_the_link_turns_into_a_folder_question() {
        let (mut conn, link, loc, items) = setup("guard-vs-missing");
        let live = Live::default();
        live.guard_commit(&link, "9 deletions planned against 20 synced items");
        assert_eq!(live.guards_json().len(), 1);
        std::fs::remove_dir_all(&loc).unwrap();
        let mut o = opts(Policy::KeepCloud, &[]);
        o.apply = true;
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &o, &live).unwrap();
        assert_eq!(r.missing.as_deref(), Some("local"));
        assert!(live.guards_json().is_empty(), "no \"allow deletions\" next to the folder question");
        let ts = live.missing_json()[0]["ts"].clone();
        run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &o, &live).unwrap();
        assert_eq!(live.missing_json()[0]["ts"], ts, "the generation is stable while the question stays the same");
    }

    /// "Download again": with the base forgotten and the folder re-created the pass downloads and never trashes the cloud copy;
    /// without forgetting, the same empty folder would plan a cloud deletion.
    #[test]
    fn restore_after_missing_local_downloads_instead_of_deleting() {
        let (mut conn, link, loc, mut items) = setup("restore");
        put(&loc, "keep.txt", "one", 1_000_000);
        let it = item("c1", "keep.txt", "F", 2_000, "f97c5d29941bfb1b2fdab0874906ab82", 3);
        let (local, _) = scan::scan(&loc).unwrap();
        state::record_in(&mut conn, 1, Some(link.id), &[("keep.txt".to_string(), &it, &local["keep.txt"])]).unwrap();
        items.push(it);
        std::fs::remove_dir_all(&loc).unwrap();
        std::fs::create_dir_all(&loc).unwrap();
        let p = crate::provider::Google::new(String::new());
        let r = run_link(&p, &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &[]), &Live::default()).unwrap();
        assert!(r.counts.keys().any(|k| k.contains("Trash") || k.contains("Delete")), "the empty folder alone looks like a deletion: {r:?}");
        assert!(state::forget_link(&mut conn, link.id).unwrap() > 0);
        let r = run_link(&p, &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &[]), &Live::default()).unwrap();
        assert_eq!(r.counts.get("Download"), Some(&1), "{r:?}");
        assert!(!r.counts.keys().any(|k| k.contains("Trash") || k.contains("Delete")), "{r:?}");
    }

    /// Файл синхронизирован (в базе), затем правлен с обеих сторон.
    fn edited_both_sides(name: &str) -> (Connection, Link, Vec<drive::Item>) {
        let (mut conn, link, loc, mut items) = setup(name);
        put(&loc, "c.txt", "one", 1_000_000);
        let it = item("c1", "c.txt", "F", 2_000, "f97c5d29941bfb1b2fdab0874906ab82", 3);
        let (local, _) = scan::scan(&loc).unwrap();
        state::record_in(&mut conn, 1, Some(link.id), &[("c.txt".to_string(), &it, &local["c.txt"])]).unwrap_or_else(|e| {
            config::ensure_account(&conn, "t@example.com").unwrap();
            let (local, _) = scan::scan(&loc).unwrap();
            state::record_in(&mut conn, 1, Some(link.id), &[("c.txt".to_string(), &it, &local["c.txt"])]).expect(&e)
        });
        put(&loc, "c.txt", "local edit", 1_100_000);
        items.push(item("c1", "c.txt", "F", 9_000, "ffffffffffffffffffffffffffffffff", 5));
        (conn, link, items)
    }

    #[test]
    fn dry_run_conflict_waits_when_policy_is_ask() {
        let (mut conn, link, items) = edited_both_sides("ask");
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &opts(Policy::Ask, &[]), &Live::default()).unwrap();
        assert_eq!(r.counts.get("Conflict(LocalEditCloudEdit)"), Some(&1), "{r:?}");
        assert!(lines(&r).contains("Conflict(LocalEditCloudEdit) c.txt -> skip"), "{r:?}");
        assert!(r.skipped.iter().any(|s| s.contains("policy Ask")), "{r:?}");
        assert_eq!(r.pending, 0, "dry run does not record anything");
    }

    #[test]
    fn dry_run_conflict_follows_policy() {
        let (mut conn, link, items) = edited_both_sides("cloudwins");
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &[]), &Live::default()).unwrap();
        let l = lines(&r);
        assert!(l.contains("Conflict(LocalEditCloudEdit) c.txt -> ["), "{l}");
        assert!(l.contains("SaveLocal") && l.contains("Download"), "{l}");
    }

    #[test]
    fn confirmed_number_limits_the_permission() {
        let (mut conn, link, loc, items) = setup("allowmax");
        config::ensure_account(&conn, "t@example.com").unwrap();
        let cloud: Vec<drive::Item> = (0..10).map(|i| item(&format!("c{i}"), &format!("f{i}.txt"), "F", 2_000, "5d41402abc4b2a76b9719d911017c592", 5)).collect();
        for i in 0..10 {
            put(&loc, &format!("f{i}.txt"), "hello", 1_000_000);
        }
        let (local, _) = scan::scan(&loc).unwrap();
        let rows: Vec<(String, &drive::Item, &scan::Local)> = (0..10).map(|i| (format!("f{i}.txt"), &cloud[i], &local[&format!("f{i}.txt")])).collect();
        state::record_in(&mut conn, 1, Some(link.id), &rows).unwrap();
        let g = crate::provider::Google::new(String::new());
        let run = |conn: &mut Connection, allow: bool, max: Option<usize>| {
            let o = Opts { allow_deletes: allow, allow_max: max, ..opts(Policy::KeepCloud, &[]) };
            run_link(&g, conn, &link, &items, "R", &o, &Live::default()).unwrap()
        };
        assert!(run(&mut conn, true, Some(5)).guard.is_some(), "10 planned, 5 confirmed: stopped again");
        assert!(run(&mut conn, true, Some(9)).guard.is_some());
        assert!(run(&mut conn, true, Some(10)).guard.is_none(), "exactly the confirmed number passes");
        assert!(run(&mut conn, true, None).guard.is_none(), "no number: as before (CLI --allow-deletes)");
        assert!(run(&mut conn, false, Some(100)).guard.is_some(), "a number alone allows nothing");
    }

    #[test]
    fn dry_run_mass_deletion_trips_the_guard() {
        let (mut conn, link, loc, items) = setup("guard");
        config::ensure_account(&conn, "t@example.com").unwrap();
        let cloud: Vec<drive::Item> = (0..10).map(|i| item(&format!("c{i}"), &format!("f{i}.txt"), "F", 2_000, "5d41402abc4b2a76b9719d911017c592", 5)).collect();
        for i in 0..10 {
            put(&loc, &format!("f{i}.txt"), "hello", 1_000_000);
        }
        let (local, _) = scan::scan(&loc).unwrap();
        let rows: Vec<(String, &drive::Item, &scan::Local)> = (0..10).map(|i| (format!("f{i}.txt"), &cloud[i], &local[&format!("f{i}.txt")])).collect();
        state::record_in(&mut conn, 1, Some(link.id), &rows).unwrap();
        // в облаке файлов больше нет, на диске лежат без изменений: план «убрать с диска» ×10
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &opts(Policy::KeepCloud, &[]), &Live::default()).unwrap();
        assert!(r.guard.as_deref().unwrap_or("").starts_with("10 deletions planned against 10 synced items"), "{r:?}");
        assert!(!r.ok());
    }

    #[test]
    fn repeated_guard_pass_logs_one_event() {
        let (mut conn, link, loc, items) = setup("guardonce");
        config::ensure_account(&conn, "t@example.com").unwrap();
        let cloud: Vec<drive::Item> = (0..10).map(|i| item(&format!("c{i}"), &format!("f{i}.txt"), "F", 2_000, "5d41402abc4b2a76b9719d911017c592", 5)).collect();
        for i in 0..10 {
            put(&loc, &format!("f{i}.txt"), "hello", 1_000_000);
        }
        let (local, _) = scan::scan(&loc).unwrap();
        let rows: Vec<(String, &drive::Item, &scan::Local)> = (0..10).map(|i| (format!("f{i}.txt"), &cloud[i], &local[&format!("f{i}.txt")])).collect();
        state::record_in(&mut conn, 1, Some(link.id), &rows).unwrap();
        let o = Opts { apply: true, ..opts(Policy::KeepCloud, &[]) };
        let live = Live::default();
        let g = crate::provider::Google::new(String::new());
        let guards = |c: &Connection| -> i64 { c.query_row("SELECT COUNT(*) FROM events WHERE kind='guard'", [], |r| r.get(0)).unwrap() };
        for _ in 0..3 {
            let r = run_link(&g, &mut conn, &link, &items, "R", &o, &live).unwrap();
            assert!(r.guard.is_some(), "{r:?}");
        }
        assert_eq!(guards(&conn), 1, "same stop is logged once");
        let cur = live.guards_json();
        assert_eq!(cur.len(), 1);
        assert_eq!((cur[0]["account"].as_i64(), cur[0]["link"].as_str(), cur[0]["dels"].as_i64()), (Some(link.account_id), Some(link.drive_path.as_str()), Some(10)));
        // the cloud has everything again: nothing to delete, the stop is lifted
        let full: Vec<drive::Item> = items.iter().cloned().chain(cloud.iter().cloned()).collect();
        let r = run_link(&g, &mut conn, &link, &full, "R", &o, &live).unwrap();
        assert!(r.guard.is_none(), "{r:?}");
        assert!(live.guards_json().is_empty());
        // stopped again: a new stop is a new event
        run_link(&g, &mut conn, &link, &items, "R", &o, &live).unwrap();
        assert_eq!(guards(&conn), 2);
    }

    /// Base + cloud know `f.txt`; on disk it is replaced by a symlink (or restored). Returns what the test needs.
    fn symlink_setup(name: &str) -> (Connection, Link, std::path::PathBuf, Vec<drive::Item>) {
        let (mut conn, link, loc, mut items) = setup(name);
        put(&loc, "f.txt", "hello", 1_000_000);
        let it = item("c1", "f.txt", "F", 1_000, "5d41402abc4b2a76b9719d911017c592", 5);
        let (local, _) = scan::scan(&loc).unwrap();
        state::record_in(&mut conn, 1, Some(link.id), &[("f.txt".to_string(), &it, &local["f.txt"])]).unwrap();
        items.push(it);
        (conn, link, loc, items)
    }

    fn to_symlink(loc: &std::path::Path) {
        let target = loc.parent().unwrap().join("outside.txt");
        std::fs::write(&target, "x").unwrap();
        std::fs::remove_file(loc.join("f.txt")).unwrap();
        std::os::unix::fs::symlink(&target, loc.join("f.txt")).unwrap();
    }

    fn sym_events(c: &Connection) -> i64 {
        c.query_row("SELECT COUNT(*) FROM events WHERE kind='symlink'", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn symlink_notice_is_journalled_once_per_appearance() {
        let (mut conn, link, loc, items) = symlink_setup("symonce");
        let live = Live::default();
        let g = crate::provider::Google::new(String::new());
        to_symlink(&loc);
        for _ in 0..3 {
            let r = run_link(&g, &mut conn, &link, &items, "R", &apply_opts(), &live).unwrap();
            assert_eq!(r.symlinks, 1, "{r:?}");
        }
        assert_eq!(sym_events(&conn), 1, "three passes, one event");
        // the symlink goes away: the notice is forgotten
        std::fs::remove_file(loc.join("f.txt")).unwrap();
        put(&loc, "f.txt", "hello", 1_000_000);
        let r = run_link(&g, &mut conn, &link, &items, "R", &apply_opts(), &live).unwrap();
        assert_eq!(r.symlinks, 0, "{r:?}");
        assert_eq!(sym_events(&conn), 1);
        // it comes back: a new event
        to_symlink(&loc);
        run_link(&g, &mut conn, &link, &items, "R", &apply_opts(), &live).unwrap();
        assert_eq!(sym_events(&conn), 2, "reappeared symlink is journalled again");
        run_link(&g, &mut conn, &link, &items, "R", &apply_opts(), &live).unwrap();
        assert_eq!(sym_events(&conn), 2);
    }

    #[test]
    fn symlink_notice_state_is_per_link_and_committed_explicitly() {
        let live = Live::default();
        let l = |id, dir: &str| config::Link { id, account_id: 1, drive_path: "/A".into(), local_dir: dir.into(), pick: false };
        let a = l(5, "/d/A");
        assert!(live.symlink_is_new(&a, "f|frozen"));
        assert!(live.symlink_is_new(&a, "f|frozen"), "nothing remembered before the commit");
        live.symlink_commit(&a, &["f|frozen".to_string()].into_iter().collect(), false);
        assert!(!live.symlink_is_new(&a, "f|frozen"));
        assert!(live.symlink_is_new(&a, "g|frozen"));
        assert!(live.symlink_is_new(&l(6, "/d/A"), "f|frozen"), "re-created link");
        live.guards_retain(&[l(5, "/d/B")]);
        assert!(live.symlink_is_new(&a, "f|frozen"), "changed folder drops the state");
    }

    #[test]
    fn pending_decision_of_a_frozen_path_waits_for_the_symlink_to_go() {
        let (mut conn, link, loc, items) = symlink_setup("symheld");
        let live = Live::default();
        let g = crate::provider::Google::new(String::new());
        let ask = Opts { policy: Policy::Ask, ..apply_opts() };
        pending::upsert(&conn, link.id, "f.txt", "LocalEditCloudEdit", 100, None, None).unwrap();
        pending::set_choice(&conn, link.id, "f.txt", "local").unwrap();
        to_symlink(&loc);
        for _ in 0..2 {
            run_link(&g, &mut conn, &link, &items, "R", &ask, &live).unwrap();
            assert_eq!(pending::choice(&conn, link.id, "f.txt").as_deref(), Some("local"), "decision kept while frozen");
        }
        assert!(std::fs::symlink_metadata(loc.join("f.txt")).unwrap().file_type().is_symlink(), "symlink untouched");
        // symlink gone, file equal to the base: no conflict any more, the stale row is cleaned as before
        std::fs::remove_file(loc.join("f.txt")).unwrap();
        put(&loc, "f.txt", "hello", 1_000_000);
        run_link(&g, &mut conn, &link, &items, "R", &ask, &live).unwrap();
        assert_eq!(pending::choice(&conn, link.id, "f.txt"), None);
    }

    #[test]
    fn pause_after_gather_does_not_duplicate_symlink_events() {
        let (mut conn, link, _loc, _items) = symlink_setup("sympause");
        let live = Live::default();
        let ev = || Ev::new(1, &link.drive_path, "symlink", "f.txt", "x", "warn");
        live.set_paused(true); // paused after the notices were collected, before they are written
        write_events(&mut conn, &live, &link, vec![("f.txt|frozen".into(), ev())], vec![]).unwrap();
        assert_eq!(sym_events(&conn), 1);
        live.set_paused(false);
        write_events(&mut conn, &live, &link, vec![("f.txt|frozen".into(), ev())], vec![]).unwrap();
        assert_eq!(sym_events(&conn), 1, "already journalled: not written again after resume");
        // a paused pass that skipped the notice does not make it look new
        live.set_paused(true);
        write_events(&mut conn, &live, &link, vec![], vec![]).unwrap();
        live.set_paused(false);
        write_events(&mut conn, &live, &link, vec![("f.txt|frozen".into(), ev())], vec![]).unwrap();
        assert_eq!(sym_events(&conn), 1);
    }

    #[test]
    fn guard_state_tracks_text_identity_and_commit() {
        let live = Live::default();
        let l = |id, dir: &str| config::Link { id, account_id: 1, drive_path: "/A".into(), local_dir: dir.into(), pick: false };
        let a = l(5, "/d/A");
        assert!(live.guard_is_new(&a, "7 deletions planned"));
        assert!(live.guard_is_new(&a, "7 deletions planned"), "nothing is remembered before the commit (failed journal write)");
        live.guard_commit(&a, "7 deletions planned");
        assert!(!live.guard_is_new(&a, "7 deletions planned"));
        assert!(live.guard_is_new(&a, "9 deletions planned"), "changed text");
        assert!(live.guard_is_new(&l(6, "/d/A"), "7 deletions planned"), "re-created link");
        assert!(live.guard_is_new(&l(5, "/d/B"), "7 deletions planned"), "another folder");
        // removed / changed links drop their stop
        live.guards_retain(&[l(5, "/d/B")]);
        assert!(live.guards_json().is_empty());
        live.guard_commit(&a, "7 deletions planned");
        live.guards_retain(&[a.clone(), config::Link { account_id: 2, ..l(9, "/d/Z") }]);
        assert_eq!(live.guards_json().len(), 1);
        live.guard_clear(1, "/A");
        assert!(live.guards_json().is_empty());
    }

    // ---- проход с записью, но без сети: только шаги, которым сеть не нужна ----

    fn apply_opts() -> Opts {
        // копии конфликтов и данные: во временный каталог, а не в домашний (на поток, без изменения окружения процесса)
        let d = std::env::temp_dir().join(format!("culumbus-sync-data-{}", std::process::id()));
        config::TEST_DATA_DIR.with(|c| *c.borrow_mut() = Some(d));
        Opts { apply: true, ..opts(Policy::KeepCloud, &[]) }
    }

    fn node_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn apply_forgets_what_vanished_on_both_sides() {
        let (mut conn, link, loc, items) = setup("forget");
        config::ensure_account(&conn, "t@example.com").unwrap();
        put(&loc, "gone.txt", "hello", 1_000_000);
        let it = item("c1", "gone.txt", "F", 2_000, "5d41402abc4b2a76b9719d911017c592", 5);
        let (local, _) = scan::scan(&loc).unwrap();
        state::record_in(&mut conn, 1, Some(link.id), &[("gone.txt".to_string(), &it, &local["gone.txt"])]).unwrap();
        std::fs::remove_file(loc.join("gone.txt")).unwrap();
        assert_eq!(node_count(&conn), 1);
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &apply_opts(), &Live::default()).unwrap();
        assert!(r.ok() && r.applied, "{r:?}");
        assert_eq!((r.recorded, r.deleted), (0, 1), "{r:?}");
        assert_eq!(node_count(&conn), 0);
    }

    #[test]
    fn apply_adopts_identical_files_into_the_base() {
        let (mut conn, link, loc, mut items) = setup("adoptapply");
        config::ensure_account(&conn, "t@example.com").unwrap();
        put(&loc, "same.txt", "hello", 1_000_000);
        items.push(item("c1", "same.txt", "F", 5_000, "5d41402abc4b2a76b9719d911017c592", 5));
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &apply_opts(), &Live::default()).unwrap();
        assert!(r.ok(), "{r:?}");
        assert_eq!((r.adopted, r.recorded, r.deleted), (1, 1, 0), "{r:?}");
        let base = state::load_base_in(&conn, Some(link.id)).unwrap();
        assert!(base.contains_key("same.txt"));
        assert_eq!(base["same.txt"].cl_id, "c1");
        let ev: i64 = conn.query_row("SELECT COUNT(*) FROM events WHERE kind='adopt'", [], |r| r.get(0)).unwrap();
        assert_eq!(ev, 1);
        // второй проход: всё совпадает, делать нечего
        let r2 = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &apply_opts(), &Live::default()).unwrap();
        assert!(r2.counts.keys().all(|k| k == "Nothing"), "{r2:?}");
        assert_eq!((r2.recorded, r2.deleted), (0, 0));
    }

    #[test]
    fn apply_removes_an_empty_folder_deleted_in_the_cloud() {
        let (mut conn, link, loc, items) = setup("rmdir");
        config::ensure_account(&conn, "t@example.com").unwrap();
        std::fs::create_dir_all(loc.join("d")).unwrap();
        let folder = item("d1", "d", "F", 2_000, "", 0);
        let (local, _) = scan::scan(&loc).unwrap();
        state::record_in(&mut conn, 1, Some(link.id), &[("d".to_string(), &folder, &local["d"])]).unwrap();
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &apply_opts(), &Live::default()).unwrap();
        assert!(r.ok(), "{r:?}");
        assert!(!loc.join("d").exists());
        assert_eq!(r.deleted, 1, "{r:?}");
        assert_eq!(node_count(&conn), 0);
    }

    #[test]
    fn apply_keeps_a_folder_that_still_has_local_content() {
        let (mut conn, link, loc, items) = setup("keepdir");
        config::ensure_account(&conn, "t@example.com").unwrap();
        std::fs::create_dir_all(loc.join("d")).unwrap();
        let folder = item("d1", "d", "F", 2_000, "", 0);
        let (local, _) = scan::scan(&loc).unwrap();
        state::record_in(&mut conn, 1, Some(link.id), &[("d".to_string(), &folder, &local["d"])]).unwrap();
        put(&loc, "d/new.txt", "x", 1_000_000); // ещё не выгружен: папку убирать нельзя
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &apply_opts(), &Live::default()).unwrap();
        assert!(loc.join("d/new.txt").exists());
        assert!(r.skipped.iter().any(|s| s.contains("folder kept on disk")), "{r:?}");
    }

    #[test]
    fn apply_pause_leaves_the_rest_for_the_next_pass() {
        let (mut conn, link, loc, items) = setup("pause");
        put(&loc, "a.txt", "1", 1_000_000);
        put(&loc, "b.txt", "2", 1_000_000);
        let live = Live::new(true);
        let r = run_link(&crate::provider::Google::new(String::new()), &mut conn, &link, &items, "R", &apply_opts(), &live).unwrap();
        assert!(r.ok(), "{r:?}");
        assert!(r.skipped.iter().any(|s| s.starts_with("paused: 2 action(s) left")), "{r:?}");
        assert_eq!((r.recorded, r.deleted), (0, 0));
    }
    #[cfg(unix)]
    #[test]
    fn cloud_move_through_symlink_is_refused_per_path() {
        let base = std::env::temp_dir().join(format!("culumbus-mv-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, out) = (base.join("root"), base.join("out"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::os::unix::fs::symlink(&out, root.join("dl")).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let mv = |from: &str, to: &str| state::Move { side: state::MoveSide::Cloud, from: from.into(), to: to.into(), node: 1 };
        let rd = root.to_string_lossy().into_owned();
        assert!(check_cloud_move(&rd, &mv("a.txt", "b.txt")).is_ok());
        assert!(check_cloud_move(&rd, &mv("a.txt", "dl/b.txt")).is_err());
        assert!(check_cloud_move(&rd, &mv("dl/a.txt", "b.txt")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

}
