//! Settings page: pure state (no Slint, network or threads), mirrors the settings tab of the web UI.
use crate::model::apply::Request;
use crate::model::ignore::{parse_check, parse_ignore, IgnoreInfo};
use crate::model::settings::{conflict_index, poll_ok, parse_settings, Settings};
use serde_json::{json, Value};

/// Language choices: (daemon value, label).
pub const LANGS: [(&str, &str); 4] = [("auto", "Авто"), ("ru", "Русский"), ("en", "English"), ("de", "Deutsch")];

/// Russian text for the known ignore-rule daemon errors; others pass through unchanged.
pub fn ignore_error_text(e: &str) -> String {
    let rule = |e: &str| e.split('`').nth(1).unwrap_or("").to_string();
    if e.contains("already exists") {
        format!("Правило «{}» уже есть", rule(e))
    } else if e.contains("bad pattern") {
        format!("Неверное правило «{}»", rule(e))
    } else if e.contains("no rule") {
        format!("Правила «{}» нет", rule(e))
    } else {
        e.to_string()
    }
}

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
    pub ignore: IgnoreInfo,
    pub ign_busy: bool,
    pub ign_error: String,
    pub ign_check: String,
}

impl SettingsState {
    pub fn apply_loaded(&mut self, v: &Value) {
        self.settings = parse_settings(v);
        self.loaded = true;
        self.notice.clear();
    }

    /// Takes the answer of `GET /api/ignore`; an error is shown under the card.
    pub fn apply_ignore(&mut self, r: Result<Value, String>) {
        match r {
            Ok(v) => {
                self.ignore = parse_ignore(&v);
                self.ign_error.clear();
            }
            Err(e) => self.ign_error = format!("Не удалось загрузить правила: {e}"),
        }
    }

    /// Takes the answer of `/api/ignore/check` for `path` as one line.
    pub fn apply_check(&mut self, path: &str, r: Result<Value, String>) {
        self.ign_check = match r {
            Ok(v) => match parse_check(&v) {
                c if c.ignored && !c.rule.is_empty() => format!("Игнорируется правилом «{}»", c.rule),
                c if c.ignored => format!("Игнорируется: {path}"),
                _ => "Не игнорируется".to_string(),
            },
            Err(e) => e,
        };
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
    fn ignore_answers() {
        let mut s = SettingsState::default();
        s.apply_ignore(Ok(json!({"defaults": ["a", "b"], "defaults_on": true, "rules": ["*.bak"]})));
        assert_eq!((s.ignore.defaults.len(), s.ignore.defaults_on, s.ignore.rules.len()), (2, true, 1));
        s.apply_check("/x", Ok(json!({"ignored": true, "rule": "*.bak"})));
        assert_eq!(s.ign_check, "Игнорируется правилом «*.bak»");
        s.apply_check("/x", Ok(json!({"ignored": false, "rule": null})));
        assert_eq!(s.ign_check, "Не игнорируется");
        s.apply_check("/x", Err("boom".into()));
        assert_eq!(s.ign_check, "boom");
        s.apply_ignore(Err("down".into()));
        assert!(s.ign_error.contains("down"));
    }

    #[test]
    fn ignore_errors_are_translated() {
        assert_eq!(ignore_error_text("the rule `*.bak` already exists"), "Правило «*.bak» уже есть");
        assert_eq!(ignore_error_text("bad pattern `[`: oops"), "Неверное правило «[»");
        assert_eq!(ignore_error_text("no rule `x`"), "Правила «x» нет");
        assert_eq!(ignore_error_text("boom"), "boom");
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
