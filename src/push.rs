//! Запись в Drive: папка, новый файл, замена содержимого, копия, корзина.
//! ponytail: один PUT на весь файл (resumable-сессия без докачки), без повторов; пустой файл не проверен.
use crate::drive::{agent, parse_item, Item, FIELDS, FOLDER};
use serde_json::{json, Value};
use std::{fs::File, path::Path, time::Duration};

const UP: &str = "https://www.googleapis.com/upload/drive/v3/files";
const API: &str = "https://www.googleapis.com/drive/v3/files";

fn err(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(c, r) => format!("{c}: {}", r.into_string().unwrap_or_default()),
        e => e.to_string(),
    }
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

pub fn meta_new(name: &str, parent: &str, folder: bool) -> Value {
    let mut m = json!({ "name": name, "parents": [parent] });
    if folder {
        m["mimeType"] = json!(FOLDER);
    }
    m
}

/// MIME содержимого по расширению. Для загрузки в Google-документ нужен точный тип: по нему Drive решает, конвертировать ли.
pub fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).as_deref() {
        Some("txt") => "text/plain",
        Some("pdf") => "application/pdf",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("odt") => "application/vnd.oasis.opendocument.text",
        Some("ods") => "application/vnd.oasis.opendocument.spreadsheet",
        Some("odp") => "application/vnd.oasis.opendocument.presentation",
        _ => "application/octet-stream",
    }
}

fn item(r: ureq::Response) -> Result<Item, String> {
    parse_item(&r.into_json::<Value>().map_err(|e| e.to_string())?)
}

pub fn create_folder(token: &str, name: &str, parent: &str) -> Result<Item, String> {
    item(
        agent()
            .post(API)
            .query("fields", FIELDS)
            .set("Authorization", &bearer(token))
            .send_json(meta_new(name, parent, true))
            .map_err(err)?,
    )
}

/// Google-документ после выгрузки: Drive поднимает version и сдвигает modifiedTime уже после ответа
/// (наблюдение: 42 -> 46, +530 мс). Ждём, пока два чтения подряд совпадут; в базу идёт последнее.
/// ponytail: 15 попыток по 2 с; если не устоялось, вернём последнее чтение (худший случай: лишнее скачивание).
pub fn settle(token: &str, first: Item) -> Result<Item, String> {
    let mut prev = first;
    for _ in 0..15 {
        std::thread::sleep(Duration::from_secs(2));
        let cur = get_item(token, &prev.id)?;
        if cur.version == prev.version && cur.modified_ms == prev.modified_ms {
            return Ok(cur);
        }
        prev = cur;
    }
    eprintln!("warning: {} did not settle", prev.id);
    Ok(prev)
}

fn upload(token: &str, method: &str, url: &str, meta: &Value, path: &Path) -> Result<Item, String> {
    let mime = mime_for(path);
    let r = agent()
        .request(method, url)
        .query("uploadType", "resumable")
        .query("fields", FIELDS)
        .set("Authorization", &bearer(token))
        .set("X-Upload-Content-Type", mime)
        .send_json(meta.clone())
        .map_err(err)?;
    let loc = r.header("Location").ok_or("no upload session url")?.to_string();
    let f = File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let it = item(
        agent()
            .put(&loc)
            .set("Content-Length", &len.to_string())
            .set("Content-Type", mime)
            .send(f)
            .map_err(err)?,
    )?;
    if it.mime.starts_with("application/vnd.google-apps.") {
        settle(token, it)
    } else {
        Ok(it)
    }
}

pub fn create_file(token: &str, name: &str, parent: &str, path: &Path) -> Result<Item, String> {
    upload(token, "POST", UP, &meta_new(name, parent, false), path)
}

pub fn update_content(token: &str, id: &str, path: &Path) -> Result<Item, String> {
    upload(token, "PATCH", &format!("{UP}/{id}"), &json!({}), path)
}

/// Переименование и/или перенос файла в облаке одним `files.update`. Содержимое не трогается.
pub fn rename_move(
    token: &str,
    id: &str,
    name: &str,
    add_parent: Option<&str>,
    remove_parent: Option<&str>,
) -> Result<Item, String> {
    let mut r = agent()
        .request("PATCH", &format!("{API}/{id}"))
        .query("fields", FIELDS)
        .set("Authorization", &bearer(token));
    if let Some(a) = add_parent {
        r = r.query("addParents", a);
    }
    if let Some(a) = remove_parent {
        r = r.query("removeParents", a);
    }
    item(r.send_json(json!({ "name": name })).map_err(err)?)
}

/// Копия файла в той же папке с новым именем (для опытов над Google-документами).
pub fn copy(token: &str, id: &str, name: &str) -> Result<Item, String> {
    item(
        agent()
            .post(&format!("{API}/{id}/copy"))
            .query("fields", FIELDS)
            .set("Authorization", &bearer(token))
            .send_json(json!({ "name": name }))
            .map_err(err)?,
    )
}

pub fn get_item(token: &str, id: &str) -> Result<Item, String> {
    item(
        agent()
            .get(&format!("{API}/{id}"))
            .query("fields", FIELDS)
            .set("Authorization", &bearer(token))
            .call()
            .map_err(err)?,
    )
}

/// В корзину Drive (обратимо), не удаление насовсем.
pub fn trash(token: &str, id: &str) -> Result<(), String> {
    agent()
        .request("PATCH", &format!("{API}/{id}"))
        .query("fields", "id")
        .set("Authorization", &bearer(token))
        .send_json(json!({ "trashed": true }))
        .map_err(err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata() {
        let f = meta_new("a b", "P", false);
        assert_eq!((f["name"].as_str(), f["parents"][0].as_str(), f.get("mimeType")), (Some("a b"), Some("P"), None));
        assert_eq!(meta_new("d", "P", true)["mimeType"], FOLDER);
        assert_eq!(mime_for(Path::new("x/Doc.DOCX")), "application/vnd.openxmlformats-officedocument.wordprocessingml.document");
        assert_eq!(mime_for(Path::new("a.txt")), "text/plain");
        assert_eq!(mime_for(Path::new("noext")), "application/octet-stream");
    }
}
