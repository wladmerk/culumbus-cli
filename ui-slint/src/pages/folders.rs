//! Folders page: loads one level of the Drive tree, retrying while the daemon's Drive list is still loading.
use crate::api::Api;
use crate::model::plural::plural_ru;
use crate::model::status::fmt_size;
use crate::model::files::{files_query, parse_files, FileRow};
use crate::model::tree::{parse_children, Children, RootFiles};
use std::time::Duration;

/// The daemon answers 503 with a "...is loading..." text while it reads the Drive list.
/// `Api::get` keeps the response body in the error string (`map_err`), so the retry works.
pub fn is_loading_error(e: &str) -> bool {
    e.to_lowercase().contains("loading")
}

// Same unescaped set as `pct` in model/fs.rs (private there, so copied here).
fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Daemon / transport error of a tree or files load -> text for the user (no raw HTTP).
pub fn load_error_text(e: &str) -> String {
    let low = e.to_lowercase();
    if is_loading_error(e) {
        "Список Drive ещё загружается. Повторите через минуту.".into()
    } else if crate::api::is_auth_error(e) {
        "Служба не приняла окно. Закройте и откройте окно заново.".into()
    } else if low.contains("connection") || low.contains("os error") || low.contains("transport") || low.contains("timed out") || low.contains("timeout") || low.contains("not running") {
        "Нет связи с демоном culumbus. Запустите службу: systemctl --user start culumbus".into()
    } else if e.starts_with("http status:") {
        format!("Служба ответила ошибкой ({}). Повторите.", e.trim_start_matches("http status:").trim())
    } else {
        format!("Не удалось загрузить: {e}")
    }
}

pub fn tree_query(account: i64, path: &str) -> String {
    format!("/api/tree?files=1&account={account}&path={}", pct(path))
}

/// Calls `get` with the tree query; a "loading" error is retried up to `retries` times, others fail at once.
pub fn fetch_children<G: Fn(&str) -> Result<serde_json::Value, String>>(get: G, account: i64, path: &str, retries: u32, wait: Duration) -> Result<Children, String> {
    let query = tree_query(account, path);
    let mut left = retries;
    loop {
        match get(&query) {
            Ok(v) => return Ok(parse_children(&v)),
            Err(e) if is_loading_error(&e) && left > 0 => {
                left -= 1;
                std::thread::sleep(wait);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Same retry rule as the web page: 20 tries, 1.5 s apart.
pub fn load_kids(api: &Api, account: i64, path: &str) -> Result<Children, String> {
    fetch_children(|q| api.get(q), account, path, 20, Duration::from_millis(1500))
}

/// Loads the files of one folder (`GET /api/tree?...&files=1`).
pub fn load_files(api: &Api, account: i64, path: &str) -> Result<Vec<FileRow>, String> {
    api.get(&files_query(path, account)).map(|v| parse_files(&v))
}

/// Line under the tree after a file pick request; `all` = select-all / clear-all of a folder.
pub fn files_result_text(all: bool, on: bool, res: &Result<serde_json::Value, String>) -> String {
    match res {
        Err(e) => root_error_text(e),
        Ok(_) if !all => String::new(),
        Ok(_) if !on => "Отметки сняты: файлы на компьютере и в Drive остались как есть".into(),
        Ok(v) => format!("Отмечено файлов: {}", v["picked"].as_i64().unwrap_or(0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    fn one_child() -> serde_json::Value { json!({"root": "/h/Dropbox", "children": [{"name": "A", "path": "A", "folder": true}]}) }

    #[test]
    fn success_parses_one_child() {
        let c = fetch_children(|_| Ok(one_child()), 1, "", 2, Duration::ZERO).unwrap();
        assert_eq!(c.nodes.len(), 1);
        assert_eq!(c.nodes[0].path, "A");
        assert_eq!(c.root, "/h/Dropbox");
    }

    #[test]
    fn two_loading_errors_then_success() {
        let n = Cell::new(0);
        let r = fetch_children(|_| { n.set(n.get() + 1); if n.get() <= 2 { Err("loading".into()) } else { Ok(one_child()) } }, 1, "", 5, Duration::ZERO);
        assert!(r.is_ok());
        assert_eq!(n.get(), 3);
    }

    #[test]
    fn loading_on_every_call_fails_after_retries() {
        let n = Cell::new(0);
        let r = fetch_children(|_| { n.set(n.get() + 1); Err("loading".into()) }, 1, "", 2, Duration::ZERO);
        assert!(r.is_err());
        assert_eq!(n.get(), 3);
    }

    #[test]
    fn other_error_is_not_retried() {
        let n = Cell::new(0);
        let r = fetch_children(|_| { n.set(n.get() + 1); Err("http status: 500".into()) }, 1, "", 5, Duration::ZERO);
        assert_eq!(r, Err("http status: 500".to_string()));
        assert_eq!(n.get(), 1);
    }

    #[test]
    fn loading_answer_shows_text_not_empty_page() {
        let mut s = FoldersState::default();
        s.reset(1);
        s.apply_loaded("", Ok(Children { loading: true, listed: Some(23000), ..Default::default() }));
        assert!(s.loading && !s.notice_err);
        assert!(s.notice.starts_with("Загружаю список папок Google Drive…") && s.notice.contains("23000 элементов"), "{}", s.notice);
        assert!(!s.root_files_visible() || s.root_files.is_none());
        // no number known: no brackets
        s.apply_loaded("", Ok(Children { loading: true, ..Default::default() }));
        assert_eq!(s.notice, "Загружаю список папок Google Drive…");
        // finished: the notice is gone, the tree is final
        s.apply_loaded("", Ok(Children { nodes: vec![], ..Default::default() }));
        assert!(!s.loading && s.notice.is_empty());
    }

    #[test]
    fn root_files_hidden_while_loading() {
        let mut s = FoldersState::default();
        s.reset(1);
        s.apply_loaded("", Ok(Children { loading: true, root_files: Some(RootFiles::default()), ..Default::default() }));
        assert!(!s.root_files_visible());
        s.apply_loaded("", Ok(Children { root_files: Some(RootFiles::default()), ..Default::default() }));
        assert!(s.root_files_visible());
    }

    #[test]
    fn loading_503_becomes_loading_state() {
        let mut s = FoldersState::default();
        s.reset(1);
        s.apply_loaded("", Err("503: the Drive list is loading".into()));
        assert!(s.loading && !s.notice_err && s.notice.starts_with("Загружаю"));
        s.apply_loaded("", Err("http status: 500".into()));
        assert!(s.notice_err, "other errors stay errors");
    }

    #[test]
    fn poll_every_three_seconds_once() {
        let mut s = FoldersState::default();
        s.reset(1);
        s.apply_loaded("", Ok(Children { loading: true, ..Default::default() })); // answer arrived: nothing in flight
        let mut t = 0;
        let fired: Vec<bool> = (0..POLL_TICKS).map(|_| s.poll_due(true, &mut t)).collect();
        assert_eq!(fired.iter().filter(|f| **f).count(), 1);
        assert!(fired[POLL_TICKS as usize - 1]);
        // the request is in flight: no second one however long it takes
        assert!((0..50).all(|_| !s.poll_due(true, &mut t)));
        s.apply_loaded("", Ok(Children { loading: true, ..Default::default() }));
        assert!((0..POLL_TICKS).map(|_| s.poll_due(true, &mut t)).any(|f| f));
    }

    #[test]
    fn no_poll_off_page_without_account_or_when_done() {
        let mut s = FoldersState::default();
        let mut t = 0;
        assert!((0..40).all(|_| !s.poll_due(true, &mut t)), "no account");
        s.reset(1);
        s.apply_loaded("", Ok(Children { loading: true, ..Default::default() }));
        assert!((0..40).all(|_| !s.poll_due(false, &mut t)), "page left");
        assert_eq!(t, 0);
        s.apply_loaded("", Ok(Children::default()));
        assert!((0..40).all(|_| !s.poll_due(true, &mut t)), "listing done");
    }

    #[test]
    fn query_encodes_space_and_cyrillic_keeps_slash() {
        assert_eq!(tree_query(2, "A B/ф"), "/api/tree?files=1&account=2&path=A%20B/%D1%84");
    }
}

use crate::model::apply::{adds_ready, Request};
use crate::model::pending::{Ops, Pending};
use crate::model::rows::{build_rows, UiRow};
use crate::model::tree::TreeState;

/// Pure page state of the folders screen (no Slint, threads or network).
#[derive(Default)]
pub struct FoldersState {
    pub tree: TreeState,
    pub pending: Pending,
    pub account: i64,
    pub busy: bool,
    pub notice: String,
    /// The notice is a root load error (shows "Повторить"), not the loading line.
    pub notice_err: bool,
    pub root: String,
    pub disk_free: Option<i64>,
    pub root_files: Option<RootFiles>,
    /// A root-files / account-folder request is in flight (independent of `busy`, which is Apply).
    pub root_busy: bool,
    /// Token of the root request that holds `root_busy`; only its own answer releases the flag.
    pub root_token: u64,
    /// Folders whose files are being loaded now (no duplicate requests).
    pub files_inflight: std::collections::HashSet<String>,
    /// Folders whose files must be loaded once more when the running load ends (a pick changed them).
    pub files_reload: std::collections::HashSet<String>,
    /// Folder whose files are refreshed after a pick; `busy` is held until they arrive.
    pub awaiting: Option<String>,
    /// Session generation: bumped by `reset` and `refresh_all`; answers of older generations are dropped.
    pub gen: u64,
    /// The daemon is still loading the Drive list for the first time: the empty tree is not final.
    pub loading: bool,
    /// Items of the listing received so far (shown in the loading line).
    pub listed: Option<i64>,
    /// A root load is running (the first one or a poll): no second request meanwhile.
    pub poll_inflight: bool,
}

/// Page text while the first Drive listing runs: "Загружаю список папок Google Drive… (23 000 элементов)".
pub fn loading_text(listed: Option<i64>) -> String {
    match listed {
        Some(n) if n > 0 => format!("Загружаю список папок Google Drive… ({} {})", n, plural_ru(n, "элемент", "элемента", "элементов")),
        _ => "Загружаю список папок Google Drive…".into(),
    }
}

/// Window ticks (250 ms) between two polls of the root while the listing runs: 3 s.
pub const POLL_TICKS: u32 = 12;

/// What to do with an answer of a files load.
#[derive(Debug, PartialEq)]
pub enum FilesStep { Stale, Reload, Apply }

impl FoldersState {
    /// Clears everything and switches to `account`; the caller then loads the root.
    pub fn reset(&mut self, account: i64) {
        let limit = self.tree.default_limit; // debug override survives the account switch
        // root_token moves on, so answers of requests sent before the switch can never match again
        // the caller starts the first root load, so a poll must not start a second one
        *self = FoldersState { account, gen: self.gen + 1, root_token: self.root_token + 1, notice: "Загрузка…".into(), poll_inflight: true, ..Default::default() };
        self.tree.default_limit = limit;
    }

    /// Back to the blank "no account" state (account 0, nothing loaded); stale answers are dropped by the new generation.
    pub fn clear(&mut self) {
        let limit = self.tree.default_limit;
        *self = FoldersState { gen: self.gen + 1, root_token: self.root_token + 1, ..Default::default() };
        self.tree.default_limit = limit;
    }

    /// Starts a root request: sets `root_busy`, returns the token its answer must carry.
    pub fn begin_root(&mut self) -> u64 {
        self.root_token += 1;
        self.root_busy = true;
        self.root_token
    }

    /// The answer of the root request `token` arrived: true = it is ours (busy released), false = stale, ignore it.
    pub fn finish_root(&mut self, token: u64) -> bool {
        if token != self.root_token { return false; }
        self.root_busy = false;
        true
    }

    /// Applies the result of loading the children of `parent`.
    /// An error of a reload of an already shown listing is returned (for the result line) instead of
    /// replacing the tree with a notice. A first load error of the root becomes the page notice (with retry),
    /// of a nested folder a retry row inside that folder.
    pub fn apply_loaded(&mut self, parent: &str, result: Result<Children, String>) -> Option<String> {
        if parent.is_empty() { self.poll_inflight = false; }
        match result {
            Ok(c) => {
                self.tree.apply_children(parent, &c);
                if parent.is_empty() {
                    self.root = c.root.clone(); self.disk_free = c.disk_free; self.root_files = c.root_files.clone();
                    self.loading = c.loading && c.nodes.is_empty();
                    self.listed = c.listed;
                    self.notice = if self.loading { loading_text(self.listed) } else { String::new() };
                    self.notice_err = false;
                }
            }
            Err(e) if self.tree.kids.contains_key(parent) => return Some(load_error_text(&e)),
            // the daemon has no list yet (503 "loading"): wait and ask again instead of showing an error
            Err(e) if parent.is_empty() && is_loading_error(&e) => { self.loading = true; self.listed = None; self.notice = loading_text(None); self.notice_err = false; }
            Err(e) if parent.is_empty() => { self.notice = load_error_text(&e); self.notice_err = true; }
            Err(e) => { self.tree.kids_err.insert(parent.to_string(), load_error_text(&e)); }
        }
        None
    }

    /// One window tick: true when the root must be requested again now (listing still running, page open,
    /// 3 s since the last poll, no root load in flight). `ticks` is the caller's counter; it restarts when idle.
    pub fn poll_due(&mut self, on_page: bool, ticks: &mut u32) -> bool {
        if !(on_page && self.account != 0 && self.loading) { *ticks = 0; return false; }
        *ticks += 1;
        if *ticks >= POLL_TICKS && !self.poll_inflight {
            *ticks = 0;
            self.poll_inflight = true;
            return true;
        }
        false
    }

    /// The root-files card shows a count only when it is final.
    pub fn root_files_visible(&self) -> bool {
        self.root_files.is_some() && !self.loading
    }

    /// Retry of a failed children load: clears the error (the row shows "Загрузка…" again); true = start the load.
    pub fn retry_kids(&mut self, path: &str) -> bool {
        if path.is_empty() {
            if !self.notice_err { return false; }
            self.notice = "Загрузка…".into();
            self.notice_err = false;
            true
        } else {
            self.tree.kids_err.remove(path).is_some()
        }
    }

    /// Retry of a failed files load: true = start the load now.
    pub fn retry_files(&mut self, path: &str) -> bool {
        self.tree.files_err.remove(path).is_some() && self.reload_files(path)
    }

    /// The files load of `path` failed: the error row appears inside the folder.
    pub fn files_failed(&mut self, path: &str, e: &str) {
        self.tree.files_err.insert(path.to_string(), load_error_text(e));
    }

    pub fn rows(&self) -> Vec<UiRow> {
        build_rows(&self.tree, &self.pending, self.busy)
    }

    /// Flips expansion; returns the path to load when it is now open and has no children yet.
    pub fn on_toggle_open(&mut self, path: &str) -> Option<String> {
        let open = self.tree.toggle_open(path);
        (open && self.tree.needs_load(path)).then(|| path.to_string())
    }

    /// True (and marks it in flight) when the open folder `path` still needs its files loaded.
    pub fn want_files(&mut self, path: &str) -> bool {
        self.tree.needs_files(path) && self.files_inflight.insert(path.to_string())
    }

    /// A pick changed the files of `path`: true when a load must start now; otherwise the running one
    /// is flagged for a repeat (`finish_files` answers `Reload`).
    pub fn reload_files(&mut self, path: &str) -> bool {
        if self.files_inflight.insert(path.to_string()) { true } else { self.files_reload.insert(path.to_string()); false }
    }

    /// Bookkeeping when the files answer of generation `gen` for `path` arrives.
    pub fn finish_files(&mut self, gen: u64, path: &str) -> FilesStep {
        if gen != self.gen { return FilesStep::Stale; }
        if self.files_reload.remove(path) { return FilesStep::Reload; } // stays in flight
        self.files_inflight.remove(path);
        FilesStep::Apply
    }

    /// After the files of `path` arrived (or failed): releases `busy` held for a pick.
    pub fn release_pick(&mut self, path: &str) {
        if self.awaiting.as_deref() == Some(path) { self.awaiting = None; self.busy = false; }
    }

    pub fn on_toggle_check(&mut self, path: &str) {
        let Some(node) = self.tree.nodes.get(path).cloned() else { return };
        if !self.pending.is_disabled(&self.tree, &node, self.busy) {
            self.pending.toggle(&self.tree, &node);
        }
    }

    pub fn pending_count(&self) -> usize {
        self.pending.changes.len()
    }

    pub fn ops(&self) -> Ops {
        self.pending.classify(&self.tree)
    }

    /// Apply is possible when idle, something changed, and every added folder can be linked.
    pub fn can_apply(&self) -> bool {
        !self.busy && !self.root_busy && self.pending_count() > 0 && adds_ready(&self.ops(), &self.pending, &self.root)
    }

    /// True when Apply is blocked only because the account folder is not set and some added folder needs it.
    pub fn needs_root(&self) -> bool {
        use crate::model::pending::Mode;
        !self.busy && !self.root_busy && self.root.is_empty()
            && self.ops().add.iter().any(|p| !matches!(self.pending.changes.get(p), Some(c) if c.mode == Mode::Custom))
    }

    /// Prepares a reload after applying: drops loaded nodes and pending changes, keeps expansion.
    /// Returns the paths to load: the root ("") first, then every open folder (sorted).
    pub fn refresh_all(&mut self) -> Vec<String> {
        self.tree.nodes.clear();
        self.tree.kids.clear();
        self.tree.files.clear();
        self.tree.file_limit.clear();
        self.tree.kids_err.clear();
        self.tree.files_err.clear();
        self.files_inflight.clear();
        self.files_reload.clear();
        self.awaiting = None;
        self.gen += 1;
        self.pending.changes.clear();
        self.notice = "Загрузка…".into();
        self.notice_err = false;
        self.busy = false;
        let mut open: Vec<String> = self.tree.open.iter().cloned().collect();
        open.sort();
        let mut paths = vec![String::new()];
        paths.extend(open);
        paths
    }

    pub fn cancel(&mut self) {
        if !self.busy { self.pending.changes.clear(); }
    }
}

/// Caption of the root-files card: "3 файла, 40 B".
pub fn root_files_label(r: &RootFiles) -> String {
    format!("{} {}, {}", r.count, plural_ru(r.count, "файл", "файла", "файлов"), fmt_size(r.size))
}

/// Window-side check of the account folder: must be an absolute path.
pub fn valid_root(v: &str) -> Result<String, &'static str> {
    let v = v.trim();
    if !v.starts_with('/') {
        Err("Нужен абсолютный путь")
    } else if v.split('/').any(|c| c == "..") {
        Err("Путь не должен содержать «..»")
    } else {
        Ok(v.to_string())
    }
}

/// Request that sets the local folder of `account`.
pub fn root_request(account: i64, path: &str) -> Request {
    Request { path: "/api/settings".into(), body: serde_json::json!({"key": "root", "value": path, "account": account}), label: "root".into() }
}

/// Daemon error of the root requests -> text for the user.
pub fn root_error_text(e: &str) -> String {
    if e.contains("set the root folder first") { "Сначала задайте папку аккаунта на компьютере (поле ниже)".into() } else { e.to_string() }
}

/// Result line after a root request (`label` is the request label); `links` = links of the account;
/// `old_root` / `new_root` are the folder before and the one requested.
/// `files_off` = the daemon turned the "Файлы из корня" link off because the root changed.
pub fn root_result_text(label: &str, links: i64, old_root: &str, new_root: &str, files_off: bool, res: &Result<(), String>) -> String {
    let norm = |p: &str| p.trim().trim_end_matches('/').to_string();
    match res {
        Err(e) => root_error_text(e),
        Ok(()) if label == "root" && files_off => "Корень сохранён. «Файлы из корня» выключены: включите заново.".into(),
        Ok(()) if label == "root" && links > 0 && norm(old_root) != norm(new_root) => "Корень изменён. Существующие связи остались в прежних папках.".into(),
        Ok(()) => "Готово".into(),
    }
}

/// Text for the notice after applying (port of the JS "Готово" / errors line).
pub fn result_text(done: &[String], bad: &[String]) -> String {
    if bad.is_empty() {
        if done.is_empty() { "Нечего применять".into() } else { let n = done.len() as i64; format!("Готово: {n} {}", plural_ru(n, "действие", "действия", "действий")) }
    } else {
        format!("Выполнено: {}. Ошибки: {}", done.len(), bad.join("; "))
    }
}

/// Runs requests in order; a failure is recorded and does not stop the rest.
pub fn run_requests<P>(reqs: &[Request], mut post: P) -> (Vec<String>, Vec<String>)
where P: FnMut(&str, &serde_json::Value) -> Result<serde_json::Value, String> {
    let (mut done, mut bad) = (Vec::new(), Vec::new());
    for r in reqs {
        match post(&r.path, &r.body) {
            Ok(_) => done.push(r.label.clone()),
            Err(e) => bad.push(format!("{}: {}", r.label, e)),
        }
    }
    (done, bad)
}

#[cfg(test)]
mod files_tests {
    use super::*;

    #[test]
    fn generations_and_reload_flag() {
        let mut s = FoldersState::default();
        s.reset(1);
        let g = s.gen;
        assert!(s.reload_files("A")); // idle: start now
        assert!(!s.reload_files("A")); // running: flag a repeat
        assert_eq!(s.finish_files(g, "A"), FilesStep::Reload);
        assert_eq!(s.finish_files(g, "A"), FilesStep::Apply);
        assert!(s.files_inflight.is_empty());
        s.reload_files("B");
        s.reset(2); // A -> B session: old answers are stale
        assert!(s.gen > g);
        assert_eq!(s.finish_files(g, "B"), FilesStep::Stale);
        s.awaiting = Some("A".into()); s.busy = true;
        s.refresh_all();
        assert!(s.awaiting.is_none() && !s.busy && s.gen > g + 1);
    }

    #[test]
    fn pick_holds_busy_until_files_arrive() {
        let mut s = FoldersState::default();
        s.busy = true; s.awaiting = Some("A".into());
        s.release_pick("B"); assert!(s.busy);
        s.release_pick("A"); assert!(!s.busy);
    }

    #[test]
    fn reload_error_keeps_tree_and_goes_to_result() {
        let mut s = FoldersState::default();
        s.apply_loaded("", Ok(Children { nodes: vec![], ..Default::default() }));
        assert_eq!(s.apply_loaded("", Err("x".into())), Some("Не удалось загрузить: x".into()));
        assert!(s.notice.is_empty());
    }
    use serde_json::json;

    #[test]
    fn error_texts_are_human() {
        assert!(load_error_text("Drive list is loading, retry").starts_with("Список Drive"));
        assert!(load_error_text("http://127.0.0.1:1/api/tree: Connection Failed: Connect error").starts_with("Нет связи"));
        assert!(load_error_text("unauthorized").starts_with("Служба не приняла"));
        assert_eq!(load_error_text("http status: 502"), "Служба ответила ошибкой (502). Повторите.");
        assert_eq!(load_error_text("drive folder not found"), "Не удалось загрузить: drive folder not found");
    }

    #[test]
    fn result_texts() {
        assert_eq!(files_result_text(false, true, &Ok(json!({"ok": true}))), "");
        assert_eq!(files_result_text(true, true, &Ok(json!({"ok": true, "picked": 3}))), "Отмечено файлов: 3");
        assert!(files_result_text(true, false, &Ok(json!({"ok": true, "picked": 0}))).starts_with("Отметки сняты"));
        assert_eq!(files_result_text(false, true, &Err("boom".into())), "boom");
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;
    use crate::model::tree::Node;

    fn dir(path: &str) -> Node {
        Node { name: path.rsplit('/').next().unwrap().into(), path: path.into(), folder: true, state: "none".into(), has_children: true, ..Node::default() }
    }
    fn kids(paths: &[&str], root: &str) -> Children {
        Children { nodes: paths.iter().map(|p| dir(p)).collect(), root: root.into(), ..Default::default() }
    }
    fn loaded() -> FoldersState {
        let mut s = FoldersState::default();
        s.apply_loaded("", Ok(kids(&["A", "B"], "/home/u/GD")));
        s
    }

    #[test]
    fn clear_drops_account_and_error_then_reset_loads_again() {
        let mut s = FoldersState::default();
        s.reset(3);
        s.apply_loaded("", Err("boom".into()));
        assert!(s.notice_err);
        let gen = s.gen;
        s.clear();
        assert_eq!((s.account, s.notice.as_str(), s.notice_err), (0, "", false));
        assert!(s.gen > gen);
        // an account appears: the normal load starts without a restart
        s.reset(1);
        assert_eq!((s.account, s.notice.as_str()), (1, "Загрузка…"));
    }

    #[test]
    fn reset_sets_account_and_notice() {
        let mut s = loaded();
        s.reset(2);
        assert_eq!(s.account, 2);
        assert_eq!(s.notice, "Загрузка…");
        assert!(s.rows().is_empty() && s.root.is_empty());
    }

    #[test]
    fn loaded_root_fills_rows() {
        let mut s = FoldersState { notice: "x".into(), ..Default::default() };
        s.apply_loaded("", Ok(kids(&["A", "B"], "/home/u/GD")));
        assert_eq!(s.rows().len(), 2);
        assert_eq!(s.root, "/home/u/GD");
        assert!(s.notice.is_empty());
    }

    #[test]
    fn load_error_keeps_tree() {
        let mut s = loaded();
        s.on_toggle_open("A");
        s.apply_loaded("A", Err("boom".into()));
        assert!(s.notice.is_empty());
        assert_eq!(s.tree.kids_err["A"], "Не удалось загрузить: boom");
        let r = s.rows();
        assert_eq!((r.len(), r[1].kind, r[1].path.as_str(), r[1].name.as_str()), (3, 5, "A", "Не удалось загрузить: boom"));
        assert!(s.retry_kids("A") && !s.retry_kids("A"));
        assert_eq!(s.rows()[1].kind, 4); // loading again
        s.apply_loaded("A", Ok(kids(&[], "")));
        assert_eq!(s.rows()[1].kind, 6); // loaded and empty
    }

    #[test]
    fn root_error_is_notice_with_retry() {
        let mut s = FoldersState::default();
        s.reset(1);
        assert!(!s.notice_err && !s.retry_kids(""));
        s.apply_loaded("", Err("http status: 500".into()));
        assert!(s.notice_err && !s.notice.contains("500 ") && s.notice.starts_with("Служба ответила"));
        assert!(s.retry_kids(""));
        assert_eq!((s.notice.as_str(), s.notice_err), ("Загрузка…", false));
        s.apply_loaded("", Ok(kids(&["A"], "/r")));
        assert!(s.notice.is_empty());
    }

    #[test]
    fn files_states_in_folder() {
        let mut s = loaded();
        s.tree.nodes.get_mut("A").unwrap().has_files = true;
        s.on_toggle_open("A");
        s.apply_loaded("A", Ok(kids(&[], "")));
        assert!(s.want_files("A"));
        assert_eq!(s.rows()[1].kind, 4); // files loading, not "empty"
        s.finish_files(s.gen, "A");
        s.files_failed("A", "Connection Failed: os error 111");
        let r = s.rows();
        assert_eq!((r[1].kind, r[1].name.starts_with("Нет связи")), (7, true));
        assert!(s.retry_files("A") && !s.retry_files("A"));
        assert_eq!(s.rows()[1].kind, 4);
        s.finish_files(s.gen, "A");
        s.tree.apply_files("A", vec![]);
        assert_eq!(s.rows()[1].kind, 6);
    }

    #[test]
    fn toggle_open_loads_once() {
        let mut s = loaded();
        assert_eq!(s.on_toggle_open("A"), Some("A".to_string()));
        s.apply_loaded("A", Ok(kids(&["A/x"], "")));
        assert_eq!(s.rows().len(), 3);
        assert_eq!(s.on_toggle_open("A"), None);
        assert_eq!(s.rows().len(), 2);
        assert_eq!(s.on_toggle_open("A"), None);
        assert_eq!(s.rows().len(), 3);
    }

    #[test]
    fn toggle_check_rules() {
        let mut s = loaded();
        s.on_toggle_check("nope");
        assert_eq!(s.pending_count(), 0);
        s.on_toggle_check("A");
        assert_eq!(s.pending_count(), 1);
        assert!(s.rows().iter().find(|r| r.path == "A").unwrap().checked);
        s.on_toggle_check("A");
        assert_eq!(s.pending_count(), 0);
        s.busy = true;
        s.on_toggle_check("B");
        assert_eq!(s.pending_count(), 0);
    }

    #[test]
    fn root_load_keeps_disk_free() {
        let mut s = FoldersState::default();
        s.apply_loaded("", Ok(Children { disk_free: Some(1000), ..kids(&["A"], "/r") }));
        assert_eq!(s.disk_free, Some(1000));
    }

    #[test]
    fn can_apply_rules() {
        let mut s = loaded();
        assert!(!s.can_apply());
        s.on_toggle_check("A");
        assert!(s.can_apply());
        s.busy = true;
        assert!(!s.can_apply());
        s.busy = false;
        s.root.clear();
        assert!(!s.can_apply());
    }

    #[test]
    fn refresh_all_lists_open_paths() {
        let mut s = loaded();
        s.on_toggle_open("B");
        s.on_toggle_open("A");
        s.on_toggle_check("A");
        assert_eq!(s.refresh_all(), vec!["".to_string(), "A".into(), "B".into()]);
        assert_eq!(s.pending_count(), 0);
        assert!(s.tree.open.contains("A") && s.tree.open.contains("B"));
        assert!(s.tree.nodes.is_empty() && s.tree.kids.is_empty());
        assert_eq!(s.notice, "Загрузка…");
        s.on_toggle_check("A");
        s.cancel();
        assert_eq!(s.pending_count(), 0);
    }

    #[test]
    fn run_requests_continues_after_error() {
        let rq = |l: &str| Request { path: format!("/{l}"), body: serde_json::json!({}), label: l.into() };
        let mut order = Vec::new();
        let (done, bad) = run_requests(&[rq("a"), rq("b"), rq("c")], |p, _| {
            order.push(p.to_string());
            if p == "/b" { Err("boom".into()) } else { Ok(serde_json::json!({})) }
        });
        assert_eq!(done, vec!["a", "c"]);
        assert_eq!(bad, vec!["b: boom"]);
        assert_eq!(order, vec!["/a", "/b", "/c"]);
    }

    #[test]
    fn root_helpers() {
        assert_eq!(valid_root(" /h/x "), Ok("/h/x".to_string()));
        assert!(valid_root("").is_err() && valid_root("rel/x").is_err());
        assert_eq!(valid_root("/a/../b"), Err("Путь не должен содержать «..»"));
        assert!(valid_root("/a/..b/c").is_ok());
        assert_eq!(root_files_label(&RootFiles { count: 3, size: 2048, ..Default::default() }), "3 файла, 2.0 KB");
        assert_eq!(root_request(2, "/a").body, serde_json::json!({"key": "root", "value": "/a", "account": 2}));
    }

    #[test]
    fn root_texts() {
        assert_eq!(root_error_text("400: set the root folder first"), "Сначала задайте папку аккаунта на компьютере (поле ниже)");
        assert_eq!(root_error_text("boom"), "boom");
        let ok: Result<(), String> = Ok(());
        assert_eq!(root_result_text("root", 2, "/a", "/b", false, &ok), "Корень изменён. Существующие связи остались в прежних папках.");
        assert_eq!(root_result_text("root", 2, "/a", "/a/", false, &ok), "Готово");
        assert_eq!(root_result_text("root", 0, "/a", "/b", false, &ok), "Готово");
        assert_eq!(root_result_text("root-files", 3, "", "", false, &ok), "Готово");
        assert_eq!(root_result_text("root", 2, "/a", "/b", true, &ok), "Корень сохранён. «Файлы из корня» выключены: включите заново.");
        assert_eq!(root_result_text("root", 0, "/a", "/b", true, &Err("x".into())), "x");
        assert_eq!(root_result_text("root-files", 3, "", "", false, &Err("set the root folder first".into())), "Сначала задайте папку аккаунта на компьютере (поле ниже)");
    }

    #[test]
    fn root_busy_is_released_only_by_its_own_answer() {
        let mut s = loaded();
        let t1 = s.begin_root();
        assert!(s.root_busy);
        // account switch: the old request is stale and busy is clear
        s.reset(2);
        assert!(!s.root_busy);
        assert!(!s.finish_root(t1));
        // a new request on the new account is not released by the old answer
        let t2 = s.begin_root();
        assert!(!s.finish_root(t1));
        assert!(s.root_busy);
        assert!(s.finish_root(t2) && !s.root_busy);
        // switching A -> B -> A while the first request is in flight
        let t3 = s.begin_root();
        s.reset(3);
        s.reset(2);
        assert!(!s.finish_root(t3) && !s.root_busy);
        // a repeated answer does nothing
        let t4 = s.begin_root();
        assert!(s.finish_root(t4));
        assert!(!s.root_busy);
    }

    #[test]
    fn root_busy_blocks_apply_and_keeps_pending() {
        let mut s = loaded();
        s.root_busy = true;
        assert!(!s.can_apply());
        // reloading only the root keeps pending changes and open nodes
        s.tree.open.insert("A".into());
        s.on_toggle_check("A");
        s.apply_loaded("", Ok(kids(&["A", "B"], "/home/u/GD2")));
        assert_eq!(s.root, "/home/u/GD2");
        assert_eq!(s.pending_count(), 1);
        assert!(s.tree.open.contains("A"));
    }

    #[test]
    fn result_text_cases() {
        let a = vec!["x".to_string(), "y".to_string()];
        assert_eq!(result_text(&a, &[]), "Готово: 2 действия");
        let three = vec!["x".to_string(); 3];
        assert_eq!(result_text(&three, &[]), "Готово: 3 действия");
        let one = vec!["x".to_string()];
        assert_eq!(result_text(&one, &[]), "Готово: 1 действие");
        let five = vec!["x".to_string(); 5];
        assert_eq!(result_text(&five, &[]), "Готово: 5 действий");
        assert_eq!(result_text(&[], &[]), "Нечего применять");
        assert_eq!(result_text(&a, &["e1".into(), "e2".into()]), "Выполнено: 2. Ошибки: e1; e2");
    }
}
