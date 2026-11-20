//! Окно culumbus. Оболочка ничего не синхронизирует: она находит (или запускает) демон `culumbus`,
//! берёт у него адрес веб-интерфейса с токеном и открывает его в окне.
//! Демон лежит в комплекте рядом с программой; если он уже работает (служба systemd), используется он.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

/// Окно спрятано в трей (закрыто крестиком при включённом значке).
static HIDDEN: AtomicBool = AtomicBool::new(false);

/// Демон, который запустили мы сами: при закрытии окна останавливаем его.
struct Started(Mutex<Option<Child>>);

/// Внешние ссылки (вход в Google, GitHub) открываются в обычном браузере, а не в этом окне.
const INIT_JS: &str = r#"
(() => {
  // сначала через оболочку, при сбое через демон: ссылка не должна «молча» не открыться
  const viaDaemon = (u) => fetch('/api/open-url', { method: 'POST', credentials: 'same-origin', headers: { 'X-Culumbus': '1', 'Content-Type': 'application/json' }, body: JSON.stringify({ url: u }) }).catch(() => {});
  const open = (u) => {
    u = String(u);
    try { window.__TAURI_INTERNALS__.invoke('open_external', { url: u }).catch(() => viaDaemon(u)); } catch (e) { viaDaemon(u); }
  };
  window.open = (u) => { if (u) open(u); return null; };
  document.addEventListener('click', (e) => {
    const a = e.target && e.target.closest && e.target.closest('a[href]');
    if (!a || !/^https?:/.test(a.href)) return;
    if (new URL(a.href).origin !== location.origin) { e.preventDefault(); open(a.href); }
  }, true);
})();
"#;

#[tauri::command]
fn open_external(url: String) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("only http and https".into());
    }
    // у AppImage своё окружение библиотек: с ним системный xdg-open и браузер не запускаются
    let mut last = String::new();
    for (prog, args) in [("xdg-open", &[][..]), ("gio", &["open"][..]), ("omarchy-launch-browser", &[][..]), ("sensible-browser", &[][..]), ("firefox", &[][..]), ("chromium", &[][..]), ("brave", &[][..])] {
        let mut cmd = Command::new(prog);
        cmd.args(args).arg(&url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        for k in ["LD_LIBRARY_PATH", "LD_PRELOAD", "GDK_PIXBUF_MODULE_FILE", "GIO_EXTRA_MODULES", "GSETTINGS_SCHEMA_DIR", "GTK_PATH", "GTK_EXE_PREFIX", "GTK_DATA_PREFIX", "GTK_IM_MODULE_FILE", "PERLLIB", "PYTHONHOME", "PYTHONPATH", "QT_PLUGIN_PATH", "WEBKIT_EXEC_PATH"] {
            cmd.env_remove(k);
        }
        if let Ok(app) = std::env::var("APPDIR") {
            for k in ["PATH", "XDG_DATA_DIRS"] {
                if let Ok(v) = std::env::var(k) {
                    cmd.env(k, v.split(':').filter(|d| !d.starts_with(&app)).collect::<Vec<_>>().join(":"));
                }
            }
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                last = format!("{prog}: {e}");
                continue;
            }
        };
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

/// `culumbus` из комплекта (рядом с исполняемым файлом), иначе из PATH.
fn bundled_bin() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("culumbus"))).filter(|p| p.is_file())
}

/// В AppImage комплектный `culumbus` лежит во временном монтировании, которое исчезает при выходе. Службы systemd (демон,
/// значок) запоминают путь запущенного `culumbus`, поэтому кладём постоянную копию в `~/.local/share/culumbus/bin/culumbus`
/// и запускаем демон оттуда. Копия обновляется, только если отличается (временный файл и rename: работающий файл не ломается).
fn stable_bin() -> Option<PathBuf> {
    static CACHE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let src = bundled_bin()?;
            let dst = PathBuf::from(std::env::var("HOME").ok()?).join(".local/share/culumbus/bin/culumbus");
            let same = std::fs::metadata(&src).ok()?.len() == std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0)
                && std::fs::read(&src).ok()? == std::fs::read(&dst).unwrap_or_default();
            if !same {
                std::fs::create_dir_all(dst.parent()?).ok()?;
                let tmp = dst.with_extension("new");
                std::fs::copy(&src, &tmp).ok()?;
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).ok()?;
                }
                std::fs::rename(&tmp, &dst).ok()?;
            }
            Some(dst)
        })
        .clone()
}

fn culumbus_bin() -> PathBuf {
    if std::env::var_os("APPIMAGE").is_some() {
        if let Some(b) = stable_bin() {
            return b;
        }
    }
    bundled_bin().unwrap_or_else(|| PathBuf::from("culumbus"))
}

fn reachable(addr: &SocketAddr) -> bool {
    TcpStream::connect_timeout(addr, Duration::from_millis(400)).is_ok()
}

/// Адрес интерфейса: `culumbus ui --print`. С запущенным демоном в нём одноразовый код входа (60 секунд, один раз);
/// без демона только адрес и порт, код надо запросить заново, когда демон поднимется.
fn ui_url(bin: &PathBuf) -> Result<String, String> {
    let out = Command::new(bin).args(["ui", "--print"]).output().map_err(|e| format!("cannot start culumbus ({}): {e}", bin.display()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    match text.lines().find(|l| l.starts_with("http://")) {
        Some(u) => Ok(u.trim().to_string()),
        None => Err(format!("culumbus did not print the interface address: {}", String::from_utf8_lossy(&out.stderr).trim())),
    }
}

fn unit_exists(name: &str) -> bool {
    std::env::var("HOME").map(|h| PathBuf::from(h).join(".config/systemd/user").join(name).is_file()).unwrap_or(false)
}

fn systemctl(args: &[&str]) -> std::io::Result<std::process::ExitStatus> {
    Command::new("systemctl").arg("--user").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status()
}

/// Находит или поднимает демон, возвращает адрес для окна.
fn connect(started: &Started) -> Result<(String, SocketAddr), String> {
    let bin = culumbus_bin();
    let mut url = ui_url(&bin)?;
    let host = url.trim_start_matches("http://").split('/').next().unwrap_or("").to_string();
    let addr = host.to_socket_addrs().ok().and_then(|mut a| a.next()).ok_or("invalid interface address")?;
    if !reachable(&addr) {
        if unit_exists("culumbus.service") {
            // служба переживёт закрытие окна: синхронизация в фоне продолжается
            let _ = systemctl(&["start", "culumbus.service"]);
        } else {
            let child = Command::new(&bin).arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| format!("cannot start the daemon: {e}"))?;
            *started.0.lock().unwrap() = Some(child);
        }
        let t = Instant::now();
        while !reachable(&addr) {
            if t.elapsed() > Duration::from_secs(20) {
                return Err("the daemon did not answer within 20 seconds. Try starting it in a terminal: culumbus daemon".into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    // код входа берём в самом конце: он одноразовый и живёт недолго, а ожидание демона могло занять до 20 секунд
    url = ui_url(&bin)?;
    // значок в трее: после «Выйти из culumbus» его служба остановлена, поднимаем её снова
    if tray_on() && unit_exists("culumbus-tray.service") {
        let _ = systemctl(&["start", "culumbus-tray.service"]);
    }
    Ok((url, addr))
}

/// Крестик прячет окно, только если значок в трее включён: иначе скрытое окно нельзя было бы вернуть.
fn tray_on() -> bool {
    Command::new(culumbus_bin()).args(["config", "get", "tray"]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim() == "on").unwrap_or(false)
}

/// AppImage сам в меню не встраивается: без `.desktop` и иконки оболочка не знает значка окна. Добавляем их при запуске.
fn integrate_desktop(exe: &PathBuf) {
    let Ok(home) = std::env::var("HOME") else { return };
    let home = PathBuf::from(home);
    let id = "io.github.wladmerk.culumbus";
    let icon = home.join(".local/share/icons/hicolor/256x256/apps").join(format!("{id}.png"));
    let entry = home.join(".local/share/applications").join(format!("{id}.desktop"));
    let write = |p: &PathBuf, data: &[u8]| {
        if std::fs::read(p).ok().as_deref() != Some(data) {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, data);
        }
    };
    // AppImage уже встроили другим средством (менеджер AppImage, ручной ярлык): второй пункт в меню не нужен
    let apps = home.join(".local/share/applications");
    let me = exe.to_string_lossy().to_string();
    let other = std::fs::read_dir(&apps).into_iter().flatten().flatten().map(|e| e.path()).any(|p| {
        // тот же AppImage (путь в `Exec=`) или то же приложение, встроенное менеджером с копией файла под другим именем
        // (Gear Lever: `culumbus.appimage_0.appimage`, но те же `StartupWMClass` и `X-AppImage-Name`)
        p != entry
            && p.extension().map_or(false, |x| x == "desktop")
            && std::fs::read_to_string(&p).map_or(false, |t| {
                t.lines().any(|l| (l.starts_with("Exec=") && l.contains(&me)) || l == "StartupWMClass=culumbus-app" || l == "X-AppImage-Name=culumbus")
            })
    });
    if other {
        let _ = std::fs::remove_file(&entry); // свой пункт, записанный раньше, убираем
        return;
    }
    write(&icon, include_bytes!("../icons/128x128@2x.png"));
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Culumbus\nComment=Google Drive sync\nComment[ru]=Синхронизация Google Drive\nComment[de]=Google-Drive-Synchronisierung\nExec=\"{}\"\nIcon={id}\nCategories=Network;FileTransfer;\nStartupWMClass=culumbus-app\nTerminal=false\n",
        exe.display()
    );
    write(&entry, text.as_bytes());
    // кэш значков иначе не знает о новой иконке до перезагрузки сеанса
    let _ = Command::new("gtk-update-icon-cache").args(["-f", "-t"]).arg(home.join(".local/share/icons/hicolor")).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let _ = Command::new("update-desktop-database").arg(home.join(".local/share/applications")).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// Без `install.sh` команды `culumbus` в PATH нет: даём ссылку на постоянную копию. Чужой файл с этим именем не трогаем.
fn link_cli() {
    let Ok(home) = std::env::var("HOME") else { return };
    let home = PathBuf::from(home);
    let target = home.join(".local/share/culumbus/bin/culumbus");
    let link = home.join(".local/bin/culumbus");
    if target.is_file() && std::fs::symlink_metadata(&link).is_err() {
        let _ = std::fs::create_dir_all(home.join(".local/bin"));
        let _ = std::os::unix::fs::symlink(&target, &link);
    }
}

/// Записывает путь к этому приложению: значок в трее открывает окно через него.
fn remember_self() {
    let me = std::env::var("APPIMAGE").ok().map(PathBuf::from).or_else(|| std::env::current_exe().ok());
    let dir = std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".config/culumbus"));
    if let (Some(me), Some(dir)) = (me, dir) {
        if std::env::var("APPIMAGE").is_ok() {
            integrate_desktop(&me);
            link_cli();
        }
        if dir.is_dir() {
            let _ = std::fs::write(dir.join("window-cmd"), me.to_string_lossy().as_bytes());
        }
    }
}

fn show(win: &tauri::WebviewWindow) {
    HIDDEN.store(false, Ordering::SeqCst);
    let _ = win.show();
    let _ = win.unminimize();
    let _ = win.set_focus();
}

fn main() {
    let app = tauri::Builder::default()
        // второй запуск (например, клик по значку в трее) только показывает уже открытое окно
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                show(&w);
            }
        }))
        .manage(Started(Mutex::new(None)))
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" && tray_on() {
                    api.prevent_close();
                    HIDDEN.store(true, Ordering::SeqCst);
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![open_external])
        .setup(|app| {
            // автозапуск при входе: окно не показываем, если есть значок, через который его можно открыть
            let background = std::env::args().any(|a| a == "--background") && tray_on();
            if background {
                HIDDEN.store(true, Ordering::SeqCst);
            }
            let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Culumbus")
                .visible(!background)
                .inner_size(1280.0, 860.0)
                .min_inner_size(900.0, 600.0)
                .initialization_script(INIT_JS)
                .build()?;
            remember_self();
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let started = handle.state::<Started>();
                let fail = |m: &str| {
                    let _ = win.eval(&format!("window.__fail({})", serde_json::to_string(m).unwrap_or_default()));
                };
                match connect(&started) {
                    // переход делает само окно, а не страница: куки интерфейса (SameSite=Strict) тогда не отбрасываются
                    Ok((url, addr)) => {
                        match url.parse() {
                            Ok(u) => {
                                if let Err(e) = win.navigate(u) {
                                    fail(&format!("cannot open the interface: {e}"));
                                }
                            }
                            Err(e) => fail(&format!("invalid address {url}: {e}")),
                        }
                        // демон остановлен («Выйти из culumbus» в трее, `culumbus stop`): закрываем и приложение.
                        // 8 секунд без ответа подряд, чтобы не уйти из-за быстрого перезапуска службы
                        let mut silent = 0;
                        loop {
                            std::thread::sleep(Duration::from_secs(2));
                            silent = if reachable(&addr) { 0 } else { silent + 1 };
                            if silent >= 4 {
                                handle.exit(0);
                                break;
                            }
                        }
                    }
                    Err(e) => fail(&e),
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("cannot create the window");
    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            if let Some(mut child) = handle.state::<Started>().0.lock().unwrap().take() {
                // вежливо: `culumbus stop` даёт демону закончить текущее действие; не вышел за 5 секунд, тогда kill
                let _ = Command::new(culumbus_bin()).arg("stop").stdout(Stdio::null()).stderr(Stdio::null()).status();
                let t = Instant::now();
                while child.try_wait().ok().flatten().is_none() && t.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(100));
                }
                if child.try_wait().ok().flatten().is_none() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    });
}
