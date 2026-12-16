//! Folder picker: parsing of `/api/fs` answers and request preparation (no network).

use serde_json::{json, Value};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing {
    pub path: String,
    pub home: String,
    pub writable: bool,
    pub parent: Option<String>,
    pub dirs: Vec<DirEntry>,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

pub fn parse_listing(v: &Value) -> Listing {
    let dirs = v["dirs"].as_array().map_or(vec![], |a| a.iter().map(|d| DirEntry { name: text(&d["name"]), path: text(&d["path"]) }).collect());
    Listing { path: text(&v["path"]), home: text(&v["home"]), writable: v["writable"].as_bool().unwrap_or(false), parent: v["parent"].as_str().map(String::from), dirs }
}

// Percent-encode all bytes except ASCII alphanumerics and `-_.~/`.
pub(crate) fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn fs_query(path: &str, hidden: bool) -> String {
    format!("/api/fs?path={}&hidden={}", pct(path), u8::from(hidden))
}

// The daemon trims the name too.
pub fn mkdir_body(parent: &str, name: &str) -> Value {
    json!({ "path": parent, "name": name.trim() })
}

// Same rules as the daemon: non-empty after trim, not `.`/`..`, no `/` or NUL.
pub fn valid_folder_name(name: &str) -> bool {
    let n = name.trim();
    !(n.is_empty() || n == "." || n == ".." || n.contains('/') || n.contains('\0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_two_dirs_and_parent() {
        let v = json!({"path": "/home/u", "home": "/home/u", "writable": true, "parent": "/home",
            "dirs": [{"name": "A", "path": "/home/u/A"}, {"name": "B", "path": "/home/u/B"}]});
        let l = parse_listing(&v);
        assert_eq!((l.path.as_str(), l.writable, l.parent.as_deref()), ("/home/u", true, Some("/home")));
        assert_eq!(l.dirs[1], DirEntry { name: "B".into(), path: "/home/u/B".into() });
    }

    #[test]
    fn root_has_null_parent_and_defaults() {
        assert_eq!(parse_listing(&json!({"path": "/", "parent": null})).parent, None);
        assert_eq!(parse_listing(&json!({})), Listing::default());
    }

    #[test]
    fn query_encodes_space_and_cyrillic_keeps_slash() {
        assert_eq!(fs_query("/a b", false), "/api/fs?path=/a%20b&hidden=0");
        assert_eq!(
            fs_query("/home/u/Мои документы", true),
            "/api/fs?path=/home/u/%D0%9C%D0%BE%D0%B8%20%D0%B4%D0%BE%D0%BA%D1%83%D0%BC%D0%B5%D0%BD%D1%82%D1%8B&hidden=1"
        );
    }

    #[test]
    fn mkdir_body_and_folder_names() {
        assert_eq!(mkdir_body("/h", " New "), json!({"path": "/h", "name": "New"}));
        assert!(valid_folder_name("ok"));
        for bad in [" ", "..", "a/b", ""] {
            assert!(!valid_folder_name(bad), "{bad:?} must be rejected");
        }
    }
}
