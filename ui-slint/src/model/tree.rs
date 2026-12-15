//! Parsing of the daemon's `GET /api/tree` answer (see src/web/drive_tree.rs).

use serde_json::Value;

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
    Children { nodes, root: text(v, "root"), disk_free: v["disk_free"].as_i64() }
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
}
