//! Переход с прежнего имени `gdsync` (до 0.3.0) на `culumbus`: переносит каталоги настроек и данных, останавливает и убирает
//! старые службы systemd и ярлыки, записывает новые службы. Вызывается при каждом запуске, но работает только пока
//! остались следы старого имени; вход в Google, связи и настройки при этом сохраняются (каталоги именно переносятся).
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

fn ctl(args: &[&str]) -> bool {
    Command::new("systemctl").arg("--user").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map_or(false, |s| s.success())
}

/// Переносит содержимое `old` в `new`: что уже есть в `new`, не трогаем (там свежее), остальное переименовываем.
/// Пустой `old` убираем, остаток откладываем в `old.migrated`. Возвращает число перенесённых записей.
fn merge_dir(old: &Path, new: &Path) -> usize {
    if !old.is_dir() {
        return 0;
    }
    if std::fs::create_dir_all(new).is_err() {
        return 0;
    }
    let mut moved = 0;
    if let Ok(rd) = std::fs::read_dir(old) {
        for e in rd.flatten() {
            let to = new.join(e.file_name());
            if !to.exists() && std::fs::rename(e.path(), &to).is_ok() {
                moved += 1;
            }
        }
    }
    if std::fs::remove_dir(old).is_err() {
        // остались записи, которые уже есть в новом каталоге: ничего не удаляем, но откладываем в сторону,
        // чтобы переход не повторялся при каждом запуске
        let mut aside = old.as_os_str().to_owned();
        aside.push(".migrated");
        let _ = std::fs::rename(old, PathBuf::from(aside));
    }
    moved
}

/// Старый демон без systemd (его запустило окно): просим остановиться по старому сокету.
fn stop_old_daemon(home: &Path) {
    let sock = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(r) => PathBuf::from(r).join("gdsync.sock"),
        None => home.join(".config/gdsync/gdsync.sock"),
    };
    let Ok(mut s) = UnixStream::connect(&sock) else { return };
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    if s.write_all(b"{\"cmd\":\"stop\"}\n").is_ok() {
        let mut line = String::new();
        let _ = BufReader::new(s).read_line(&mut line);
    }
}

/// Запущены ли мы под старым именем (`gdsync` как ссылка на новую программу, например из старой службы): тогда
/// службу, которой мы сами являемся, останавливать нельзя.
fn started_as_old_name() -> bool {
    std::env::args_os().next().and_then(|a| Path::new(&a).file_name().map(|n| n == "gdsync")).unwrap_or(false)
}

/// Выполняет переход, если остались следы старого имени. Для тестов и ручных каталогов (`CULUMBUS_DIR`, `CULUMBUS_DATA`,
/// `CULUMBUS_SOCK`) ничего не делает.
pub fn migrate() {
    if ["CULUMBUS_DIR", "CULUMBUS_DATA", "CULUMBUS_SOCK"].iter().any(|k| std::env::var_os(k).is_some()) {
        return;
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return };
    let (old_cfg, new_cfg) = (home.join(".config/gdsync"), home.join(".config/culumbus"));
    let (old_data, new_data) = (home.join(".local/share/gdsync"), home.join(".local/share/culumbus"));
    let units = home.join(".config/systemd/user");
    let (old_daemon, old_tray) = (units.join("gdsync.service"), units.join("gdsync-tray.service"));
    let old_files = [
        home.join(".config/autostart/gdsync.desktop"),
        home.join(".local/share/applications/io.github.wladmerk.gdsync.desktop"),
        home.join(".local/share/icons/hicolor/256x256/apps/io.github.wladmerk.gdsync.png"),
    ];
    if !(old_cfg.is_dir() || old_data.is_dir() || old_daemon.is_file() || old_tray.is_file() || old_files.iter().any(|f| f.exists())) {
        return;
    }

    // 1. Остановить старые службы и демон, чтобы два демона не работали с одной базой и одним портом.
    let was_daemon_on = old_daemon.is_file() && ctl(&["is-enabled", "--quiet", "gdsync.service"]);
    let was_tray_on = old_tray.is_file() && ctl(&["is-enabled", "--quiet", "gdsync-tray.service"]);
    let own_service = started_as_old_name();
    for (unit, file) in [("gdsync.service", &old_daemon), ("gdsync-tray.service", &old_tray)] {
        if file.is_file() {
            ctl(&if own_service { vec!["disable", unit] } else { vec!["disable", "--now", unit] });
        }
    }
    if !own_service {
        stop_old_daemon(&home);
    }

    // 2. Перенести каталоги (вход, ключи, база, связи, копии конфликтов). Старая постоянная копия программы не нужна.
    let _ = std::fs::remove_dir_all(old_data.join("bin"));
    // `window-cmd` указывает на старый AppImage, который про новый каталог не знает: не переносим, новое окно запишет своё
    // (пока файла нет, клик по значку открывает интерфейс в браузере).
    let stale_window = old_cfg.join("window-cmd").is_file() && !new_cfg.join("window-cmd").exists();
    let mut moved = merge_dir(&old_cfg, &new_cfg) + merge_dir(&old_data, &new_data);
    if stale_window && std::fs::remove_file(new_cfg.join("window-cmd")).is_ok() {
        moved -= 1;
    }

    // 3. Убрать старые юниты и ярлыки (окно при запуске создаст свой ярлык под новым именем).
    for f in [&old_daemon, &old_tray].into_iter().chain(old_files.iter()) {
        let _ = std::fs::remove_file(f);
    }
    ctl(&["daemon-reload"]);

    // 4. Вернуть то, что было включено, под новым именем.
    if was_daemon_on && crate::desktop::write_daemon_unit().is_ok() {
        ctl(&["daemon-reload"]);
        ctl(&["enable", "culumbus.service"]);
        if !own_service {
            ctl(&["start", "culumbus.service"]);
        }
    }
    if was_tray_on && crate::tray::write_unit().is_ok() {
        ctl(&["daemon-reload"]);
        ctl(&["enable", "culumbus-tray.service"]);
        if !own_service {
            ctl(&["start", "culumbus-tray.service"]);
        }
    }
    eprintln!("culumbus: moved from the old name gdsync ({moved} item(s) of settings and data); old services and shortcuts removed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_new_and_moves_the_rest() {
        let d = std::env::temp_dir().join(format!("culumbus-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (old, new) = (d.join("old"), d.join("new"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("state.db"), "db").unwrap();
        std::fs::write(old.join("window-cmd"), "old").unwrap();
        std::fs::write(new.join("window-cmd"), "new").unwrap();
        assert_eq!(merge_dir(&old, &new), 1);
        assert_eq!(std::fs::read_to_string(new.join("state.db")).unwrap(), "db");
        assert_eq!(std::fs::read_to_string(new.join("window-cmd")).unwrap(), "new", "свежее не затираем");
        assert!(d.join("old.migrated/window-cmd").exists(), "остаток старого откладывается, а не удаляется");
        assert!(!old.exists());
        assert_eq!(merge_dir(&d.join("none"), &new), 0);
        let _ = std::fs::remove_dir_all(&d);
    }
}
