//! API: вход в Google.

use super::*;

pub(super) fn load_client(ctx: &Ctx) -> Result<crate::auth::Client, (u16, String)> {
    let text = std::fs::read_to_string(ctx.dir.join("client.json")).map_err(|_| (400, "Google keys are not set yet".to_string()))?;
    crate::auth::load_client(&text).map_err(|e| (400, e))
}

pub(super) fn api_google(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let client = load_client(ctx).ok();
    let email: Option<String> = conn.query_row("SELECT email FROM accounts ORDER BY id LIMIT 1", [], |r| r.get(0)).ok().filter(|e: &String| e.contains('@'));
    Ok(json!({"ok": true, "client": client.is_some(),
              "client_hint": client.map(|c| c.id.chars().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect::<String>()),
              "signed_in": config::any_token_in(&ctx.dir), "email": email,
              "redirect": format!("http://127.0.0.1:{}", ctx.port)}))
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
    let (url, verifier, state) = crate::auth::begin(&c, &redirect).map_err(|e| (500, e))?;
    *ctx.oauth.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending { provider: "google".into(), verifier, state, redirect: redirect.clone(), at: std::time::Instant::now() });
    Ok(json!({"ok": true, "url": url, "redirect": redirect}))
}

/// Что известно о каждом облаке для экрана «Подключение»: ключи и вход.
pub(super) fn api_clouds(ctx: &Ctx) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let key = config::get(&conn, "dropbox-key").unwrap_or_default();
    let accounts: Vec<Value> = config::accounts(&conn)
        .unwrap_or_default()
        .iter()
        .filter(|a| a.provider == "dropbox")
        .map(|a| json!({"id": a.id, "email": a.email, "label": a.label, "signed_in": config::has_token_in(&ctx.dir, a.id)}))
        .collect();
    Ok(json!({"ok": true, "dropbox": {"key": !key.is_empty(), "key_hint": key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<String>(),
              "accounts": accounts, "redirect": format!("http://127.0.0.1:{}/", ctx.port)}}))
}

/// Начало входа в Dropbox. Адрес возврата зарегистрирован в приложении Dropbox заранее: `http://127.0.0.1:<порт интерфейса>/`
/// на этом компьютере и `http://127.0.0.1:1/` при открытии с другого устройства (тогда адрес вставляют вручную).
pub(super) fn api_dropbox_start(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let key = config::get(&conn, "dropbox-key").map_err(|e| (500, e))?;
    if key.is_empty() {
        return Err((400, "set the Dropbox App key first".into()));
    }
    let host = req.headers.get("host").map(|h| h.rsplit_once(':').map_or(h.as_str(), |(a, _)| a).trim_matches(|c| c == '[' || c == ']')).unwrap_or("");
    let local = matches!(host, "127.0.0.1" | "localhost" | "::1" | "");
    let redirect = if local { format!("http://127.0.0.1:{}/", ctx.port) } else { "http://127.0.0.1:1/".to_string() };
    let (url, verifier, state) = crate::dropbox::begin(&key, &redirect).map_err(|e| (500, e))?;
    *ctx.oauth.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending { provider: "dropbox".into(), verifier, state, redirect: redirect.clone(), at: std::time::Instant::now() });
    Ok(json!({"ok": true, "url": url, "redirect": redirect}))
}

fn finish_dropbox(ctx: &Ctx, p: &Pending, code: &str) -> Result<String, (u16, String)> {
    use crate::provider::Provider;
    let conn = db(ctx)?;
    let key = config::get(&conn, "dropbox-key").map_err(|e| (500, e))?;
    if key.is_empty() {
        return Err((400, "the Dropbox App key is not set".into()));
    }
    let (access, refresh) = crate::dropbox::finish(&key, code, &p.redirect, &p.verifier).map_err(|e| (400, e))?;
    let (email, _) = crate::dropbox::Dropbox::new(access).whoami().map_err(|e| (502, format!("cannot read the Dropbox account: {e}")))?;
    if email.is_empty() {
        return Err((502, "Dropbox did not tell which account this is; try again".into()));
    }
    let id = config::find_or_add_account(&conn, "dropbox", &email).map_err(|e| (500, e))?;
    config::save_token_in(&ctx.dir, id, &refresh).map_err(|e| (500, e))?;
    let _ = queue_sync(ctx, None, false);
    Ok(email)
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
pub(super) fn finish_login(ctx: &Ctx, code: &str, state: &str, keep_on_mismatch: bool) -> Result<String, (u16, String)> {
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
    if p.provider == "dropbox" {
        return finish_dropbox(ctx, &p, code);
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
    let id = config::ensure_account(&conn, &email).map_err(|e| (500, e))?;
    config::save_token_in(&ctx.dir, id, &rt).map_err(|e| (500, e))?;
    let _ = queue_sync(ctx, None, false); // вход выполнен: проверить всё сразу
    Ok(email)
}

pub(super) fn api_google_finish(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let url = body_json(req)?["redirect_url"].as_str().unwrap_or("").to_string();
    let (code, state) = parse_redirect(&url).map_err(|e| (400, e))?;
    let email = finish_login(ctx, &code, &state, false)?;
    Ok(json!({"ok": true, "email": email}))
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
