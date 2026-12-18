//! Локальный сканер: относительный путь -> (mtime_ns, size, dir). Symlink пропускаются; их относительные пути возвращаются.
//! ponytail: не-обычные файлы (сокеты, fifo) считаются файлами; unreadable каталог = ошибка всего скана.
use std::{collections::HashMap, fs, io, os::unix::fs::MetadataExt, path::Path, time::UNIX_EPOCH};

#[derive(Debug, PartialEq, Clone)]
pub struct Local {
    pub mtime_ns: i64,
    pub size: i64,
    pub dir: bool,
    /// inode: по нему узнаём переименование/перемещение. Правка редактором (rename поверх) даёт новый inode.
    pub ino: u64,
}

/// Только файлы прямо в папке (без подпапок): для связи «файлы корня».
/// Наши временные файлы (и оставшиеся от прежнего имени `.gdsync-tmp-`): не синхронизируются.
pub fn is_tmp(name: &str) -> bool {
    name.starts_with(".culumbus-tmp-") || name.starts_with(".gdsync-tmp-")
}

/// Returns the files plus the relative paths of skipped symlinks.
pub fn scan_flat(root: &Path) -> io::Result<(HashMap<String, Local>, Vec<String>)> {
    let mut out = HashMap::new();
    let mut skipped = Vec::new();
    for e in fs::read_dir(root)? {
        let e = e?;
        let ft = e.file_type()?;
        let name = e.file_name().to_string_lossy().into_owned();
        if ft.is_symlink() {
            skipped.push(name);
            continue;
        }
        if !ft.is_file() || is_tmp(&name) {
            continue;
        }
        let m = e.metadata()?;
        let mtime_ns = m.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0);
        out.insert(name, Local { mtime_ns, size: m.len() as i64, dir: false, ino: m.ino() });
    }
    Ok((out, skipped))
}

/// Returns entries plus the relative paths of skipped symlinks (a symlink to a directory is not followed).
pub fn scan(root: &Path) -> io::Result<(HashMap<String, Local>, Vec<String>)> {
    let mut out = HashMap::new();
    let mut skipped = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for e in fs::read_dir(&dir)? {
            let e = e?;
            let ft = e.file_type()?;
            let name = e.file_name().to_string_lossy().into_owned();
            if ft.is_symlink() {
                skipped.push(if prefix.is_empty() { name } else { format!("{prefix}/{name}") });
                continue;
            }
            if is_tmp(&name) {
                continue; // временный файл нашего же скачивания
            }
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            let m = e.metadata()?;
            let mtime_ns = m
                .modified()?
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as i64)
                .unwrap_or(0);
            if ft.is_dir() {
                stack.push((e.path(), rel.clone()));
            }
            out.insert(rel, Local { mtime_ns, size: m.len() as i64, dir: ft.is_dir(), ino: m.ino() });
        }
    }
    Ok((out, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk() {
        let d = std::env::temp_dir().join(format!("culumbus-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("a")).unwrap();
        fs::write(d.join("a/b.txt"), "hi").unwrap();
        std::os::unix::fs::symlink("b.txt", d.join("a/link")).unwrap();
        std::os::unix::fs::symlink("a", d.join("dlink")).unwrap();
        std::os::unix::fs::symlink("a/b.txt", d.join("top")).unwrap();
        let (m, mut skipped) = scan(&d).unwrap();
        skipped.sort();
        fs::remove_dir_all(&d).unwrap();
        let mut k: Vec<_> = m.keys().cloned().collect();
        k.sort();
        assert_eq!(k, ["a", "a/b.txt"]);
        assert_eq!((m["a/b.txt"].size, m["a/b.txt"].dir, m["a"].dir), (2, false, true));
        assert_eq!(skipped, ["a/link", "dlink", "top"], "file, directory and nested symlinks are reported, not followed");
    }
}

#[cfg(test)]
mod flat_tests {
    use super::*;

    #[test]
    fn flat_scan_takes_only_files_of_the_folder() {
        let d = std::env::temp_dir().join(format!("culumbus-flat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("a.txt"), "a").unwrap();
        fs::write(d.join("sub/b.txt"), "b").unwrap();
        fs::write(d.join(".culumbus-tmp-x"), "t").unwrap();
        std::os::unix::fs::symlink("a.txt", d.join("l.txt")).unwrap();
        let (m, sl) = scan_flat(&d).unwrap();
        assert_eq!(sl, ["l.txt"]);
        assert_eq!(m.keys().collect::<Vec<_>>(), vec!["a.txt"], "ни подпапок, ни их файлов, ни временных");
        assert_eq!(scan(&d).unwrap().0.len(), 3, "обычный скан видит и подпапки");
        let _ = fs::remove_dir_all(&d);
    }
}
