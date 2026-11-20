//! Хеш содержимого файла. Алгоритм задаёт облако (`Provider::hash_kind`): им считается хеш скачанного файла
//! и локальных файлов при сравнении с облаком. Сейчас только md5 (Google Drive); Dropbox (`content_hash`)
//! и OneDrive (`quickXorHash`) добавляются вместе со своими провайдерами (`docs/PROVIDERS.md`).
use md5::{Digest, Md5};
use sha2::Sha256;
use std::{io::Read, path::Path};

/// Размер блока `content_hash` Dropbox.
const DROPBOX_BLOCK: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashKind {
    /// Google Drive: `md5Checksum`.
    Md5,
    /// Dropbox: `content_hash`: SHA-256 от склейки SHA-256 блоков по 4 МиБ (шестнадцатеричный).
    DropboxContent,
}

pub enum Hasher {
    Md5(Md5),
    Dropbox { block: Sha256, in_block: usize, digests: Vec<u8> },
}

impl HashKind {
    pub fn hasher(self) -> Hasher {
        match self {
            HashKind::Md5 => Hasher::Md5(Md5::new()),
            HashKind::DropboxContent => Hasher::Dropbox { block: Sha256::new(), in_block: 0, digests: vec![] },
        }
    }
}

impl Hasher {
    pub fn update(&mut self, mut data: &[u8]) {
        match self {
            Hasher::Md5(h) => h.update(data),
            Hasher::Dropbox { block, in_block, digests } => {
                while !data.is_empty() {
                    let take = (DROPBOX_BLOCK - *in_block).min(data.len());
                    block.update(&data[..take]);
                    *in_block += take;
                    data = &data[take..];
                    if *in_block == DROPBOX_BLOCK {
                        digests.extend_from_slice(&block.finalize_reset());
                        *in_block = 0;
                    }
                }
            }
        }
    }
    /// Текстовый вид так, как его отдаёт облако (шестнадцатеричный).
    pub fn finish(self) -> String {
        match self {
            Hasher::Md5(h) => h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
            Hasher::Dropbox { block, in_block, mut digests } => {
                if in_block > 0 {
                    digests.extend_from_slice(&block.finalize());
                }
                Sha256::digest(&digests).iter().map(|b| format!("{b:02x}")).collect()
            }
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

    /// Значения посчитаны независимо (python hashlib по описанию Dropbox).
    #[test]
    fn dropbox_content_hash_matches_independent_values() {
        let h = |data: &[u8], chunk: usize| {
            let mut x = HashKind::DropboxContent.hasher();
            for c in data.chunks(chunk.max(1)) {
                x.update(c);
            }
            x.finish()
        };
        assert_eq!(h(b"", 1), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", "пустой файл: SHA-256 от пустой строки");
        assert_eq!(h(b"abc", 1), "4f8b42c22dd3729b519ba6f68d2da7cc5b2d606d05daed5ad5128cc03e6c6358");
        let big: Vec<u8> = (0..9 * 1024 * 1024 + 17).map(|i| (i % 251) as u8).collect();
        assert_eq!(h(&big, 1_000_003), "6d974536e3141a7d88ffd7a90e7c2f2cc2af3fa38babd2c5b44dcf8566b74f77", "три блока, последний неполный");
        assert_eq!(h(&big, 64 * 1024), h(&big, 5 * 1024 * 1024), "размер кусков при записи не важен");
        let exact: Vec<u8> = (0..8 * 1024 * 1024).map(|i| (i % 253) as u8).collect();
        assert_eq!(h(&exact, 700_001), "875e52f82f6b39b72d999155915b0f64f4533d28b7d2cf03f227a5e45f8921ed", "ровно два блока");
        let p = std::env::temp_dir().join(format!("culumbus-dbxhash-{}", std::process::id()));
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(hash_file(HashKind::DropboxContent, &p).as_deref(), Some("4f8b42c22dd3729b519ba6f68d2da7cc5b2d606d05daed5ad5128cc03e6c6358"));
        let _ = std::fs::remove_file(&p);
    }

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
