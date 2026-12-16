//! Journal events from `GET /api/log` (see src/web/status.rs `api_log`).
use serde_json::Value;

/// One journal row, as serialized by `events::Ev::to_json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub id: i64,
    pub ts: i64,
    pub link: String,
    pub kind: String,
    pub path: String,
    pub detail: String,
    pub level: String,
    pub account: i64,
}

/// One page of events; `next` is the id to pass as `before=` for the next page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub events: Vec<Event>,
    pub next: Option<i64>,
}

/// Parses the body of `/api/log`. Missing or mistyped fields become empty/zero.
pub fn parse_events(v: &Value) -> Page {
    let s = |r: &Value, k: &str| r[k].as_str().unwrap_or("").to_string();
    let rows = v["events"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let events = rows.iter().map(|r| Event {
        id: r["id"].as_i64().unwrap_or(0),
        ts: r["ts"].as_i64().unwrap_or(0),
        link: s(r, "link"),
        kind: s(r, "kind"),
        path: s(r, "path"),
        detail: s(r, "detail"),
        level: s(r, "level"),
        account: r["account"].as_i64().unwrap_or(0),
    });
    Page { events: events.collect(), next: v["next"].as_i64() }
}

/// Relative time in Russian. `ts` and `now` are Unix seconds: the daemon writes
/// `ts` in seconds (`as_secs` in src/events.rs), not milliseconds.
/// A timestamp in the future counts as "только что".
pub fn fmt_ago(ts: i64, now: i64) -> String {
    let d = now.saturating_sub(ts);
    match d {
        _ if d < 60 => "только что".into(),
        _ if d < 3600 => format!("{} мин", d / 60),
        _ if d < 86_400 => format!("{} ч", d / 3600),
        _ if d < 172_800 => "вчера".into(),
        _ => format!("{} дн", d / 86_400),
    }
}

/// Russian label for an event kind (labels from `KIND_LABEL` in web/js/02-status.js).
/// Unknown kinds are returned unchanged.
pub fn kind_text(kind: &str) -> String {
    let s = match kind {
        "download" => "Скачано", "upload" => "Загружено",
        "trash_cloud" => "Убрано в корзину Drive", "trash_local" => "Убрано в корзину",
        "rename" => "Переименовано", "conflict" => "Конфликт",
        "conflict_copy" => "Сохранены копии", "adopt" => "Принято без пересылки",
        "error" => "Ошибка", "guard" => "Защита от массовых удалений",
        other => other,
    };
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_two_events_and_next() {
        let v = json!({"ok": true, "next": 7, "events": [
            {"id": 9, "ts": 1000, "link": "L1", "kind": "download", "path": "a.txt", "detail": "", "level": "ok", "account": 2},
            {"id": 8, "ts": 990, "link": "L1", "kind": "error", "path": "", "detail": "boom", "level": "error", "account": 1}
        ]});
        let p = parse_events(&v);
        assert_eq!(p.events.len(), 2);
        assert_eq!(p.events[0], Event { id: 9, ts: 1000, link: "L1".into(), kind: "download".into(), path: "a.txt".into(), detail: String::new(), level: "ok".into(), account: 2 });
        assert_eq!(p.events[1].detail, "boom");
        assert_eq!(p.next, Some(7));
    }

    #[test]
    fn empty_response() {
        let p = parse_events(&json!({"ok": true, "events": [], "next": null}));
        assert!(p.events.is_empty() && p.next.is_none());
    }

    #[test]
    fn fmt_ago_extremes() {
        assert_eq!(fmt_ago(i64::MIN, i64::MAX), format!("{} дн", i64::MAX / 86_400));
        assert_eq!(fmt_ago(i64::MAX, i64::MIN), "только что");
    }

    #[test]
    fn fmt_ago_units() {
        let now = 1_000_000;
        assert_eq!(fmt_ago(now - 5, now), "только что");
        assert_eq!(fmt_ago(now - 90, now), "1 мин");
        assert_eq!(fmt_ago(now - 2 * 3600, now), "2 ч");
        assert_eq!(fmt_ago(now - 30 * 3600, now), "вчера");
        assert_eq!(fmt_ago(now - 3 * 86_400, now), "3 дн");
        assert_eq!(fmt_ago(now + 100, now), "только что");
    }

    #[test]
    fn kind_labels() {
        assert_eq!(kind_text("download"), "Скачано");
        assert_eq!(kind_text("trash_cloud"), "Убрано в корзину Drive");
        assert_eq!(kind_text("weird_kind"), "weird_kind");
    }
}
