//! "Report a problem" form state (no Slint, network or threads). Mirrors `reportDialog` in web/js/01-core.js:
//! the daemon builds the text (`POST /api/report`), the window only shows it. Nothing leaves the computer by
//! itself: the text is saved to a file or the new-issue page is opened in the browser, both only on a click.

use super::apply::Request;
use super::google::open_url_request;
use serde_json::{json, Value};

/// Repository used when the daemon's answer has no `repo` field.
const DEFAULT_REPO: &str = "wladmerk/culumbus";
/// A rebuild starts when the inputs have been quiet for this long.
const DEBOUNCE_MS: u64 = 500;

/// Only the project's own new-issue page may be opened from here: `https://github.com/{repo}/issues/new`,
/// then nothing or a query. Host tricks (`github.com.evil.com`, `user@host`) and other repositories fail.
pub fn issue_url_ok(url: &str, repo: &str) -> bool {
    let prefix = format!("https://github.com/{repo}/issues/new");
    url.strip_prefix(&prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('?'))
}

/// The report as the daemon built it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReportRes {
    pub title: String,
    pub body: String,
    /// Prepared "new issue" address (GitHub), opened in the browser on a click.
    pub url: String,
    /// Repository from the daemon's answer (`owner/name`).
    pub repo: String,
}

impl ReportRes {
    /// The text the user reads and the one that is saved: same as the web dialog (`# title`, blank line, body).
    pub fn full_text(&self) -> String {
        format!("# {}\n\n{}", self.title, self.body)
    }
}

/// Parses the answer of `POST /api/report`; a body without text is an error.
pub fn parse_report(v: &Value) -> Result<ReportRes, String> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let repo = Some(s("repo")).filter(|r| !r.is_empty()).unwrap_or_else(|| DEFAULT_REPO.to_string());
    let r = ReportRes { title: s("title"), body: s("body"), url: s("url"), repo };
    if r.body.trim().is_empty() {
        return Err("в ответе нет текста отчёта".into());
    }
    Ok(r)
}

/// Readable text for a failed build (a transport timeout reads as a transport error otherwise).
pub fn build_error_text(e: &str) -> String {
    if e.contains("timed out") || e.contains("timeout") {
        "демон слишком долго собирает отчёт, попробуйте ещё раз".to_string()
    } else {
        e.to_string()
    }
}

/// Readable text for a failed save (the daemon's text is Russian already or an OS error with the path).
pub fn save_error_text(e: &str) -> String {
    if e.contains("пустой отчёт") {
        "Отчёт пуст: сначала дождитесь предпросмотра".to_string()
    } else {
        format!("Не удалось сохранить: {e}")
    }
}

pub struct ReportState {
    pub note: String,
    /// "Скрыть имена файлов": on by default, as in the web UI (`with_paths` is false).
    pub hide_names: bool,
    pub res: Option<ReportRes>,
    pub loading: bool,
    pub error: String,
    /// The inputs changed since the last build was started: a new build is due.
    pub dirty: bool,
    /// Time (ms, caller's clock) of the last change of the inputs; a rebuild waits `DEBOUNCE_MS` after it (None: build at once).
    pub changed_at: Option<u64>,
    /// Bumped on every build start; answers with another value are stale.
    pub gen: u64,
    pub busy: bool,
    /// Result line of the last save or open (green text; errors go to `action_error`).
    pub result: String,
    pub action_error: String,
}

impl Default for ReportState {
    fn default() -> Self {
        ReportState { note: String::new(), hide_names: true, res: None, loading: false, error: String::new(), dirty: true, changed_at: None, gen: 0, busy: false, result: String::new(), action_error: String::new() }
    }
}

impl ReportState {
    pub fn set_note(&mut self, note: &str, now_ms: u64) {
        if self.note != note {
            self.note = note.to_string();
            self.mark_dirty(now_ms);
        }
    }

    pub fn set_hide_names(&mut self, on: bool, now_ms: u64) {
        if self.hide_names != on {
            self.hide_names = on;
            self.mark_dirty(now_ms);
        }
    }

    fn mark_dirty(&mut self, now_ms: u64) {
        self.dirty = true;
        self.changed_at = Some(now_ms);
        self.result.clear();
        self.action_error.clear();
    }

    /// The page was opened: build at once (no waiting for quiet inputs).
    pub fn touch_open(&mut self) {
        self.dirty = true;
        self.changed_at = None;
    }

    /// "Повторить" after a failed build: at once too.
    pub fn retry(&mut self) {
        self.dirty = true;
        self.changed_at = None;
        self.error.clear();
    }

    /// True when a build is due: inputs changed, quiet for `DEBOUNCE_MS`, and none runs now.
    pub fn build_due(&self, now_ms: u64) -> bool {
        self.dirty && !self.loading && self.changed_at.map_or(true, |t| now_ms >= t.saturating_add(DEBOUNCE_MS))
    }

    /// Starts a build: returns its generation and the request.
    pub fn begin_build(&mut self) -> (u64, Request) {
        self.gen += 1;
        self.dirty = false;
        self.loading = true;
        self.error.clear();
        let body = json!({ "title": "", "note": self.note, "with_paths": !self.hide_names });
        (self.gen, Request { path: "/api/report".into(), body, label: "report".into() })
    }

    /// Takes the answer of a build; an answer of an older generation is dropped.
    pub fn apply_built(&mut self, gen: u64, r: Result<Value, String>) {
        if gen != self.gen {
            return;
        }
        self.loading = false;
        match r.and_then(|v| parse_report(&v)).map_err(|e| build_error_text(&e)) {
            Ok(res) => self.res = Some(res),
            Err(e) => {
                self.res = None;
                self.error = format!("Не удалось собрать отчёт: {e}");
            }
        }
    }

    /// The preview shows the text of the current inputs only: not while a build is due or running.
    pub fn ready(&self) -> bool {
        self.res.is_some() && !self.dirty && !self.loading && self.error.is_empty()
    }

    /// Text for the preview field (empty while there is nothing to show).
    pub fn preview(&self) -> String {
        self.res.as_ref().map(ReportRes::full_text).unwrap_or_default()
    }

    /// Request of "Сохранить файлом": exactly the text shown in the preview.
    pub fn save_request(&self) -> Result<Request, String> {
        match &self.res {
            Some(r) if self.ready() => Ok(Request { path: "/api/report/save".into(), body: json!({ "text": r.full_text() }), label: "report-save".into() }),
            _ => Err("Отчёт ещё собирается".into()),
        }
    }

    /// Request of "Открыть на GitHub": the daemon opens the prepared new-issue page in the browser.
    pub fn open_request(&self) -> Result<Request, String> {
        match &self.res {
            Some(r) if self.ready() && issue_url_ok(&r.url, &r.repo) => Ok(open_url_request(&r.url)),
            Some(r) if self.ready() && r.url.is_empty() => Err("Демон не дал адрес обращения".into()),
            Some(r) if self.ready() => Err(format!("Адрес обращения не похож на GitHub: {}", r.url.chars().take(60).collect::<String>())),
            _ => Err("Отчёт ещё собирается".into()),
        }
    }

    /// Takes the answer of a save or open request.
    pub fn apply_action(&mut self, what: &str, r: Result<Value, String>) {
        self.busy = false;
        match (what, r) {
            ("save", Ok(v)) => {
                let path = v.get("path").and_then(Value::as_str).unwrap_or("");
                self.result = if path.is_empty() { "Сохранено".to_string() } else { format!("Сохранено: {path}") };
                self.action_error.clear();
            }
            ("save", Err(e)) => {
                self.result.clear();
                self.action_error = save_error_text(&e);
            }
            (_, Ok(_)) => {
                self.result = "Страница обращения открыта в браузере. Отправьте его там сами".to_string();
                self.action_error.clear();
            }
            (_, Err(e)) => {
                self.result.clear();
                self.action_error = format!("Не удалось открыть браузер: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_answer(note_marker: &str) -> Value {
        json!({"ok": true, "title": "T", "body": format!("body {note_marker}"), "url": "https://github.com/wladmerk/culumbus/issues/new?title=T", "repo": "wladmerk/culumbus", "gh": false})
    }

    fn ready_state() -> ReportState {
        let mut s = ReportState::default();
        let (g, _) = s.begin_build();
        s.apply_built(g, Ok(ok_answer("a")));
        s
    }

    #[test]
    fn names_are_hidden_by_default() {
        let mut s = ReportState::default();
        s.set_note("не синхронизируется", 0);
        let (gen, req) = s.begin_build();
        assert_eq!(gen, 1);
        assert_eq!(req.path, "/api/report");
        assert_eq!(req.body, json!({"title": "", "note": "не синхронизируется", "with_paths": false}));
        s.set_hide_names(false, 0);
        assert_eq!(s.begin_build().1.body["with_paths"], json!(true));
    }

    #[test]
    fn parses_answer_and_builds_full_text() {
        let r = parse_report(&ok_answer("x")).unwrap();
        assert_eq!(r.full_text(), "# T\n\nbody x");
        assert!(parse_report(&json!({"ok": true, "title": "T", "body": "  "})).is_err());
        assert!(parse_report(&json!({})).is_err());
    }

    #[test]
    fn one_build_at_a_time_and_stale_answers_are_dropped() {
        let mut s = ReportState::default();
        assert!(s.build_due(0));
        let (g1, _) = s.begin_build();
        assert!(!s.build_due(0));
        s.set_note("changed while building", 1000);
        assert!(!s.build_due(9999), "still running");
        s.apply_built(g1, Ok(ok_answer("old")));
        assert!(!s.build_due(1499), "inputs changed a moment ago: wait");
        assert!(s.build_due(1500), "quiet for 500 ms: a new build is due");
        assert!(!s.ready(), "the old text must not be saved for the new inputs");
        let (g2, _) = s.begin_build();
        s.apply_built(g1, Ok(ok_answer("late old")));
        assert!(s.loading, "an answer of an older generation changes nothing");
        s.apply_built(g2, Ok(ok_answer("new")));
        assert!(s.ready());
        assert!(s.preview().contains("body new"));
    }

    #[test]
    fn build_error_is_human_and_retry_rebuilds() {
        let mut s = ReportState::default();
        let (g, _) = s.begin_build();
        s.apply_built(g, Err("http status: 503".into()));
        assert!(s.error.starts_with("Не удалось собрать отчёт"));
        assert!(!s.ready() && !s.build_due(99999), "no endless retry loop");
        assert!(s.save_request().is_err());
        s.retry();
        assert!(s.build_due(0) && s.error.is_empty(), "retry is immediate");
    }

    #[test]
    fn save_sends_the_preview_text() {
        let s = ready_state();
        let r = s.save_request().unwrap();
        assert_eq!(r.path, "/api/report/save");
        assert_eq!(r.body["text"], json!(s.preview()));
        assert!(ReportState::default().save_request().is_err());
    }

    #[test]
    fn open_goes_through_the_daemon_and_only_to_github() {
        let mut s = ready_state();
        let r = s.open_request().unwrap();
        assert_eq!(r.path, "/api/open-url");
        assert!(r.body["url"].as_str().unwrap().starts_with("https://github.com/"));
        s.res.as_mut().unwrap().url = "https://evil.example/x".into();
        assert!(s.open_request().is_err());
        s.res.as_mut().unwrap().url = String::new();
        assert!(s.open_request().is_err());
    }

    #[test]
    fn action_results() {
        let mut s = ready_state();
        s.busy = true;
        s.apply_action("save", Ok(json!({"ok": true, "path": "/home/u/Downloads/culumbus-report-1.md"})));
        assert!(!s.busy);
        assert_eq!(s.result, "Сохранено: /home/u/Downloads/culumbus-report-1.md");
        s.apply_action("save", Err("/x/y.md: Permission denied (os error 13)".into()));
        assert!(s.result.is_empty());
        assert_eq!(s.action_error, "Не удалось сохранить: /x/y.md: Permission denied (os error 13)");
        s.apply_action("save", Err("пустой отчёт".into()));
        assert!(s.action_error.starts_with("Отчёт пуст"));
        s.apply_action("open", Ok(json!({"ok": true})));
        assert!(s.result.contains("браузере") && s.action_error.is_empty());
        s.apply_action("open", Err("браузер не найден".into()));
        assert!(s.action_error.contains("браузер не найден"));
    }

    #[test]
    fn typing_keeps_postponing_the_build() {
        let mut s = ReportState::default();
        s.touch_open();
        assert!(s.build_due(0), "opening builds at once");
        s.begin_build();
        s.apply_built(1, Ok(ok_answer("a")));
        s.set_note("a", 1000);
        s.set_note("ab", 1400);
        assert!(!s.build_due(1500), "second keystroke moved the quiet time");
        assert!(!s.build_due(1899));
        assert!(s.build_due(1900));
        s.set_hide_names(false, 2000);
        assert!(!s.build_due(2499) && s.build_due(2500));
    }

    #[test]
    fn timeout_reads_humanly() {
        let mut s = ReportState::default();
        let (g, _) = s.begin_build();
        s.apply_built(g, Err("http://127.0.0.1:8599/api/report: Network Error: timed out reading response".into()));
        assert_eq!(s.error, "Не удалось собрать отчёт: демон слишком долго собирает отчёт, попробуйте ещё раз");
    }

    #[test]
    fn issue_address_checks() {
        let repo = "wladmerk/culumbus";
        assert!(issue_url_ok("https://github.com/wladmerk/culumbus/issues/new?title=T&body=B", repo));
        assert!(issue_url_ok("https://github.com/wladmerk/culumbus/issues/new", repo));
        for bad in [
            "https://github.com.evil.com/wladmerk/culumbus/issues/new",
            "https://github.com@evil.com/wladmerk/culumbus/issues/new",
            "https://evil.com/https://github.com/wladmerk/culumbus/issues/new",
            "https://github.com/other/culumbus/issues/new?title=T",
            "https://github.com/wladmerk/culumbus-evil/issues/new",
            "https://github.com/wladmerk/culumbus/issues/newer",
            "https://github.com/wladmerk/culumbus/issues/new/../../x",
            "http://github.com/wladmerk/culumbus/issues/new",
            "",
        ] {
            assert!(!issue_url_ok(bad, repo), "{bad}");
        }
        // no repo in the answer: the project's own repository
        assert_eq!(parse_report(&json!({"body": "b", "url": "u"})).unwrap().repo, "wladmerk/culumbus");
    }

    #[test]
    fn editing_clears_old_result() {
        let mut s = ready_state();
        s.result = "Сохранено: /a".into();
        s.set_note("more", 5);
        assert!(s.result.is_empty() && s.dirty);
        s.dirty = false;
        s.set_note("more", 6);
        assert!(!s.dirty, "same text is not a change");
    }
}
