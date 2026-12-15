//! Settings page: pure state (no Slint, network or threads), mirrors the settings tab of the web UI.
use crate::model::apply::Request;
use crate::model::settings::{conflict_index, poll_ok, parse_settings, Settings};
use serde_json::{json, Value};

/// Language choices: (daemon value, label).
pub const LANGS: [(&str, &str); 4] = [("auto", "Авто"), ("ru", "Русский"), ("en", "English"), ("de", "Deutsch")];

/// Index of a language code in `LANGS`; unknown gives 0 (auto).
pub fn lang_index(code: &str) -> i32 {
    LANGS.iter().position(|(c, _)| *c == code).unwrap_or(0) as i32
}

/// Language code for an index; out of range gives "auto".
pub fn lang_code(i: i32) -> &'static str {
    usize::try_from(i).ok().and_then(|i| LANGS.get(i)).map(|(c, _)| *c).unwrap_or("auto")
}

#[derive(Default)]
pub struct SettingsState {
    pub settings: Settings,
    pub autostart: bool,
    pub notice: String,
    pub loaded: bool,
}

impl SettingsState {
    pub fn apply_loaded(&mut self, v: &Value) {
        self.settings = parse_settings(v);
        self.loaded = true;
        self.notice.clear();
    }

    pub fn apply_autostart(&mut self, v: &Value) {
        self.autostart = v.get("enabled").and_then(|e| e.as_bool()).unwrap_or(false);
    }

    /// Validates a value before sending, so the user gets a clear message.
    pub fn set_request(&self, key: &str, value: &str) -> Result<Request, String> {
        match key {
            "conflict" if !matches!(value, "cloud" | "local" | "ask") => {
                return Err("Неизвестный режим конфликтов".into())
            }
            "poll-interval" if !poll_ok(value) => return Err("Интервал: от 5 до 3600 секунд".into()),
            "lang" if !matches!(value, "auto" | "ru" | "en" | "de") => return Err("Неизвестный язык".into()),
            "tray" if !matches!(value, "on" | "off") => return Err("Значок в трее: on или off".into()),
            _ => {}
        }
        Ok(Request { path: "/api/settings".into(), body: json!({"key": key, "value": value}), label: key.into() })
    }

    pub fn autostart_request(on: bool) -> Request {
        Request { path: "/api/autostart".into(), body: json!({"enabled": on}), label: "autostart".into() }
    }

    /// Records a value the daemon accepted.
    pub fn saved(&mut self, key: &str, value: &str) {
        let v = value.to_string();
        match key {
            "conflict" => self.settings.conflict = v,
            "poll-interval" => self.settings.poll_interval = v,
            "lang" => self.settings.lang = v,
            "tray" => self.settings.tray = v,
            "root" => self.settings.root = v,
            _ => {}
        }
        self.notice.clear();
    }

    pub fn failed(&mut self, msg: &str) {
        self.notice = msg.to_string();
    }

    pub fn conflict_idx(&self) -> i32 {
        conflict_index(&self.settings.conflict)
    }

    pub fn lang_idx(&self) -> i32 {
        lang_index(&self.settings.lang)
    }

    /// Empty value counts as on (the daemon default).
    pub fn tray_on(&self) -> bool {
        self.settings.tray != "off"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_values() {
        let s = SettingsState::default();
        let r = s.set_request("conflict", "ask").unwrap();
        assert_eq!(r.path, "/api/settings");
        assert_eq!(r.body, json!({"key": "conflict", "value": "ask"}));
        assert!(s.set_request("conflict", "maybe").is_err());
        assert!(s.set_request("poll-interval", "30").is_ok());
        for bad in ["2", "abc", "99999"] {
            assert!(s.set_request("poll-interval", bad).is_err());
        }
        assert!(s.set_request("lang", "de").is_ok());
        assert!(s.set_request("lang", "xx").is_err());
        assert!(s.set_request("tray", "off").is_ok());
        assert!(s.set_request("tray", "maybe").is_err());
        assert_eq!(SettingsState::autostart_request(true).body, json!({"enabled": true}));
    }

    #[test]
    fn saved_and_failed() {
        let mut s = SettingsState::default();
        s.failed("oops");
        assert_eq!(s.notice, "oops");
        s.saved("lang", "en");
        assert_eq!(s.settings.lang, "en");
        assert!(s.notice.is_empty());
    }

    #[test]
    fn loaded_gives_indexes() {
        let mut s = SettingsState::default();
        assert!(s.tray_on());
        s.apply_loaded(&json!({"settings": {
            "conflict": {"value": "ask"}, "poll-interval": {"value": "45"}, "tray": {"value": "off"}}}));
        assert!(s.loaded);
        assert_eq!(s.conflict_idx(), 2);
        assert!(!s.tray_on());
        s.apply_autostart(&json!({"ok": true, "enabled": true}));
        assert!(s.autostart);
    }

    #[test]
    fn lang_round_trip() {
        for i in 0..4 {
            assert_eq!(lang_index(lang_code(i)), i);
        }
        assert_eq!(lang_index("zz"), 0);
        assert_eq!(lang_code(9), "auto");
    }
}
