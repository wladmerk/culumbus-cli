//! Значок в системном трее (`culumbus tray`): отдельный процесс, который опрашивает демона и рисует состояние.
//! Протокол StatusNotifierItem (GNOME с расширением AppIndicator, KDE, waybar/другие панели с модулем tray).
//! Значок: синий с галочкой (всё хорошо), вращающиеся стрелки (идёт синхронизация), серый с паузой (пауза),
//! серый с крестиком (демон не запущен), красная точка с «!» (проблема или конфликт, нужен вход).
use crate::{config, daemon, state};
use ksni::blocking::TrayMethods;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Look {
    Ok,
    Syncing,
    Paused,
    /// Every account is paused on its own (the global pause is off); drawn like `Paused`.
    PausedAccounts,
    Offline,
    Problem,
}

/// " (на паузе: N из M)" when only some of the accounts are paused, else an empty string.
pub fn pause_suffix(s: &Value) -> String {
    let (ap, at) = (s["accounts_paused"].as_i64().unwrap_or(0), s["accounts_total"].as_i64().unwrap_or(0));
    if ap > 0 && ap < at { format!(" (на паузе: {ap} из {at})") } else { String::new() }
}

/// Состояние значка по ответу демона `status` (None: демон не отвечает).
pub fn classify(status: Option<&Value>, signed_in: bool) -> (Look, String) {
    let Some(s) = status else {
        return (Look::Offline, "Демон не запущен".into());
    };
    if !signed_in || s["state"] == "needs_reauth" {
        return (Look::Problem, "Нужен вход в Google".into());
    }
    let (ap, at) = (s["accounts_paused"].as_i64().unwrap_or(0), s["accounts_total"].as_i64().unwrap_or(0));
    if s["paused"].as_bool().unwrap_or(false) {
        return (Look::Paused, "Синхронизация на паузе".into());
    }
    if at > 0 && ap == at {
        return (Look::PausedAccounts, "Все аккаунты на паузе".into());
    }
    let some = pause_suffix(s);
    let p = &s["progress"];
    if p["active"].as_bool().unwrap_or(false) {
        let (done, total) = (p["done"].as_i64().unwrap_or(0), p["total"].as_i64().unwrap_or(0));
        return (Look::Syncing, format!("{}{some}", if total > 0 { format!("Синхронизация: {done} из {total}") } else { "Синхронизация…".into() }));
    }
    if !s["crash"].is_null() {
        return (Look::Problem, format!("Была авария: откройте интерфейс и отправьте отчёт{some}"));
    }
    if s["state"] == "error" {
        return (Look::Problem, format!("Ошибка последнего прохода{some}"));
    }
    let waiting = s["last_pass"]["result"]["reports"].as_array().map_or(0, |rs| rs.iter().map(|r| r["pending"].as_i64().unwrap_or(0)).sum::<i64>());
    if waiting > 0 {
        return (Look::Problem, format!("Конфликтов ждёт вашего решения: {waiting}{some}"));
    }
    let bad = s["last_pass"]["result"]["reports"].as_array().map_or(false, |rs| {
        rs.iter().any(|r| {
            !r["error"].is_null() || r["errors"].as_array().map_or(false, |e| !e.is_empty()) || !r["guard"].is_null() || r["conflicts"].as_i64().unwrap_or(0) > 0
        })
    });
    if bad {
        return (Look::Problem, format!("Есть проблемы или конфликты: откройте журнал{some}"));
    }
    (Look::Ok, format!("Всё синхронизировано{some}"))
}

// ---- рисование значка ----

const WHITE: [u8; 3] = [255, 255, 255];
const RED: [u8; 3] = [0xE5, 0x48, 0x4D];

/// Цвета значка: основной фон, фон «неактивных» состояний (пауза, нет демона) и рисунок поверх фона.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Palette {
    pub base: [u8; 3],
    pub idle: [u8; 3],
    pub glyph: [u8; 3],
}

impl Palette {
    /// Цветной значок (синий).
    pub const COLOR: Palette = Palette { base: [0x45, 0x72, 0xB8], idle: [0x7A, 0x82, 0x8C], glyph: WHITE };
    /// Тёмный монохромный значок (для светлой панели).
    pub const DARK: Palette = Palette { base: [0x23, 0x27, 0x2C], idle: [0x7A, 0x82, 0x8C], glyph: WHITE };
    /// Светлый монохромный значок (для тёмной панели).
    pub const LIGHT: Palette = Palette { base: [0xF0, 0xF2, 0xF5], idle: [0xA4, 0xAB, 0xB4], glyph: [0x1B, 0x1E, 0x22] };
}

/// Палитра по настройке `tray-style` (auto | light | dark | color); `dark_desktop`: у рабочего стола тёмная тема.
pub fn palette(style: &str, dark_desktop: bool) -> Palette {
    match style {
        "color" => Palette::COLOR,
        "light" => Palette::LIGHT,
        "dark" => Palette::DARK,
        _ => {
            if dark_desktop {
                Palette::LIGHT
            } else {
                Palette::DARK
            }
        }
    }
}

/// Тёмная ли тема рабочего стола: портал freedesktop (GNOME, KDE и др.), затем gsettings. Неизвестно: считаем тёмной.
pub fn desktop_is_dark() -> bool {
    let run = |cmd: &str, args: &[&str]| std::process::Command::new(cmd).args(args).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    if let Some(o) = run(
        "gdbus",
        &["call", "--session", "--dest", "org.freedesktop.portal.Desktop", "--object-path", "/org/freedesktop/portal/desktop", "--method", "org.freedesktop.portal.Settings.ReadOne", "org.freedesktop.appearance", "color-scheme"],
    ) {
        if let Some(n) = o.split("uint32").nth(1).and_then(|t| t.trim_start().chars().next()) {
            return n == '1';
        }
    }
    if let Some(o) = run("gsettings", &["get", "org.gnome.desktop.interface", "color-scheme"]) {
        return o.contains("dark");
    }
    true
}

fn seg_dist(x: f32, y: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    ((x - (a.0 + t * dx)).powi(2) + (y - (a.1 + t * dy)).powi(2)).sqrt()
}

fn in_rrect(x: f32, y: f32) -> bool {
    let (hx, hy, r) = (0.46f32, 0.46f32, 0.22f32);
    let (qx, qy) = ((x - 0.5).abs() - (hx - r), (y - 0.5).abs() - (hy - r));
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r <= 0.0
}

fn in_triangle(p: (f32, f32), a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> bool {
    let s = |p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)| (p1.0 - p3.0) * (p2.1 - p3.1) - (p2.0 - p3.0) * (p1.1 - p3.1);
    let (d1, d2, d3) = (s(p, a, b), s(p, b, c), s(p, c, a));
    !((d1 < 0.0 || d2 < 0.0 || d3 < 0.0) && (d1 > 0.0 || d2 > 0.0 || d3 > 0.0))
}

fn ring_point(deg: f32, r: f32) -> (f32, f32) {
    let a = deg.to_radians();
    (0.5 + r * a.cos(), 0.5 + r * a.sin())
}

/// Цвет точки значка (прямой RGBA) или None, если прозрачная.
fn sample(look: Look, pal: Palette, x: f32, y: f32) -> Option<[u8; 4]> {
    if !in_rrect(x, y) {
        return None;
    }
    let base = if matches!(look, Look::Paused | Look::PausedAccounts | Look::Offline) { pal.idle } else { pal.base };
    let mut c = base;
    let stroke = 0.045f32;
    let glyph = match look {
        Look::Ok | Look::Problem => {
            let sh = if look == Look::Problem { (-0.05, -0.05) } else { (0.0, 0.0) };
            let (a, b, d) = ((0.27 + sh.0, 0.52 + sh.1), (0.43 + sh.0, 0.68 + sh.1), (0.74 + sh.0, 0.34 + sh.1));
            seg_dist(x, y, a, b) <= stroke * 1.3 || seg_dist(x, y, b, d) <= stroke * 1.3
        }
        Look::Syncing => {
            let r = 0.22f32;
            let d = ((x - 0.5).powi(2) + (y - 0.5).powi(2)).sqrt();
            let mut ang = (y - 0.5).atan2(x - 0.5).to_degrees();
            if ang < 0.0 {
                ang += 360.0;
            }
            let arc = (d - r).abs() <= 0.04 && ((30.0..=165.0).contains(&ang) || (210.0..=345.0).contains(&ang));
            let head = |end: f32| {
                let tip = ring_point(end + 26.0, r);
                in_triangle((x, y), ring_point(end - 2.0, r + 0.1), ring_point(end - 2.0, r - 0.1), tip)
            };
            arc || head(165.0) || head(345.0)
        }
        Look::Paused | Look::PausedAccounts => ((0.32..=0.44).contains(&x) || (0.56..=0.68).contains(&x)) && (0.30..=0.70).contains(&y),
        Look::Offline => seg_dist(x, y, (0.32, 0.32), (0.68, 0.68)) <= stroke * 1.2 || seg_dist(x, y, (0.68, 0.32), (0.32, 0.68)) <= stroke * 1.2,
    };
    if glyph {
        c = pal.glyph;
    }
    if look == Look::Problem {
        let (bx, by) = (0.73f32, 0.73f32);
        if ((x - bx).powi(2) + (y - by).powi(2)).sqrt() <= 0.27 {
            c = RED;
            if seg_dist(x, y, (bx, 0.60), (bx, 0.74)) <= 0.035 || ((x - bx).powi(2) + (y - 0.85).powi(2)).sqrt() <= 0.045 {
                c = WHITE;
            }
        }
    }
    Some([c[0], c[1], c[2], 255])
}

/// Значок нужного размера в ARGB32 (порядок байт сети), с 4×4 сглаживанием.
pub fn render(look: Look, pal: Palette, size: u32) -> ksni::Icon {
    const N: u32 = 4;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
            for sy in 0..N {
                for sx in 0..N {
                    let x = (px as f32 + (sx as f32 + 0.5) / N as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / N as f32) / size as f32;
                    if let Some(c) = sample(look, pal, x, y) {
                        r += c[0] as u32;
                        g += c[1] as u32;
                        b += c[2] as u32;
                        a += 1;
                    }
                }
            }
            let n = N * N;
            let (alpha, div) = (a * 255 / n, a.max(1));
            data.extend_from_slice(&[alpha as u8, (r / div) as u8, (g / div) as u8, (b / div) as u8]);
        }
    }
    ksni::Icon { width: size as i32, height: size as i32, data }
}

// ---- сам значок ----

struct GdTray {
    lang: &'static str,
    look: Look,
    text: String,
    pal: Palette,
}

/// Окно приложения (AppImage), если оно установлено: оно само записывает свой путь в `window-cmd`.
fn window_cmd() -> Option<std::path::PathBuf> {
    let from_file = config::dir().ok().and_then(|d| std::fs::read_to_string(d.join("window-cmd")).ok()).map(|s| std::path::PathBuf::from(s.trim())).filter(|p| p.is_file());
    // window-cmd wins; otherwise the packaged Slint window (culumbus-ui), if installed
    from_file.or_else(crate::desktop::ui_binary)
}

fn open_ui() {
    // окно приложения: второй запуск только поднимает уже открытое окно; без окна открывать нечего
    match window_cmd() {
        Some(w) => {
            let mut cmd = std::process::Command::new(&w);
            // only an AppImage needs extract-and-run; a plain binary starts as is
            if w.to_string_lossy().to_lowercase().ends_with(".appimage") {
                cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
            }
            let _ = cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
        }
        None => eprintln!("tray: the window is not installed"),
    }
}

fn ask(cmd: &str) {
    let cmd = cmd.to_string();
    std::thread::spawn(move || {
        let _ = daemon::request(&json!({ "cmd": cmd }), Duration::from_secs(3600));
    });
}

impl ksni::Tray for GdTray {
    fn id(&self) -> String {
        "culumbus".into()
    }
    fn title(&self) -> String {
        "culumbus".into()
    }
    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }
    fn status(&self) -> ksni::Status {
        if self.look == Look::Problem {
            ksni::Status::NeedsAttention
        } else {
            ksni::Status::Active
        }
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        [22, 32, 48, 64].iter().map(|&s| render(self.look, self.pal, s)).collect()
    }
    fn attention_icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon_pixmap()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "culumbus".into(), description: self.text.clone(), icon_name: String::new(), icon_pixmap: vec![] }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        open_ui();
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        let tr = |s: &str| crate::i18n::tr(self.lang, s);
        let paused = self.look == Look::Paused;
        let sync_off = matches!(self.look, Look::Paused | Look::PausedAccounts);
        // only `Paused` is the global pause; `PausedAccounts` keeps the item as "Пауза"
        let offline = self.look == Look::Offline;
        vec![
            StandardItem { label: self.text.clone(), enabled: false, ..Default::default() }.into(),
            MenuItem::Separator,
            StandardItem { label: tr("Открыть culumbus"), activate: Box::new(|_: &mut Self| open_ui()), ..Default::default() }.into(),
            StandardItem {
                label: tr("Синхронизировать сейчас"),
                enabled: !sync_off && !offline,
                activate: Box::new(|_: &mut Self| ask("sync")),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: tr(if paused { "Продолжить" } else { "Пауза" }),
                enabled: !offline,
                activate: Box::new(move |_: &mut Self| ask(if paused { "resume" } else { "pause" })),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: tr("Выйти из culumbus"),
                activate: Box::new(|_: &mut Self| {
                    // демон останавливается чисто (код 0), systemd его не перезапускает; на следующем входе всё запустится снова
                    let _ = daemon::request(&json!({"cmd": "stop"}), Duration::from_secs(30));
                    std::process::exit(0);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: tr("Скрыть значок"),
                activate: Box::new(|_: &mut Self| {
                    if let Ok(conn) = state::open_db(&config::db_path().unwrap_or_default().to_string_lossy()) {
                        let _ = config::set(&conn, "tray", "off");
                    }
                    apply(false);
                    std::process::exit(0);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

fn tray_pal(handle: &ksni::blocking::Handle<GdTray>) -> Palette {
    handle.update(|t| t.pal).unwrap_or(Palette::DARK)
}

fn tray_enabled(conn: &rusqlite::Connection) -> bool {
    config::get(conn, "tray").map_or(false, |v| v == "on")
}

/// Соединение D-Bus, которому сейчас принадлежит StatusNotifierWatcher (его держит панель: waybar, расширение GNOME и т.д.).
/// Формат списка значков у панелей разный, поэтому по нему не судим: следим только за сменой владельца.
fn watcher_owner() -> Option<String> {
    let o = std::process::Command::new("busctl")
        .args(["--user", "call", "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetNameOwner", "s", "org.kde.StatusNotifierWatcher"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

/// Seconds after the first registration at which the icon is announced again (once each).
const REANNOUNCE_AT: [u64; 2] = [5, 20];

#[derive(Debug, PartialEq, Clone, Copy)]
enum Reannounce {
    Timed,
    DaemonUp,
}

impl Reannounce {
    fn name(self) -> &'static str {
        match self {
            Reannounce::Timed => "timed",
            Reannounce::DaemonUp => "daemon up",
        }
    }
}

/// Why the icon should be announced again now, if at all: `elapsed` seconds since registration, `timed_done`
/// scheduled announcements already made, `came_up` the daemon answered for the first time after being unreachable.
fn reannounce_reason(elapsed: u64, timed_done: usize, came_up: bool) -> Option<Reannounce> {
    if came_up {
        return Some(Reannounce::DaemonUp);
    }
    REANNOUNCE_AT.get(timed_done).filter(|&&at| elapsed >= at).map(|_| Reannounce::Timed)
}

fn spawn_tray(tray: GdTray) -> Result<ksni::blocking::Handle<GdTray>, String> {
    tray.spawn().map_err(|e| format!("cannot show the tray icon: {e} (a StatusNotifier host is needed: GNOME requires the AppIndicator extension)"))
}

/// `culumbus tray`: работает, пока настройка `tray` равна `on`; сам завершается, когда её выключают.
pub fn run() -> Result<(), String> {
    let conn = state::open_db(&config::db_path()?.to_string_lossy())?;
    let mut dark = desktop_is_dark();
    let style_now = |conn: &rusqlite::Connection| config::get(conn, "tray-style").unwrap_or_else(|_| "auto".into());
    let lang0 = crate::i18n::current(&conn);
    let tray = GdTray { lang: lang0, look: Look::Offline, text: crate::i18n::tr(lang0, "Запуск…"), pal: palette(&style_now(&conn), dark) };
    let mut handle = spawn_tray(tray)?;
    eprintln!("tray: icon registered");
    let mut last = (Look::Offline, String::new(), tray_pal(&handle), lang0);
    let mut announced = 0usize; // re-announcements made in total (for the log)
    let mut timed_done = 0usize; // scheduled ones (5 s, 20 s) made
    let mut was_down = false; // the daemon did not answer at some tick
    let mut up_done = false; // the one re-announcement for "daemon came up" was made
    let mut daemon_seen = false;
    let mut tick = 0u32;
    let started = std::time::Instant::now();
    let watcher0 = watcher_owner();
    loop {
        tick += 1;
        if tick % 3 == 0 {
            dark = desktop_is_dark(); // тему проверяем реже: это внешний вызов
        }
        let pal = palette(&style_now(&conn), dark);
        let status = daemon::request(&json!({"cmd": "status"}), Duration::from_secs(2)).ok();
        if status.is_none() {
            was_down = true;
        }
        let came_up = status.is_some() && was_down && !up_done;
        if status.is_some() && !daemon_seen {
            daemon_seen = true;
            eprintln!("tray: daemon ready after {}s", started.elapsed().as_secs());
        }
        let signed_in = config::dir().map_or(false, |d| config::any_token_in(&d));
        let (mut look0, mut text0) = classify(status.as_ref(), signed_in);
        // проблема в одном из аккаунтов (нужен вход или сбой прохода) важнее «всё синхронизировано»
        if look0 == Look::Ok {
            if let Ok(a) = config::accounts(&conn) {
                if let Some(bad) = a.iter().find(|a| a.state != "ok") {
                    look0 = Look::Problem;
                    text0 = format!("Проблема с аккаунтом: {}{}", bad.label, status.as_ref().map(pause_suffix).unwrap_or_default());
                }
            }
        }
        let lang = crate::i18n::current(&conn);
        let now = (look0, crate::i18n::tr(lang, &text0), pal, lang);
        if now != last {
            let (look, text, pal, lang) = now.clone();
            if handle.update(|t| {
                t.look = look;
                t.text = text;
                t.pal = pal;
                t.lang = lang;
            })
            .is_none()
            {
                return Err("the tray service stopped".into());
            }
            last = now;
        }
        if !tray_enabled(&conn) {
            handle.shutdown().wait();
            return Ok(());
        }
        // some hosts (GNOME AppIndicator) keep a registered icon invisible after a restart: announce it again twice
        if let Some(reason) = reannounce_reason(started.elapsed().as_secs(), timed_done, came_up) {
            announced += 1;
            match reason {
                Reannounce::DaemonUp => up_done = true,
                Reannounce::Timed => timed_done += 1,
            }
            handle.shutdown().wait();
            let (look, text, pal, lang) = last.clone();
            handle = spawn_tray(GdTray { lang, look, text, pal })?;
            eprintln!("tray: re-announced icon ({announced}, {})", reason.name());
        }
        // панель (waybar и др.) могла стартовать или перезапуститься уже после нас: наш значок остался у прежнего
        // владельца и нигде не виден. Владелец watcher сменился: выходим с ошибкой, служба поднимет значок заново
        let owner = watcher_owner();
        if owner.is_some() && owner != watcher0 {
            if watcher0.is_some() || started.elapsed() > Duration::from_secs(3) {
                return Err("the panel restarted its tray host: restarting the icon".into());
            }
        }
        std::thread::sleep(Duration::from_millis(if last.0 == Look::Syncing { 1000 } else { 2000 }));
    }
}

// ---- служба значка ----

fn unit_path() -> Result<std::path::PathBuf, String> {
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    Ok(std::path::PathBuf::from(home).join(".config/systemd/user/culumbus-tray.service"))
}

/// Записывает юнит службы значка для ЭТОГО бинарника (пользовательская служба systemd, стартует с графическим сеансом).
pub fn write_unit() -> Result<(), String> {
    let exe = config::service_exe()?;
    let unit = unit_path()?;
    std::fs::create_dir_all(unit.parent().unwrap()).map_err(|e| e.to_string())?;
    let text = format!(
        "[Unit]\nDescription=culumbus tray icon\nAfter=graphical-session.target culumbus.service\nPartOf=graphical-session.target\n\n\
         [Service]\nExecStart={} tray\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=graphical-session.target\n",
        exe.display()
    );
    std::fs::write(&unit, text).map_err(|e| format!("{}: {e}", unit.display()))
}

fn ctl(args: &[&str]) {
    let _ = std::process::Command::new("systemctl").arg("--user").args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}

/// Включает или выключает службу значка (после смены настройки `tray`). Ошибки systemd не критичны.
pub fn apply(on: bool) {
    if on {
        if write_unit().is_ok() {
            ctl(&["daemon-reload"]);
            ctl(&["enable", "culumbus-tray.service"]);
            ctl(&["restart", "culumbus-tray.service"]); // уже работающий значок должен подхватить новый бинарник
        }
    } else {
        ctl(&["disable", "--now", "culumbus-tray.service"]);
    }
}

/// Убирает юнит службы значка (при `service uninstall`).
pub fn remove_unit() {
    apply(false);
    if let Ok(p) = unit_path() {
        let _ = std::fs::remove_file(p);
    }
    ctl(&["daemon-reload"]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reannounce_schedule() {
        use Reannounce::*;
        assert_eq!(reannounce_reason(0, 0, false), None);
        assert_eq!(reannounce_reason(4, 0, false), None, "too early for the first");
        assert_eq!(reannounce_reason(5, 0, false), Some(Timed));
        assert_eq!(reannounce_reason(19, 1, false), None);
        assert_eq!(reannounce_reason(20, 1, false), Some(Timed), "second one at 20 s");
        assert_eq!(reannounce_reason(1000, 2, false), None, "only two scheduled");
        assert_eq!(reannounce_reason(2, 0, true), Some(DaemonUp), "daemon came up: at any time");
        assert_eq!(reannounce_reason(1000, 2, true), Some(DaemonUp), "even after the schedule ran out");
    }

    #[test]
    fn states_from_daemon_status() {
        let ok = json!({"state": "idle", "paused": false, "progress": {"active": false}, "last_pass": {"result": {"reports": [{"error": null, "errors": [], "guard": null, "conflicts": 0}]}}});
        assert_eq!(classify(Some(&ok), true).0, Look::Ok);
        assert_eq!(classify(None, true).0, Look::Offline);
        let mut crashed = ok.clone();
        crashed["crash"] = json!({"message": "boom"});
        assert_eq!(classify(Some(&crashed), true).0, Look::Problem, "была авария");
        assert_eq!(classify(Some(&ok), false).0, Look::Problem, "нет входа");
        let mut p = ok.clone();
        p["paused"] = json!(true);
        assert_eq!(classify(Some(&p), true).0, Look::Paused);
        let mut s = ok.clone();
        s["progress"] = json!({"active": true, "done": 3, "total": 10});
        assert_eq!(classify(Some(&s), true), (Look::Syncing, "Синхронизация: 3 из 10".into()));
        let mut c = ok.clone();
        c["last_pass"]["result"]["reports"][0]["conflicts"] = json!(2);
        assert_eq!(classify(Some(&c), true).0, Look::Problem, "конфликт");
        let mut g = ok.clone();
        g["last_pass"]["result"]["reports"][0]["guard"] = json!("stopped");
        assert_eq!(classify(Some(&g), true).0, Look::Problem, "защита от удалений");
        let mut w = ok.clone();
        w["last_pass"]["result"]["reports"][0]["pending"] = json!(2);
        assert_eq!(classify(Some(&w), true), (Look::Problem, "Конфликтов ждёт вашего решения: 2".into()), "ждут решения");
        let mut r = ok.clone();
        r["state"] = json!("needs_reauth");
        assert_eq!(classify(Some(&r), true).0, Look::Problem);
        let mut pa = s.clone();
        pa["paused"] = json!(true);
        assert_eq!(classify(Some(&pa), true).0, Look::Paused, "пауза важнее прохода");
        // pause of single accounts
        let mut a0 = ok.clone();
        a0["accounts_paused"] = json!(0);
        a0["accounts_total"] = json!(2);
        assert_eq!(classify(Some(&a0), true), (Look::Ok, "Всё синхронизировано".into()));
        let mut part = a0.clone();
        part["accounts_paused"] = json!(1);
        assert_eq!(classify(Some(&part), true), (Look::Ok, "Всё синхронизировано (на паузе: 1 из 2)".into()));
        assert_eq!(pause_suffix(&part), " (на паузе: 1 из 2)");
        assert_eq!(pause_suffix(&a0), "");
        let mut all = a0.clone();
        all["accounts_paused"] = json!(2);
        assert_eq!(classify(Some(&all), true), (Look::PausedAccounts, "Все аккаунты на паузе".into()));
        let mut both = all.clone();
        both["paused"] = json!(true);
        assert_eq!(classify(Some(&both), true), (Look::Paused, "Синхронизация на паузе".into()));
        let mut none = ok.clone();
        none["accounts_paused"] = json!(0);
        none["accounts_total"] = json!(0);
        assert_eq!(classify(Some(&none), true).0, Look::Ok, "нет аккаунтов");
    }

    #[test]
    fn icons_are_drawn() {
        for look in [Look::Ok, Look::Syncing, Look::Paused, Look::PausedAccounts, Look::Offline, Look::Problem] {
            let i = render(look, Palette::COLOR, 32);
            assert_eq!(i.data.len(), 32 * 32 * 4);
            assert_eq!(i.data[0], 0, "угол прозрачный");
            let centre = &i.data[((16 * 32 + 16) * 4) as usize..][..4];
            assert_eq!(centre[0], 255, "центр непрозрачный ({look:?})");
        }
        // у проблемы в правом нижнем углу красная точка
        let p = render(Look::Problem, Palette::COLOR, 64);
        let px = &p.data[((50 * 64 + 50) * 4) as usize..][..4];
        assert!(px[1] > 200 && px[2] < 120, "красный бейдж: {px:?}");
        // разные состояния выглядят по-разному
        assert_ne!(render(Look::Ok, Palette::COLOR, 32).data, render(Look::Paused, Palette::COLOR, 32).data);
        assert_ne!(render(Look::Ok, Palette::COLOR, 32).data, render(Look::Syncing, Palette::COLOR, 32).data);
        // светлая и тёмная палитры различаются, фон светлого значка светлый, тёмного тёмный
        let (l, d) = (render(Look::Ok, Palette::LIGHT, 32), render(Look::Ok, Palette::DARK, 32));
        let corner = |i: &ksni::Icon| i.data[((4 * 32 + 8) * 4 + 1) as usize];
        assert!(corner(&l) > 200 && corner(&d) < 80, "{} {}", corner(&l), corner(&d));
        assert_eq!(palette("auto", true), Palette::LIGHT);
        assert_eq!(palette("auto", false), Palette::DARK);
        assert_eq!(palette("color", true), Palette::COLOR);
        assert_eq!(palette("dark", true), Palette::DARK);
    }
}
