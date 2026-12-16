//! Parsing of the daemon's `GET /api/tree` answer (see src/web/drive_tree.rs).

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// One Drive row. Missing answer fields become "", 0 or false.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub name: String,
    pub path: String,
    pub folder: bool,
    pub size: i64,
    pub files: i64,
    pub has_children: bool,
    pub has_files: bool,
    /// none | synced | partial | excluded
    pub state: String,
    pub link: String,
    pub link_root: bool,
    pub contains_links: bool,
    pub exclusion_root: bool,
    pub excluded_count: i64,
    pub picked: i64,
    pub pick: bool,
    pub local: String,
}

/// The `children` list plus the folder-level fields of the answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Children {
    pub nodes: Vec<Node>,
    pub root: String,
    pub disk_free: Option<i64>,
    pub root_files: Option<RootFiles>,
}

fn text(v: &Value, k: &str) -> String { v[k].as_str().unwrap_or("").to_string() }
fn int(v: &Value, k: &str) -> i64 { v[k].as_i64().unwrap_or(0) }
fn flag(v: &Value, k: &str) -> bool { v[k].as_bool().unwrap_or(false) }

/// Reads one element of `children`.
pub fn parse_node(v: &Value) -> Node {
    Node {
        name: text(v, "name"), path: text(v, "path"), folder: flag(v, "folder"),
        size: int(v, "size"), files: int(v, "files"),
        has_children: flag(v, "has_children"), has_files: flag(v, "has_files"),
        state: text(v, "state"), link: text(v, "link"), link_root: flag(v, "link_root"),
        contains_links: flag(v, "contains_links"), exclusion_root: flag(v, "exclusion_root"),
        excluded_count: int(v, "excluded_count"), picked: int(v, "picked"),
        pick: flag(v, "pick"), local: text(v, "local"),
    }
}

/// Reads a whole answer. No `children` gives an empty list.
pub fn parse_children(v: &Value) -> Children {
    let nodes = v["children"].as_array().map(|a| a.iter().map(parse_node).collect()).unwrap_or_default();
    Children { nodes, root: text(v, "root"), disk_free: v["disk_free"].as_i64(), root_files: parse_root_files(v) }
}

/// Loose files of the Drive root (`root_files` in the root answer) and their sync link.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RootFiles {
    pub enabled: bool,
    pub local_dir: String,
    pub count: i64,
    pub size: i64,
}

/// Reads `root_files` from a whole `/api/tree` answer; None when the key is absent.
pub fn parse_root_files(v: &Value) -> Option<RootFiles> {
    let r = v.get("root_files")?;
    Some(RootFiles { enabled: flag(r, "enabled"), local_dir: text(r, "local_dir"), count: int(r, "count"), size: int(r, "size") })
}

/// Request that switches syncing of the loose root files on or off for `account`.
pub fn root_files_request(account: i64, enabled: bool) -> super::apply::Request {
    super::apply::Request {
        path: "/api/rootfiles".into(),
        body: json!({"account": account, "enabled": enabled}),
        label: "root-files".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn folder_with_all_fields() {
        let v = json!({"name": "Docs", "path": "Work/Docs", "folder": true, "size": 2048, "files": 3,
            "has_children": true, "has_files": true, "state": "partial", "link": "Work",
            "link_root": false, "local": "/h/Work/Docs", "exclusion_root": true,
            "excluded_count": 2, "contains_links": true, "picked": 4, "pick": true});
        let n = parse_node(&v);
        assert_eq!(n, Node { name: "Docs".into(), path: "Work/Docs".into(), folder: true, size: 2048,
            files: 3, has_children: true, has_files: true, state: "partial".into(), link: "Work".into(),
            link_root: false, contains_links: true, exclusion_root: true, excluded_count: 2,
            picked: 4, pick: true, local: "/h/Work/Docs".into() });
    }

    #[test]
    fn file_with_minimal_fields_uses_defaults() {
        let v = json!({"name": "a.txt", "path": "Work/a.txt", "folder": false, "size": 12});
        assert_eq!(parse_node(&v), Node { name: "a.txt".into(), path: "Work/a.txt".into(), size: 12, ..Node::default() });
    }

    #[test]
    fn answer_with_two_children_root_and_disk() {
        let v = json!({"ok": true, "path": "", "root": "/h/GoogleDrive", "disk_free": 5000,
            "children": [{"name": "A", "path": "A", "folder": true, "state": "synced"},
                         {"name": "b.txt", "path": "b.txt", "folder": false, "size": 7}]});
        let c = parse_children(&v);
        assert_eq!(c.nodes.len(), 2);
        assert_eq!((c.nodes[0].state.as_str(), c.nodes[1].size), ("synced", 7));
        assert_eq!((c.root.as_str(), c.disk_free), ("/h/GoogleDrive", Some(5000)));
    }

    #[test]
    fn answer_without_children_is_empty() {
        let c = parse_children(&json!({"ok": true, "path": "A", "disk_free": null}));
        assert!(c.nodes.is_empty());
        assert_eq!((c.root.as_str(), c.disk_free), ("", None));
    }

    #[test]
    fn root_files_block_is_read_from_the_whole_answer() {
        let v = json!({"ok": true, "path": "", "children": [], "root_files":
            {"enabled": true, "local_dir": "/h/x", "count": 3, "size": 40, "files": []}});
        assert_eq!(parse_root_files(&v), Some(RootFiles { enabled: true, local_dir: "/h/x".into(), count: 3, size: 40 }));
    }

    #[test]
    fn answer_without_root_files_gives_none() {
        assert_eq!(parse_root_files(&json!({"ok": true, "children": []})), None);
    }

    #[test]
    fn null_local_dir_becomes_empty() {
        let v = json!({"root_files": {"enabled": false, "local_dir": null, "count": 0, "size": 0}});
        assert_eq!(parse_root_files(&v).unwrap().local_dir, "");
    }

    #[test]
    fn root_files_request_body() {
        let r = root_files_request(2, true);
        assert_eq!((r.path.as_str(), r.label.as_str()), ("/api/rootfiles", "root-files"));
        assert_eq!(r.body, json!({"account": 2, "enabled": true}));
    }
}

/// Folder tree state kept outside Slint: child folders per parent, expanded folders.
#[derive(Default)]
pub struct TreeState {
    pub nodes: HashMap<String, Node>,
    /// Parent path ("" for the root) -> paths of its child folders, in answer order.
    pub kids: HashMap<String, Vec<String>>,
    pub open: HashSet<String>,
}

/// One visible line of the folder tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub path: String,
    pub name: String,
    pub depth: i32,
    pub has_children: bool,
    pub open: bool,
    pub state: String,
}

impl TreeState {
    /// Stores all nodes of one answer and the child folders of `parent`.
    pub fn apply_children(&mut self, parent: &str, c: &Children) {
        for n in &c.nodes {
            self.nodes.insert(n.path.clone(), n.clone());
        }
        let folders = c.nodes.iter().filter(|n| n.folder).map(|n| n.path.clone()).collect();
        self.kids.insert(parent.to_string(), folders);
    }

    /// Flips the expanded state of `path`; returns true when it is now open.
    pub fn toggle_open(&mut self, path: &str) -> bool {
        if self.open.remove(path) {
            false
        } else {
            self.open.insert(path.to_string());
            true
        }
    }

    /// True when the children of folder `path` have not been loaded yet.
    pub fn needs_load(&self, path: &str) -> bool {
        !self.kids.contains_key(path)
    }

    /// Visible folder rows in display order (depth-first from the root). Files are not included.
    pub fn flatten(&self) -> Vec<Row> {
        let mut out = Vec::new();
        self.push_rows("", 0, &mut out);
        out
    }

    fn push_rows(&self, parent: &str, depth: i32, out: &mut Vec<Row>) {
        let Some(list) = self.kids.get(parent) else { return };
        for path in list {
            let n = self.nodes.get(path).cloned().unwrap_or_default();
            let open = self.open.contains(path);
            out.push(Row {
                path: path.clone(), name: n.name, depth, has_children: n.has_children,
                open, state: n.state,
            });
            if open {
                self.push_rows(path, depth + 1, out);
            }
        }
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;
    use serde_json::json;

    fn answer(v: Value) -> Children {
        parse_children(&v)
    }

    #[test]
    fn root_lists_only_folders() {
        let mut t = TreeState::default();
        t.apply_children("", &answer(json!({"children": [
            {"name": "A", "path": "A", "folder": true},
            {"name": "B", "path": "B", "folder": true, "has_children": true, "state": "synced"},
            {"name": "f.txt", "path": "f.txt", "folder": false}]})));
        let rows = t.flatten();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.depth == 0));
        assert_eq!(rows[1], Row { path: "B".into(), name: "B".into(), depth: 0, has_children: true,
            open: false, state: "synced".into() });
        assert!(t.nodes.contains_key("f.txt"));
    }

    #[test]
    fn expanding_shows_children_and_closing_hides_them() {
        let mut t = TreeState::default();
        t.apply_children("", &answer(json!({"children": [{"name": "A", "path": "A", "folder": true}]})));
        assert!(t.toggle_open("A"));
        assert!(t.needs_load("A"));
        t.apply_children("A", &answer(json!({"children": [
            {"name": "x", "path": "A/x", "folder": true},
            {"name": "y", "path": "A/y", "folder": true}]})));
        let paths: Vec<(String, i32)> = t.flatten().into_iter().map(|r| (r.path, r.depth)).collect();
        assert_eq!(paths, vec![("A".to_string(), 0), ("A/x".to_string(), 1), ("A/y".to_string(), 1)]);
        assert!(!t.needs_load("A"));
        assert!(!t.toggle_open("A"));
        assert_eq!(t.flatten().len(), 1);
    }
}
