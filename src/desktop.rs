//! Мелочи рабочего стола: открыть ссылку в браузере, автозапуск при входе, файл отчёта в «Загрузках».
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Окружение AppImage (библиотеки, пути внутри образа) ломает системные `xdg-open` и браузеры: убираем его.
pub fn clean_env(cmd: &mut Command) {
    for k in [
        "LD_LIBRARY_PATH", "LD_PRELOAD", "APPDIR", "APPIMAGE", "ARGV0", "OWD", "GDK_PIXBUF_MODULE_FILE", "GDK_PIXBUF_MODULEDIR",
        "GIO_EXTRA_MODULES", "GSETTINGS_SCHEMA_DIR", "GTK_PATH", "GTK_EXE_PREFIX", "GTK_DATA_PREFIX", "GTK_IM_MODULE_FILE",
        "PERLLIB", "PYTHONHOME", "PYTHONPATH", "QT_PLUGIN_PATH", "WEBKIT_EXEC_PATH", "WEBKIT_INJECTED_BUNDLE_PATH",
    ] {
        cmd.env_remove(k);
    }
    if let Ok(app) = std::env::var("APPDIR") {
        for k in ["PATH", "XDG_DATA_DIRS"] {
            if let Ok(v) = std::env::var(k) {
                let keep: Vec<&str> = v.split(':').filter(|d| !d.starts_with(&app)).collect();
                cmd.env(k, keep.join(":"));
            }
        }
    }
}

/// Открывает `url` в браузере по умолчанию. Пробует `xdg-open`, `gio open`, затем известные браузеры.
pub fn open_url(url: &str) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("только http и https".into());
    }
    let tries: [(&str, &[&str]); 8] = [
        ("xdg-open", &[]),
        ("gio", &["open"]),
        ("omarchy-launch-browser", &[]),
        ("sensible-browser", &[]),
        ("firefox", &[]),
        ("chromium", &[]),
        ("brave", &[]),
        ("google-chrome-stable", &[]),
    ];
    let mut last = "браузер не найден".to_string();
    for (prog, args) in tries {
        let mut cmd = Command::new(prog);
        cmd.args(args).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        clean_env(&mut cmd);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                last = format!("{prog}: {e}");
                continue;
            }
        };
        // быстрый выход с ошибкой = эта программа не справилась, пробуем следующую; долгий = браузер уже открылся
        let t = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(st)) if st.success() => return Ok(()),
                Ok(Some(st)) => {
                    last = format!("{prog}: {st}");
                    break;
                }
                Ok(None) if t.elapsed() > Duration::from_secs(3) => return Ok(()),
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => {
                    last = format!("{prog}: {e}");
                    break;
                }
            }
        }
    }
    Err(last)
}

// ---- автозапуск ----

fn home() -> Result<PathBuf, String> {
    std::env::var("HOME").map(PathBuf::from).map_err(|e| e.to_string())
}

fn autostart_file() -> Result<PathBuf, String> {
    Ok(home()?.join(".config/autostart/culumbus.desktop"))
}

fn daemon_unit_path() -> Result<PathBuf, String> {
    Ok(home()?.join(".config/systemd/user/culumbus.service"))
}

fn unit_exists() -> bool {
    daemon_unit_path().map_or(false, |p| p.is_file())
}

fn systemctl(args: &[&str]) -> bool {
    Command::new("systemctl").arg("--user").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map_or(false, |s| s.success())
}

/// Есть ли рабочий пользовательский systemd (на минимальных системах и в контейнерах его нет).
fn have_systemd() -> bool {
    systemctl(&["show-environment"])
}

/// Записывает юнит демона для постоянного пути к `culumbus` (не к временному монтированию AppImage).
pub fn write_daemon_unit() -> Result<PathBuf, String> {
    let exe = crate::config::service_exe()?;
    let unit = daemon_unit_path()?;
    std::fs::create_dir_all(unit.parent().unwrap()).map_err(|e| e.to_string())?;
    let text = format!(
        "[Unit]\nDescription=culumbus Google Drive sync daemon\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Service]\nExecStart={} daemon\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",
        exe.display()
    );
    std::fs::write(&unit, text).map_err(|e| format!("{}: {e}", unit.display()))?;
    Ok(unit)
}

/// Исполняемый файл, записанный в юните (`ExecStart=<путь> …`).
fn unit_exec(unit: &std::path::Path) -> Option<String> {
    let t = std::fs::read_to_string(unit).ok()?;
    let l = t.lines().find_map(|l| l.strip_prefix("ExecStart="))?;
    Some(l.split_whitespace().next()?.to_string())
}

/// Юниты, записанные старой версией из AppImage, указывают на исчезнувшее `/tmp/.mount_…`: переписываем их
/// на постоянный путь. Вызывается при старте демона; без постоянной копии ничего не делает.
pub fn heal_units(tray_on: bool) {
    let Ok(exe) = crate::config::service_exe() else { return };
    let exe = exe.display().to_string();
    // значок включён в настройках, а службы нет (AppImage на чистой системе, службы убрали вручную): создаём её
    if tray_on && have_systemd() && home().map_or(false, |h| !h.join(".config/systemd/user/culumbus-tray.service").exists()) {
        crate::tray::apply(true);
    }
    let stale = |u: &std::path::Path| unit_exec(u).map_or(false, |p| p != exe && (p.contains("/.mount_") || !std::path::Path::new(&p).exists()));
    let mut changed = false;
    if daemon_unit_path().map_or(false, |u| stale(&u)) && write_daemon_unit().is_ok() {
        changed = true;
    }
    let tray_stale = home().map_or(false, |h| stale(&h.join(".config/systemd/user/culumbus-tray.service")));
    if tray_stale && crate::tray::write_unit().is_ok() {
        changed = true;
        if changed {
            systemctl(&["daemon-reload"]);
        }
        if tray_on {
            systemctl(&["restart", "culumbus-tray.service"]);
        }
        return;
    }
    if changed {
        systemctl(&["daemon-reload"]);
    }
}

/// Запускается ли culumbus при входе в систему: службой systemd или ярлыком автозапуска окна.
pub fn autostart_enabled() -> bool {
    (unit_exists() && systemctl(&["is-enabled", "--quiet", "culumbus.service"])) || autostart_file().map_or(false, |p| p.is_file())
}

/// Путь к окну (AppImage), записанный самим окном.
fn window_cmd() -> Option<String> {
    let p = home().ok()?.join(".config/culumbus/window-cmd");
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && std::path::Path::new(s).exists())
        .or_else(|| ui_binary().map(|b| b.to_string_lossy().into_owned()))
}

/// First regular executable file `name` in the `:`-separated `path_var`.
pub fn find_in_path(name: &str, path_var: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    path_var.split(':').filter(|d| !d.is_empty()).map(|d| std::path::Path::new(d).join(name)).find(|p| std::fs::metadata(p).map_or(false, |m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// The packaged Slint window (`culumbus-ui`): in PATH, then the usual install places.
pub fn ui_binary() -> Option<PathBuf> {
    find_in_path("culumbus-ui", &std::env::var("PATH").unwrap_or_default()).or_else(|| {
        let local = home().ok().map(|h| h.join(".local/bin"));
        [Some(PathBuf::from("/usr/bin")), local].into_iter().flatten().map(|d| d.join("culumbus-ui")).find(|p| find_in_path("culumbus-ui", &p.parent().unwrap().to_string_lossy()).is_some())
    })
}

/// Автозапуск через службу systemd: она работает в любой среде (Hyprland, GNOME, KDE) и не зависит от того, читает ли
/// среда `~/.config/autostart`. Файл автозапуска окна остаётся запасным вариантом для систем без systemd.
pub fn set_autostart(on: bool) -> Result<(), String> {
    let file = autostart_file()?;
    if !on {
        if unit_exists() {
            systemctl(&["disable", "culumbus.service"]);
        }
        let _ = std::fs::remove_file(&file);
        return Ok(());
    }
    if have_systemd() {
        write_daemon_unit()?;
        systemctl(&["daemon-reload"]);
        if !systemctl(&["enable", "culumbus.service"]) {
            return Err("systemctl --user enable culumbus.service не удалось".into());
        }
        let _ = std::fs::remove_file(&file); // файл от версии 0.2.7: среда его часто не читает
        return Ok(());
    }
    let app = window_cmd().ok_or("нет systemd и нечего запускать: запустите окно AppImage")?;
    std::fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Culumbus\nComment=Google Drive sync\nComment[ru]=Синхронизация Google Drive\nComment[de]=Google-Drive-Synchronisierung\nExec=\"{app}\" --background\nIcon=io.github.wladmerk.culumbus\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    );
    std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))
}

// ---- отчёт файлом ----

/// Кладёт текст отчёта в «Загрузки» (или в домашнюю папку). Имя фиксированное по времени: путь задаёт не страница.
pub fn save_report(text: &str) -> Result<PathBuf, String> {
    let h = home()?;
    let dir = ["Downloads", "Загрузки"].iter().map(|d| h.join(d)).find(|d| d.is_dir()).unwrap_or(h);
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let path = dir.join(format!("culumbus-report-{secs}.md"));
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    // create_new: не перезаписываем чужой файл и не идём по ссылке, подложенной под это имя
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    #[test]
    fn find_in_path_picks_first_executable() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("culumbus-fip-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        for (d, n, m) in [(&a, "tool", 0o644), (&b, "tool", 0o755), (&a, "plain", 0o644), (&a, "both", 0o755), (&b, "both", 0o755)] {
            std::fs::write(d.join(n), "x").unwrap();
            std::fs::set_permissions(d.join(n), std::fs::Permissions::from_mode(m)).unwrap();
        }
        let pv = format!("{}:{}", a.display(), b.display());
        assert_eq!(super::find_in_path("tool", &pv), Some(b.join("tool")));
        assert_eq!(super::find_in_path("both", &pv), Some(a.join("both")));
        assert_eq!(super::find_in_path("plain", &pv), None);
        assert_eq!(super::find_in_path("nope", &pv), None);
        assert_eq!(super::find_in_path("both", ""), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    use super::*;

    #[test]
    fn only_web_links_are_opened() {
        assert!(open_url("file:///etc/passwd").is_err());
        assert!(open_url("javascript:alert(1)").is_err());
    }
}
