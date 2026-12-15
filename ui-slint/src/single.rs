//! Single-instance guard: a Unix socket; a second start asks the first to raise its window.
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

pub enum Role {
    First(UnixListener),
    Second,
}

pub fn socket_path_in(dir: &Path) -> PathBuf {
    dir.join("culumbus-ui.sock")
}

pub fn default_socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) if !d.is_empty() => socket_path_in(Path::new(&d)),
        _ => {
            let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
            std::env::temp_dir().join(format!("culumbus-ui-{user}.sock"))
        }
    }
}

/// Try to reach a running instance; otherwise take over the (possibly stale) socket.
pub fn claim(path: &Path) -> std::io::Result<Role> {
    if let Ok(mut s) = UnixStream::connect(path) {
        s.write_all(b"raise\n")?;
        return Ok(Role::Second);
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(Role::First(UnixListener::bind(path)?))
}

/// Accept connections in a thread; call `on_raise` for every `raise` line.
pub fn serve<F: Fn() + Send + 'static>(listener: UnixListener, on_raise: F) {
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(conn).read_line(&mut line).is_ok() && line.trim() == "raise" {
                on_raise();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
    use std::time::{Duration, Instant};

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("culumbus-single-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn second_raises_first() {
        let dir = tmp("raise");
        let p = socket_path_in(&dir);
        let Role::First(l) = claim(&p).unwrap() else { panic!("expected First") };
        let flag = Arc::new(AtomicBool::new(false));
        let f = flag.clone();
        serve(l, move || f.store(true, Ordering::SeqCst));
        assert!(matches!(claim(&p).unwrap(), Role::Second));
        let t = Instant::now();
        while !flag.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(flag.load(Ordering::SeqCst));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_socket_is_replaced() {
        let dir = tmp("stale");
        let p = socket_path_in(&dir);
        drop(UnixListener::bind(&p).unwrap()); // file stays, nobody listens
        assert!(p.exists());
        assert!(matches!(claim(&p).unwrap(), Role::First(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
