//! API: вход в Google (временный порт открывается только на время входа).

use super::*;
use std::net::TcpListener;

pub(super) fn load_client(ctx: &Ctx) -> Result<crate::auth::Client, (u16, String)> {
    config::client_in(&ctx.dir).map_err(|e| (400, if ctx.dir.join("client.json").exists() { e } else { "Google keys are not set yet".to_string() }))
}

/// Fields of `/api/google` that depend on where the client comes from (pure, tested).
/// `user_file`: `None` = no client.json, `Some(Err)` = the file exists but is unusable. The built-in client counts
/// only when there is no file at all (a bad file is never masked, see `auth::pick_client`).
pub(super) fn client_fields(user_file: Option<Result<crate::auth::Client, String>>, builtin: bool) -> Value {
    let file = user_file.is_some();
    let ok = user_file.as_ref().and_then(|r| r.as_ref().ok());
    let hint = ok.map(|c| c.id.chars().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect::<String>());
    let err = user_file.as_ref().and_then(|r| r.as_ref().err()).map(|e| e.chars().take(200).collect::<String>());
    let builtin_used = builtin && !file;
    json!({"client": ok.is_some() || builtin_used, "client_builtin": builtin_used, "client_hint": hint,
           "client_file": file, "client_error": err})
}

pub(super) fn api_google(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let user = match std::fs::read_to_string(ctx.dir.join("client.json")) {
        Ok(t) => Some(crate::auth::load_client(&t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(Err(format!("cannot read client.json: {e}"))),
    };
    let mut out = client_fields(user, crate::auth::builtin_client().is_some());
    let email: Option<String> = conn.query_row("SELECT email FROM accounts ORDER BY id LIMIT 1", [], |r| r.get(0)).ok().filter(|e: &String| e.contains('@'));
    out["ok"] = json!(true);
    out["signed_in"] = json!(config::any_token_in(&ctx.dir));
    out["email"] = json!(email);
    // the address of the sign-in in progress (its port is open only while it runs); empty when none
    out["redirect"] = json!(ctx.oauth.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.redirect.clone()).unwrap_or_default());
    out["login_result"] = ctx.login_result.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or(Value::Null);
    // number of the last started sign-in; the window takes login_result only when its attempt matches its own start
    out["login_attempt"] = json!(*ctx.login_seq.lock().unwrap_or_else(|e| e.into_inner()));
    Ok(out)
}

/// Ключи Google: файл JSON целиком (`json`) или идентификатор с секретом (`client_id`, `client_secret`).
pub(super) fn api_google_client(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let text = match b["json"].as_str() {
        Some(t) => t.to_string(),
        None => {
            let (id, secret) = (b["client_id"].as_str().unwrap_or("").trim(), b["client_secret"].as_str().unwrap_or("").trim());
            if id.is_empty() || secret.is_empty() {
                return Err((400, "enter both the client ID and the client secret, or upload the JSON file".into()));
            }
            json!({"installed": {"client_id": id, "client_secret": secret,
                    "auth_uri": "https://accounts.google.com/o/oauth2/v2/auth", "token_uri": "https://oauth2.googleapis.com/token",
                    "redirect_uris": ["http://localhost"]}})
            .to_string()
        }
    };
    let v: Value = serde_json::from_str(&text).map_err(|_| (400, "this is not a JSON file".to_string()))?;
    if v.get("installed").is_none() && v.get("web").is_some() {
        return Err((400, "this is a client of type «Web application»; create one of type «Desktop app» in Google Cloud Console".into()));
    }
    let c = crate::auth::load_client(&text).map_err(|e| (400, e))?;
    if c.id.trim().is_empty() || c.secret.trim().is_empty() {
        return Err((400, "the client ID or secret is empty".into()));
    }
    config::write_private(&ctx.dir.join("client.json"), text.as_bytes()).map_err(|e| (500, e))?;
    Ok(json!({"ok": true}))
}

pub(super) fn api_google_start(ctx: &Arc<Ctx>, req: &Req) -> Result<Value, (u16, String)> {
    let c = load_client(ctx)?;
    // optional body: {"mode": "add" | "relogin", "account": id}; no body = "add"
    let body = body_json(req)?;
    let mode = login_mode(&body, &|acc| {
        let conn = db(ctx).map_err(|e| e.1)?;
        let id = acc_arg(&conn, Some(acc)).map_err(|e| e.1)?;
        Ok(conn.query_row("SELECT email FROM accounts WHERE id=?1", [id], |r| r.get::<_, String>(0)).ok())
    })
    .map_err(|e| (400, e))?;
    // the port is open only while this sign-in runs: Google returns the browser to it (see `sign_in_listener`)
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| (500, format!("cannot open a local port for the sign-in: {e}")))?;
    let port = listener.local_addr().map_err(|e| (500, e.to_string()))?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let (url, verifier, state) = crate::auth::begin(&c, &redirect, &mode).map_err(|e| (500, e))?;
    // Lock order everywhere: `login_seq` first, then `oauth` (never nested the other way round). The number and the
    // pending sign-in are written under one guard, so two starts cannot leave `oauth` with an older attempt number.
    let attempt = {
        let mut seq = ctx.login_seq.lock().unwrap_or_else(|e| e.into_inner());
        let attempt = next_attempt(&mut seq);
        *ctx.login_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *ctx.oauth.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending {
            verifier,
            state: state.clone(),
            redirect: redirect.clone(),
            add: mode == crate::auth::LoginMode::Add,
            attempt,
            at: std::time::Instant::now(),
        });
        attempt
    };
    let watched = ctx.clone();
    std::thread::spawn(move || sign_in_listener(watched, listener, state, attempt));
    Ok(json!({"ok": true, "url": url, "redirect": redirect, "attempt": attempt}))
}

/// How long the local port stays open for one sign-in.
const SIGN_IN_WAIT: Duration = Duration::from_secs(900);

/// Waits for the browser to come back with the answer of this sign-in attempt, then closes the port.
/// The wait ends on the right answer, on a refusal by the user, on the time limit, or when a newer attempt
/// (or a sign-in finished by pasting the address) takes over.
fn sign_in_listener(ctx: Arc<Ctx>, listener: TcpListener, state: String, attempt: u64) {
    let still_wanted = || {
        // same order as `api_google_start`: `login_seq` first, then `oauth`
        let newest = *ctx.login_seq.lock().unwrap_or_else(|e| e.into_inner()) == attempt;
        if !newest {
            return false;
        }
        let pending = ctx.oauth.lock().unwrap_or_else(|e| e.into_inner());
        matches!(pending.as_ref(), Some(p) if ct_eq(&p.state, &state))
    };
    wait_for_callback(&listener, SIGN_IN_WAIT, &still_wanted, &mut |cb| answer_callback(&ctx, &state, cb));
}

/// Answer to one request on the sign-in port. A request whose `state` is not this sign-in's is answered and ignored,
/// so a stray request from another page does not end the wait.
pub(super) fn answer_callback(ctx: &Ctx, expected: &str, cb: Callback) -> Reply {
    match cb {
        Callback::Code { code, state } if ct_eq(&state, expected) => match finish_login(ctx, &code, &state, true) {
            Ok(o) if o.already_added => Reply::page(200, callback_page(&format!("Этот аккаунт уже подключён: {}. Выберите в окне входа Google другой аккаунт.", o.email)), true),
            Ok(_) => Reply::page(200, callback_page("Готово. Вход выполнен, вкладку можно закрыть."), true),
            Err((_, m)) => Reply::page(400, callback_page(&format!("Вход не удался: {m}")), true),
        },
        Callback::Error { error, state } if ct_eq(&state, expected) => {
            let reason = error_text(&error);
            crate::daemon::log(&format!("sign-in stopped: {reason}"));
            fail_sign_in(ctx, expected, &reason);
            Reply::page(400, callback_page(&format!("Вход не удался: {reason}")), true)
        }
        Callback::Code { .. } | Callback::Error { .. } => Reply::page(400, callback_page("Этот ответ не относится к текущему входу. Нажмите кнопку входа в culumbus ещё раз."), false),
        Callback::Ignore => Reply::page(404, String::new(), false),
    }
}

/// The sign-in with this `state` ended without an account (Google answered with an error, for example «Cancel»):
/// its pending state is dropped and the window is told why, so it does not wait for a result that never comes.
/// A state that is not the pending one changes nothing.
pub(super) fn fail_sign_in(ctx: &Ctx, state: &str, reason: &str) {
    let ended = {
        let mut pending = ctx.oauth.lock().unwrap_or_else(|e| e.into_inner());
        match pending.as_ref() {
            Some(p) if ct_eq(&p.state, state) => pending.take(),
            _ => None,
        }
    };
    if let Some(p) = ended {
        *ctx.login_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(failed_login_result(p.attempt, reason));
    }
}

/// Pure: what `login_result` holds after a sign-in that failed. The window reads `error` and `attempt`.
pub(super) fn failed_login_result(attempt: u64, reason: &str) -> Value {
    json!({"error": reason, "attempt": attempt})
}

/// Номер новой попытки входа: 1 для первой, затем на единицу больше (pure, tested).
pub(super) fn next_attempt(seq: &mut u64) -> u64 {
    *seq += 1;
    *seq
}

/// Sign-in mode from the body of `login/start` (pure, tested). `resolve` gives the email of the `account` value:
/// `Err` when the account cannot be resolved (that is a 400 for the caller), `Ok(None)` when it has no email
/// (only means no `login_hint`). A missing mode is "add"; a non-string mode and an unknown string are errors.
pub(super) fn login_mode(body: &Value, resolve: &dyn Fn(&Value) -> Result<Option<String>, String>) -> Result<crate::auth::LoginMode, String> {
    use crate::auth::LoginMode;
    let mode = match body.get("mode") {
        None => "add",
        Some(m) => m.as_str().ok_or_else(|| "mode: string \"add\" or \"relogin\"".to_string())?,
    };
    let account = body.get("account").filter(|a| !a.is_null());
    let email = match account {
        Some(acc) => resolve(acc)?,
        None => None,
    };
    match mode {
        "add" => Ok(LoginMode::Add),
        "relogin" => Ok(LoginMode::Relogin(email.filter(|e| e.contains('@')))),
        other => Err(format!("unknown sign-in mode `{other}`: use add or relogin")),
    }
}

/// What a finished sign-in came to.
pub(super) struct LoginOutcome {
    pub email: String,
    /// «Add account» mode and Google returned an account that is already connected: nothing new appeared.
    pub already_added: bool,
}

/// Pure: `already_added` only in add mode and only when the account row existed before.
pub(super) fn outcome(add: bool, existed: bool, email: String) -> LoginOutcome {
    LoginOutcome { already_added: add && existed, email }
}

/// code и state из адреса, на который Google вернул пользователя (целиком или только строка запроса).
pub fn parse_redirect(url: &str) -> Result<(String, String), String> {
    let q = url.trim().split_once('?').map_or(url.trim(), |(_, q)| q);
    let q = q.split('#').next().unwrap_or("");
    let m = parse_query(q);
    if let Some(e) = m.get("error") {
        return Err(error_text(e));
    }
    match (m.get("code"), m.get("state")) {
        (Some(c), Some(s)) if !c.is_empty() => Ok((c.clone(), s.clone())),
        _ => Err("the address has no `code` and `state`: copy the whole address from the browser bar after signing in".into()),
    }
}

/// Text for an `error=` answer from Google (pure).
pub(super) fn error_text(e: &str) -> String {
    if e == "access_denied" {
        "access was denied in the sign-in window".to_string()
    } else {
        format!("the sign-in answered with an error: {e}")
    }
}

/// One request that reached the sign-in port.
#[derive(Debug, PartialEq)]
pub(super) enum Callback {
    /// Google returned the code (`state` may be empty: then it does not match and is refused).
    Code { code: String, state: String },
    /// Google returned an error (for example the user pressed «Cancel»).
    Error { error: String, state: String },
    /// Anything else (a favicon, a stray request).
    Ignore,
}

/// Pure: the first line of an HTTP request. Only `GET /` with `code` or `error` counts.
pub(super) fn parse_callback_line(line: &str) -> Callback {
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next(), parts.next());
    let (Some("GET"), Some(target)) = (method, target) else { return Callback::Ignore };
    let Some((path, q)) = target.split_once('?') else { return Callback::Ignore };
    if path != "/" {
        return Callback::Ignore;
    }
    let m = parse_query(q.split('#').next().unwrap_or(""));
    let state = m.get("state").cloned().unwrap_or_default();
    if let Some(error) = m.get("error").filter(|e| !e.is_empty()) {
        return Callback::Error { error: error.clone(), state };
    }
    match m.get("code").filter(|c| !c.is_empty()) {
        Some(code) => Callback::Code { code: code.clone(), state },
        None => Callback::Ignore,
    }
}

/// What the listener answers the browser and whether it stops waiting.
#[derive(Debug)]
pub(super) struct Reply {
    pub status: u16,
    pub html: String,
    pub stop: bool,
}

impl Reply {
    pub(super) fn page(status: u16, html: String, stop: bool) -> Reply {
        Reply { status, html, stop }
    }
}

/// Small page shown in the browser after the answer (escaped; the text is shown as is).
pub(super) fn callback_page(text: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"ru\"><head><meta charset=\"utf-8\"><title>culumbus</title></head>\n<body><p>{}</p></body></html>\n",
        html_escape(text)
    )
}

/// Pure: escapes the characters that matter in HTML text.
pub(super) fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Pure: a complete HTTP/1.1 response that closes the connection.
pub(super) fn http_response(status: u16, body: &str) -> String {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Error",
    };
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// How long one stray connection may keep the sign-in port busy without sending anything. The port handles one
/// connection at a time, so a silent one delays Google's real answer by this much; keep it short.
const HEAD_WAIT: Duration = Duration::from_secs(1);

/// Reads the request head (up to the empty line, at most 8 KB, at most `HEAD_WAIT` of silence).
fn read_head(s: &mut std::net::TcpStream) -> String {
    use std::io::Read;
    let _ = s.set_read_timeout(Some(HEAD_WAIT));
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    while buf.len() < 8192 && !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Accepts requests on `listener` until `on_callback` says stop, `limit` passes, or `keep_waiting` turns false.
/// The caller owns the listener: dropping it closes the port. Each request gets a short answer and the connection closes.
pub(super) fn wait_for_callback(listener: &TcpListener, limit: Duration, keep_waiting: &dyn Fn() -> bool, on_callback: &mut dyn FnMut(Callback) -> Reply) {
    use std::io::Write;
    let _ = listener.set_nonblocking(true);
    let end = std::time::Instant::now() + limit;
    while std::time::Instant::now() < end && keep_waiting() {
        match listener.accept() {
            Ok((mut s, _)) => {
                let _ = s.set_nonblocking(false);
                let head = read_head(&mut s);
                let reply = on_callback(parse_callback_line(head.lines().next().unwrap_or("")));
                let _ = s.write_all(http_response(reply.status, &reply.html).as_bytes());
                let _ = s.flush();
                if reply.stop {
                    return;
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Завершить вход: проверить `state`, обменять код на токены, сохранить refresh token, запомнить почту.
///
/// `keep_on_mismatch`: ответ с чужим `state` не отменяет начатый вход. Нужно для адреса `/?code=…`: он открыт без токена,
/// и запрос со стороннего сайта или из сети не должен сбивать вход, который человек как раз проходит. Через API
/// (с токеном) неудача, как и раньше, сбрасывает начатый вход.
pub(super) fn finish_login(ctx: &Ctx, code: &str, state: &str, keep_on_mismatch: bool) -> Result<LoginOutcome, (u16, String)> {
    let p = {
        let mut g = ctx.oauth.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref().map(|p| ct_eq(&p.state, state)) {
            None => return Err((400, "sign-in was not started: press the sign-in button first".to_string())),
            Some(false) if keep_on_mismatch => return Err((400, "the sign-in answer does not match the one that was started; press the button again".into())),
            Some(_) => g.take().expect("checked above"),
        }
    };
    if !ct_eq(&p.state, state) {
        return Err((400, "the sign-in answer does not match the one that was started; press the button again".into()));
    }
    if p.at.elapsed() > Duration::from_secs(900) {
        return Err((400, "the sign-in took too long; press the button again".into()));
    }
    let c = load_client(ctx)?;
    let t = crate::auth::finish(&c, code, &p.redirect, &p.verifier).map_err(|e| (400, e))?;
    let rt = t.refresh.ok_or((400, "Google returned no refresh token: remove the app in your Google account permissions and sign in again".to_string()))?;
    use crate::provider::Provider;
    let (email, _) = crate::provider::Google::new(t.access.clone()).whoami().map_err(|e| (502, format!("cannot read the Google account: {e}")))?;
    if email.is_empty() {
        return Err((502, "Google did not tell which account this is; try again".into()));
    }
    let conn = db(ctx)?;
    let existed = config::account_exists(&conn, "google", &email);
    let id = config::ensure_account(&conn, &email).map_err(|e| (500, e))?;
    config::save_token_in(&ctx.dir, id, &rt).map_err(|e| (500, e))?;
    let _ = queue_sync(ctx, None, false); // вход выполнен: проверить всё сразу
    let o = outcome(p.add, existed, email);
    *ctx.login_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(json!({"email": o.email, "already_added": o.already_added, "attempt": p.attempt}));
    Ok(o)
}

pub(super) fn api_google_finish(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let url = body_json(req)?["redirect_url"].as_str().unwrap_or("").to_string();
    let (code, state) = parse_redirect(&url).map_err(|e| (400, e))?;
    let o = finish_login(ctx, &code, &state, false)?;
    Ok(json!({"ok": true, "email": o.email, "already_added": o.already_added}))
}

pub(super) fn api_google_logout(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req).unwrap_or(Value::Null);
    let id = match db(ctx) {
        Ok(c) => acc_arg(&c, b.get("account")).or_else(|e| if b.get("account").map_or(false, |v| !v.is_null()) { Err(e) } else { Ok(1) })?,
        Err(_) => 1,
    };
    config::remove_token_in(&ctx.dir, id).map_err(|e| (500, e))?;
    Ok(json!({"ok": true}))
}

#[cfg(test)]
mod callback_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::{Arc, Mutex};

    /// Sends one request line to the listener and returns the whole answer (the server closes after it).
    fn get(port: u16, target: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    #[test]
    fn callback_line_parsing() {
        assert_eq!(parse_callback_line("GET /?code=a%2Fb&state=s HTTP/1.1"), Callback::Code { code: "a/b".into(), state: "s".into() });
        assert_eq!(parse_callback_line("GET /?error=access_denied&state=s HTTP/1.1"), Callback::Error { error: "access_denied".into(), state: "s".into() });
        assert_eq!(parse_callback_line("GET /?code=a HTTP/1.1"), Callback::Code { code: "a".into(), state: String::new() }, "no state: refused later as a mismatch");
        assert_eq!(parse_callback_line("GET /favicon.ico HTTP/1.1"), Callback::Ignore, "favicon");
        assert_eq!(parse_callback_line("GET /?code=&state=s HTTP/1.1"), Callback::Ignore, "empty code");
        assert_eq!(parse_callback_line("GET /?state=s HTTP/1.1"), Callback::Ignore, "no code and no error");
        assert_eq!(parse_callback_line("POST /?code=a&state=s HTTP/1.1"), Callback::Ignore, "only GET");
        assert_eq!(parse_callback_line("garbage"), Callback::Ignore);
        assert_eq!(parse_callback_line(""), Callback::Ignore);
    }

    #[test]
    fn callback_page_is_escaped_and_sent_as_html() {
        let page = callback_page("Вход не удался: <script>alert(\"x\")&</script>");
        assert!(!page.contains("<script>"), "raw tag must not reach the browser");
        assert!(page.contains("&lt;script&gt;alert(&quot;x&quot;)&amp;&lt;/script&gt;"));
        let r = http_response(400, &page);
        assert!(r.starts_with("HTTP/1.1 400 Bad Request\r\n"));
        assert!(r.contains("Content-Type: text/html; charset=utf-8\r\n"));
        assert!(r.contains(&format!("Content-Length: {}\r\n", page.len())));
        assert!(r.ends_with(&page));
        assert_eq!(html_escape("a'b"), "a&#39;b");
    }

    #[test]
    fn callback_reaches_handler_then_port_closes() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let h = std::thread::spawn(move || {
            wait_for_callback(&l, Duration::from_secs(10), &|| true, &mut |cb| {
                seen2.lock().unwrap().push(cb);
                Reply::page(200, "ok".into(), true)
            });
        });
        let answer = get(port, "/?code=abc&state=xyz");
        h.join().unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
        assert_eq!(seen.lock().unwrap().as_slice(), &[Callback::Code { code: "abc".into(), state: "xyz".into() }]);
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "the port must be closed after the answer");
    }

    #[test]
    fn stray_requests_do_not_stop_the_wait() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let h = std::thread::spawn(move || {
            wait_for_callback(&l, Duration::from_secs(10), &|| true, &mut |cb| {
                let stop = matches!(&cb, Callback::Code { state, .. } if state == "right");
                let status = if matches!(cb, Callback::Ignore) { 404 } else if stop { 200 } else { 400 };
                seen2.lock().unwrap().push(cb);
                Reply::page(status, String::new(), stop)
            });
        });
        let a = get(port, "/favicon.ico");
        let b = get(port, "/?code=x&state=wrong");
        let c = get(port, "/?code=y&state=right");
        h.join().unwrap();
        assert!(a.starts_with("HTTP/1.1 404") && b.starts_with("HTTP/1.1 400") && c.starts_with("HTTP/1.1 200"), "{a}\n{b}\n{c}");
        assert_eq!(seen.lock().unwrap().len(), 3, "all three requests were answered, the last one ended the wait");
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    }

    #[test]
    fn time_limit_closes_the_port() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let calls = Arc::new(Mutex::new(0));
        let calls2 = calls.clone();
        let started = std::time::Instant::now();
        let h = std::thread::spawn(move || {
            wait_for_callback(&l, Duration::from_millis(300), &|| true, &mut |_| {
                *calls2.lock().unwrap() += 1;
                Reply::page(200, String::new(), true)
            });
        });
        h.join().unwrap();
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(*calls.lock().unwrap(), 0, "nothing came, nothing was handled");
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "the port must be closed at the time limit");
    }

    #[test]
    fn silent_connection_does_not_hold_the_real_answer() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            wait_for_callback(&l, Duration::from_secs(10), &|| true, &mut |cb| {
                let stop = matches!(cb, Callback::Code { .. });
                Reply::page(if stop { 200 } else { 404 }, String::new(), stop)
            });
        });
        // a stray client connects first and sends nothing; it is accepted before the real answer
        let _silent = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let started = std::time::Instant::now();
        let answer = get(port, "/?code=abc&state=xyz");
        h.join().unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(started.elapsed() < Duration::from_secs(4), "the silent connection costs HEAD_WAIT (1 s), not 5 s: {:?}", started.elapsed());
    }
}

#[cfg(test)]
mod client_tests {
    use super::*;
    fn user() -> crate::auth::Client {
        crate::auth::Client { id: "123-abc.apps.googleusercontent.com".into(), secret: "s".into(), auth_uri: "a".into(), token_uri: "t".into() }
    }
    #[test]
    fn login_mode_parsing() {
        use crate::auth::LoginMode::*;
        // 2 and 3 are known accounts (3 has a label instead of an email); anything else is unresolvable
        let mail = |v: &Value| -> Result<Option<String>, String> {
            if v == &json!(2) {
                Ok(Some("x@y.z".to_string()))
            } else if v == &json!(3) {
                Ok(Some("legacy-label".to_string()))
            } else {
                Err(format!("account {v}: not found"))
            }
        };
        assert_eq!(login_mode(&Value::Null, &mail).unwrap(), Add, "no body = add");
        assert_eq!(login_mode(&json!({}), &mail).unwrap(), Add);
        assert_eq!(login_mode(&json!({"mode": "add", "account": 2}), &mail).unwrap(), Add, "a known account is accepted in add mode");
        assert_eq!(login_mode(&json!({"mode": "relogin", "account": 2}), &mail).unwrap(), Relogin(Some("x@y.z".into())));
        assert_eq!(login_mode(&json!({"mode": "relogin"}), &mail).unwrap(), Relogin(None));
        assert_eq!(login_mode(&json!({"mode": "relogin", "account": null}), &mail).unwrap(), Relogin(None), "null account = none");
        assert_eq!(login_mode(&json!({"mode": "relogin", "account": 3}), &mail).unwrap(), Relogin(None), "a label that is no email gives no hint");
        assert!(login_mode(&json!({"mode": "nope"}), &mail).is_err());
        // a mode that is not a string is an error, null included; it must not turn into "add"
        for bad in [json!(5), json!(null), json!(true), json!(["add"])] {
            let e = login_mode(&json!({"mode": bad}), &mail).unwrap_err();
            assert_eq!(e, "mode: string \"add\" or \"relogin\"", "mode {bad}");
        }
        // an account that is present but not resolvable is an error in both modes, with the resolver's text
        for acc in [json!(9), json!(-1), json!(1.5), json!({}), json!([2]), json!("nobody@x.y")] {
            let e = login_mode(&json!({"mode": "relogin", "account": acc}), &mail).unwrap_err();
            assert!(e.contains("not found"), "{acc}: {e}");
            assert!(login_mode(&json!({"account": acc}), &mail).is_err(), "add mode too: {acc}");
        }
    }

    #[test]
    fn attempt_numbers_increase() {
        let mut seq = 0u64;
        let a = next_attempt(&mut seq);
        let b = next_attempt(&mut seq);
        assert_eq!((a, b), (1, 2), "first start is attempt 1, the next is 2");
        assert!(b > a && seq == 2);
    }

    #[test]
    fn already_added_detection() {
        assert!(outcome(true, true, "a@b.c".into()).already_added);
        assert!(!outcome(true, false, "a@b.c".into()).already_added, "a new account is success");
        assert!(!outcome(false, true, "a@b.c".into()).already_added, "relogin of an existing account is expected");
    }

    #[test]
    fn client_fields_resolution() {
        let none = client_fields(None, false);
        assert_eq!((none["client"].as_bool(), none["client_builtin"].as_bool(), none["client_hint"].is_null()), (Some(false), Some(false), true));
        assert_eq!((none["client_file"].as_bool(), none["client_error"].is_null()), (Some(false), true));
        let b = client_fields(None, true);
        assert_eq!((b["client"].as_bool(), b["client_builtin"].as_bool(), b["client_hint"].is_null()), (Some(true), Some(true), true), "hint only from the user's file");
        let u = client_fields(Some(Ok(user())), true);
        assert_eq!((u["client"].as_bool(), u["client_builtin"].as_bool(), u["client_file"].as_bool()), (Some(true), Some(false), Some(true)), "a valid file replaces the built-in client");
        assert!(u["client_hint"].as_str().unwrap().ends_with("content.com"));
        assert_eq!(client_fields(Some(Ok(user())), false)["client_builtin"], false);
        // corrupt file with a built-in client present: not masked, not reported as built-in
        let bad = client_fields(Some(Err("expected value".into())), true);
        assert_eq!((bad["client"].as_bool(), bad["client_builtin"].as_bool(), bad["client_file"].as_bool()), (Some(false), Some(false), Some(true)));
        assert_eq!(bad["client_error"], "expected value");
        assert!(bad["client_hint"].is_null());
    }
}
