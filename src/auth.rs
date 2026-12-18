//! Вход OAuth для Desktop-клиента: PKCE (S256) + loopback 127.0.0.1.
//! ponytail: refresh token хранит вызывающий (пример: файл 0600); позже Secret Service.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::TcpListener;

pub const SCOPE: &str = "https://www.googleapis.com/auth/drive";

pub struct Client {
    pub id: String,
    pub secret: String,
    pub auth_uri: String,
    pub token_uri: String,
}

pub struct Tokens {
    pub access: String,
    pub refresh: Option<String>,
}

/// Читает client_secret_*.json от Google. Принимает только Desktop-клиент ("installed").
pub fn load_client(json: &str) -> Result<Client, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let i = v
        .get("installed")
        .ok_or("not a Desktop client (no \"installed\" key)")?;
    let g = |k: &str| {
        i.get(k)
            .and_then(|x| x.as_str())
            .map(String::from)
            .ok_or(format!("missing {k}"))
    };
    let (auth_uri, token_uri) = (g("auth_uri")?, g("token_uri")?);
    check_google_uri("auth_uri", &auth_uri)?;
    check_google_uri("token_uri", &token_uri)?;
    Ok(Client { id: g("client_id")?, secret: g("client_secret")?, auth_uri, token_uri })
}

/// Hosts Google uses for OAuth endpoints. Codes and tokens are sent to these URIs, so nothing else is accepted.
const GOOGLE_HOSTS: [&str; 3] = ["accounts.google.com", "oauth2.googleapis.com", "www.googleapis.com"];

/// Requires `https://<allowed host>` with an optional path/query, no userinfo, port or backslash (pure, tested).
fn check_google_uri(name: &str, uri: &str) -> Result<(), String> {
    let bad = || format!("{name} must be an https URL on a Google host ({}), got {uri:?}", GOOGLE_HOSTS.join(", "));
    let rest = uri.strip_prefix("https://").ok_or_else(bad)?;
    if uri.contains('\\') || uri.contains('#') || uri.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') || authority.contains(':') {
        return Err(bad());
    }
    if GOOGLE_HOSTS.iter().any(|h| authority.eq_ignore_ascii_case(h)) {
        Ok(())
    } else {
        Err(bad())
    }
}

/// Constant-time string comparison (state values).
pub(crate) fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// Google endpoints used for a client built from bare id and secret (same as `/api/google/client`).
const AUTH_URI: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

/// Pure part of `builtin_client`: both values must be present and non-blank.
pub fn builtin_client_from(id: Option<&str>, secret: Option<&str>) -> Option<Client> {
    let (id, secret) = (id?.trim(), secret?.trim());
    if id.is_empty() || secret.is_empty() {
        return None;
    }
    Some(Client { id: id.into(), secret: secret.into(), auth_uri: AUTH_URI.into(), token_uri: TOKEN_URI.into() })
}

/// OAuth client compiled into the binary (build with `CULUMBUS_GOOGLE_CLIENT_ID` and `CULUMBUS_GOOGLE_CLIENT_SECRET`
/// exported; never commit real values). `None` in ordinary builds.
pub fn builtin_client() -> Option<Client> {
    builtin_client_from(option_env!("CULUMBUS_GOOGLE_CLIENT_ID"), option_env!("CULUMBUS_GOOGLE_CLIENT_SECRET"))
}

/// Resolution order: the user's `client.json` text (if the file exists, it wins and must be valid), else the built-in client.
/// Limit: a refresh token is bound to the client that issued it. If the client changes after sign-in (own `client.json`
/// saved over the built-in one, or the reverse), Google answers `invalid_client`/`unauthorized_client`/`invalid_grant`;
/// all three count as "sign in again" (`is_reauth_error`), there is no silent fallback to the other client.
pub fn pick_client(user_json: Option<&str>, builtin: Option<Client>) -> Result<Client, String> {
    match user_json {
        Some(t) => load_client(t),
        None => builtin.ok_or_else(|| "no OAuth client: Google keys are not set".to_string()),
    }
}

pub(crate) fn random_b64() -> Result<String, String> {
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| e.to_string())?;
    Ok(B64.encode(b))
}

pub fn challenge(verifier: &str) -> String {
    B64.encode(Sha256::digest(verifier.as_bytes()))
}

pub(crate) fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let (mut o, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let h = if b[i] == b'%' && i + 2 < b.len() + 0 + 1 && i + 2 <= b.len() - 1 {
            std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        } else {
            None
        };
        match (h, b[i]) {
            (Some(x), _) => {
                o.push(x);
                i += 3;
            }
            (None, b'+') => {
                o.push(b' ');
                i += 1;
            }
            (None, c) => {
                o.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&o).into_owned()
}

/// Why the sign-in is started: it decides what Google shows (the `prompt` parameter).
#[derive(Clone, Debug, PartialEq)]
pub enum LoginMode {
    /// Add an account (or the very first sign-in): Google must show its account chooser, otherwise a single active
    /// browser session silently signs in the account that is already connected.
    Add,
    /// Sign an existing account in again: no chooser, the known email (when there is one) goes in as `login_hint`.
    Relogin(Option<String>),
}

/// `prompt` and the optional `login_hint` query part for a mode (pure, tested).
/// `access_type=offline` plus a consent screen in every mode: otherwise Google may not return a refresh token again.
pub fn prompt_params(mode: &LoginMode) -> String {
    match mode {
        LoginMode::Add => "&prompt=select_account%20consent".to_string(),
        LoginMode::Relogin(Some(e)) if !e.trim().is_empty() => format!("&prompt=consent&login_hint={}", enc(e.trim())),
        LoginMode::Relogin(_) => "&prompt=consent".to_string(),
    }
}

pub fn auth_url(c: &Client, redirect: &str, challenge: &str, state: &str, mode: &LoginMode) -> String {
    format!(
        "{}?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={}&code_challenge_method=S256&state={}&access_type=offline{}",
        c.auth_uri,
        enc(&c.id),
        enc(redirect),
        enc(SCOPE),
        challenge,
        state,
        prompt_params(mode)
    )
}

/// Parses the first line of a loopback HTTP request and returns the code. "no code" = foreign request (favicon, wrong or missing state): keep waiting.
pub fn parse_callback(req: &str, state: &str) -> Result<String, String> {
    let line = req.lines().next().unwrap_or("");
    let target = line.split_whitespace().nth(1).ok_or("bad request")?;
    let q = target.split_once('?').map(|x| x.1).unwrap_or("");
    let (mut code, mut st, mut err) = (None, None, None);
    for kv in q.split('&') {
        if let Some((k, v)) = kv.split_once('=') {
            match k {
                "code" => code = Some(dec(v)),
                "state" => st = Some(dec(v)),
                "error" => err = Some(dec(v)),
                _ => {}
            }
        }
    }
    // A request without the right state is foreign: ignore it ("no code"), never let it end the sign-in.
    if !st.as_deref().is_some_and(|s| ct_eq(s, state)) {
        return Err("no code".into());
    }
    if let Some(e) = err {
        return Err(e);
    }
    code.ok_or_else(|| "no code".into())
}

/// How long a sign-in may wait for the browser (same as the daemon sign-in).
const LOGIN_WAIT: std::time::Duration = std::time::Duration::from_secs(900);
/// A client that connects and stays silent must not block the sign-in.
const READ_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn wait_code(l: &TcpListener, state: &str) -> Result<String, String> {
    wait_code_until(l, state, std::time::Instant::now() + LOGIN_WAIT)
}

fn wait_code_until(l: &TcpListener, state: &str, deadline: std::time::Instant) -> Result<String, String> {
    l.set_nonblocking(true).map_err(|e| e.to_string())?;
    loop {
        if std::time::Instant::now() >= deadline {
            return Err("sign-in timed out".into());
        }
        let mut s = match l.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        let _ = s.set_nonblocking(false);
        // never wait past the overall deadline
        let left = deadline.saturating_duration_since(std::time::Instant::now()).max(std::time::Duration::from_millis(50));
        let _ = s.set_read_timeout(Some(READ_WAIT.min(left)));
        let _ = s.set_write_timeout(Some(READ_WAIT.min(left)));
        let mut buf = [0u8; 4096];
        let n = match s.read(&mut buf) {
            Ok(n) => n,
            Err(_) => continue, // timeout or reset: next connection
        };
        let r = parse_callback(&String::from_utf8_lossy(&buf[..n]), state);
        // "bad request" (empty or garbled request) is foreign too: it must not end the sign-in
        if matches!(&r, Err(e) if e == "no code" || e == "bad request") {
            let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\nBad request.");
            continue;
        }
        let _ = s.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\nOK, you can close this tab.",
        );
        return r;
    }
}

fn token_call(c: &Client, form: &[(&str, &str)]) -> Result<serde_json::Value, String> {
    match crate::drive::agent().post(&c.token_uri).send_form(form) {
        Ok(r) => r.into_json().map_err(|e| e.to_string()),
        Err(ureq::Error::Status(code, r)) => {
            Err(format!("{code}: {}", r.into_string().unwrap_or_default()))
        }
        Err(e) => Err(e.to_string()),
    }
}

fn tokens(j: &serde_json::Value) -> Result<Tokens, String> {
    let access = j["access_token"]
        .as_str()
        .ok_or("no access_token in response")?
        .to_string();
    Ok(Tokens {
        access,
        refresh: j["refresh_token"].as_str().map(String::from),
    })
}

/// Полный вход: слушатель на случайном порту, браузер, обмен code на токены.
pub fn login(c: &Client, mode: &LoginMode) -> Result<Tokens, String> {
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = l.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let (url, verifier, state) = begin(c, &redirect, mode)?;
    println!("Open in browser if it did not open:\n{url}");
    let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
    let code = wait_code(&l, &state)?;
    finish(c, &code, &redirect, &verifier)
}

/// Начало входа: адрес страницы Google, секрет PKCE (`verifier`) и `state`. Их хранит вызывающий до возврата `code`.
/// Так вход ведёт и браузерный интерфейс (демон принимает `code` на своём порту или по вставленному адресу).
pub fn begin(c: &Client, redirect: &str, mode: &LoginMode) -> Result<(String, String, String), String> {
    let verifier = random_b64()?;
    let state = random_b64()?;
    let url = auth_url(c, redirect, &challenge(&verifier), &state, mode);
    Ok((url, verifier, state))
}

/// Обмен `code` на токены. `redirect` тот же, что в `begin`.
pub fn finish(c: &Client, code: &str, redirect: &str, verifier: &str) -> Result<Tokens, String> {
    let j = token_call(
        c,
        &[
            ("code", code),
            ("client_id", c.id.as_str()),
            ("client_secret", c.secret.as_str()),
            ("redirect_uri", redirect),
            ("grant_type", "authorization_code"),
            ("code_verifier", verifier),
        ],
    )?;
    tokens(&j)
}

/// Does this refresh error mean the stored refresh token is unusable and the user must sign in again?
/// `invalid_grant`: token revoked or expired. `invalid_client`/`unauthorized_client`: the token belongs to another OAuth client
/// (the keys were switched between the built-in and the user's own after sign-in).
pub fn is_reauth_error(err: &str) -> bool {
    ["invalid_grant", "invalid_client", "unauthorized_client"].iter().any(|k| err.contains(k))
}

/// Временная ошибка (стоит повторить): сбой сервера 5xx, 429 или сеть. 4xx вроде `invalid_grant` не повторяем.
pub fn retryable(err: &str) -> bool {
    err.starts_with('5') || err.starts_with("429") || !err.chars().next().map_or(false, |c| c.is_ascii_digit())
}

/// Новый access token по refresh token. Ошибка, для которой `is_reauth_error` истинно, = нужен повторный вход.
/// Временные сбои Google повторяются с нарастающей паузой (1, 2, 4, 8 с).
pub fn refresh(c: &Client, refresh_token: &str) -> Result<String, String> {
    let form = [
        ("client_id", c.id.as_str()),
        ("client_secret", c.secret.as_str()),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];
    let mut last = String::new();
    for n in 0..5u32 {
        match token_call(c, &form) {
            Ok(j) => return Ok(tokens(&j)?.access),
            Err(e) if retryable(&e) && n < 4 => {
                eprintln!("token refresh failed ({}), retry {} in {}s", e.lines().next().unwrap_or(""), n + 1, 1u64 << n);
                std::thread::sleep(std::time::Duration::from_secs(1 << n));
                last = e;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_rfc7636_vector() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn retry_classification() {
        assert!(retryable("500: {\"error\": \"internal_failure\"}"));
        assert!(retryable("503: unavailable"));
        assert!(retryable("429: slow down"));
        assert!(retryable("Network Error: Connection refused"));
        assert!(!retryable("400: {\"error\": \"invalid_grant\"}"));
        assert!(!retryable("401: {\"error\": \"invalid_client\"}"));
        assert!(!retryable("401: unauthorized"));
        assert!(!retryable("403: forbidden"));
    }

    #[test]
    fn encode_decode() {
        assert_eq!(dec("4%2F0A+b%D0%B6"), "4/0A bж");
        assert_eq!(dec("100%"), "100%");
        assert_eq!(dec("%4"), "%4");
        assert_eq!(dec(&enc("a b/ж&=")), "a b/ж&=");
    }

    #[test]
    fn callback() {
        let ok = "GET /?code=4%2F0Ab&state=S&scope=x HTTP/1.1\r\nHost: x\r\n\r\n";
        assert_eq!(parse_callback(ok, "S").unwrap(), "4/0Ab");
        assert_eq!(parse_callback(ok, "T").unwrap_err(), "no code", "wrong state is ignored");
        assert_eq!(parse_callback("GET /?code=x HTTP/1.1", "S").unwrap_err(), "no code", "code without state is ignored");
        assert_eq!(parse_callback("GET /?error=x HTTP/1.1", "S").unwrap_err(), "no code", "error without state is ignored");
        assert_eq!(parse_callback("GET /?error=x&state=Z HTTP/1.1", "S").unwrap_err(), "no code", "error with foreign state is ignored");
        assert_eq!(
            parse_callback("GET /?error=access_denied&state=S HTTP/1.1", "S").unwrap_err(),
            "access_denied"
        );
        assert_eq!(
            parse_callback("GET /favicon.ico HTTP/1.1", "S").unwrap_err(),
            "no code"
        );
    }

    #[test]
    fn reauth_errors() {
        for e in ["400: {\"error\": \"invalid_grant\"}", "401: {\"error\":\"invalid_client\"}", "400: unauthorized_client: x"] {
            assert!(is_reauth_error(e), "{e}");
        }
        for e in ["503: backend error", "network is unreachable", "429: rate limit", "400: invalid_request"] {
            assert!(!is_reauth_error(e), "{e}");
        }
    }

    #[test]
    fn client_file() {
        let j = r#"{"installed":{"client_id":"id","client_secret":"s","auth_uri":"https://accounts.google.com/o/oauth2/auth","token_uri":"https://oauth2.googleapis.com/token"}}"#;
        let c = load_client(j).unwrap();
        assert_eq!((c.id.as_str(), c.token_uri.as_str()), ("id", "https://oauth2.googleapis.com/token"));
        assert!(load_client(r#"{"web":{}}"#).is_err());
        // pick_client / builtin_client_from: pure resolution
        assert!(builtin_client_from(None, Some("s")).is_none());
        assert!(builtin_client_from(Some("i"), None).is_none());
        assert!(builtin_client_from(Some(" "), Some("s")).is_none());
        assert!(builtin_client_from(Some("i"), Some("")).is_none());
        let b = builtin_client_from(Some("bid"), Some("bsec")).unwrap();
        assert_eq!((b.id.as_str(), b.token_uri.as_str()), ("bid", TOKEN_URI));
        assert_eq!(pick_client(Some(j), builtin_client_from(Some("bid"), Some("bsec"))).unwrap().id, load_client(j).unwrap().id);
        assert_eq!(pick_client(None, builtin_client_from(Some("bid"), Some("bsec"))).unwrap().id, "bid");
        assert!(pick_client(None, None).is_err());
        assert!(pick_client(Some("garbage"), builtin_client_from(Some("bid"), Some("bsec"))).is_err(), "bad user file is not masked");
        let u = auth_url(&c, "http://127.0.0.1:1", "CH", "ST", &LoginMode::Add);
        assert!(u.contains("code_challenge=CH&code_challenge_method=S256&state=ST"));
        assert!(u.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A1"));
        // add: account chooser + consent, offline access kept, no login_hint
        assert!(u.contains("access_type=offline&prompt=select_account%20consent") && !u.contains("login_hint"), "{u}");
        // relogin: consent only, the known email as a hint (URL-encoded)
        let r = auth_url(&c, "http://127.0.0.1:1", "CH", "ST", &LoginMode::Relogin(Some("a+b@gmail.com".into())));
        assert!(r.ends_with("access_type=offline&prompt=consent&login_hint=a%2Bb%40gmail.com"), "{r}");
        assert!(!r.contains("select_account"));
        // relogin without a usable email: no hint
        for m in [LoginMode::Relogin(None), LoginMode::Relogin(Some("  ".into()))] {
            let u = auth_url(&c, "http://127.0.0.1:1", "CH", "ST", &m);
            assert!(u.ends_with("access_type=offline&prompt=consent"), "{u}");
        }
    }

    #[test]
    fn client_uris_are_restricted() {
        let mk = |a: &str, t: &str| format!(r#"{{"installed":{{"client_id":"i","client_secret":"s","auth_uri":"{}","token_uri":"{}"}}}}"#, a.replace('\\', "\\\\"), t.replace('\\', "\\\\"));
        let (a, t) = ("https://accounts.google.com/o/oauth2/auth", "https://oauth2.googleapis.com/token");
        assert!(load_client(&mk(a, t)).is_ok());
        assert!(load_client(&mk(a, "https://www.googleapis.com/oauth2/v4/token")).is_ok());
        for bad in [
            "http://accounts.google.com/o",
            "https://evil.com/token",
            "https://accounts.google.com.evil.com/o",
            "https://accounts.google.com@evil.com/",
            "https://evil.com\\@accounts.google.com/",
            "https://accounts.google.com:444/o",
            "https://a",
            "accounts.google.com",
            "https://accounts.google.com#@evil.com",
        ] {
            let e = load_client(&mk(a, bad)).err().unwrap();
            assert!(e.contains("token_uri"), "{bad}: {e}");
            assert!(load_client(&mk(bad, t)).err().unwrap().contains("auth_uri"), "{bad}");
        }
    }

    #[test]
    fn wait_code_ignores_foreign_and_silent_clients() {
        use std::net::TcpStream;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let _silent = TcpStream::connect(("127.0.0.1", port)).unwrap(); // never sends
            for q in ["GET\r\n\r\n", "GET /?error=x HTTP/1.1\r\n\r\n", "GET /?code=bad&state=W HTTP/1.1\r\n\r\n", "GET /?code=good&state=S HTTP/1.1\r\n\r\n"] {
                let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
                c.write_all(q.as_bytes()).unwrap();
                let mut r = String::new();
                let _ = c.read_to_string(&mut r);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        });
        let dl = std::time::Instant::now() + std::time::Duration::from_secs(20);
        assert_eq!(wait_code_until(&l, "S", dl).unwrap(), "good");
        h.join().unwrap();
        let l2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let e = wait_code_until(&l2, "S", std::time::Instant::now() + std::time::Duration::from_millis(300)).unwrap_err();
        assert_eq!(e, "sign-in timed out");
    }
}
