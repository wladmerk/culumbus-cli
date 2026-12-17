//! API: вход в Google.

use super::*;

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
    out["redirect"] = json!(format!("http://127.0.0.1:{}", ctx.port));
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

pub(super) fn api_google_start(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let c = load_client(ctx)?;
    // интерфейс открыт с другого устройства (Tailscale): Google вернёт браузер на ЕГО 127.0.0.1, а не на этот сервер.
    // Порт 8484 там мог бы занять собственный culumbus и «съесть» код, поэтому берём порт 1: там никто не слушает,
    // браузер покажет «страница недоступна» с полным адресом, который вставляют в окно входа
    let host = req.headers.get("host").map(|h| h.rsplit_once(':').map_or(h.as_str(), |(a, _)| a).trim_matches(|c| c == '[' || c == ']')).unwrap_or("");
    let local = matches!(host, "127.0.0.1" | "localhost" | "::1" | "");
    let redirect = if local { format!("http://127.0.0.1:{}", ctx.port) } else { "http://127.0.0.1:1".to_string() };
    // optional body: {"mode": "add" | "relogin", "account": id}; no body = "add"
    let body = body_json(req)?;
    let mode = login_mode(&body, &|acc| {
        let conn = db(ctx).map_err(|e| e.1)?;
        let id = acc_arg(&conn, Some(acc)).map_err(|e| e.1)?;
        Ok(conn.query_row("SELECT email FROM accounts WHERE id=?1", [id], |r| r.get::<_, String>(0)).ok())
    })
    .map_err(|e| (400, e))?;
    let (url, verifier, state) = crate::auth::begin(&c, &redirect, &mode).map_err(|e| (500, e))?;
    *ctx.login_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let attempt = next_attempt(&mut ctx.login_seq.lock().unwrap_or_else(|e| e.into_inner()));
    *ctx.oauth.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending { verifier, state, redirect: redirect.clone(), add: mode == crate::auth::LoginMode::Add, attempt, at: std::time::Instant::now() });
    Ok(json!({"ok": true, "url": url, "redirect": redirect, "attempt": attempt}))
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

pub(super) fn already_added_text(email: &str) -> String {
    format!("this account is already connected: {email}. Choose another Google account in the browser window.")
}

/// code и state из адреса, на который Google вернул пользователя (целиком или только строка запроса).
pub fn parse_redirect(url: &str) -> Result<(String, String), String> {
    let q = url.trim().split_once('?').map_or(url.trim(), |(_, q)| q);
    let q = q.split('#').next().unwrap_or("");
    let m = parse_query(q);
    if let Some(e) = m.get("error") {
        return Err(if e == "access_denied" { "access was denied in the sign-in window".to_string() } else { format!("the sign-in answered with an error: {e}") });
    }
    match (m.get("code"), m.get("state")) {
        (Some(c), Some(s)) if !c.is_empty() => Ok((c.clone(), s.clone())),
        _ => Err("the address has no `code` and `state`: copy the whole address from the browser bar after signing in".into()),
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
        assert!(already_added_text("a@b.c").contains("a@b.c"));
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
