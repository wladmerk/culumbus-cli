//! Облако как интерфейс: всё, что движку нужно от хранилища. Один объект на аккаунт, токен доступа внутри.
//! Сейчас единственная реализация это Google Drive (`Google`, тонкая обёртка над `drive` и `push`);
//! Dropbox и OneDrive подключаются тем же интерфейсом (`docs/PROVIDERS.md`).
use crate::{
    config,
    drive::{self, Changes, Item},
    hash::HashKind,
    push, tree,
};
use std::{io::Write, path::Path};

pub trait Provider {
    /// "google" | "dropbox" | "onedrive"
    fn kind(&self) -> &'static str;
    /// Каким алгоритмом облако считает хеш содержимого (`Item.hash`).
    fn hash_kind(&self) -> HashKind;
    /// (почта, имя) владельца аккаунта.
    fn whoami(&self) -> Result<(String, String), String>;
    fn root_id(&self) -> Result<String, String>;
    /// Токен ленты изменений на текущий момент.
    fn start_token(&self) -> Result<String, String>;
    /// Страница полного листинга и токен следующей (None: конец).
    fn list_page(&self, page: Option<&str>) -> Result<(Vec<Item>, Option<String>), String>;
    fn changes_page(&self, token: &str) -> Result<Changes, String>;
    fn download(&self, id: &str, out: &mut dyn Write) -> Result<u64, String>;
    /// В какой формат выгружается нативный документ облака (None: не выгружается). Для Google это Docs, Sheets, Slides.
    fn export_mime(&self, item_mime: &str, mode: &str) -> Option<&'static str>;
    fn export(&self, id: &str, mime: &str, out: &mut dyn Write) -> Result<u64, String>;
    /// Время головной ревизии нативного документа (остальные провайдеры: None).
    fn head_revision_ms(&self, id: &str) -> Result<Option<i64>, String>;
    fn create_folder(&self, name: &str, parent: &str) -> Result<Item, String>;
    fn create_file(&self, name: &str, parent: &str, path: &Path) -> Result<Item, String>;
    fn update_content(&self, id: &str, path: &Path) -> Result<Item, String>;
    fn rename_move(&self, id: &str, name: &str, add_parent: Option<&str>, remove_parent: Option<&str>) -> Result<Item, String>;
    fn get_item(&self, id: &str) -> Result<Item, String>;
    /// В корзину облака (обратимо).
    fn trash(&self, id: &str) -> Result<(), String>;
}

/// Провайдер аккаунта `acc` (по полю `accounts.provider`).
pub fn open(conn: &rusqlite::Connection, acc: i64) -> Result<Box<dyn Provider>, String> {
    let kind: String = conn
        .query_row("SELECT provider FROM accounts WHERE id=?1", [acc], |r| r.get(0))
        .map_err(|e| format!("account {acc}: {e}"))?;
    match kind.as_str() {
        "google" => Ok(Box::new(Google::for_account(acc)?)),
        "dropbox" => Ok(Box::new(crate::dropbox::Dropbox::for_account(conn, acc)?)),
        other => Err(format!("the cloud `{other}` is not supported yet")),
    }
}

pub struct Google {
    access: String,
}

impl Google {
    pub fn new(access: String) -> Self {
        Google { access }
    }
    /// Провайдер по сохранённому входу аккаунта (обновляет access token).
    pub fn for_account(id: i64) -> Result<Self, String> {
        Ok(Self::new(config::access_token_for(id)?))
    }
}

impl Provider for Google {
    fn kind(&self) -> &'static str {
        "google"
    }
    fn hash_kind(&self) -> HashKind {
        HashKind::Md5
    }
    fn whoami(&self) -> Result<(String, String), String> {
        let r = drive::get(&self.access, "https://www.googleapis.com/drive/v3/about", &[("fields", "user(emailAddress,displayName)")])?;
        let j: serde_json::Value = r.into_json().map_err(|e| e.to_string())?;
        Ok((j["user"]["emailAddress"].as_str().unwrap_or("").to_string(), j["user"]["displayName"].as_str().unwrap_or("").to_string()))
    }
    fn root_id(&self) -> Result<String, String> {
        tree::root_id(&self.access)
    }
    fn start_token(&self) -> Result<String, String> {
        drive::start_token(&self.access)
    }
    fn list_page(&self, page: Option<&str>) -> Result<(Vec<Item>, Option<String>), String> {
        drive::list_page(&self.access, page)
    }
    fn changes_page(&self, token: &str) -> Result<Changes, String> {
        drive::changes_page(&self.access, token)
    }
    fn download(&self, id: &str, mut out: &mut dyn Write) -> Result<u64, String> {
        drive::download(&self.access, id, &mut out)
    }
    fn export_mime(&self, item_mime: &str, mode: &str) -> Option<&'static str> {
        drive::export_mime(item_mime, mode)
    }
    fn export(&self, id: &str, mime: &str, mut out: &mut dyn Write) -> Result<u64, String> {
        drive::export(&self.access, id, mime, &mut out)
    }
    fn head_revision_ms(&self, id: &str) -> Result<Option<i64>, String> {
        drive::head_revision_ms(&self.access, id)
    }
    fn create_folder(&self, name: &str, parent: &str) -> Result<Item, String> {
        push::create_folder(&self.access, name, parent)
    }
    fn create_file(&self, name: &str, parent: &str, path: &Path) -> Result<Item, String> {
        push::create_file(&self.access, name, parent, path)
    }
    fn update_content(&self, id: &str, path: &Path) -> Result<Item, String> {
        push::update_content(&self.access, id, path)
    }
    fn rename_move(&self, id: &str, name: &str, add_parent: Option<&str>, remove_parent: Option<&str>) -> Result<Item, String> {
        push::rename_move(&self.access, id, name, add_parent, remove_parent)
    }
    fn get_item(&self, id: &str) -> Result<Item, String> {
        push::get_item(&self.access, id)
    }
    fn trash(&self, id: &str) -> Result<(), String> {
        push::trash(&self.access, id)
    }
}
