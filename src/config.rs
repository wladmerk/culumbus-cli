//! Пути, настройки и связи. Настройки лежат в таблице `settings`, связи в `links`.
//! Каталог настроек можно сменить переменной CULUMBUS_DIR (тесты), данных: CULUMBUS_DATA, сокета: CULUMBUS_SOCK.
use crate::auth;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};

fn e(x: rusqlite::Error) -> String {
    x.to_string()
}

fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| "HOME is not set".into())
}

pub fn dir() -> Result<PathBuf, String> {
    match std::env::var_os("CULUMBUS_DIR") {
        Some(d) => Ok(PathBuf::from(d)),
        None => Ok(home()?.join(".config/culumbus")),
    }
}

/// Копии проигравшей стороны конфликтов.
/// Путь к `culumbus`, который записывается в службы systemd. Из AppImage запущенный `culumbus` лежит во временном
/// монтировании (`/tmp/.mount_…`), которое исчезает при выходе: служба тогда не стартует. Окно кладёт постоянную копию
/// в `<data>/bin/culumbus`, её и берём.
pub fn service_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().and_then(std::fs::canonicalize).map_err(|e| e.to_string())?;
    if exe.to_string_lossy().contains("/.mount_") {
        let stable = data_dir()?.join("bin/culumbus");
        if stable.is_file() {
            return Ok(stable);
        }
        return Err("culumbus runs from a temporary AppImage mount and there is no permanent copy: start the culumbus window once".into());
    }
    if refuse_dev_exe(&exe, std::env::var_os("CULUMBUS_ALLOW_DEV_SERVICE").is_some_and(|v| v == "1")) {
        return Err(format!(
            "refusing to write a service for a development/test binary ({}): install the package or set CULUMBUS_ALLOW_DEV_SERVICE=1",
            exe.display()
        ));
    }
    Ok(exe)
}

/// True for cargo build outputs (`.../target/debug/...`, `.../target/release/...`, also `target/debug/deps/...`).
pub fn is_dev_exe(path: &Path) -> bool {
    let parts: Vec<_> = path.components().map(|c| c.as_os_str()).collect();
    parts.windows(2).any(|w| w[0] == "target" && (w[1] == "debug" || w[1] == "release"))
}

/// True when the binary must be refused: it is a development binary and the override is not set.
fn refuse_dev_exe(path: &Path, allow: bool) -> bool {
    !allow && is_dev_exe(path)
}

#[cfg(test)]
thread_local! {
    /// Per-thread data dir for unit tests: avoids mutating the process environment from parallel tests.
    pub(crate) static TEST_DATA_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

pub fn data_dir() -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Some(d) = TEST_DATA_DIR.with(|c| c.borrow().clone()) {
        return Ok(d);
    }
    match std::env::var_os("CULUMBUS_DATA") {
        Some(d) => Ok(PathBuf::from(d)),
        None => Ok(home()?.join(".local/share/culumbus")),
    }
}

pub fn db_path() -> Result<PathBuf, String> {
    Ok(dir()?.join("state.db"))
}

pub fn client_path() -> Result<PathBuf, String> {
    Ok(dir()?.join("client.json"))
}

pub fn token_path() -> Result<PathBuf, String> {
    Ok(dir()?.join("token.json"))
}

/// Сокет демона: $XDG_RUNTIME_DIR/culumbus.sock, иначе в каталоге настроек.
pub fn socket_path() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("CULUMBUS_SOCK") {
        return Ok(PathBuf::from(p));
    }
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(r) => Ok(PathBuf::from(r).join("culumbus.sock")),
        None => Ok(dir()?.join("culumbus.sock")),
    }
}

/// Сокет для окна (JSON-API без токена, защита: права 0600): `CULUMBUS_UI_SOCK`, иначе `$XDG_RUNTIME_DIR/culumbus-ui.sock`,
/// иначе в каталоге настроек.
pub fn ui_socket_path() -> Result<PathBuf, String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let custom = std::env::var_os("CULUMBUS_UI_SOCK").map(PathBuf::from);
    Ok(pick_ui_socket(custom, runtime, dir()?))
}

/// Чистый выбор пути сокета окна (без чтения окружения, чтобы проверять тестом).
fn pick_ui_socket(custom: Option<PathBuf>, runtime: Option<PathBuf>, settings: PathBuf) -> PathBuf {
    if let Some(p) = custom {
        return p;
    }
    match runtime {
        Some(r) => r.join("culumbus-ui.sock"),
        None => settings.join("culumbus-ui.sock"),
    }
}

#[cfg(test)]
mod ui_socket_tests {
    use super::*;

    #[test]
    fn ui_socket_path_choice() {
        let settings = PathBuf::from("/cfg");
        // явный путь важнее всего
        assert_eq!(pick_ui_socket(Some("/x/s.sock".into()), Some("/run/u".into()), settings.clone()), PathBuf::from("/x/s.sock"));
        // иначе каталог времени выполнения
        assert_eq!(pick_ui_socket(None, Some("/run/u".into()), settings.clone()), PathBuf::from("/run/u/culumbus-ui.sock"));
        // иначе каталог настроек
        assert_eq!(pick_ui_socket(None, None, settings), PathBuf::from("/cfg/culumbus-ui.sock"));
    }
}

/// Записать файл с секретом (права 0600).
pub fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // `mode` действует только при создании: файл, оставшийся от прежней версии или созданный вручную, подтягиваем до 0600
    f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600)).map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(data).map_err(|e| e.to_string())
}

/// Папка синхронизации не должна содержать каталоги настроек и данных программы (в них вход в Google и токен интерфейса:
/// они ушли бы на Drive) и лежать внутри них. Пути сравниваются после разрешения ссылок.
pub fn check_not_app_dir(local_dir: &str) -> Result<(), String> {
    check_not_in(local_dir, &[dir()?, data_dir()?])?;
    check_not_sensitive(local_dir, &home()?)
}

/// Create a link folder only after it passed the app-dir and secret-folder checks (nothing is created on refusal).
pub fn create_checked_dir(local_dir: &str) -> Result<(), String> {
    create_checked_dir_with(local_dir, &[dir()?, data_dir()?], &home()?)
}

fn create_checked_dir_with(local_dir: &str, app_dirs: &[PathBuf], home: &Path) -> Result<(), String> {
    check_not_in(local_dir, app_dirs)?;
    check_not_sensitive(local_dir, home)?;
    std::fs::create_dir_all(local_dir).map_err(|e| format!("{local_dir}: {e}"))
}

/// Real path of the deepest existing ancestor plus the non-existing tail (resolves symlinks where possible).
fn real(p: &Path) -> PathBuf {
    let mut tail = vec![];
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(c) = std::fs::canonicalize(&cur) {
            return tail.iter().rev().fold(c, |a, t| a.join(t));
        }
        match (cur.file_name().map(|n| n.to_os_string()), cur.parent().map(Path::to_path_buf)) {
            (Some(n), Some(par)) => {
                tail.push(n);
                cur = par;
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// Folders (relative to `$HOME`) that hold keys, passwords or credentials. They are never allowed as a sync folder,
/// neither themselves, nor inside them, nor a parent that contains them. `.config` is forbidden only as a whole
/// (its other subfolders, such as `~/.config/Code`, are allowed; the program's own folder is checked separately).
const SENSITIVE_DIRS: &[(&str, bool)] = &[
    // (path relative to $HOME, forbid subfolders too)
    (".ssh", true),
    (".gnupg", true),
    (".aws", true),
    (".kube", true),
    (".docker", true),
    (".config", false),
    (".local/share/keyrings", true),
    (".password-store", true),
    (".mozilla", true),
    (".thunderbird", true),
];

fn check_not_sensitive(local_dir: &str, home: &Path) -> Result<(), String> {
    let l = real(Path::new(local_dir));
    let l_lex = Path::new(local_dir);
    for (rel, subdirs) in SENSITIVE_DIRS {
        let lex = home.join(rel);
        let s = real(&lex);
        // equal, or a parent that contains it (either by real or by lexical path)
        let contains = s.starts_with(&l) || lex.starts_with(l_lex);
        // inside it (only for folders that are forbidden together with their subfolders)
        let inside = *subdirs && (l.starts_with(&s) || l_lex.starts_with(&lex));
        if contains || inside {
            return Err(format!(
                "`{local_dir}` is or touches {} (it holds keys, passwords or credentials that would be uploaded to Drive): choose another folder",
                lex.display()
            ));
        }
    }
    Ok(())
}

fn check_not_in(local_dir: &str, app_dirs: &[PathBuf]) -> Result<(), String> {
    let l = real(Path::new(local_dir));
    for app in app_dirs {
        let a = real(app);
        if a.starts_with(&l) || l.starts_with(&a) {
            return Err(format!(
                "`{local_dir}` contains or lies inside the program's own folder {} (it holds your Google sign-in): choose another folder",
                app.display()
            ));
        }
    }
    Ok(())
}

// ---- аккаунты облаков ----

/// Каталог входа аккаунта: `<настройки>/accounts/<id>/` (токен). Ключи приложения Google (`client.json`) общие, лежат в `<настройки>/`.
pub fn account_dir_in(dir: &Path, id: i64) -> PathBuf {
    dir.join("accounts").join(id.to_string())
}

/// Где лежит токен аккаунта: новое место; у аккаунта 1, пока там нет файла, прежний `token.json` (после отката на старую
/// версию программы вход не пропадает, и обновление с прежней версией до переноса файлов работает).
pub fn token_file_in(dir: &Path, id: i64) -> PathBuf {
    let new = account_dir_in(dir, id).join("token.json");
    let legacy = dir.join("token.json");
    if !new.exists() && id == 1 && legacy.exists() {
        legacy
    } else {
        new
    }
}

pub fn has_token_in(dir: &Path, id: i64) -> bool {
    token_file_in(dir, id).exists()
}

/// Сохранить токен обновления аккаунта (права 0600, каталог 0700). У аккаунта 1 заодно прежний `token.json`: для отката.
pub fn save_token_in(dir: &Path, id: i64, refresh_token: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let d = account_dir_in(dir, id);
    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700));
    let body = serde_json::json!({ "refresh_token": refresh_token }).to_string();
    write_private(&d.join("token.json"), body.as_bytes())?;
    if id == 1 {
        write_private(&dir.join("token.json"), body.as_bytes())?;
    }
    Ok(())
}

/// Забыть вход аккаунта (токен; связи и файлы не трогаются). true: токен был.
pub fn remove_token_in(dir: &Path, id: i64) -> Result<bool, String> {
    let mut had = false;
    let mut files = vec![account_dir_in(dir, id).join("token.json")];
    if id == 1 {
        files.push(dir.join("token.json"));
    }
    for f in files {
        match std::fs::remove_file(&f) {
            Ok(()) => had = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", f.display())),
        }
    }
    Ok(had)
}

/// Перенос файлов входа прежней версии: `token.json` аккаунта 1 копируется в `accounts/1/`. Прежний файл остаётся (откат).
pub fn migrate_account_files_in(dir: &Path) -> Result<(), String> {
    let legacy = dir.join("token.json");
    let new = account_dir_in(dir, 1).join("token.json");
    if legacy.exists() && !new.exists() {
        let text = std::fs::read(&legacy).map_err(|e| format!("{}: {e}", legacy.display()))?;
        std::fs::create_dir_all(new.parent().unwrap_or(dir)).map_err(|e| e.to_string())?;
        write_private(&new, &text)?;
    }
    Ok(())
}

/// Client for sign-in and refresh: the user's `client.json` if it exists, else the built-in one (see `auth::pick_client`).
pub fn client_in(dir: &Path) -> Result<auth::Client, String> {
    let p = dir.join("client.json");
    let text = if p.exists() { Some(std::fs::read_to_string(&p).map_err(|e| format!("client.json ({}): {e}", p.display()))?) } else { None };
    auth::pick_client(text.as_deref(), auth::builtin_client()).map_err(|e| if text.is_none() { format!("{e}; run `culumbus login --client-file <file>`") } else { e })
}

/// Is there any client (user file or built-in)?
pub fn has_client_in(dir: &Path) -> bool {
    dir.join("client.json").exists() || auth::builtin_client().is_some()
}

/// access token по сохранённому refresh token аккаунта Google. Ошибка из `auth::is_reauth_error` (invalid_grant, invalid_client): нужен `culumbus login`.
pub fn access_token_in(dir: &Path, id: i64) -> Result<String, String> {
    let rd = |p: PathBuf, what: &str| {
        std::fs::read_to_string(&p).map_err(|e| format!("{what} ({}): {e}; run `culumbus login`", p.display()))
    };
    let c = client_in(dir)?;
    let t: serde_json::Value = serde_json::from_str(&rd(token_file_in(dir, id), "token.json")?).map_err(|e| e.to_string())?;
    auth::refresh(&c, t["refresh_token"].as_str().ok_or("no refresh_token in token.json")?)
}

pub fn access_token_for(id: i64) -> Result<String, String> {
    access_token_in(&dir()?, id)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub id: i64,
    /// "ok" | "error" | "needs_reauth" (по итогу последнего прохода).
    pub state: String,
    /// "google" (позже "onedrive")
    pub provider: String,
    pub email: String,
    /// Подпись в интерфейсе (по умолчанию почта).
    pub label: String,
}

pub fn accounts(conn: &Connection) -> Result<Vec<Account>, String> {
    let mut st = conn.prepare("SELECT id,provider,email,label,state FROM accounts ORDER BY id").map_err(e)?;
    let rows = st.query_map([], |r| Ok(Account { id: r.get(0)?, provider: r.get(1)?, email: r.get(2)?, label: r.get(3)?, state: r.get(4)? })).map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

/// Аккаунт по облаку и почте; нет такого: добавляется. Возвращает id.
pub fn find_or_add_account(conn: &Connection, provider: &str, email: &str) -> Result<i64, String> {
    if let Some(id) = conn.query_row("SELECT id FROM accounts WHERE provider=?1 AND lower(email)=lower(?2)", params![provider, email], |r| r.get(0)).optional().map_err(e)? {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO accounts(provider,email,label,root_dir,added_at) VALUES(?1,?2,?2,'',strftime('%s','now'))",
        params![provider, email],
    )
    .map_err(e)?;
    let id = conn.last_insert_rowid();
    // Freeze the computed root of a later Google account, so a label change or removal of another
    // account cannot move it. Errors are ignored: the root then stays computed.
    if provider == "google" && !is_first_of_provider(conn, id, provider)? {
        if let Ok(r) = root_for(conn, id) {
            let _ = set_root_for(conn, id, &r);
        }
    }
    Ok(id)
}

/// Is there already an account row for this provider and email (pure DB read; false on any error).
pub fn account_exists(conn: &Connection, provider: &str, email: &str) -> bool {
    conn.query_row("SELECT 1 FROM accounts WHERE provider=?1 AND lower(email)=lower(?2)", params![provider, email], |_| Ok(())).optional().ok().flatten().is_some()
}

/// Есть ли вход хоть в один аккаунт (токен нового или прежнего места).
pub fn any_token_in(dir: &Path) -> bool {
    if dir.join("token.json").exists() {
        return true;
    }
    std::fs::read_dir(dir.join("accounts")).map_or(false, |rd| rd.flatten().any(|e| e.path().join("token.json").exists()))
}

/// access token аккаунта 1 прежнего устройства (для примеров и старых мест).
pub fn access_token() -> Result<String, String> {
    access_token_for(1)
}

/// Единственный (или первый по номеру) аккаунт: для команд и экранов, которые пока работают с одним облаком.
pub fn default_account(conn: &Connection) -> Result<i64, String> {
    conn.query_row("SELECT id FROM accounts ORDER BY id LIMIT 1", [], |r| r.get(0)).optional().map_err(e)?.ok_or_else(|| "not signed in: run `culumbus login`".to_string())
}

/// Аккаунт по аргументу `--account` (номер, метка, почта или название облака, если оно одно). Не указан: единственный аккаунт;
/// их несколько: ошибка со списком.
pub fn resolve_account(conn: &Connection, arg: Option<&str>) -> Result<i64, String> {
    let all = accounts(conn)?;
    let list = || all.iter().map(|a| format!("{}: {} {}", a.id, a.provider, a.label)).collect::<Vec<_>>().join("; ");
    match arg.map(str::trim).filter(|a| !a.is_empty()) {
        None => match all.len() {
            0 => Err("not signed in: run `culumbus login`".into()),
            1 => Ok(all[0].id),
            _ => Err(format!("there are several accounts ({}): choose one with `--account`", list())),
        },
        Some(a) => {
            let hits: Vec<&Account> = all.iter().filter(|x| x.id.to_string() == a || x.label == a || x.email == a).collect();
            let hits = if hits.is_empty() { all.iter().filter(|x| x.provider == a).collect() } else { hits };
            match hits.len() {
                1 => Ok(hits[0].id),
                0 => Err(format!("no account `{a}` (accounts: {})", list())),
                _ => Err(format!("`{a}` matches several accounts ({}): use the number", list())),
            }
        }
    }
}

/// Аккаунт Google с этой почтой (добавляется, если его нет). Возвращает id.
pub fn ensure_account(conn: &Connection, email: &str) -> Result<i64, String> {
    find_or_add_account(conn, "google", email)
}

// ---- настройки ----

/// (ключ, значение по умолчанию, описание)
pub const KEYS: &[(&str, &str, &str)] = &[
    ("conflict", "cloud", "who wins a conflict: cloud | local | ask (ask: leave the file alone until you decide)"),
    ("poll-interval", "30", "seconds between daemon passes (5..3600)"),
    ("quiet-period", "30", "seconds a Google doc must be quiet in the cloud before we act on it (0..600)"),
    ("docs-format", "office", "Google docs on disk as: office | opendocument (changeable only while there are no links)"),
    ("root", "", "local root folder for `culumbus add` without --to"),
    ("ignore-defaults", "on", "built-in ignore list (lock files, temp files, ...): on | off"),
    ("tray", "off", "icon in the system tray (needs a desktop session): on | off"),
    ("tray-style", "auto", "tray icon colours: auto (black or white following the desktop theme) | light | dark | color"),
    ("update-check", "on", "daily check of GitHub for a new version, shown in `status` (nothing is installed by itself): on | off"),
    ("copies-keep-days", "30", "days to keep saved copies of the losing side of conflicts: 5 | 10 | 20 | 30 (older ones go to the trash)"),
    ("lang", "auto", "interface language: auto (follow the system) | ru | en | de"),
];

fn int_in(v: &str, lo: i64, hi: i64) -> Result<String, String> {
    let n: i64 = v.parse().map_err(|_| format!("`{v}` is not a number"))?;
    if (lo..=hi).contains(&n) {
        Ok(n.to_string())
    } else {
        Err(format!("{n} is out of range {lo}..{hi}"))
    }
}

/// Проверяет ключ и значение, возвращает значение в каноническом виде.
pub fn validate(key: &str, value: &str) -> Result<String, String> {
    match key {
        "conflict" if matches!(value, "cloud" | "local" | "ask") => Ok(value.into()),
        "conflict" => Err("conflict must be `cloud`, `local` or `ask`".into()),
        "poll-interval" => int_in(value, 5, 3600),
        "quiet-period" => int_in(value, 0, 600),
        "docs-format" if matches!(value, "office" | "opendocument") => Ok(value.into()),
        "docs-format" => Err("docs-format must be `office` or `opendocument`".into()),
        "ignore-defaults" if matches!(value, "on" | "off") => Ok(value.into()),
        "ignore-defaults" => Err("ignore-defaults must be `on` or `off`".into()),
        "tray-style" if matches!(value, "auto" | "light" | "dark" | "color") => Ok(value.into()),
        "tray-style" => Err("tray-style must be `auto`, `light`, `dark` or `color`".into()),
        "lang" if matches!(value, "auto" | "ru" | "en" | "de") => Ok(value.into()),
        "lang" => Err("lang must be `auto`, `ru`, `en` or `de`".into()),
        "update-check" if matches!(value, "on" | "off") => Ok(value.into()),
        "update-check" => Err("update-check must be `on` or `off`".into()),
        "copies-keep-days" if matches!(value, "5" | "10" | "20" | "30") => Ok(value.into()),
        "copies-keep-days" => Err("copies-keep-days must be 5, 10, 20 or 30".into()),
        "tray" if matches!(value, "on" | "off") => Ok(value.into()),
        "tray" => Err("tray must be `on` or `off`".into()),
        "root" => {
            if value.trim().is_empty() {
                return Ok(String::new());
            }
            let p = Path::new(value);
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::env::current_dir().map_err(|e| e.to_string())?.join(p)
            };
            let v = normalize_lexical(&abs);
            if v.is_empty() {
                return Err("root: `/` cannot be a root".into());
            }
            check_not_app_dir(&v)?;
            Ok(v)
        }
        _ => Err(format!("unknown key `{key}`; known: {}", KEYS.iter().map(|k| k.0).collect::<Vec<_>>().join(", "))),
    }
}

pub fn get(conn: &Connection, key: &str) -> Result<String, String> {
    let def = KEYS.iter().find(|k| k.0 == key).ok_or_else(|| validate(key, "").unwrap_err())?.1;
    let v: Option<String> =
        conn.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional().map_err(e)?;
    Ok(v.unwrap_or_else(|| def.to_string()))
}

/// True when `key` has an explicit row in `settings` (as opposed to showing its default).
pub fn is_set(conn: &Connection, key: &str) -> bool {
    conn.query_row("SELECT 1 FROM settings WHERE key=?1", [key], |_| Ok(())).optional().ok().flatten().is_some()
}

pub fn set(conn: &Connection, key: &str, value: &str) -> Result<String, String> {
    let v = validate(key, value)?;
    if key == "root" && !value.is_empty() {
        // The global root belongs to the first Google account; it must not overlap any other account's root.
        let first = first_google_account(conn)?;
        check_root_overlap(conn, &v, first)?;
    }
    if key == "docs-format" && !links(conn)?.is_empty() && get(conn, key)? != v {
        return Err("docs-format cannot be changed while links exist (the switch is not supported yet): remove them first".into());
    }
    conn.execute(
        "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=?2",
        params![key, v],
    )
    .map_err(e)?;
    Ok(v)
}

/// Служебное значение (не из KEYS), например итог последнего прохода.
pub fn put_raw(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=?2",
        params![key, value],
    )
    .map_err(e)?;
    Ok(())
}

/// Local root folder of an account. An explicit `root.<id>` wins for any account. Without it, the first
/// Google account uses the global `root`, later Google accounts `~/GoogleDrive-<name>`, and other
/// clouds `~/OneDrive` and the like, so accounts never share a folder.
pub fn root_for(conn: &Connection, acc: i64) -> Result<String, String> {
    let found = accounts(conn)?.into_iter().find(|a| a.id == acc);
    let provider = found.as_ref().map(|a| a.provider.clone()).unwrap_or_else(|| "google".into());
    if provider == "google" {
        if let Some(v) = get_raw(conn, &format!("root.{acc}"))?.filter(|v| !v.is_empty()) {
            return Ok(v);
        }
        // The first Google account keeps the global `root`; later ones get their own folder.
        if is_first_of_provider(conn, acc, &provider)? {
            return get(conn, "root");
        }
        let (label, email) = found.map(|a| (a.label, a.email)).unwrap_or_default();
        let name = unique_root_name(conn, acc, &label, &email)?;
        return Ok(home()?.join(format!("GoogleDrive-{name}")).to_string_lossy().into_owned());
    }
    if let Some(v) = get_raw(conn, &format!("root.{acc}"))?.filter(|v| !v.is_empty()) {
        return Ok(v);
    }
    let name = match provider.as_str() {
        "onedrive" => "OneDrive",
        other => other,
    };
    Ok(home()?.join(name).to_string_lossy().into_owned())
}

/// Default folder name for a later Google account, made unique against earlier ones: if an earlier
/// Google account (not the first one, which uses the global `root`) has the same default name,
/// the name gets the account id as a suffix (`name-<acc>`), so two accounts never share a folder.
fn unique_root_name(conn: &Connection, acc: i64, label: &str, email: &str) -> Result<String, String> {
    let n = default_root_name(label, email);
    let google: Vec<Account> = accounts(conn)?.into_iter().filter(|a| a.provider == "google").collect();
    let first = google.iter().map(|a| a.id).min();
    for other in google.iter().filter(|a| a.id < acc && Some(a.id) != first) {
        // Compare with the FINAL name of the earlier account (it may carry a suffix itself).
        if unique_root_name(conn, other.id, &other.label, &other.email)? == n {
            return Ok(format!("{n}-{acc}"));
        }
    }
    Ok(n)
}

/// True when `acc` has the smallest id among accounts of `provider`, or when `acc` is not an account at all.
fn is_first_of_provider(conn: &Connection, acc: i64, provider: &str) -> Result<bool, String> {
    let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM accounts WHERE id=?1)", [acc], |r| r.get(0)).map_err(e)?;
    if !exists {
        return Ok(true);
    }
    let first: i64 = conn.query_row("SELECT MIN(id) FROM accounts WHERE provider=?1", [provider], |r| r.get(0)).map_err(e)?;
    Ok(first == acc)
}

/// Sets (or resets, with an empty value) the root of an account. A "files of the Drive root" link that
/// still points at the old root is switched off in the same transaction (see `root_change`).
pub fn set_root_for(conn: &Connection, acc: i64, value: &str) -> Result<String, String> {
    set_root_for_ex(conn, acc, value).map(|(v, _)| v)
}

/// Like `set_root_for`; the flag tells that the "files of the Drive root" link was switched off.
pub fn set_root_for_ex(conn: &Connection, acc: i64, value: &str) -> Result<(String, bool), String> {
    root_change(conn, acc, || set_root_for_inner(conn, acc, value))
}

/// Runs a root write and, when it succeeded, drops a stale "files of the Drive root" link of the account
/// (its `local_dir` differs from the new root) in the same transaction: no half state. Nodes and the link
/// are removed from the database only; files on disk and in Drive stay. Returns the new root and whether
/// the link was switched off. Joins an already open transaction instead of opening its own.
pub fn root_change(conn: &Connection, acc: i64, write: impl FnOnce() -> Result<String, String>) -> Result<(String, bool), String> {
    let own_tx = conn.is_autocommit();
    if own_tx {
        conn.execute_batch("BEGIN IMMEDIATE; PRAGMA defer_foreign_keys=ON;").map_err(e)?;
    }
    let r = write().and_then(|v| {
        let off = drop_stale_root_files(conn, acc)?;
        Ok((v, off))
    });
    if own_tx {
        match &r {
            Ok(_) => {
                if let Err(x) = conn.execute_batch("COMMIT;") {
                    let _ = conn.execute_batch("ROLLBACK;");
                    return Err(e(x));
                }
            }
            Err(_) => {
                let _ = conn.execute_batch("ROLLBACK;");
            }
        }
    }
    r
}

/// Removes the account's root-files link (and its nodes) when it points elsewhere than the account's
/// effective root (`root_for`, read after the write, so a reset that lands on the same default root is no change).
fn drop_stale_root_files(conn: &Connection, acc: i64) -> Result<bool, String> {
    let Some(l) = root_files_link(conn, acc)? else { return Ok(false) };
    let norm = |p: &str| if Path::new(p).is_absolute() { normalize_lexical(Path::new(p)) } else { p.trim_end_matches('/').to_string() };
    if norm(&l.local_dir) == norm(&root_for(conn, acc)?) {
        return Ok(false);
    }
    conn.execute("DELETE FROM nodes WHERE link_id=?1", [l.id]).map_err(e)?;
    conn.execute("DELETE FROM links WHERE id=?1", [l.id]).map_err(e)?;
    Ok(true)
}

/// The first Google account: the owner of the shared `root` key.
pub fn first_google_account(conn: &Connection) -> Result<Option<i64>, String> {
    Ok(accounts(conn)?.iter().filter(|a| a.provider == "google").map(|a| a.id).min())
}

/// Writes the shared `root` key (root of the first Google account) and drops that account's stale
/// root-files link in the same transaction. Returns the stored value and whether the link was switched off.
pub fn set_shared_root(conn: &Connection, value: &str) -> Result<(String, bool), String> {
    match first_google_account(conn)? {
        Some(acc) => root_change(conn, acc, || set(conn, "root", value)),
        None => Ok((set(conn, "root", value)?, false)),
    }
}

fn set_root_for_inner(conn: &Connection, acc: i64, value: &str) -> Result<String, String> {
    if value.trim().is_empty() {
        // Empty value: reset an explicit `root.<id>` to the computed default.
        if get_raw(conn, &format!("root.{acc}"))?.is_some() {
            conn.execute("DELETE FROM settings WHERE key=?1", [format!("root.{acc}")]).map_err(e)?;
            return root_for(conn, acc);
        }
        let provider = accounts(conn)?.into_iter().find(|a| a.provider == "google" && a.id == acc);
        if provider.is_some() && is_first_of_provider(conn, acc, "google")? {
            return set(conn, "root", "");
        }
        return root_for(conn, acc);
    }
    let v = set_normalized_root(value)?;
    check_not_app_dir(&v)?;
    check_root_overlap(conn, &v, Some(acc))?;
    check_root_vs_foreign_links(conn, &v, acc)?;
    // The new root must not lie inside (or equal) the local folder of this account's own links
    // (all kinds: folder, root-files and picks). A root that contains a link folder stays allowed.
    let mut st = conn.prepare("SELECT local_dir,drive_path FROM links WHERE account_id=?1").map_err(e)?;
    let dirs = st.query_map([acc], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(e)?.collect::<Result<Vec<_>, _>>().map_err(e)?;
    for (ld, dp) in dirs {
        let ldn_owned = if Path::new(&ld).is_absolute() { normalize_lexical(Path::new(&ld)) } else { ld.trim_end_matches('/').to_string() };
        let ldn = ldn_owned.as_str();
        // The root-files link ('/') lives in the account root itself, so equality is fine there.
        let equal_ok = dp == ROOT_FILES;
        if !ldn.is_empty() && ((v == ldn && !equal_ok) || under_path(&v, ldn)) {
            return Err(format!("root {v} lies inside the folder of an existing link ({ld})"));
        }
    }
    drop(st);
    let provider = accounts(conn)?.into_iter().find(|a| a.id == acc).map(|a| a.provider).unwrap_or_else(|| "google".into());
    if provider == "google" {
        let has_own = get_raw(conn, &format!("root.{acc}"))?.is_some_and(|x| !x.is_empty());
        // The first account writes the global root, unless an explicit `root.<id>` would shadow it.
        if !has_own && is_first_of_provider(conn, acc, &provider)? {
            return set(conn, "root", &v);
        }
        put_raw(conn, &format!("root.{acc}"), &v)?;
        return Ok(v);
    }
    put_raw(conn, &format!("root.{acc}"), &v)?;
    Ok(v)
}

/// A root must not equal, contain or lie inside the local folder of any link of another account.
fn check_root_vs_foreign_links(conn: &Connection, v: &str, acc: i64) -> Result<(), String> {
    let mut st = conn.prepare("SELECT local_dir,drive_path FROM links WHERE account_id<>?1").map_err(e)?;
    let rows = st.query_map([acc], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(e)?.collect::<Result<Vec<_>, _>>().map_err(e)?;
    for (ld, dp) in rows {
        let n = if Path::new(&ld).is_absolute() { normalize_lexical(Path::new(&ld)) } else { ld.trim_end_matches('/').to_string() };
        if !n.is_empty() && overlaps(v, &n) {
            return Err(format!("root {v} overlaps the local folder of a link of another account ({dp} -> {ld})"));
        }
    }
    Ok(())
}

/// Removes the per-account settings (`root.<id>`, `drive_root.<id>`, `paused.<id>`) of a deleted account,
/// so a later account that reuses the id starts clean.
pub fn forget_account_settings(conn: &Connection, id: i64) -> Result<(), String> {
    for k in ["root", "drive_root", "paused"] {
        conn.execute("DELETE FROM settings WHERE key=?1", [format!("{k}.{id}")]).map_err(e)?;
    }
    Ok(())
}

/// A root must not equal or nest with the root of any account other than `skip`.
fn check_root_overlap(conn: &Connection, v: &str, skip: Option<i64>) -> Result<(), String> {
    for other in accounts(conn)?.into_iter().filter(|a| Some(a.id) != skip) {
        if let Ok(r) = root_for(conn, other.id) {
            if !r.is_empty() && overlaps(v, &r) {
                return Err(format!("{} overlaps the root of account {} ({})", v, other.id, other.label));
            }
        }
    }
    Ok(())
}

/// Normalizes a link's local folder (absolute path required, `.`/`..`/`//` resolved lexically).
pub fn normalize_local_dir(value: &str) -> Result<String, String> {
    if !Path::new(value).is_absolute() {
        return Err(format!("{value}: the local folder must be an absolute path"));
    }
    let v = normalize_lexical(Path::new(value));
    if v.is_empty() {
        return Err("`/` cannot be a local folder".into());
    }
    Ok(v)
}

/// A local folder must not equal or nest with the root of any account other than `acc`.
pub fn check_local_vs_other_roots(conn: &Connection, local: &str, acc: i64) -> Result<(), String> {
    check_root_overlap(conn, local, Some(acc))
}

fn set_normalized_root(value: &str) -> Result<String, String> {
    let p = Path::new(value);
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().map_err(|x| x.to_string())?.join(p) };
    let v = normalize_lexical(&abs);
    if v.is_empty() {
        return Err("root: `/` cannot be a root".into());
    }
    Ok(v)
}

/// Lexical normalization of an absolute path (no filesystem access): drops `.`, resolves `..`
/// (never above `/`), collapses repeated and trailing slashes.
fn normalize_lexical(p: &Path) -> String {
    use std::path::Component;
    let mut parts: Vec<String> = Vec::new();
    for c in p.components() {
        match c {
            Component::Normal(x) => parts.push(x.to_string_lossy().into_owned()),
            Component::ParentDir => {
                parts.pop();
            }
            _ => {}
        }
    }
    format!("/{}", parts.join("/")).trim_end_matches('/').to_string()
}

pub fn get_raw(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    conn.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional().map_err(e)
}

// ---- связи ----

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub id: i64,
    /// Аккаунт облака, которому принадлежит связь (`accounts.id`).
    pub account_id: i64,
    pub drive_path: String,
    pub local_dir: String,
    /// Связь «отмеченные файлы папки»: синхронизирует только файлы прямо в этой папке, перечисленные в `picks`.
    pub pick: bool,
}

/// Служебное имя связи «файлы корня Drive» (папкой Drive быть не может: обычные пути никогда не равны "/").
pub const ROOT_FILES: &str = "/";

fn link_row(r: &rusqlite::Row) -> rusqlite::Result<Link> {
    Ok(Link { id: r.get(0)?, drive_path: r.get(1)?, local_dir: r.get(2)?, pick: r.get::<_, i64>(3)? != 0, account_id: r.get(4)? })
}

/// Связи с папками Drive. Связи «файлы корня» и «отмеченные файлы папки» сюда не входят: см. `root_files_link`, `pick_links`.
pub fn links(conn: &Connection) -> Result<Vec<Link>, String> {
    let mut st = conn.prepare("SELECT id,drive_path,local_dir,pick,account_id FROM links WHERE drive_path<>'/' AND pick=0 ORDER BY id").map_err(e)?;
    let rows = st.query_map([], link_row).map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

/// Связи «отмеченные файлы папки»: из папки Drive берутся только отмеченные файлы, без подпапок.
pub fn pick_links(conn: &Connection) -> Result<Vec<Link>, String> {
    let mut st = conn.prepare("SELECT id,drive_path,local_dir,pick,account_id FROM links WHERE pick=1 ORDER BY id").map_err(e)?;
    let rows = st.query_map([], link_row).map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

/// Отмеченные файлы связи (имена прямо в её папке).
pub fn picks(conn: &Connection, link_id: i64) -> Result<Vec<String>, String> {
    let mut st = conn.prepare("SELECT path FROM picks WHERE link_id=?1 ORDER BY path").map_err(e)?;
    let rows = st.query_map([link_id], |r| r.get::<_, String>(0)).map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

/// Отметить файл папки: при первой отметке создаётся связь «отмеченные файлы» с локальной папкой `local_dir`.
/// Папка не должна лежать внутри обычной связи (там файлы уже синхронизируются) и не должна совпадать с ней или накрывать её.
pub fn add_pick(conn: &Connection, acc: i64, folder: &str, local_dir: &str, name: &str) -> Result<Link, String> {
    let folder = normalize_drive_path(folder)?;
    let link = match pick_links(conn)?.into_iter().find(|l| l.account_id == acc && l.drive_path == folder) {
        Some(l) => l,
        None => {
            let local_dir = local_dir.trim_end_matches('/').to_string();
            if !Path::new(&local_dir).is_absolute() {
                return Err(format!("local dir must be an absolute path: {local_dir}"));
            }
            check_not_app_dir(&local_dir)?;
            for l in links(conn)? {
                if l.account_id == acc && overlaps(&l.drive_path, &folder) && !under_path(&l.drive_path, &folder) {
                    return Err(format!("`{folder}` is inside the link `{}`: its files are already synced there", l.drive_path));
                }
                if l.local_dir == local_dir || under_path(&local_dir, &l.local_dir) {
                    return Err(format!("`{local_dir}` is the local folder of the link `{}` or lies inside it", l.drive_path));
                }
            }
            let used: Option<String> = conn.query_row("SELECT drive_path FROM links WHERE local_dir=?1", [&local_dir], |r| r.get(0)).optional().map_err(e)?;
            if let Some(u) = used {
                return Err(format!("`{local_dir}` is already the local folder of the link `{u}`"));
            }
            conn.execute(
                "INSERT INTO links(account_id,drive_path,local_dir,added_at,pick) VALUES(?3,?1,?2,strftime('%s','now'),1)",
                params![folder, local_dir, acc],
            )
            .map_err(e)?;
            Link { id: conn.last_insert_rowid(), account_id: acc, drive_path: folder, local_dir, pick: true }
        }
    };
    conn.execute("INSERT OR IGNORE INTO picks(link_id,path) VALUES(?1,?2)", params![link.id, name]).map_err(e)?;
    Ok(link)
}

/// `a` лежит строго внутри `b` (по границе компонента).
fn under_path(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim_end_matches('/'), b.trim_end_matches('/'));
    a.len() > b.len() && a.starts_with(b) && a.as_bytes()[b.len()] == b'/'
}

/// Снять отметку с файла. Если отмеченных файлов не осталось, связь убирается. Возвращает, убрана ли связь.
pub fn remove_pick(conn: &Connection, link: &Link, name: &str) -> Result<bool, String> {
    conn.execute("DELETE FROM picks WHERE link_id=?1 AND path=?2", params![link.id, name]).map_err(e)?;
    if picks(conn, link.id)?.is_empty() {
        remove_link(conn, link.account_id, &link.drive_path)?;
        return Ok(true);
    }
    Ok(false)
}

/// Убрать связь «отмеченные файлы» папки целиком. false: такой связи нет.
pub fn remove_link_pick(conn: &Connection, acc: i64, folder: &str) -> Result<bool, String> {
    match pick_links(conn)?.into_iter().find(|l| l.account_id == acc && l.drive_path == folder) {
        Some(l) => Ok(remove_link(conn, acc, &l.drive_path)?.is_some()),
        None => Ok(false),
    }
}

/// Проверка перед созданием обычной связи: она не должна накрывать связь «отмеченные файлы» (папка совпадает или лежит выше).
pub fn check_pick_overlap(conn: &Connection, acc: i64, drive_path: &str, local_dir: &str) -> Result<(), String> {
    for l in pick_links(conn)? {
        if l.account_id == acc && (l.drive_path == drive_path || under_path(&l.drive_path, drive_path)) {
            return Err(format!("`{drive_path}` covers the files-only link `{}`: remove that one first (`culumbus remove \"{}\"`)", l.drive_path, l.drive_path));
        }
        if l.local_dir == local_dir || under_path(&l.local_dir, local_dir) {
            return Err(format!("`{local_dir}` covers the local folder of the files-only link `{}`", l.drive_path));
        }
    }
    Ok(())
}

/// "/a//b/" -> "a/b". Пустой путь (корень Диска) не допускается.
pub fn normalize_drive_path(p: &str) -> Result<String, String> {
    let n = p.split('/').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("/");
    if n.is_empty() {
        Err("empty Drive path: the whole Drive cannot be a link, pick a folder".into())
    } else {
        Ok(n)
    }
}

/// Пути совпадают или один лежит внутри другого (по границе компонента).
pub fn overlaps(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim_end_matches('/'), b.trim_end_matches('/'));
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

// ---- пауза ----

/// Синхронизация приостановлена (переживает перезапуск демона).
pub fn is_paused(conn: &Connection) -> bool {
    get_raw(conn, "paused").ok().flatten().as_deref() == Some("1")
}

pub fn set_paused(conn: &Connection, paused: bool) -> Result<(), String> {
    put_raw(conn, "paused", if paused { "1" } else { "0" })
}

/// Пауза одного аккаунта (настройка `paused.<id>`). Общую паузу не учитывает.
pub fn is_account_paused(conn: &Connection, acc: i64) -> bool {
    get_raw(conn, &format!("paused.{acc}")).ok().flatten().as_deref() == Some("1")
}

/// (paused, total) over the accounts table; per-account pause only, the global flag is not counted.
pub fn account_pause_counts(conn: &Connection) -> (i64, i64) {
    let accs = accounts(conn).unwrap_or_default();
    let paused = accs.iter().filter(|a| is_account_paused(conn, a.id)).count();
    (paused as i64, accs.len() as i64)
}

pub fn set_account_paused(conn: &Connection, acc: i64, paused: bool) -> Result<(), String> {
    put_raw(conn, &format!("paused.{acc}"), if paused { "1" } else { "0" })
}

// ---- игнор-правила ----

/// Правила пользователя в порядке добавления (порядок важен: позднее правило сильнее, как в gitignore).
pub fn ignore_rules(conn: &Connection) -> Result<Vec<String>, String> {
    let mut st = conn.prepare("SELECT pattern FROM ignore_rules ORDER BY rowid").map_err(e)?;
    let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

/// Добавить правило (gitignore). Возвращает шаблон в записанном виде.
pub fn add_ignore(conn: &Connection, pattern: &str) -> Result<String, String> {
    let p = pattern.trim().to_string();
    crate::rules::validate(&p).map_err(|e| format!("bad pattern `{p}`: {e}"))?;
    if ignore_rules(conn)?.contains(&p) {
        return Err(format!("the rule `{p}` already exists"));
    }
    conn.execute("INSERT INTO ignore_rules(pattern,added_at) VALUES(?1,strftime('%s','now'))", [&p]).map_err(e)?;
    Ok(p)
}

pub fn remove_ignore(conn: &Connection, pattern: &str) -> Result<bool, String> {
    Ok(conn.execute("DELETE FROM ignore_rules WHERE pattern=?1", [pattern.trim()]).map_err(e)? > 0)
}

/// Действующие правила: встроенные (если `ignore-defaults` = on) и пользователя.
pub fn rules(conn: &Connection) -> Result<crate::rules::Rules, String> {
    crate::rules::Rules::build(&ignore_rules(conn)?, get(conn, "ignore-defaults")? == "on")
}

// ---- исключённые подпапки ----

/// `path` (относительно папки связи) исключён: совпадает с исключением или лежит внутри него.
pub fn is_excluded(path: &str, excluded: &[String]) -> bool {
    excluded.iter().any(|e| path == e || (path.len() > e.len() && path.starts_with(e.as_str()) && path.as_bytes()[e.len()] == b'/'))
}

/// Исключения связи: пути относительно папки связи.
pub fn exclusions(conn: &Connection, link_id: i64) -> Result<Vec<String>, String> {
    let mut st = conn.prepare("SELECT path FROM exclusions WHERE link_id=?1 ORDER BY path").map_err(e)?;
    let rows = st.query_map([link_id], |r| r.get::<_, String>(0)).map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

/// Связь, внутри которой лежит `drive_path` (строго внутри), и путь относительно неё. Аккаунт не указан: ищем по всем;
/// если один и тот же путь есть у связей разных аккаунтов, нужно указать аккаунт.
pub fn locate(conn: &Connection, drive_path: &str) -> Result<(Link, String), String> {
    locate_in(conn, None, drive_path)
}

pub fn locate_in(conn: &Connection, acc: Option<i64>, drive_path: &str) -> Result<(Link, String), String> {
    let dp = normalize_drive_path(drive_path)?;
    let accs: Vec<i64> = match acc {
        Some(a) => vec![a],
        None => accounts(conn)?.iter().map(|a| a.id).collect(),
    };
    let mut found: Vec<(Link, String)> = vec![];
    let mut root_err = None;
    for a in accs {
        match locate_one(conn, a, &dp) {
            Ok(x) => found.push(x),
            Err(m) if m.contains("is the root of a link") => root_err = Some(m),
            Err(_) => {}
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(root_err.unwrap_or_else(|| format!("`{dp}` is not inside any link (see `culumbus list`)"))),
        _ => Err(format!("`{dp}` is in the links of several accounts: say which one (`--account`)")),
    }
}

fn locate_one(conn: &Connection, acc: i64, dp: &str) -> Result<(Link, String), String> {
    for l in links(conn)?.into_iter().filter(|l| l.account_id == acc) {
        if let Some(rel) = dp.strip_prefix(&format!("{}/", l.drive_path)) {
            return Ok((l, rel.to_string()));
        }
        if dp == l.drive_path {
            return Err(format!("`{dp}` is the root of a link: use `culumbus remove` to stop syncing it"));
        }
    }
    // файл прямо в корне Drive: он принадлежит связи «файлы корня», если она включена
    if !dp.trim_start_matches('/').contains('/') {
        if let Some(l) = root_files_link(conn, acc)? {
            return Ok((l, dp.trim_start_matches('/').to_string()));
        }
    }
    Err(format!("`{dp}` is not inside any link (see `culumbus list`)"))
}

/// Записать исключение. Ошибка, если оно уже есть. Забывать базу должен вызывающий (`state::forget_under`).
pub fn add_exclusion(conn: &Connection, link: &Link, rel: &str) -> Result<(), String> {
    if is_excluded(rel, &exclusions(conn, link.id)?) {
        return Err(format!("`{}/{rel}` is already excluded", link.drive_path));
    }
    conn.execute("INSERT INTO exclusions(link_id,path) VALUES(?1,?2)", params![link.id, rel]).map_err(e)?;
    Ok(())
}

/// Убрать исключение (только точное совпадение). false: такого исключения нет.
pub fn remove_exclusion(conn: &Connection, link: &Link, rel: &str) -> Result<bool, String> {
    Ok(conn.execute("DELETE FROM exclusions WHERE link_id=?1 AND path=?2", params![link.id, rel]).map_err(e)? > 0)
}

/// Добавляет связь. Второй результат: сколько узлов старой базы без связи (из примеров) отдано этой связи.
pub fn add_link(conn: &Connection, acc: i64, drive_path: &str, local_dir: &str) -> Result<(Link, usize), String> {
    let drive_path = normalize_drive_path(drive_path)?;
    let local_dir = local_dir.trim_end_matches('/').to_string();
    if !Path::new(&local_dir).is_absolute() {
        return Err(format!("local dir must be an absolute path: {local_dir}"));
    }
    check_not_app_dir(&local_dir)?;
    check_pick_overlap(conn, acc, &drive_path, &local_dir)?;
    let existing = links(conn)?;
    for l in &existing {
        if l.account_id == acc && overlaps(&l.drive_path, &drive_path) {
            return Err(format!("`{drive_path}` overlaps the link `{}`", l.drive_path));
        }
        if overlaps(&l.local_dir, &local_dir) {
            return Err(format!("`{local_dir}` overlaps the local folder of the link `{}`", l.drive_path));
        }
    }
    conn.execute(
        "INSERT INTO links(account_id,drive_path,local_dir,added_at) VALUES(?3,?1,?2,strftime('%s','now'))",
        params![drive_path, local_dir, acc],
    )
    .map_err(e)?;
    let id = conn.last_insert_rowid();
    // база от примеров (узлы без связи) принадлежит первой добавленной связи
    let adopted = if existing.is_empty() {
        conn.execute("UPDATE nodes SET link_id=?1 WHERE link_id IS NULL", [id]).map_err(e)?
    } else {
        0
    };
    Ok((Link { id, account_id: acc, drive_path, local_dir, pick: false }, adopted))
}

/// Связь «файлы корня Drive»: синхронизирует только файлы (не папки), лежащие прямо в корне Drive, с файлами
/// прямо в корневой папке программы (настройка `root`, без подпапок).
pub fn root_files_link(conn: &Connection, acc: i64) -> Result<Option<Link>, String> {
    let mut st = conn.prepare("SELECT id,drive_path,local_dir,pick,account_id FROM links WHERE drive_path='/' AND account_id=?1").map_err(e)?;
    let mut rows = st.query_map([acc], link_row).map_err(e)?;
    rows.next().transpose().map_err(e)
}

/// Связи «файлы корня» всех аккаунтов (по одной на аккаунт).
pub fn root_files_links(conn: &Connection) -> Result<Vec<Link>, String> {
    let mut st = conn.prepare("SELECT id,drive_path,local_dir,pick,account_id FROM links WHERE drive_path='/' ORDER BY id").map_err(e)?;
    let rows = st.query_map([], link_row).map_err(e)?;
    rows.collect::<Result<_, _>>().map_err(e)
}

/// Включает или выключает синхронизацию файлов корня. При включении нужна корневая папка (`root`).
pub fn set_root_files(conn: &Connection, acc: i64, enable: bool) -> Result<(), String> {
    let cur = root_files_link(conn, acc)?;
    match (enable, cur) {
        (true, Some(_)) | (false, None) => Ok(()),
        (true, None) => {
            let root = root_for(conn, acc)?;
            if root.is_empty() || !Path::new(&root).is_absolute() {
                return Err("set the root folder first: `culumbus root set <dir>` (files of the Drive root are kept there)".into());
            }
            check_not_app_dir(&root)?;
            check_root_overlap(conn, &root, Some(acc))?;
            check_root_vs_foreign_links(conn, &root, acc)?;
            if links(conn)?.iter().any(|l| l.local_dir == root) || root_files_links(conn)?.iter().any(|l| l.local_dir == root) {
                return Err(format!("`{root}` is already the local folder of a link"));
            }
            conn.execute(
                "INSERT INTO links(account_id,drive_path,local_dir,added_at) VALUES(?2,'/',?1,strftime('%s','now'))",
                params![root, acc],
            )
            .map_err(e)?;
            Ok(())
        }
        (false, Some(l)) => {
            conn.execute_batch("BEGIN; PRAGMA defer_foreign_keys=ON;").map_err(e)?;
            let r = conn
                .execute("DELETE FROM nodes WHERE link_id=?1", [l.id])
                .and_then(|_| conn.execute("DELETE FROM links WHERE id=?1", [l.id]));
            match r {
                Ok(_) => conn.execute_batch("COMMIT;").map_err(e),
                Err(x) => {
                    let _ = conn.execute_batch("ROLLBACK;");
                    Err(e(x))
                }
            }
        }
    }
}

/// Удаляет связь и её базу. Файлы на диске и в облаке не трогаются.
pub fn remove_link(conn: &Connection, acc: i64, drive_path: &str) -> Result<Option<Link>, String> {
    let drive_path = normalize_drive_path(drive_path)?;
    let Some(l) = links(conn)?.into_iter().chain(pick_links(conn)?).find(|l| l.account_id == acc && l.drive_path == drive_path) else { return Ok(None) };
    // узлы связаны родитель-ребёнок (RESTRICT): в одной транзакции с отложенной проверкой порядок удаления не важен
    conn.execute_batch("BEGIN; PRAGMA defer_foreign_keys=ON;").map_err(e)?;
    let r = conn
        .execute("DELETE FROM nodes WHERE link_id=?1", [l.id])
        .and_then(|_| conn.execute("DELETE FROM links WHERE id=?1", [l.id]));
    match r {
        Ok(_) => conn.execute_batch("COMMIT;").map_err(e)?,
        Err(x) => {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(e(x));
        }
    }
    Ok(Some(l))
}

/// Default name of an account's local root folder: the label if it is set, else the part of the e-mail before '@'.
/// The part before '@' is kept (so a label that is an e-mail gives its name), path separators become '_',
/// and an empty result becomes "account".
pub fn default_root_name(label: &str, email: &str) -> String {
    let label = label.trim();
    let base = if label.is_empty() { email } else { label };
    let base = base.split('@').next().unwrap_or("");
    let cleaned: String = base.chars().map(|c| if c == '/' || c == '\\' { '_' } else { c }).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "account".into()
    } else {
        cleaned.into()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn copies_keep_days_validation() {
        for v in ["5", "10", "20", "30"] {
            assert_eq!(super::validate("copies-keep-days", v).unwrap(), v);
        }
        for v in ["7", "0", "x", "", "-5", "31"] {
            assert!(super::validate("copies-keep-days", v).is_err(), "{v}");
        }
    }

    #[test]
    fn dev_binaries_are_detected() {
        use super::{is_dev_exe, refuse_dev_exe};
        use std::path::Path;
        for p in ["/w/target/debug/culumbus", "/w/target/release/culumbus", "/w/target/debug/deps/culumbus-abc"] {
            assert!(is_dev_exe(Path::new(p)), "{p}");
            assert!(refuse_dev_exe(Path::new(p), false));
            assert!(!refuse_dev_exe(Path::new(p), true), "override must permit {p}");
        }
        for p in [
            "/usr/bin/culumbus",
            "/home/u/.local/share/culumbus/bin/culumbus",
            "/home/u/target/tools/culumbus",
            "/home/u/target/culumbus",
            "/home/u/debug/target/culumbus",
        ] {
            assert!(!is_dev_exe(Path::new(p)), "{p}");
        }
    }

    use super::*;

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        c.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(1,'a','',0)", []).unwrap();
        c
    }

    #[test]
    fn account_email_match_ignores_case() {
        let c = mem();
        let id = ensure_account(&c, "a@gmail.com").unwrap();
        assert!(account_exists(&c, "google", "A@Gmail.com"), "Google may return another case");
        assert_eq!(find_or_add_account(&c, "google", "A@Gmail.com").unwrap(), id, "same account, no second row");
        let rows: i64 = c.query_row("SELECT count(*) FROM accounts WHERE lower(email)='a@gmail.com'", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 1);
        let stored: String = c.query_row("SELECT email FROM accounts WHERE id=?1", [id], |r| r.get(0)).unwrap();
        assert_eq!(stored, "a@gmail.com", "the email is stored as given the first time");
    }

    #[test]
    fn new_google_account_root_is_frozen() {
        let c = mem();
        let two = ensure_account(&c, "a@x.test").unwrap();
        let three = ensure_account(&c, "a@y.test").unwrap();
        assert!(get_raw(&c, &format!("root.{two}")).unwrap().unwrap().ends_with("/GoogleDrive-a"));
        assert!(get_raw(&c, &format!("root.{three}")).unwrap().unwrap().ends_with("/GoogleDrive-a-3"));
        let before = root_for(&c, two).unwrap();
        c.execute("UPDATE accounts SET label='Renamed' WHERE id=2", []).unwrap();
        assert_eq!(root_for(&c, two).unwrap(), before);
        c.execute("DELETE FROM accounts WHERE id=2", []).unwrap();
        assert!(root_for(&c, three).unwrap().ends_with("/GoogleDrive-a-3"));
        assert_eq!(get_raw(&c, "root.1").unwrap(), None);
    }

    #[test]
    fn account_pause() {
        let c = mem();
        c.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(2,'b','',0)", []).unwrap();
        c.execute("INSERT INTO accounts(id,email,root_dir,added_at) VALUES(3,'c','',0)", []).unwrap();
        assert!(!is_account_paused(&c, 2));
        set_account_paused(&c, 2, true).unwrap();
        assert!(is_account_paused(&c, 2));
        assert!(!is_account_paused(&c, 3));
        assert!(!is_paused(&c));
        set_account_paused(&c, 2, false).unwrap();
        assert!(!is_account_paused(&c, 2));
        set_paused(&c, true).unwrap();
        assert!(!is_account_paused(&c, 3));
        assert!(is_paused(&c));
    }

    #[test]
    fn settings() {
        let c = mem();
        assert_eq!(get(&c, "conflict").unwrap(), "cloud");
        assert_eq!(set(&c, "conflict", "local").unwrap(), "local");
        assert_eq!(get(&c, "conflict").unwrap(), "local");
        assert!(set(&c, "conflict", "nope").is_err());
        assert_eq!(set(&c, "conflict", "ask").unwrap(), "ask");
        set(&c, "conflict", "local").unwrap();
        assert_eq!(set(&c, "poll-interval", "12").unwrap(), "12");
        assert!(set(&c, "poll-interval", "1").is_err());
        assert!(set(&c, "poll-interval", "x").is_err());
        assert!(set(&c, "quiet-period", "601").is_err());
        assert_eq!(set(&c, "quiet-period", "0").unwrap(), "0");
        assert!(get(&c, "nope").is_err());
        assert_eq!(set(&c, "root", "/tmp/Google Cloud/").unwrap(), "/tmp/Google Cloud");
        assert_eq!(get(&c, "root").unwrap(), "/tmp/Google Cloud");
    }

    #[test]
    fn link_rules() {
        let c = mem();
        let (a, adopted) = add_link(&c, 1, "/1.Project//", "/tmp/g/1.Project").unwrap();
        assert_eq!((a.drive_path.as_str(), adopted), ("1.Project", 0));
        // тот же путь, вложенный и объемлющий пути Диска и диска отвергаются
        assert!(add_link(&c, 1, "1.Project", "/tmp/other").is_err());
        assert!(add_link(&c, 1, "1.Project/sub", "/tmp/other").is_err());
        assert!(add_link(&c, 1, "x", "/tmp/g/1.Project/inner").is_err());
        assert!(add_link(&c, 1, "x", "/tmp/g").is_err());
        assert!(add_link(&c, 1, "x", "relative").is_err());
        assert!(add_link(&c, 1, "", "/tmp/z").is_err());
        // похожий префикс без границы компонента не пересечение
        assert!(add_link(&c, 1, "1.Project2", "/tmp/g/1.Project2").is_ok());
        assert_eq!(links(&c).unwrap().len(), 2);
        // docs-format меняется только без связей
        assert!(set(&c, "docs-format", "opendocument").is_err());
        assert_eq!(remove_link(&c, 1, "1.Project").unwrap().unwrap().id, a.id);
        assert!(remove_link(&c, 1, "nope").unwrap().is_none());
        remove_link(&c, 1, "1.Project2").unwrap();
        assert_eq!(set(&c, "docs-format", "opendocument").unwrap(), "opendocument");
    }

    #[test]
    fn ignore_rule_storage() {
        let c = mem();
        assert_eq!(get(&c, "ignore-defaults").unwrap(), "on");
        assert!(set(&c, "ignore-defaults", "maybe").is_err());
        assert!(rules(&c).unwrap().is_ignored(".~lock.a.docx#", false));
        assert_eq!(add_ignore(&c, "  *.log ").unwrap(), "*.log");
        assert!(add_ignore(&c, "*.log").is_err(), "дубль");
        assert!(add_ignore(&c, "# comment").is_err());
        assert!(add_ignore(&c, "{broken").is_err());
        add_ignore(&c, "!keep.log").unwrap();
        assert_eq!(ignore_rules(&c).unwrap(), ["*.log", "!keep.log"], "порядок добавления");
        let r = rules(&c).unwrap();
        assert!(r.is_ignored("x.log", false) && !r.is_ignored("keep.log", false));
        // встроенные выключаются
        set(&c, "ignore-defaults", "off").unwrap();
        assert!(!rules(&c).unwrap().is_ignored(".~lock.a.docx#", false));
        assert!(remove_ignore(&c, "*.log").unwrap());
        assert!(!remove_ignore(&c, "*.log").unwrap());
        assert_eq!(ignore_rules(&c).unwrap(), ["!keep.log"]);
    }

    #[test]
    fn exclusion_rules() {
        let ex = vec!["Docs/old".to_string(), "tmp".to_string()];
        assert!(is_excluded("Docs/old", &ex));
        assert!(is_excluded("Docs/old/a/b.txt", &ex));
        assert!(is_excluded("tmp", &ex));
        assert!(!is_excluded("Docs/older", &ex), "префикс без границы компонента не исключение");
        assert!(!is_excluded("Docs", &ex));
        assert!(!is_excluded("tmpx/a", &ex));
        assert!(!is_excluded("a", &[]));

        let c = mem();
        let (l, _) = add_link(&c, 1, "4.Archive", "/tmp/a").unwrap();
        assert_eq!(locate(&c, "4.Archive/2020/x").unwrap(), (l.clone(), "2020/x".to_string()));
        assert!(locate(&c, "4.Archive").unwrap_err().contains("root of a link"));
        assert!(locate(&c, "Other/x").unwrap_err().contains("not inside"));
        add_exclusion(&c, &l, "2020/x").unwrap();
        assert!(add_exclusion(&c, &l, "2020/x").is_err(), "дубль");
        assert!(add_exclusion(&c, &l, "2020/x/deeper").is_err(), "уже внутри исключённого");
        add_exclusion(&c, &l, "2021").unwrap();
        assert_eq!(exclusions(&c, l.id).unwrap(), ["2020/x", "2021"]);
        assert!(remove_exclusion(&c, &l, "2021").unwrap());
        assert!(!remove_exclusion(&c, &l, "2021").unwrap());
        // удаление связи уносит её исключения
        remove_link(&c, 1, "4.Archive").unwrap();
        let n: i64 = c.query_row("SELECT count(*) FROM exclusions", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn remove_link_with_nested_nodes() {
        // у настоящей связи узлы вложены друг в друга (папка, файлы внутри): родителя нельзя удалять раньше детей
        let c = mem();
        let (l, _) = add_link(&c, 1, "Tree", "/tmp/tree").unwrap();
        c.execute("INSERT INTO nodes(id,account_id,parent_id,link_id) VALUES(1,1,NULL,?1)", [l.id]).unwrap();
        for i in 2..=6 {
            c.execute("INSERT INTO nodes(id,account_id,parent_id,link_id) VALUES(?1,1,?2,?3)", rusqlite::params![i, i - 1, l.id]).unwrap();
        }
        assert!(remove_link(&c, 1, "Tree").unwrap().is_some());
        let n: i64 = c.query_row("SELECT count(*) FROM nodes", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        assert!(links(&c).unwrap().is_empty());
    }

    #[test]
    fn first_link_adopts_orphans() {
        let c = mem();
        c.execute("INSERT INTO nodes(account_id,sync) VALUES(1,1)", []).unwrap();
        c.execute("INSERT INTO nodes(account_id,sync) VALUES(1,1)", []).unwrap();
        let (l, adopted) = add_link(&c, 1, "sync-test", "/tmp/t").unwrap();
        assert_eq!(adopted, 2);
        let n: i64 = c.query_row("SELECT count(*) FROM nodes WHERE link_id=?1", [l.id], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        // вторая связь ничего не забирает
        c.execute("INSERT INTO nodes(account_id,sync) VALUES(1,1)", []).unwrap();
        assert_eq!(add_link(&c, 1, "other", "/tmp/o").unwrap().1, 0);
        // удаление связи убирает её узлы
        remove_link(&c, 1, "sync-test").unwrap();
        let left: i64 = c.query_row("SELECT count(*) FROM nodes", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 1);
    }

    #[test]
    fn pick_links_are_files_only_and_coexist_with_sublinks() {
        let c = mem();
        add_link(&c, 1, "Arch/Sub", "/tmp/culumbus-pk/Arch/Sub").unwrap();
        // отметка файла в папке над связью: создаёт связь «отмеченные файлы», подпапочная связь остаётся
        let l = add_pick(&c, 1, "Arch", "/tmp/culumbus-pk/Arch", "a.pdf").unwrap();
        assert!(l.pick);
        add_pick(&c, 1, "Arch", "/ignored/второй вызов берёт готовую связь", "b.pdf").unwrap();
        assert_eq!(picks(&c, l.id).unwrap(), ["a.pdf", "b.pdf"]);
        assert_eq!(links(&c).unwrap().len(), 1, "обычные связи не видят связь с отметками");
        assert_eq!(pick_links(&c).unwrap().len(), 1);
        // файл внутри обычной связи отмечать нельзя: там файлы уже синхронизируются
        assert!(add_pick(&c, 1, "Arch/Sub", "/tmp/culumbus-pk/other", "x.txt").is_err());
        // обычная связь не может накрыть папку с отметками, ни по Drive, ни по диску
        assert!(add_link(&c, 1, "Arch", "/tmp/culumbus-pk/Arch2").is_err());
        assert!(check_pick_overlap(&c, 1, "Arch", "/tmp/culumbus-pk/Arch2").is_err());
        assert!(check_pick_overlap(&c, 1, "Arch/Deep", "/tmp/culumbus-pk/Arch/Deep").is_ok(), "подпапка не мешает");
        // снятие отметок: последняя убирает связь
        assert!(!remove_pick(&c, &l, "a.pdf").unwrap());
        assert!(remove_pick(&c, &l, "b.pdf").unwrap(), "без отметок связи нет");
        assert!(pick_links(&c).unwrap().is_empty());
        assert_eq!(links(&c).unwrap().len(), 1);
    }

    #[test]
    fn root_files_link_is_separate_from_folder_links() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        ensure_account(&c, "a").unwrap();
        assert!(root_files_link(&c, 1).unwrap().is_none());
        assert!(set_root_files(&c, 1, true).is_err(), "без корневой папки нельзя");
        put_raw(&c, "root", "/tmp/culumbus-rf-root").unwrap();
        add_link(&c, 1, "A", "/tmp/culumbus-rf-root/A").unwrap();
        set_root_files(&c, 1, true).unwrap();
        set_root_files(&c, 1, true).unwrap(); // повторно: ничего
        let l = root_files_link(&c, 1).unwrap().unwrap();
        assert_eq!((l.drive_path.as_str(), l.local_dir.as_str()), (ROOT_FILES, "/tmp/culumbus-rf-root"));
        assert_eq!(links(&c).unwrap().len(), 1, "папочные связи не видят связь файлов корня");
        // папочная связь рядом с корнем не конфликтует с ней
        add_link(&c, 1, "B", "/tmp/culumbus-rf-root/B").unwrap();
        // отдельный файл корня принадлежит связи файлов корня и исключается отдельно
        let (lk, rel) = locate(&c, "Server.docx").unwrap();
        assert_eq!((lk.drive_path.as_str(), rel.as_str()), ("/", "Server.docx"));
        assert_eq!(locate(&c, "A/x.txt").unwrap().0.drive_path, "A", "папочная связь важнее");
        add_exclusion(&c, &lk, &rel).unwrap();
        assert!(is_excluded("Server.docx", &exclusions(&c, lk.id).unwrap()));
        assert!(!is_excluded("Other.docx", &exclusions(&c, lk.id).unwrap()));
        assert!(remove_link(&c, 1, "/").is_err(), "обычным удалением её не убрать");
        set_root_files(&c, 1, false).unwrap();
        assert!(root_files_link(&c, 1).unwrap().is_none());
        assert!(locate(&c, "Server.docx").is_err(), "без связи файлов корня файл ничей");
        assert_eq!(links(&c).unwrap().len(), 2);
    }

    #[test]
    fn sync_folder_cannot_hold_the_program_folders() {
        let base = std::env::temp_dir().join(format!("culumbus-appdir-{}", std::process::id()));
        let (cfg, data) = (base.join("home/.config/culumbus"), base.join("home/.local/share/culumbus"));
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let apps = [cfg.clone(), data.clone()];
        let ok = base.join("home/GoogleDrive/docs");
        assert!(check_not_in(&ok.to_string_lossy(), &apps).is_ok());
        for bad in [base.join("home"), base.join("home/.config"), cfg.clone(), cfg.join("sub"), data.clone(), base.join("home/.local/share")] {
            assert!(check_not_in(&bad.to_string_lossy(), &apps).is_err(), "{}", bad.display());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sync_folder_cannot_hold_secrets() {
        let base = std::env::temp_dir().join(format!("culumbus-sensitive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join(".config/Code")).unwrap();
        let check = |p: &Path| check_not_sensitive(&p.to_string_lossy(), &home);
        // the folders themselves, their subfolders (existing or not)
        for rel in [".ssh", ".gnupg", ".aws", ".kube", ".docker", ".local/share/keyrings", ".password-store", ".mozilla", ".thunderbird"] {
            assert!(check(&home.join(rel)).is_err(), "{rel}");
            assert!(check(&home.join(rel).join("x/y")).is_err(), "{rel}/x/y");
        }
        // ~/.config itself is forbidden, but its other subfolders are fine
        assert!(check(&home.join(".config")).is_err());
        assert!(check(&home.join(".config/Code")).is_ok());
        assert!(check(&home.join(".config/other/deep")).is_ok());
        // parents that contain a secret folder
        for p in [home.clone(), home.join(".local"), home.join(".local/share"), base.clone()] {
            assert!(check(&p).is_err(), "{}", p.display());
        }
        // ordinary folders
        for p in [home.join("Documents"), home.join("GoogleDrive/x"), home.join(".local/share/other"), home.join(".sshx")] {
            assert!(check(&p).is_ok(), "{}", p.display());
        }
        // a symlink to ~/.ssh is resolved
        let link = home.join("GoogleDrive");
        std::fs::create_dir_all(&link).unwrap();
        std::os::unix::fs::symlink(home.join(".ssh"), link.join("keys")).unwrap();
        assert!(check(&link.join("keys")).is_err());
        assert!(check(&link.join("keys/sub")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn checked_dir_is_not_created_on_refusal() {
        let base = std::env::temp_dir().join(format!("culumbus-chkdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let app = vec![home.join(".config/culumbus")];
        let bad = home.join(".ssh/new");
        assert!(create_checked_dir_with(&bad.to_string_lossy(), &app, &home).is_err());
        assert!(!bad.exists(), "refused folder must not be created");
        let bad2 = home.join(".config/culumbus/sub");
        assert!(create_checked_dir_with(&bad2.to_string_lossy(), &app, &home).is_err());
        assert!(!bad2.exists());
        let ok = home.join("Docs/new");
        create_checked_dir_with(&ok.to_string_lossy(), &app, &home).unwrap();
        assert!(ok.is_dir());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn account_token_files() {
        let d = std::env::temp_dir().join(format!("culumbus-acct-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert!(!any_token_in(&d));
        // прежняя установка: token.json в корне настроек
        std::fs::write(d.join("token.json"), r#"{"refresh_token":"old"}"#).unwrap();
        assert!(any_token_in(&d) && has_token_in(&d, 1));
        assert_eq!(token_file_in(&d, 1), d.join("token.json"), "пока не перенесено, у аккаунта 1 прежний файл");
        assert!(!has_token_in(&d, 2), "чужого аккаунта прежний файл не касается");
        migrate_account_files_in(&d).unwrap();
        assert_eq!(token_file_in(&d, 1), d.join("accounts/1/token.json"));
        assert!(d.join("token.json").exists(), "прежний файл остаётся для отката");
        migrate_account_files_in(&d).unwrap(); // повтор безопасен
        // второй аккаунт: свой каталог, прежний файл не трогается
        save_token_in(&d, 2, "second").unwrap();
        assert_eq!(std::fs::read_to_string(d.join("accounts/2/token.json")).unwrap(), r#"{"refresh_token":"second"}"#);
        assert_eq!(std::fs::read_to_string(d.join("token.json")).unwrap(), r#"{"refresh_token":"old"}"#);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(d.join("accounts/2/token.json")).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(d.join("accounts/2")).unwrap().permissions().mode() & 0o777, 0o700);
        // выход из аккаунта 2 не задевает аккаунт 1
        assert!(remove_token_in(&d, 2).unwrap());
        assert!(!remove_token_in(&d, 2).unwrap());
        assert!(has_token_in(&d, 1));
        // аккаунт 1 сохраняется в оба места, убирается из обоих
        save_token_in(&d, 1, "new").unwrap();
        assert!(std::fs::read_to_string(d.join("token.json")).unwrap().contains("new"));
        assert!(remove_token_in(&d, 1).unwrap());
        assert!(!any_token_in(&d));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn accounts_are_found_or_added_by_provider_and_email() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::db::SCHEMA).unwrap();
        assert!(default_account(&c).is_err(), "нет аккаунтов: нет входа");
        let g = find_or_add_account(&c, "google", "me@x.com").unwrap();
        assert_eq!(find_or_add_account(&c, "google", "me@x.com").unwrap(), g, "тот же аккаунт");
        let d = find_or_add_account(&c, "onedrive", "me@x.com").unwrap();
        assert_ne!(g, d, "одна почта в двух облаках это два аккаунта");
        let other = find_or_add_account(&c, "google", "you@x.com").unwrap();
        assert_eq!(default_account(&c).unwrap(), g);
        let list = accounts(&c).unwrap();
        assert_eq!(list.iter().map(|a| (a.id, a.provider.as_str())).collect::<Vec<_>>(), vec![(g, "google"), (d, "onedrive"), (other, "google")]);
        assert_eq!(list[0].label, "me@x.com");
    }

    #[test]
    fn same_drive_path_in_two_accounts() {
        let c = mem();
        let g = 1;
        let d = find_or_add_account(&c, "onedrive", "me@x.com").unwrap();
        // один путь Drive у двух аккаунтов: можно, пока локальные папки разные
        add_link(&c, g, "Docs", "/tmp/culumbus-2a/g/Docs").unwrap();
        add_link(&c, d, "Docs", "/tmp/culumbus-2a/d/Docs").unwrap();
        assert!(add_link(&c, d, "Docs", "/tmp/culumbus-2a/d/Other").is_err(), "в одном аккаунте путь занят");
        assert!(add_link(&c, d, "Other", "/tmp/culumbus-2a/g/Docs").is_err(), "локальная папка занята связью другого аккаунта");
        assert!(add_link(&c, d, "Docs/sub", "/tmp/culumbus-2a/d/x").is_err(), "пересечение путей внутри аккаунта");
        assert_eq!(links(&c).unwrap().len(), 2);
        // поиск связи по пути
        assert!(locate(&c, "Docs/a.txt").unwrap_err().contains("several accounts"), "без аккаунта неоднозначно");
        let (l, rel) = locate_in(&c, Some(d), "Docs/a.txt").unwrap();
        assert_eq!((l.account_id, rel.as_str()), (d, "a.txt"));
        add_link(&c, g, "OnlyG", "/tmp/culumbus-2a/g/OnlyG").unwrap();
        assert_eq!(locate(&c, "OnlyG/x").unwrap().0.account_id, g, "путь только у одного аккаунта находится без указания");
        // убрать связь одного аккаунта не трогает другой
        assert!(remove_link(&c, d, "Docs").unwrap().is_some());
        assert_eq!(links(&c).unwrap().iter().filter(|l| l.drive_path == "Docs").count(), 1);
        // выбор аккаунта по аргументу
        assert!(resolve_account(&c, None).unwrap_err().contains("several accounts"));
        assert_eq!(resolve_account(&c, Some("onedrive")).unwrap(), d);
        assert_eq!(resolve_account(&c, Some(&g.to_string())).unwrap(), g);
        find_or_add_account(&c, "google", "me@x.com").unwrap();
        assert!(resolve_account(&c, Some("me@x.com")).unwrap_err().contains("several"), "одна почта у двух облаков");
        assert!(resolve_account(&c, Some("nope")).is_err());
        // файлы корня у каждого аккаунта свои
        put_raw(&c, "root", "/tmp/culumbus-2a/root").unwrap();
        set_root_files(&c, g, true).unwrap();
        assert_eq!(root_for(&c, d).unwrap(), format!("{}/OneDrive", std::env::var("HOME").unwrap()), "у другого облака свой корень по умолчанию");
        put_raw(&c, &format!("root.{d}"), "/tmp/culumbus-2a/root").unwrap(); // bypass the overlap check on purpose
        assert!(set_root_files(&c, d, true).is_err(), "та же локальная корневая папка занята");
        assert!(root_files_link(&c, d).unwrap().is_none());
        assert_eq!(root_files_links(&c).unwrap().len(), 1);
    }

    #[test]
    fn default_root_name_uses_label() {
        assert_eq!(default_root_name("  Work ", "vlad@gmail.com"), "Work");
    }

    #[test]
    fn default_root_name_falls_back_to_email_part() {
        assert_eq!(default_root_name("", "vlad@gmail.com"), "vlad");
    }

    #[test]
    fn default_root_name_replaces_separators() {
        assert_eq!(default_root_name("Work/Home\\X", "a@b.c"), "Work_Home_X");
    }

    #[test]
    fn default_root_name_empty_is_account() {
        assert_eq!(default_root_name("  ", ""), "account");
    }

    #[test]
    fn default_root_name_cuts_email_label() {
        assert_eq!(default_root_name("vlad@gmail.com", "vlad@gmail.com"), "vlad");
        assert_eq!(default_root_name("Work", "vlad@gmail.com"), "Work");
        assert_eq!(default_root_name("@x", "vlad@gmail.com"), "account");
    }

    /// Account 1 with root /tmp/culumbus-c23/Old, the root-files link on and one fake node in it.
    fn root_files_fixture() -> Connection {
        let c = mem();
        put_raw(&c, "root", "/tmp/culumbus-c23/Old").unwrap();
        set_root_files(&c, 1, true).unwrap();
        let l = root_files_link(&c, 1).unwrap().unwrap();
        c.execute(
            "INSERT INTO nodes(account_id,link_id,sync) VALUES(1,?1,0)",
            [l.id],
        )
        .unwrap();
        c
    }

    fn node_count(c: &Connection) -> i64 {
        c.query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn root_change_switches_root_files_link_off() {
        let c = root_files_fixture();
        assert_eq!(node_count(&c), 1);
        let (v, off) = set_root_for_ex(&c, 1, "/tmp/culumbus-c23/New").unwrap();
        assert_eq!(v, "/tmp/culumbus-c23/New");
        assert!(off);
        assert!(root_files_link(&c, 1).unwrap().is_none());
        assert_eq!(node_count(&c), 0);
        assert_eq!(root_for(&c, 1).unwrap(), "/tmp/culumbus-c23/New");
    }

    #[test]
    fn root_reset_switches_root_files_link_off() {
        let c = root_files_fixture();
        let (_, off) = set_root_for_ex(&c, 1, "").unwrap();
        assert!(off);
        assert!(root_files_link(&c, 1).unwrap().is_none());
    }

    #[test]
    fn same_root_keeps_root_files_link() {
        let c = root_files_fixture();
        let (_, off) = set_root_for_ex(&c, 1, "/tmp/culumbus-c23/Old/").unwrap();
        assert!(!off);
        assert!(root_files_link(&c, 1).unwrap().is_some());
        assert_eq!(node_count(&c), 1);
    }

    #[test]
    fn root_change_leaves_other_account_link_alone() {
        let c = root_files_fixture();
        let two = ensure_account(&c, "two@x.test").unwrap();
        set_root_for(&c, two, "/tmp/culumbus-c23/Two").unwrap();
        set_root_files(&c, two, true).unwrap();
        let (_, off) = set_root_for_ex(&c, 1, "/tmp/culumbus-c23/New").unwrap();
        assert!(off);
        assert!(root_files_link(&c, two).unwrap().is_some());
        let (_, off2) = set_root_for_ex(&c, two, "/tmp/culumbus-c23/Two").unwrap();
        assert!(!off2);
    }

    #[test]
    fn reset_of_own_root_keeps_link_when_effective_root_is_same() {
        let c = root_files_fixture(); // shared root and link: /tmp/culumbus-c23/Old
        put_raw(&c, "root.1", "/tmp/culumbus-c23/Old").unwrap();
        let (_, off) = set_root_for_ex(&c, 1, "").unwrap(); // falls back to the shared root: same folder
        assert!(!off, "effective root did not change");
        assert!(root_files_link(&c, 1).unwrap().is_some());
        assert_eq!(node_count(&c), 1);
    }

    #[test]
    fn reset_of_shared_root_switches_link_off() {
        let c = root_files_fixture();
        let (_, off) = set_root_for_ex(&c, 1, "").unwrap(); // no own root: clears the shared one
        assert!(off);
        assert!(root_files_link(&c, 1).unwrap().is_none());
    }

    #[test]
    fn shared_root_write_drops_link_of_first_google_account() {
        let c = root_files_fixture();
        let (v, off) = set_shared_root(&c, "/tmp/culumbus-c23/Shared").unwrap();
        assert_eq!(v, "/tmp/culumbus-c23/Shared");
        assert!(off);
        assert!(root_files_link(&c, 1).unwrap().is_none());
        assert_eq!(node_count(&c), 0);
        // Same value again: no change.
        let c = root_files_fixture();
        let (_, off) = set_shared_root(&c, "/tmp/culumbus-c23/Old").unwrap();
        assert!(!off);
        assert!(root_files_link(&c, 1).unwrap().is_some());
    }

    #[test]
    fn shared_root_belongs_to_first_google_not_first_account() {
        let c = mem();
        c.execute("UPDATE accounts SET provider='onedrive' WHERE id=1", []).unwrap();
        let g = ensure_account(&c, "g@x.test").unwrap();
        assert_eq!(first_google_account(&c).unwrap(), Some(g));
        put_raw(&c, "root", "/tmp/culumbus-c23/G").unwrap();
        set_root_files(&c, g, true).unwrap();
        set_root_files(&c, 1, true).unwrap();
        let (_, off) = set_shared_root(&c, "/tmp/culumbus-c23/G2").unwrap();
        assert!(off);
        assert!(root_files_link(&c, g).unwrap().is_none());
        assert!(root_files_link(&c, 1).unwrap().is_some(), "link of another provider untouched");
    }

    #[test]
    fn root_files_link_compares_normalized_paths() {
        let c = root_files_fixture();
        c.execute("UPDATE links SET local_dir='/tmp/culumbus-c23/x/../Old/' WHERE drive_path='/'", []).unwrap();
        let (_, off) = set_root_for_ex(&c, 1, "/tmp/culumbus-c23/Old").unwrap();
        assert!(!off);
        assert!(root_files_link(&c, 1).unwrap().is_some());
    }

    #[test]
    fn failed_root_change_keeps_root_files_link() {
        let c = root_files_fixture();
        let two = ensure_account(&c, "two@x.test").unwrap();
        set_root_for(&c, two, "/tmp/culumbus-c23/Two").unwrap();
        // Overlap with another account's root: refused, nothing changes.
        assert!(set_root_for_ex(&c, 1, "/tmp/culumbus-c23/Two/sub").is_err());
        // Root inside the app directory: refused.
        assert!(set_root_for_ex(&c, 1, &format!("{}/.config/culumbus/x", std::env::var("HOME").unwrap())).is_err());
        assert!(c.is_autocommit(), "no transaction left open");
        assert!(root_files_link(&c, 1).unwrap().is_some());
        assert_eq!(node_count(&c), 1);
        assert_eq!(root_for(&c, 1).unwrap(), "/tmp/culumbus-c23/Old");
    }

    #[test]
    fn second_google_account_has_its_own_root() {
        let c = mem(); // account 1 is the first Google account
        put_raw(&c, "root", "/tmp/culumbus-cr/Google").unwrap();
        let second = ensure_account(&c, "vlad@gmail.com").unwrap();
        // (a) the first account keeps the global `root`
        assert_eq!(root_for(&c, 1).unwrap(), "/tmp/culumbus-cr/Google");
        // (b) the second account without a setting gets GoogleDrive-<name before '@'>
        let d = root_for(&c, second).unwrap();
        assert!(d.ends_with("/GoogleDrive-vlad"), "{d}");
        // (c) setting it writes root.<id> and leaves `root` alone
        set_root_for(&c, second, "/tmp/culumbus-cr/Vlad/").unwrap();
        assert_eq!(get_raw(&c, &format!("root.{second}")).unwrap().as_deref(), Some("/tmp/culumbus-cr/Vlad"));
        assert_eq!(get(&c, "root").unwrap(), "/tmp/culumbus-cr/Google");
        // (d) and root_for returns the written value
        assert_eq!(root_for(&c, second).unwrap(), "/tmp/culumbus-cr/Vlad");
        assert_eq!(root_for(&c, 1).unwrap(), "/tmp/culumbus-cr/Google");
    }

    #[test]
    fn second_and_third_google_accounts_get_unique_default_roots() {
        let c = mem(); // account 1 is the first Google account (uses the global `root`)
        let two = ensure_account(&c, "a@x.test").unwrap();
        let three = ensure_account(&c, "a@y.test").unwrap();
        assert!(root_for(&c, two).unwrap().ends_with("/GoogleDrive-a"), "{}", root_for(&c, two).unwrap());
        assert!(root_for(&c, three).unwrap().ends_with(&format!("/GoogleDrive-a-{three}")), "{}", root_for(&c, three).unwrap());
    }

    #[test]
    fn four_google_accounts_get_pairwise_unique_roots() {
        let c = mem();
        let two = ensure_account(&c, "a@x.test").unwrap();
        let three = ensure_account(&c, "a@y.test").unwrap();
        let r2 = root_for(&c, two).unwrap();
        assert!(r2.ends_with("/GoogleDrive-a"), "{r2}");
        let four = ensure_account(&c, "a-3@z.test").unwrap();
        assert_eq!(root_for(&c, two).unwrap(), r2); // stable after adding later accounts
        let r3 = root_for(&c, three).unwrap();
        assert!(r3.ends_with("/GoogleDrive-a-3"), "{r3}");
        assert_ne!(root_for(&c, four).unwrap(), r3);
    }

    #[test]
    fn set_root_rejects_overlap_with_other_accounts() {
        let c = mem();
        put_raw(&c, "root", "/tmp/culumbus-cr/Google").unwrap();
        let second = ensure_account(&c, "b@x.test").unwrap();
        let e1 = set_root_for(&c, second, "/tmp/culumbus-cr/Google").unwrap_err();
        assert!(e1.contains("overlaps"), "{e1}");
        assert!(set_root_for(&c, second, "/tmp/culumbus-cr/Google/sub").unwrap_err().contains("overlaps"));
        assert_eq!(set_root_for(&c, second, "/tmp/culumbus-cr/Googlex").unwrap(), "/tmp/culumbus-cr/Googlex");
        assert_eq!(set_root_for(&c, second, "/tmp/culumbus-cr/Other").unwrap(), "/tmp/culumbus-cr/Other");
    }
    #[test]
    fn explicit_root_of_first_account_wins_and_global_root_checks_overlap() {
        let c = mem();
        put_raw(&c, "root", "/tmp/culumbus-xyz/global").unwrap();
        // (a) account 1 (created by mem()) is the first one: explicit root.1 beats the global root
        put_raw(&c, "root.1", "/tmp/culumbus-xyz/own").unwrap();
        assert_eq!(root_for(&c, 1).unwrap(), "/tmp/culumbus-xyz/own");
        let second = ensure_account(&c, "b@x.test").unwrap();
        // (b) the global root may not overlap another account's root
        set_root_for(&c, second, "/tmp/culumbus-xyz/second").unwrap();
        let err = set(&c, "root", "/tmp/culumbus-xyz/second/sub").unwrap_err();
        assert!(err.contains("overlaps"), "{err}");
        // (c) non-overlapping and empty values still work
        assert_eq!(set(&c, "root", "/tmp/culumbus-xyz/ok").unwrap(), "/tmp/culumbus-xyz/ok");
        assert!(set(&c, "root", "").is_ok());
    }

    #[test]
    fn set_root_for_first_account_updates_explicit_root() {
        let c = mem();
        put_raw(&c, "root", "/tmp/culumbus-xyz/global").unwrap();
        put_raw(&c, "root.1", "/tmp/culumbus-xyz/own").unwrap();
        set_root_for(&c, 1, "/tmp/culumbus-xyz/new").unwrap();
        assert_eq!(get_raw(&c, "root.1").unwrap().as_deref(), Some("/tmp/culumbus-xyz/new"));
        assert_eq!(root_for(&c, 1).unwrap(), "/tmp/culumbus-xyz/new");
    }

    #[test]
    fn root_normalization_and_reset() {
        assert_eq!(normalize_lexical(Path::new("/tmp/culumbus-xyz/a/../b/./c/")), "/tmp/culumbus-xyz/b/c");
        assert_eq!(normalize_lexical(Path::new("/../x")), "/x");
        assert_eq!(normalize_lexical(Path::new("/tmp//culumbus-xyz///y")), "/tmp/culumbus-xyz/y");
        let c = mem();
        set(&c, "root", "/tmp/culumbus-xyz/Google").unwrap();
        let second = ensure_account(&c, "b@x.test").unwrap();
        let err = set_root_for(&c, second, "/tmp/culumbus-xyz/x/../Google").unwrap_err();
        assert!(err.contains("overlaps"), "{err}");
        // plain path works as before
        assert_eq!(set_root_for(&c, second, "/tmp/culumbus-xyz/plain").unwrap(), "/tmp/culumbus-xyz/plain");
        // empty value resets the explicit root
        let r = set_root_for(&c, second, "").unwrap();
        assert_eq!(get_raw(&c, &format!("root.{second}")).unwrap(), None);
        assert_eq!(r, root_for(&c, second).unwrap());
        assert!(r.contains("GoogleDrive-"), "{r}");
    }

    #[test]
    fn root_may_not_lie_inside_own_link_folder() {
        let c = mem();
        let second = ensure_account(&c, "b@x.test").unwrap();
        let ins = |acc: i64, dp: &str, ld: &str| {
            c.execute(
                "INSERT INTO links(account_id,drive_path,local_dir,added_at,pick) VALUES(?1,?2,?3,0,0)",
                params![acc, dp, ld],
            )
            .unwrap();
        };
        ins(1, "Docs", "/tmp/culumbus-lk/a/Docs");
        // (1) inside or equal to own link folder: refused
        for bad in ["/tmp/culumbus-lk/a/Docs", "/tmp/culumbus-lk/a/Docs/sub"] {
            let err = set_root_for(&c, 1, bad).unwrap_err();
            assert!(err.contains("lies inside the folder of an existing link"), "{err}");
        }
        // (2) sibling with a common string prefix: fine
        assert_eq!(set_root_for(&c, 1, "/tmp/culumbus-lk/a/Docs2").unwrap(), "/tmp/culumbus-lk/a/Docs2");
        // (3) root enclosing the link folder: fine
        assert_eq!(set_root_for(&c, 1, "/tmp/culumbus-lk/a").unwrap(), "/tmp/culumbus-lk/a");
        // (4) another account's link folder: root inside it, equal to it, or enclosing it is refused
        ins(second, "Z", "/tmp/culumbus-lk/z/F");
        for bad in ["/tmp/culumbus-lk/z/F/x", "/tmp/culumbus-lk/z/F", "/tmp/culumbus-lk/z"] {
            let err = set_root_for(&c, 1, bad).unwrap_err();
            assert!(err.contains("link of another account"), "{err}");
        }
        // root-files link ('/') sits in the root itself: same root again is fine, a subfolder is not
        ins(second, "/", "/tmp/culumbus-lk/rf");
        assert_eq!(set_root_for(&c, second, "/tmp/culumbus-lk/rf").unwrap(), "/tmp/culumbus-lk/rf");
        assert!(set_root_for(&c, second, "/tmp/culumbus-lk/rf/sub").is_err());
        // trailing slash, `..` and doubled slashes in local_dir do not bypass the check
        ins(second, "T", "/tmp/culumbus-lk/t/Docs/");
        ins(second, "U", "/tmp/culumbus-lk/u/x/../Docs");
        ins(second, "V", "/tmp/culumbus-lk//v/Docs");
        for bad in ["/tmp/culumbus-lk/t/Docs/s", "/tmp/culumbus-lk/u/Docs/s", "/tmp/culumbus-lk/v/Docs"] {
            assert!(set_root_for(&c, second, bad).is_err(), "{bad}");
        }
        // a pick link counts too
        c.execute("INSERT INTO links(account_id,drive_path,local_dir,added_at,pick) VALUES(?1,'P','/tmp/culumbus-lk/p/Pk',0,1)", params![second]).unwrap();
        assert!(set_root_for(&c, second, "/tmp/culumbus-lk/p/Pk/s").is_err());
        // live scenario: link <root>/Docs, same root set again -> Ok
        let third = ensure_account(&c, "c@x.test").unwrap();
        set_root_for(&c, third, "/tmp/culumbus-lk/live").unwrap();
        ins(third, "Docs", "/tmp/culumbus-lk/live/Docs");
        assert_eq!(set_root_for(&c, third, "/tmp/culumbus-lk/live").unwrap(), "/tmp/culumbus-lk/live");
        // empty value (reset) is not checked
        assert!(set_root_for(&c, 1, "").is_ok());
    }

    #[test]
    fn root_cannot_be_program_folder_or_home() {
        let c = mem();
        let cfg = dir().unwrap();
        for bad in [cfg.to_string_lossy().into_owned(), cfg.join("sub").to_string_lossy().into_owned(), home().unwrap().to_string_lossy().into_owned()] {
            assert!(set_root_for(&c, 1, &bad).is_err(), "{bad}");
            assert!(set(&c, "root", &bad).is_err(), "{bad}");
        }
        // root-files link: a root saved in the settings table by other means is still refused
        let second = ensure_account(&c, "b@x.test").unwrap();
        put_raw(&c, &format!("root.{second}"), &cfg.to_string_lossy()).unwrap();
        assert!(set_root_files(&c, second, true).is_err());
        assert!(root_files_link(&c, second).unwrap().is_none());
    }

    #[test]
    fn forgetting_account_clears_pause_and_roots() {
        let c = mem();
        let two = ensure_account(&c, "b@x.test").unwrap();
        set_account_paused(&c, two, true).unwrap();
        put_raw(&c, &format!("drive_root.{two}"), "x").unwrap();
        c.execute("DELETE FROM accounts WHERE id=?1", [two]).unwrap();
        forget_account_settings(&c, two).unwrap();
        let again = ensure_account(&c, "b@x.test").unwrap();
        assert_eq!(again, two);
        assert!(!is_account_paused(&c, again));
        assert_eq!(get_raw(&c, &format!("drive_root.{two}")).unwrap(), None);
    }

    #[test]
    fn root_reset_and_edge_cases() {
        let c = mem();
        set(&c, "root", "/tmp/culumbus-xyz/x").unwrap();
        set_root_for(&c, 1, "").unwrap();
        assert_eq!(get(&c, "root").unwrap(), "");
        assert_eq!(set(&c, "root", "/tmp/culumbus-xyz/a/../b").unwrap(), "/tmp/culumbus-xyz/b");
        for bad in ["/", "//", "/.."] {
            assert!(set_root_for(&c, 1, bad).is_err(), "{bad}");
        }
        let second = ensure_account(&c, "b@x.test").unwrap();
        put_raw(&c, &format!("root.{second}"), "/tmp/culumbus-xyz/explicit").unwrap();
        ensure_account(&c, "b@x.test").unwrap();
        assert_eq!(get_raw(&c, &format!("root.{second}")).unwrap().as_deref(), Some("/tmp/culumbus-xyz/explicit"));
    }
}
