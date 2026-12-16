//! HTTP client of the Culumbus daemon API (127.0.0.1, bearer token from the config dir).
use serde_json::Value;
use std::{path::PathBuf, sync::RwLock, time::Duration};

pub fn config_dir() -> PathBuf {
    match std::env::var_os("CULUMBUS_DIR") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/culumbus"),
    }
}

pub struct Api {
    base: String,
    token: RwLock<String>,
    agent: ureq::Agent,
    /// Longer timeout for requests the daemon answers slowly (the report runs systemctl, uname, gh).
    slow_agent: ureq::Agent,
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

/// Error text used for an HTTP 401 (daemon rejected the token even after re-reading it).
pub const AUTH_DENIED: &str = "unauthorized";

pub fn is_auth_error(e: &str) -> bool {
    e == AUTH_DENIED
}

/// Token file content: surrounding whitespace and the trailing newline are not part of the token.
pub fn parse_token(raw: &str) -> String {
    raw.trim().to_string()
}

/// A request is repeated once (after re-reading the token file) when the daemon answered 401.
pub fn needs_retry(status: Option<u16>, already_retried: bool) -> bool {
    status == Some(401) && !already_retried
}

fn read_token() -> String {
    parse_token(&std::fs::read_to_string(config_dir().join("ui-token")).unwrap_or_default())
}

/// Keeps the daemon's message for HTTP error statuses; transport errors keep their own text.
fn map_err(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(401, _) => AUTH_DENIED.to_string(),
        ureq::Error::Status(code, resp) => status_error_text(code, &resp.into_string().unwrap_or_default()),
        other => other.to_string(),
    }
}

impl Api {
    pub fn new() -> Api {
        let port = std::env::var("CULUMBUS_UI_PORT").unwrap_or_else(|_| "8484".into());
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
        let slow_agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build();
        Api { base: format!("http://127.0.0.1:{port}"), token: RwLock::new(read_token()), agent, slow_agent }
    }
    /// Sends one request; an empty token or a 401 re-reads the token file (the daemon may have started later), one retry.
    fn call(&self, agent: &ureq::Agent, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let mut retried = false;
        loop {
            if self.token.read().unwrap().is_empty() {
                *self.token.write().unwrap() = read_token();
            }
            let auth = format!("Bearer {}", self.token.read().unwrap());
            let url = format!("{}{path}", self.base);
            let res = match body {
                None => agent.get(&url).set("Authorization", &auth).call(),
                Some(b) => agent.post(&url).set("Authorization", &auth).set("X-Culumbus", "1").set("Content-Type", "application/json").send_string(&b.to_string()),
            };
            match res {
                Ok(r) => return r.into_json::<Value>().map_err(|e| e.to_string()),
                Err(ureq::Error::Status(c, _)) if needs_retry(Some(c), retried) => {
                    retried = true;
                    *self.token.write().unwrap() = read_token();
                }
                Err(e) => return Err(map_err(e)),
            }
        }
    }
    pub fn get(&self, path: &str) -> Result<Value, String> {
        self.call(&self.agent, path, None)
    }
    pub fn post_json(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.call(&self.agent, path, Some(body))
    }
    /// Like `post_json` with a 30 s timeout.
    pub fn post_json_slow(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.call(&self.slow_agent, path, Some(body))
    }
    pub fn post(&self, path: &str) -> Result<(), String> {
        self.post_json(path, &serde_json::json!({})).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::{needs_retry, parse_token, status_error_text};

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

    #[test]
    fn token_file_is_trimmed() {
        assert_eq!(parse_token("  abc123\r\n"), "abc123");
        assert_eq!(parse_token("\n"), "");
    }

    #[test]
    fn only_first_401_is_retried() {
        assert!(needs_retry(Some(401), false));
        assert!(!needs_retry(Some(401), true));
        assert!(!needs_retry(Some(503), false));
        assert!(!needs_retry(None, false));
    }
}
