//! Применение к диску: запись через временный файл в той же папке + rename, mtime = modifiedTime облака.
//! `store` не перезаписывает существующее, `store_over` заменяет файл атомарно.
//! ponytail: без fsync.
use md5::{Digest, Md5};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

pub struct HashW<W: Write> {
    w: W,
    h: Md5,
}

impl<W: Write> Write for HashW<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.w.write(b)?;
        self.h.update(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

fn hex(d: impl AsRef<[u8]>) -> String {
    d.as_ref().iter().map(|x| format!("{x:02x}")).collect()
}

type Fill<'a> = &'a mut dyn FnMut(&mut HashW<fs::File>) -> Result<u64, String>;

fn put(dest: &Path, id: &str, mtime_ms: i64, expect_md5: Option<&str>, overwrite: bool, fill: Fill) -> Result<u64, String> {
    match fs::symlink_metadata(dest) {
        Ok(m) if !overwrite || m.is_dir() || m.file_type().is_symlink() => {
            return Err(format!("exists: {}", dest.display()))
        }
        _ => {}
    }
    let dir = dest.parent().ok_or("no parent dir")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".culumbus-tmp-{id}"));
    let r: Result<u64, String> = (|| {
        let f = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut w = HashW { w: f, h: Md5::new() };
        let n = fill(&mut w)?;
        w.flush().map_err(|e| e.to_string())?;
        let HashW { w: f, h } = w;
        let got = hex(h.finalize());
        if let Some(m) = expect_md5 {
            if got != m {
                return Err(format!("md5 mismatch: got {got}, expected {m}"));
            }
        }
        f.set_modified(UNIX_EPOCH + Duration::from_millis(mtime_ms.max(0) as u64))
            .map_err(|e| e.to_string())?;
        // без этого при внезапном отключении питания переименование может пережить данные: файл окажется пустым
        f.sync_all().map_err(|e| e.to_string())?;
        fs::rename(&tmp, dest).map_err(|e| e.to_string())?;
        Ok(n)
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

/// Новый файл. Ошибка `exists:`, если путь занят. Ошибка на любом шаге: dest не тронут, tmp удалён.
pub fn store(
    dest: &Path,
    id: &str,
    mtime_ms: i64,
    expect_md5: Option<&str>,
    mut fill: impl FnMut(&mut HashW<fs::File>) -> Result<u64, String>,
) -> Result<u64, String> {
    put(dest, id, mtime_ms, expect_md5, false, &mut fill)
}

/// Замена существующего обычного файла (или создание). Каталог и symlink не заменяет.
pub fn store_over(
    dest: &Path,
    id: &str,
    mtime_ms: i64,
    expect_md5: Option<&str>,
    mut fill: impl FnMut(&mut HashW<fs::File>) -> Result<u64, String>,
) -> Result<u64, String> {
    put(dest, id, mtime_ms, expect_md5, true, &mut fill)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_rules() {
        let d = std::env::temp_dir().join(format!("culumbus-apply-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let abc = |w: &mut HashW<fs::File>| w.write_all(b"abc").map(|_| 3u64).map_err(|e| e.to_string());
        let p = d.join("x/f.txt");
        assert_eq!(
            store(&p, "i1", 1_704_164_645_123, Some("900150983cd24fb0d6963f7d28e17f72"), abc),
            Ok(3)
        );
        assert_eq!(fs::read(&p).unwrap(), b"abc");
        let mt = fs::metadata(&p).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap();
        assert_eq!(mt.as_millis(), 1_704_164_645_123);
        // существующий файл store не трогает
        assert!(store(&p, "i1", 0, None, abc).unwrap_err().starts_with("exists"));
        // неверный md5: ни файла, ни временного остатка
        let q = d.join("x/g.txt");
        assert!(store(&q, "i2", 0, Some("00"), abc).unwrap_err().starts_with("md5 mismatch"));
        // сбой источника: то же самое
        assert_eq!(store(&q, "i3", 0, None, |_| Err("boom".into())), Err("boom".to_string()));
        assert!(!q.exists());
        assert_eq!(fs::read_dir(d.join("x")).unwrap().count(), 1);
        // store_over заменяет файл; при сбое старое содержимое цело; каталог не заменяет
        let xy = |w: &mut HashW<fs::File>| w.write_all(b"xy").map(|_| 2u64).map_err(|e| e.to_string());
        assert_eq!(store_over(&p, "i4", 0, None, xy), Ok(2));
        assert_eq!(fs::read(&p).unwrap(), b"xy");
        assert!(store_over(&p, "i5", 0, None, |_| Err("boom".into())).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"xy");
        assert!(store_over(&d.join("x"), "i6", 0, None, xy).unwrap_err().starts_with("exists"));
        fs::remove_dir_all(&d).unwrap();
    }
}
