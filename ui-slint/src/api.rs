//! HTTP client of the Culumbus daemon API (127.0.0.1, bearer token from the config dir).
use serde_json::Value;
use std::{path::PathBuf, time::Duration};

pub fn config_dir() -> PathBuf {
    match std::env::var_os("CULUMBUS_DIR") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/culumbus"),
    }
}

pub struct Api {
    base: String,
    token: String,
    agent: ureq::Agent,
}

/// Readable text for an HTTP error status: the daemon's `error` field when the body is JSON with one,
/// otherwise the body itself (first 200 characters), otherwise the bare status code.
pub fn status_error_text(code: u16, body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(msg) = v.get("error").and_then(Value::as_str) {
            return msg.to_string();
        }
    }
    if body.trim().is_empty() {
        return format!("http status: {code}");
    }
    body.chars().take(200).collect()
}

/// Keeps the daemon's message for HTTP error statuses; transport errors keep their own text.
fn map_err(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, resp) => status_error_text(code, &resp.into_string().unwrap_or_default()),
        other => other.to_string(),
    }
}

impl Api {
    pub fn new() -> Api {
        let port = std::env::var("CULUMBUS_UI_PORT").unwrap_or_else(|_| "8484".into());
        let token = std::fs::read_to_string(config_dir().join("ui-token")).unwrap_or_default().trim().to_string();
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
        Api { base: format!("http://127.0.0.1:{port}"), token, agent }
    }
    pub fn get(&self, path: &str) -> Result<Value, String> {
        let r = self.agent.get(&format!("{}{path}", self.base)).set("Authorization", &format!("Bearer {}", self.token)).call().map_err(map_err)?;
        r.into_json::<Value>().map_err(|e| e.to_string())
    }
    pub fn post_json(&self, path: &str, body: &Value) -> Result<Value, String> {
        let r = self
            .agent
            .post(&format!("{}{path}", self.base))
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("X-Culumbus", "1")
            .set("Content-Type", "application/json")
            .send_string(&body.to_string())
            .map_err(map_err)?;
        r.into_json::<Value>().map_err(|e| e.to_string())
    }
    pub fn post(&self, path: &str) -> Result<(), String> {
        self.post_json(path, &serde_json::json!({})).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::status_error_text;

    #[test]
    fn daemon_error_field_is_used() {
        let t = status_error_text(503, r#"{"ok":false,"error":"the Drive cache is loading, try again"}"#);
        assert_eq!(t, "the Drive cache is loading, try again");
        assert!(t.contains("loading"));
    }

    #[test]
    fn plain_body_is_used_as_is() {
        assert_eq!(status_error_text(400, "plain text"), "plain text");
    }

    #[test]
    fn empty_body_gives_status_code() {
        assert_eq!(status_error_text(502, ""), "http status: 502");
    }

    #[test]
    fn long_body_is_cut_to_200_chars() {
        let body = "x".repeat(500);
        assert_eq!(status_error_text(500, &body).chars().count(), 200);
    }

    #[test]
    fn invalid_json_falls_back_to_body_text() {
        assert_eq!(status_error_text(500, "{not json"), "{not json");
    }
}
