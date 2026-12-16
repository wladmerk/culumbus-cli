//! Parsing of the daemon's `GET /api/tree` answer (see src/web/drive_tree.rs).

use super::files::FileRow;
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
    /// The daemon has not finished the first Drive listing: an empty answer means "not loaded yet".
    pub loading: bool,
    /// Items received so far by the running listing, when the daemon knows it.
    pub listed: Option<i64>,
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
    Children { nodes, root: text(v, "root"), disk_free: v["disk_free"].as_i64(), root_files: parse_root_files(v), loading: flag(v, "loading"), listed: v["listed"].as_i64() }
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

/// `root_files_off` of the answer to a root change: the daemon switched "Файлы из корня" off. False when absent.
pub fn parse_root_files_off(v: &Value) -> bool {
    v.get("root_files_off").and_then(Value::as_bool).unwrap_or(false)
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
    fn root_files_off_flag_is_read_from_the_settings_answer() {
        assert!(parse_root_files_off(&json!({"ok": true, "root_files_off": true})));
        assert!(!parse_root_files_off(&json!({"ok": true, "root_files_off": false})));
        assert!(!parse_root_files_off(&json!({"ok": true})));
        assert!(!parse_root_files_off(&json!({"root_files_off": "yes"})));
        assert!(!parse_root_files_off(&Value::Null));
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
    /// Folder path -> its loaded files (kept apart from `nodes`, so they never reach the "Изменения" summary).
    pub files: HashMap<String, Vec<FileRow>>,
    /// Folder path -> shown file count; absent means `FILE_LIMIT`.
    pub file_limit: HashMap<String, usize>,
    /// Folder path -> user-facing text of a failed children load (the folder is open and shows a retry row).
    pub kids_err: HashMap<String, String>,
    /// Folder path -> user-facing text of a failed files load.
    pub files_err: HashMap<String, String>,
    /// Debug override of `FILE_LIMIT` (CULUMBUS_FILE_LIMIT, only with CULUMBUS_DEBUG=1).
    pub default_limit: Option<usize>,
}

pub const FILE_LIMIT: usize = 100;
pub const FILE_STEP: usize = 200;

/// One visible line of the folder tree. kind: 0 folder, 1 file, 2 files header, 3 "show more",
/// 4 loading line, 5 children load error, 6 empty folder, 7 files load error (kinds 4-7 carry their text in `name`,
/// 5 and 7 have a retry button; path = the folder).
/// Folder rows use `has_children`/`open`/`state`; file rows `checked`/`disabled`/`size`/`chip`;
/// header rows `files_total`/`files_picked`/`show_actions` (path = folder); "show more" rows `more` (path = folder).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub kind: i32,
    pub path: String,
    pub name: String,
    pub depth: i32,
    pub has_children: bool,
    pub open: bool,
    pub state: String,
    pub checked: bool,
    pub disabled: bool,
    pub size: i64,
    /// File chip text ("" for none) and kind (3 idle).
    pub chip: String,
    pub files_total: i64,
    pub files_picked: i64,
    pub show_actions: bool,
    pub more: i64,
}

impl TreeState {
    /// Stores all nodes of one answer and the child folders of `parent`.
    pub fn apply_children(&mut self, parent: &str, c: &Children) {
        self.kids_err.remove(parent);
        for n in &c.nodes {
            self.nodes.insert(n.path.clone(), n.clone());
        }
        let folders = c.nodes.iter().filter(|n| n.folder).map(|n| n.path.clone()).collect();
        self.kids.insert(parent.to_string(), folders);
    }

    /// Stores the files of folder `parent` (replaces earlier ones).
    pub fn apply_files(&mut self, parent: &str, files: Vec<FileRow>) {
        self.files_err.remove(parent);
        self.files.insert(parent.to_string(), files);
    }

    /// True when `path` is open, has files and they are not loaded yet.
    pub fn needs_files(&self, path: &str) -> bool {
        self.open.contains(path) && self.nodes.get(path).is_some_and(|n| n.has_files) && !self.files.contains_key(path)
    }

    /// "Показать ещё": raises the shown file count of `path` by `FILE_STEP`.
    pub fn show_more_files(&mut self, path: &str) {
        let lim = self.limit(path);
        self.file_limit.insert(path.to_string(), lim + FILE_STEP);
    }

    /// Shown file count of `path`.
    fn limit(&self, path: &str) -> usize {
        self.file_limit.get(path).copied().unwrap_or(self.default_limit.unwrap_or(FILE_LIMIT))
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
                path: path.clone(), name: n.name, depth, has_children: n.has_children || n.has_files,
                open, state: n.state, ..Row::default()
            });
            if open {
                self.push_open(path, depth + 1, out);
            }
        }
    }

    fn note(kind: i32, path: &str, depth: i32, text: &str, out: &mut Vec<Row>) {
        out.push(Row { kind, path: path.into(), name: text.into(), depth, ..Row::default() });
    }

    /// Content of an open folder: sub-folders, files and the state lines (loading, errors, empty).
    fn push_open(&self, path: &str, depth: i32, out: &mut Vec<Row>) {
        if !self.kids.contains_key(path) {
            match self.kids_err.get(path) {
                Some(e) => Self::note(5, path, depth, e, out),
                None => Self::note(4, path, depth, "Загрузка…", out),
            }
            return;
        }
        self.push_rows(path, depth, out);
        self.push_files(path, depth, out);
        let has_files = self.nodes.get(path).is_some_and(|n| n.has_files);
        match (self.files.get(path), self.files_err.get(path)) {
            (_, Some(e)) => Self::note(7, path, depth, e, out),
            (None, None) if has_files => Self::note(4, path, depth, "Загрузка…", out),
            (files, None) => {
                let no_files = files.map_or(!has_files, |f| f.is_empty());
                if no_files && self.kids[path].is_empty() { Self::note(6, path, depth, "Папка пуста", out); }
            }
        }
    }

    /// Header, file rows and "show more" of one open folder (port of `fileRows`).
    fn push_files(&self, path: &str, depth: i32, out: &mut Vec<Row>) {
        let Some(all) = self.files.get(path).filter(|f| !f.is_empty()) else { return };
        let n = self.nodes.get(path).cloned().unwrap_or_default();
        // A folder connected as a whole: files are excluded one by one, "select all" makes no sense.
        let whole = n.state == "synced" || n.state == "excluded" || (n.state == "partial" && !n.contains_links);
        if !whole {
            let picked = all.iter().filter(|f| f.checked).count() as i64;
            out.push(Row { kind: 2, path: path.into(), depth, files_total: all.len() as i64, files_picked: picked,
                show_actions: true, ..Row::default() });
        }
        let lim = self.limit(path);
        for f in all.iter().take(lim) {
            let chip = match (f.state.as_str(), f.exclusion_root) {
                ("excluded", true) => "Исключён",
                ("excluded", false) => "Исключён выше",
                ("none", _) => "не синхронизируется",
                _ => "",
            };
            out.push(Row { kind: 1, path: f.path.clone(), name: f.name.clone(), depth, checked: f.checked,
                disabled: f.disabled, size: f.size, chip: chip.into(), ..Row::default() });
        }
        if all.len() > lim {
            out.push(Row { kind: 3, path: path.into(), depth, more: (all.len() - lim) as i64, ..Row::default() });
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
            open: false, state: "synced".into(), ..Row::default() });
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

#[cfg(test)]
mod file_tests {
    use super::*;
    use serde_json::json;

    fn fr(name: &str, checked: bool) -> FileRow {
        FileRow { name: name.into(), path: format!("A/{name}"), size: 5, checked, state: if checked { "synced" } else { "none" }.into(), ..FileRow::default() }
    }
    fn tree(state: &str, contains_links: bool, files: Vec<FileRow>) -> TreeState {
        let mut t = TreeState::default();
        t.apply_children("", &parse_children(&json!({"children": [{"name": "A", "path": "A", "folder": true,
            "has_files": true, "has_children": true, "state": state, "contains_links": contains_links}]})));
        t.apply_children("A", &parse_children(&json!({"children": [{"name": "S", "path": "A/S", "folder": true}]})));
        t.open.insert("A".into());
        t.apply_files("A", files);
        t
    }
    fn kinds(t: &TreeState) -> Vec<i32> { t.flatten().iter().map(|r| r.kind).collect() }

    #[test]
    fn subfolders_then_header_then_files() {
        let t = tree("none", false, vec![fr("a", true), fr("b", false)]);
        assert_eq!(kinds(&t), vec![0, 0, 2, 1, 1]);
        let rows = t.flatten();
        assert_eq!((rows[2].files_total, rows[2].files_picked, rows[2].show_actions, rows[2].depth), (2, 1, true, 1));
        assert_eq!((rows[3].path.as_str(), rows[3].checked, rows[3].chip.as_str()), ("A/a", true, ""));
        assert_eq!(rows[4].chip, "не синхронизируется");
    }
    #[test]
    fn limit_and_show_more() {
        let files = (0..150).map(|i| fr(&format!("f{i}"), false)).collect();
        let mut t = tree("none", false, files);
        let rows = t.flatten();
        assert_eq!(rows.iter().filter(|r| r.kind == 1).count(), 100);
        assert_eq!((rows.last().unwrap().kind, rows.last().unwrap().more), (3, 50));
        t.show_more_files("A");
        assert_eq!(t.flatten().iter().filter(|r| r.kind == 1).count(), 150);
        assert!(!kinds(&t).contains(&3));
    }
    #[test]
    fn whole_folder_hides_header() {
        for (st, cl) in [("synced", false), ("excluded", false), ("partial", false)] {
            assert_eq!(kinds(&tree(st, cl, vec![fr("a", true)])), vec![0, 0, 1], "{st}");
        }
        assert_eq!(kinds(&tree("partial", true, vec![fr("a", true)])), vec![0, 0, 2, 1]);
    }
    #[test]
    fn picked_counter() {
        let t = tree("none", false, vec![fr("a", true), fr("b", true), fr("c", false)]);
        let h = &t.flatten()[2];
        assert_eq!((h.files_total, h.files_picked), (3, 2));
    }
    #[test]
    fn closed_folder_shows_no_files() {
        let mut t = tree("none", false, vec![fr("a", true)]);
        t.open.clear();
        assert_eq!(kinds(&t), vec![0]);
    }
    #[test]
    fn needs_files_lazy() {
        let mut t = tree("none", false, vec![]);
        t.files.clear();
        assert!(t.needs_files("A"));
        t.apply_files("A", vec![]);
        assert!(!t.needs_files("A"));
        assert!(!t.needs_files("A/S")); // not open, no has_files
        assert_eq!(kinds(&t), vec![0, 0]); // loaded but empty: no header
    }
    #[test]
    fn files_stay_out_of_nodes() {
        let t = tree("none", false, vec![fr("a", true)]);
        assert!(!t.nodes.contains_key("A/a"));
    }
}
