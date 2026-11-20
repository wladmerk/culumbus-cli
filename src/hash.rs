//! Хеш содержимого файла. Алгоритм задаёт облако (`Provider::hash_kind`): им считается хеш скачанного файла
//! и локальных файлов при сравнении с облаком. Сейчас только md5 (Google Drive); Dropbox (`content_hash`)
//! и OneDrive (`quickXorHash`) добавляются вместе со своими провайдерами (`docs/PROVIDERS.md`).
use md5::{Digest, Md5};
use std::{io::Read, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashKind {
    Md5,
}

pub enum Hasher {
    Md5(Md5),
}

impl HashKind {
    pub fn hasher(self) -> Hasher {
        match self {
            HashKind::Md5 => Hasher::Md5(Md5::new()),
        }
    }
}

impl Hasher {
    pub fn update(&mut self, data: &[u8]) {
        match self {
            Hasher::Md5(h) => h.update(data),
        }
    }
    /// Текстовый вид так, как его отдаёт облако (md5: шестнадцатеричный).
    pub fn finish(self) -> String {
        match self {
            Hasher::Md5(h) => h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
        }
    }
}

pub fn hash_file(kind: HashKind, path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let (mut h, mut buf) = (kind.hasher(), vec![0u8; 1 << 20]);
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_of_known_text_and_files() {
        let mut h = HashKind::Md5.hasher();
        h.update(b"ab");
        h.update(b"c");
        assert_eq!(h.finish(), "900150983cd24fb0d6963f7d28e17f72");
        let p = std::env::temp_dir().join(format!("culumbus-hash-{}", std::process::id()));
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(hash_file(HashKind::Md5, &p).as_deref(), Some("900150983cd24fb0d6963f7d28e17f72"));
        let _ = std::fs::remove_file(&p);
        assert_eq!(hash_file(HashKind::Md5, &p), None, "нет файла: нет хеша");
    }
}
