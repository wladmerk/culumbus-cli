//! Conflicts model: parses `GET /api/conflicts` and builds resolve and restore bodies.

use serde_json::{json, Value};

/// A conflict waiting for the user's choice (`pending` in the reply).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending {
    pub drive_path: String,
    pub kind: String,
    pub local_size: i64,
    pub cloud_size: i64,
}

/// A saved copy of the losing side (`copies` in the reply).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Copy {
    pub ts: String,
    pub side: String,
    pub path: String,
    pub size: i64,
    pub restorable: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Conflicts {
    pub pending: Vec<Pending>,
    pub copies: Vec<Copy>,
}

/// Parses the reply of `GET /api/conflicts`. Missing fields become defaults.
pub fn parse_conflicts(v: &Value) -> Conflicts {
    let text = |x: &Value, k: &str| x[k].as_str().unwrap_or("").to_string();
    let num = |x: &Value, k: &str| x[k].as_i64().unwrap_or(0);
    let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    let pending = list("pending")
        .iter()
        .map(|p| Pending { drive_path: text(p, "drive_path"), kind: text(p, "kind"), local_size: num(p, "local_size"), cloud_size: num(p, "cloud_size") })
        .collect();
    let copies = list("copies")
        .iter()
        .map(|c| {
            let size = num(c, "size");
            // `ts` is a number in the reply, kept as text here. 0 B copies are never restorable.
            let ts = c["ts"].as_i64().map(|n| n.to_string()).unwrap_or_default();
            Copy { ts, side: text(c, "side"), path: text(c, "path"), size, restorable: c["restorable"].as_bool().unwrap_or(false) && size > 0 }
        })
        .collect();
    Conflicts { pending, copies }
}

/// Body for `POST /api/conflicts/resolve`; `choice` is `cloud`, `local` or `both`.
pub fn resolve_body(drive_path: &str, choice: &str) -> Value {
    json!({ "drive_path": drive_path, "choice": choice })
}

/// Body for `POST /api/conflicts/restore`; `ts` goes back as a number. A `ts` that is not a number is an error.
pub fn restore_body(c: &Copy) -> Result<Value, String> {
    let ts = c.ts.parse::<i64>().map_err(|_| format!("Некорректная метка копии: {:?}", c.ts))?;
    Ok(json!({ "ts": ts, "side": c.side, "path": c.path }))
}

/// Stable identity of a saved copy (survives list refreshes, unlike an index).
pub fn copy_key(c: &Copy) -> String {
    format!("{}|{}|{}", c.ts, c.side, c.path)
}

/// Finds a copy by its key in the current data.
pub fn find_copy<'a>(copies: &'a [Copy], key: &str) -> Option<&'a Copy> {
    copies.iter().find(|c| copy_key(c) == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_one_pending_and_two_copies() {
        let v = json!({
            "pending": [{"drive_path": "Docs/a.txt", "kind": "both", "local_size": 10, "cloud_size": 20, "link": "Docs"}],
            "copies": [
                {"ts": 1700000000, "side": "local", "path": "a.txt", "size": 0, "restorable": true},
                {"ts": 1700000000, "side": "cloud", "path": "b.txt", "size": 5, "restorable": true}
            ]
        });
        let c = parse_conflicts(&v);
        assert_eq!(c.pending, vec![Pending { drive_path: "Docs/a.txt".into(), kind: "both".into(), local_size: 10, cloud_size: 20 }]);
        assert_eq!(c.copies.len(), 2);
        assert!(!c.copies[0].restorable, "0 B copy must not be restorable");
        assert!(c.copies[1].restorable);
        assert_eq!(c.copies[1].ts, "1700000000");
    }

    #[test]
    fn empty_reply_gives_empty_lists() {
        assert_eq!(parse_conflicts(&json!({"ok": true})), Conflicts::default());
    }

    #[test]
    fn request_bodies() {
        assert_eq!(resolve_body("Docs/a.txt", "cloud"), json!({"drive_path": "Docs/a.txt", "choice": "cloud"}));
        let c = Copy { ts: "1700000000".into(), side: "cloud".into(), path: "b.txt".into(), size: 5, restorable: true };
        assert_eq!(restore_body(&c).unwrap(), json!({"ts": 1700000000, "side": "cloud", "path": "b.txt"}));
        let bad = Copy { ts: "pass-1".into(), ..c.clone() };
        assert!(restore_body(&bad).is_err());
        let empty = Copy { ts: String::new(), ..c };
        assert!(restore_body(&empty).is_err());
    }

    #[test]
    fn find_copy_by_key() {
        let a = Copy { ts: "1".into(), side: "local".into(), path: "a b|c".into(), size: 1, restorable: true };
        let b = Copy { ts: "1".into(), side: "cloud".into(), path: "a b|c".into(), size: 1, restorable: true };
        let list = vec![a.clone(), b.clone()];
        assert_eq!(find_copy(&list, &copy_key(&b)), Some(&b));
        assert_eq!(find_copy(&list, &copy_key(&a)), Some(&a));
        assert_eq!(find_copy(&list, "2|local|a b|c"), None);
    }
}
