//! Folder tree rows for the window: a port of `nodeChip` and the row drawing of web/js/03-folders.js.

use super::pending::{Change, Pending};
use super::tree::{Node, TreeState};

/// One line of the folder tree. chip_kind: 0 ok, 1 warn, 2 err, 3 idle (JS "info" blue maps to 3).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiRow {
    pub path: String, pub name: String, pub depth: i32,
    pub has_children: bool, pub open: bool, pub checked: bool, pub disabled: bool,
    pub chip: String, pub chip_kind: i32,
    /// 0 folder, 1 file, 2 files header, 3 "show more" (see `tree::Row`).
    pub kind: i32, pub size: i64, pub files_total: i64, pub files_picked: i64, pub show_actions: bool, pub more: i64,
}

/// Chip text and kind, a port of `nodeChip` (pending and state branches).
/// Inherited chips need the tree, so `build_rows` handles them first.
pub fn chip_for(n: &Node, change: Option<&Change>) -> (String, i32) {
    if let Some(c) = change {
        let text = if c.want && n.state == "none" { "Будет добавлена" }
            else if c.want { "Будет включена" }
            else if n.link_root { "Будет убрана" } else { "Будет исключена" };
        return (text.into(), 3);
    }
    match n.state.as_str() {
        "synced" => ("Синхронизировано".into(), 0),
        "partial" if n.contains_links && n.picked != 0 => (format!("Отмечено файлов: {}", n.picked), 1),
        "partial" if n.contains_links => ("Есть связи внутри".into(), 1),
        "partial" => (format!("Часть: исключено {}", n.excluded_count), 1),
        "excluded" if n.exclusion_root => ("Исключена".into(), 3),
        "excluded" => ("Исключена выше".into(), 3),
        _ => ("Не синхронизируется".into(), 3),
    }
}

/// Every visible folder row in `flatten()` order; rows without a node are skipped.
pub fn build_rows(tree: &TreeState, pending: &Pending, busy: bool) -> Vec<UiRow> {
    tree.flatten().into_iter().filter_map(|row| {
        if row.kind != 0 {
            return Some(UiRow { path: row.path, name: row.name, depth: row.depth, checked: row.checked,
                disabled: row.disabled || busy, chip_kind: 3, chip: row.chip, kind: row.kind, size: row.size,
                files_total: row.files_total, files_picked: row.files_picked, show_actions: row.show_actions && !busy,
                more: row.more, ..UiRow::default() });
        }
        let node = tree.nodes.get(&row.path)?;
        let change = pending.changes.get(&row.path);
        // Same order as JS: own pending change first, then what an ancestor implies.
        let (chip, chip_kind) = match (change, pending.inherited(tree, &row.path)) {
            (None, Some(true)) => ("Войдёт в добавляемую".into(), 3),
            (None, Some(false)) => ("Уйдёт вместе с папкой".into(), 3),
            _ => chip_for(node, change),
        };
        let (checked, disabled) = (pending.cur_checked(tree, node), pending.is_disabled(tree, node, busy));
        Some(UiRow { path: row.path, name: row.name, depth: row.depth, has_children: row.has_children,
            open: row.open, checked, disabled, chip, chip_kind, ..UiRow::default() })
    }).collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tree::Children;

    fn node(path: &str, state: &str) -> Node {
        Node { name: path.rsplit('/').next().unwrap().into(), path: path.into(), folder: true, state: state.into(), ..Node::default() }
    }
    fn tree_with(parent: &str, nodes: Vec<Node>) -> TreeState {
        let mut t = TreeState::default();
        t.apply_children(parent, &Children { nodes, ..Default::default() }); t
    }
    #[test]
    fn synced_checked_ok_and_unsynced_unchecked_idle() {
        let t = tree_with("", vec![node("A", "synced"), node("B", "none")]);
        let rows = build_rows(&t, &Pending::default(), false);
        assert_eq!((rows[0].checked, rows[0].disabled), (true, false));
        assert_eq!((rows[0].chip.as_str(), rows[0].chip_kind), ("Синхронизировано", 0));
        assert!(!rows[1].checked);
        assert_eq!((rows[1].chip.as_str(), rows[1].chip_kind), ("Не синхронизируется", 3));
    }

    #[test]
    fn toggled_folder_shows_will_be_added() {
        let t = tree_with("", vec![node("B", "none")]);
        let mut p = Pending::default();
        p.toggle(&t, &t.nodes["B"]);
        let rows = build_rows(&t, &p, false);
        assert!(rows[0].checked);
        assert_eq!(rows[0].chip, "Будет добавлена");
    }

    #[test]
    fn child_of_added_parent_is_disabled_and_inherited() {
        let mut t = tree_with("", vec![node("B", "none")]);
        t.apply_children("B", &Children { nodes: vec![node("B/x", "none")], ..Default::default() });
        t.toggle_open("B");
        let mut p = Pending::default();
        p.toggle(&t, &t.nodes["B"]);
        let rows = build_rows(&t, &p, false);
        assert_eq!(rows.len(), 2);
        assert!(rows[1].disabled && rows[1].checked);
        assert_eq!(rows[1].chip, "Войдёт в добавляемую");
    }

    #[test]
    fn busy_disables_every_row() {
        let t = tree_with("", vec![node("A", "synced"), node("B", "none")]);
        assert!(build_rows(&t, &Pending::default(), true).iter().all(|r| r.disabled));
    }

    #[test]
    fn order_and_depth_follow_flatten() {
        let mut t = tree_with("", vec![node("A", "synced"), node("B", "none")]);
        t.apply_children("A", &Children { nodes: vec![node("A/x", "none"), node("A/y", "partial")], ..Default::default() });
        t.toggle_open("A");
        let got: Vec<(String, i32)> = build_rows(&t, &Pending::default(), false).iter().map(|r| (r.path.clone(), r.depth)).collect();
        assert_eq!(got, t.flatten().into_iter().map(|r| (r.path, r.depth)).collect::<Vec<_>>());
        assert_eq!(got.len(), 4);
    }
}
