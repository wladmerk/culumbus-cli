//! Single-instance guard: a Unix socket; a second start asks the first to raise its window.
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

pub enum Role {
    First(UnixListener),
    Second,
}

/// Window single-instance socket; named apart from the daemon API socket (culumbus-ui.sock) so they never clash.
pub fn socket_path_in(dir: &Path) -> PathBuf {
    dir.join("culumbus-window.sock")
}

/// Owner uid of the home directory (stand-in for our own uid without libc).
fn owner_uid() -> Option<u32> {
    let home = std::env::var_os("HOME")?;
    std::fs::metadata(home).ok().map(|m| std::os::unix::fs::MetadataExt::uid(&m))
}

/// Per-user fallback directory used when XDG_RUNTIME_DIR is unset.
fn fallback_dir() -> PathBuf {
    let id = owner_uid()
        .map(|u| u.to_string())
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_else(|_| "user".into()));
    std::env::temp_dir().join(format!("culumbus-ui-{id}"))
}

pub fn default_socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) if !d.is_empty() => socket_path_in(Path::new(&d)),
        _ => socket_path_in(&fallback_dir()),
    }
}

/// Create `dir` with mode 0700, or verify an existing one is ours and not group/world accessible.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::PermissionDenied, m.to_string());
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let m = std::fs::symlink_metadata(dir)?;
    if !m.is_dir() {
        return Err(bad("not a directory"));
    }
    if owner_uid().is_some_and(|u| u != m.uid()) {
        return Err(bad("directory owned by someone else"));
    }
    if m.mode() & 0o077 != 0 {
        return Err(bad("directory permissions wider than 0700"));
    }
    Ok(())
}

/// Become the first instance (bind first), or ask the running one to raise its window.
/// Serialised by an flock on a sidecar file: `bind` creates the socket file before `listen`,
/// so without the lock a concurrent claimer saw "connection refused" on a live socket,
/// deleted it and bound its own, giving two First roles.
pub fn claim(path: &Path) -> std::io::Result<Role> {
    if let Some(parent) = path.parent() {
        if parent == fallback_dir() {
            ensure_private_dir(parent)?;
        }
    }
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    let lock = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(lock_name)?;
    lock.lock()?;
    let role = claim_locked(path);
    drop(lock); // releases the lock
    role
}

fn claim_locked(path: &Path) -> std::io::Result<Role> {
    use std::io::ErrorKind::{AddrInUse, ConnectionRefused, NotFound};
    match UnixListener::bind(path) {
        Ok(l) => return Ok(Role::First(l)),
        Err(e) if e.kind() == AddrInUse => {}
        Err(e) => return Err(e),
    }
    match UnixStream::connect(path) {
        Ok(mut s) => {
            s.write_all(b"raise\n")?;
            return Ok(Role::Second);
        }
        Err(e) if e.kind() == ConnectionRefused || e.kind() == NotFound => {}
        Err(e) => return Err(e),
    }
    // Dead socket: remove it and retry bind exactly once.
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == NotFound => {}
        Err(e) => return Err(e),
    }
    UnixListener::bind(path).map(Role::First)
}

/// Accept connections in a thread; call `on_raise` for every `raise` line.
pub fn serve<F: Fn() + Send + 'static>(listener: UnixListener, on_raise: F) {
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            // A silent client must not block the accept loop.
            let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(1)));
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

    #[test]
    fn concurrent_claims_give_one_first() {
        for i in 0..20 {
            let p = socket_path_in(&tmp(&format!("race{i}")));
            let bar = Arc::new(std::sync::Barrier::new(2));
            let hs: Vec<_> = (0..2)
                .map(|_| {
                    let (p, bar) = (p.clone(), bar.clone());
                    std::thread::spawn(move || {
                        bar.wait();
                        claim(&p).unwrap()
                    })
                })
                .collect();
            let roles: Vec<Role> = hs.into_iter().map(|h| h.join().unwrap()).collect();
            let firsts = roles.iter().filter(|r| matches!(r, Role::First(_))).count();
            assert_eq!(firsts, 1, "iteration {i}");
        }
    }

    #[test]
    fn silent_client_does_not_block() {
        let dir = tmp("silent");
        let p = socket_path_in(&dir);
        let Role::First(l) = claim(&p).unwrap() else { panic!("expected First") };
        let flag = Arc::new(AtomicBool::new(false));
        let f = flag.clone();
        serve(l, move || f.store(true, Ordering::SeqCst));
        let _silent = UnixStream::connect(&p).unwrap(); // connects, never writes
        assert!(matches!(claim(&p).unwrap(), Role::Second));
        let t = Instant::now();
        while !flag.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(flag.load(Ordering::SeqCst));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_dir_created_0700_and_wide_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let base = tmp("priv");
        let d = base.join("sub");
        ensure_private_dir(&d).unwrap();
        let mode = std::fs::metadata(&d).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        ensure_private_dir(&d).unwrap(); // existing and fine
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(ensure_private_dir(&d).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
