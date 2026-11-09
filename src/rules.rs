//! Игнор-правила: синтаксис gitignore (крейт `ignore`). Пути всегда относительны папке связи, поэтому
//! шаблон с `/` в начале привязан к корню связи, а `*.log` действует на любой глубине.
//! Игнорируемое выпадает из прохода целиком: не скачивается, не загружается, не удаляется (как исключённые подпапки).
use ignore::{
    gitignore::{Gitignore, GitignoreBuilder},
    Match,
};
use std::path::{Path, PathBuf};

/// Встроенные правила (настройка `ignore-defaults`): служебные и временные файлы редакторов, браузеров и системы.
pub const DEFAULTS: &[&str] = &[
    ".~lock.*#",       // LibreOffice: файл блокировки открытого документа
    "~$*",             // MS Office: то же
    "*.swp",           // vim
    "*.swx",
    "*~",              // резервные копии редакторов
    ".#*",             // emacs
    ".goutputstream-*", // GNOME: временный файл записи
    "*.tmp",
    "*.part",          // недокачанные файлы
    "*.crdownload",
    "Thumbs.db",
    "desktop.ini",
    ".DS_Store",
    ".Trash-*",
    ".sync-exclude.lst", // остаток Insync
];

#[derive(Clone)]
pub struct Rules {
    gi: Gitignore,
}

impl Rules {
    /// `user`: правила пользователя; `defaults`: добавить встроенные. Ошибка в шаблоне: сообщение с самим шаблоном.
    pub fn build(user: &[String], defaults: bool) -> Result<Rules, String> {
        let mut b = GitignoreBuilder::new("/");
        if defaults {
            for d in DEFAULTS {
                b.add_line(None, d).map_err(|e| format!("{d}: {e}"))?;
            }
        }
        for u in user {
            b.add_line(None, u).map_err(|e| format!("{u}: {e}"))?;
        }
        Ok(Rules { gi: b.build().map_err(|e| e.to_string())? })
    }

    /// `rel`: путь относительно папки связи; `is_dir`: это папка. Содержимое игнорируемой папки игнорируется.
    pub fn is_ignored(&self, rel: &str, is_dir: bool) -> bool {
        self.which(rel, is_dir).is_some()
    }

    /// Какое правило сработало (исходный текст шаблона).
    pub fn which(&self, rel: &str, is_dir: bool) -> Option<String> {
        if rel.is_empty() || rel.starts_with('/') {
            return None;
        }
        match self.gi.matched_path_or_any_parents(Path::new(rel), is_dir) {
            Match::Ignore(g) => Some(g.original().to_string()),
            _ => None,
        }
    }
}

impl Default for Rules {
    fn default() -> Rules {
        Rules::build(&[], true).expect("built-in ignore rules are valid")
    }
}

/// Шаблон допустим? (пустой, комментарий и неверные шаблоны отвергаются)
pub fn validate(pattern: &str) -> Result<(), String> {
    let p = pattern.trim();
    if p.is_empty() || p.starts_with('#') {
        return Err("empty pattern or a comment".into());
    }
    GitignoreBuilder::new("/").add_line(None, p).map(|_| ()).map_err(|e| e.to_string())
}

/// Корни связей и правила: по ним слежение решает, будить ли демон. Общий для потоков демона.
pub struct Filter {
    pub roots: Vec<PathBuf>,
    pub rules: Rules,
}

impl Default for Filter {
    fn default() -> Filter {
        Filter { roots: vec![], rules: Rules::default() }
    }
}

impl Filter {
    /// Абсолютный путь лежит в связи и игнорируется (о папке или файле неизвестно: считаем файлом).
    pub fn ignored(&self, abs: &Path) -> bool {
        self.roots
            .iter()
            .find_map(|r| abs.strip_prefix(r).ok())
            .map_or(false, |rel| self.rules.is_ignored(&rel.to_string_lossy(), false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(user: &[&str], defaults: bool) -> Rules {
        Rules::build(&user.iter().map(|s| s.to_string()).collect::<Vec<_>>(), defaults).unwrap()
    }

    #[test]
    fn defaults() {
        let d = Rules::default();
        for p in [
            ".~lock.Отчёт.docx#",
            "docs/.~lock.a.docx#",
            "~$Книга.xlsx",
            "a/b/~$x.docx",
            "x.swp",
            "notes.txt~",
            "dir/.goutputstream-ABC",
            "a.tmp",
            "film.mkv.part",
            "f.crdownload",
            "sub/Thumbs.db",
            ".DS_Store",
            ".sync-exclude.lst",
        ] {
            assert!(d.is_ignored(p, false), "{p} должен игнорироваться");
        }
        for p in ["Отчёт.docx", "readme.md", "tmp/file.txt", "a.tmpl", "dollar$.docx", "lock.txt"] {
            assert!(!d.is_ignored(p, false), "{p} не должен игнорироваться");
        }
        // без встроенных ничего не игнорируется
        assert!(!r(&[], false).is_ignored(".~lock.a#", false));
    }

    #[test]
    fn user_patterns() {
        let x = r(&["*.log", "/build", "cache/", "**/node_modules", "!keep.log"], false);
        assert!(x.is_ignored("a.log", false) && x.is_ignored("deep/er/b.log", false));
        assert!(!x.is_ignored("keep.log", false), "отрицание возвращает файл");
        assert!(x.is_ignored("build", true) && x.is_ignored("build/out/a.o", false));
        assert!(!x.is_ignored("src/build", true), "шаблон с / в начале привязан к корню связи");
        assert!(x.is_ignored("cache", true) && x.is_ignored("cache/x", false));
        assert!(!x.is_ignored("cache", false), "шаблон с / в конце только для папок");
        assert!(x.is_ignored("a/node_modules/lib/i.js", false));
        assert_eq!(x.which("a.log", false).as_deref(), Some("*.log"));
        assert_eq!(x.which("a.txt", false), None);
        assert!(!x.is_ignored("", false));
    }

    #[test]
    fn validation() {
        assert!(validate("*.log").is_ok());
        assert!(validate("a/**/b").is_ok());
        assert!(validate("").is_err());
        assert!(validate("   ").is_err());
        assert!(validate("# note").is_err());
        // незакрытая `[` в gitignore обычный символ, а вот эти шаблоны разобрать нельзя
        assert!(validate("[").is_ok());
        for bad in ["{a", "a{b", "a\\", "[z-a]"] {
            assert!(validate(bad).is_err(), "{bad} должен отвергаться");
            assert!(Rules::build(&[bad.to_string()], false).is_err());
        }
    }

    #[test]
    fn filter_by_absolute_path() {
        let f = Filter {
            roots: vec![PathBuf::from("/home/u/Drive/Docs")],
            rules: r(&["*.log"], true),
        };
        assert!(f.ignored(Path::new("/home/u/Drive/Docs/a/.~lock.x#")));
        assert!(f.ignored(Path::new("/home/u/Drive/Docs/run.log")));
        assert!(!f.ignored(Path::new("/home/u/Drive/Docs/a.docx")));
        assert!(!f.ignored(Path::new("/elsewhere/run.log")), "вне связей не наше дело");
        assert!(!Filter::default().ignored(Path::new("/x/.~lock.a#")));
    }
}
