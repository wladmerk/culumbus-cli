//! Локальный сканер: относительный путь -> (mtime_ns, size, dir). Symlink пропускаются и считаются.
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

pub fn scan_flat(root: &Path) -> io::Result<(HashMap<String, Local>, usize)> {
    let mut out = HashMap::new();
    let mut skipped = 0;
    for e in fs::read_dir(root)? {
        let e = e?;
        let ft = e.file_type()?;
        if ft.is_symlink() {
            skipped += 1;
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if !ft.is_file() || is_tmp(&name) {
            continue;
        }
        let m = e.metadata()?;
        let mtime_ns = m.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0);
        out.insert(name, Local { mtime_ns, size: m.len() as i64, dir: false, ino: m.ino() });
    }
    Ok((out, skipped))
}

pub fn scan(root: &Path) -> io::Result<(HashMap<String, Local>, usize)> {
    let mut out = HashMap::new();
    let mut skipped = 0;
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for e in fs::read_dir(&dir)? {
            let e = e?;
            let ft = e.file_type()?;
            if ft.is_symlink() {
                skipped += 1;
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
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
        let (m, skipped) = scan(&d).unwrap();
        fs::remove_dir_all(&d).unwrap();
        let mut k: Vec<_> = m.keys().cloned().collect();
        k.sort();
        assert_eq!(k, ["a", "a/b.txt"]);
        assert_eq!((m["a/b.txt"].size, m["a/b.txt"].dir, m["a"].dir), (2, false, true));
        assert_eq!(skipped, 1);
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
        let (m, _) = scan_flat(&d).unwrap();
        assert_eq!(m.keys().collect::<Vec<_>>(), vec!["a.txt"], "ни подпапок, ни их файлов, ни временных");
        assert_eq!(scan(&d).unwrap().0.len(), 3, "обычный скан видит и подпапки");
        let _ = fs::remove_dir_all(&d);
    }
}
