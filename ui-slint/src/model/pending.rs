//! Pending checkbox changes of the folder tree: a port of web/js/03-folders.js
//! (`inherited`, `origChecked`, `curChecked`, `isDisabled`, `toggle`, `classify`).

use super::tree::{Node, TreeState};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Mode { Root, Custom }

#[derive(Clone, Debug, PartialEq)]
pub struct Change { pub want: bool, pub mode: Mode, pub local: String }

/// Unsaved decisions, keyed by Drive path.
#[derive(Default)]
pub struct Pending { pub changes: HashMap<String, Change> }

/// Actions behind the pending changes (Drive paths). In JS the order is the Map insertion
/// order; HashMap has none, so every list is sorted by path here.
/// Group order (remove, exclude, add, include) is what matters to the daemon; order inside a
/// group is not; paths are sorted for determinism. For `add` take mode/local from
/// `changes[path]` (Custom needs `local.trim()` starting with '/').
#[derive(Default, Debug, PartialEq)]
pub struct Ops { pub remove: Vec<String>, pub exclude: Vec<String>, pub add: Vec<String>, pub include: Vec<String> }

/// Parent path ("" for top level), like `parentOf`.
pub fn parent_of(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

impl Pending {
    /// What an ancestor's decision implies for `path`: Some(true) the folder joins an added
    /// parent, Some(false) it leaves with a removed link, None no decision.
    pub fn inherited(&self, tree: &TreeState, path: &str) -> Option<bool> {
        let mut a = parent_of(path);
        while !a.is_empty() {
            if let (Some(p), Some(n)) = (self.changes.get(a), tree.nodes.get(a)) {
                if p.want && n.state == "none" { return Some(true); }
                if !p.want && n.link_root { return Some(false); }
            }
            a = parent_of(a);
        }
        None
    }

    pub fn orig_checked(n: &Node) -> bool {
        n.state == "synced" || (n.state == "partial" && !n.contains_links)
    }

    pub fn cur_checked(&self, tree: &TreeState, n: &Node) -> bool {
        if let Some(p) = self.changes.get(&n.path) { return p.want; }
        self.inherited(tree, &n.path).unwrap_or_else(|| Self::orig_checked(n))
    }

    pub fn is_disabled(&self, tree: &TreeState, n: &Node, busy: bool) -> bool {
        busy || self.inherited(tree, &n.path).is_some()
            || (n.state == "excluded" && !n.exclusion_root)
            || (n.state == "partial" && n.contains_links)
    }

    pub fn toggle(&mut self, tree: &TreeState, n: &Node) {
        let want = !self.cur_checked(tree, n);
        if want == Self::orig_checked(n) {
            self.changes.remove(&n.path);
        } else {
            self.changes.insert(n.path.clone(), Change { want, mode: Mode::Root, local: String::new() });
        }
    }

    /// Makes a wanted change use the local folder `local` (Custom); false if `path` has no want=true change.
    pub fn set_local(&mut self, path: &str, local: &str) -> bool {
        match self.changes.get_mut(path) {
            Some(c) if c.want => { c.mode = Mode::Custom; c.local = local.to_string(); true }
            _ => false,
        }
    }

    /// Back to the account root: Root mode with no local folder.
    pub fn clear_local(&mut self, path: &str) {
        if let Some(c) = self.changes.get_mut(path) { c.mode = Mode::Root; c.local.clear(); }
    }

    pub fn classify(&self, tree: &TreeState) -> Ops {
        let mut ops = Ops::default();
        for (path, p) in &self.changes {
            let Some(n) = tree.nodes.get(path) else { continue };
            // An ancestor's decision already covers this path; a separate op would overlap it.
            if self.inherited(tree, path).is_some() { continue; }
            let list = if p.want {
                if n.state == "none" { &mut ops.add }
                else if n.state == "excluded" && n.exclusion_root { &mut ops.include }
                else { continue }
            } else if n.link_root { &mut ops.remove }
            else if n.state == "synced" || n.state == "partial" { &mut ops.exclude }
            else { continue };
            list.push(path.clone());
        }
        for l in [&mut ops.remove, &mut ops.exclude, &mut ops.add, &mut ops.include] { l.sort(); }
        ops
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(path: &str, state: &str) -> Node {
        Node { name: path.rsplit('/').next().unwrap().into(), path: path.into(), folder: true, state: state.into(), ..Node::default() }
    }
    fn tree(nodes: Vec<Node>) -> TreeState {
        let mut t = TreeState::default();
        for n in nodes { t.nodes.insert(n.path.clone(), n); }
        t
    }
    fn want(w: bool) -> Change { Change { want: w, mode: Mode::Root, local: String::new() } }

    #[test]
    fn set_local_only_for_wanted_changes() {
        let mut p = Pending::default();
        assert!(!p.set_local("A", "/x"));
        p.changes.insert("A".into(), want(false));
        assert!(!p.set_local("A", "/x"));
        p.changes.insert("A".into(), want(true));
        assert!(p.set_local("A", "/x"));
        assert_eq!(p.changes["A"], Change { want: true, mode: Mode::Custom, local: "/x".into() });
    }

    #[test]
    fn toggle_adds_then_removes_change() {
        let t = tree(vec![node("A", "none")]);
        let n = t.nodes["A"].clone();
        let mut p = Pending::default();
        p.toggle(&t, &n);
        assert_eq!(p.changes.get("A"), Some(&want(true)));
        assert!(p.cur_checked(&t, &n));
        p.toggle(&t, &n);
        assert!(p.changes.is_empty());
    }

    #[test]
    fn checked_parent_gives_children_inherited_true_and_disabled() {
        let t = tree(vec![node("A", "none"), node("A/x", "none"), node("A/x/y", "none")]);
        let mut p = Pending::default();
        p.changes.insert("A".into(), want(true));
        assert_eq!(p.inherited(&t, "A/x"), Some(true));
        assert_eq!(p.inherited(&t, "A/x/y"), Some(true));
        assert_eq!(p.inherited(&t, "A"), None);
        assert!(p.is_disabled(&t, &t.nodes["A/x"], false));
        assert!(p.cur_checked(&t, &t.nodes["A/x"]));
    }

    #[test]
    fn unchecked_link_root_gives_children_inherited_false() {
        let mut a = node("A", "synced");
        a.link_root = true;
        let t = tree(vec![a, node("A/x", "synced")]);
        let mut p = Pending::default();
        p.changes.insert("A".into(), want(false));
        assert_eq!(p.inherited(&t, "A/x"), Some(false));
        assert!(!p.cur_checked(&t, &t.nodes["A/x"]));
        // Without a link root the parent's removal decision is not inherited.
        let t2 = tree(vec![node("A", "synced"), node("A/x", "synced")]);
        assert_eq!(p.inherited(&t2, "A/x"), None);
    }

    #[test]
    fn classify_all_four_kinds() {
        let mut root = node("R", "synced");
        root.link_root = true;
        let mut inc = node("S/gone", "excluded");
        inc.exclusion_root = true;
        let t = tree(vec![node("N", "none"), root, node("S", "partial"), node("S/sub", "synced"), inc]);
        let mut p = Pending::default();
        p.changes.insert("N".into(), want(true));
        p.changes.insert("R".into(), want(false));
        p.changes.insert("S/sub".into(), want(false));
        p.changes.insert("S/gone".into(), want(true));
        p.changes.insert("missing".into(), want(true)); // unknown node is skipped
        assert_eq!(p.classify(&t), Ops {
            remove: vec!["R".into()], exclude: vec!["S/sub".into()],
            add: vec!["N".into()], include: vec!["S/gone".into()],
        });
    }

    #[test]
    fn disabled_when_busy_or_excluded_above_or_partial_with_links() {
        let mut part = node("P", "partial");
        part.contains_links = true;
        let t = tree(vec![node("A", "none"), node("E", "excluded"), part]);
        let p = Pending::default();
        assert!(!p.is_disabled(&t, &t.nodes["A"], false));
        assert!(p.is_disabled(&t, &t.nodes["A"], true));
        assert!(p.is_disabled(&t, &t.nodes["E"], false));
        assert!(p.is_disabled(&t, &t.nodes["P"], false));
    }

    #[test]
    fn classify_skips_child_of_added_parent() {
        let t = tree(vec![node("A", "none"), node("A/x", "none")]);
        let mut p = Pending::default();
        p.changes.insert("A".into(), want(true));
        p.changes.insert("A/x".into(), want(true));
        let ops = p.classify(&t);
        assert_eq!(ops.add, vec!["A".to_string()]);
        assert!(ops.remove.is_empty() && ops.exclude.is_empty() && ops.include.is_empty());
    }

    #[test]
    fn classify_skips_exclude_under_removed_link() {
        let mut a = node("A", "synced");
        a.link_root = true;
        let t = tree(vec![a, node("A/x", "synced")]);
        let mut p = Pending::default();
        p.changes.insert("A/x".into(), want(false));
        p.changes.insert("A".into(), want(false));
        let ops = p.classify(&t);
        assert_eq!(ops.remove, vec!["A".to_string()]);
        assert!(ops.exclude.is_empty());
    }

    #[test]
    fn own_mark_of_child_wins_over_inherited() {
        let t = tree(vec![node("A", "none"), node("A/x", "synced")]);
        let mut p = Pending::default();
        p.changes.insert("A".into(), want(true));
        p.changes.insert("A/x".into(), want(false));
        let x = &t.nodes["A/x"];
        assert_eq!(p.inherited(&t, "A/x"), Some(true));
        assert!(!p.cur_checked(&t, x));
        assert!(p.is_disabled(&t, x, false));
    }

    #[test]
    fn toggle_of_child_under_added_parent_makes_no_change() {
        let t = tree(vec![node("A", "none"), node("A/y", "none")]);
        let mut p = Pending::default();
        p.changes.insert("A".into(), want(true));
        let y = t.nodes["A/y"].clone();
        assert!(p.is_disabled(&t, &y, false));
        p.toggle(&t, &y);
        assert!(!p.changes.contains_key("A/y"));
    }

    #[test]
    fn partial_without_links_is_checked_and_toggles_to_exclude() {
        let t = tree(vec![node("P", "partial")]);
        let n = t.nodes["P"].clone();
        assert!(Pending::orig_checked(&n));
        let mut p = Pending::default();
        p.toggle(&t, &n);
        assert_eq!(p.changes.get("P"), Some(&want(false)));
        assert_eq!(p.classify(&t).exclude, vec!["P".to_string()]);
    }

    #[test]
    fn parent_of_paths() {
        assert_eq!((parent_of("A"), parent_of("A/b"), parent_of("A/b/c")), ("", "A", "A/b"));
    }

    #[test]
    fn clear_local_returns_to_root() {
        let mut p = Pending::default();
        p.changes.insert("A".into(), Change { want: true, mode: Mode::Custom, local: "/x".into() });
        p.clear_local("A");
        assert_eq!(p.changes["A"], Change { want: true, mode: Mode::Root, local: String::new() });
    }
}
