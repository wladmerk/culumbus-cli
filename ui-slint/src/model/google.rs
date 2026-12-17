// Google sign-in model: parses `GET /api/google` and builds requests for the
// `/api/google/*` routes (bodies as in src/web/google.rs and web/js/07-connect.js).

use super::apply::Request;
use serde_json::{json, Value};

/// State of the Google connection as shown in the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GoogleInfo {
    pub client: bool,
    pub client_hint: String,
    /// The application ships its own keys (`client_builtin` of the API).
    pub client_builtin: bool,
    /// `client.json` exists but cannot be used (`client_error` of the API); empty when fine.
    pub client_error: String,
    pub signed_in: bool,
    pub email: String,
    pub redirect: String,
    /// Result of the last finished sign-in (`login_result` of the API); `None` while none finished since the start.
    pub result: Option<LoginResult>,
}

/// A finished sign-in as the daemon reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoginResult {
    pub email: String,
    /// Add mode returned an account that is already connected: nothing new appeared.
    pub already_added: bool,
    /// Number of the sign-in attempt it belongs to (`attempt` of the API; 0 when missing).
    pub attempt: u64,
    /// Why the sign-in failed (`error` of the API); empty when it did not fail.
    pub error: String,
}

/// Text for the notice when a finished sign-in failed (pure). `None` when it did not fail.
pub fn failure_notice(r: &LoginResult) -> Option<String> {
    (!r.error.is_empty()).then(|| format!("Вход не удался: {}", r.error))
}

/// A success is a result with an account and no error. A result without an email never counts as success (pure).
pub fn is_success(r: &LoginResult) -> bool {
    r.error.is_empty() && !r.email.is_empty()
}

/// True when a finished sign-in belongs to the attempt this window started (pure). Before the start answer
/// arrived (`attempt` is `None`) nothing is accepted, so an old result cannot show up as the new one.
pub fn is_current(r: &LoginResult, attempt: Option<u64>) -> bool {
    attempt == Some(r.attempt)
}

/// What the login page is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageMode {
    /// No account yet: the first sign-in.
    First,
    /// "+" with accounts present: add another one.
    Add,
    /// Sign an existing account in again (banner / account page).
    Relogin,
}

/// Page mode from the facts the window knows (pure). Relogin needs an existing account.
pub fn page_mode(no_account: bool, relogin: bool) -> PageMode {
    if no_account {
        PageMode::First
    } else if relogin {
        PageMode::Relogin
    } else {
        PageMode::Add
    }
}

/// Warning shown when add mode returned an account that already exists.
pub fn already_added_message(email: &str) -> String {
    format!("Этот аккаунт уже подключён: {email}. Выберите другой аккаунт Google в окне браузера.")
}

/// First account id in `now` that was not in `known` (a freshly added account), if any.
pub fn new_account(known: &[i64], now: &[i64]) -> Option<i64> {
    now.iter().copied().find(|id| !known.contains(id))
}

impl GoogleInfo {
    /// Keys come only from the built-in client: the user has no `client.json` (the daemon gives a hint only for that file).
    pub fn builtin_only(&self) -> bool {
        self.client && self.client_builtin && self.client_hint.is_empty()
    }
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// Parses the answer of `GET /api/google` (`client_hint` and `email` may be null).
pub fn parse_google(v: &Value) -> GoogleInfo {
    GoogleInfo {
        client: v.get("client").and_then(|x| x.as_bool()).unwrap_or(false),
        client_hint: text(v, "client_hint"),
        client_builtin: v.get("client_builtin").and_then(|x| x.as_bool()).unwrap_or(false),
        client_error: text(v, "client_error"),
        signed_in: v.get("signed_in").and_then(|x| x.as_bool()).unwrap_or(false),
        email: text(v, "email"),
        redirect: text(v, "redirect"),
        result: v.get("login_result").filter(|r| r.is_object()).map(|r| LoginResult {
            email: text(r, "email"),
            already_added: r.get("already_added").and_then(|x| x.as_bool()).unwrap_or(false),
            attempt: r.get("attempt").and_then(|x| x.as_u64()).unwrap_or(0),
            error: text(r, "error"),
        }),
    }
}

fn req(path: &str, body: Value, label: &str) -> Request {
    Request { path: path.into(), body, label: label.into() }
}

/// `POST /api/google/client` with the client id and secret (daemon builds the JSON itself).
pub fn client_request(client_id: &str, client_secret: &str) -> Result<Request, String> {
    let (id, secret) = (client_id.trim(), client_secret.trim());
    if id.is_empty() || secret.is_empty() {
        return Err("Введите идентификатор клиента и секрет".into());
    }
    Ok(req("/api/google/client", json!({ "client_id": id, "client_secret": secret }), "google-client"))
}

/// `POST /api/google/login/start`: the answer holds the sign-in `url`.
/// `relogin`: the account id to sign in again (the daemon adds `login_hint`); `None` = add an account (account chooser).
pub fn start_request(relogin: Option<i64>) -> Request {
    let body = match relogin {
        Some(id) => json!({ "mode": "relogin", "account": id }),
        None => json!({ "mode": "add" }),
    };
    req("/api/google/login/start", body, "google-start")
}

/// `POST /api/google/login/finish` with the address the browser was redirected to.
pub fn finish_request(redirect_url: &str) -> Result<Request, String> {
    let u = redirect_url.trim();
    if u.is_empty() {
        return Err("Вставьте адрес из строки браузера".into());
    }
    Ok(req("/api/google/login/finish", json!({ "redirect_url": u }), "google-finish"))
}

/// `POST /api/google/logout` for one account id.
pub fn logout_request(account: i64) -> Request {
    req("/api/google/logout", json!({ "account": account }), "google-logout")
}

/// `POST /api/pause` or `/api/resume` for one account id.
pub fn pause_request(account: i64, pause: bool) -> Request {
    if pause {
        req("/api/pause", json!({ "account": account }), "account-pause")
    } else {
        req("/api/resume", json!({ "account": account }), "account-resume")
    }
}

/// `POST /api/open-url`: the daemon opens the address in the desktop browser.
pub fn open_url_request(url: &str) -> Request {
    req("/api/open-url", json!({ "url": url }), "open-url")
}

/// Extracts the sign-in address from the `login/start` answer.
pub fn parse_start(v: &Value) -> Result<String, String> {
    match v.get("url").and_then(|x| x.as_str()).filter(|u| !u.is_empty()) {
        Some(u) => Ok(u.to_string()),
        None => Err(v.get("error").and_then(|e| e.as_str()).unwrap_or("в ответе нет адреса входа").to_string()),
    }
}

/// Attempt number from the `login/start` answer (`attempt` of the API).
pub fn parse_attempt(v: &Value) -> Result<u64, String> {
    v.get("attempt").and_then(|x| x.as_u64()).filter(|n| *n > 0).ok_or_else(|| "в ответе нет номера попытки входа".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_info_with_and_without_keys() {
        let a = parse_google(&json!({"ok": true, "client": true, "client_hint": "x.apps.googleusercontent.com",
            "signed_in": true, "email": "a@b.c", "redirect": "http://127.0.0.1:1"}));
        assert!(a.client && a.signed_in);
        assert_eq!((a.email.as_str(), a.redirect.as_str()), ("a@b.c", "http://127.0.0.1:1"));
        let b = parse_google(&json!({"ok": true, "client": false, "client_hint": null, "signed_in": false, "email": null, "redirect": "r"}));
        assert_eq!(b, GoogleInfo { redirect: "r".into(), ..Default::default() });
        assert!(!a.builtin_only() && !b.builtin_only(), "old daemons without client_builtin keep the old form");
        let c = parse_google(&json!({"client": true, "client_builtin": true, "client_hint": null}));
        assert!(c.builtin_only());
        let d = parse_google(&json!({"client": true, "client_builtin": true, "client_hint": "x.com"}));
        assert!(!d.builtin_only(), "a user file wins over the built-in client");
        // corrupt client.json with a built-in client in the binary: the daemon says client=false, builtin=false + error
        let e = parse_google(&json!({"client": false, "client_builtin": false, "client_hint": null, "client_file": true, "client_error": "expected value"}));
        assert!(!e.builtin_only() && !e.client);
        assert_eq!(e.client_error, "expected value");
        assert!(parse_google(&json!({"client": true, "client_error": null})).client_error.is_empty());
    }

    #[test]
    fn client_request_validates() {
        assert!(client_request(" ", "s").is_err());
        assert!(client_request("id", "  ").is_err());
        let r = client_request(" id ", " sec ").unwrap();
        assert_eq!(r.path, "/api/google/client");
        assert_eq!(r.body, json!({"client_id": "id", "client_secret": "sec"}));
    }

    #[test]
    fn finish_request_validates() {
        assert!(finish_request("  ").is_err());
        let r = finish_request(" http://127.0.0.1:1/?code=a&state=b ").unwrap();
        assert_eq!(r.path, "/api/google/login/finish");
        assert_eq!(r.body, json!({"redirect_url": "http://127.0.0.1:1/?code=a&state=b"}));
    }

    #[test]
    fn attempt_matching() {
        assert_eq!(parse_attempt(&json!({"ok": true, "attempt": 3})).unwrap(), 3);
        assert!(parse_attempt(&json!({"ok": true})).is_err());
        assert!(parse_attempt(&json!({"attempt": 0})).is_err());
        // a poll sent before the button press carries the previous attempt: it must not match the new one
        let old = parse_google(&json!({"login_result": {"email": "a@b.c", "already_added": false, "attempt": 2}})).result.unwrap();
        assert!(!is_current(&old, Some(3)), "stale result of attempt 2 is ignored in attempt 3");
        assert!(is_current(&old, Some(2)));
        assert!(!is_current(&old, None), "no start answer yet: nothing accepted");
        // a result without attempt number never matches a started attempt
        let no_num = parse_google(&json!({"login_result": {"email": "a@b.c"}})).result.unwrap();
        assert!(!is_current(&no_num, Some(1)));
    }

    #[test]
    fn parse_start_cases() {
        assert_eq!(parse_start(&json!({"ok": true, "url": "https://x", "redirect": "r"})).unwrap(), "https://x");
        assert!(parse_start(&json!({"ok": true})).is_err());
        assert_eq!(parse_start(&json!({"error": "boom"})).unwrap_err(), "boom");
    }

    #[test]
    fn simple_requests() {
        assert_eq!(logout_request(2).body, json!({"account": 2}));
        let (p, r) = (pause_request(3, true), pause_request(3, false));
        assert_eq!((p.path.as_str(), p.body, p.label.as_str()), ("/api/pause", json!({"account": 3}), "account-pause"));
        assert_eq!((r.path.as_str(), r.body, r.label.as_str()), ("/api/resume", json!({"account": 3}), "account-resume"));
        let o = open_url_request("https://x");
        assert_eq!((o.path.as_str(), o.body), ("/api/open-url", json!({"url": "https://x"})));
        assert_eq!(start_request(None).path, "/api/google/login/start");
    }

    #[test]
    fn start_request_modes() {
        assert_eq!(start_request(None).body, json!({"mode": "add"}));
        assert_eq!(start_request(Some(2)).body, json!({"mode": "relogin", "account": 2}));
    }

    #[test]
    fn page_mode_cases() {
        assert_eq!(page_mode(true, false), PageMode::First);
        assert_eq!(page_mode(true, true), PageMode::First, "relogin needs an account");
        assert_eq!(page_mode(false, false), PageMode::Add, "the + button with accounts is add mode");
        assert_eq!(page_mode(false, true), PageMode::Relogin);
    }

    #[test]
    fn already_added_and_new_account() {
        assert_eq!(already_added_message("a@b.c"), "Этот аккаунт уже подключён: a@b.c. Выберите другой аккаунт Google в окне браузера.");
        assert_eq!(new_account(&[1], &[1]), None);
        assert_eq!(new_account(&[1], &[1, 2]), Some(2));
        assert_eq!(new_account(&[], &[5]), Some(5));
        assert_eq!(new_account(&[1, 2], &[2]), None);
    }

    #[test]
    fn parses_login_result() {
        assert_eq!(parse_google(&json!({"login_result": null})).result, None);
        assert_eq!(parse_google(&json!({})).result, None);
        let r = parse_google(&json!({"login_result": {"email": "a@b.c", "already_added": true}})).result.unwrap();
        assert_eq!((r.email.as_str(), r.already_added), ("a@b.c", true));
        let n = parse_google(&json!({"login_result": {"email": "n@b.c", "already_added": false}})).result.unwrap();
        assert!(!n.already_added);
    }

    #[test]
    fn failed_sign_in_is_not_a_success() {
        // the daemon's failure answer has no email: it must show the error and must not count as a success
        let f = parse_google(&json!({"login_result": {"error": "access was denied", "attempt": 2}})).result.unwrap();
        assert_eq!(failure_notice(&f).as_deref(), Some("Вход не удался: access was denied"));
        assert!(!is_success(&f));
        assert!(is_current(&f, Some(2)));
        // a result with neither email nor error is neither a success nor a failure
        let empty = parse_google(&json!({"login_result": {"attempt": 2}})).result.unwrap();
        assert!(failure_notice(&empty).is_none());
        assert!(!is_success(&empty), "no email, no success");
        // a real success
        let ok = parse_google(&json!({"login_result": {"email": "a@b.c", "already_added": false, "attempt": 2}})).result.unwrap();
        assert!(failure_notice(&ok).is_none() && is_success(&ok));
        // a broken answer (error is not text) does not panic and does not count as a failure either
        let odd = parse_google(&json!({"login_result": {"error": 7, "attempt": 2}})).result.unwrap();
        assert!(failure_notice(&odd).is_none() && !is_success(&odd));
    }
}
