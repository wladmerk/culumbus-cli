//! HTTP: разбор запроса и ответ (для сокета окна).

use super::*;

pub(crate) struct Req {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub body: Vec<u8>,
}

pub(crate) struct Resp {
    pub status: u16,
    pub ctype: &'static str,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
}

impl Resp {
    pub(super) fn json(status: u16, v: Value) -> Resp {
        Resp { status, ctype: "application/json; charset=utf-8", body: v.to_string().into_bytes(), headers: vec![("Cache-Control".into(), "no-store".into())] }
    }
}

pub(super) fn err(status: u16, msg: &str) -> Resp {
    Resp::json(status, json!({"ok": false, "error": msg}))
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

pub(super) fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            // Two hex digits as bytes, never as a str slice: a multi-byte character after '%' must not panic.
            b'%' if i + 2 < b.len() => {
                if let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn parse_query(q: &str) -> HashMap<String, String> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (pct_decode(k), pct_decode(v)),
            None => (pct_decode(p), String::new()),
        })
        .collect()
}

/// Whole-request deadline. The per-read socket timeout alone lets a client that sends one byte
/// every few seconds keep a connection open for as long as it likes.
pub(super) const REQUEST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);

pub(super) fn read_request<S: Read>(stream: &mut S) -> Result<Req, (u16, String)> {
    read_request_until(stream, std::time::Instant::now() + REQUEST_DEADLINE)
}

/// One read, refused once the deadline has passed. A read already blocked is still bounded by the
/// per-read timeout, so the worst case is the deadline plus one read timeout.
fn read_chunk<S: Read>(stream: &mut S, tmp: &mut [u8], deadline: std::time::Instant) -> Result<usize, (u16, String)> {
    if std::time::Instant::now() >= deadline {
        return Err((408, "request timeout".into()));
    }
    stream.read(tmp).map_err(|e| (400, e.to_string()))
}

pub(super) fn read_request_until<S: Read>(stream: &mut S, deadline: std::time::Instant) -> Result<Req, (u16, String)> {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    loop {
        let n = read_chunk(stream, &mut tmp, deadline)?;
        if n == 0 {
            return Err((400, "connection closed".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
        let mut hs = [httparse::EMPTY_HEADER; 64];
        let mut r = httparse::Request::new(&mut hs);
        match r.parse(&buf) {
            Ok(httparse::Status::Complete(head)) => {
                let method = r.method.unwrap_or("").to_string();
                let target = r.path.unwrap_or("/").to_string();
                let headers: HashMap<String, String> = r
                    .headers
                    .iter()
                    .map(|h| (h.name.to_ascii_lowercase(), String::from_utf8_lossy(h.value).trim().to_string()))
                    .collect();
                let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                if len > MAX_BODY {
                    return Err((413, "body too large".into()));
                }
                let mut body = buf[head..].to_vec();
                while body.len() < len {
                    let n = read_chunk(stream, &mut tmp, deadline)?;
                    if n == 0 {
                        return Err((400, "body cut short".into()));
                    }
                    body.extend_from_slice(&tmp[..n]);
                }
                body.truncate(len);
                let (path, query) = match target.split_once('?') {
                    Some((p, q)) => (pct_decode(p), parse_query(q)),
                    None => (pct_decode(&target), HashMap::new()),
                };
                return Ok(Req { method, path, query, body });
            }
            Ok(httparse::Status::Partial) => {
                if buf.len() > MAX_HEAD {
                    return Err((431, "headers too large".into()));
                }
            }
            Err(e) => return Err((400, e.to_string())),
        }
    }
}

pub(super) fn write_response<S: Write>(stream: &mut S, r: &Resp) {
    let reason = match r.status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    };
    let mut head = format!("HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n", r.status, r.ctype, r.body.len());
    head.push_str("X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n");
    for (k, v) in &r.headers {
        // перевод строки в значении разрезал бы ответ на два: убираем всегда
        head.push_str(&format!("{}: {}\r\n", k.replace(['\r', '\n'], ""), v.replace(['\r', '\n'], "")));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&r.body);
}

