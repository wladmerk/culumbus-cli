//! Turns classified pending changes into daemon requests and a side-panel summary
//! (port of `applyChanges` and `foldersSide` in web/js/03-folders.js).

use super::pending::{Mode, Ops, Pending};
use super::tree::TreeState;
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct Request { pub path: String, pub body: Value, pub label: String }

/// Requests in daemon order: remove, exclude, add, include.
pub fn plan_requests(ops: &Ops, pending: &Pending, account: i64) -> Result<Vec<Request>, String> {
    let simple = |api: &str, p: &String| Request {
        path: api.into(), body: json!({ "drive_path": p, "account": account }), label: p.clone(),
    };
    let mut out: Vec<Request> = ops.remove.iter().map(|p| simple("/api/links/remove", p)).collect();
    out.extend(ops.exclude.iter().map(|p| simple("/api/exclude", p)));
    for p in &ops.add {
        let mut body = json!({ "drive_path": p, "account": account });
        if let Some(c) = pending.changes.get(p) {
            let local = c.local.trim();
            if c.mode == Mode::Custom && !local.is_empty() {
                if !local.starts_with('/') {
                    return Err(format!("{p}: local folder must be an absolute path"));
                }
                body["local_dir"] = json!(local);
            }
        }
        out.push(Request { path: "/api/links".into(), body, label: p.clone() });
    }
    out.extend(ops.include.iter().map(|p| simple("/api/include", p)));
    Ok(out)
}

/// kind: 0 add, 1 remove, 2 exclude, 3 include.
#[derive(Clone, Debug, PartialEq)]
pub struct SummaryLine { pub kind: i32, pub text: String, pub path: String, pub local: String, pub local_short: String, pub can_pick: bool }

/// One line per action; wording as in the web panel (the path is shown, as there).
pub fn summary(ops: &Ops, tree: &TreeState, pending: &Pending) -> Vec<SummaryLine> {
    let name = |p: &String| tree.nodes.get(p).map_or(p.clone(), |n| n.path.clone());
    let mut out = Vec::new();
    let local = |p: &String| pending.changes.get(p).filter(|c| c.mode == Mode::Custom).map(|c| c.local.clone()).unwrap_or_default();
    for (kind, label, list) in [(0, "Добавить", &ops.add), (1, "Убрать", &ops.remove),
                                (2, "Исключить", &ops.exclude), (3, "Включить", &ops.include)] {
        out.extend(list.iter().map(|p| SummaryLine {
            kind, text: format!("{label} «{}»", name(p)), path: p.clone(),
            local: if kind == 0 { local(p) } else { String::new() },
            local_short: if kind == 0 { shorten_left(&local(p), LOCAL_MAX_CHARS) } else { String::new() },
            can_pick: kind == 0,
        }));
    }
    out
}

/// Longest local path (in characters) shown in a "Changes" line before it is cut on the left.
pub const LOCAL_MAX_CHARS: usize = 34;

/// Cuts `s` on the left to at most `max` characters with a leading "…", so the last components stay visible.
/// Starts at a component boundary ("…/Docs/Work") when the tail has one.
pub fn shorten_left(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max || max < 2 { return s.to_string(); }
    let tail: String = chars[chars.len() - (max - 1)..].iter().collect();
    let tail = match tail.find('/') { Some(i) if i > 0 => tail[i..].to_string(), _ => tail };
    format!("…{tail}")
}

pub fn total(ops: &Ops) -> usize {
    ops.remove.len() + ops.exclude.len() + ops.add.len() + ops.include.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::pending::Change;
    use super::super::tree::Node;

    fn s(x: &str) -> String { x.to_string() }
    fn ops_add(p: &str) -> Ops { Ops { add: vec![s(p)], ..Ops::default() } }
    fn pend(p: &str, mode: Mode, local: &str) -> Pending {
        let mut pe = Pending::default();
        pe.changes.insert(s(p), Change { want: true, mode, local: s(local) });
        pe
    }

    #[test]
    fn add_without_custom_has_no_local_dir() {
        let r = plan_requests(&ops_add("A"), &pend("A", Mode::Root, "/ignored"), 3).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].path, "/api/links");
        assert_eq!(r[0].body, json!({ "drive_path": "A", "account": 3 }));
    }

    #[test]
    fn add_custom_absolute_sets_local_dir() {
        let r = plan_requests(&ops_add("A"), &pend("A", Mode::Custom, " /home/u/X "), 1).unwrap();
        assert_eq!(r[0].body["local_dir"], "/home/u/X");
    }

    #[test]
    fn add_custom_relative_is_error() {
        let e = plan_requests(&ops_add("A"), &pend("A", Mode::Custom, "rel/x"), 1).unwrap_err();
        assert_eq!(e, "A: local folder must be an absolute path");
    }

    #[test]
    fn order_is_remove_exclude_add_include() {
        let ops = Ops { remove: vec![s("R")], exclude: vec![s("E")], add: vec![s("A")], include: vec![s("I")] };
        let r = plan_requests(&ops, &Pending::default(), 1).unwrap();
        let paths: Vec<_> = r.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(paths, ["/api/links/remove", "/api/exclude", "/api/links", "/api/include"]);
        assert_eq!(r[1].label, "E");
    }

    #[test]
    fn empty_ops() {
        assert!(plan_requests(&Ops::default(), &Pending::default(), 1).unwrap().is_empty());
        assert_eq!(total(&Ops::default()), 0);
    }

    #[test]
    fn summary_one_line_per_action() {
        let mut tree = TreeState::default();
        tree.nodes.insert(s("A"), Node { path: s("A"), name: s("A"), ..Node::default() });
        let ops = Ops { remove: vec![s("R")], exclude: vec![s("E")], add: vec![s("A")], include: vec![s("I")] };
        let l = summary(&ops, &tree, &Pending::default());
        assert_eq!(total(&ops), 4);
        assert_eq!(l.iter().map(|x| x.kind).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!(l[0].text, "Добавить «A»");
        assert_eq!(l[1].text, "Убрать «R»");
    }

    #[test]
    fn summary_local_only_for_custom_add() {
        let tree = TreeState::default();
        let ops = ops_add("A");
        let l = summary(&ops, &tree, &pend("A", Mode::Custom, "/home/u/X"));
        assert_eq!((l[0].path.as_str(), l[0].local.as_str(), l[0].can_pick), ("A", "/home/u/X", true));
        assert_eq!(summary(&ops, &tree, &pend("A", Mode::Root, "/ignored"))[0].local, "");
    }
}

/// True when every added folder can be linked (port of `addsReady`): Root mode needs a
/// Drive root, Custom mode an absolute local path.
pub fn adds_ready(ops: &Ops, pending: &Pending, root: &str) -> bool {
    ops.add.iter().all(|p| match pending.changes.get(p) {
        Some(c) if c.mode == Mode::Custom => c.local.trim().starts_with('/'),
        _ => !root.is_empty(),
    })
}

/// Bytes to download (the web "Будет скачано"): sizes of added and included nodes;
/// a node missing from the tree counts as 0.
pub fn download_bytes(ops: &Ops, tree: &TreeState) -> i64 {
    ops.add.iter().chain(ops.include.iter())
        .map(|p| tree.nodes.get(p).map_or(0, |n| n.size))
        .fold(0i64, |a, b| a.saturating_add(b))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SpaceWarning { None, Big, NotEnough }

/// Disk warning for the planned download (port of the web panel): not enough free space
/// when it is known, otherwise a big first load of 1 GiB or more.
pub fn space_warning(total: i64, disk_free: Option<i64>) -> SpaceWarning {
    match disk_free {
        Some(free) if total > free => SpaceWarning::NotEnough,
        _ if total >= 1 << 30 => SpaceWarning::Big,
        _ => SpaceWarning::None,
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;
    use super::super::pending::Change;
    use super::super::tree::Node;

    fn s(x: &str) -> String { x.to_string() }
    fn ops_add(p: &str) -> Ops { Ops { add: vec![s(p)], ..Ops::default() } }
    fn pend(p: &str, mode: Mode, local: &str) -> Pending {
        let mut pe = Pending::default();
        pe.changes.insert(s(p), Change { want: true, mode, local: s(local) });
        pe
    }
    fn node(path: &str, size: i64) -> Node { Node { path: s(path), size, ..Node::default() } }

    #[test]
    fn adds_ready_rules() {
        let (a, root) = (ops_add("A"), "/h/GoogleDrive");
        assert!(!adds_ready(&a, &pend("A", Mode::Root, ""), ""));
        assert!(adds_ready(&a, &pend("A", Mode::Root, ""), root));
        assert!(adds_ready(&a, &pend("A", Mode::Custom, "/x"), ""));
        assert!(!adds_ready(&a, &pend("A", Mode::Custom, "x"), ""));
        assert!(!adds_ready(&a, &pend("A", Mode::Custom, " "), ""));
        assert!(adds_ready(&Ops::default(), &Pending::default(), ""));
    }

    #[test]
    fn download_bytes_sums_and_defaults() {
        let mut tree = TreeState::default();
        tree.nodes.insert(s("A"), node("A", 10));
        tree.nodes.insert(s("B"), node("B", 5));
        let ops = Ops { add: vec![s("A"), s("B"), s("Z")], ..Ops::default() };
        assert_eq!(download_bytes(&ops, &tree), 15);
    }

    #[test]
    fn download_bytes_saturates() {
        let mut tree = TreeState::default();
        tree.nodes.insert(s("A"), node("A", i64::MAX));
        tree.nodes.insert(s("B"), node("B", i64::MAX));
        let ops = Ops { add: vec![s("A"), s("B")], ..Ops::default() };
        assert_eq!(download_bytes(&ops, &tree), i64::MAX);
    }

    #[test]
    fn space_warning_outcomes() {
        assert_eq!(space_warning(100, Some(50)), SpaceWarning::NotEnough);
        assert_eq!(space_warning(1 << 30, Some(1 << 40)), SpaceWarning::Big);
        assert_eq!(space_warning(10, Some(100)), SpaceWarning::None);
        assert_eq!(space_warning(1 << 30, None), SpaceWarning::Big);
    }

    #[test]
    fn shorten_left_keeps_the_end_of_the_path() {
        assert_eq!(shorten_left("/home/u/X", 34), "/home/u/X");
        let long = "/home/wlad/Documents/Очень длинная папка/Проекты/Последняя";
        let r = shorten_left(long, 34);
        assert!(r.starts_with("…/") && r.ends_with("Проекты/Последняя"), "{r}");
        assert!(r.chars().count() <= 34, "{r}");
        // one huge component without '/' is cut by characters
        let r = shorten_left(&format!("/{}", "ж".repeat(60)), 10);
        assert_eq!(r.chars().count(), 10);
        assert!(r.starts_with('…') && r.ends_with('ж'));
        assert_eq!(shorten_left("", 10), "");
    }

    #[test]
    fn summary_has_short_local_for_long_paths() {
        let long = "/home/u/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bbbbbbbb/last";
        let l = summary(&ops_add("A"), &TreeState::default(), &pend("A", Mode::Custom, long));
        assert!(l[0].local_short.ends_with("/last") && l[0].local_short.starts_with('…'));
        assert_eq!(l[0].local, long);
    }
}
