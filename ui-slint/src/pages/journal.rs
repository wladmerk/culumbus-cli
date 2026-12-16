//! Journal page: pure state (no Slint, network or threads), mirrors web/js/05-journal.js.
use crate::model::apply::Request;
use crate::model::conflicts::{copy_key, find_copy, resolve_body, restore_body, Conflicts};
use crate::model::status::fmt_size;
use crate::model::log::{fmt_ago, kind_text, Event, Page};

/// Page size used by the web UI (`JPAGE`).
const PAGE: usize = 50;

#[derive(Default)]
pub struct JournalState {
    pub events: Vec<Event>,
    pub next: Option<i64>,
    pub problems_only: bool,
    pub account: i64,
    pub notice: String,
    pub conflicts: Conflicts,
    pub result: String,
    pub conflict_note: String,
    /// A "load more" request is in flight (guards against double clicks).
    pub loading_more: bool,
    /// Request generation: bumped on filter/account/clear, replies of older generations are dropped.
    pub gen: u64,
    /// The user has appended older pages; auto refresh must not replace the list then.
    pub loaded_more: bool,
    /// Auto refresh saw newer events than the list shows (only set while `loaded_more`).
    pub has_new: bool,
    /// Ticks (250 ms) left until `conflict_note` is cleared.
    pub note_ticks: u32,
}

/// How a log reply is applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LogMode { Replace, Append, Auto }

/// Ticks (250 ms) a conflict note stays visible (~8 s).
const NOTE_TICKS: u32 = 32;

/// One display row. `level`: 0 ok, 1 warning, 2 error.
#[derive(Clone, Debug, PartialEq)]
pub struct UiEvent {
    pub text: String,
    pub detail: String,
    pub who: String,
    pub ago: String,
    pub level: i32,
}

/// Shown when the clicked row is no longer in the current data.
const STALE: &str = "Список обновился, повторите";

/// One conflict waiting for a choice.
#[derive(Clone, Debug, PartialEq)]
pub struct UiConflict { pub path: String, pub info: String }

/// One saved copy of a losing side.
#[derive(Clone, Debug, PartialEq)]
pub struct UiCopy { pub key: String, pub when: String, pub path: String, pub side: String, pub size: String, pub restorable: bool }

/// Maps the daemon's level string ("ok" | "warn" | "error") to a number; unknown is 0.
fn level_num(l: &str) -> i32 {
    match l { "warn" => 1, "error" => 2, _ => 0 }
}

impl JournalState {
    /// Starts a fresh load for `account`; the problems filter is kept.
    pub fn reset(&mut self, account: i64) {
        self.events.clear();
        self.next = None;
        self.account = account;
        self.notice = "Загрузка…".into();
        self.invalidate();
        self.conflict_note.clear();
    }

    /// Drops in-flight replies and the "loaded more" state (new generation).
    pub fn invalidate(&mut self) {
        self.gen += 1;
        self.loading_more = false;
        self.loaded_more = false;
        self.has_new = false;
    }

    /// Is a reply for (`account`, `gen`) still wanted?
    pub fn is_current(&self, account: i64, gen: u64) -> bool { self.account == account && self.gen == gen }

    /// Starts "load more": returns the query, or None when there is no cursor or a request is already running.
    pub fn begin_more(&mut self) -> Option<String> {
        if self.loading_more || self.next.is_none() { return None; }
        self.loading_more = true;
        Some(self.log_query(self.next))
    }

    /// Applies a log reply; returns false (nothing changed) when it is stale.
    pub fn apply_reply(&mut self, account: i64, gen: u64, mode: LogMode, res: Result<Page, String>) -> bool {
        if !self.is_current(account, gen) { return false; }
        // an auto refresh must not race a running "more": it would replace the list under the cursor
        if mode == LogMode::Auto && self.loading_more { return false; }
        if mode == LogMode::Append { self.loading_more = false; }
        match res {
            Err(e) => self.notice = format!("Не удалось загрузить журнал: {e}"),
            Ok(page) => match mode {
                LogMode::Append => { self.apply_page(page, true); self.loaded_more = true; }
                LogMode::Auto if self.loaded_more => {
                    let newest = page.events.first().map_or(0, |e| e.id);
                    self.has_new = newest > self.events.first().map_or(0, |e| e.id);
                }
                _ => { self.apply_page(page, false); self.loaded_more = false; self.has_new = false; }
            },
        }
        true
    }

    /// One 250 ms tick; true when the conflict note has just expired.
    pub fn tick_note(&mut self) -> bool {
        if self.note_ticks == 0 { return false; }
        self.note_ticks -= 1;
        if self.note_ticks == 0 && !self.conflict_note.is_empty() { self.conflict_note.clear(); return true; }
        false
    }

    /// Query for `/api/log`. Like the web UI, `account` is sent only when non-zero (0 = all accounts).
    pub fn log_query(&self, before: Option<i64>) -> String {
        let mut q = format!("/api/log?limit={PAGE}");
        if self.account != 0 { q.push_str(&format!("&account={}", self.account)); }
        if self.problems_only { q.push_str("&problems=1"); }
        if let Some(id) = before { q.push_str(&format!("&before={id}")); }
        q
    }

    pub fn apply_page(&mut self, page: Page, append: bool) {
        if append { self.events.extend(page.events); } else { self.events = page.events; }
        self.next = page.next;
        self.notice.clear();
    }

    /// Flips the problems filter, drops the list and returns the query for the reload.
    pub fn toggle_problems(&mut self) -> String {
        self.problems_only = !self.problems_only;
        self.invalidate();
        self.events.clear();
        self.next = None;
        self.log_query(None)
    }

    pub fn has_more(&self) -> bool { self.next.is_some() }

    pub fn rows(&self, now: i64) -> Vec<UiEvent> {
        self.events.iter().map(|e| {
            let text = if e.path.is_empty() { kind_text(&e.kind) } else { format!("{} {}", kind_text(&e.kind), e.path) };
            UiEvent { text, detail: e.detail.clone(), who: e.link.clone(), ago: fmt_ago(e.ts, now), level: level_num(&e.level) }
        }).collect()
    }

    pub fn apply_conflicts(&mut self, c: Conflicts) { self.conflicts = c; }

    pub fn conflicts_query() -> &'static str { "/api/conflicts" }

    pub fn set_note(&mut self, s: &str) { self.conflict_note = s.to_string(); self.note_ticks = NOTE_TICKS; }

    pub fn conflict_rows(&self) -> Vec<UiConflict> {
        self.conflicts.pending.iter().map(|p| {
            let info = if p.local_size > 0 && p.cloud_size > 0 {
                format!("компьютер {} · облако {}", fmt_size(p.local_size), fmt_size(p.cloud_size))
            } else { p.kind.clone() };
            UiConflict { path: p.drive_path.clone(), info }
        }).collect()
    }

    pub fn copy_rows(&self, now: i64) -> Vec<UiCopy> {
        self.conflicts.copies.iter().map(|c| {
            // `ts` is Unix seconds, or a text label of the pass.
            let when = match c.ts.parse::<i64>() { Ok(n) => fmt_ago(n, now), Err(_) => c.ts.clone() };
            let side = if c.side == "local" { "компьютер" } else { "облако" };
            UiCopy { key: copy_key(c), when, path: c.path.clone(), side: side.into(), size: fmt_size(c.size), restorable: c.restorable }
        }).collect()
    }

    pub fn resolve_request(&self, path: &str, choice: &str) -> Result<Request, String> {
        if !matches!(choice, "local" | "cloud" | "both") { return Err(format!("Неизвестный выбор: {choice}")); }
        if !self.conflicts.pending.iter().any(|p| p.drive_path == path) { return Err(STALE.into()); }
        Ok(Request { path: "/api/conflicts/resolve".into(), body: resolve_body(path, choice), label: path.into() })
    }

    pub fn restore_request(&self, key: &str) -> Result<Request, String> {
        let c = find_copy(&self.conflicts.copies, key).ok_or(STALE)?;
        if !c.restorable { return Err("Эту копию нельзя восстановить".into()); }
        Ok(Request { path: "/api/conflicts/restore".into(), body: restore_body(c)?, label: c.path.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(id: i64, ts: i64, kind: &str, path: &str, level: &str) -> Event {
        Event { id, ts, link: "L1".into(), kind: kind.into(), path: path.into(), level: level.into(), ..Default::default() }
    }

    #[test]
    fn query_filters_and_before() {
        let mut s = JournalState::default();
        assert_eq!(s.log_query(None), "/api/log?limit=50");
        s.account = 2;
        s.problems_only = true;
        assert_eq!(s.log_query(None), "/api/log?limit=50&account=2&problems=1");
        assert_eq!(s.log_query(Some(7)), "/api/log?limit=50&account=2&problems=1&before=7");
    }

    #[test]
    fn apply_page_replace_and_append() {
        let mut s = JournalState::default();
        s.notice = "Загрузка…".into();
        s.apply_page(Page { events: vec![ev(3, 0, "download", "a", "ok")], next: Some(3) }, false);
        assert_eq!(s.events.len(), 1);
        assert!(s.notice.is_empty() && s.has_more());
        s.apply_page(Page { events: vec![ev(2, 0, "upload", "b", "ok")], next: None }, true);
        assert_eq!(s.events.len(), 2);
        assert!(!s.has_more());
        s.apply_page(Page { events: vec![], next: None }, false);
        assert!(s.events.is_empty());
    }

    #[test]
    fn toggle_problems_clears_and_queries() {
        let mut s = JournalState::default();
        s.events.push(ev(1, 0, "error", "", "error"));
        let q = s.toggle_problems();
        assert!(q.contains("problems=1") && s.events.is_empty() && s.problems_only);
        assert!(!s.toggle_problems().contains("problems=1"));
    }

    #[test]
    fn rows_levels_and_time() {
        let mut s = JournalState::default();
        let mut e2 = ev(1, 900_000, "error", "", "error");
        e2.detail = "boom".into();
        s.events = vec![ev(2, 999_000, "download", "a.txt", "warn"), e2, ev(3, 0, "x", "", "weird")];
        let r = s.rows(1_000_000);
        assert_eq!(r[0], UiEvent { text: "Скачано a.txt".into(), detail: String::new(), who: "L1".into(), ago: "16 мин".into(), level: 1 });
        assert_eq!((r[1].text.as_str(), r[1].detail.as_str(), r[1].ago.as_str(), r[1].level), ("Ошибка", "boom", "вчера", 2));
        assert_eq!(r[2].level, 0);
    }

    #[test]
    fn reset_keeps_problems_only() {
        let mut s = JournalState { problems_only: true, next: Some(1), ..Default::default() };
        s.events.push(ev(1, 0, "download", "a", "ok"));
        s.reset(4);
        assert!(s.problems_only && s.events.is_empty() && s.next.is_none());
        assert_eq!((s.account, s.notice.as_str()), (4, "Загрузка…"));
    }

    fn page(ids: &[i64], next: Option<i64>) -> Page {
        Page { events: ids.iter().map(|&i| ev(i, 0, "download", "a", "ok")).collect(), next }
    }

    #[test]
    fn more_is_guarded_and_stale_replies_dropped() {
        let mut s = JournalState::default();
        s.reset(1);
        assert!(s.begin_more().is_none(), "no cursor");
        let g = s.gen;
        assert!(s.apply_reply(1, g, LogMode::Replace, Ok(page(&[9, 8], Some(8)))));
        assert!(s.begin_more().is_some());
        assert!(s.begin_more().is_none(), "second click while loading");
        assert!(s.apply_reply(1, g, LogMode::Append, Err("x".into())));
        assert!(s.begin_more().is_some(), "flag cleared after an error");
        // filter change: the old reply is stale and the flag is reset
        s.toggle_problems();
        assert!(!s.is_current(1, g) && !s.loading_more);
        assert!(!s.apply_reply(1, g, LogMode::Replace, Ok(page(&[1], None))));
        assert!(s.events.is_empty());
        assert!(!s.is_current(2, s.gen));
    }

    #[test]
    fn auto_refresh_keeps_loaded_rows() {
        let mut s = JournalState::default();
        s.reset(1);
        let g = s.gen;
        s.apply_reply(1, g, LogMode::Replace, Ok(page(&[9, 8], Some(8))));
        // not loaded more yet: auto replaces
        s.apply_reply(1, g, LogMode::Auto, Ok(page(&[10, 9], Some(9))));
        assert_eq!(s.events[0].id, 10);
        s.begin_more();
        assert!(!s.apply_reply(1, g, LogMode::Auto, Ok(page(&[11], None))), "auto ignored while more runs");
        s.apply_reply(1, g, LogMode::Append, Ok(page(&[8, 7], None)));
        assert_eq!(s.events.len(), 4);
        s.apply_reply(1, g, LogMode::Auto, Ok(page(&[10, 9], Some(9))));
        assert!(!s.has_new && s.events.len() == 4);
        s.apply_reply(1, g, LogMode::Auto, Ok(page(&[11, 10], Some(10))));
        assert!(s.has_new && s.events.len() == 4);
        s.apply_reply(1, g, LogMode::Replace, Ok(page(&[11, 10], Some(10))));
        assert!(!s.has_new && !s.loaded_more && s.events.len() == 2);
    }

    #[test]
    fn note_expires_and_resets() {
        let mut s = JournalState::default();
        s.set_note("ok");
        for _ in 0..NOTE_TICKS - 1 { assert!(!s.tick_note()); }
        assert!(s.tick_note() && s.conflict_note.is_empty());
        assert!(!s.tick_note());
        s.set_note("again");
        s.reset(3);
        assert!(s.conflict_note.is_empty());
    }

    fn sample() -> JournalState {
        use crate::model::conflicts::{Copy, Pending};
        let mut s = JournalState::default();
        s.apply_conflicts(Conflicts {
            pending: vec![
                Pending { drive_path: "a.txt".into(), kind: "both".into(), local_size: 2048, cloud_size: 1024 },
                Pending { drive_path: "b.txt".into(), kind: "deleted".into(), local_size: 0, cloud_size: 5 },
            ],
            copies: vec![
                Copy { ts: "999000".into(), side: "local".into(), path: "z".into(), size: 0, restorable: false },
                Copy { ts: "pass-1".into(), side: "cloud".into(), path: "y".into(), size: 1536, restorable: true },
            ],
        });
        s
    }

    #[test]
    fn conflict_and_copy_rows() {
        let s = sample();
        let r = s.conflict_rows();
        assert_eq!(r[0].info, format!("компьютер {} · облако {}", fmt_size(2048), fmt_size(1024)));
        assert_eq!(r[1].info, "deleted");
        let c = s.copy_rows(1_000_000);
        assert_eq!((c[0].when.as_str(), c[0].side.as_str(), c[0].restorable), ("16 мин", "компьютер", false));
        assert_eq!((c[1].when.as_str(), c[1].side.as_str(), c[1].size.as_str(), c[1].restorable), ("pass-1", "облако", fmt_size(1536).as_str(), true));
    }

    #[test]
    fn real_daemon_reply_gives_rows() {
        use crate::model::conflicts::parse_conflicts;
        // Trimmed copy of a real `GET /api/conflicts` reply (extra keys included on purpose).
        let v: serde_json::Value = serde_json::from_str(r#"{"copies":[
            {"dir":"/x/local","path":"Report.docx","restorable":true,"side":"local","size":1400,"ts":1797378722},
            {"dir":"/x/cloud","path":"Notes.txt","restorable":true,"side":"cloud","size":0,"ts":1797378722}],
            "dir":"/x","ok":true,"pending":[{"choice":null,"cloud_modified":1797380522,"cloud_size":14336,
            "detected_at":1797379922,"drive_path":"2.Thema/Plan.xlsx","kind":"both_changed","link":"2.Thema",
            "local_mtime":1797380522,"local_size":12288,"path":"Plan.xlsx"}]}"#).unwrap();
        let c = parse_conflicts(&v);
        assert_eq!((c.pending.len(), c.copies.len()), (1, 2));
        let mut s = JournalState::default();
        s.apply_conflicts(c);
        assert_eq!(s.conflict_rows().len(), 1);
        let r = s.copy_rows(1_797_379_000);
        assert_eq!(r.len(), 2);
        assert!(r[0].restorable && !r[1].restorable, "0 B copy is not restorable");
    }

    #[test]
    fn resolve_and_restore_requests() {
        let s = sample();
        let r = s.resolve_request("a.txt", "local").unwrap();
        assert_eq!((r.path.as_str(), r.body), ("/api/conflicts/resolve", resolve_body("a.txt", "local")));
        assert_eq!(s.resolve_request("a.txt", "both").unwrap().body, resolve_body("a.txt", "both"));
        assert!(s.resolve_request("a.txt", "none").is_err());
        assert_eq!(s.resolve_request("gone.txt", "local").unwrap_err(), "Список обновился, повторите");
        // a copy with a text label cannot be restored (no numeric ts)
        let k1 = copy_key(&s.conflicts.copies[1]);
        assert!(s.restore_request(&k1).is_err());
        let mut s = s;
        s.conflicts.copies[1].ts = "1700000000".into();
        let k1 = copy_key(&s.conflicts.copies[1]);
        let r = s.restore_request(&k1).unwrap();
        assert_eq!((r.path.as_str(), r.body), ("/api/conflicts/restore", restore_body(&s.conflicts.copies[1]).unwrap()));
        assert_eq!(s.restore_request(&copy_key(&s.conflicts.copies[0])).unwrap_err(), "Эту копию нельзя восстановить");
        assert_eq!(s.restore_request("no|such|key").unwrap_err(), "Список обновился, повторите");
        assert_eq!(JournalState::conflicts_query(), "/api/conflicts");
        s.set_note("x");
        assert_eq!(s.conflict_note, "x");
    }
}
