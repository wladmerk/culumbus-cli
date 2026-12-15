//! Folders page: loads one level of the Drive tree, retrying while the daemon's Drive list is still loading.
use crate::api::Api;
use crate::model::tree::{parse_children, Children};
use std::time::Duration;

/// The daemon answers 503 with a "...is loading..." text while it reads the Drive list.
/// Note: `Api::get` turns HTTP errors into "http status: 503" and drops the body, so in practice
/// this check only matches when the text reaches the error string; the retry then does not run.
pub fn is_loading_error(e: &str) -> bool {
    e.to_lowercase().contains("loading")
}

// Same unescaped set as `pct` in model/fs.rs (private there, so copied here).
fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn tree_query(account: i64, path: &str) -> String {
    format!("/api/tree?files=1&account={account}&path={}", pct(path))
}

/// Calls `get` with the tree query; a "loading" error is retried up to `retries` times, others fail at once.
pub fn fetch_children<G: Fn(&str) -> Result<serde_json::Value, String>>(get: G, account: i64, path: &str, retries: u32, wait: Duration) -> Result<Children, String> {
    let query = tree_query(account, path);
    let mut left = retries;
    loop {
        match get(&query) {
            Ok(v) => return Ok(parse_children(&v)),
            Err(e) if is_loading_error(&e) && left > 0 => {
                left -= 1;
                std::thread::sleep(wait);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Same retry rule as the web page: 20 tries, 1.5 s apart.
pub fn load_kids(api: &Api, account: i64, path: &str) -> Result<Children, String> {
    fetch_children(|q| api.get(q), account, path, 20, Duration::from_millis(1500))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    fn one_child() -> serde_json::Value { json!({"root": "/h/Dropbox", "children": [{"name": "A", "path": "A", "folder": true}]}) }

    #[test]
    fn success_parses_one_child() {
        let c = fetch_children(|_| Ok(one_child()), 1, "", 2, Duration::ZERO).unwrap();
        assert_eq!(c.nodes.len(), 1);
        assert_eq!(c.nodes[0].path, "A");
        assert_eq!(c.root, "/h/Dropbox");
    }

    #[test]
    fn two_loading_errors_then_success() {
        let n = Cell::new(0);
        let r = fetch_children(|_| { n.set(n.get() + 1); if n.get() <= 2 { Err("loading".into()) } else { Ok(one_child()) } }, 1, "", 5, Duration::ZERO);
        assert!(r.is_ok());
        assert_eq!(n.get(), 3);
    }

    #[test]
    fn loading_on_every_call_fails_after_retries() {
        let n = Cell::new(0);
        let r = fetch_children(|_| { n.set(n.get() + 1); Err("loading".into()) }, 1, "", 2, Duration::ZERO);
        assert!(r.is_err());
        assert_eq!(n.get(), 3);
    }

    #[test]
    fn other_error_is_not_retried() {
        let n = Cell::new(0);
        let r = fetch_children(|_| { n.set(n.get() + 1); Err("http status: 500".into()) }, 1, "", 5, Duration::ZERO);
        assert_eq!(r, Err("http status: 500".to_string()));
        assert_eq!(n.get(), 1);
    }

    #[test]
    fn query_encodes_space_and_cyrillic_keeps_slash() {
        assert_eq!(tree_query(2, "A B/ф"), "/api/tree?files=1&account=2&path=A%20B/%D1%84");
    }
}
