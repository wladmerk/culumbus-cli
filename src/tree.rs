//! Локальные пути для облачных элементов. Чистая функция, без сети (кроме root_id).
//! ponytail: лимит имени 255 байт и регистронезависимые коллизии не обработаны.
use crate::drive::Item;
use std::collections::{HashMap, HashSet};

pub fn root_id(token: &str) -> Result<String, String> {
    let r = crate::drive::get(
        token,
        "https://www.googleapis.com/drive/v3/files/root",
        &[("fields", "id")],
    )?;
    let j: serde_json::Value = r.into_json().map_err(|e| e.to_string())?;
    j["id"].as_str().map(String::from).ok_or_else(|| "no root id".into())
}

pub fn safe_name(n: &str) -> String {
    let s: String = n.chars().map(|c| if c == '/' || c == '\0' { '_' } else { c }).collect();
    if s.is_empty() || s == "." || s == ".." {
        "_".into()
    } else {
        s
    }
}

fn ext(mime: &str, mode: &str) -> Option<&'static str> {
    Some(match (mime, mode) {
        ("application/vnd.google-apps.document", "office") => "docx",
        ("application/vnd.google-apps.spreadsheet", "office") => "xlsx",
        ("application/vnd.google-apps.presentation", "office") => "pptx",
        ("application/vnd.google-apps.document", "opendocument") => "odt",
        ("application/vnd.google-apps.spreadsheet", "opendocument") => "ods",
        ("application/vnd.google-apps.presentation", "opendocument") => "odp",
        _ => return None,
    })
}

pub fn local_name(it: &Item, mode: &str) -> String {
    let mut n = safe_name(&it.name);
    if let Some(e) = ext(&it.mime, mode) {
        if !n.to_lowercase().ends_with(&format!(".{e}")) {
            n.push('.');
            n.push_str(e);
        }
    }
    n
}

/// Имя в облаке по новому локальному имени: у Google-документа расширение режима отбрасывается.
/// None: у документа сменили расширение, переименованием его в другой формат не превратить.
pub fn cloud_name(it: &Item, local_name: &str, mode: &str) -> Option<String> {
    let Some(e) = ext(&it.mime, mode) else { return Some(local_name.to_string()) };
    let suf = format!(".{e}");
    if !local_name.to_lowercase().ends_with(&suf) || local_name.len() <= suf.len() {
        return None;
    }
    local_name.get(..local_name.len() - suf.len()).map(String::from)
}

fn dedup(n: &str, id: &str) -> String {
    let tag = format!(" ({})", &id[..id.len().min(6)]);
    match n.rfind('.') {
        Some(d) if d > 0 => format!("{}{}{}", &n[..d], tag, &n[d..]),
        _ => format!("{n}{tag}"),
    }
}

pub struct Tree<'a> {
    pub list: Vec<(&'a Item, String)>,
    /// Элементы, до которых не дойти от корня (общие со мной, чужие диски).
    pub orphans: usize,
    /// Элементы, получившие суффикс из-за одинакового имени в одной папке.
    pub renamed: usize,
}

pub fn build<'a>(items: &'a [Item], root: &str, mode: &str) -> Tree<'a> {
    let mut kids: HashMap<&str, Vec<&Item>> = HashMap::new();
    for i in items {
        if let Some(p) = &i.parent {
            kids.entry(p.as_str()).or_default().push(i);
        }
    }
    for v in kids.values_mut() {
        v.sort_by(|a, b| a.id.cmp(&b.id)); // детерминированно: первый по id сохраняет имя
    }
    let mut t = Tree { list: vec![], orphans: 0, renamed: 0 };
    let mut stack: Vec<(&str, String)> = vec![(root, String::new())];
    while let Some((p, prefix)) = stack.pop() {
        let mut used = HashSet::new();
        for &it in kids.get(p).map(|v| v.as_slice()).unwrap_or(&[]) {
            let mut n = local_name(it, mode);
            if !used.insert(n.clone()) {
                n = dedup(&n, &it.id);
                t.renamed += 1;
                used.insert(n.clone());
            }
            let path = if prefix.is_empty() { n } else { format!("{prefix}/{n}") };
            if it.is_folder() {
                stack.push((it.id.as_str(), path.clone()));
            }
            t.list.push((it, path));
        }
    }
    t.orphans = items.len() - t.list.len();
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(id: &str, name: &str, mime: &str, parent: &str) -> Item {
        Item {
            id: id.into(),
            name: name.into(),
            mime: mime.into(),
            parent: Some(parent.into()),
            modified_ms: 0,
            hash: None,
            size: None,
            version: None,
            trashed: false,
            head_rev_ms: None,
            path: None,
        }
    }

    #[test]
    fn paths() {
        let d = "application/vnd.google-apps.document";
        let items = vec![
            it("f1", "a/b", crate::drive::FOLDER, "R"),
            it("222222bbb", "x.txt", "text/plain", "f1"),
            it("111111aaa", "x.txt", "text/plain", "f1"),
            it("g1", "Doc", d, "R"),
            it("g2", "Doc2.docx", d, "R"),
            it("o1", "lost", "text/plain", "ZZ"),
        ];
        let t = build(&items, "R", "office");
        let p: HashMap<&str, &str> = t.list.iter().map(|(i, p)| (i.id.as_str(), p.as_str())).collect();
        assert_eq!(p["f1"], "a_b");
        assert_eq!(p["111111aaa"], "a_b/x.txt");
        assert_eq!(p["222222bbb"], "a_b/x (222222).txt");
        assert_eq!((p["g1"], p["g2"]), ("Doc.docx", "Doc2.docx"));
        assert_eq!((t.orphans, t.renamed), (1, 1));
        let o = build(&items, "R", "opendocument");
        assert!(o.list.iter().any(|(_, p)| p == "Doc.odt"));
        assert_eq!(safe_name(".."), "_");
        // имя в облаке при локальном переименовании
        assert_eq!(cloud_name(&items[3], "New.DOCX", "office").as_deref(), Some("New"));
        assert_eq!(cloud_name(&items[3], "New.txt", "office"), None);
        assert_eq!(cloud_name(&items[3], ".docx", "office"), None);
        assert_eq!(cloud_name(&items[1], "y.txt", "office").as_deref(), Some("y.txt"));
    }
}
