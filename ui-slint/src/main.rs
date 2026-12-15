//! Trial Slint window for Culumbus: a thin client of the daemon's HTTP API (same one the web UI and Tauri window use).
//! Env: CULUMBUS_UI_PORT (default 8484), CULUMBUS_DIR (default ~/.config/culumbus; the ui-token is read from there).
use api::Api;
use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel};
use std::{sync::Arc, time::Duration};

mod api;
mod model;
mod pages;

use model::status::{fmt_size, snapshot, Snap};

slint::include_modules!();

const COLORS: [u32; 6] = [0x4B50D6, 0xC2571A, 0x17794F, 0x8A3FB5, 0x1B7FA8, 0xB5334F];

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
    let bad = s.accounts.iter().find(|a| a.0 == sel).map_or(false, |a| a.3 == 2);
    ui.set_account_problem(SharedString::from(if bad { "Нужно войти в этот аккаунт заново" } else { "" }));
    ui.set_connected(s.connected);
    // Status tiles: totals over all links, not per account
    ui.set_st_links(SharedString::from(s.totals.links.to_string()));
    ui.set_st_items(SharedString::from(s.totals.items.to_string()));
    ui.set_st_size(SharedString::from(fmt_size(s.totals.size)));
    ui.set_st_free(SharedString::from(s.totals.disk_free.map(fmt_size).unwrap_or_else(|| "—".to_string())));
}

fn main() {
    let api = Arc::new(Api::new());
    let ui = MainWindow::new().expect("window");
    // CULUMBUS_PAGE=status|folders|journal|settings: open that page at start (only for checking the look with snapshots)
    if let Ok(page) = std::env::var("CULUMBUS_PAGE") {
        ui.set_page(SharedString::from(page));
    }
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
    {
        let api = api.clone();
        ui.on_sync_now(move || {
            let api = api.clone();
            std::thread::spawn(move || {
                let _ = api.post("/api/sync");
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
