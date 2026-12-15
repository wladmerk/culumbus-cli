// Settings model: parses the daemon's `GET /api/settings` answer for the Slint window.
// Keys and limits mirror `KEYS` and `validate` in the root repository's src/config.rs.

use serde_json::Value;

/// Settings the window shows. Missing keys stay empty strings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub conflict: String,
    pub poll_interval: String,
    pub quiet_period: String,
    pub docs_format: String,
    pub root: String,
    pub ignore_defaults: String,
    pub ui_port: String,
    pub ui_listen: String,
    pub ui_hosts: String,
    pub tray: String,
    pub tray_style: String,
    pub lang: String,
    /// There is no `theme` key in the daemon's KEYS; kept empty for the window.
    pub theme: String,
}

/// Reads `settings.<key>.value` as a string, or an empty string when absent.
fn value_of(v: &Value, key: &str) -> String {
    v.get("settings")
        .and_then(|s| s.get(key))
        .and_then(|e| e.get("value"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// Parses the JSON answer of `GET /api/settings`.
pub fn parse_settings(v: &Value) -> Settings {
    Settings {
        conflict: value_of(v, "conflict"),
        poll_interval: value_of(v, "poll-interval"),
        quiet_period: value_of(v, "quiet-period"),
        docs_format: value_of(v, "docs-format"),
        root: value_of(v, "root"),
        ignore_defaults: value_of(v, "ignore-defaults"),
        ui_port: value_of(v, "ui-port"),
        ui_listen: value_of(v, "ui-listen"),
        ui_hosts: value_of(v, "ui-hosts"),
        tray: value_of(v, "tray"),
        tray_style: value_of(v, "tray-style"),
        lang: value_of(v, "lang"),
        theme: String::new(),
    }
}

/// Pairs of (value for the API, Russian label) for the conflict choice, in display order.
pub fn conflict_options() -> [(&'static str, &'static str); 3] {
    [
        ("cloud", "Побеждает облако"),
        ("local", "Побеждает компьютер"),
        ("ask", "Спрашивать меня"),
    ]
}

/// Index of a conflict value in `conflict_options`; unknown values give 0 (`cloud`).
pub fn conflict_index(value: &str) -> i32 {
    conflict_options().iter().position(|(v, _)| *v == value).unwrap_or(0) as i32
}

/// Conflict value for an index; out-of-range indexes give `cloud`.
pub fn conflict_value(index: i32) -> &'static str {
    let opts = conflict_options();
    usize::try_from(index).ok().and_then(|i| opts.get(i)).map(|(v, _)| *v).unwrap_or("cloud")
}

/// True when the value is a whole number of seconds the daemon accepts for `poll-interval` (5..=3600).
pub fn poll_ok(value: &str) -> bool {
    value.parse::<i64>().map(|n| (5..=3600).contains(&n)).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_three_keys() {
        let v = json!({"ok": true, "settings": {
            "conflict": {"value": "ask", "help": "x"},
            "poll-interval": {"value": "60", "help": "x"},
            "lang": {"value": "de", "help": "x"}
        }});
        let s = parse_settings(&v);
        assert_eq!(s.conflict, "ask");
        assert_eq!(s.poll_interval, "60");
        assert_eq!(s.lang, "de");
        assert_eq!(s.root, "");
        assert_eq!(s.theme, "");
    }

    #[test]
    fn empty_answer_gives_empty_settings() {
        assert_eq!(parse_settings(&json!({"ok": true})), Settings::default());
        assert_eq!(parse_settings(&json!({})), Settings::default());
    }

    #[test]
    fn conflict_index_round_trip_and_default() {
        for i in 0..3 {
            assert_eq!(conflict_index(conflict_value(i)), i);
        }
        assert_eq!(conflict_index("unknown"), 0);
        assert_eq!(conflict_value(-1), "cloud");
        assert_eq!(conflict_value(9), "cloud");
    }

    #[test]
    fn poll_interval_limits() {
        assert!(poll_ok("30"));
        assert!(poll_ok("5"));
        assert!(poll_ok("3600"));
        assert!(!poll_ok("0"));
        assert!(!poll_ok("abc"));
        assert!(!poll_ok("999999"));
    }
}
