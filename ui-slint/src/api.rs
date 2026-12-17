//! Client of the Culumbus daemon API over its local unix socket (no token: the socket is mode 0600 and belongs to the user).
use serde_json::Value;
use std::{io::{Read, Write}, os::unix::net::UnixStream, path::{Path, PathBuf}, time::Duration};

pub fn config_dir() -> PathBuf {
    match std::env::var_os("CULUMBUS_DIR") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/culumbus"),
    }
}

/// Timeout of ordinary requests (reads and writes on the socket).
const TIMEOUT: Duration = Duration::from_secs(5);
/// Longer timeout for requests the daemon answers slowly (the report runs systemctl, uname, gh).
const SLOW_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Api {
    socket: PathBuf,
}

/// Choice of the daemon socket path: an explicit path wins, then the runtime dir, then the config dir.
/// Pure (the environment is passed in) so it can be tested without touching variables.
pub fn pick_socket(custom: Option<PathBuf>, runtime: Option<PathBuf>, config: PathBuf) -> PathBuf {
    if let Some(p) = custom {
        return p;
    }
    match runtime {
        Some(r) => r.join("culumbus-ui.sock"),
        None => config.join("culumbus-ui.sock"),
    }
}

/// Socket path from the environment: `CULUMBUS_UI_SOCK`, then `$XDG_RUNTIME_DIR/culumbus-ui.sock`, then the config dir.
pub fn socket_path() -> PathBuf {
    let custom = std::env::var_os("CULUMBUS_UI_SOCK").filter(|v| !v.is_empty()).map(PathBuf::from);
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    pick_socket(custom, runtime, config_dir())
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

/// Request bytes: request line, `Host`, `Connection: close`, and for a body the JSON type and length.
pub fn build_request(method: &str, path: &str, body: Option<&str>) -> Vec<u8> {
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: culumbus\r\nConnection: close\r\n");
    if let Some(b) = body {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len()));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    if let Some(b) = body {
        out.extend_from_slice(b.as_bytes());
    }
    out
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Decodes a `Transfer-Encoding: chunked` body; a missing or short chunk is an error.
fn dechunk(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let eol = find(rest, b"\r\n").ok_or("truncated chunked response")?;
        let size_text = std::str::from_utf8(&rest[..eol]).map_err(|_| "bad chunk size".to_string())?;
        let digits = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(digits, 16).map_err(|_| format!("bad chunk size: {size_text}"))?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        // a huge size must not wrap around `size + 2` (that would pass the check and then slice out of range)
        let need = size.checked_add(2).ok_or_else(|| "bad chunk size".to_string())?;
        if rest.len() < need {
            return Err("truncated chunked response".into());
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[need..];
    }
}

/// Splits a raw HTTP/1.1 response into (status code, body). A body shorter than its `Content-Length` is an error.
pub fn parse_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let split = find(raw, b"\r\n\r\n").ok_or("bad response: no end of headers")?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| "bad response: headers are not text".to_string())?;
    let body = &raw[split + 4..];
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| format!("bad response status line: {status_line}"))?;
    let mut length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "content-length" {
                length = Some(value.parse::<usize>().map_err(|_| format!("bad Content-Length: {value}"))?);
            } else if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    let body = if chunked {
        dechunk(body)?
    } else if let Some(n) = length {
        if body.len() < n {
            return Err(format!("truncated response: {} of {n} body bytes", body.len()));
        }
        body[..n].to_vec()
    } else {
        body.to_vec()
    };
    Ok((code, body))
}

/// Text for a failed connect: the socket is missing or nobody listens on it.
fn connect_error(socket: &Path, e: &std::io::Error) -> String {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    match e.kind() {
        NotFound | ConnectionRefused => format!("daemon is not running ({})", socket.display()),
        _ => format!("{e} ({})", socket.display()),
    }
}

impl Api {
    pub fn new() -> Api {
        Api { socket: socket_path() }
    }
    /// Client for an explicit socket path (used by the tests).
    #[cfg(test)]
    pub fn with_socket(socket: PathBuf) -> Api {
        Api { socket }
    }
    /// One request on its own connection: the daemon closes it after the answer.
    fn call(&self, timeout: Duration, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let mut stream = UnixStream::connect(&self.socket).map_err(|e| connect_error(&self.socket, &e))?;
        stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        let payload = body.map(|b| b.to_string());
        stream.write_all(&build_request(method, path, payload.as_deref())).map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
        let (code, bytes) = parse_response(&raw)?;
        if code >= 400 {
            return Err(status_error_text(code, &String::from_utf8_lossy(&bytes)));
        }
        serde_json::from_slice::<Value>(&bytes).map_err(|e| e.to_string())
    }
    pub fn get(&self, path: &str) -> Result<Value, String> {
        self.call(TIMEOUT, "GET", path, None)
    }
    pub fn post_json(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.call(TIMEOUT, "POST", path, Some(body))
    }
    /// Like `post_json` with a 30 s timeout.
    pub fn post_json_slow(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.call(SLOW_TIMEOUT, "POST", path, Some(body))
    }
    pub fn post(&self, path: &str) -> Result<(), String> {
        self.post_json(path, &serde_json::json!({})).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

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
    fn socket_path_choice() {
        let cfg = PathBuf::from("/cfg");
        assert_eq!(pick_socket(Some("/x/s.sock".into()), Some("/run/u".into()), cfg.clone()), PathBuf::from("/x/s.sock"));
        assert_eq!(pick_socket(None, Some("/run/u".into()), cfg.clone()), PathBuf::from("/run/u/culumbus-ui.sock"));
        assert_eq!(pick_socket(None, None, cfg), PathBuf::from("/cfg/culumbus-ui.sock"));
    }

    #[test]
    fn get_request_is_built() {
        let r = String::from_utf8(build_request("GET", "/api/status", None)).unwrap();
        assert_eq!(r, "GET /api/status HTTP/1.1\r\nHost: culumbus\r\nConnection: close\r\n\r\n");
    }

    #[test]
    fn post_request_is_built() {
        let r = String::from_utf8(build_request("POST", "/api/x", Some(r#"{"a":1}"#))).unwrap();
        assert_eq!(
            r,
            "POST /api/x HTTP/1.1\r\nHost: culumbus\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 7\r\n\r\n{\"a\":1}"
        );
    }

    #[test]
    fn ok_response_gives_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
        assert_eq!(parse_response(raw).unwrap(), (200, br#"{"ok":true}"#.to_vec()));
    }

    #[test]
    fn error_response_gives_status_and_body() {
        let body = r#"{"ok":false,"error":"busy"}"#;
        let raw = format!("HTTP/1.1 503 Service Unavailable\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        let (code, bytes) = parse_response(raw.as_bytes()).unwrap();
        assert_eq!(code, 503);
        assert_eq!(status_error_text(code, &String::from_utf8_lossy(&bytes)), "busy");
    }

    #[test]
    fn truncated_response_is_an_error() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"ok\":tr";
        assert!(parse_response(raw).is_err());
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Len").is_err());
    }

    #[test]
    fn chunked_response_is_decoded() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2;x=y\r\n1}\r\n0\r\n\r\n";
        assert_eq!(parse_response(raw).unwrap(), (200, br#"{"a":1}"#.to_vec()));
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\"").is_err());
    }

    #[test]
    fn chunk_size_near_the_maximum_is_refused_not_wrapped() {
        // usize::MAX: size + 2 would wrap to 1 and pass a plain length check
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nabc";
        let err = parse_response(raw).unwrap_err();
        assert!(err.starts_with("bad chunk size"), "{err}");
        let huge = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nfffffffffffffffd\r\nabc";
        assert!(parse_response(huge).is_err(), "a size that is too big for the data is a truncation, not a panic");
    }

    #[test]
    fn missing_socket_says_daemon_is_not_running() {
        let dir = std::env::temp_dir().join(format!("culumbus-ui-api-missing-{}", std::process::id()));
        let api = Api::with_socket(dir.join("none.sock"));
        let e = api.get("/api/status").unwrap_err();
        assert!(e.starts_with("daemon is not running ("), "{e}");
    }

    /// Reads one request (headers and Content-Length body) from a connection and returns it as text.
    fn read_request(s: &mut UnixStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 512];
        loop {
            let n = s.read(&mut chunk).unwrap();
            buf.extend_from_slice(&chunk[..n]);
            if let Some(end) = find(&buf, b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                let len = head.lines().find_map(|l| l.strip_prefix("content-length:")).map(|v| v.trim().parse::<usize>().unwrap()).unwrap_or(0);
                if buf.len() >= end + 4 + len {
                    return String::from_utf8_lossy(&buf).into_owned();
                }
            }
            if n == 0 {
                return String::from_utf8_lossy(&buf).into_owned();
            }
        }
    }

    #[test]
    fn requests_go_over_the_socket() {
        let dir = std::env::temp_dir().join(format!("culumbus-ui-api-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("ui.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            // First connection: GET, 200 with JSON.
            let (mut s, _) = listener.accept().unwrap();
            seen.push(read_request(&mut s));
            let body = r#"{"connected":true}"#;
            let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            s.write_all(answer.as_bytes()).unwrap();
            drop(s);
            // Second connection: POST, 503 with the daemon's error field.
            let (mut s, _) = listener.accept().unwrap();
            seen.push(read_request(&mut s));
            let body = r#"{"ok":false,"error":"the Drive cache is loading"}"#;
            let answer = format!("HTTP/1.1 503 Service Unavailable\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            s.write_all(answer.as_bytes()).unwrap();
            seen
        });
        let api = Api::with_socket(sock.clone());
        let ok = api.get("/api/status").unwrap();
        assert_eq!(ok["connected"], true);
        let err = api.post_json("/api/settings", &serde_json::json!({"key": "a"})).unwrap_err();
        assert_eq!(err, "the Drive cache is loading");
        let seen = server.join().unwrap();
        assert!(seen[0].starts_with("GET /api/status HTTP/1.1\r\n"));
        assert!(seen[0].contains("Host: culumbus"));
        assert!(!seen[0].to_ascii_lowercase().contains("authorization"));
        assert!(seen[1].starts_with("POST /api/settings HTTP/1.1\r\n"));
        assert!(seen[1].ends_with(r#"{"key":"a"}"#));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
