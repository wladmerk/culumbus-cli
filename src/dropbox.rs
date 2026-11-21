//! Dropbox API v2: вход (OAuth, PKCE без секрета), листинг и лента изменений (`list_folder` с курсором),
//! загрузка и скачивание, перенос, удаление. Движок видит Dropbox только через `Provider` (внизу).
//!
//! Устройство отличается от Google Drive: родитель задаётся путём, не номером; запись об удалении приходит без номера.
//! Поэтому у `Item` заполняется `path` (в нижнем регистре), а кеш (`cache.rs`) сам находит родителя и убирает удалённое по пути.
//! Сверено с описанием API 2026-11-20; на живом аккаунте проверяется отдельно (см. `docs/PROVIDERS.md`).
use crate::{
    auth,
    cache::{BY_PATH, PATH_ROOT, parent_of_path},
    drive::{agent, parse_time, Change, Changes, Item, FOLDER},
    hash::HashKind,
    provider::Provider,
};
use serde_json::{json, Value};
use std::{cell::RefCell, collections::HashMap, fs::File, io::Read, io::Write, path::Path, time::Duration};

pub const AUTH_URI: &str = "https://www.dropbox.com/oauth2/authorize";
pub const TOKEN_URI: &str = "https://api.dropboxapi.com/oauth2/token";
const API: &str = "https://api.dropboxapi.com/2";
const CONTENT: &str = "https://content.dropboxapi.com/2";
/// Файлы до этого размера уходят одним запросом (предел Dropbox 150 МБ), больше: сессией кусками.
const SINGLE_UPLOAD_MAX: u64 = 140 * 1024 * 1024;
const CHUNK: usize = 8 * 1024 * 1024;

// ---------- вход ----------

/// Начало входа: адрес страницы Dropbox, секрет PKCE и `state`. `token_access_type=offline` даёт долгоживущий refresh token.
pub fn begin(app_key: &str, redirect: &str) -> Result<(String, String, String), String> {
    let verifier = auth::random_b64()?;
    let state = auth::random_b64()?;
    let url = format!(
        "{AUTH_URI}?client_id={}&response_type=code&redirect_uri={}&code_challenge={}&code_challenge_method=S256&state={}&token_access_type=offline",
        auth::enc(app_key),
        auth::enc(redirect),
        auth::challenge(&verifier),
        state
    );
    Ok((url, verifier, state))
}

fn token_call(form: &[(&str, &str)]) -> Result<Value, String> {
    match agent().post(TOKEN_URI).send_form(form) {
        Ok(r) => r.into_json().map_err(|e| e.to_string()),
        Err(ureq::Error::Status(code, r)) => Err(format!("{code}: {}", r.into_string().unwrap_or_default())),
        Err(e) => Err(e.to_string()),
    }
}

/// Обмен `code` на токены: (access, refresh).
pub fn finish(app_key: &str, code: &str, redirect: &str, verifier: &str) -> Result<(String, String), String> {
    let j = token_call(&[("code", code), ("grant_type", "authorization_code"), ("client_id", app_key), ("redirect_uri", redirect), ("code_verifier", verifier)])?;
    let access = j["access_token"].as_str().ok_or("no access_token in the answer")?.to_string();
    let refresh = j["refresh_token"].as_str().ok_or("Dropbox returned no refresh token (the app must be created with offline access)")?.to_string();
    Ok((access, refresh))
}

/// Новый access token по refresh token. Ошибка с "invalid_grant": нужен повторный вход.
pub fn refresh(app_key: &str, refresh_token: &str) -> Result<String, String> {
    let mut last = String::new();
    for n in 0..5u32 {
        match token_call(&[("grant_type", "refresh_token"), ("refresh_token", refresh_token), ("client_id", app_key)]) {
            Ok(j) => return j["access_token"].as_str().map(String::from).ok_or_else(|| "no access_token in the answer".into()),
            Err(e) if auth::retryable(&e) && n < 4 => {
                eprintln!("Dropbox token refresh failed ({}), retry {} in {}s", e.lines().next().unwrap_or(""), n + 1, 1u64 << n);
                std::thread::sleep(Duration::from_secs(1 << n));
                last = e;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

// ---------- запросы ----------

/// Запрос с повторами: 429 (пауза из `Retry-After`), 5xx и сетевые сбои. Остальные ошибки возвращаются сразу.
fn request(f: impl Fn() -> Result<ureq::Response, ureq::Error>) -> Result<ureq::Response, String> {
    for n in 0..6u32 {
        let wait = match f() {
            Ok(r) => return Ok(r),
            Err(ureq::Error::Status(c, r)) => {
                let after = r.header("Retry-After").and_then(|v| v.parse::<u64>().ok());
                let body = r.into_string().unwrap_or_default();
                if c == 429 || c >= 500 {
                    after.unwrap_or(1u64 << n)
                } else {
                    return Err(format!("{c}: {body}"));
                }
            }
            Err(e) => {
                eprintln!("Dropbox: {e}");
                1u64 << n
            }
        };
        eprintln!("retry {} after {wait}s", n + 1);
        std::thread::sleep(Duration::from_secs(wait));
    }
    Err("retries exhausted".into())
}

/// Вызов `api.dropboxapi.com/2/<endpoint>`; без тела для методов без аргументов.
pub fn rpc(token: &str, endpoint: &str, body: Option<&Value>) -> Result<Value, String> {
    let url = format!("{API}/{endpoint}");
    let r = request(|| {
        let q = agent().post(&url).set("Authorization", &format!("Bearer {token}"));
        match body {
            Some(b) => q.send_json(b.clone()),
            None => q.call(),
        }
    })?;
    r.into_json().map_err(|e| e.to_string())
}

/// Аргумент в заголовке `Dropbox-API-Arg`: JSON, где всё не-ASCII записано как `\uXXXX` (заголовок не может нести UTF-8).
pub fn arg_header(v: &Value) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{:04x}", u));
            }
        }
    }
    out
}

fn content(token: &str, endpoint: &str, arg: &Value, body: &[u8]) -> Result<ureq::Response, String> {
    let url = format!("{CONTENT}/{endpoint}");
    let hdr = arg_header(arg);
    request(|| {
        agent()
            .post(&url)
            .set("Authorization", &format!("Bearer {token}"))
            .set("Dropbox-API-Arg", &hdr)
            .set("Content-Type", "application/octet-stream")
            .send_bytes(body)
    })
}

// ---------- разбор ответов ----------

/// Один элемент ответа `list_folder`: файл или папка (`Some`), запись об удалении (путь), либо пропускаемое (`None`).
pub enum Entry {
    Item(Item),
    Deleted(String),
    Skip,
}

pub fn parse_entry(v: &Value) -> Result<Entry, String> {
    let tag = v[".tag"].as_str().unwrap_or("");
    let path = v["path_lower"].as_str().map(String::from);
    match tag {
        "deleted" => Ok(Entry::Deleted(path.ok_or("deleted entry without a path")?)),
        "file" | "folder" => {
            // файлы, которые нельзя скачать (документы Paper): не синхронизируем
            if tag == "file" && v["is_downloadable"].as_bool() == Some(false) {
                return Ok(Entry::Skip);
            }
            let id = v["id"].as_str().ok_or("entry without an id")?.to_string();
            let name = v["name"].as_str().ok_or("entry without a name")?.to_string();
            let folder = tag == "folder";
            let modified = v["client_modified"].as_str().or_else(|| v["server_modified"].as_str()).and_then(parse_time).unwrap_or(0);
            Ok(Entry::Item(Item {
                id,
                name,
                mime: if folder { FOLDER.into() } else { "application/octet-stream".into() },
                parent: None,
                modified_ms: modified,
                hash: v["content_hash"].as_str().map(String::from),
                size: if folder { None } else { v["size"].as_i64() },
                version: None,
                trashed: false,
                head_rev_ms: None,
                path,
            }))
        }
        other => Err(format!("unknown entry type `{other}`")),
    }
}

/// Страница `list_folder` как элементы (удалённое пропускается: полный листинг его не показывает) и курсор продолжения.
pub fn items_from(v: &Value) -> Result<(Vec<Item>, Option<String>), String> {
    let mut items = vec![];
    for e in v["entries"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        if let Entry::Item(i) = parse_entry(e)? {
            items.push(i);
        }
    }
    let next = if v["has_more"].as_bool() == Some(true) { v["cursor"].as_str().map(String::from) } else { None };
    Ok((items, next))
}

/// Страница `list_folder/continue` как изменения. Удаление приходит без номера: его «номер» это `BY_PATH` + путь.
pub fn changes_from(v: &Value) -> Result<Changes, String> {
    let mut changes = vec![];
    for e in v["entries"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        match parse_entry(e)? {
            Entry::Item(i) => changes.push(Change { id: i.id.clone(), removed: false, item: Some(i) }),
            Entry::Deleted(p) => changes.push(Change { id: format!("{BY_PATH}{p}"), removed: true, item: None }),
            Entry::Skip => {}
        }
    }
    let cursor = v["cursor"].as_str().map(String::from);
    let more = v["has_more"].as_bool() == Some(true);
    Ok(Changes { changes, next: if more { cursor.clone() } else { None }, new_start: if more { None } else { cursor } })
}

/// Время для `client_modified`: секунды Unix -> `2024-01-02T03:04:05Z`.
pub fn iso_time(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn file_mtime_iso(path: &Path) -> String {
    let secs = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64);
    iso_time(secs)
}

fn item_of(v: &Value) -> Result<Item, String> {
    item_tagged(v, "file")
}

/// Upload and create_folder answers carry no `.tag`: the caller knows the kind.
fn item_tagged(v: &Value, default_tag: &str) -> Result<Item, String> {
    let mut v = v.clone();
    if v[".tag"].is_null() {
        v[".tag"] = json!(default_tag);
    }
    match parse_entry(&v)? {
        Entry::Item(i) => Ok(i),
        _ => Err("the cloud did not return a file or a folder".into()),
    }
}

// ---------- провайдер ----------

pub struct Dropbox {
    token: String,
    /// Путь папки по её номеру (запоминаем, чтобы не спрашивать у Dropbox дважды).
    paths: RefCell<HashMap<String, String>>,
}

impl Dropbox {
    pub fn new(access: String) -> Self {
        Dropbox { token: access, paths: RefCell::new(HashMap::new()) }
    }

    /// Провайдер по сохранённому входу аккаунта: ключ приложения из настроек, refresh token из файла аккаунта.
    pub fn for_account(conn: &rusqlite::Connection, id: i64) -> Result<Self, String> {
        let dir = crate::config::dir()?;
        let p = crate::config::token_file_in(&dir, id);
        let text = std::fs::read_to_string(&p).map_err(|e| format!("token.json ({}): {e}; run `culumbus login --cloud dropbox`", p.display()))?;
        let j: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        // временный токен из консоли приложения (`login --access-token`): без обновления
        if let Some(a) = j["access_token"].as_str().filter(|_| j["refresh_token"].is_null()) {
            return Ok(Self::new(a.to_string()));
        }
        let key = crate::config::get(conn, "dropbox-key")?;
        if key.is_empty() {
            return Err("the Dropbox app key is not set: `culumbus config set dropbox-key <App key>`".into());
        }
        Ok(Self::new(refresh(&key, j["refresh_token"].as_str().ok_or("no refresh_token in token.json")?)?))
    }

    /// Путь папки по номеру: корень это пустой путь.
    fn path_of(&self, id: &str) -> Result<String, String> {
        if id == PATH_ROOT {
            return Ok(String::new());
        }
        if let Some(p) = self.paths.borrow().get(id) {
            return Ok(p.clone());
        }
        let it = self.get_item(id)?;
        let p = it.path.ok_or("the cloud did not tell the path")?;
        self.paths.borrow_mut().insert(id.to_string(), p.clone());
        Ok(p)
    }

    fn join(parent: &str, name: &str) -> String {
        format!("{parent}/{name}")
    }

    fn upload(&self, commit: Value, path: &Path) -> Result<Item, String> {
        let size = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
        let v: Value = if size <= SINGLE_UPLOAD_MAX {
            let mut data = Vec::with_capacity(size as usize);
            File::open(path).and_then(|mut f| f.read_to_end(&mut data)).map_err(|e| format!("{}: {e}", path.display()))?;
            content(&self.token, "files/upload", &commit, &data)?.into_json().map_err(|e| e.to_string())?
        } else {
            self.upload_session(commit, path)?
        };
        item_of(&v)
    }

    /// Большой файл кусками: start, append_v2 по 8 МиБ, finish с описанием записи.
    fn upload_session(&self, commit: Value, path: &Path) -> Result<Value, String> {
        let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut buf = vec![0u8; CHUNK];
        let first = read_full(&mut f, &mut buf)?;
        let start: Value = content(&self.token, "files/upload_session/start", &json!({"close": false}), &buf[..first])?.into_json().map_err(|e| e.to_string())?;
        let sid = start["session_id"].as_str().ok_or("no session_id")?.to_string();
        let mut offset = first as u64;
        loop {
            let n = read_full(&mut f, &mut buf)?;
            let cursor = json!({"session_id": sid, "offset": offset});
            if n < CHUNK {
                let r = content(&self.token, "files/upload_session/finish", &json!({"cursor": cursor, "commit": commit}), &buf[..n])?;
                return r.into_json().map_err(|e| e.to_string());
            }
            content(&self.token, "files/upload_session/append_v2", &json!({"cursor": cursor, "close": false}), &buf[..n])?;
            offset += n as u64;
        }
    }
}

fn read_full(f: &mut File, buf: &mut [u8]) -> Result<usize, String> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(n)
}

impl Provider for Dropbox {
    fn kind(&self) -> &'static str {
        "dropbox"
    }
    fn hash_kind(&self) -> HashKind {
        HashKind::DropboxContent
    }
    fn whoami(&self) -> Result<(String, String), String> {
        let j = rpc(&self.token, "users/get_current_account", None)?;
        Ok((j["email"].as_str().unwrap_or("").to_string(), j["name"]["display_name"].as_str().unwrap_or("").to_string()))
    }
    fn root_id(&self) -> Result<String, String> {
        Ok(PATH_ROOT.to_string())
    }
    fn start_token(&self) -> Result<String, String> {
        let j = rpc(&self.token, "files/list_folder/get_latest_cursor", Some(&json!({"path": "", "recursive": true, "include_deleted": true, "include_non_downloadable_files": false})))?;
        j["cursor"].as_str().map(String::from).ok_or_else(|| "no cursor".into())
    }
    fn list_page(&self, page: Option<&str>) -> Result<(Vec<Item>, Option<String>), String> {
        let j = match page {
            None => rpc(&self.token, "files/list_folder", Some(&json!({"path": "", "recursive": true, "include_deleted": false, "include_non_downloadable_files": false, "limit": 2000})))?,
            Some(c) => rpc(&self.token, "files/list_folder/continue", Some(&json!({"cursor": c})))?,
        };
        items_from(&j)
    }
    fn changes_page(&self, token: &str) -> Result<Changes, String> {
        changes_from(&rpc(&self.token, "files/list_folder/continue", Some(&json!({"cursor": token})))?)
    }
    fn download(&self, id: &str, out: &mut dyn Write) -> Result<u64, String> {
        let r = content(&self.token, "files/download", &json!({"path": id}), &[])?;
        std::io::copy(&mut r.into_reader(), out).map_err(|e| e.to_string())
    }
    fn export_mime(&self, _item_mime: &str, _mode: &str) -> Option<&'static str> {
        None
    }
    fn export(&self, _id: &str, _mime: &str, _out: &mut dyn Write) -> Result<u64, String> {
        Err("Dropbox has no native documents to export".into())
    }
    fn head_revision_ms(&self, _id: &str) -> Result<Option<i64>, String> {
        Ok(None)
    }
    fn create_folder(&self, name: &str, parent: &str) -> Result<Item, String> {
        let path = Self::join(&self.path_of(parent)?, name);
        let j = rpc(&self.token, "files/create_folder_v2", Some(&json!({"path": path, "autorename": false})))?;
        let it = item_tagged(&j["metadata"], "folder")?;
        if let Some(p) = &it.path {
            self.paths.borrow_mut().insert(it.id.clone(), p.clone());
        }
        Ok(it)
    }
    fn create_file(&self, name: &str, parent: &str, path: &Path) -> Result<Item, String> {
        let dest = Self::join(&self.path_of(parent)?, name);
        self.upload(json!({"path": dest, "mode": "add", "autorename": false, "mute": true, "client_modified": file_mtime_iso(path)}), path)
    }
    fn update_content(&self, id: &str, path: &Path) -> Result<Item, String> {
        self.upload(json!({"path": id, "mode": "overwrite", "autorename": false, "mute": true, "client_modified": file_mtime_iso(path)}), path)
    }
    fn rename_move(&self, id: &str, name: &str, add_parent: Option<&str>, _remove_parent: Option<&str>) -> Result<Item, String> {
        let parent_path = match add_parent {
            Some(p) => self.path_of(p)?,
            None => parent_of_path(&self.get_item(id)?.path.ok_or("the cloud did not tell the path")?),
        };
        let j = rpc(&self.token, "files/move_v2", Some(&json!({"from_path": id, "to_path": Self::join(&parent_path, name), "autorename": false})))?;
        let it = item_of(&j["metadata"])?;
        if it.is_folder() {
            self.paths.borrow_mut().clear(); // пути вложенных папок сдвинулись
        }
        Ok(it)
    }
    fn get_item(&self, id: &str) -> Result<Item, String> {
        item_of(&rpc(&self.token, "files/get_metadata", Some(&json!({"path": id})))?)
    }
    fn trash(&self, id: &str) -> Result<(), String> {
        rpc(&self.token, "files/delete_v2", Some(&json!({"path": id})))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: &str, name: &str, path: &str) -> Value {
        json!({".tag": "file", "id": id, "name": name, "path_lower": path, "path_display": path, "size": 12,
               "client_modified": "2024-01-02T03:04:05Z", "server_modified": "2024-01-02T03:04:09Z", "content_hash": "abc", "rev": "015f", "is_downloadable": true})
    }

    #[test]
    fn entries() {
        let Entry::Item(f) = parse_entry(&file("id:1", "Ä.txt", "/ä.txt")).unwrap() else { panic!() };
        assert_eq!((f.id.as_str(), f.name.as_str(), f.path.as_deref(), f.size, f.hash.as_deref()), ("id:1", "Ä.txt", Some("/ä.txt"), Some(12), Some("abc")));
        assert_eq!(f.modified_ms, 1_704_164_645_000, "время изменения клиента, не сервера");
        assert!(!f.is_folder() && f.parent.is_none());
        let Entry::Item(d) = parse_entry(&json!({".tag": "folder", "id": "id:2", "name": "Docs", "path_lower": "/docs"})).unwrap() else { panic!() };
        assert!(d.is_folder() && d.size.is_none() && d.hash.is_none());
        match parse_entry(&json!({".tag": "deleted", "name": "x", "path_lower": "/docs/x"})).unwrap() {
            Entry::Deleted(p) => assert_eq!(p, "/docs/x"),
            _ => panic!(),
        }
        // документ Paper: не скачивается, пропускаем
        let mut paper = file("id:3", "n.paper", "/n.paper");
        paper["is_downloadable"] = json!(false);
        assert!(matches!(parse_entry(&paper).unwrap(), Entry::Skip));
        assert!(parse_entry(&json!({".tag": "weird"})).is_err());
        assert!(parse_entry(&json!({".tag": "file", "name": "x"})).is_err(), "без номера нельзя");
    }

    #[test]
    fn upload_and_folder_answers_without_tag() {
        let f = item_of(&json!({"id": "id:1", "name": "a", "path_lower": "/a", "size": 3})).unwrap();
        assert_eq!(f.mime, "application/octet-stream");
        let d = item_tagged(&json!({"id": "id:2", "name": "d", "path_lower": "/d"}), "folder").unwrap();
        assert_eq!(d.mime, FOLDER);
    }

    #[test]
    fn pages_and_changes() {
        let page = json!({"entries": [file("id:1", "a", "/a"), {".tag": "deleted", "path_lower": "/old"}], "cursor": "C1", "has_more": true});
        let (items, next) = items_from(&page).unwrap();
        assert_eq!((items.len(), next.as_deref()), (1, Some("C1")), "полный листинг удалённого не показывает");
        let last = json!({"entries": [], "cursor": "C2", "has_more": false});
        assert_eq!(items_from(&last).unwrap().1, None);
        let ch = changes_from(&page).unwrap();
        assert_eq!(ch.next.as_deref(), Some("C1"));
        assert!(ch.new_start.is_none());
        assert_eq!((ch.changes[0].id.as_str(), ch.changes[0].removed), ("id:1", false));
        assert_eq!((ch.changes[1].id.as_str(), ch.changes[1].removed), ("path:/old", true));
        let end = changes_from(&last).unwrap();
        assert_eq!((end.next, end.new_start.as_deref()), (None, Some("C2")));
    }

    #[test]
    fn header_escaping_and_times() {
        assert_eq!(arg_header(&json!({"path": "/Привет/ñ.txt"})), r#"{"path":"/\u041f\u0440\u0438\u0432\u0435\u0442/\u00f1.txt"}"#);
        assert_eq!(arg_header(&json!({"path": "/😀"})), r#"{"path":"/\ud83d\ude00"}"#, "вне BMP: суррогатная пара");
        assert!(arg_header(&json!({"a": "plain"})).is_ascii());
        assert_eq!(iso_time(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_time(1_704_164_645), "2024-01-02T03:04:05Z");
        assert_eq!(iso_time(951_868_800), "2000-03-01T00:00:00Z");
        assert_eq!(parse_time(&iso_time(1_704_164_645)), Some(1_704_164_645_000));
    }

    #[test]
    fn login_address_is_pkce_offline() {
        let (url, verifier, state) = begin("KEY123", "http://127.0.0.1:8484/").unwrap();
        assert!(url.starts_with(AUTH_URI) && url.contains("client_id=KEY123") && url.contains("code_challenge_method=S256"), "{url}");
        assert!(url.contains("token_access_type=offline") && url.contains(&format!("state={state}")), "{url}");
        assert!(url.contains(&format!("code_challenge={}", auth::challenge(&verifier))));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8484%2F"), "{url}");
    }
}
