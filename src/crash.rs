//! Запись аварий: паника в любом потоке сохраняется в `crash.json` (последняя авария),
//! интерфейс показывает плашку и предлагает отчёт. Файл читают и сам отчёт, и статус демона.
use crate::config;
use serde_json::{json, Value};

fn path() -> Option<std::path::PathBuf> {
    config::data_dir().ok().map(|d| d.join("crash.json"))
}

/// Сохраняет сведения о панике (поток, сообщение, место, трассировку) и вызывает обычный обработчик.
pub fn install_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into());
        let loc = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let rec = json!({
            "ts": ts,
            "version": env!("CARGO_PKG_VERSION"),
            "thread": std::thread::current().name().unwrap_or("unnamed"),
            "message": msg,
            "location": loc,
            "backtrace": std::backtrace::Backtrace::force_capture().to_string(),
        });
        if let Some(p) = path() {
            let _ = config::write_private(&p, rec.to_string().as_bytes());
        }
        default(info);
    }));
}

/// Последняя авария, если её ещё не скрыли.
pub fn read() -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path()?).ok()?).ok()
}

/// Краткие сведения для статуса (без трассировки).
pub fn brief() -> Value {
    read().map_or(Value::Null, |c| json!({"ts": c["ts"], "version": c["version"], "thread": c["thread"], "message": c["message"], "location": c["location"]}))
}

pub fn dismiss() {
    if let Some(p) = path() {
        let _ = std::fs::remove_file(p);
    }
}

/// Выполнить `f`, паника превращается в `Err(текст)`: демон остаётся жить и покажет плашку.
pub fn guarded<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|e| {
        e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into())
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn panic_in_guarded_becomes_error() {
        assert_eq!(super::guarded(|| 7), Ok(7));
        let e = super::guarded(|| -> i32 { panic!("boom {}", 1) }).unwrap_err();
        assert_eq!(e, "boom 1");
        let e = super::guarded(|| -> i32 { panic!("static") }).unwrap_err();
        assert_eq!(e, "static");
    }
}
