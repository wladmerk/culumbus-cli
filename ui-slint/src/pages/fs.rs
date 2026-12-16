//! Local folder picker state and pure helpers (no Slint, no network).

use crate::model::fs::Listing;

#[derive(Default)]
pub struct PickerState {
    pub listing: Listing,
    /// Drive path of the folder we are choosing a local folder for.
    pub target: String,
    pub busy: bool,
    pub error: String,
    pub open: bool,
    /// Bumped on every request and on close; answers with another value are stale.
    pub seq: u64,
}

impl PickerState {
    /// Starts a new request; returns its sequence number.
    pub fn begin(&mut self) -> u64 {
        self.seq += 1;
        self.busy = true;
        self.seq
    }

    pub fn close(&mut self) {
        self.open = false;
        self.busy = false;
        self.seq += 1;
    }
}

/// (name, path) of the sub-folders, in the daemon's order.
pub fn dir_rows(l: &Listing) -> Vec<(String, String)> {
    l.dirs.iter().map(|d| (d.name.clone(), d.path.clone())).collect()
}

pub fn can_up(l: &Listing) -> bool {
    l.parent.as_deref().map_or(false, |p| !p.is_empty() && p != l.path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fs::DirEntry;

    fn listing(path: &str, parent: Option<&str>) -> Listing {
        Listing { path: path.into(), parent: parent.map(String::from), dirs: vec![DirEntry { name: "A".into(), path: format!("{path}/A") }], ..Listing::default() }
    }

    #[test]
    fn rows_follow_dirs() {
        assert_eq!(dir_rows(&listing("/h", Some("/"))), vec![("A".to_string(), "/h/A".to_string())]);
        assert!(dir_rows(&Listing::default()).is_empty());
    }

    #[test]
    fn up_needs_a_real_parent() {
        assert!(can_up(&listing("/h", Some("/"))));
        assert!(!can_up(&listing("/", None)));
        assert!(!can_up(&listing("/", Some("/"))));
        assert!(!can_up(&listing("/h", Some(""))));
    }

    #[test]
    fn stale_answers_are_detected_by_seq() {
        let mut s = PickerState { open: true, ..Default::default() };
        let a = s.begin();
        let b = s.begin();
        assert_ne!(a, s.seq);
        assert_eq!(b, s.seq);
        s.close();
        assert!(!s.busy && !s.open && b != s.seq);
    }
}
