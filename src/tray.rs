//! Значок в системном трее (`gdsync tray`): отдельный процесс, который опрашивает демона и рисует состояние.
//! Протокол StatusNotifierItem (GNOME с расширением AppIndicator, KDE, waybar/другие панели с модулем tray).
//! Значок: синий с галочкой (всё хорошо), вращающиеся стрелки (идёт синхронизация), серый с паузой (пауза),
//! серый с крестиком (демон не запущен), красная точка с «!» (проблема или конфликт, нужен вход).
use crate::{config, daemon, state, web};
use ksni::blocking::TrayMethods;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Look {
    Ok,
    Syncing,
    Paused,
    Offline,
    Problem,
}

/// Состояние значка по ответу демона `status` (None: демон не отвечает).
pub fn classify(status: Option<&Value>, signed_in: bool) -> (Look, String) {
    let Some(s) = status else {
        return (Look::Offline, "Демон не запущен".into());
    };
    if !signed_in || s["state"] == "needs_reauth" {
        return (Look::Problem, "Нужен вход в Google".into());
    }
    if s["paused"].as_bool().unwrap_or(false) {
        return (Look::Paused, "Синхронизация на паузе".into());
    }
    let p = &s["progress"];
    if p["active"].as_bool().unwrap_or(false) {
        let (done, total) = (p["done"].as_i64().unwrap_or(0), p["total"].as_i64().unwrap_or(0));
        return (Look::Syncing, if total > 0 { format!("Синхронизация: {done} из {total}") } else { "Синхронизация…".into() });
    }
    if s["state"] == "error" {
        return (Look::Problem, "Ошибка последнего прохода".into());
    }
    let bad = s["last_pass"]["result"]["reports"].as_array().map_or(false, |rs| {
        rs.iter().any(|r| {
            !r["error"].is_null() || r["errors"].as_array().map_or(false, |e| !e.is_empty()) || !r["guard"].is_null() || r["conflicts"].as_i64().unwrap_or(0) > 0
        })
    });
    if bad {
        return (Look::Problem, "Есть проблемы или конфликты: откройте журнал".into());
    }
    (Look::Ok, "Всё синхронизировано".into())
}

// ---- рисование значка ----

const BLUE: [u8; 3] = [0x45, 0x72, 0xB8];
const GRAY: [u8; 3] = [0x7A, 0x82, 0x8C];
const WHITE: [u8; 3] = [255, 255, 255];
const RED: [u8; 3] = [0xE5, 0x48, 0x4D];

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
fn sample(look: Look, x: f32, y: f32) -> Option<[u8; 4]> {
    if !in_rrect(x, y) {
        return None;
    }
    let base = if matches!(look, Look::Paused | Look::Offline) { GRAY } else { BLUE };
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
        Look::Paused => ((0.32..=0.44).contains(&x) || (0.56..=0.68).contains(&x)) && (0.30..=0.70).contains(&y),
        Look::Offline => seg_dist(x, y, (0.32, 0.32), (0.68, 0.68)) <= stroke * 1.2 || seg_dist(x, y, (0.68, 0.32), (0.32, 0.68)) <= stroke * 1.2,
    };
    if glyph {
        c = WHITE;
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
pub fn render(look: Look, size: u32) -> ksni::Icon {
    const N: u32 = 4;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
            for sy in 0..N {
                for sx in 0..N {
                    let x = (px as f32 + (sx as f32 + 0.5) / N as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / N as f32) / size as f32;
                    if let Some(c) = sample(look, x, y) {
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
    look: Look,
    text: String,
}

fn open_ui() {
    let url = (|| -> Result<String, String> {
        let conn = state::open_db(&config::db_path()?.to_string_lossy())?;
        let port = config::get(&conn, "ui-port")?;
        if port == "0" {
            return Err("web interface is off".into());
        }
        Ok(format!("http://127.0.0.1:{port}/?token={}", web::ensure_token()?))
    })();
    match url {
        Ok(u) => {
            let _ = std::process::Command::new("xdg-open").arg(u).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
        }
        Err(e) => eprintln!("tray: cannot open the interface: {e}"),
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
        "gdsync".into()
    }
    fn title(&self) -> String {
        "gdsync".into()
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
        [22, 32, 48, 64].iter().map(|&s| render(self.look, s)).collect()
    }
    fn attention_icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon_pixmap()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "gdsync".into(), description: self.text.clone(), icon_name: String::new(), icon_pixmap: vec![] }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        open_ui();
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        let paused = self.look == Look::Paused;
        let offline = self.look == Look::Offline;
        vec![
            StandardItem { label: self.text.clone(), enabled: false, ..Default::default() }.into(),
            MenuItem::Separator,
            StandardItem { label: "Открыть gdsync".into(), activate: Box::new(|_: &mut Self| open_ui()), ..Default::default() }.into(),
            StandardItem {
                label: "Синхронизировать сейчас".into(),
                enabled: !paused && !offline,
                activate: Box::new(|_: &mut Self| ask("sync")),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: if paused { "Продолжить" } else { "Пауза" }.into(),
                enabled: !offline,
                activate: Box::new(move |_: &mut Self| ask(if paused { "resume" } else { "pause" })),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Выйти из gdsync".into(),
                activate: Box::new(|_: &mut Self| {
                    // демон останавливается чисто (код 0), systemd его не перезапускает; на следующем входе всё запустится снова
                    let _ = daemon::request(&json!({"cmd": "stop"}), Duration::from_secs(30));
                    std::process::exit(0);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Скрыть значок".into(),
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

fn tray_enabled(conn: &rusqlite::Connection) -> bool {
    config::get(conn, "tray").map_or(false, |v| v == "on")
}

/// `gdsync tray`: работает, пока настройка `tray` равна `on`; сам завершается, когда её выключают.
pub fn run() -> Result<(), String> {
    let conn = state::open_db(&config::db_path()?.to_string_lossy())?;
    let tray = GdTray { look: Look::Offline, text: "Запуск…".into() };
    let handle = tray
        .spawn()
        .map_err(|e| format!("cannot show the tray icon: {e} (a StatusNotifier host is needed: GNOME requires the AppIndicator extension)"))?;
    let mut last = (Look::Offline, String::new());
    loop {
        let status = daemon::request(&json!({"cmd": "status"}), Duration::from_secs(2)).ok();
        let signed_in = config::token_path().map_or(false, |p| p.exists());
        let now = classify(status.as_ref(), signed_in);
        if now != last {
            let (look, text) = now.clone();
            if handle.update(|t| {
                t.look = look;
                t.text = text;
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
        std::thread::sleep(Duration::from_millis(if last.0 == Look::Syncing { 1000 } else { 2000 }));
    }
}

// ---- служба значка ----

fn unit_path() -> Result<std::path::PathBuf, String> {
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    Ok(std::path::PathBuf::from(home).join(".config/systemd/user/gdsync-tray.service"))
}

/// Записывает юнит службы значка для ЭТОГО бинарника (пользовательская служба systemd, стартует с графическим сеансом).
pub fn write_unit() -> Result<(), String> {
    let exe = std::env::current_exe().and_then(std::fs::canonicalize).map_err(|e| e.to_string())?;
    let unit = unit_path()?;
    std::fs::create_dir_all(unit.parent().unwrap()).map_err(|e| e.to_string())?;
    let text = format!(
        "[Unit]\nDescription=gdsync tray icon\nAfter=graphical-session.target gdsync.service\nPartOf=graphical-session.target\n\n\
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
            ctl(&["enable", "gdsync-tray.service"]);
            ctl(&["restart", "gdsync-tray.service"]); // уже работающий значок должен подхватить новый бинарник
        }
    } else {
        ctl(&["disable", "--now", "gdsync-tray.service"]);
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
    fn states_from_daemon_status() {
        let ok = json!({"state": "idle", "paused": false, "progress": {"active": false}, "last_pass": {"result": {"reports": [{"error": null, "errors": [], "guard": null, "conflicts": 0}]}}});
        assert_eq!(classify(Some(&ok), true).0, Look::Ok);
        assert_eq!(classify(None, true).0, Look::Offline);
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
        let mut r = ok.clone();
        r["state"] = json!("needs_reauth");
        assert_eq!(classify(Some(&r), true).0, Look::Problem);
        let mut pa = s.clone();
        pa["paused"] = json!(true);
        assert_eq!(classify(Some(&pa), true).0, Look::Paused, "пауза важнее прохода");
    }

    #[test]
    fn icons_are_drawn() {
        for look in [Look::Ok, Look::Syncing, Look::Paused, Look::Offline, Look::Problem] {
            let i = render(look, 32);
            assert_eq!(i.data.len(), 32 * 32 * 4);
            assert_eq!(i.data[0], 0, "угол прозрачный");
            let centre = &i.data[((16 * 32 + 16) * 4) as usize..][..4];
            assert_eq!(centre[0], 255, "центр непрозрачный ({look:?})");
        }
        // у проблемы в правом нижнем углу красная точка
        let p = render(Look::Problem, 64);
        let px = &p.data[((50 * 64 + 50) * 4) as usize..][..4];
        assert!(px[1] > 200 && px[2] < 120, "красный бейдж: {px:?}");
        // разные состояния выглядят по-разному
        assert_ne!(render(Look::Ok, 32).data, render(Look::Paused, 32).data);
        assert_ne!(render(Look::Ok, 32).data, render(Look::Syncing, 32).data);
    }
}
