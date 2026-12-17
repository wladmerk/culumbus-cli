//! Тесты веб-интерфейса.

use super::*;

fn ctx(dir: &std::path::Path) -> (Arc<Ctx>, mpsc::Receiver<Msg>) {
    let (tx, rx) = mpsc::channel();
    std::fs::create_dir_all(dir).unwrap();
    (Arc::new(Ctx {
        shared: daemon::new_shared(),
        live: Arc::new(Live::default()),
        tx,
        token: "t".repeat(64),
        db: dir.join("state.db"),
        dir: dir.to_path_buf(),
        hosts: allowed_hosts("my-server.tail1234.ts.net"),
        tree: Default::default(),
        data: dir.join("data"),
        oauth: Default::default(),
        login_result: Default::default(),
        login_seq: Default::default(),
    }), rx)
}

fn req(method: &str, path: &str, headers: &[(&str, &str)]) -> Req {
    let (p, q) = match path.split_once('?') {
        Some((p, q)) => (p.to_string(), parse_query(q)),
        None => (path.to_string(), HashMap::new()),
    };
    let mut h: HashMap<String, String> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    h.entry("host".into()).or_insert("127.0.0.1:8484".into());
    Req { method: method.into(), path: p, query: q, headers: h, body: vec![] }
}

#[test]
fn helpers() {
    assert_eq!(pct_decode("a%20b+c%D0%B6%"), "a b cж%");
    assert_eq!(parse_query("a=1&b=x%2Fy&c").get("b").map(String::as_str), Some("x/y"));
    assert_eq!(host_name("127.0.0.1:8484"), "127.0.0.1");
    assert_eq!(host_name("[::1]:8484"), "::1");
    assert_eq!(host_name("my.ts.net"), "my.ts.net");
    assert!(ct_eq("abc", "abc") && !ct_eq("abc", "abd") && !ct_eq("abc", "ab"));
    assert!(allowed_hosts("A.ts.net:443, b").contains(&"a.ts.net".to_string()));
}

#[test]
fn access_rules() {
    let d = std::env::temp_dir().join(format!("culumbus-web-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    let tok = c.token.clone();
    // чужое имя хоста (DNS rebinding): отказ
    let (r, _) = handle(&c, &req("GET", "/", &[("host", "evil.example.com")]));
    assert_eq!(r.status, 421);
    // имя из ui-hosts разрешено (но токен всё равно нужен)
    let (r, _) = handle(&c, &req("GET", "/api/status", &[("host", "my-server.tail1234.ts.net")]));
    assert_eq!(r.status, 401);
    // без токена: страница и API закрыты, статика открыта
    assert_eq!(handle(&c, &req("GET", "/", &[])).0.status, 401);
    assert_eq!(handle(&c, &req("GET", "/api/status", &[])).0.status, 401);
    assert_eq!(handle(&c, &req("GET", "/app.js", &[])).0.status, 200);
    // неверный токен в адресе не даёт cookie
    assert_eq!(handle(&c, &req("GET", "/?token=nope", &[])).0.status, 401);
    // верный токен: cookie и перенаправление без токена
    let (r, _) = handle(&c, &req("GET", &format!("/?token={tok}"), &[]));
    assert_eq!(r.status, 302);
    let cookie = r.headers.iter().find(|(k, _)| k == "Set-Cookie").unwrap().1.clone();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    assert!(r.headers.iter().any(|(k, v)| k == "Location" && v == "/"));
    // с cookie страница открыта
    let ck = format!("culumbus={tok}");
    let (r, page) = handle(&c, &req("GET", "/", &[("cookie", &ck)]));
    assert_eq!((r.status, page), (200, true));
    // API: GET с токеном работает, POST без заголовка X-Culumbus отклоняется, с чужим Origin тоже
    assert_eq!(handle(&c, &req("GET", "/api/log", &[("cookie", &ck)])).0.status, 200);
    assert_eq!(handle(&c, &req("POST", "/api/pause", &[("cookie", &ck)])).0.status, 403);
    let evil = [("cookie", ck.as_str()), ("x-culumbus", "1"), ("origin", "http://evil.example.com")];
    assert_eq!(handle(&c, &req("POST", "/api/pause", &evil)).0.status, 403);
    let good = [("cookie", ck.as_str()), ("x-culumbus", "1"), ("origin", "http://127.0.0.1:8484")];
    assert_eq!(handle(&c, &req("POST", "/api/resume", &good)).0.status, 200);
    // заголовок Authorization: Bearer тоже годится
    let bearer = format!("Bearer {tok}");
    assert_eq!(handle(&c, &req("GET", "/api/log", &[("authorization", &bearer)])).0.status, 200);
    assert_eq!(handle(&c, &req("GET", "/api/nope", &[("cookie", &ck)])).0.status, 404);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn status_and_settings_api() {
    let d = std::env::temp_dir().join(format!("culumbus-web2-l89-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    let ck = format!("culumbus={}", c.token);
    let hdr = [("cookie", ck.as_str()), ("x-culumbus", "1")];
    let (r, _) = handle(&c, &req("GET", "/api/status", &hdr));
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!((r.status, v["ok"].as_bool()), (200, Some(true)));
    assert_eq!((v["paused"].as_bool(), v["account"]["signed_in"].as_bool()), (Some(false), Some(false)));
    assert_eq!(v["account"]["client_builtin"].as_bool(), Some(crate::auth::builtin_client().is_some()));
    assert_eq!(v["account"]["client"].as_bool(), Some(crate::auth::builtin_client().is_some()));
    assert_eq!(v["totals"]["links"], 0);
    // настройки: чтение, запись, отказ на неверное значение
    let (r, _) = handle(&c, &req("GET", "/api/settings", &hdr));
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["settings"]["conflict"]["value"], "cloud");
    let mut set = req("POST", "/api/settings", &hdr);
    set.body = br#"{"key":"conflict","value":"local"}"#.to_vec();
    assert_eq!(handle(&c, &set).0.status, 200);
    set.body = br#"{"key":"conflict","value":"both"}"#.to_vec();
    assert_eq!(handle(&c, &set).0.status, 400);
    let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
    assert_eq!(config::get(&conn, "conflict").unwrap(), "local");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn status_accounts_have_root_links_and_paused() {
    let d = std::env::temp_dir().join(format!("culumbus-web9-l116-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    fixture(&c);
    let ck = format!("culumbus={}", c.token);
    let hdr = [("cookie", ck.as_str()), ("x-culumbus", "1")];
    let (r, _) = handle(&c, &req("GET", "/api/status", &hdr));
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    let a = &v["accounts"][0];
    assert!(a["root"].is_string());
    assert_eq!(a["links"], 1);
    assert_eq!(a["paused"].as_bool(), Some(false));
    // A second account without links must show 0 links (the count filters by account_id).
    {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        config::ensure_account(&conn, "second@x.test").unwrap();
    }
    let (r, _) = handle(&c, &req("GET", "/api/status", &hdr));
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["accounts"][0]["links"], 1);
    assert_eq!(v["accounts"][1]["email"], "second@x.test");
    assert_eq!(v["accounts"][1]["links"], 0);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn pause_per_account() {
    let d = std::env::temp_dir().join(format!("culumbus-web12-l142-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    fixture(&c);
    {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        config::ensure_account(&conn, "second@x.test").unwrap();
    }
    let (status, v) = call(&c, "POST", "/api/pause", r#"{"account": 2}"#);
    assert_eq!(status, 200);
    assert_eq!(v["paused"], true);
    assert_eq!(v["account"], 2);
    let (_, st) = call(&c, "GET", "/api/status", "");
    assert_eq!(st["accounts"][1]["paused"], true);
    assert_eq!(st["accounts"][0]["paused"], false);
    let (status, v) = call(&c, "POST", "/api/resume", r#"{"account": 2}"#);
    assert_eq!(status, 200);
    assert_eq!(v["paused"], false);
    let (_, st) = call(&c, "GET", "/api/status", "");
    assert_eq!(st["accounts"][1]["paused"], false);
    // Unknown account is refused.
    let (status, _) = call(&c, "POST", "/api/pause", r#"{"account": 99}"#);
    assert_eq!(status, 400);
    // Wrong type of `account` is refused, not read as "no account".
    let (status, _) = call(&c, "POST", "/api/pause", r#"{"account": true}"#);
    assert_eq!(status, 400);
    assert!(!c.live.is_paused());
    // Broken JSON is refused and must not turn into a global pause.
    let (status, _) = call(&c, "POST", "/api/pause", r#"{"account": 2"#);
    assert_eq!(status, 400);
    assert!(!c.live.is_paused());
    let (_, st) = call(&c, "GET", "/api/status", "");
    assert_eq!(st["accounts"][0]["paused"], false);
    assert_eq!(st["accounts"][1]["paused"], false);
    // A pause of account 2 does not set the global pause.
    let (_, _) = call(&c, "POST", "/api/pause", r#"{"account": 2}"#);
    assert!(!c.live.is_paused());
    let (_, st) = call(&c, "GET", "/api/status", "");
    assert_eq!(st["accounts"][1]["paused"], true);
    let (_, _) = call(&c, "POST", "/api/resume", r#"{"account": 2}"#);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn settings_root_per_account() {
    let d = std::env::temp_dir().join(format!("culumbus-web10-l186-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    fixture(&c);
    let second = {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        let id = config::ensure_account(&conn, "second@x.test").unwrap();
        config::set_root_for(&conn, id, "/tmp/culumbus-web10-second").unwrap();
        id
    };
    let ck = format!("culumbus={}", c.token);
    let hdr = [("cookie", ck.as_str()), ("x-culumbus", "1")];
    // Without the parameter the global root is returned, as before.
    let (r, _) = handle(&c, &req("GET", "/api/settings", &hdr));
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
    assert_eq!(v["settings"]["root"]["value"], config::get(&conn, "root").unwrap());
    // With ?account=N the root of that account is returned.
    let (r, _) = handle(&c, &req("GET", "/api/settings?account=1", &hdr));
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
    assert_eq!(v["settings"]["root"]["value"], config::root_for(&conn, 1).unwrap());
    let (r, _) = handle(&c, &req("GET", &format!("/api/settings?account={second}"), &hdr));
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["settings"]["root"]["value"], "/tmp/culumbus-web10-second");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn several_accounts_need_an_account_argument() {
    let d = std::env::temp_dir().join(format!("culumbus-web11-l215-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    fixture(&c);
    {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        config::ensure_account(&conn, "second@x.test").unwrap();
    }
    // Two accounts and no `account` argument: the request is refused.
    let (status, v) = call(&c, "GET", "/api/tree?path=", "");
    assert_eq!(status, 400);
    assert!(!v["error"].as_str().unwrap_or("").is_empty());
    // Unknown account number.
    let (status, _) = call(&c, "GET", "/api/settings?account=99", "");
    assert_eq!(status, 400);
    // Empty account value counts as not given.
    let (status, _) = call(&c, "GET", "/api/settings?account=", "");
    assert_eq!(status, 400);
    // Existing account number is accepted.
    let (status, _) = call(&c, "GET", "/api/settings?account=1", "");
    assert_eq!(status, 200);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn settings_root_needs_account_with_several() {
    let d = std::env::temp_dir().join(format!("culumbus-web13-l240-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    fixture(&c);
    // One account: no `account` needed, the value is stored for it.
    let (status, _) = call(&c, "POST", "/api/settings", r#"{"key":"root","value":"/tmp/culumbus-web13-x/R"}"#);
    assert_eq!(status, 200);
    let (_, v) = call(&c, "GET", "/api/settings?account=1", "");
    assert_eq!(v["settings"]["root"]["value"], "/tmp/culumbus-web13-x/R");
    // Relative path is refused.
    let (status, _) = call(&c, "POST", "/api/settings", r#"{"key":"root","value":"rel/path"}"#);
    assert_eq!(status, 400);
    // Two accounts: without `account` the write is refused, with it the write goes to that account.
    let second = {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        config::ensure_account(&conn, "second@x.test").unwrap()
    };
    let (status, _) = call(&c, "POST", "/api/settings", r#"{"key":"root","value":"/tmp/culumbus-web13-y"}"#);
    assert_eq!(status, 400);
    let (status, _) = call(&c, "POST", "/api/settings", &format!(r#"{{"key":"root","value":"/tmp/culumbus-web13-y","account":{second}}}"#));
    assert_eq!(status, 200);
    let (_, v) = call(&c, "GET", &format!("/api/settings?account={second}"), "");
    assert_eq!(v["settings"]["root"]["value"], "/tmp/culumbus-web13-y");
    let _ = std::fs::remove_dir_all(&d);
}

/// Тестовый Drive: R/{A/{a1, B/{b1}}, C/{c1}}; связь на A.
fn fixture(c: &Ctx) {
    let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
    cache::ensure(&conn).unwrap();
    let rows = [
        ("A", "A", crate::drive::FOLDER, "R", None::<i64>),
        ("a1", "a1.txt", "text/plain", "A", Some(100)),
        ("B", "B", crate::drive::FOLDER, "A", None),
        ("b1", "b1.txt", "text/plain", "B", Some(50)),
        ("C", "c folder", crate::drive::FOLDER, "R", None),
        ("c1", "c1.txt", "text/plain", "C", Some(7)),
    ];
    for (id, name, mime, parent, size) in rows {
        conn.execute(
            "INSERT INTO drive_cache(id,name,mime,parent,modified_ms,version,md5,size) VALUES(?1,?2,?3,?4,1,1,NULL,?5)",
            rusqlite::params![id, name, mime, parent, size],
        )
        .unwrap();
    }
    config::put_raw(&conn, "drive_root", "R").unwrap();
    config::ensure_account(&conn, "t@example.com").unwrap();
    config::add_link(&conn, 1, "A", "/tmp/culumbus-fixture/A").unwrap();
}

fn call(c: &Arc<Ctx>, method: &str, path: &str, body: &str) -> (u16, Value) {
    let ck = format!("culumbus={}", c.token);
    let mut r = req(method, path, &[("cookie", &ck), ("x-culumbus", "1")]);
    r.body = body.as_bytes().to_vec();
    let (resp, _) = handle(c, &r);
    (resp.status, serde_json::from_slice(&resp.body).unwrap_or(Value::Null))
}

#[test]
fn tree_and_link_api() {
    let d = std::env::temp_dir().join(format!("culumbus-web4-l299-{}", std::process::id()));
    let (c, rx) = ctx(&d);
    // без входа дерева нет: понятная ошибка, загрузку не запускаем
    assert_eq!(call(&c, "GET", "/api/tree", "").0, 400);
    assert!(rx.try_recv().is_err());
    config::ensure_account(&state::open_db(&d.join("state.db").to_string_lossy()).unwrap(), "t@example.com").unwrap();
    // пока список Drive не загружен: понятная ошибка
    assert_eq!(call(&c, "GET", "/api/tree", "").0, 503);
    match rx.try_recv() {
        Ok(Msg::Sync(o, _)) => assert!(o.only.is_none() && !o.dry_run, "запрос дерева запускает загрузку списка Drive"),
        _ => panic!("ожидался Sync"),
    }
    fixture(&c);
    let (st, v) = call(&c, "GET", "/api/tree", "");
    assert_eq!(v["loading"], false, "кеш загружен: дерево окончательное");
    assert_eq!(st, 200);
    let kids = v["children"].as_array().unwrap();
    assert_eq!(kids.iter().map(|k| k["name"].as_str().unwrap()).collect::<Vec<_>>(), ["A", "c folder"], "только папки, по имени");
    let a = &kids[0];
    assert_eq!((a["state"].as_str(), a["link_root"].as_bool(), a["files"].as_i64(), a["size"].as_i64()), (Some("synced"), Some(true), Some(2), Some(150)));
    assert_eq!(a["local"], "/tmp/culumbus-fixture/A");
    assert_eq!((kids[1]["state"].as_str(), kids[1]["size"].as_i64()), (Some("none"), Some(7)));
    // подпапка внутри связи наследует состояние, локальный путь строится от связи
    let (_, v) = call(&c, "GET", "/api/tree?path=A", "");
    let b = &v["children"][0];
    assert_eq!((b["name"].as_str(), b["state"].as_str(), b["local"].as_str()), (Some("B"), Some("synced"), Some("/tmp/culumbus-fixture/A/B")));
    assert_eq!(call(&c, "GET", "/api/tree?path=nope", "").0, 404);
    assert_eq!(v["children"][0]["has_files"], true, "в папке B есть файл");
    // файлы папки: по `files=1`; файл внутри связи исключается и возвращается
    let (_, v) = call(&c, "GET", "/api/tree?path=A&files=1", "");
    let a1 = v["children"].as_array().unwrap().iter().find(|k| k["name"] == "a1.txt").expect("файл виден");
    assert_eq!((a1["folder"].as_bool(), a1["state"].as_str()), (Some(false), Some("synced")));
    assert_eq!(call(&c, "POST", "/api/exclude", r#"{"drive_path":"A/a1.txt"}"#).0, 200);
    let (_, v) = call(&c, "GET", "/api/tree?path=A&files=1", "");
    let a1 = v["children"].as_array().unwrap().iter().find(|k| k["name"] == "a1.txt").unwrap();
    assert_eq!((a1["state"].as_str(), a1["exclusion_root"].as_bool()), (Some("excluded"), Some(true)));
    assert_eq!(call(&c, "POST", "/api/include", r#"{"drive_path":"A/a1.txt"}"#).0, 200);
    let _ = rx.try_recv();
    let (_, v) = call(&c, "GET", "/api/tree?path=c%20folder&files=1", "");
    assert_eq!(v["children"][0]["state"], "none", "файлы папки вне связей не выбраны");
    // отметка файла вне связей: нужна корневая папка, потом создаётся связь «отмеченные файлы» для его папки
    assert_eq!(call(&c, "POST", "/api/files/select", r#"{"drive_path":"c folder/c1.txt","on":true}"#).0, 400, "корень не задан");
    let root = d.join("root");
    {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        config::put_raw(&conn, "root", &root.to_string_lossy()).unwrap();
    }
    assert_eq!(call(&c, "POST", "/api/files/select", r#"{"drive_path":"c folder","on":true}"#).0, 400, "папка, не файл");
    let (st, v) = call(&c, "POST", "/api/files/select", r#"{"drive_path":"c folder/c1.txt","on":true}"#);
    assert_eq!((st, v["picked"].as_bool()), (200, Some(true)), "{v}");
    assert!(root.join("c folder").is_dir(), "локальная папка создана");
    let (_, v) = call(&c, "GET", "/api/tree?path=c%20folder&files=1", "");
    assert_eq!((v["children"][0]["state"].as_str(), v["children"][0]["pick"].as_bool()), (Some("synced"), Some(true)));
    let (_, v) = call(&c, "GET", "/api/tree", "");
    let cf = v["children"].as_array().unwrap().iter().find(|k| k["name"] == "c folder").unwrap();
    assert_eq!((cf["state"].as_str(), cf["picked"].as_i64(), cf["contains_links"].as_bool()), (Some("partial"), Some(1), Some(true)));
    let (_, v) = call(&c, "GET", "/api/status", "");
    let row = v["links_list"].as_array().unwrap().iter().find(|l| l["drive_path"] == "c folder").unwrap();
    assert_eq!((row["files_only"].as_bool(), row["picked"].as_i64()), (Some(true), Some(1)));
    assert_eq!(call(&c, "POST", "/api/links", r#"{"drive_path":"c folder"}"#).0, 400, "обычная связь не накроет отмеченные файлы");
    // снять отметку: связь исчезает вместе с последней отметкой, файлы остаются где были
    let (st, v) = call(&c, "POST", "/api/files/select", r#"{"drive_path":"c folder/c1.txt","on":false}"#);
    assert_eq!((st, v["link_removed"].as_bool()), (200, Some(true)), "{v}");
    let (_, v) = call(&c, "GET", "/api/tree?path=c%20folder&files=1", "");
    assert_eq!(v["children"][0]["state"], "none");
    // «отметить все» и «снять все»
    let (st, v) = call(&c, "POST", "/api/files/select-all", r#"{"folder":"c folder","on":true}"#);
    assert_eq!((st, v["picked"].as_i64()), (200, Some(1)), "{v}");
    assert_eq!(call(&c, "POST", "/api/files/select-all", r#"{"folder":"c folder","on":false}"#).0, 200);
    assert_eq!(call(&c, "POST", "/api/files/select-all", r#"{"folder":"c folder","on":false}"#).0, 400, "уже снято");
    // файл внутри обычной связи идёт по пути исключений
    let (st, _) = call(&c, "POST", "/api/files/select", r#"{"drive_path":"A/a1.txt","on":false}"#);
    assert_eq!(st, 200);
    assert_eq!(call(&c, "POST", "/api/files/select", r#"{"drive_path":"A/a1.txt","on":true}"#).0, 200);
    while rx.try_recv().is_ok() {}
    {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        config::put_raw(&conn, "root", "").unwrap(); // дальше тест исходит из незаданного корня
    }
    // исключение: подпапка исключена, связь частичная, файлы со статусом исключено
    let (st, v) = call(&c, "POST", "/api/exclude", r#"{"drive_path":"A/B"}"#);
    assert_eq!((st, v["excluded"].as_str()), (200, Some("B")));
    let (_, v) = call(&c, "GET", "/api/tree", "");
    assert_eq!((v["children"][0]["state"].as_str(), v["children"][0]["excluded_count"].as_i64()), (Some("partial"), Some(1)));
    let (_, v) = call(&c, "GET", "/api/tree?path=A", "");
    assert_eq!((v["children"][0]["state"].as_str(), v["children"][0]["exclusion_root"].as_bool()), (Some("excluded"), Some(true)));
    assert_eq!(call(&c, "POST", "/api/exclude", r#"{"drive_path":"A/B"}"#).0, 400, "повторно нельзя");
    assert_eq!(call(&c, "POST", "/api/exclude", r#"{"drive_path":"C"}"#).0, 400, "вне связей нельзя");
    assert_eq!(call(&c, "POST", "/api/exclude", r#"{"drive_path":"A/nope"}"#).0, 400, "несуществующий путь");
    // include: снимает исключение и ставит проход в очередь
    let (st, v) = call(&c, "POST", "/api/include", r#"{"drive_path":"A/B"}"#);
    assert_eq!((st, v["queued"].as_bool()), (200, Some(true)));
    match rx.try_recv() {
        Ok(Msg::Sync(o, _)) => assert_eq!(o.only.as_deref(), Some("A")),
        _ => panic!("ожидался Sync"),
    }
    assert_eq!(call(&c, "POST", "/api/include", r#"{"drive_path":"A/B"}"#).0, 400, "уже не исключена");
    // добавление связи: корень не задан, а папку не выбрали
    let (st, v) = call(&c, "POST", "/api/links", r#"{"drive_path":"c folder"}"#);
    assert_eq!(st, 400);
    assert!(v["error"].as_str().unwrap().contains("root"), "{v}");
    // свой путь, пересечения отвергаются, несуществующая папка Drive тоже
    let own = d.join("own-c");
    let body = format!(r#"{{"drive_path":"c folder","local_dir":"{}"}}"#, own.display());
    let (st, v) = call(&c, "POST", "/api/links", &body);
    assert_eq!((st, v["queued"].as_bool()), (200, Some(true)), "{v}");
    assert!(own.is_dir(), "локальная папка создана");
    assert_eq!(call(&c, "POST", "/api/links", &body).0, 400, "повтор: пересечение");
    assert_eq!(call(&c, "POST", "/api/links", r#"{"drive_path":"nope","local_dir":"/tmp/x"}"#).0, 400);
    assert_eq!(call(&c, "POST", "/api/links", r#"{"drive_path":"A/B","local_dir":"/tmp/culumbus-x/B"}"#).0, 400, "внутри связи A");
    // убрать связь
    let (st, v) = call(&c, "POST", "/api/links/remove", r#"{"drive_path":"c folder"}"#);
    assert_eq!((st, v["removed"].as_str()), (200, Some("c folder")));
    assert_eq!(call(&c, "POST", "/api/links/remove", r#"{"drive_path":"c folder"}"#).0, 404);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn tree_reports_first_listing_in_progress() {
    let d = std::env::temp_dir().join(format!("culumbus-web11-l418-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let (c, _rx) = ctx(&d);
    let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
    config::ensure_account(&conn, "t@example.com").unwrap();
    // drive_root is known (set at the start of a pass) but the list is not loaded yet: empty AND loading
    config::put_raw(&conn, "drive_root.1", "R").unwrap();
    let (st, v) = call(&c, "GET", "/api/tree?account=1", "");
    assert_eq!(st, 200, "{v}");
    assert_eq!((v["children"].as_array().map(|a| a.len()), v["loading"].as_bool()), (Some(0), Some(true)), "{v}");
    // a token means the list was loaded once: an empty root is final now
    conn.execute("UPDATE accounts SET page_token='5' WHERE id=1", []).unwrap();
    let (_, v) = call(&c, "GET", "/api/tree?account=1", "");
    assert_eq!(v["loading"], false, "{v}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn journal_clear_live_and_fs_api() {
    let d = std::env::temp_dir().join(format!("culumbus-web6-l437-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let (c, _rx) = ctx(&d);
    let mut conn = state::open_db(&c.db.to_string_lossy()).unwrap();
    events::add_many(
        &mut conn,
        &[
            events::Ev::new(1, "A", "download", "a", "", "ok"),
            events::Ev::new(2, "A", "conflict", "b", "", "warn"),
            events::Ev::new(3, "A", "error", "c", "boom", "error"),
        ],
    )
    .unwrap();
    let (_, v) = call(&c, "GET", "/api/log?limit=10", "");
    let top = v["events"][0]["id"].as_i64().unwrap();
    assert_eq!(call(&c, "GET", &format!("/api/log?after={top}"), "").1["events"].as_array().unwrap().len(), 0);
    events::add_many(&mut conn, &[events::Ev::new(4, "A", "upload", "d", "", "ok")]).unwrap();
    assert_eq!(call(&c, "GET", &format!("/api/log?after={top}"), "").1["events"].as_array().unwrap().len(), 1, "живое обновление");
    assert_eq!(call(&c, "GET", "/api/log?problems=1&since=3", "").1["events"].as_array().unwrap().len(), 1, "свежие проблемы");
    assert_eq!(call(&c, "GET", "/api/log?problems=1&since=9", "").1["events"].as_array().unwrap().len(), 0, "старые не показываются");
    assert_eq!(call(&c, "POST", "/api/log/clear", r#"{"problems":true}"#).1["cleared"], 2);
    assert_eq!(call(&c, "POST", "/api/log/clear", r#"{"kind":"download"}"#).1["cleared"], 1);
    assert_eq!(call(&c, "POST", "/api/log/clear", "{}").1["cleared"], 1);
    assert_eq!(call(&c, "GET", "/api/log", "").1["events"].as_array().unwrap().len(), 0);
    assert_eq!(call(&c, "POST", "/api/conflicts/clear", "").1["removed"], 0, "копий нет");

    // конфликты, ждущие решения
    config::ensure_account(&conn, "t@example.com").unwrap();
    config::add_link(&conn, 1, "A", "/tmp/culumbus-web6-link/A").unwrap();
    let lid = config::links(&conn).unwrap()[0].id;
    crate::pending::upsert(&conn, lid, "dir/f.txt", "LocalEditCloudEdit", 100, None, None).unwrap();
    let (_, v) = call(&c, "GET", "/api/conflicts", "");
    assert_eq!(v["pending"].as_array().unwrap().len(), 1);
    assert_eq!(v["pending"][0]["drive_path"], "A/dir/f.txt");
    assert_eq!(call(&c, "GET", "/api/status", "").1["pending_conflicts"], 1);
    assert_eq!(call(&c, "POST", "/api/conflicts/resolve", r#"{"drive_path":"A/dir/f.txt","choice":"nope"}"#).0, 400);
    assert_eq!(call(&c, "POST", "/api/conflicts/resolve", r#"{"drive_path":"A/none","choice":"cloud"}"#).0, 404);
    let (st, v) = call(&c, "POST", "/api/conflicts/resolve", r#"{"drive_path":"A/dir/f.txt","choice":"local"}"#);
    assert_eq!((st, v["queued"].as_bool()), (200, Some(true)));
    assert_eq!(crate::pending::choice(&conn, lid, "dir/f.txt").as_deref(), Some("local"));
    assert!(matches!(_rx.try_recv(), Ok(Msg::Sync(..))), "решение запускает проход");

    // восстановление сохранённой копии
    let cdir = c.data.join("conflicts/conflict-100");
    let target = d.join("restore/dir/f.txt");
    std::fs::create_dir_all(cdir.join("cloud/dir")).unwrap();
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(cdir.join("cloud/dir/f.txt"), "old").unwrap();
    std::fs::write(&target, "current").unwrap();
    let (_, v) = call(&c, "GET", "/api/conflicts", "");
    assert_eq!(v["copies"][0]["restorable"], false, "без записи о месте восстановить нельзя");
    assert_eq!(call(&c, "POST", "/api/conflicts/restore", r#"{"ts":100,"side":"cloud","path":"dir/f.txt"}"#).0, 409);
    crate::sync::record_dest(&cdir, "cloud", "dir/f.txt", &target);
    assert_eq!(call(&c, "GET", "/api/conflicts", "").1["copies"][0]["restorable"], true);
    assert_eq!(call(&c, "POST", "/api/conflicts/restore", r#"{"ts":100,"side":"cloud","path":"../x"}"#).0, 400);
    assert_eq!(call(&c, "POST", "/api/open-url", r#"{"url":"file:///etc/passwd"}"#).0, 502, "только http и https");
    assert_eq!(call(&c, "POST", "/api/report/save", r#"{"text":" "}"#).0, 400);
    let (st, v) = call(&c, "POST", "/api/conflicts/restore", r#"{"ts":100,"side":"cloud","path":"dir/f.txt"}"#);
    assert_eq!(st, 200, "{v}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
    assert_eq!(std::fs::read_to_string(v["previous_saved"].as_str().unwrap()).unwrap(), "current", "текущий файл сохранён");
    assert!(!cdir.join("cloud/dir/f.txt").exists());
    assert_eq!(call(&c, "POST", "/api/conflicts/restore", r#"{"ts":100,"side":"cloud","path":"dir/f.txt"}"#).0, 404);

    // отчёт о проблеме
    let (st, v) = call(&c, "POST", "/api/report", r#"{"note":"не качается файл","title":"","with_paths":false}"#);
    assert_eq!(st, 200);
    assert!(v["body"].as_str().unwrap().contains("не качается файл"));
    assert!(v["url"].as_str().unwrap().starts_with("https://github.com/wladmerk/culumbus/issues/new?title="));

    // обзор папок
    let base = d.join("fs");
    std::fs::create_dir_all(base.join("alpha/inner")).unwrap();
    std::fs::create_dir_all(base.join(".hidden")).unwrap();
    std::fs::write(base.join("file.txt"), "x").unwrap();
    let enc = pct_encode(&base.to_string_lossy());
    let (st, v) = call(&c, "GET", &format!("/api/fs?path={enc}"), "");
    assert_eq!(st, 200);
    let names: Vec<&str> = v["dirs"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["alpha"], "только папки, скрытые не показываются");
    let (_, v) = call(&c, "GET", &format!("/api/fs?path={enc}&hidden=1"), "");
    assert_eq!(v["dirs"].as_array().unwrap().len(), 2);
    assert_eq!(call(&c, "GET", &format!("/api/fs?path={}", pct_encode(&base.join("file.txt").to_string_lossy())), "").0, 400, "файл не папка");
    assert_eq!(call(&c, "GET", "/api/fs?path=%2Fnope%2Fnothing", "").0, 404);
    let body = format!(r#"{{"path":{},"name":"new one"}}"#, serde_json::to_string(&base.to_string_lossy()).unwrap());
    assert_eq!(call(&c, "POST", "/api/fs/mkdir", &body).0, 200);
    assert!(base.join("new one").is_dir());
    let bad = format!(r#"{{"path":{},"name":"a/b"}}"#, serde_json::to_string(&base.to_string_lossy()).unwrap());
    assert_eq!(call(&c, "POST", "/api/fs/mkdir", &bad).0, 400);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn ignore_and_conflict_api() {
    let d = std::env::temp_dir().join(format!("culumbus-web5-l531-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let (c, _rx) = ctx(&d);
    let (st, v) = call(&c, "GET", "/api/ignore", "");
    assert_eq!((st, v["defaults_on"].as_bool(), v["rules"].as_array().map(|a| a.len())), (200, Some(true), Some(0)));
    assert!(v["defaults"].as_array().unwrap().iter().any(|x| x == ".~lock.*#"));
    assert_eq!(call(&c, "POST", "/api/ignore", r#"{"pattern":"*.log"}"#).0, 200);
    assert_eq!(call(&c, "POST", "/api/ignore", r#"{"pattern":"*.log"}"#).0, 400, "дубль");
    assert_eq!(call(&c, "POST", "/api/ignore", r#"{"pattern":"{bad"}"#).0, 400, "неверный шаблон");
    let (_, v) = call(&c, "GET", "/api/ignore/check?path=docs%2Frun.log", "");
    assert_eq!((v["ignored"].as_bool(), v["rule"].as_str()), (Some(true), Some("*.log")));
    let (_, v) = call(&c, "GET", "/api/ignore/check?path=docs/.~lock.a.docx%23", "");
    assert_eq!(v["rule"], ".~lock.*#");
    let (_, v) = call(&c, "GET", "/api/ignore/check?path=docs/a.docx", "");
    assert_eq!(v["ignored"], false);
    assert_eq!(call(&c, "POST", "/api/ignore/remove", r#"{"pattern":"*.log"}"#).0, 200);
    assert_eq!(call(&c, "POST", "/api/ignore/remove", r#"{"pattern":"*.log"}"#).0, 404);
    // журнал: фильтр по нескольким видам
    let mut conn = state::open_db(&c.db.to_string_lossy()).unwrap();
    events::add_many(&mut conn, &[
        events::Ev::new(1, "A", "download", "a", "", "ok"),
        events::Ev::new(2, "A", "upload", "b", "", "ok"),
        events::Ev::new(3, "A", "error", "c", "boom", "error"),
    ]).unwrap();
    let (_, v) = call(&c, "GET", "/api/log?kind=download,upload&limit=10", "");
    assert_eq!(v["events"].as_array().unwrap().len(), 2);
    let (_, v) = call(&c, "GET", "/api/log?problems=1", "");
    assert_eq!(v["events"][0]["kind"], "error");
    // копии конфликтов: новые первыми, обе стороны
    let base = c.data.join("conflicts");
    for (stamp, side, name) in [(100, "local", "x/old.txt"), (200, "cloud", "new.txt")] {
        let p = base.join(format!("conflict-{stamp}")).join(side).join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "12345").unwrap();
    }
    let (_, v) = call(&c, "GET", "/api/conflicts", "");
    let copies = v["copies"].as_array().unwrap();
    assert_eq!(copies.len(), 2);
    assert_eq!((copies[0]["ts"].as_i64(), copies[0]["side"].as_str(), copies[0]["path"].as_str(), copies[0]["size"].as_i64()), (Some(200), Some("cloud"), Some("new.txt"), Some(5)));
    assert_eq!(copies[1]["path"], "x/old.txt");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn google_keys_and_login_api() {
    let d = std::env::temp_dir().join(format!("culumbus-web8-l576-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let (c, _rx) = ctx(&d);
    let (_, v) = call(&c, "GET", "/api/google", "");
    let builtin = crate::auth::builtin_client().is_some();
    assert_eq!((v["client"].as_bool(), v["signed_in"].as_bool()), (Some(builtin), Some(false)));
    assert_eq!(v["client_builtin"].as_bool(), Some(builtin));
    assert_eq!(v["client_file"].as_bool(), Some(false));
    // без ключей войти нельзя (со встроенным клиентом можно)
    assert_eq!(call(&c, "POST", "/api/google/login/start", "").0, if builtin { 200 } else { 400 });
    // битый client.json: не маскируется встроенным клиентом, показывается ошибка
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("client.json"), "{ not json").unwrap();
    let (_, v) = call(&c, "GET", "/api/google", "");
    assert_eq!((v["client"].as_bool(), v["client_builtin"].as_bool(), v["client_file"].as_bool()), (Some(false), Some(false), Some(true)), "{v}");
    assert!(v["client_error"].as_str().is_some_and(|e| !e.is_empty()) && v["client_hint"].is_null(), "{v}");
    assert_eq!(call(&c, "POST", "/api/google/login/start", "").0, 400);
    std::fs::remove_file(d.join("client.json")).unwrap();
    // клиент не того типа: понятное объяснение
    let (st, v) = call(&c, "POST", "/api/google/client", &json!({"json": r#"{"web":{"client_id":"a","client_secret":"b"}}"#}).to_string());
    assert_eq!(st, 400);
    assert!(v["error"].as_str().unwrap().contains("Desktop"), "{v}");
    assert_eq!(call(&c, "POST", "/api/google/client", &json!({"json": "not json"}).to_string()).0, 400);
    assert_eq!(call(&c, "POST", "/api/google/client", r#"{"client_id":"only-id"}"#).0, 400, "нужны оба поля");
    // файл целиком
    let file = r#"{"installed":{"client_id":"123-abc.apps.googleusercontent.com","client_secret":"GOCSPX-test","auth_uri":"https://accounts.google.com/o/oauth2/auth","token_uri":"https://oauth2.googleapis.com/token"}}"#;
    assert_eq!(call(&c, "POST", "/api/google/client", &json!({"json": file}).to_string()).0, 200);
    let p = d.join("client.json");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), file);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600, "секрет только для владельца");
    // ввод вручную тоже собирает корректный файл
    let (st, _) = call(&c, "POST", "/api/google/client", r#"{"client_id":"id2.apps.googleusercontent.com","client_secret":"sec2"}"#);
    assert_eq!(st, 200);
    let (_, v) = call(&c, "GET", "/api/google", "");
    assert_eq!(v["client"], true);
    assert!(v["client_hint"].as_str().unwrap().ends_with("content.com") && !v.to_string().contains("sec2"), "секрет не показываем: {v}");
    // начало входа: адрес Google с PKCE и state, возврат на порт интерфейса
    let (st, v) = call(&c, "POST", "/api/google/login/start", "");
    assert_eq!(st, 200);
    let url = v["url"].as_str().unwrap();
    // the port of the sign-in is temporary (chosen per attempt), so the address comes from the answer
    let redirect = v["redirect"].as_str().unwrap_or("").to_string();
    assert!(redirect.starts_with("http://127.0.0.1:") && redirect != "http://127.0.0.1:8484", "{redirect}");
    let enc_redirect = redirect.replace(':', "%3A").replace('/', "%2F");
    assert!(url.starts_with("https://accounts.google.com/") && url.contains("code_challenge_method=S256") && url.contains(&format!("redirect_uri={enc_redirect}&")), "{url}");
    assert!(url.contains("prompt=select_account%20consent"), "no body = add mode with the account chooser: {url}");
    let (st, v) = call(&c, "POST", "/api/google/login/start", &json!({"mode": "relogin"}).to_string());
    assert_eq!(st, 200);
    assert!(v["url"].as_str().unwrap().contains("prompt=consent") && !v["url"].as_str().unwrap().contains("select_account"), "{v}");
    assert_eq!(call(&c, "POST", "/api/google/login/start", &json!({"mode": "bogus"}).to_string()).0, 400);
    // non-string mode and unresolvable account are rejected, not silently turned into "add"
    let (st, v) = call(&c, "POST", "/api/google/login/start", &json!({"mode": 5}).to_string());
    assert_eq!((st, v["error"].as_str()), (400, Some("mode: string \"add\" or \"relogin\"")), "{v}");
    assert_eq!(call(&c, "POST", "/api/google/login/start", &json!({"mode": null}).to_string()).0, 400);
    let (st, v) = call(&c, "POST", "/api/google/login/start", &json!({"mode": "relogin", "account": 9}).to_string());
    assert_eq!(st, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("9"), "resolver text: {v}");
    assert_eq!(call(&c, "POST", "/api/google/login/start", &json!({"account": -1}).to_string()).0, 400);
    assert_eq!(call(&c, "POST", "/api/google/login/start", &json!({"account": {}}).to_string()).0, 400);
    assert_eq!(call(&c, "POST", "/api/google/login/start", &json!({"account": null}).to_string()).0, 200, "null account = none");
    assert_eq!(call(&c, "GET", "/api/google", "").1["login_result"], Value::Null, "starting clears the previous result");
    // ответ с чужим state отвергается (даже с верным адресом возврата)
    let (st, v) = call(&c, "POST", "/api/google/login/finish", &json!({"redirect_url": "http://127.0.0.1:8484/?code=abc&state=WRONG"}).to_string());
    assert_eq!(st, 400);
    assert!(v["error"].as_str().unwrap().contains("does not match"), "{v}");
    // после неудачи начатый вход сброшен: повторная попытка требует новой кнопки
    let (st, v) = call(&c, "POST", "/api/google/login/finish", &json!({"redirect_url": "?code=abc&state=x"}).to_string());
    assert_eq!(st, 400);
    assert!(v["error"].as_str().unwrap().contains("not started"), "{v}");
    // выход убирает токен
    std::fs::write(d.join("token.json"), "{}").unwrap();
    assert_eq!(call(&c, "GET", "/api/google", "").1["signed_in"], true);
    assert_eq!(call(&c, "POST", "/api/google/logout", "").0, 200);
    assert!(!d.join("token.json").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn redirect_parsing_and_callback() {
    assert_eq!(parse_redirect("http://127.0.0.1:8484/?code=4%2F0Ab&state=S&scope=x").unwrap(), ("4/0Ab".into(), "S".into()));
    assert_eq!(parse_redirect("?code=c&state=s#frag").unwrap(), ("c".into(), "s".into()));
    assert!(parse_redirect("http://127.0.0.1:8484/?error=access_denied&state=s").unwrap_err().contains("denied"));
    assert!(parse_redirect("http://127.0.0.1:8484/").unwrap_err().contains("no `code`"));
    assert!(parse_redirect("garbage").is_err());
    // callback без cookie: проверяет state; чужой state приводит на экран с ошибкой, не к входу
    let d = std::env::temp_dir().join(format!("culumbus-web7-l658-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    let (r, _) = handle(&c, &req("GET", "/?code=abc&state=nope", &[]));
    assert_eq!(r.status, 302);
    let loc = &r.headers.iter().find(|(k, _)| k == "Location").unwrap().1;
    assert!(loc.starts_with("/#/connect?error="), "{loc}");
    assert!(r.headers.iter().all(|(k, _)| k != "Set-Cookie"), "callback не выдаёт доступ к интерфейсу");
    let (r, _) = handle(&c, &req("GET", "/?error=access_denied", &[]));
    assert!(r.headers.iter().any(|(k, v)| k == "Location" && v.starts_with("/#/connect?error=")));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn real_socket_roundtrip() {
    let d = std::env::temp_dir().join(format!("culumbus-web3-l672-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    let addr = start(c.clone(), "127.0.0.1".parse().unwrap(), 0).unwrap();
    let ask = |path: &str, extra: &str| -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{extra}\r\n", addr.port()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    };
    assert!(ask("/api/status", "").starts_with("HTTP/1.1 401"));
    let ok = ask("/api/status", &format!("Authorization: Bearer {}\r\n", c.token));
    assert!(ok.starts_with("HTTP/1.1 200") && ok.contains("\"ok\":true"), "{ok}");
    let page = ask("/", &format!("Cookie: culumbus={}\r\n", c.token));
    assert!(page.contains("Content-Security-Policy") && page.contains("X-Frame-Options: DENY"));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn foreign_login_answer_does_not_cancel_a_pending_sign_in() {
    let d = std::env::temp_dir().join(format!("culumbus-web-oauth-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    *c.oauth.lock().unwrap() = Some(Pending { verifier: "v".into(), state: "right-state".into(), redirect: "http://127.0.0.1:8484".into(), add: false, attempt: 0, at: std::time::Instant::now() });
    // без токена и cookie, как запрос со стороннего сайта
    let r = handle(&c, &req("GET", "/?code=x&state=wrong-state", &[])).0;
    assert_eq!(r.status, 302);
    assert!(r.headers.iter().any(|(k, v)| k == "Location" && v.contains("error=")), "{:?}", r.headers);
    assert!(c.oauth.lock().unwrap().is_some(), "чужой ответ не должен снимать начатый вход");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn login_code_is_single_use_and_short_lived() {
    let d = std::env::temp_dir().join(format!("culumbus-web-code-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    let code = issue_login_code(None).unwrap();
    assert_eq!(code.len(), 32);
    // чужой код не подходит
    assert_eq!(handle(&c, &req("GET", "/?login=00000000000000000000000000000000", &[])).0.status, 401);
    // верный код: cookie, перенаправление без кода, остальные параметры сохранены и закодированы
    let (r, _) = handle(&c, &req("GET", &format!("/?x=a%20b&login={code}"), &[]));
    assert_eq!(r.status, 302);
    let cookie = r.headers.iter().find(|(k, _)| k == "Set-Cookie").unwrap().1.clone();
    assert!(cookie.starts_with(&format!("culumbus={}", c.token)) && cookie.contains("HttpOnly"), "{cookie}");
    assert!(r.headers.iter().any(|(k, v)| k == "Location" && v == "/?x=a%20b"), "{:?}", r.headers);
    // второй раз тот же код не работает
    assert_eq!(handle(&c, &req("GET", &format!("/?login={code}"), &[])).0.status, 401);
    // просроченный код не работает
    let old = issue_code_for(Duration::from_millis(1)).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(handle(&c, &req("GET", &format!("/?login={old}"), &[])).0.status, 401);
    // коды через веб-API не выдаются
    let ck = format!("culumbus={}", c.token);
    let hdr = [("cookie", ck.as_str()), ("x-culumbus", "1")];
    assert_eq!(handle(&c, &req("POST", "/api/ui-code", &hdr)).0.status, 404);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn redirect_cannot_inject_headers() {
    let d = std::env::temp_dir().join(format!("culumbus-web-crlf-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    let code = issue_login_code(None).unwrap();
    let (r, _) = handle(&c, &req("GET", &format!("/a%0d%0aSet-Cookie:%20x=1?q=%0d%0aEvil:1&login={code}"), &[]));
    let loc = r.headers.iter().find(|(k, _)| k == "Location").unwrap().1.clone();
    assert!(!loc.contains('\r') && !loc.contains('\n'), "{loc:?}");
    let _ = std::fs::remove_dir_all(&d);
}


/// Литералы `t('…')` и `T('…')` из исходника; пробел или символ вне идентификатора перед `t`/`T`.
fn i18n_keys(src: &str) -> Vec<String> {
    let b = src.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i + 3 < b.len() {
        if (b[i] == b't' || b[i] == b'T') && b[i + 1] == b'(' && b[i + 2] == b'\'' && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'.')) {
            let mut j = i + 3;
            let mut key = String::new();
            while j < b.len() && b[j] != b'\'' {
                if b[j] == b'\\' {
                    j += 1;
                    key.push(match b[j] { b'n' => '\n', c => c as char });
                    j += 1;
                    continue;
                }
                let ch = src[j..].chars().next().unwrap();
                key.push(ch);
                j += ch.len_utf8();
            }
            out.push(key);
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// Текст без комментариев и без литералов `t('…')`/`T('…')`: в нём не должно остаться русских букв.
fn without_keys_and_comments(src: &str) -> String {
    let mut out = String::new();
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if src[i..].starts_with("/*") {
            i += src[i..].find("*/").map(|e| e + 2).unwrap_or(b.len() - i);
        } else if src[i..].starts_with("//") && (i == 0 || b[i - 1] == b' ' || b[i - 1] == b'\n' || b[i - 1] == b'\t') {
            i += src[i..].find('\n').unwrap_or(b.len() - i);
        } else if (b[i] == b't' || b[i] == b'T') && i + 2 < b.len() && b[i + 1] == b'(' && b[i + 2] == b'\'' && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'.')) {
            let mut j = i + 3;
            while j < b.len() && b[j] != b'\'' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            i = j + 1;
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn dict(name: &str) -> serde_json::Map<String, Value> {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/web/js/").to_string() + name).unwrap();
    let from = text.find("= {").unwrap() + 2;
    let to = text.rfind('}').unwrap();
    serde_json::from_str(&text[from..=to]).unwrap()
}

#[test]
fn every_interface_string_is_translated() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/web/js/");
    let (en, de) = (dict("i18n-en.js"), dict("i18n-de.js"));
    let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().map_or(false, |x| x == "js")).collect();
    files.sort();
    let mut keys = std::collections::BTreeSet::new();
    for f in &files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        if name.starts_with("i18n-") {
            continue;
        }
        let src = std::fs::read_to_string(f).unwrap();
        for k in i18n_keys(&src) {
            keys.insert(k);
        }
        let rest = without_keys_and_comments(&src);
        // локальная переменная или параметр `t` перекрыла бы функцию перевода t()
        for bad in ["const t ", "let t ", " t = ", ", t =", "(t) =>", "(t,", " t =>", "(t)"] {
            assert!(!rest.contains(bad), "{name}: `{bad}` shadows the translation function t()");
        }
        let cyr: Vec<&str> = rest.lines().filter(|l| !l.starts_with("const LANGS")).filter(|l| l.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c))).collect();
        assert!(cyr.is_empty(), "{name}: Russian text outside t()/T(): {cyr:?}");
    }
    for k in keys.iter().filter(|k| k.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c))) {
        for (lang, d) in [("en", &en), ("de", &de)] {
            let v = d.get(k).and_then(|v| v.as_str()).unwrap_or_else(|| panic!("no {lang} translation for {k:?}"));
            let ph = |s: &str| -> Vec<String> {
                let mut v: Vec<String> = s.split('{').skip(1).filter_map(|x| x.split('}').next()).map(String::from).collect();
                v.sort();
                v
            };
            assert_eq!(ph(k), ph(v), "{lang}: placeholders differ for {k:?}");
        }
    }
    for (lang, d) in [("en", &en), ("de", &de)] {
        for k in d.keys() {
            assert!(keys.contains(k), "{lang}: unused key {k:?}");
        }
    }
}


#[test]
fn link_local_dir_is_normalized_and_checked_against_other_roots() {
    let d = std::env::temp_dir().join(format!("culumbus-web21-l849-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    fixture(&c);
    let base_s = d.join("x").to_string_lossy().into_owned();
    let base = base_s.as_str();
    let _ = std::fs::remove_dir_all(base);
    let second = {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        let s = config::ensure_account(&conn, "second@x.test").unwrap();
        config::put_raw(&conn, "root.1", &format!("{base}/R1")).unwrap();
        config::put_raw(&conn, &format!("root.{s}"), &format!("{base}/R2")).unwrap();
        s
    };
    let add = |local: &str| call(&c, "POST", "/api/links", &format!(r#"{{"drive_path":"c folder","account":1,"local_dir":"{local}"}}"#));
    // inside the root of another account, and equal to it: refused, nothing created
    let (st, v) = add(&format!("{base}/R2/C"));
    assert_eq!(st, 400);
    assert!(v["error"].as_str().unwrap().contains(&format!("overlaps the root of account {second}")), "{v}");
    assert_eq!(add(&format!("{base}/R2")).0, 400);
    assert!(!std::path::Path::new(&format!("{base}/R2")).exists());
    // `..` leading into the other root is caught after normalization
    assert_eq!(add(&format!("{base}/R1/Docs/../../R2/C")).0, 400);
    assert!(!std::path::Path::new(&format!("{base}/R2")).exists());
    // relative path: refused
    assert_eq!(add("rel/dir").0, 400);
    // `..`, `.` and `//` are normalized; no stray folder is created
    let (st, v) = add(&format!("{base}/R1//Docs/../C/."));
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["link"]["local_dir"], format!("{base}/R1/C"));
    assert!(std::path::Path::new(&format!("{base}/R1/C")).is_dir());
    assert!(!std::path::Path::new(&format!("{base}/R1/Docs")).exists());
    let _ = std::fs::remove_dir_all(base);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn settings_root_change_switches_root_files_off() {
    let d = std::env::temp_dir().join(format!("culumbus-web14-l886-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    fixture(&c);
    {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        config::set_root_for(&conn, 1, "/tmp/culumbus-web14-a/Old").unwrap();
        config::set_root_files(&conn, 1, true).unwrap();
    }
    // Same root again: the link stays, no flag.
    let (status, v) = call(&c, "POST", "/api/settings", r#"{"key":"root","value":"/tmp/culumbus-web14-a/Old"}"#);
    assert_eq!(status, 200);
    assert!(v.get("root_files_off").is_none(), "{v}");
    // A refused root leaves the link alone.
    let (status, _) = call(&c, "POST", "/api/settings", r#"{"key":"root","value":"rel/path"}"#);
    assert_eq!(status, 400);
    {
        let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
        assert!(config::root_files_link(&conn, 1).unwrap().is_some());
    }
    // A new root switches it off and says so.
    let (status, v) = call(&c, "POST", "/api/settings", r#"{"key":"root","value":"/tmp/culumbus-web14-a/New"}"#);
    assert_eq!(status, 200);
    assert_eq!(v["root_files_off"], true, "{v}");
    let conn = state::open_db(&c.db.to_string_lossy()).unwrap();
    assert!(config::root_files_link(&conn, 1).unwrap().is_none());
    drop(conn);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn unix_socket_api_needs_no_token_and_serves_only_api() {
    let d = std::env::temp_dir().join(format!("culumbus-web13-l917-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    // без токена, cookie и csrf: на сокете окна это разрешено (защита: права 0600)
    let st = handle_unix(&c, &req("GET", "/api/status", &[]));
    assert_eq!(st.status, 200, "{}", String::from_utf8_lossy(&st.body));
    assert_eq!(handle_unix(&c, &req("GET", "/", &[])).status, 404);
    assert_eq!(handle_unix(&c, &req("GET", "/app.js", &[])).status, 404);
    assert_eq!(handle_unix(&c, &req("GET", "/api/nothing-here", &[])).status, 404);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn unix_socket_roundtrip_mode_and_second_owner() {
    use std::os::unix::{fs::PermissionsExt, net::UnixStream};
    let d = std::env::temp_dir().join(format!("culumbus-web14-l931-{}", std::process::id()));
    let (c, _rx) = ctx(&d);
    let path = d.join("ui.sock");
    start_unix(c.clone(), &path).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let mut s = UnixStream::connect(&path).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(b"GET /api/status HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    assert!(out.starts_with("HTTP/1.1 200") && out.contains("\"ok\":true"), "{out}");
    // второй демон на тот же живой сокет не запускается
    assert!(start_unix(c.clone(), &path).is_err());
    // мёртвый файл (никто не слушает) убирается и заменяется
    std::fs::remove_file(&path).ok();
    std::fs::write(&path, b"").unwrap();
    start_unix(c, &path).unwrap();
    let _ = std::fs::remove_dir_all(&d);
}
