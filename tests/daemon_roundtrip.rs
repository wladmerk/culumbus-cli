//! Daemon round trip over the real socket. Lives in its own test binary (own process) because it sets
//! process-wide environment variables, which is unsound next to parallel unit tests.
use culumbus::{config, daemon::{is_running, request, run}, state};
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn daemon_roundtrip() {
    let d = std::env::temp_dir().join(format!("culumbus-daemon-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::env::set_var("CULUMBUS_DIR", &d);
    std::env::set_var("CULUMBUS_SOCK", d.join("t.sock"));
    {
        // веб-интерфейс в этом тесте не нужен (и не должен занимать настоящий порт)
        let c = state::open_db(&config::db_path().unwrap().to_string_lossy()).unwrap();
        config::set(&c, "ui-port", "0").unwrap();
    }
    let h = std::thread::spawn(run);
    let t0 = Instant::now();
    while !is_running() {
        assert!(t0.elapsed() < Duration::from_secs(10), "daemon did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let t = Duration::from_secs(10);
    let s = request(&json!({"cmd": "status"}), t).unwrap();
    assert_eq!((s["running"].as_bool(), s["links"].as_u64(), s["paused"].as_bool()), (Some(true), Some(0), Some(false)));
    assert_eq!(s["progress"]["active"], false);
    // одноразовый код входа выдаётся по сокету
    let c = request(&json!({"cmd": "ui-code"}), t).unwrap();
    assert_eq!(c["ok"], true);
    assert_eq!(c["code"].as_str().map(str::len), Some(32), "{c}");
    // без связей проход не ходит в сеть и возвращает пустой итог
    let r = request(&json!({"cmd": "sync"}), t).unwrap();
    assert_eq!((r["ok"].as_bool(), r["reports"].as_array().map(|a| a.len())), (Some(true), Some(0)));
    // пауза: мгновенно, видна в статусе, переживает перезапуск (флаг в базе), настоящий sync отклоняется
    let p = request(&json!({"cmd": "pause"}), t).unwrap();
    assert_eq!(p["paused"], true);
    let s = request(&json!({"cmd": "status"}), t).unwrap();
    assert_eq!((s["paused"].as_bool(), s["state"].as_str()), (Some(true), Some("paused")));
    let c = state::open_db(&config::db_path().unwrap().to_string_lossy()).unwrap();
    assert!(config::is_paused(&c));
    let r = request(&json!({"cmd": "sync"}), t).unwrap();
    assert_eq!(r["ok"], false);
    assert!(r["error"].as_str().unwrap().contains("paused"));
    assert_eq!(request(&json!({"cmd": "sync", "dry_run": true}), t).unwrap()["ok"], true, "план можно и на паузе");
    let r = request(&json!({"cmd": "resume"}), t).unwrap();
    assert_eq!(r["paused"], false);
    assert!(!config::is_paused(&c));
    assert_eq!(request(&json!({"cmd": "status"}), t).unwrap()["paused"], false);
    // второй демон не стартует
    assert!(run().unwrap_err().contains("already running"));
    assert_eq!(request(&json!({"cmd": "dance"}), t).unwrap()["ok"], false);
    assert_eq!(request(&json!({"cmd": "stop"}), t).unwrap()["ok"], true);
    h.join().unwrap().unwrap();
    assert!(!is_running());
    assert!(!d.join("t.sock").exists());
    let _ = std::fs::remove_dir_all(&d);
}
