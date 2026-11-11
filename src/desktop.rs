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
    Ok(home()?.join(".config/autostart/gdsync.desktop"))
}

fn unit_exists() -> bool {
    home().map_or(false, |h| h.join(".config/systemd/user/gdsync.service").is_file())
}

fn systemctl(args: &[&str]) -> bool {
    Command::new("systemctl").arg("--user").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map_or(false, |s| s.success())
}

/// Запускается ли gdsync при входе в систему: службой systemd или ярлыком автозапуска окна.
pub fn autostart_enabled() -> bool {
    (unit_exists() && systemctl(&["is-enabled", "--quiet", "gdsync.service"])) || autostart_file().map_or(false, |p| p.is_file())
}

/// Путь к окну (AppImage), записанный самим окном; без него автозапуск возможен только службой.
fn window_cmd() -> Option<String> {
    let p = home().ok()?.join(".config/gdsync/window-cmd");
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty() && std::path::Path::new(s).exists())
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    let file = autostart_file()?;
    if !on {
        if unit_exists() {
            systemctl(&["disable", "gdsync.service"]);
        }
        let _ = std::fs::remove_file(&file);
        return Ok(());
    }
    if unit_exists() {
        if !systemctl(&["enable", "gdsync.service"]) {
            return Err("systemctl --user enable gdsync.service не удалось".into());
        }
        return Ok(());
    }
    let app = window_cmd().ok_or("нечего запускать: установите службу (gdsync service install) или запустите окно AppImage")?;
    std::fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=gdsync\nComment=Синхронизация Google Drive\nExec=\"{app}\" --background\nIcon=io.github.wladmerk.gdsync\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    );
    std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))
}

// ---- отчёт файлом ----

/// Кладёт текст отчёта в «Загрузки» (или в домашнюю папку). Имя фиксированное по времени: путь задаёт не страница.
pub fn save_report(text: &str) -> Result<PathBuf, String> {
    let h = home()?;
    let dir = ["Downloads", "Загрузки"].iter().map(|d| h.join(d)).find(|d| d.is_dir()).unwrap_or(h);
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let path = dir.join(format!("gdsync-report-{secs}.md"));
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_links_are_opened() {
        assert!(open_url("file:///etc/passwd").is_err());
        assert!(open_url("javascript:alert(1)").is_err());
    }
}
