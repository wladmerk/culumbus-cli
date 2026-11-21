//! Клиент Drive v3, только чтение. Токен доступа передаёт вызывающий.
//! ponytail: общие диски (supportsAllDrives) и несколько родителей не поддержаны; добавить при необходимости.
use serde_json::Value;
use std::io::{self, Write};
use std::sync::OnceLock;
use std::time::Duration;

const API: &str = "https://www.googleapis.com/drive/v3";
pub const FOLDER: &str = "application/vnd.google-apps.folder";
pub const SHORTCUT: &str = "application/vnd.google-apps.shortcut";
pub const FIELDS: &str = "id,name,mimeType,parents,modifiedTime,md5Checksum,size,version,trashed";

#[derive(Debug, PartialEq, Clone)]
pub struct Item {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub parent: Option<String>,
    pub modified_ms: i64,
    pub hash: Option<String>,
    pub size: Option<i64>,
    pub version: Option<i64>,
    pub trashed: bool,
    /// Время головной ревизии (только Google-документы). Заполняет вызывающий через `head_revision_ms`, в листинге его нет.
    pub head_rev_ms: Option<i64>,
    /// Путь элемента в облаке без учёта регистра (`/папка/файл`): у облаков, где родитель задаётся путём (Dropbox), а не номером.
    /// Кеш по нему находит `parent`. У Google None.
    pub path: Option<String>,
}

impl Item {
    pub fn is_folder(&self) -> bool {
        self.mime == FOLDER
    }
    /// Документ, который можно экспортировать (Docs/Sheets/Slides). Drawings, Forms и прочее пропускаем.
    pub fn is_gdoc(&self) -> bool {
        export_mime(&self.mime, "office").is_some()
    }
}

#[derive(Debug)]
pub struct Change {
    pub id: String,
    pub removed: bool,
    pub item: Option<Item>,
}

#[derive(Debug)]
pub struct Changes {
    pub changes: Vec<Change>,
    pub next: Option<String>,
    pub new_start: Option<String>,
}

/// MIME экспорта для Google-документа. mode: "office" | "opendocument".
pub fn export_mime(mime: &str, mode: &str) -> Option<&'static str> {
    Some(match (mime, mode) {
        ("application/vnd.google-apps.document", "office") => {
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        }
        ("application/vnd.google-apps.spreadsheet", "office") => {
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        }
        ("application/vnd.google-apps.presentation", "office") => {
            "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        }
        ("application/vnd.google-apps.document", "opendocument") => {
            "application/vnd.oasis.opendocument.text"
        }
        ("application/vnd.google-apps.spreadsheet", "opendocument") => {
            "application/vnd.oasis.opendocument.spreadsheet"
        }
        ("application/vnd.google-apps.presentation", "opendocument") => {
            "application/vnd.oasis.opendocument.presentation"
        }
        _ => return None,
    })
}

/// RFC 3339 в UTC ("2024-01-02T03:04:05.123Z") в миллисекунды Unix.
pub fn parse_time(s: &str) -> Option<i64> {
    let s = s.strip_suffix('Z')?;
    let (d, t) = s.split_once('T')?;
    let mut dp = d.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, dd) = (dp.next()??, dp.next()??, dp.next()??);
    let (hms, frac) = t.split_once('.').unwrap_or((t, ""));
    let mut tp = hms.split(':').map(|x| x.parse::<i64>().ok());
    let (h, mi, se) = (tp.next()??, tp.next()??, tp.next()??);
    let ms = if frac.is_empty() {
        0
    } else {
        let f = frac.get(..frac.len().min(3))?;
        f.parse::<i64>().ok()? * 10i64.pow(3 - f.len() as u32)
    };
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + dd - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((((days * 24 + h) * 60 + mi) * 60 + se) * 1000 + ms)
}

pub fn parse_item(v: &Value) -> Result<Item, String> {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str());
    let num = |k: &str| s(k).and_then(|x| x.parse::<i64>().ok());
    Ok(Item {
        id: s("id").ok_or("item without id")?.into(),
        name: s("name").ok_or("item without name")?.into(),
        mime: s("mimeType").ok_or("item without mimeType")?.into(),
        parent: v["parents"][0].as_str().map(String::from),
        modified_ms: s("modifiedTime")
            .and_then(parse_time)
            .ok_or("bad modifiedTime")?,
        hash: s("md5Checksum").map(String::from),
        size: num("size"),
        version: num("version"),
        trashed: v["trashed"].as_bool().unwrap_or(false),
        head_rev_ms: None,
        path: None,
    })
}

/// Время головной ревизии файла. `None`: ревизии недоступны (нет прав, тип без ревизий).
pub fn head_revision_ms(token: &str, id: &str) -> Result<Option<i64>, String> {
    match get(token, &format!("{API}/files/{id}/revisions/head"), &[("fields", "modifiedTime")]) {
        Ok(r) => Ok(json(r)?["modifiedTime"].as_str().and_then(parse_time)),
        Err(e) if e.starts_with("403") || e.starts_with("404") => Ok(None),
        Err(e) => Err(e),
    }
}

/// Один агент на процесс, с таймаутами (у ureq их по умолчанию нет). Соединения не копятся в пуле:
/// после обрыва сети «мёртвое» соединение из пула вешало вызов навсегда (`timeout_read` на нём не срабатывал).
pub fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(60))
            .timeout_write(Duration::from_secs(60))
            .max_idle_connections(0)
            .max_idle_connections_per_host(0)
            .build()
    })
}

/// GET с повторами: 429, 5xx, 403 rateLimitExceeded и сетевые сбои (экспоненциальная пауза).
/// Каждый повтор печатается в stderr.
pub fn get(token: &str, url: &str, query: &[(&str, &str)]) -> Result<ureq::Response, String> {
    for n in 0..6u32 {
        let mut r = agent()
            .get(url)
            .set("Authorization", &format!("Bearer {token}"));
        for (k, v) in query {
            r = r.query(k, v);
        }
        let why = match r.call() {
            Ok(x) => return Ok(x),
            Err(ureq::Error::Status(c, x)) => {
                let body = x.into_string().unwrap_or_default();
                if c == 429 || c >= 500 || (c == 403 && body.contains("ateLimitExceeded")) {
                    format!("{c}")
                } else {
                    return Err(format!("{c}: {body}"));
                }
            }
            Err(e) => e.to_string(),
        };
        eprintln!("retry {} after {}s: {why}", n + 1, 1u64 << n);
        std::thread::sleep(Duration::from_secs(1 << n));
    }
    Err("retries exhausted".into())
}

fn json(r: ureq::Response) -> Result<Value, String> {
    r.into_json().map_err(|e| e.to_string())
}

/// Страница не удалённых в корзину файлов. Следующая страница: вернувшийся токен.
pub fn list_page(token: &str, page: Option<&str>) -> Result<(Vec<Item>, Option<String>), String> {
    let fields = format!("nextPageToken,files({FIELDS})");
    let mut q = vec![
        ("q", "trashed=false"),
        ("pageSize", "1000"),
        ("fields", fields.as_str()),
    ];
    if let Some(p) = page {
        q.push(("pageToken", p));
    }
    let j = json(get(token, &format!("{API}/files"), &q)?)?;
    let items = j["files"]
        .as_array()
        .map(|a| a.iter().map(parse_item).collect::<Result<Vec<_>, _>>())
        .unwrap_or(Ok(vec![]))?;
    Ok((items, j["nextPageToken"].as_str().map(String::from)))
}

pub fn start_token(token: &str) -> Result<String, String> {
    let j = json(get(token, &format!("{API}/changes/startPageToken"), &[])?)?;
    j["startPageToken"]
        .as_str()
        .map(String::from)
        .ok_or_else(|| "no startPageToken".into())
}

pub fn parse_changes(j: &Value) -> Result<Changes, String> {
    let mut changes = vec![];
    for c in j["changes"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        changes.push(Change {
            id: c["fileId"].as_str().ok_or("change without fileId")?.into(),
            removed: c["removed"].as_bool().unwrap_or(false),
            item: match c.get("file") {
                Some(f) if f.is_object() => Some(parse_item(f)?),
                _ => None,
            },
        });
    }
    Ok(Changes {
        changes,
        next: j["nextPageToken"].as_str().map(String::from),
        new_start: j["newStartPageToken"].as_str().map(String::from),
    })
}

pub fn changes_page(token: &str, page_token: &str) -> Result<Changes, String> {
    let fields = format!("nextPageToken,newStartPageToken,changes(fileId,removed,file({FIELDS}))");
    let q = [
        ("pageToken", page_token),
        ("pageSize", "1000"),
        ("includeRemoved", "true"),
        ("fields", fields.as_str()),
    ];
    parse_changes(&json(get(token, &format!("{API}/changes"), &q)?)?)
}

/// Скачивание обычного файла. Возвращает число записанных байт.
pub fn download(token: &str, id: &str, out: &mut impl Write) -> Result<u64, String> {
    let r = get(token, &format!("{API}/files/{id}"), &[("alt", "media")])?;
    io::copy(&mut r.into_reader(), out).map_err(|e| e.to_string())
}

/// Экспорт Google-документа (до ~10 МБ, [проверить]).
pub fn export(token: &str, id: &str, mime: &str, out: &mut impl Write) -> Result<u64, String> {
    let r = get(token, &format!("{API}/files/{id}/export"), &[("mimeType", mime)])?;
    io::copy(&mut r.into_reader(), out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time() {
        assert_eq!(parse_time("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_time("2000-03-01T00:00:00Z"), Some(951_868_800_000));
        assert_eq!(parse_time("2024-01-02T03:04:05.123Z"), Some(1_704_164_645_123));
        assert_eq!(parse_time("2024-01-02T03:04:05.5Z"), Some(1_704_164_645_500));
        assert_eq!(parse_time("2024-01-02T03:04:05+03:00"), None);
    }

    #[test]
    fn items_and_changes() {
        let f = serde_json::json!({"id":"a","name":"n.txt","mimeType":"text/plain","parents":["p"],
            "modifiedTime":"2024-01-02T03:04:05.123Z","md5Checksum":"abc","size":"12","version":"7"});
        let it = parse_item(&f).unwrap();
        assert_eq!((it.size, it.version, it.parent.as_deref()), (Some(12), Some(7), Some("p")));
        assert!(!it.trashed && !it.is_gdoc() && !it.is_folder());
        let g = serde_json::json!({"id":"g","name":"d","mimeType":"application/vnd.google-apps.document",
            "modifiedTime":"2024-01-02T03:04:05Z","trashed":true});
        assert!(parse_item(&g).unwrap().is_gdoc());
        assert!(parse_item(&serde_json::json!({"id":"x"})).is_err());
        let c = parse_changes(&serde_json::json!({"changes":[
            {"fileId":"a","removed":true},{"fileId":"b","removed":false,"file":f}],
            "newStartPageToken":"9"}))
        .unwrap();
        assert!(c.changes[0].removed && c.changes[0].item.is_none());
        assert_eq!(c.changes[1].item.as_ref().unwrap().id, "a");
        assert_eq!((c.next, c.new_start.as_deref()), (None, Some("9")));
        assert!(export_mime("application/vnd.google-apps.form", "office").is_none());
        assert!(export_mime("application/vnd.google-apps.spreadsheet", "opendocument")
            .unwrap()
            .ends_with("spreadsheet"));
    }

    #[test]
    fn agent_does_not_reuse_connections() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let mut conns = 0;
            for _ in 0..2 {
                let (mut c, _) = l.accept().unwrap();
                conns += 1;
                let mut buf = [0u8; 1024];
                let _ = c.read(&mut buf);
                c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
            }
            conns
        });
        for _ in 0..2 {
            assert_eq!(agent().get(&url).call().unwrap().into_string().unwrap(), "ok");
        }
        assert_eq!(h.join().unwrap(), 2, "a pooled connection could hang forever after a network drop");
    }
}
