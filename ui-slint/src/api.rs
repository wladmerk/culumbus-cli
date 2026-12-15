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

impl Api {
    pub fn new() -> Api {
        let port = std::env::var("CULUMBUS_UI_PORT").unwrap_or_else(|_| "8484".into());
        let token = std::fs::read_to_string(config_dir().join("ui-token")).unwrap_or_default().trim().to_string();
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
        Api { base: format!("http://127.0.0.1:{port}"), token, agent }
    }
    pub fn get(&self, path: &str) -> Result<Value, String> {
        let r = self.agent.get(&format!("{}{path}", self.base)).set("Authorization", &format!("Bearer {}", self.token)).call().map_err(|e| e.to_string())?;
        r.into_json::<Value>().map_err(|e| e.to_string())
    }
    pub fn post(&self, path: &str) -> Result<(), String> {
        self.agent
            .post(&format!("{}{path}", self.base))
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("X-Culumbus", "1")
            .send_string("{}")
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
