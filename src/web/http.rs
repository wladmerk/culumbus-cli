//! HTTP: разбор запроса, ответ, кодирование адресов.

use super::*;

pub(crate) struct Req {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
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
    pub(super) fn text(status: u16, ctype: &'static str, body: &str) -> Resp {
        Resp { status, ctype, body: body.as_bytes().to_vec(), headers: vec![] }
    }
    pub(super) fn redirect(to: &str, cookie: Option<String>) -> Resp {
        let mut h = vec![("Location".to_string(), to.to_string())];
        if let Some(c) = cookie {
            h.push(("Set-Cookie".into(), c));
        }
        Resp { status: 302, ctype: "text/plain", body: vec![], headers: h }
    }
}

pub(super) fn err(status: u16, msg: &str) -> Resp {
    Resp::json(status, json!({"ok": false, "error": msg}))
}

pub(super) fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() + 0 && b.len() >= i + 3 => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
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

pub(super) fn read_request<S: Read>(stream: &mut S) -> Result<Req, (u16, String)> {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    loop {
        let n = stream.read(&mut tmp).map_err(|e| (400, e.to_string()))?;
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
                    let n = stream.read(&mut tmp).map_err(|e| (400, e.to_string()))?;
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
                return Ok(Req { method, path, query, headers, body });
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

pub(super) fn write_response<S: Write>(stream: &mut S, r: &Resp, is_page: bool) {
    let reason = match r.status {
        200 => "OK",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        421 => "Misdirected Request",
        _ => "Error",
    };
    let mut head = format!("HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n", r.status, r.ctype, r.body.len());
    head.push_str("X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n");
    if is_page {
        head.push_str("Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'\r\n");
    }
    for (k, v) in &r.headers {
        // перевод строки в значении разрезал бы ответ на два: убираем всегда
        head.push_str(&format!("{}: {}\r\n", k.replace(['\r', '\n'], ""), v.replace(['\r', '\n'], "")));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&r.body);
}

/// Путь для `Location`: `/` остаётся, остальное кодируется (в раскодированном пути могут быть переводы строк).
pub(super) fn pct_encode_path(s: &str) -> String {
    s.split('/').map(pct_encode).collect::<Vec<_>>().join("/")
}

pub(super) fn pct_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

