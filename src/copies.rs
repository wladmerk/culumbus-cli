//! Automatic cleanup of saved copies of the losing side of conflicts (`<data>/conflicts/conflict-<unix-seconds>`).

use std::path::Path;

/// Hard upper limit: nothing older than this many days is ever kept, whatever the setting says.
pub const MAX_KEEP_DAYS: i64 = 30;

/// Effective retention in days from the stored setting: unparsable or non-positive -> 30, never above 30.
pub fn effective_keep_days(stored: Option<&str>) -> i64 {
    match stored.and_then(|s| s.trim().parse::<i64>().ok()) {
        Some(n) if n > 0 => n.min(MAX_KEEP_DAYS),
        _ => MAX_KEEP_DAYS,
    }
}

/// Moves `conflict-<ts>` directories older than `keep_days` (capped at 30) to the trash. Only real directories
/// whose name is exactly `conflict-<integer>` are touched; symlinks and everything else are skipped.
/// One failing directory does not stop the others; the first error is returned after the loop.
/// Returns how many directories were removed.
pub fn prune_old_copies(data: &Path, keep_days: i64, now: i64) -> Result<usize, String> {
    let keep = keep_days.clamp(1, MAX_KEEP_DAYS);
    let cutoff = now - keep * 86_400;
    let Ok(rd) = std::fs::read_dir(data.join("conflicts")) else { return Ok(0) };
    let (mut removed, mut first_err) = (0, None);
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(ts) = name.strip_prefix("conflict-").and_then(|t| t.parse::<i64>().ok()) else { continue };
        if !e.file_type().map_or(false, |t| t.is_dir() && !t.is_symlink()) || ts >= cutoff {
            continue;
        }
        match trash::delete(e.path()) {
            Ok(()) => removed += 1,
            Err(er) => {
                first_err.get_or_insert(format!("{}: {er}", e.path().display()));
            }
        }
    }
    first_err.map_or(Ok(removed), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;
    const NOW: i64 = 1_800_000_000;

    fn setup(tag: &str, ages: &[i64]) -> std::path::PathBuf {
        let base = std::path::PathBuf::from(std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into()))
            .join(format!("culumbus-copies-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for a in ages {
            let d = base.join(format!("conflicts/conflict-{}/local", NOW - a * DAY));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("f.txt"), "x").unwrap();
        }
        base
    }

    fn left(base: &Path) -> Vec<i64> {
        let mut v: Vec<i64> = std::fs::read_dir(base.join("conflicts"))
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().to_string_lossy().strip_prefix("conflict-").and_then(|t| t.parse::<i64>().ok()))
            .map(|ts| (NOW - ts) / DAY)
            .collect();
        v.sort();
        v
    }

    #[test]
    fn keep_ten_days() {
        let b = setup("ten", &[3, 9, 11, 40]);
        assert_eq!(prune_old_copies(&b, 10, NOW).unwrap(), 2);
        assert_eq!(left(&b), vec![3, 9]);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn cap_at_thirty_days() {
        for (tag, stored) in [("garbage", Some("zzz")), ("big", Some("100")), ("none", None), ("neg", Some("-5"))] {
            let b = setup(tag, &[29, 40]);
            let n = prune_old_copies(&b, effective_keep_days(stored), NOW).unwrap();
            assert_eq!((n, left(&b)), (1, vec![29]), "{tag}");
            let _ = std::fs::remove_dir_all(&b);
        }
        // even a direct call with a huge value is capped
        let b = setup("direct", &[29, 40]);
        assert_eq!(prune_old_copies(&b, 1000, NOW).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[cfg(unix)]
    #[test]
    fn foreign_entries_untouched() {
        let b = setup("foreign", &[]);
        let c = b.join("conflicts");
        std::fs::create_dir_all(c.join("conflict-abc")).unwrap();
        std::fs::create_dir_all(c.join("notes")).unwrap();
        std::fs::create_dir_all(c.join("conflict-1x")).unwrap();
        let target = b.join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, c.join("conflict-1")).unwrap();
        assert_eq!(prune_old_copies(&b, 5, NOW).unwrap(), 0);
        for n in ["conflict-abc", "notes", "conflict-1x", "conflict-1"] {
            assert!(std::fs::symlink_metadata(c.join(n)).is_ok(), "{n}");
        }
        assert!(target.is_dir());
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn missing_dir_is_fine() {
        assert_eq!(prune_old_copies(Path::new("/nonexistent-culumbus-x"), 5, NOW).unwrap(), 0);
    }
}
