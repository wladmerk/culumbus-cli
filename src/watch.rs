//! Слежение за локальными папками связей (inotify через крейт `notify`).
//! Событие только будит демон; что именно изменилось, решает обычный проход (скан диска и план):
//! событиям как источнику правды не доверяем (очередь может переполниться, события теряются).
//! Игнорируем открытия и чтения (их порождают наши же проходы) и наши временные файлы `.culumbus-tmp-*`.
use notify::{
    event::{AccessKind, AccessMode},
    Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher,
};
use crate::rules::Filter;
use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, RwLock},
};

fn is_ours(p: &Path) -> bool {
    p.file_name().and_then(|n| n.to_str()).map_or(false, |n| crate::scan::is_tmp(n))
}

/// После этого события нужен проход. `ignored`: путь под игнор-правилами (событие про него не будит демон).
pub fn relevant(ev: &Event, ignored: &dyn Fn(&Path) -> bool) -> bool {
    if ev.need_rescan() {
        return true; // очередь inotify переполнилась: что-то пропущено
    }
    let kind_ok = match &ev.kind {
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_) => true,
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        _ => false,
    };
    kind_ok && ev.paths.iter().any(|p| !is_ours(p) && !ignored(p))
}

pub struct Watch {
    w: RecommendedWatcher,
    dirs: HashSet<String>,
    /// Папки без подпапок (корневая папка для связи «файлы корня»).
    flat: HashSet<String>,
    /// Папки, за которыми следить не удалось (например, исчерпан лимит inotify): для них остаётся опрос.
    pub failed: Vec<String>,
}

impl Watch {
    /// `wake` вызывается из потока notify при каждом подходящем событии.
    pub fn new(wake: impl Fn() + Send + 'static, filter: Arc<RwLock<Filter>>) -> Result<Watch, String> {
        let w = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
            Ok(ev) if relevant(&ev, &|p| filter.read().map_or(false, |f| f.ignored(p))) => wake(),
            Ok(_) => {}
            Err(_) => wake(), // ошибка слежения: на всякий случай проверим сами
        })
        .map_err(|e| e.to_string())?;
        Ok(Watch { w, dirs: HashSet::new(), flat: HashSet::new(), failed: vec![] })
    }

    /// Привести набор наблюдаемых папок к `dirs`: новые добавить, убранные снять. Возвращает сообщения для журнала.
    pub fn sync_dirs(&mut self, dirs: &[String]) -> Vec<String> {
        let mut msgs = vec![];
        let want: HashSet<&String> = dirs.iter().collect();
        let gone: Vec<String> = self.dirs.iter().filter(|d| !want.contains(d)).cloned().collect();
        for d in gone {
            let _ = self.w.unwatch(Path::new(&d));
            self.dirs.remove(&d);
            self.failed.retain(|f| *f != d);
            msgs.push(format!("stopped watching {d}"));
        }
        for d in dirs {
            if self.dirs.contains(d) || self.failed.contains(d) {
                continue;
            }
            match self.w.watch(Path::new(d), RecursiveMode::Recursive) {
                Ok(()) => {
                    self.dirs.insert(d.clone());
                    msgs.push(format!("watching {d}"));
                }
                Err(e) => {
                    self.failed.push(d.clone());
                    msgs.push(format!("cannot watch {d} ({e}); polling only for it"));
                }
            }
        }
        msgs
    }

    /// То же для папок, за которыми следим только на одном уровне (без подпапок).
    pub fn sync_flat(&mut self, dirs: &[String]) -> Vec<String> {
        let mut msgs = vec![];
        let want: HashSet<&String> = dirs.iter().collect();
        let gone: Vec<String> = self.flat.iter().filter(|d| !want.contains(d)).cloned().collect();
        for d in gone {
            let _ = self.w.unwatch(Path::new(&d));
            self.flat.remove(&d);
            self.failed.retain(|f| *f != d);
            msgs.push(format!("stopped watching {d} (files only)"));
        }
        for d in dirs {
            if self.flat.contains(d) || self.failed.contains(d) {
                continue;
            }
            match self.w.watch(Path::new(d), RecursiveMode::NonRecursive) {
                Ok(()) => {
                    self.flat.insert(d.clone());
                    msgs.push(format!("watching {d} (files only)"));
                }
                Err(e) => {
                    self.failed.push(d.clone());
                    msgs.push(format!("cannot watch {d} ({e}); polling only for it"));
                }
            }
        }
        msgs
    }

    pub fn count(&self) -> usize {
        self.dirs.len() + self.flat.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, MetadataKind, ModifyKind};
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };

    fn ev(kind: EventKind, p: &str) -> Event {
        Event::new(kind).add_path(p.into())
    }

    fn relevant(ev: &Event) -> bool {
        super::relevant(ev, &|_| false)
    }

    #[test]
    fn filter() {
        assert!(relevant(&ev(EventKind::Create(CreateKind::File), "/a/b.txt")));
        assert!(relevant(&ev(EventKind::Modify(ModifyKind::Data(DataChange::Any)), "/a/b.txt")));
        assert!(relevant(&ev(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)), "/a/b.txt")));
        assert!(relevant(&ev(EventKind::Remove(notify::event::RemoveKind::File), "/a/b.txt")));
        assert!(relevant(&ev(EventKind::Access(AccessKind::Close(AccessMode::Write)), "/a/b.txt")));
        // под игнор-правилами событие не будит
        let f = Filter { roots: vec!["/a".into()], rules: crate::rules::Rules::default() };
        let by_filter = |e: &Event| super::relevant(e, &|p| f.ignored(p));
        assert!(!by_filter(&ev(EventKind::Create(CreateKind::File), "/a/.~lock.x.docx#")));
        assert!(by_filter(&ev(EventKind::Create(CreateKind::File), "/a/x.docx")));
        // чтения и открытия: наши же проходы
        assert!(!relevant(&ev(EventKind::Access(AccessKind::Open(AccessMode::Any)), "/a/b.txt")));
        assert!(!relevant(&ev(EventKind::Access(AccessKind::Close(AccessMode::Read)), "/a/b.txt")));
        // временный файл нашего скачивания; но переименование его в настоящее имя важно
        assert!(!relevant(&ev(EventKind::Create(CreateKind::File), "/a/.culumbus-tmp-abc")));
        let rename = Event::new(EventKind::Modify(ModifyKind::Name(notify::event::RenameMode::Both)))
            .add_path("/a/.culumbus-tmp-abc".into())
            .add_path("/a/b.txt".into());
        assert!(relevant(&rename));
        assert!(relevant(&Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)));
    }

    fn wait(rx: &mpsc::Receiver<()>, ms: u64) -> bool {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(ms) {
            if rx.recv_timeout(Duration::from_millis(50)).is_ok() {
                return true;
            }
        }
        false
    }

    #[test]
    fn real_inotify() {
        let d = std::env::temp_dir().join(format!("culumbus-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let (tx, rx) = mpsc::channel();
        let mut w = Watch::new(
            move || {
                let _ = tx.send(());
            },
            Arc::new(RwLock::new(Filter::default())),
        )
        .unwrap();
        let msgs = w.sync_dirs(&[d.to_string_lossy().into_owned()]);
        assert_eq!(w.count(), 1, "{msgs:?}");
        assert!(!wait(&rx, 300), "тихая папка не должна будить");
        // файл в подпапке (рекурсия)
        std::fs::write(d.join("sub/a.txt"), "x").unwrap();
        assert!(wait(&rx, 3000), "создание файла в подпапке");
        while wait(&rx, 200) {}
        // наш временный файл не будит
        std::fs::write(d.join(".culumbus-tmp-1"), "x").unwrap();
        assert!(!wait(&rx, 500), "временный файл не должен будить");
        // удаление и новая подпапка с файлом (watch на неё добавляется на лету)
        std::fs::remove_file(d.join("sub/a.txt")).unwrap();
        assert!(wait(&rx, 3000), "удаление");
        while wait(&rx, 200) {}
        std::fs::create_dir(d.join("new")).unwrap();
        while wait(&rx, 300) {}
        std::fs::write(d.join("new/b.txt"), "x").unwrap();
        assert!(wait(&rx, 3000), "файл в новой подпапке");
        // снять наблюдение
        w.sync_dirs(&[]);
        assert_eq!(w.count(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }
}
