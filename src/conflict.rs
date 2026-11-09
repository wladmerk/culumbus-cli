//! Политика конфликтов: чистая функция (политика, есть ли локально, есть ли в облаке) -> шаги.
//! Проигравшая сторона сначала сохраняется (SaveLocal/SaveCloud), и только потом затирается или удаляется.
//! ponytail: файлы; конфликты папок не решаются (sync пропускает их).
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Policy {
    Ask,
    KeepLocal,
    KeepCloud,
    KeepBoth,
}

impl FromStr for Policy {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "ask" => Ok(Policy::Ask),
            "keep_local" => Ok(Policy::KeepLocal),
            "keep_cloud" => Ok(Policy::KeepCloud),
            "keep_both" => Ok(Policy::KeepBoth),
            _ => Err(format!("unknown policy {s}: ask|keep_local|keep_cloud|keep_both")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Download,
    Upload,
    TrashCloud,
    TrashLocal,
    Forget,
    SaveCloud,
    SaveLocal,
    RenameLocal,
}

/// Шаги для конфликта. `local`/`cloud`: файл есть с этой стороны. Пусто = пропустить (ask).
pub fn steps(pol: Policy, local: bool, cloud: bool) -> Vec<Step> {
    use Policy::*;
    use Step::*;
    match (local, cloud, pol) {
        (_, _, Ask) | (false, false, _) => vec![],
        (true, true, KeepLocal) => vec![SaveCloud, Upload],
        (true, true, KeepCloud) => vec![SaveLocal, Download],
        // локальный уходит в сторону, на следующем проходе его выгрузит как новый файл
        (true, true, KeepBoth) => vec![RenameLocal, Download],
        (true, false, KeepLocal | KeepBoth) => vec![Upload],
        (true, false, KeepCloud) => vec![SaveLocal, TrashLocal],
        (false, true, KeepLocal) => vec![SaveCloud, TrashCloud],
        (false, true, KeepCloud | KeepBoth) => vec![Download],
    }
}

/// `a/b.docx` -> `a/b (conflict 7).docx`; без расширения: `Makefile (conflict 7)`.
pub fn conflict_name(path: &str, stamp: u64) -> String {
    let (dir, file) = match path.rsplit_once('/') {
        Some((d, f)) => (format!("{d}/"), f),
        None => (String::new(), path),
    };
    match file.rfind('.') {
        Some(i) if i > 0 => format!("{dir}{} (conflict {stamp}){}", &file[..i], &file[i..]),
        _ => format!("{dir}{file} (conflict {stamp})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Step::*;

    #[test]
    fn rules() {
        assert!(steps(Policy::Ask, true, true).is_empty());
        assert_eq!(steps(Policy::KeepLocal, true, true), vec![SaveCloud, Upload]);
        assert_eq!(steps(Policy::KeepCloud, true, true), vec![SaveLocal, Download]);
        assert_eq!(steps(Policy::KeepBoth, true, true), vec![RenameLocal, Download]);
        assert_eq!(steps(Policy::KeepBoth, true, false), vec![Upload]);
        assert_eq!(steps(Policy::KeepCloud, true, false), vec![SaveLocal, TrashLocal]);
        assert_eq!(steps(Policy::KeepLocal, false, true), vec![SaveCloud, TrashCloud]);
        assert_eq!(steps(Policy::KeepBoth, false, true), vec![Download]);
        // удаляющий шаг всегда после сохранения копии
        for p in [Policy::KeepLocal, Policy::KeepCloud, Policy::KeepBoth] {
            for (l, c) in [(true, true), (true, false), (false, true)] {
                let s = steps(p, l, c);
                if let Some(i) = s.iter().position(|x| matches!(x, TrashLocal | TrashCloud)) {
                    assert!(s[..i].iter().any(|x| matches!(x, SaveLocal | SaveCloud)));
                }
            }
        }
        assert_eq!("keep_both".parse::<Policy>(), Ok(Policy::KeepBoth));
        assert!("x".parse::<Policy>().is_err());
        assert_eq!(conflict_name("a/b.docx", 7), "a/b (conflict 7).docx");
        assert_eq!(conflict_name("Makefile", 7), "Makefile (conflict 7)");
        assert_eq!(conflict_name(".bashrc", 7), ".bashrc (conflict 7)");
    }
}
