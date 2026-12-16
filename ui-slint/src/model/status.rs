//! Parsing of the daemon's `/api/status` answer into the view snapshot (pure, unit-tested).
use crate::api::Api;
use serde_json::Value;

#[derive(Clone, Default)]
pub struct Totals {
    pub links: i64,
    pub items: i64,
    pub size: i64,
    pub disk_free: Option<i64>,
}

/// Per-account details from `/api/status`, for the account header and the Folders page.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct AccInfo {
    pub id: i64,
    pub root: String,
    pub links: i64,
    pub paused: bool,
    pub signed_in: bool,
}

#[derive(Clone, Default)]
pub struct Snap {
    pub accounts: Vec<(i64, String, String, i32)>, // id, initial, email, kind
    pub acc_info: Vec<AccInfo>,
    pub links: Vec<(i64, String, String, String, i32)>, // account, name, path, status, kind
    pub paused: bool,
    pub version: String,
    pub connected: bool,
    pub auth_denied: bool,
    pub totals: Totals,
}

/// Formats a byte count with binary units (B, KB, MB, GB, TB); negative counts count as zero.
pub fn fmt_size(bytes: i64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let n = bytes.max(0);
    if n < 1024 {
        return format!("{n} B");
    }
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", U[i])
}

/// Builds the snapshot from an already-fetched `/api/status` JSON value.
pub fn parse_status(st: &Value) -> Snap {
    let t = &st["totals"];
    let totals = Totals {
        links: t["links"].as_i64().unwrap_or(0),
        items: t["items"].as_i64().unwrap_or(0),
        size: t["size"].as_i64().unwrap_or(0),
        disk_free: t["disk_free"].as_i64(),
    };
    let mut s = Snap { connected: true, version: st["version"].as_str().unwrap_or("").to_string(), paused: st["paused"].as_bool().unwrap_or(false), totals, ..Default::default() };
    let reports = st["last_pass"]["result"]["reports"].as_array().cloned().unwrap_or_default();
    for a in st["accounts"].as_array().cloned().unwrap_or_default() {
        let mail = a["email"].as_str().unwrap_or("?").to_string();
        let ini = mail.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into());
        let signed = a["signed_in"].as_bool().unwrap_or(false);
        s.accounts.push((a["id"].as_i64().unwrap_or(0), ini, mail, if signed { 0 } else { 2 }));
        s.acc_info.push(AccInfo {
            id: a["id"].as_i64().unwrap_or(0),
            root: a["root"].as_str().unwrap_or("").to_string(),
            links: a["links"].as_i64().unwrap_or(0),
            paused: a["paused"].as_bool().unwrap_or(false),
            signed_in: signed,
        });
    }
    for l in st["links_list"].as_array().cloned().unwrap_or_default() {
        let path = l["drive_path"].as_str().unwrap_or("").to_string();
        let acc = l["account"].as_i64().unwrap_or(0);
        // A report without `account` (older daemon) matches by path alone.
        let rep = reports.iter().find(|r| r["link"] == path.as_str() && r["account"].as_i64().map_or(true, |a| a == acc));
        let (status, kind) = match rep {
            Some(r) if r["error"].is_string() => (format!("Ошибка: {}", r["error"].as_str().unwrap_or("")), 2),
            Some(r) if r["guard"].is_string() => ("Остановлено защитой".to_string(), 1),
            Some(r) if r["errors"].as_array().map_or(false, |e| !e.is_empty()) => ("Есть ошибки".to_string(), 2),
            Some(_) => ("Готово".to_string(), 0),
            None => ("Ждёт прохода".to_string(), 3),
        };
        s.links.push((acc, path.clone(), l["local_dir"].as_str().unwrap_or("").to_string(), status, kind));
    }
    s
}

/// Banner text for the connection state; empty when everything is fine.
pub fn conn_banner(connected: bool, auth_denied: bool) -> &'static str {
    if connected {
        ""
    } else if auth_denied {
        "Демон отклонил доступ (токен). Перезапустите окно"
    } else {
        "Нет связи с демоном culumbus. Запустите службу: systemctl --user start culumbus"
    }
}

/// True when the daemon answered and no Google account is signed in: pages that need an account show a hint instead.
/// An unreachable daemon is not "no accounts" (it has its own banner).
pub fn no_accounts(s: &Snap) -> bool {
    s.connected && s.accounts.is_empty()
}

/// Fetches `/api/status`; an unreachable daemon gives `connected: false`.
pub fn snapshot(api: &Api) -> Snap {
    match api.get("/api/status") {
        Ok(v) => parse_status(&v),
        Err(e) => Snap { connected: false, auth_denied: crate::api::is_auth_error(&e), ..Default::default() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_state_follows_accounts_list() {
        let mut s = Snap { connected: true, ..Default::default() };
        assert!(no_accounts(&s));
        s.accounts.push((1, "A".into(), "a@x.test".into(), 0));
        assert!(!no_accounts(&s)); // an account appeared: the normal pages come back
        s.accounts.clear();
        s.connected = false;
        assert!(!no_accounts(&s)); // no daemon is a different state
        assert!(!no_accounts(&Snap::default()));
    }

    #[test]
    fn banner_distinguishes_states() {
        assert_eq!(conn_banner(true, false), "");
        assert!(conn_banner(false, false).contains("systemctl"));
        assert!(conn_banner(false, true).contains("токен"));
    }

    #[test]
    fn parses_accounts_links_and_statuses() {
        let st = json!({
            "version": "0.3.5",
            "paused": true,
            "accounts": [
                {"id": 1, "email": "a@x.test", "signed_in": true},
                {"id": 2, "email": "b@x.test", "signed_in": false}
            ],
            "links_list": [
                {"account": 1, "drive_path": "/A", "local_dir": "/home/u/A"},
                {"account": 1, "drive_path": "/B", "local_dir": "/home/u/B"},
                {"account": 2, "drive_path": "/C", "local_dir": "/home/u/C"}
            ],
            "last_pass": {"result": {"reports": [
                {"link": "/A", "error": "boom"},
                {"link": "/B", "guard": "too many deletions"}
            ]}}
        });
        let s = parse_status(&st);
        assert!(s.connected);
        assert!(s.paused);
        assert_eq!(s.version, "0.3.5");
        assert_eq!(s.accounts.len(), 2);
        assert_eq!(s.accounts[0].1, "A");
        assert_eq!(s.accounts[1].3, 2, "account that is not signed in");
        assert_eq!(s.links.len(), 3);
        assert_eq!(s.links[0].3, "Ошибка: boom");
        assert_eq!(s.links[0].4, 2);
        assert_eq!(s.links[1].3, "Остановлено защитой");
        assert_eq!(s.links[1].4, 1);
        assert_eq!(s.links[2].3, "Ждёт прохода");
        assert_eq!(s.links[2].4, 3);
        assert_eq!(s.links[2].2, "/home/u/C");
    }

    #[test]
    fn empty_answer_is_connected_with_no_rows() {
        let s = parse_status(&json!({}));
        assert!(s.connected);
        assert!(s.accounts.is_empty() && s.links.is_empty());
        assert!(!s.paused);
    }

    #[test]
    fn parses_account_info() {
        let st = json!({"accounts": [
            {"id": 1, "email": "a@x.test", "root": "/home/u/GoogleDrive", "links": 3, "paused": true, "signed_in": true},
            {"id": 2, "email": "b@x.test"}
        ]});
        let s = parse_status(&st);
        assert_eq!(s.acc_info, vec![
            AccInfo { id: 1, root: "/home/u/GoogleDrive".into(), links: 3, paused: true, signed_in: true },
            AccInfo { id: 2, root: String::new(), links: 0, paused: false, signed_in: false },
        ]);
    }

    #[test]
    fn formats_sizes_with_binary_units() {
        assert_eq!(fmt_size(0), "0 B");
        assert_eq!(fmt_size(1023), "1023 B");
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(fmt_size(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(fmt_size(5 * 1024 * 1024 * 1024), "5.0 GB");
        assert_eq!(fmt_size(-5), "0 B");
    }

    #[test]
    fn parses_totals() {
        let st = json!({"totals": {"links": 3, "items": 120, "size": 2048, "disk_free": 1048576}});
        let s = parse_status(&st);
        assert_eq!(s.totals.links, 3);
        assert_eq!(s.totals.items, 120);
        assert_eq!(s.totals.size, 2048);
        assert_eq!(s.totals.disk_free, Some(1048576));

        let s = parse_status(&json!({}));
        assert_eq!(s.totals.links, 0);
        assert_eq!(s.totals.items, 0);
        assert_eq!(s.totals.size, 0);
        assert_eq!(s.totals.disk_free, None);
    }

    #[test]
    fn report_matches_link_by_account_too() {
        let st = json!({
            "accounts": [{"id": 1, "email": "a@x.test"}, {"id": 2, "email": "b@x.test"}],
            "links_list": [
                {"account": 1, "drive_path": "/Docs", "local_dir": "/a"},
                {"account": 2, "drive_path": "/Docs", "local_dir": "/b"}
            ],
            "last_pass": {"result": {"reports": [{"link": "/Docs", "account": 2, "error": "boom"}]}}
        });
        let s = parse_status(&st);
        assert_eq!(s.links[0].3, "Ждёт прохода");
        assert_eq!(s.links[1].3, "Ошибка: boom");

        // A report without `account` (older daemon) still matches by path only.
        let st = json!({
            "links_list": [{"account": 1, "drive_path": "/Docs", "local_dir": "/a"}],
            "last_pass": {"result": {"reports": [{"link": "/Docs", "error": "old"}]}}
        });
        assert_eq!(parse_status(&st).links[0].3, "Ошибка: old");
    }
}
