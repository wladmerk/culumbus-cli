//! Опыт: что делает загрузка docx в существующий Google-документ. Работает только с КОПИЕЙ.
//!   cargo run --example gdoc_probe -- run sync-test/GoogleFileDoc.docx ~/GDriveTest/GoogleFileDoc.docx 2>/dev/null
//!   cargo run --example gdoc_probe -- trash <id копии> 2>/dev/null
//! run: делает копию документа (имя culumbus-experiment-copy), заливает в неё локальный файл,
//!      печатает mimeType/version/modifiedTime до и после. Копию оставляет в Drive, чтобы вы посмотрели её в веб.
//! trash: отправляет копию в корзину Drive.
use culumbus::{auth, drive, push, tree};
use std::path::Path;

fn main() -> Result<(), String> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: gdoc_probe run <drive path> <local file> | trash <id>";
    let dir = format!("{}/.config/culumbus", std::env::var("HOME").map_err(|e| e.to_string())?);
    let rd = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).map_err(|e| e.to_string());
    let c = auth::load_client(&rd("client.json")?)?;
    let t: serde_json::Value = serde_json::from_str(&rd("token.json")?).map_err(|e| e.to_string())?;
    let access = auth::refresh(&c, t["refresh_token"].as_str().ok_or("no refresh_token")?)?;
    match a.first().map(|s| s.as_str()) {
        Some("trash") => {
            push::trash(&access, a.get(1).ok_or(usage)?)?;
            println!("trashed");
        }
        Some("run") => {
            let (path, local) = (a.get(1).ok_or(usage)?, a.get(2).ok_or(usage)?);
            let root = tree::root_id(&access)?;
            let (mut items, mut page) = (vec![], None::<String>);
            loop {
                let (v, next) = drive::list_page(&access, page.as_deref())?;
                items.extend(v);
                match next {
                    Some(n) => page = Some(n),
                    None => break,
                }
            }
            let tr = tree::build(&items, &root, "office");
            let src = tr.list.iter().find(|(_, p)| p == path).map(|(i, _)| *i).ok_or("drive path not found")?;
            if !src.is_gdoc() {
                return Err("not a google doc".into());
            }
            let copy = push::copy(&access, &src.id, "culumbus-experiment-copy")?;
            println!("copy id {} mime {} version {:?} modified_ms {}", copy.id, copy.mime, copy.version, copy.modified_ms);
            let after = push::update_content(&access, &copy.id, Path::new(local))?;
            let again = push::get_item(&access, &copy.id)?;
            println!("after upload: mime {} version {:?} modified_ms {} size {:?}", after.mime, after.version, after.modified_ms, after.size);
            println!("re-read:      mime {} version {:?} modified_ms {}", again.mime, again.version, again.modified_ms);
            println!("copy left in Drive; trash with: gdoc_probe trash {}", copy.id);
        }
        _ => return Err(usage.into()),
    }
    Ok(())
}
