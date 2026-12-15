//! Journal page: pure state (no Slint, network or threads), mirrors web/js/05-journal.js.
use crate::model::conflicts::Conflicts;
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
}

/// One display row. `level`: 0 ok, 1 warning, 2 error.
#[derive(Clone, Debug, PartialEq)]
pub struct UiEvent {
    pub text: String,
    pub detail: String,
    pub who: String,
    pub ago: String,
    pub level: i32,
}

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
}
