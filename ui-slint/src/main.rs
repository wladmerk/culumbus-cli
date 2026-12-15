//! Trial Slint window for Culumbus: a thin client of the daemon's HTTP API (same one the web UI and Tauri window use).
//! Env: CULUMBUS_UI_PORT (default 8484), CULUMBUS_DIR (default ~/.config/culumbus; the ui-token is read from there).
use serde_json::Value;
use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel};
use std::{path::PathBuf, sync::Arc, time::Duration};

slint::include_modules!();

const COLORS: [u32; 6] = [0x4B50D6, 0xC2571A, 0x17794F, 0x8A3FB5, 0x1B7FA8, 0xB5334F];

fn config_dir() -> PathBuf {
    match std::env::var_os("CULUMBUS_DIR") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/culumbus"),
    }
}

struct Api {
    base: String,
    token: String,
    agent: ureq::Agent,
}

impl Api {
    fn new() -> Api {
        let port = std::env::var("CULUMBUS_UI_PORT").unwrap_or_else(|_| "8484".into());
        let token = std::fs::read_to_string(config_dir().join("ui-token")).unwrap_or_default().trim().to_string();
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
        Api { base: format!("http://127.0.0.1:{port}"), token, agent }
    }
    fn get(&self, path: &str) -> Result<Value, String> {
        let r = self.agent.get(&format!("{}{path}", self.base)).set("Authorization", &format!("Bearer {}", self.token)).call().map_err(|e| e.to_string())?;
        r.into_json::<Value>().map_err(|e| e.to_string())
    }
    fn post(&self, path: &str) -> Result<(), String> {
        self.agent
            .post(&format!("{}{path}", self.base))
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("X-Culumbus", "1")
            .send_string("{}")
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[derive(Clone, Default)]
struct Snap {
    accounts: Vec<(i64, String, String, i32)>, // id, initial, email, kind
    links: Vec<(i64, String, String, String, i32)>, // account, name, path, status, kind
    paused: bool,
    version: String,
    connected: bool,
}

fn snapshot(api: &Api) -> Snap {
    let st = match api.get("/api/status") {
        Ok(v) => v,
        Err(_) => return Snap { connected: false, ..Default::default() },
    };
    let mut s = Snap { connected: true, version: st["version"].as_str().unwrap_or("").to_string(), paused: st["paused"].as_bool().unwrap_or(false), ..Default::default() };
    let reports = st["last_pass"]["result"]["reports"].as_array().cloned().unwrap_or_default();
    for a in st["accounts"].as_array().cloned().unwrap_or_default() {
        let mail = a["email"].as_str().unwrap_or("?").to_string();
        let ini = mail.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into());
        let signed = a["signed_in"].as_bool().unwrap_or(false);
        s.accounts.push((a["id"].as_i64().unwrap_or(0), ini, mail, if signed { 0 } else { 2 }));
    }
    for l in st["links_list"].as_array().cloned().unwrap_or_default() {
        let path = l["drive_path"].as_str().unwrap_or("").to_string();
        let rep = reports.iter().find(|r| r["link"] == path.as_str());
        let (status, kind) = match rep {
            Some(r) if r["error"].is_string() => (format!("Ошибка: {}", r["error"].as_str().unwrap_or("")), 2),
            Some(r) if r["guard"].is_string() => ("Остановлено защитой".to_string(), 1),
            Some(r) if r["errors"].as_array().map_or(false, |e| !e.is_empty()) => ("Есть ошибки".to_string(), 2),
            Some(_) => ("Готово".to_string(), 0),
            None => ("Ждёт прохода".to_string(), 3),
        };
        s.links.push((l["account"].as_i64().unwrap_or(0), path.clone(), l["local_dir"].as_str().unwrap_or("").to_string(), status, kind));
    }
    s
}

fn apply(ui: &MainWindow, s: &Snap, selected: i64) {
    let sel = if s.accounts.iter().any(|a| a.0 == selected) { selected } else { s.accounts.first().map_or(0, |a| a.0) };
    let accs: Vec<Acc> = s
        .accounts
        .iter()
        .enumerate()
        .map(|(i, a)| Acc { ini: a.1.clone().into(), color: Color::from_rgb_u8((COLORS[i % 6] >> 16) as u8, (COLORS[i % 6] >> 8) as u8, COLORS[i % 6] as u8), mail: a.2.clone().into(), kind: a.3, selected: a.0 == sel })
        .collect();
    let rows: Vec<LinkRow> = s.links.iter().filter(|l| l.0 == sel).map(|l| LinkRow { name: l.1.clone().into(), path: l.2.clone().into(), status: l.3.clone().into(), kind: l.4 }).collect();
    let mail = s.accounts.iter().find(|a| a.0 == sel).map(|a| a.2.clone()).unwrap_or_default();
    ui.set_accounts(ModelRc::new(VecModel::from(accs)));
    ui.set_links(ModelRc::new(VecModel::from(rows)));
    ui.set_heading(SharedString::from("Папки"));
    ui.set_subtitle(SharedString::from(mail));
    ui.set_version(SharedString::from(format!("culumbus {}", s.version)));
    ui.set_paused(s.paused);
    ui.set_connected(s.connected);
}

fn main() {
    let api = Arc::new(Api::new());
    let ui = MainWindow::new().expect("window");
    let selected = std::rc::Rc::new(std::cell::Cell::new(0i64));
    let last = std::rc::Rc::new(std::cell::RefCell::new(Snap::default()));

    {
        let (ui_w, selected, last) = (ui.as_weak(), selected.clone(), last.clone());
        ui.on_select_account(move |i| {
            let ui = ui_w.unwrap();
            if let Some(a) = last.borrow().accounts.get(i as usize) {
                selected.set(a.0);
            }
            apply(&ui, &last.borrow(), selected.get());
        });
    }
    {
        let (api, ui_w) = (api.clone(), ui.as_weak());
        ui.on_toggle_pause(move || {
            let paused = ui_w.unwrap().get_paused();
            let api = api.clone();
            std::thread::spawn(move || {
                let _ = api.post(if paused { "/api/resume" } else { "/api/pause" });
            });
        });
    }

    // poll the daemon once a second in a worker thread, hand snapshots to the UI thread
    let (tx, rx) = std::sync::mpsc::channel::<Snap>();
    {
        let api = api.clone();
        std::thread::spawn(move || loop {
            if tx.send(snapshot(&api)).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        });
    }
    let timer = slint::Timer::default();
    {
        let (ui_w, selected, last) = (ui.as_weak(), selected.clone(), last.clone());
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
            let mut newest = None;
            while let Ok(s) = rx.try_recv() {
                newest = Some(s);
            }
            if let (Some(s), Some(ui)) = (newest, ui_w.upgrade()) {
                apply(&ui, &s, selected.get());
                *last.borrow_mut() = s;
            }
        });
    }
    // CULUMBUS_SNAPSHOT=/path/x.ppm: save a picture of the window after 2 s and quit (for checking the layout without a screen grab)
    let snap_timer = slint::Timer::default();
    if let Some(path) = std::env::var_os("CULUMBUS_SNAPSHOT") {
        let ui_w = ui.as_weak();
        snap_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(2), move || {
            if let Some(ui) = ui_w.upgrade() {
                if let Ok(buf) = ui.window().take_snapshot() {
                    let mut out = format!("P6\n{} {}\n255\n", buf.width(), buf.height()).into_bytes();
                    for px in buf.as_slice() {
                        out.extend_from_slice(&[px.r, px.g, px.b]);
                    }
                    let _ = std::fs::write(&path, out);
                }
            }
            let _ = slint::quit_event_loop();
        });
    }
    ui.run().expect("run");
}
