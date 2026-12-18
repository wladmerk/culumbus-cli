//! Отчёт о проблеме: текст для GitHub issue без секретов и личных данных.
//! Ничего не отправляется само: текст показывается, человек решает, куда его отдать.
use crate::{config, events};
use rusqlite::Connection;
use serde_json::Value;

/// Куда отправлять отчёты.
pub const REPO: &str = "wladmerk/culumbus-cli";
/// Сколько символов тела помещаем в адрес страницы нового issue (длиннее браузеры не берут).
const URL_BODY_MAX: usize = 5500;

#[derive(Debug)]
pub struct Report {
    pub title: String,
    pub body: String,
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-_.~+/=".contains(c)
}

/// Заменяет секреты и личные данные: токены Google, ключи клиента, почту, домашнюю папку, имя пользователя.
pub fn scrub(text: &str, home: &str, user: &str, extra: &[String]) -> String {
    let mut s = text.to_string();
    for x in extra.iter().filter(|x| x.len() > 3) {
        s = s.replace(x.as_str(), "<скрыто>");
    }
    if home.len() > 1 {
        s = s.replace(home, "~");
    }
    let mut out = String::with_capacity(s.len());
    let mut word = String::new();
    let flush = |w: &mut String, out: &mut String| {
        if !w.is_empty() {
            out.push_str(&scrub_word(w, user));
            w.clear();
        }
    };
    for c in s.chars() {
        if is_word(c) || c == '@' || c == ':' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// True if a bare value (no key) looks like a credential.
fn secret_value(w: &str) -> bool {
    let lower = w.to_ascii_lowercase();
    lower.starts_with("ya29.")
        || lower.starts_with("1//")
        || lower.starts_with("gocspx-")
        || lower.contains(".apps.googleusercontent.com")
        || lower.starts_with("ghp_")
        || lower.starts_with("github_pat_")
        || lower.starts_with("bearer")
        || (w.len() >= 32 && w.chars().all(|c| c.is_ascii_hexdigit()))
        || (w.len() >= 40 && w.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) && w.chars().any(|c| c.is_ascii_digit()))
}

/// True if a key name says its value is a credential, whatever the value looks like.
fn secret_key(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    ["password", "passwd", "secret", "token", "apikey", "api_key", "authorization"].iter().any(|n| k.contains(n))
}

/// `key=value` / `key:value` words: masks the value (keeping the key) when the key names a credential
/// or the value itself looks like one. Returns None when nothing needs masking.
fn scrub_pair(w: &str) -> Option<String> {
    // trailing `=` is base64 padding, not a separator
    let t = w.trim_end_matches('=');
    let i = t.rfind(['=', ':'])?;
    let (key, val) = (&t[..i], &w[i + 1..]);
    if val.is_empty() || key.is_empty() {
        return None;
    }
    if secret_key(key) || secret_value(val) {
        return Some(format!("{}{}<секрет>", key, &w[i..i + 1]));
    }
    None
}

fn scrub_word(w: &str, user: &str) -> String {
    let lower = w.to_ascii_lowercase();
    let secret = secret_value(w) || lower.starts_with("token=") || lower.starts_with("code=");
    if secret {
        return "<секрет>".into();
    }
    if let Some(r) = scrub_pair(w) {
        return r;
    }
    if let Some(at) = w.find('@') {
        if at > 0 && w[at + 1..].contains('.') {
            return "<почта>".into();
        }
    }
    if user.len() > 2 && w.contains(user) {
        return w.replace(user, "<user>");
    }
    w.to_string()
}

/// Имя файла без содержимого: оставляем только расширение.
fn mask_name(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let last = path.rsplit('/').next().unwrap_or(path);
    match last.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 6 && ext.chars().all(|c| c.is_ascii_alphanumeric()) => format!("<файл>.{ext}"),
        _ => "<файл>".into(),
    }
}

/// Текст события без имён файлов и папок: в нём они встречаются (переименования, тексты ошибок ОС, «папка не найдена»).
/// Переименование целиком (оба имени), путь и связь самого события, абсолютные пути заменяются.
fn mask_detail(d: &str, path: &str, link: &str, kind: &str) -> String {
    if kind == "rename" {
        return String::new();
    }
    let mut s = d.to_string();
    if path.len() > 1 {
        s = s.replace(path, "<файл>");
    }
    if link.len() > 1 && link != "/" {
        s = s.replace(link, "<папка>");
    }
    // абсолютные пути из текстов ошибок: от «/» в начале слова до «: », « -> », кавычки или конца
    let c: Vec<char> = s.chars().collect();
    let (mut out, mut i) = (String::new(), 0);
    while i < c.len() {
        let starts = c[i] == '/' && i + 1 < c.len() && c[i + 1] != ' ' && (i == 0 || matches!(c[i - 1], ' ' | '"' | '\'' | '(' | '=' | '`'));
        if starts {
            let mut j = i;
            while j < c.len() && !c[j..].starts_with(&[':', ' ']) && !c[j..].starts_with(&[' ', '-', '>']) && !matches!(c[j], '"' | '\'' | '`') {
                j += 1;
            }
            out.push_str("<путь>");
            i = j;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

fn run(cmd: &str, args: &[&str]) -> String {
    std::process::Command::new(cmd)
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string())))
        .unwrap_or_else(|| "unknown".into())
}

fn secret_values(conn: &Connection) -> Vec<String> {
    let mut v = vec![];
    if let Ok(e) = conn.query_row("SELECT email FROM accounts ORDER BY id LIMIT 1", [], |r| r.get::<_, String>(0)) {
        v.push(e);
    }
    if let Ok(h) = std::fs::read_to_string("/etc/hostname") {
        v.push(h.trim().to_string());
    }
    v
}

fn fmt_ts(ts: i64) -> String {
    // SAFETY: localtime_r пишет только в переданный tm.
    unsafe {
        let t: libc::time_t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

/// Собирает отчёт. `status` — ответ демона (если он запущен), `with_paths` — оставить имена файлов в журнале.
pub fn build(conn: &Connection, status: Option<&Value>, title: &str, note: &str, with_paths: bool) -> Report {
    let home = std::env::var("HOME").unwrap_or_default();
    let user = std::env::var("USER").unwrap_or_default();
    let extra = secret_values(conn);
    let mut b = String::new();
    let push = |b: &mut String, s: &str| {
        b.push_str(s);
        b.push('\n');
    };
    push(&mut b, "## Что случилось");
    push(&mut b, if note.trim().is_empty() { "_(опишите: что делали, что ожидали, что получилось)_" } else { note.trim() });
    push(&mut b, "");
    push(&mut b, "## Окружение");
    push(&mut b, &format!("- culumbus: {}", env!("CARGO_PKG_VERSION")));
    push(&mut b, &format!("- ОС: {} (ядро {})", os_name(), run("uname", &["-r"])));
    let (de, session) = desktop_session();
    push(&mut b, &format!("- Рабочий стол: {} / {}", if de.is_empty() { "—" } else { &de }, if session.is_empty() { "—" } else { &session }));
    for unit in ["culumbus.service", "culumbus-tray.service"] {
        let st = run("systemctl", &["--user", "is-active", unit]);
        push(&mut b, &format!("- {unit}: {}", if st.is_empty() { "нет данных" } else { &st }));
    }
    push(&mut b, "");
    push(&mut b, "## Состояние");
    let signed_in = config::dir().map(|d| config::any_token_in(&d)).unwrap_or(false);
    push(&mut b, &format!("- Вход в Google: {}", if signed_in { "выполнен" } else { "не выполнен" }));
    push(&mut b, &format!("- Папок подключено: {}", config::links(conn).map(|l| l.len()).unwrap_or(0)));
    push(&mut b, &format!("- Корень диска: {}", if config::root_files_links(conn).map_or(false, |v| !v.is_empty()) { "синхронизируется" } else { "выключен" }));
    push(&mut b, &format!("- Конфликтов ждёт решения: {}", crate::pending::count(conn)));
    match status {
        Some(s) => {
            push(&mut b, &format!("- Демон: работает, состояние `{}`, проходов {}", s["state"].as_str().unwrap_or("?"), s["passes"]));
            if let Some(sum) = s["last_pass"]["result"]["summary"].as_str() {
                push(&mut b, &format!("- Последний проход: {sum}"));
            }
        }
        None => push(&mut b, "- Демон: не отвечает"),
    }
    push(&mut b, "");
    if let Some(c) = crate::crash::read() {
        push(&mut b, "");
        push(&mut b, "## Авария");
        push(&mut b, &format!("- {} (версия {}, поток `{}`) в {}", fmt_ts(c["ts"].as_i64().unwrap_or(0)), c["version"].as_str().unwrap_or("?"), c["thread"].as_str().unwrap_or("?"), c["location"].as_str().unwrap_or("?")));
        push(&mut b, &format!("- Сообщение: {}", c["message"].as_str().unwrap_or("?")));
        push(&mut b, "```");
        for l in c["backtrace"].as_str().unwrap_or("").lines().take(60) {
            push(&mut b, l);
        }
        push(&mut b, "```");
    }
    push(&mut b, "");
    push(&mut b, "## Настройки");
    for (k, _, _) in config::KEYS {
        let v = config::get(conn, k).unwrap_or_default();
        let shown = match *k {
            "root" => if v.is_empty() { "(пусто)".to_string() } else { "(задано)".to_string() },
            _ => v,
        };
        push(&mut b, &format!("- {k}: {shown}"));
    }
    let evs = |problems: bool, n: usize| {
        events::list(conn, &events::Filter { problems, ..Default::default() }, n).unwrap_or_default()
    };
    let line = |e: &events::Ev| {
        let place = if with_paths { e.path.clone() } else { mask_name(&e.path) };
        let link = if with_paths || e.link == "/" { e.link.clone() } else { "<папка>".to_string() };
        let d = if with_paths { e.detail.clone() } else { mask_detail(&e.detail, &e.path, &e.link, &e.kind) };
        let tail = if d.is_empty() { String::new() } else { format!(" — {d}") };
        format!("{} {:<6} {:<13} {link} {place}{tail}", fmt_ts(e.ts), e.level, e.kind)
    };
    push(&mut b, "");
    push(&mut b, "## Последние предупреждения и ошибки");
    push(&mut b, "```");
    let probs = evs(true, 20);
    if probs.is_empty() {
        push(&mut b, "(нет)");
    }
    for (_, e) in &probs {
        push(&mut b, &line(e));
    }
    push(&mut b, "```");
    push(&mut b, "");
    push(&mut b, "## Последние события");
    push(&mut b, "```");
    for (_, e) in &evs(false, 15) {
        push(&mut b, &line(e));
    }
    push(&mut b, "```");
    push(&mut b, "");
    push(&mut b, if with_paths { "_Имена файлов оставлены в отчёте._" } else { "_Имена файлов и папок скрыты, токены и почта вычищены._" });
    let body = scrub(&b, &home, &user, &extra);
    let title = if title.trim().is_empty() && crate::crash::read().is_some() {
        scrub(&format!("Авария: {}", crate::crash::read().map(|c| c["message"].as_str().unwrap_or("").to_string()).unwrap_or_default()), &home, &user, &extra).chars().take(90).collect::<String>()
    } else if title.trim().is_empty() {
        probs
            .first()
            .map(|(_, e)| {
                let d = if with_paths { e.detail.clone() } else { mask_detail(&e.detail, &e.path, &e.link, &e.kind) };
                scrub(&format!("Проблема: {} {}", e.kind, d), &home, &user, &extra).chars().take(90).collect::<String>()
            })
            .unwrap_or_else(|| "Проблема в culumbus".into())
    } else {
        scrub(title.trim(), &home, &user, &extra)
    };
    Report { title, body }
}

/// Limits of a submitted report (characters): GitHub allows 256 for a title and 65536 for a body.
pub const SUBMIT_TITLE_MAX: usize = 256;
pub const SUBMIT_BODY_MAX: usize = 60_000;

/// Checks the size of a finished report; scrubbing can lengthen text, so this runs on the final text.
pub fn check_limits(r: &Report) -> Result<(), String> {
    if r.title.chars().count() > SUBMIT_TITLE_MAX {
        return Err(format!("title is longer than {SUBMIT_TITLE_MAX} characters"));
    }
    if r.body.chars().count() > SUBMIT_BODY_MAX {
        return Err(format!("body is longer than {SUBMIT_BODY_MAX} characters"));
    }
    Ok(())
}

/// Takes the exact text the person saw (`title`, `body`) and scrubs it again on the server with the same rules
/// as `build`, so a client cannot smuggle secrets in. Over-long or empty input is an error; limits are checked
/// before and after scrubbing (scrubbing can lengthen text).
/// Intentional behaviour: the title is trimmed, and an empty title becomes "Проблема в culumbus".
pub fn prepare_submitted(conn: &Connection, title: &str, body: &str) -> Result<Report, String> {
    if title.chars().count() > SUBMIT_TITLE_MAX {
        return Err(format!("title is longer than {SUBMIT_TITLE_MAX} characters"));
    }
    if body.chars().count() > SUBMIT_BODY_MAX {
        return Err(format!("body is longer than {SUBMIT_BODY_MAX} characters"));
    }
    if body.trim().is_empty() {
        return Err("empty report".into());
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let user = std::env::var("USER").unwrap_or_default();
    let extra = secret_values(conn);
    let title = scrub(title.trim(), &home, &user, &extra);
    let title = if title.is_empty() { "Проблема в culumbus".to_string() } else { title };
    let r = Report { title, body: scrub(body, &home, &user, &extra) };
    check_limits(&r)?;
    Ok(r)
}

fn pct(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Адрес страницы нового issue с подставленным текстом (слишком длинное тело обрезается).
pub fn new_issue_url(r: &Report) -> String {
    let body: String = if r.body.chars().count() > URL_BODY_MAX {
        let mut t: String = r.body.chars().take(URL_BODY_MAX).collect();
        t.push_str("\n\n_(отчёт обрезан, полный текст скопируйте из culumbus)_");
        t
    } else {
        r.body.clone()
    };
    format!("https://github.com/{REPO}/issues/new?title={}&body={}", pct(&r.title), pct(&body))
}

/// Есть ли готовый к работе `gh`.
/// Рабочий стол и тип сеанса. Демон запущен службой systemd и часто не видит `XDG_*`: берём их из окружения
/// пользовательского systemd (туда их кладёт сеанс), а при отсутствии угадываем по `HYPRLAND_*`, `WAYLAND_DISPLAY`, `DISPLAY`.
fn desktop_session() -> (String, String) {
    let sys = std::process::Command::new("systemctl").args(["--user", "show-environment"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    let get = |k: &str| {
        std::env::var(k).ok().filter(|v| !v.is_empty()).or_else(|| sys.lines().find_map(|l| l.strip_prefix(&format!("{k}=")).map(|v| v.trim().to_string()))).unwrap_or_default()
    };
    let mut de = get("XDG_CURRENT_DESKTOP");
    if de.is_empty() && !get("HYPRLAND_INSTANCE_SIGNATURE").is_empty() {
        de = "Hyprland".into();
    }
    let mut session = get("XDG_SESSION_TYPE");
    if session.is_empty() {
        session = if !get("WAYLAND_DISPLAY").is_empty() { "wayland" } else if !get("DISPLAY").is_empty() { "x11" } else { "" }.into();
    }
    (de, session)
}

pub fn gh_ready() -> bool {
    std::process::Command::new("gh")
        .args(["auth", "status"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Создаёт issue через `gh`, возвращает адрес.
pub fn submit_gh(r: &Report) -> Result<String, String> {
    use std::io::Write;
    let mut child = std::process::Command::new("gh")
        .args(["issue", "create", "--repo", REPO, "--title", &r.title, "--body-file", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("не удалось запустить gh: {e}"))?;
    child.stdin.take().ok_or("gh: нет stdin")?.write_all(r.body.as_bytes()).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!("gh: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_and_personal_data_are_scrubbed() {
        let t = "open /home/ann/Docs/план.docx; mail ann.k@gmail.com; ya29.A0AbCdEf_ghij; 1//0gAbCdEfGhIj; \
                 123-abc.apps.googleusercontent.com GOCSPX-abc123 deadbeefdeadbeefdeadbeefdeadbeef host=mypc";
        let s = scrub(t, "/home/ann", "ann", &["mypc".to_string()]);
        assert!(!s.contains("ann.k"), "{s}");
        assert!(!s.contains("ya29"), "{s}");
        assert!(!s.contains("1//0g"), "{s}");
        assert!(!s.contains("googleusercontent"), "{s}");
        assert!(!s.contains("GOCSPX"), "{s}");
        assert!(!s.contains("deadbeef"), "{s}");
        assert!(!s.contains("mypc"), "{s}");
        assert!(!s.contains("/home/ann"), "{s}");
        assert!(s.contains("~/Docs/план.docx"), "{s}");
    }

    #[test]
    fn submitted_text_is_scrubbed_again_and_limited() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        let r = prepare_submitted(&c, " Title ya29.A0AbCdEf_ghij ", "text\nmail ann.k@gmail.com\nGOCSPX-abc123").unwrap();
        assert!(r.title.starts_with("Title ") && !r.title.contains("ya29"), "{}", r.title);
        assert!(r.body.contains("text") && !r.body.contains("ann.k") && !r.body.contains("GOCSPX"), "{}", r.body);
        assert_eq!(prepare_submitted(&c, "", "ok").unwrap().title, "Проблема в culumbus");
        assert!(prepare_submitted(&c, "t", "  ").is_err());
        assert!(prepare_submitted(&c, &"a".repeat(SUBMIT_TITLE_MAX + 1), "b").is_err());
        assert!(prepare_submitted(&c, "t", &"b ".repeat(SUBMIT_BODY_MAX)).is_err());
        // multibyte text is counted in characters, not bytes
        assert!(prepare_submitted(&c, &"я".repeat(SUBMIT_TITLE_MAX), &"ж".repeat(SUBMIT_BODY_MAX)).is_ok());
        assert!(prepare_submitted(&c, &"я".repeat(SUBMIT_TITLE_MAX + 1), "b").is_err());
        // scrubbing lengthens "ghp_x" (5 chars) to "<секрет>" (8): passes the input check, fails the output check
        let grow = "ghp_x ".repeat(SUBMIT_BODY_MAX / 6 - 100);
        assert!(grow.chars().count() <= SUBMIT_BODY_MAX);
        assert!(prepare_submitted(&c, "t", &grow).unwrap_err().contains("body"));
        let grow_t = "ghp_x ".repeat(SUBMIT_TITLE_MAX / 6);
        assert!(prepare_submitted(&c, &grow_t, "b").unwrap_err().contains("title"));
    }

    #[test]
    fn key_value_words_are_scrubbed() {
        let sc = |t: &str| scrub(t, "/home/zz", "zz", &[]);
        assert_eq!(sc("access_token=ya29.A0AbCdEf_ghij"), "access_token=<секрет>");
        assert_eq!(sc("url?x=1&refresh=1//0gAbCdEf"), "url?x=1&refresh=<секрет>");
        assert_eq!(sc("password=hunter2 ok"), "password=<секрет> ok");
        assert_eq!(sc("API_KEY:abc"), "API_KEY:<секрет>");
        assert_eq!(sc("Authorization=x"), "Authorization=<секрет>");
        assert_eq!(sc("client_secret=GOCSPX-abc123"), "client_secret=<секрет>");
        assert_eq!(sc("k=ghp_abcdef"), "k=<секрет>");
        // ordinary text and paths stay intact
        assert_eq!(sc("a/b=c"), "a/b=c");
        assert_eq!(sc("mode=fast path:/tmp/x error: 5"), "mode=fast path:/tmp/x error: 5");
        assert_eq!(sc("password= token:"), "password= token:");
        assert_eq!(sc("see https://example.org/a?b=c"), "see https://example.org/a?b=c");
    }

    #[test]
    fn names_are_masked_and_url_is_encoded() {
        assert_eq!(mask_name("a/b/План отпуска.docx"), "<файл>.docx");
        assert_eq!(mask_name("Makefile"), "<файл>");
        let r = Report { title: "a b".into(), body: "x&y\n".into() };
        let u = new_issue_url(&r);
        assert!(u.ends_with("title=a%20b&body=x%26y%0A"), "{u}");
    }

    #[test]
    fn event_details_do_not_leak_names() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        let mut c = c;
        events::add_many(
            &mut c,
            &[
                events::Ev::new(1, "Секретная папка", "rename", "Новое имя.docx", "Старое имя.docx -> Новое имя.docx (renamed on disk, replayed in the cloud)", "ok"),
                events::Ev::new(2, "Секретная папка", "error", "Паспорт.pdf", "Download: /home/ann/GoogleDrive/Секретная папка/Паспорт.pdf: Permission denied (os error 13)", "error"),
                events::Ev::new(3, "Секретная папка", "error", "", "drive folder not found: Секретная папка", "error"),
                events::Ev::new(4, "Секретная папка", "error", "", "local folder is missing: /mnt/Личное/Диск", "error"),
            ],
        )
        .unwrap();
        let r = build(&c, None, "", "", false);
        for leak in ["Старое", "Новое", "Паспорт", "Секретная", "Личное", "ann"] {
            assert!(!r.body.contains(leak) && !r.title.contains(leak), "{leak}: {}\n{}", r.title, r.body);
        }
        assert!(r.body.contains("<путь>: Permission denied"), "{}", r.body);
        assert!(r.body.contains("drive folder not found: <папка>"), "{}", r.body);
        let r2 = build(&c, None, "", "", true);
        assert!(r2.body.contains("Старое имя.docx -> Новое имя.docx"), "{}", r2.body);
    }

    #[test]
    fn report_has_no_file_names_by_default() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        let mut c = c;
        events::add_many(&mut c, &[events::Ev::new(1, "Секретная папка", "error", "Паспорт.pdf", "boom", "error")]).unwrap();
        let r = build(&c, None, "", "", false);
        assert!(!r.body.contains("Паспорт"), "{}", r.body);
        assert!(!r.body.contains("Секретная"), "{}", r.body);
        assert!(r.body.contains("<файл>.pdf"));
        assert!(r.title.starts_with("Проблема: error boom"), "{}", r.title);
        let r2 = build(&c, None, "", "", true);
        assert!(r2.body.contains("Паспорт.pdf"));
    }
}
