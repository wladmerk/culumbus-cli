//! Files of one Drive folder for the "Folders" page (`GET /api/tree?...&files=1`, see src/web/drive_tree.rs
//! `node_state`, and `api_file_select` / `api_files_select_all` in src/web/links.rs). Mirrors web/js/03-folders.js.

use super::apply::Request;
use super::fs::pct;
use super::tree::parse_node;
use serde_json::{json, Value};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileRow {
    pub name: String, pub path: String, pub size: i64, pub checked: bool, pub disabled: bool,
    /// Node state (none | synced | excluded ...) and whether the file itself is the exclusion root.
    pub state: String, pub exclusion_root: bool,
}

/// Keeps `folder == false` elements. checked = state "synced" (web: `cb.checked = n.state === 'synced'`: the
/// folder's link covers it, or it is picked). disabled = excluded by a rule above the file (web: `excluded &&
/// !exclusion_root`), or a Drive-root file while "Файлы из корня" is off (state none, no '/': the daemon answers 400).
pub fn parse_files(v: &Value) -> Vec<FileRow> {
    let Some(a) = v["children"].as_array() else { return vec![] };
    a.iter().map(parse_node).filter(|n| !n.folder).map(|n| {
        let disabled = (n.state == "excluded" && !n.exclusion_root) || (n.state == "none" && !n.path.contains('/'));
        FileRow { checked: n.state == "synced", disabled, name: n.name, path: n.path, size: n.size,
            state: n.state, exclusion_root: n.exclusion_root }
    }).collect()
}

pub fn files_query(path: &str, account: i64) -> String {
    format!("/api/tree?path={}&files=1&account={account}", pct(path))
}

fn req(path: &str, body: Value, label: &str) -> Request {
    Request { path: path.into(), body, label: label.into() }
}

/// `POST /api/files/select` for one file.
pub fn select_request(account: i64, path: &str, on: bool) -> Request {
    req("/api/files/select", json!({ "drive_path": path, "on": on, "account": account }), "file-select")
}

/// `POST /api/files/select-all`: all files of a folder on, or every pick of it off.
pub fn select_all_request(account: i64, folder: &str, on: bool) -> Request {
    req("/api/files/select-all", json!({ "folder": folder, "on": on, "account": account }), "file-select-all")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer() -> Value {
        json!({"ok": true, "path": "Docs", "children": [
            {"state": "none", "name": "Sub", "path": "Docs/Sub", "folder": true, "size": 5, "files": 1, "has_children": false, "has_files": true},
            {"state": "synced", "link": "Docs", "local": "/r/Docs/a.txt", "pick": true, "name": "a.txt", "path": "Docs/a.txt", "folder": false, "size": 10},
            {"state": "none", "name": "b.txt", "path": "Docs/b.txt", "folder": false, "size": 20},
            {"state": "excluded", "link": "Docs", "exclusion_root": true, "name": "c.txt", "path": "Docs/c.txt", "folder": false, "size": 30},
            {"state": "excluded", "link": "Docs", "exclusion_root": false, "name": "d.txt", "path": "Docs/X/d.txt", "folder": false, "size": 40}
        ]})
    }

    #[test]
    fn folders_are_dropped() {
        let f = parse_files(&answer());
        assert_eq!(f.len(), 4);
        assert!(f.iter().all(|r| r.path != "Docs/Sub"));
    }
    #[test]
    fn picked_and_unpicked() {
        let f = parse_files(&answer());
        assert_eq!(f[0], FileRow { name: "a.txt".into(), path: "Docs/a.txt".into(), size: 10, checked: true, disabled: false,
            state: "synced".into(), exclusion_root: false });
        assert!(!f[1].checked && !f[1].disabled);
    }
    #[test]
    fn excluded_files() {
        let f = parse_files(&answer());
        assert!(!f[2].checked && !f[2].disabled); // own exclusion: can be turned back on
        assert!(!f[3].checked && f[3].disabled); // excluded by a folder above
    }
    #[test]
    fn root_files() {
        let off = json!({"children": [{"state": "none", "name": "r.txt", "path": "r.txt", "folder": false, "size": 1}]});
        assert!(parse_files(&off)[0].disabled);
        let on = json!({"children": [{"state": "synced", "link": "", "name": "r.txt", "path": "r.txt", "folder": false, "size": 1}]});
        let r = &parse_files(&on)[0];
        assert!(r.checked && !r.disabled);
    }
    #[test]
    fn empty_answers() {
        assert!(parse_files(&json!({})).is_empty());
        assert!(parse_files(&json!({"children": []})).is_empty());
    }
    #[test]
    fn queries_and_bodies() {
        assert_eq!(files_query("My Docs/é", 2), "/api/tree?path=My%20Docs/%C3%A9&files=1&account=2");
        let r = select_request(1, "D/a.txt", true);
        assert_eq!((r.path.as_str(), r.label.as_str()), ("/api/files/select", "file-select"));
        assert_eq!(r.body, json!({"drive_path": "D/a.txt", "on": true, "account": 1}));
        let r = select_all_request(1, "D", false);
        assert_eq!((r.path.as_str(), r.label.as_str()), ("/api/files/select-all", "file-select-all"));
        assert_eq!(r.body, json!({"folder": "D", "on": false, "account": 1}));
    }
}
