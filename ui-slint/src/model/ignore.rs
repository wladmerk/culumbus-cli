// Ignore-rules model: parses `GET /api/ignore` and `/api/ignore/check`, builds the
// `/api/ignore*` and `ignore-defaults` requests (src/web/links.rs, src/web/mod.rs).

use super::apply::Request;
use super::fs::pct;
use serde_json::{json, Value};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IgnoreInfo { pub defaults: Vec<String>, pub defaults_on: bool, pub rules: Vec<String> }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CheckResult { pub ignored: bool, pub rule: String }

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key).and_then(|x| x.as_array()).map_or_else(Vec::new, |a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
}

/// Parses `GET /api/ignore`; missing fields are empty or false.
pub fn parse_ignore(v: &Value) -> IgnoreInfo {
    let defaults_on = v.get("defaults_on").and_then(|x| x.as_bool()).unwrap_or(false);
    IgnoreInfo { defaults: strings(v, "defaults"), defaults_on, rules: strings(v, "rules") }
}

/// Parses `GET /api/ignore/check` (`rule` may be null).
pub fn parse_check(v: &Value) -> CheckResult {
    let ignored = v.get("ignored").and_then(|x| x.as_bool()).unwrap_or(false);
    CheckResult { ignored, rule: v.get("rule").and_then(|x| x.as_str()).unwrap_or("").to_string() }
}

fn req(path: &str, body: Value, label: &str) -> Request {
    Request { path: path.into(), body, label: label.into() }
}

/// `POST /api/ignore` with one new rule; empty input is an error.
pub fn add_request(pattern: &str) -> Result<Request, String> {
    let p = pattern.trim();
    if p.is_empty() {
        return Err("Введите правило".into());
    }
    Ok(req("/api/ignore", json!({ "pattern": p }), "ignore-add"))
}

/// `POST /api/ignore/remove` for one rule.
pub fn remove_request(pattern: &str) -> Request {
    req("/api/ignore/remove", json!({ "pattern": pattern.trim() }), "ignore-remove")
}

/// `POST /api/settings` switching the built-in list on or off.
pub fn defaults_request(on: bool) -> Request {
    req("/api/settings", json!({ "key": "ignore-defaults", "value": if on { "on" } else { "off" } }), "ignore-defaults")
}

/// Query for `GET /api/ignore/check`; None for an empty path.
pub fn check_query(path: &str) -> Option<String> {
    let p = path.trim();
    (!p.is_empty()).then(|| format!("/api/ignore/check?path={}", pct(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_answers() {
        let a = parse_ignore(&json!({"defaults": ["*.tmp"], "defaults_on": true, "rules": ["*.bak"]}));
        assert_eq!(a, IgnoreInfo { defaults: vec!["*.tmp".into()], defaults_on: true, rules: vec!["*.bak".into()] });
        assert_eq!(parse_ignore(&json!({})), IgnoreInfo::default());
        let c = parse_check(&json!({"ignored": true, "rule": "*.tmp"}));
        assert_eq!((c.ignored, c.rule.as_str()), (true, "*.tmp"));
        assert_eq!(parse_check(&json!({"ignored": false, "rule": null})), CheckResult::default());
    }

    #[test]
    fn add_request_trims_and_validates() {
        assert_eq!(add_request("   ").unwrap_err(), "Введите правило");
        let r = add_request("  *.bak ").unwrap();
        assert_eq!((r.path.as_str(), r.body), ("/api/ignore", json!({"pattern": "*.bak"})));
    }

    #[test]
    fn bodies() {
        let r = remove_request(" *.bak ");
        assert_eq!((r.path.as_str(), r.body), ("/api/ignore/remove", json!({"pattern": "*.bak"})));
        let d = defaults_request(true);
        assert_eq!((d.path.as_str(), d.body), ("/api/settings", json!({"key": "ignore-defaults", "value": "on"})));
        assert_eq!(defaults_request(false).body["value"], "off");
    }

    #[test]
    fn check_query_encodes() {
        assert_eq!(check_query("   "), None);
        assert_eq!(check_query("  /a b  ").as_deref(), Some("/api/ignore/check?path=/a%20b"));
        assert_eq!(check_query("/Мой").as_deref(), Some("/api/ignore/check?path=/%D0%9C%D0%BE%D0%B9"));
    }
}
