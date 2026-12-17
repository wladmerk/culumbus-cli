//! Slint window for Culumbus: a thin client of the daemon's JSON API over its local unix socket.
//! Env: CULUMBUS_UI_SOCK (socket path; default $XDG_RUNTIME_DIR/culumbus-ui.sock, else the config dir), CULUMBUS_DIR (config dir).
use api::Api;
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};
use model::ignore;
use model::apply::{download_bytes, plan_requests, space_warning, summary, SpaceWarning};
use pages::folders::{result_text, run_requests, FoldersState};
use pages::fs::{can_up, dir_rows, PickerState};
use pages::journal::{JournalState, LogMode};
use pages::settings::{ignore_error_text, lang_code, SettingsState};
use model::settings::conflict_value;
use model::apply::Request;
use model::google::{already_added_message, failure_notice, is_success, logout_request, new_account, page_mode, pause_request, client_request, finish_request, is_current, open_url_request, parse_attempt, parse_google, parse_start, start_request, GoogleInfo, PageMode};
use model::conflicts::parse_conflicts;
use model::report::ReportState;
use model::log::{parse_events, Page};
use serde_json::{json, Value};
use std::{cell::{Cell, RefCell}, rc::Rc, sync::{mpsc::{channel, Sender}, Arc}, time::Duration};

mod api;
mod model;
mod pages;
mod single;

use model::status::{fmt_size, snapshot, Snap};
use model::tree::Children;

type Loaded = (i64, String, Result<Children, String>);
/// Files of a folder: (account, generation, folder, files).
type FilesLoaded = (i64, u64, String, Result<Vec<model::files::FileRow>, String>);
/// Answer of a file pick request: (account, folder, select-all?, on, result).
type FileDone = (i64, u64, String, bool, bool, Result<Value, String>);
/// Result of a journal load: (account, generation, mode, page or error text).
type LogLoaded = (i64, u64, LogMode, Result<Page, String>);
/// Messages from conflict workers to the UI thread.
enum ConfMsg { Conflicts(Result<Value, String>), Note(String) }
/// Result of an apply run: (account, done labels, error labels).
/// (account, request label, result) of a root-files / account-folder request.
/// (account, token of the request, label, requested value, files_off flag of the answer, result)
type RootDone = (i64, u64, String, String, bool, Result<(), String>);
type Applied = (i64, Vec<String>, Vec<String>);

/// Messages from settings worker threads to the UI thread.
enum SettingsMsg {
    Loaded { settings: Result<Value, String>, autostart: Result<Value, String>, ignore: Result<Value, String> },
    /// Answer of an ignore-rule change plus the fresh list; `clear` empties the new-rule field on success.
    IgnoreDone { result: Result<Value, String>, list: Result<Value, String>, clear: Option<String> },
    Checked { path: String, result: Result<Value, String> },
    Saved { key: String, value: String, result: Result<Value, String> },
}

/// Login page state shown in the window.
#[derive(Default)]
struct LoginUi {
    info: GoogleInfo, notice: String, step: String, busy: bool, loaded: bool, saved_tick: i32,
    /// Add mode, sign-in started: ids of the accounts that existed then (a new id in a later snapshot = success).
    watch_known: Option<Vec<i64>>,
    /// Number of the sign-in attempt this window started (from the start answer); only its result is accepted.
    attempt: Option<u64>,
}

/// Messages from login worker threads to the UI thread.
enum LoginMsg {
    Info(Result<Value, String>),
    Done { what: &'static str, result: Result<Value, String> },
}

fn refresh_login(ui: &MainWindow, st: &LoginUi) {
    ui.set_lg_has_client(st.info.client);
    ui.set_lg_builtin(st.info.builtin_only());
    ui.set_lg_hint(st.info.client_hint.clone().into());
    ui.set_lg_error(st.info.client_error.clone().into());
    ui.set_lg_signed(st.info.signed_in);
    ui.set_lg_email(st.info.email.clone().into());
    ui.set_lg_redirect(st.info.redirect.clone().into());
    ui.set_lg_notice(st.notice.clone().into());
    ui.set_lg_step(st.step.clone().into());
    ui.set_lg_busy(st.busy);
    ui.set_lg_keys_saved(st.saved_tick);
}

/// Messages from report worker threads to the UI thread.
enum ReportMsg {
    Built(u64, Result<Value, String>),
    Done { what: &'static str, result: Result<Value, String> },
}

/// Milliseconds on a process-wide monotonic clock (debounce of the report form).
fn now_ms() -> u64 {
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

fn refresh_report(ui: &MainWindow, st: &ReportState) {
    ui.set_rp_loading(st.loading);
    ui.set_rp_error(st.error.clone().into());
    ui.set_rp_preview(st.preview().into());
    ui.set_rp_ready(st.ready());
    ui.set_rp_hide_names(st.hide_names);
    ui.set_rp_busy(st.busy);
    ui.set_rp_result(st.result.clone().into());
    ui.set_rp_action_error(st.action_error.clone().into());
}

/// Runs one report request (save or open) in a worker thread.
fn spawn_report_action(api: &Arc<Api>, tx: &Sender<ReportMsg>, what: &'static str, req: Request) {
    let (api, tx) = (api.clone(), tx.clone());
    std::thread::spawn(move || {
        let _ = tx.send(ReportMsg::Done { what, result: api.post_json(&req.path, &req.body) });
    });
}

/// Runs one POST in a worker thread and reports it as `Done { what }`.
fn spawn_login_post(api: &Arc<Api>, tx: &Sender<LoginMsg>, what: &'static str, req: Request) {
    let (api, tx) = (api.clone(), tx.clone());
    std::thread::spawn(move || {
        let result = api.post_json(&req.path, &req.body);
        let _ = tx.send(LoginMsg::Done { what, result });
    });
}

slint::include_modules!();

const COLORS: [u32; 6] = [0x4B50D6, 0xC2571A, 0x17794F, 0x8A3FB5, 0x1B7FA8, 0xB5334F];

fn mail_of(s: &Snap, id: i64) -> String {
    s.accounts.iter().find(|a| a.0 == id).map(|a| a.2.clone()).unwrap_or_default()
}

/// Runs an account request in a worker thread; busy flag on while it runs, error text into the notice.
fn account_action(ui: &MainWindow, api: &Arc<Api>, req: Request, clear_notice: bool) {
    ui.set_account_busy(true);
    let (api, ui_w) = (api.clone(), ui.as_weak());
    std::thread::spawn(move || {
        let result = api.post_json(&req.path, &req.body);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            ui.set_account_busy(false);
            match result {
                Err(e) => ui.set_account_notice(e.into()),
                Ok(_) if clear_notice => ui.set_account_notice("".into()),
                Ok(_) => {}
            }
        });
    });
}

/// Puts the error of a fire-and-forget request into the banner (cleared by the next success).
fn show_action_result(ui_w: slint::Weak<MainWindow>, r: Result<(), String>) {
    let text = r.err().unwrap_or_default();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui_w.upgrade() {
            ui.set_action_error(text.into());
        }
    });
}

/// Shows the snapshot and returns the account that is really selected.
fn apply(ui: &MainWindow, s: &Snap, selected: i64) -> i64 {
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
    let info = s.acc_info.iter().find(|i| i.id == sel);
    ui.set_account_mail(SharedString::from(mail_of(s, sel)));
    ui.set_account_root(SharedString::from(info.map(|i| i.root.clone()).unwrap_or_default()));
    ui.set_account_links(info.map_or(0, |i| i.links as i32));
    ui.set_account_signed_in(info.map_or(true, |i| i.signed_in));
    ui.set_account_paused(info.map_or(false, |i| i.paused));
    ui.set_account_problem(SharedString::from(if bad { "Нужно войти в этот аккаунт заново" } else { "" }));
    ui.set_connected(s.connected);
    ui.set_no_account(model::status::no_accounts(s));
    ui.set_conn_banner(SharedString::from(model::status::conn_banner(s.connected)));
    // Status tiles: totals over all links, not per account
    ui.set_st_links(SharedString::from(s.totals.links.to_string()));
    ui.set_st_items(SharedString::from(s.totals.items.to_string()));
    ui.set_st_size(SharedString::from(fmt_size(s.totals.size)));
    ui.set_st_free(SharedString::from(s.totals.disk_free.map(fmt_size).unwrap_or_else(|| "—".to_string())));
    sel
}

fn refresh_folders(ui: &MainWindow, st: &FoldersState, model: &VecModel<TreeRow>, changes: &VecModel<ChangeRow>, result: &str) {
    let rows: Vec<TreeRow> = st
        .rows()
        .into_iter()
        .map(|r| TreeRow { path: r.path.into(), name: r.name.into(), depth: r.depth, has_children: r.has_children, open: r.open, checked: r.checked, disabled: r.disabled, chip: r.chip.into(), chip_kind: r.chip_kind,
            kind: r.kind, size: if r.kind == 1 { fmt_size(r.size) } else { String::new() }.into(), files_total: r.files_total as i32, files_picked: r.files_picked as i32, show_actions: r.show_actions, more: r.more as i32 })
        .collect();
    model.set_vec(rows);
    let ops = st.ops();
    changes.set_vec(summary(&ops, &st.tree, &st.pending).into_iter().map(|l| ChangeRow { kind: l.kind, text: l.text.into(), path: l.path.into(), local: l.local.into(), local_short: l.local_short.into(), can_pick: l.can_pick }).collect::<Vec<_>>());
    let bytes = download_bytes(&ops, &st.tree);
    ui.set_folders_download(if bytes > 0 { fmt_size(bytes) } else { String::new() }.into());
    let (note, kind) = match space_warning(bytes, st.disk_free) {
        SpaceWarning::NotEnough => ("Не хватит места: свободного места меньше, чем нужно для загрузки.", 2),
        SpaceWarning::Big => ("Большая загрузка: первая загрузка займёт заметное время.", 1),
        SpaceWarning::None => ("", 0),
    };
    ui.set_folders_space_note(note.into());
    ui.set_folders_space_kind(kind);
    ui.set_folders_can_apply(st.can_apply());
    ui.set_folders_needs_root(st.needs_root());
    ui.set_folders_busy(st.busy);
    ui.set_folders_rbusy(st.root_busy);
    ui.set_folders_result(result.into());
    ui.set_folders_notice(st.notice.clone().into());
    ui.set_folders_notice_retry(st.notice_err);
    if ui.get_folders_root().as_str() != st.root {
        ui.set_folders_root_edit(st.root.clone().into());
    }
    ui.set_folders_root(st.root.clone().into());
    ui.set_folders_rf_visible(st.root_files_visible());
    if let Some(r) = &st.root_files {
        ui.set_folders_rf_text(pages::folders::root_files_label(r).into());
        ui.set_folders_rf_enabled(r.enabled);
    }
}

/// Loads the files of one folder in a worker thread.
fn spawn_files(api: &Arc<Api>, tx: &Sender<FilesLoaded>, account: i64, gen: u64, path: String) {
    let (api, tx) = (api.clone(), tx.clone());
    std::thread::spawn(move || {
        let res = pages::folders::load_files(&api, account, &path);
        let _ = tx.send((account, gen, path, res));
    });
}

/// Posts a file pick request (one file or select-all of `folder`) in a worker thread.
fn spawn_file_post(api: &Arc<Api>, tx: &Sender<FileDone>, account: i64, gen: u64, folder: String, all: bool, on: bool, req: Request) {
    let (api, tx) = (api.clone(), tx.clone());
    std::thread::spawn(move || {
        let res = api.post_json(&req.path, &req.body);
        let _ = tx.send((account, gen, folder, all, on, res));
    });
}

/// Loads one level of the drive tree in a worker thread; the result comes back through `tx`.
fn spawn_load(api: &Arc<Api>, tx: &Sender<Loaded>, account: i64, path: String) {
    let (api, tx) = (api.clone(), tx.clone());
    std::thread::spawn(move || {
        let res = pages::folders::load_kids(&api, account, &path);
        let _ = tx.send((account, path, res));
    });
}

fn refresh_journal(ui: &MainWindow, st: &JournalState, model: &VecModel<EventRow>, cm: &VecModel<ConflictRow>, pm: &VecModel<CopyRow>) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    model.set_vec(st.rows(now).into_iter().map(|r| EventRow { text: r.text.into(), detail: r.detail.into(), who: r.who.into(), ago: r.ago.into(), level: r.level }).collect::<Vec<_>>());
    cm.set_vec(st.conflict_rows().into_iter().map(|c| ConflictRow { path: c.path.into(), info: c.info.into() }).collect::<Vec<_>>());
    pm.set_vec(st.copy_rows(now).into_iter().map(|c| CopyRow { key: c.key.into(), when: c.when.into(), path: c.path.into(), side: c.side.into(), size: c.size.into(), restorable: c.restorable }).collect::<Vec<_>>());
    ui.set_journal_conflict_note(st.conflict_note.clone().into());
    ui.set_journal_notice(st.notice.clone().into());
    ui.set_journal_problems(st.problems_only);
    ui.set_journal_has_more(st.has_more());
    ui.set_journal_more_busy(st.loading_more);
    ui.set_journal_has_new(st.has_new);
}

/// Loads one journal page in a worker thread; `mode` says how the reply is applied.
fn spawn_log(api: &Arc<Api>, tx: &Sender<LogLoaded>, account: i64, gen: u64, query: String, mode: LogMode) {
    let (api, tx) = (api.clone(), tx.clone());
    std::thread::spawn(move || {
        let res = api.get(&query).map(|v| parse_events(&v));
        let _ = tx.send((account, gen, mode, res));
    });
}

/// Loads conflicts and saved copies in a worker thread.
fn spawn_conflicts(api: &Arc<Api>, tx: &Sender<ConfMsg>) {
    let (api, tx) = (api.clone(), tx.clone());
    std::thread::spawn(move || {
        let _ = tx.send(ConfMsg::Conflicts(api.get(JournalState::conflicts_query())));
    });
}

/// Posts a conflict action, then reloads conflicts and the journal; `ok_note` is shown on success.
fn spawn_conflict_post(api: &Arc<Api>, ctx: &Sender<ConfMsg>, jtx: &Sender<LogLoaded>, account: i64, gen: u64, req: Request, ok_note: Option<&'static str>, log_q: String) {
    let (api, ctx, jtx) = (api.clone(), ctx.clone(), jtx.clone());
    std::thread::spawn(move || {
        if let Err(e) = api.post_json(&req.path, &req.body) {
            let _ = ctx.send(ConfMsg::Note(e));
            return;
        }
        let _ = ctx.send(ConfMsg::Conflicts(api.get(JournalState::conflicts_query())));
        if let Some(n) = ok_note { let _ = ctx.send(ConfMsg::Note(n.into())); }
        let res = api.get(&log_q).map(|v| parse_events(&v));
        let _ = jtx.send((account, gen, LogMode::Replace, res));
    });
}

/// Shows the settings state; `with_poll` also resets the interval field (not while the user types in it).
fn refresh_settings(ui: &MainWindow, st: &SettingsState, with_poll: bool) {
    ui.set_s_conflict(st.conflict_idx());
    if with_poll {
        ui.set_s_poll(st.settings.poll_interval.clone().into());
    }
    ui.set_s_lang(st.lang_idx());
    ui.set_s_tray(st.tray_on());
    ui.set_s_autostart(st.autostart);
    ui.set_s_notice(st.notice.clone().into());
    ui.set_s_root(st.settings.root.clone().into());
    ui.set_ign_defaults_on(st.ignore.defaults_on);
    ui.set_ign_defaults_n(st.ignore.defaults.len() as i32);
    ui.set_ign_busy(st.ign_busy);
    ui.set_ign_error(st.ign_error.clone().into());
    ui.set_ign_check(st.ign_check.clone().into());
    let same = {
        let m = ui.get_ign_rules();
        m.row_count() == st.ignore.rules.len() && st.ignore.rules.iter().enumerate().all(|(i, r)| m.row_data(i).is_some_and(|x| x.as_str() == r))
    };
    if !same {
        let rows: Vec<SharedString> = st.ignore.rules.iter().map(|r| r.as_str().into()).collect();
        ui.set_ign_rules(ModelRc::new(VecModel::from(rows)));
    }
}

/// Sends one ignore-rule change, then reloads the list, all in one worker thread.
fn spawn_ignore(ui: &MainWindow, api: &Arc<Api>, tx: &Sender<SettingsMsg>, st: &Rc<RefCell<SettingsState>>, req: Result<Request, String>, clear: Option<String>) {
    if st.borrow().ign_busy {
        return;
    }
    match req {
        Err(e) => st.borrow_mut().ign_error = e,
        Ok(req) => {
            {
                let mut s = st.borrow_mut();
                s.ign_busy = true;
                s.ign_error.clear();
            }
            let (api, tx) = (api.clone(), tx.clone());
            std::thread::spawn(move || {
                let result = api.post_json(&req.path, &req.body);
                let list = api.get("/api/ignore");
                let _ = tx.send(SettingsMsg::IgnoreDone { result, list, clear });
            });
        }
    }
    refresh_settings(ui, &st.borrow(), false);
}

/// Loads settings and autostart in one worker thread.
fn spawn_settings_load(api: &Arc<Api>, tx: &Sender<SettingsMsg>) {
    let (api, tx) = (api.clone(), tx.clone());
    std::thread::spawn(move || {
        let _ = tx.send(SettingsMsg::Loaded { settings: api.get("/api/settings"), autostart: api.get("/api/autostart"), ignore: api.get("/api/ignore") });
    });
}

/// Validates and sends one setting; a validation error is shown at once, the daemon answer comes through `tx`.
fn save_setting(ui: &MainWindow, api: &Arc<Api>, tx: &Sender<SettingsMsg>, st: &Rc<RefCell<SettingsState>>, key: &str, value: &str, req: Result<Request, String>) {
    match req {
        Err(e) => {
            st.borrow_mut().failed(&e);
            refresh_settings(ui, &st.borrow(), false);
        }
        Ok(req) => {
            let (api, tx, key, value) = (api.clone(), tx.clone(), key.to_string(), value.to_string());
            std::thread::spawn(move || {
                let result = api.post_json(&req.path, &req.body);
                let _ = tx.send(SettingsMsg::Saved { key, value, result });
            });
        }
    }
}

/// Shows the picker state in the dialog.
fn refresh_picker(ui: &MainWindow, st: &PickerState, dirs: &VecModel<DirRow>) {
    ui.set_picker_open(st.open);
    ui.set_picker_path(st.listing.path.clone().into());
    ui.set_picker_can_up(can_up(&st.listing));
    ui.set_picker_writable(st.can_write);
    ui.set_picker_busy(st.busy);
    ui.set_picker_error(st.message().into());
    dirs.set_vec(dir_rows(&st.listing).into_iter().map(|(name, path)| DirRow { name: name.into(), path: path.into() }).collect::<Vec<_>>());
}

/// Lists `path` (after creating `mkdir` = (parent, name) first, then listing the new folder) in a worker thread.
fn spawn_pick(api: &Arc<Api>, tx: &Sender<(u64, Result<Value, String>)>, seq: u64, path: String, mkdir: Option<(String, String)>) {
    let (api, tx) = (api.clone(), tx.clone());
    std::thread::spawn(move || {
        let path = match mkdir {
            None => path,
            Some((parent, name)) => match api.post_json("/api/fs/mkdir", &model::fs::mkdir_body(&parent, &name)) {
                Ok(v) => v["path"].as_str().unwrap_or(&parent).to_string(),
                Err(e) => { let _ = tx.send((seq, Err(e))); return; }
            },
        };
        let _ = tx.send((seq, api.get(&model::fs::fs_query(&path, false))));
    });
}

fn main() {
    // Window id for Wayland/X11, matches StartupWMClass=culumbus-ui in the desktop entry.
    let _ = slint::set_xdg_app_id("culumbus-ui");
    // Single instance (off for snapshots so checks do not disturb a running window).
    let mut listener = None;
    if std::env::var_os("CULUMBUS_SNAPSHOT").is_none() {
        match single::claim(&single::default_socket_path()) {
            Ok(single::Role::Second) => {
                eprintln!("culumbus-ui: already running, raised the open window");
                return;
            }
            Ok(single::Role::First(l)) => listener = Some(l),
            Err(e) => eprintln!("culumbus-ui: single-instance guard unavailable: {e}"),
        }
    }
    let api = Arc::new(Api::new());
    let ui = MainWindow::new().expect("window");
    if let Some(l) = listener {
        let ui_w = ui.as_weak();
        // Best effort: on Wayland a client cannot force its window to the front.
        single::serve(l, move || {
            let ui_w = ui_w.clone();
            slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui_w.upgrade() {
                    ui.window().set_minimized(false);
                    let _ = ui.show();
                }
            })
            .ok();
        });
    }
    // debug only: CULUMBUS_RELOGIN=1 opens the login page in "sign in again" mode (for snapshots)
    if std::env::var("CULUMBUS_DEBUG").is_ok_and(|v| v == "1") && std::env::var("CULUMBUS_RELOGIN").is_ok_and(|v| v == "1") {
        ui.set_lg_relogin(true);
    }
    // CULUMBUS_PAGE=status|folders|journal|settings: open that page at start (only for checking the look with snapshots)
    if let Ok(page) = std::env::var("CULUMBUS_PAGE") {
        ui.set_page(SharedString::from(page));
    }
    // Snapshot helpers, debug only: CULUMBUS_WIN_H=<px> sets the window height (to see the bottom of long pages),
    // CULUMBUS_FILE_LIMIT=<n> replaces the "show N files" threshold (to see the "Показать ещё файлы" line with few files).
    let debug_env = std::env::var("CULUMBUS_DEBUG").is_ok_and(|v| v == "1");
    if let Some(h) = std::env::var("CULUMBUS_WIN_H").ok().and_then(|v| v.parse::<f32>().ok()).filter(|h| debug_env && *h >= 380.0 && *h <= 4000.0) {
        ui.window().set_size(slint::LogicalSize::new(1000.0, h));
    }
    // debug only: open the replace-keys form at start (for snapshots)
    if debug_env && std::env::var("CULUMBUS_LOGIN_EDIT").is_ok_and(|v| v == "1") {
        ui.set_lg_editing(true);
    }
    let selected = Rc::new(Cell::new(0i64));
    let last = Rc::new(RefCell::new(Snap::default()));
    // account actually shown after the last apply (selected may point to a vanished account)
    let eff_sel = Rc::new(Cell::new(0i64));
    let folders = Rc::new(RefCell::new(FoldersState::default()));
    folders.borrow_mut().tree.default_limit = std::env::var("CULUMBUS_FILE_LIMIT").ok().and_then(|v| v.parse::<usize>().ok()).filter(|n| debug_env && *n > 0);
    let tree_model = Rc::new(VecModel::<TreeRow>::default());
    ui.set_tree_rows(ModelRc::from(tree_model.clone()));
    let changes_model = Rc::new(VecModel::<ChangeRow>::default());
    ui.set_folders_changes(ModelRc::from(changes_model.clone()));
    let result = Rc::new(RefCell::new(String::new()));
    let journal = Rc::new(RefCell::new(JournalState::default()));
    let journal_model = Rc::new(VecModel::<EventRow>::default());
    ui.set_journal_rows(ModelRc::from(journal_model.clone()));
    let conflicts_model = Rc::new(VecModel::<ConflictRow>::default());
    ui.set_journal_conflicts(ModelRc::from(conflicts_model.clone()));
    let copies_model = Rc::new(VecModel::<CopyRow>::default());
    ui.set_journal_copies(ModelRc::from(copies_model.clone()));
    let (jtx, jrx) = channel::<LogLoaded>();
    let (ctx, crx) = channel::<ConfMsg>();
    {
        let (api, ui_w, journal, jm, jtx) = (api.clone(), ui.as_weak(), journal.clone(), journal_model.clone(), jtx.clone());
        let (cm, pm) = (conflicts_model.clone(), copies_model.clone());
        ui.on_journal_toggle_problems(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let q = journal.borrow_mut().toggle_problems();
            refresh_journal(&ui, &journal.borrow(), &jm, &cm, &pm);
            spawn_log(&api, &jtx, journal.borrow().account, journal.borrow().gen, q, LogMode::Replace);
        });
    }
    {
        let (api, ui_w, journal, jtx) = (api.clone(), ui.as_weak(), journal.clone(), jtx.clone());
        ui.on_journal_more(move || {
            let (q, acc, gen) = { let mut st = journal.borrow_mut(); (st.begin_more(), st.account, st.gen) };
            let Some(q) = q else { return };
            if let Some(ui) = ui_w.upgrade() { ui.set_journal_more_busy(true); }
            spawn_log(&api, &jtx, acc, gen, q, LogMode::Append);
        });
    }
    {
        let (api, journal, jtx) = (api.clone(), journal.clone(), jtx.clone());
        ui.on_journal_refresh(move || {
            let (acc, gen, q) = { let st = journal.borrow(); (st.account, st.gen, st.log_query(None)) };
            spawn_log(&api, &jtx, acc, gen, q, LogMode::Replace);
        });
    }
    {
        let (api, journal, jtx) = (api.clone(), journal.clone(), jtx.clone());
        ui.on_journal_clear(move || {
            let (account, gen, q) = { let mut st = journal.borrow_mut(); st.invalidate(); (st.account, st.gen, st.log_query(None)) };
            let (api, jtx) = (api.clone(), jtx.clone());
            std::thread::spawn(move || {
                // clear everything, then reload the first page in the same thread
                let res = api.post_json("/api/log/clear", &json!({})).and_then(|_| api.get(&q)).map(|v| parse_events(&v));
                let _ = jtx.send((account, gen, LogMode::Replace, res));
            });
        });
    }
    {
        let (api, ui_w, journal, jm, jtx, ctx) = (api.clone(), ui.as_weak(), journal.clone(), journal_model.clone(), jtx.clone(), ctx.clone());
        let (cm, pm) = (conflicts_model.clone(), copies_model.clone());
        ui.on_journal_resolve(move |path, choice| {
            let Some(ui) = ui_w.upgrade() else { return };
            let req = journal.borrow().resolve_request(&path, &choice);
            match req {
                Err(e) => { journal.borrow_mut().set_note(&e); refresh_journal(&ui, &journal.borrow(), &jm, &cm, &pm); }
                Ok(req) => { let (acc, gen, q) = { let st = journal.borrow(); (st.account, st.gen, st.log_query(None)) }; spawn_conflict_post(&api, &ctx, &jtx, acc, gen, req, None, q); }
            }
        });
    }
    {
        let (api, ui_w, journal, jm, jtx, ctx) = (api.clone(), ui.as_weak(), journal.clone(), journal_model.clone(), jtx.clone(), ctx.clone());
        let (cm, pm) = (conflicts_model.clone(), copies_model.clone());
        ui.on_journal_restore(move |key| {
            let Some(ui) = ui_w.upgrade() else { return };
            let req = journal.borrow().restore_request(&key);
            match req {
                Err(e) => { journal.borrow_mut().set_note(&e); refresh_journal(&ui, &journal.borrow(), &jm, &cm, &pm); }
                Ok(req) => { let (acc, gen, q) = { let st = journal.borrow(); (st.account, st.gen, st.log_query(None)) }; spawn_conflict_post(&api, &ctx, &jtx, acc, gen, req, Some("Копия восстановлена"), q); }
            }
        });
    }
    let settings = Rc::new(RefCell::new(SettingsState::default()));
    let (stx, srx) = channel::<SettingsMsg>();
    {
        let (api, ui_w, st, stx) = (api.clone(), ui.as_weak(), settings.clone(), stx.clone());
        ui.on_settings_set_conflict(move |i| {
            let Some(ui) = ui_w.upgrade() else { return };
            let v = conflict_value(i);
            let req = st.borrow().set_request("conflict", v);
            save_setting(&ui, &api, &stx, &st, "conflict", v, req);
        });
    }
    {
        let (api, ui_w, st, stx) = (api.clone(), ui.as_weak(), settings.clone(), stx.clone());
        ui.on_settings_set_poll(move |text| {
            let Some(ui) = ui_w.upgrade() else { return };
            let v = text.trim().to_string();
            let req = st.borrow().set_request("poll-interval", &v);
            save_setting(&ui, &api, &stx, &st, "poll-interval", &v, req);
        });
    }
    {
        let (api, ui_w, st, stx) = (api.clone(), ui.as_weak(), settings.clone(), stx.clone());
        ui.on_settings_set_lang(move |i| {
            let Some(ui) = ui_w.upgrade() else { return };
            let v = lang_code(i);
            let req = st.borrow().set_request("lang", v);
            save_setting(&ui, &api, &stx, &st, "lang", v, req);
        });
    }
    {
        let (api, ui_w, st, stx) = (api.clone(), ui.as_weak(), settings.clone(), stx.clone());
        ui.on_settings_set_tray(move |on| {
            let Some(ui) = ui_w.upgrade() else { return };
            let v = if on { "on" } else { "off" };
            let req = st.borrow().set_request("tray", v);
            save_setting(&ui, &api, &stx, &st, "tray", v, req);
        });
    }
    {
        let (api, ui_w, st, stx) = (api.clone(), ui.as_weak(), settings.clone(), stx.clone());
        ui.on_settings_set_autostart(move |on| {
            let Some(ui) = ui_w.upgrade() else { return };
            let v = if on { "on" } else { "off" };
            save_setting(&ui, &api, &stx, &st, "autostart", v, Ok(SettingsState::autostart_request(on)));
        });
    }
    {
        let (api, ui_w, st, stx) = (api.clone(), ui.as_weak(), settings.clone(), stx.clone());
        ui.on_ignore_add(move |t| {
            let Some(ui) = ui_w.upgrade() else { return };
            spawn_ignore(&ui, &api, &stx, &st, ignore::add_request(&t), Some(t.trim().to_string()));
        });
    }
    {
        let (api, ui_w, st, stx) = (api.clone(), ui.as_weak(), settings.clone(), stx.clone());
        ui.on_ignore_remove(move |t| {
            let Some(ui) = ui_w.upgrade() else { return };
            spawn_ignore(&ui, &api, &stx, &st, Ok(ignore::remove_request(&t)), None);
        });
    }
    {
        let (api, ui_w, st, stx) = (api.clone(), ui.as_weak(), settings.clone(), stx.clone());
        ui.on_ignore_defaults(move |on| {
            let Some(ui) = ui_w.upgrade() else { return };
            spawn_ignore(&ui, &api, &stx, &st, Ok(ignore::defaults_request(on)), None);
        });
    }
    {
        let (api, ui_w, st, stx) = (api.clone(), ui.as_weak(), settings.clone(), stx.clone());
        ui.on_ignore_check(move |t| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(q) = ignore::check_query(&t) else {
                st.borrow_mut().ign_check = "Введите путь".into();
                refresh_settings(&ui, &st.borrow(), false);
                return;
            };
            let (api, tx, path) = (api.clone(), stx.clone(), t.trim().to_string());
            std::thread::spawn(move || {
                let _ = tx.send(SettingsMsg::Checked { path, result: api.get(&q) });
            });
        });
    }
    let login = Rc::new(RefCell::new(LoginUi::default()));
    let (gtx, grx) = channel::<LoginMsg>();
    {
        let (api, ui_w, st, gtx) = (api.clone(), ui.as_weak(), login.clone(), gtx.clone());
        ui.on_login_save_client(move |id, secret| {
            let Some(ui) = ui_w.upgrade() else { return };
            match client_request(id.as_str(), secret.as_str()) {
                Err(e) => st.borrow_mut().notice = e,
                Ok(req) => {
                    st.borrow_mut().busy = true;
                    spawn_login_post(&api, &gtx, "client", req);
                }
            }
            refresh_login(&ui, &st.borrow());
        });
    }
    {
        let (api, ui_w, st, gtx, last, eff_sel) = (api.clone(), ui.as_weak(), login.clone(), gtx.clone(), last.clone(), eff_sel.clone());
        ui.on_login_start(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let mode = page_mode(ui.get_no_account(), ui.get_lg_relogin());
            let relogin = (mode == PageMode::Relogin).then(|| eff_sel.get());
            {
                // a new attempt forgets the previous one: its watch and its attempt number no longer count
                let mut s = st.borrow_mut();
                s.watch_known = None;
                s.attempt = None;
            }
            if !st.borrow().info.client {
                st.borrow_mut().notice = "Сначала сохраните ключи".into();
            } else {
                {
                    let mut s = st.borrow_mut();
                    s.busy = true;
                    s.notice.clear();
                    // add mode: remember the accounts that exist now; a new one later means this sign-in worked.
                    // Set only now, after the keys check; if the start request fails, Done clears it again.
                    if mode == PageMode::Add {
                        s.watch_known = Some(last.borrow().accounts.iter().map(|a| a.0).collect());
                    }
                }
                let (api, gtx) = (api.clone(), gtx.clone());
                std::thread::spawn(move || {
                    let req = start_request(relogin);
                    // start the flow, then ask the daemon to open the address in the desktop browser;
                    // the answer carries the attempt number, which Done stores
                    let result = api.post_json(&req.path, &req.body).and_then(|v| {
                        let url = parse_start(&v)?;
                        let attempt = parse_attempt(&v)?;
                        let o = open_url_request(&url);
                        api.post_json(&o.path, &o.body)?;
                        Ok(json!({ "attempt": attempt }))
                    });
                    let _ = gtx.send(LoginMsg::Done { what: "start", result });
                });
            }
            refresh_login(&ui, &st.borrow());
        });
    }
    {
        let (api, ui_w, st, gtx) = (api.clone(), ui.as_weak(), login.clone(), gtx.clone());
        ui.on_login_finish(move |addr| {
            let Some(ui) = ui_w.upgrade() else { return };
            if st.borrow().busy { return; }
            match finish_request(addr.as_str()) {
                Err(e) => st.borrow_mut().notice = e,
                Ok(req) => {
                    {
                        let mut s = st.borrow_mut();
                        s.busy = true;
                        s.notice.clear();
                    }
                    spawn_login_post(&api, &gtx, "finish", req);
                }
            }
            refresh_login(&ui, &st.borrow());
        });
    }
    let report = Rc::new(RefCell::new(ReportState::default()));
    let (rptx, rprx) = channel::<ReportMsg>();
    {
        let (ui_w, st) = (ui.as_weak(), report.clone());
        ui.on_report_note_edited(move |t| {
            let Some(ui) = ui_w.upgrade() else { return };
            st.borrow_mut().set_note(t.as_str(), now_ms());
            refresh_report(&ui, &st.borrow());
        });
    }
    {
        let (ui_w, st) = (ui.as_weak(), report.clone());
        ui.on_report_hide_names(move |on| {
            let Some(ui) = ui_w.upgrade() else { return };
            st.borrow_mut().set_hide_names(on, now_ms());
            refresh_report(&ui, &st.borrow());
        });
    }
    {
        let (ui_w, st) = (ui.as_weak(), report.clone());
        ui.on_report_retry(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            st.borrow_mut().retry();
            refresh_report(&ui, &st.borrow());
        });
    }
    {
        let (api, ui_w, st, rptx) = (api.clone(), ui.as_weak(), report.clone(), rptx.clone());
        ui.on_report_save(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            if st.borrow().busy { return; }
            let req = st.borrow().save_request();
            match req {
                Err(e) => st.borrow_mut().action_error = e,
                Ok(req) => {
                    {
                        let mut s = st.borrow_mut();
                        s.busy = true;
                        s.result.clear();
                        s.action_error.clear();
                    }
                    spawn_report_action(&api, &rptx, "save", req);
                }
            }
            refresh_report(&ui, &st.borrow());
        });
    }
    {
        let (api, ui_w, st, rptx) = (api.clone(), ui.as_weak(), report.clone(), rptx.clone());
        ui.on_report_open(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            if st.borrow().busy { return; }
            let req = st.borrow().open_request();
            match req {
                Err(e) => st.borrow_mut().action_error = e,
                Ok(req) => {
                    {
                        let mut s = st.borrow_mut();
                        s.busy = true;
                        s.result.clear();
                        s.action_error.clear();
                    }
                    spawn_report_action(&api, &rptx, "open", req);
                }
            }
            refresh_report(&ui, &st.borrow());
        });
    }
    let (atx, arx) = channel::<Applied>();
    let (rtx, rrx) = channel::<RootDone>();
    let (ltx, lrx) = std::sync::mpsc::channel::<Loaded>();
    let (ftx, frx) = channel::<FilesLoaded>();
    let (dtx, drx) = channel::<FileDone>();

    {
        let (api, ui_w, folders, tree_model, ltx, eff_sel, ftx) = (api.clone(), ui.as_weak(), folders.clone(), tree_model.clone(), ltx.clone(), eff_sel.clone(), ftx.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        ui.on_folders_toggle_open(move |path| {
            let Some(ui) = ui_w.upgrade() else { return };
            let load = folders.borrow_mut().on_toggle_open(path.as_str());
            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
            if let Some(p) = load {
                if eff_sel.get() != 0 { spawn_load(&api, &ltx, eff_sel.get(), p); }
            } else if folders.borrow_mut().want_files(path.as_str()) {
                spawn_files(&api, &ftx, eff_sel.get(), folders.borrow().gen, path.to_string());
            }
        });
    }
    {
        let (api, ui_w, folders, tree_model, dtx) = (api.clone(), ui.as_weak(), folders.clone(), tree_model.clone(), dtx.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        ui.on_folders_toggle_file(move |path, on| {
            let Some(ui) = ui_w.upgrade() else { return };
            let (account, gen, req) = {
                let mut st = folders.borrow_mut();
                if st.busy || st.root_busy { return; }
                st.busy = true;
                (st.account, st.gen, model::files::select_request(st.account, path.as_str(), on))
            };
            result.replace(String::new());
            spawn_file_post(&api, &dtx, account, gen, model::pending::parent_of(path.as_str()).to_string(), false, on, req);
            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
        });
    }
    {
        let (api, ui_w, folders, tree_model, dtx) = (api.clone(), ui.as_weak(), folders.clone(), tree_model.clone(), dtx.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        ui.on_folders_select_all(move |folder, on| {
            let Some(ui) = ui_w.upgrade() else { return };
            let (account, gen, req) = {
                let mut st = folders.borrow_mut();
                if st.busy || st.root_busy { return; }
                st.busy = true;
                (st.account, st.gen, model::files::select_all_request(st.account, folder.as_str(), on))
            };
            result.replace(String::new());
            spawn_file_post(&api, &dtx, account, gen, folder.to_string(), true, on, req);
            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
        });
    }
    {
        let (api, ui_w, folders, tree_model, ltx, ftx) = (api.clone(), ui.as_weak(), folders.clone(), tree_model.clone(), ltx.clone(), ftx.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        ui.on_folders_retry(move |path, files| {
            let Some(ui) = ui_w.upgrade() else { return };
            let (acc, gen) = (folders.borrow().account, folders.borrow().gen);
            if acc == 0 { return; }
            if files {
                if folders.borrow_mut().retry_files(path.as_str()) { spawn_files(&api, &ftx, acc, gen, path.to_string()); }
            } else if folders.borrow_mut().retry_kids(path.as_str()) {
                spawn_load(&api, &ltx, acc, path.to_string());
            }
            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
        });
    }
    {
        let (ui_w, folders, tree_model) = (ui.as_weak(), folders.clone(), tree_model.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        ui.on_folders_more_files(move |folder| {
            let Some(ui) = ui_w.upgrade() else { return };
            folders.borrow_mut().tree.show_more_files(folder.as_str());
            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
        });
    }
    {
        let (ui_w, folders, tree_model) = (ui.as_weak(), folders.clone(), tree_model.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        ui.on_folders_toggle_check(move |path| {
            let Some(ui) = ui_w.upgrade() else { return };
            folders.borrow_mut().on_toggle_check(path.as_str());
            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
        });
    }
    {
        let (api, ui_w, folders, tree_model, atx) = (api.clone(), ui.as_weak(), folders.clone(), tree_model.clone(), atx.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        ui.on_folders_apply(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            {
                let st = folders.borrow();
                if st.busy || st.root_busy || st.pending_count() == 0 { return; }
            }
            let planned = {
                let st = folders.borrow();
                plan_requests(&st.ops(), &st.pending, st.account).map(|r| (r, st.account))
            };
            match planned {
                Err(e) => result.replace(e),
                Ok((reqs, account)) => {
                    folders.borrow_mut().busy = true;
                    result.replace(String::new());
                    let (api, atx) = (api.clone(), atx.clone());
                    std::thread::spawn(move || {
                        let (done, bad) = run_requests(&reqs, |p, b| api.post_json(p, b));
                        let _ = atx.send((account, done, bad));
                    });
                    String::new()
                }
            };
            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
        });
    }
    {
        // Root-files switch and account folder: independent requests; they reload only the root node and keep pending changes.
        let (api, ui_w, folders, tree_model, rtx) = (api.clone(), ui.as_weak(), folders.clone(), tree_model.clone(), rtx.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        let send: Rc<dyn Fn(Request)> = {
            let (api, ui_w, folders, tree_model, rtx) = (api.clone(), ui_w.clone(), folders.clone(), tree_model.clone(), rtx.clone());
            let (changes_model, result) = (changes_model.clone(), result.clone());
            Rc::new(move |req: Request| {
                let Some(ui) = ui_w.upgrade() else { return };
                if folders.borrow().busy || folders.borrow().root_busy { return; }
                let token = folders.borrow_mut().begin_root();
                result.replace(String::new());
                let (api, rtx, account) = (api.clone(), rtx.clone(), folders.borrow().account);
                std::thread::spawn(move || {
                    let res = api.post_json(&req.path, &req.body);
                    let files_off = res.as_ref().map_or(false, model::tree::parse_root_files_off);
                    let value = req.body["value"].as_str().unwrap_or("").to_string();
                    let _ = rtx.send((account, token, req.label, value, files_off, res.map(|_| ())));
                });
                refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
            })
        };
        let s1 = send.clone();
        let f1 = folders.clone();
        ui.on_folders_toggle_root_files(move |on| {
            // end the shared borrow before `send` takes borrow_mut (a temporary in the argument would live through the call)
            let account = f1.borrow().account;
            s1(model::tree::root_files_request(account, on))
        });
        ui.on_folders_save_root(move |v| match pages::folders::valid_root(v.as_str()) {
            Ok(p) => {
                // the borrow must end before `send`, which takes borrow_mut
                let account = folders.borrow().account;
                send(pages::folders::root_request(account, &p))
            }
            Err(e) => {
                let Some(ui) = ui_w.upgrade() else { return };
                result.replace(e.to_string());
                refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
            }
        });
        let _ = api;
    }
    {
        let (ui_w, folders, tree_model) = (ui.as_weak(), folders.clone(), tree_model.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        ui.on_folders_reset_local(move |path| {
            let Some(ui) = ui_w.upgrade() else { return };
            folders.borrow_mut().pending.clear_local(path.as_str());
            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
        });
    }
    {
        let (ui_w, folders, tree_model) = (ui.as_weak(), folders.clone(), tree_model.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        ui.on_folders_cancel(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            folders.borrow_mut().cancel();
            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
        });
    }

    {
        let (ui_w, selected, last, eff_sel) = (ui.as_weak(), selected.clone(), last.clone(), eff_sel.clone());
        ui.on_select_account(move |i| {
            let ui = ui_w.unwrap();
            if let Some(a) = last.borrow().accounts.get(i as usize) {
                selected.set(a.0);
            }
            eff_sel.set(apply(&ui, &last.borrow(), selected.get()));
        });
    }
    {
        let (api, ui_w) = (api.clone(), ui.as_weak());
        ui.on_toggle_pause(move || {
            let paused = ui_w.unwrap().get_paused();
            let (api, ui_w) = (api.clone(), ui_w.clone());
            std::thread::spawn(move || {
                let r = api.post(if paused { "/api/resume" } else { "/api/pause" });
                show_action_result(ui_w, r);
            });
        });
    }
    {
        let (api, ui_w, eff_sel) = (api.clone(), ui.as_weak(), eff_sel.clone());
        ui.on_account_toggle_pause(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let req = pause_request(eff_sel.get(), !ui.get_account_paused());
            account_action(&ui, &api, req, false);
        });
    }
    {
        let (api, ui_w, eff_sel) = (api.clone(), ui.as_weak(), eff_sel.clone());
        ui.on_account_logout(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            account_action(&ui, &api, logout_request(eff_sel.get()), true);
        });
    }
    {
        let (api, ui_w) = (api.clone(), ui.as_weak());
        ui.on_sync_now(move || {
            let (api, ui_w) = (api.clone(), ui_w.clone());
            std::thread::spawn(move || {
                let r = api.post("/api/sync");
                show_action_result(ui_w, r);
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
    // debug hooks for checking the window without a mouse; not documented for users
    // Local folder picker dialog (opened by folders-pick-local for a Drive path)
    let picker = Rc::new(RefCell::new(PickerState::default()));
    let dirs_model = Rc::new(VecModel::<DirRow>::default());
    ui.set_picker_dirs(ModelRc::from(dirs_model.clone()));
    let (ptx, prx) = channel::<(u64, Result<Value, String>)>();
    {
        let (api, ui_w, picker, dm, ptx, folders) = (api.clone(), ui.as_weak(), picker.clone(), dirs_model.clone(), ptx.clone(), folders.clone());
        ui.on_folders_pick_local(move |target| {
            let Some(ui) = ui_w.upgrade() else { return };
            let cur = if target.as_str() == pages::fs::ROOT_TARGET {
                pages::fs::root_pick_start(ui.get_folders_root_edit().as_str(), |p| std::path::Path::new(p).is_dir())
            } else {
                folders.borrow().pending.changes.get(target.as_str()).filter(|c| c.mode == model::pending::Mode::Custom).map(|c| c.local.clone()).unwrap_or_default()
            };
            let seq = {
                let mut st = picker.borrow_mut();
                st.target = target.to_string();
                st.open = true;
                st.error.clear();
                st.listing = Default::default();
                st.begin()
            };
            refresh_picker(&ui, &picker.borrow(), &dm);
            spawn_pick(&api, &ptx, seq, cur, None);
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_folders_pick_root(move || {
            if let Some(ui) = ui_w.upgrade() { ui.invoke_folders_pick_local(pages::fs::ROOT_TARGET.into()); }
        });
    }
    // open a folder / go up / go home: all are "list this path"
    let pick_list = {
        let (api, ui_w, picker, dm, ptx) = (api.clone(), ui.as_weak(), picker.clone(), dirs_model.clone(), ptx.clone());
        Rc::new(move |path: Option<String>| {
            let Some(ui) = ui_w.upgrade() else { return };
            let Some(path) = path else { return };
            let seq = picker.borrow_mut().begin();
            refresh_picker(&ui, &picker.borrow(), &dm);
            spawn_pick(&api, &ptx, seq, path, None);
        })
    };
    {
        let (f, picker) = (pick_list.clone(), picker.clone());
        ui.on_picker_open_dir(move |p| if picker.borrow().open { f(Some(p.to_string())) });
    }
    {
        let (f, picker) = (pick_list.clone(), picker.clone());
        ui.on_picker_up(move || { let up = picker.borrow().listing.parent.clone(); if picker.borrow().open { f(up) } });
    }
    {
        let (f, picker) = (pick_list.clone(), picker.clone());
        ui.on_picker_home(move || { let h = picker.borrow().home_target(); if picker.borrow().open { f(Some(h)) } });
    }
    {
        let (api, ui_w, picker, dm, ptx) = (api.clone(), ui.as_weak(), picker.clone(), dirs_model.clone(), ptx.clone());
        ui.on_picker_make_dir(move |name| {
            let Some(ui) = ui_w.upgrade() else { return };
            if !picker.borrow().open { return; }
            if !model::fs::valid_folder_name(name.as_str()) {
                picker.borrow_mut().error = "Имя папки: не пустое, без «/»".into();
                refresh_picker(&ui, &picker.borrow(), &dm);
                return;
            }
            let (seq, parent) = { let mut st = picker.borrow_mut(); st.error.clear(); let p = st.listing.path.clone(); (st.begin(), p) };
            refresh_picker(&ui, &picker.borrow(), &dm);
            spawn_pick(&api, &ptx, seq, String::new(), Some((parent, name.to_string())));
        });
    }
    {
        let (ui_w, picker, dm, folders, tree_model, changes_model, result) = (ui.as_weak(), picker.clone(), dirs_model.clone(), folders.clone(), tree_model.clone(), changes_model.clone(), result.clone());
        ui.on_picker_choose(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            let (open, busy, writable, path, target) = { let st = picker.borrow(); (st.open, st.busy, st.can_write, st.listing.path.clone(), st.target.clone()) };
            if !open || busy || !writable || path.is_empty() { return; }
            picker.borrow_mut().close();
            refresh_picker(&ui, &picker.borrow(), &dm);
            if target == pages::fs::ROOT_TARGET {
                // same path as typing the folder and pressing "Сохранить": all validation is reused
                ui.set_folders_root_edit(path.clone().into());
                ui.invoke_folders_save_root(path.into());
                return;
            }
            folders.borrow_mut().pending.set_local(&target, &path);
            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
        });
    }
    {
        let (ui_w, picker, dm) = (ui.as_weak(), picker.clone(), dirs_model.clone());
        ui.on_picker_cancel(move || {
            let Some(ui) = ui_w.upgrade() else { return };
            picker.borrow_mut().close();
            refresh_picker(&ui, &picker.borrow(), &dm);
        });
    }
    let pick_timer = slint::Timer::default();
    {
        let (ui_w, picker, dm) = (ui.as_weak(), picker.clone(), dirs_model.clone());
        pick_timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
            let Some(ui) = ui_w.upgrade() else { return };
            while let Ok((seq, res)) = prx.try_recv() {
                let mut st = picker.borrow_mut();
                if !st.open || seq != st.seq { continue; }
                st.busy = false;
                match res {
                    Ok(v) => st.set_listing(model::fs::parse_listing(&v), pages::fs::real_writable),
                    Err(e) => st.error = e,
                }
                drop(st);
                refresh_picker(&ui, &picker.borrow(), &dm);
            }
        });
    }
    // CULUMBUS_CHECK=path1,path2: tick these tree paths once the root is loaded; CULUMBUS_APPLY=1: then press Apply
    // These hooks press buttons and change ticks by themselves, so they work only with CULUMBUS_DEBUG=1.
    let debug_on = std::env::var("CULUMBUS_DEBUG").is_ok_and(|v| v == "1");
    let debug_checks: Vec<String> = std::env::var("CULUMBUS_CHECK").ok().filter(|_| debug_on).map(|v| v.split(',').filter(|p| !p.is_empty()).map(String::from).collect()).unwrap_or_default();
    let debug_apply = debug_on && std::env::var("CULUMBUS_APPLY").is_ok();
    // CULUMBUS_PICK=<drive path>: after the ticks open the folder dialog for it; CULUMBUS_PICK_CHOOSE=<abs path>: after its first listing choose that folder (then APPLY runs)
    // CULUMBUS_OPEN=path1,path2: expand these folders (and their parents) once the root is loaded
    let debug_open: Vec<String> = std::env::var("CULUMBUS_OPEN").ok().filter(|_| debug_on).map(|v| v.split(',').filter(|p| !p.is_empty()).map(String::from).collect()).unwrap_or_default();
    let debug_open_todo = Cell::new(!debug_open.is_empty());
    // CULUMBUS_PICK=@root opens the dialog for the account root folder
    let debug_pick = std::env::var("CULUMBUS_PICK").ok().filter(|p| debug_on && !p.is_empty()).map(|p| if p == "@root" { pages::fs::ROOT_TARGET.to_string() } else { p });
    let debug_choose = std::env::var("CULUMBUS_PICK_CHOOSE").ok().filter(|p| debug_on && !p.is_empty());
    let (dbg_picker, dbg_dirs) = (picker.clone(), dirs_model.clone());
    let debug_done = Cell::new(0u8);
    let timer = slint::Timer::default();
    {
        let (ui_w, selected, last, eff_sel) = (ui.as_weak(), selected.clone(), last.clone(), eff_sel.clone());
        let (api, folders, tree_model) = (api.clone(), folders.clone(), tree_model.clone());
        let (changes_model, result) = (changes_model.clone(), result.clone());
        let (journal, journal_model, jtx) = (journal.clone(), journal_model.clone(), jtx.clone());
        let (conflicts_model, copies_model, ctx) = (conflicts_model.clone(), copies_model.clone(), ctx.clone());
        let mut ticks = 0u32;
        let mut poll_ticks = 0u32;
        let (settings, stx) = (settings.clone(), stx.clone());
        let (login, gtx) = (login.clone(), gtx.clone());
        let (report, rptx) = (report.clone(), rptx.clone());
        let mut r_open = false;
        let dbg_note = std::env::var("CULUMBUS_REPORT_NOTE").ok().filter(|_| debug_on);
        let dbg_save = debug_on && std::env::var("CULUMBUS_REPORT_SAVE").is_ok();
        let (mut dbg_note_todo, mut dbg_save_todo) = (dbg_note.is_some(), dbg_save);
        let (mut g_ticks, mut g_inflight) = (0u32, false);
        let (mut s_ticks, mut s_inflight) = (0u32, false);
        let mut s_last: Option<std::time::Instant> = None; // last settings load start; failed loads retry no more than every 5 s
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
            let mut newest = None;
            while let Ok(s) = rx.try_recv() {
                newest = Some(s);
            }
            let Some(ui) = ui_w.upgrade() else { return };
            if let Some(s) = newest {
                eff_sel.set(apply(&ui, &s, selected.get()));
                *last.borrow_mut() = s;
            }
            // account changed (or first snapshot): restart the tree and load its root
            let sel = eff_sel.get();
            if sel == 0 && folders.borrow().account != 0 {
                // the last account is gone: drop its tree and errors, send no requests for account 0
                folders.borrow_mut().clear();
                result.replace(String::new());
                refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
            }
            if sel != 0 && folders.borrow().account != sel {
                folders.borrow_mut().reset(sel);
                result.replace(String::new());
                refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
                spawn_load(&api, &ltx, sel, String::new());
            }
            // first Drive listing still running: ask for the root again every 3 s until it is done
            if folders.borrow_mut().poll_due(ui.get_page() == "folders", &mut poll_ticks) {
                spawn_load(&api, &ltx, sel, String::new());
            }
            while let Ok((acc, path, res)) = lrx.try_recv() {
                if acc == folders.borrow().account {
                    if let Some(e) = folders.borrow_mut().apply_loaded(&path, res) {
                        result.replace(e);
                    }
                    if path.is_empty() && debug_open_todo.get() && folders.borrow().tree.kids.contains_key("") {
                        debug_open_todo.set(false);
                        for p in &debug_open {
                            let mut cur = String::new();
                            for part in p.split('/') {
                                if !cur.is_empty() { cur.push('/'); }
                                cur.push_str(part);
                                folders.borrow_mut().tree.open.insert(cur.clone());
                            }
                        }
                    }
                    refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
                    let gen = folders.borrow().gen;
                    if folders.borrow().tree.kids.contains_key(&path) {
                        if folders.borrow_mut().want_files(&path) {
                            spawn_files(&api, &ftx, acc, gen, path.clone());
                        }
                        // opened by CULUMBUS_OPEN: load the open sub-folders that are still unknown
                        if !debug_open.is_empty() {
                            let todo: Vec<String> = { let st = folders.borrow(); st.tree.kids[&path].iter().filter(|k| st.tree.open.contains(*k) && st.tree.needs_load(k) && !st.tree.kids_err.contains_key(*k)).cloned().collect() };
                            for k in todo { spawn_load(&api, &ltx, acc, k); }
                        }
                    }
                }
            }
            while let Ok((acc, gen, path, res)) = frx.try_recv() {
                let step = folders.borrow_mut().finish_files(gen, &path);
                if acc != folders.borrow().account { continue; }
                match step {
                    pages::folders::FilesStep::Stale => {}
                    pages::folders::FilesStep::Reload => spawn_files(&api, &ftx, acc, gen, path),
                    pages::folders::FilesStep::Apply => {
                        {
                            let mut st = folders.borrow_mut();
                            match res { Ok(f) => st.tree.apply_files(&path, f), Err(e) => st.files_failed(&path, &e) }
                            st.release_pick(&path);
                        }
                        refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
                    }
                }
            }
            while let Ok((acc, gen, folder, all, on, res)) = drx.try_recv() {
                if acc == folders.borrow().account && gen == folders.borrow().gen {
                    result.replace(pages::folders::files_result_text(all, on, &res));
                    // busy stays on until the folder's files are reloaded (no clicks on a stale tick)
                    let start = {
                        let mut st = folders.borrow_mut();
                        st.awaiting = Some(folder.clone());
                        st.reload_files(&folder)
                    };
                    if start { spawn_files(&api, &ftx, acc, gen, folder.clone()); }
                    // parent listing refreshes the folder's state / chip
                    spawn_load(&api, &ltx, acc, model::pending::parent_of(&folder).to_string());
                    refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
                }
            }
            while let Ok((acc, done, bad)) = arx.try_recv() {
                if acc == folders.borrow().account {
                    result.replace(result_text(&done, &bad));
                    let paths = folders.borrow_mut().refresh_all();
                    refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
                    for p in paths {
                        spawn_load(&api, &ltx, acc, p);
                    }
                }
            }
            while let Ok((acc, token, label, value, files_off, res)) = rrx.try_recv() {
                // the token ties the answer to its own request (account switches and repeats make older ones stale)
                let same = acc == folders.borrow().account;
                if same && folders.borrow_mut().finish_root(token) {
                    result.replace(pages::folders::root_result_text(&label, ui.get_account_links() as i64, &folders.borrow().root, &value, files_off, &res));
                    if files_off && res.is_ok() {
                        if let Some(r) = folders.borrow_mut().root_files.as_mut() { r.enabled = false; }
                    }
                    refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
                    // reload even on Err: the daemon may have done it after our timeout
                    spawn_load(&api, &ltx, acc, String::new());
                }
            }
            // journal: load on first open / account change, then reload the first page every 10 s while open
            if ui.get_page() == "journal" && sel != 0 {
                ticks += 1;
                if journal.borrow().account != sel {
                    journal.borrow_mut().reset(sel);
                    refresh_journal(&ui, &journal.borrow(), &journal_model, &conflicts_model, &copies_model);
                    spawn_log(&api, &jtx, sel, journal.borrow().gen, journal.borrow().log_query(None), LogMode::Replace);
                    spawn_conflicts(&api, &ctx);
                    ticks = 0;
                } else if ticks >= 40 {
                    ticks = 0;
                    spawn_log(&api, &jtx, sel, journal.borrow().gen, journal.borrow().log_query(None), LogMode::Auto);
                    spawn_conflicts(&api, &ctx);
                }
            } else {
                ticks = 0;
            }
            if journal.borrow_mut().tick_note() {
                refresh_journal(&ui, &journal.borrow(), &journal_model, &conflicts_model, &copies_model);
            }
            while let Ok((acc, gen, mode, res)) = jrx.try_recv() {
                if journal.borrow_mut().apply_reply(acc, gen, mode, res) {
                    refresh_journal(&ui, &journal.borrow(), &journal_model, &conflicts_model, &copies_model);
                }
            }
            while let Ok(msg) = crx.try_recv() {
                match msg {
                    ConfMsg::Conflicts(Ok(v)) => journal.borrow_mut().apply_conflicts(parse_conflicts(&v)),
                    ConfMsg::Conflicts(Err(e)) | ConfMsg::Note(e) => journal.borrow_mut().set_note(&e),
                }
                refresh_journal(&ui, &journal.borrow(), &journal_model, &conflicts_model, &copies_model);
            }
            // settings: load on first open, then every 10 s while open (the interval field is only reset by load/save)
            if ui.get_page() == "settings" {
                s_ticks += 1;
                let retry_ok = s_last.map_or(true, |t| t.elapsed() >= Duration::from_secs(5));
                if !s_inflight && ((!settings.borrow().loaded && retry_ok) || s_ticks >= 40) {
                    s_ticks = 0;
                    s_last = Some(std::time::Instant::now());
                    s_inflight = true;
                    spawn_settings_load(&api, &stx);
                }
            } else {
                s_ticks = 0;
            }
            while let Ok(msg) = srx.try_recv() {
                match msg {
                    SettingsMsg::IgnoreDone { result, list, clear } => {
                        let mut st = settings.borrow_mut();
                        st.ign_busy = false;
                        st.ign_check.clear();
                        st.apply_ignore(list);
                        match result {
                            Ok(_) => {
                                if clear.as_deref().is_some_and(|r| ui.get_ign_new().trim() == r) {
                                    ui.set_ign_new("".into());
                                }
                            }
                            Err(e) => st.ign_error = ignore_error_text(&e),
                        }
                        refresh_settings(&ui, &st, false);
                    }
                    SettingsMsg::Checked { path, result } => {
                        settings.borrow_mut().apply_check(&path, result);
                        refresh_settings(&ui, &settings.borrow(), false);
                    }
                    SettingsMsg::Loaded { settings: res, autostart, ignore } => {
                        s_inflight = false;
                        let first = !settings.borrow().loaded;
                        match res {
                            Ok(v) => settings.borrow_mut().apply_loaded(&v),
                            Err(e) => settings.borrow_mut().failed(&format!("Не удалось загрузить настройки: {e}")),
                        }
                        if let Ok(v) = autostart {
                            settings.borrow_mut().apply_autostart(&v);
                        }
                        if !settings.borrow().ign_busy {
                            settings.borrow_mut().apply_ignore(ignore);
                        }
                        refresh_settings(&ui, &settings.borrow(), first);
                    }
                    SettingsMsg::Saved { key, value, result } => {
                        let with_poll = key == "poll-interval";
                        match result {
                            Ok(v) if key == "autostart" => {
                                let mut st = settings.borrow_mut();
                                st.apply_autostart(&v);
                                if v.get("enabled").is_none() {
                                    st.autostart = value == "on";
                                }
                                st.notice.clear();
                            }
                            Ok(_) => settings.borrow_mut().saved(&key, &value),
                            Err(e) => settings.borrow_mut().failed(&e),
                        }
                        refresh_settings(&ui, &settings.borrow(), with_poll);
                    }
                }
            }
            // login: load on first open, then every 2 s while open to notice a finished sign-in
            if ui.get_page() == "login" {
                g_ticks += 1;
                if !g_inflight && (!login.borrow().loaded || g_ticks >= 8) {
                    g_ticks = 0;
                    g_inflight = true;
                    let (api, gtx) = (api.clone(), gtx.clone());
                    std::thread::spawn(move || {
                        let _ = gtx.send(LoginMsg::Info(api.get("/api/google")));
                    });
                }
            } else {
                g_ticks = 0;
                // left the login page: the add-mode watch ends, a later account added elsewhere must not switch the window
                login.borrow_mut().watch_known = None;
            }
            while let Ok(msg) = grx.try_recv() {
                match msg {
                    LoginMsg::Info(res) => {
                        g_inflight = false;
                        let mut st = login.borrow_mut();
                        st.loaded = true;
                        match res {
                            Ok(v) => {
                                let info = parse_google(&v);
                                if info.signed_in && !st.info.signed_in && !st.step.is_empty() {
                                    st.step = "Готово: вход выполнен".into();
                                }
                                // only the result of the attempt this window started (a poll from before the button press is stale)
                                if let Some(r) = info.result.clone().filter(|r| is_current(r, st.attempt)).filter(|_| !st.step.is_empty() || st.watch_known.is_some()) {
                                    if let Some(msg) = failure_notice(&r) {
                                        // the sign-in ended without an account: say why, and do not wait for a result any more
                                        st.notice = msg;
                                        st.step.clear();
                                        st.watch_known = None;
                                    } else if !is_success(&r) {
                                        // neither an account nor an error: not an answer to show
                                    } else if r.already_added && st.watch_known.is_some() {
                                        // add mode came back with an account we already have: not a success
                                        st.notice = already_added_message(&r.email);
                                        st.step.clear();
                                        st.watch_known = None;
                                    } else if st.watch_known.is_none() {
                                        st.step = "Готово: вход выполнен".into(); // relogin / first sign-in
                                    }
                                }
                                st.info = info;
                            }
                            Err(e) => st.notice = format!("Не удалось загрузить состояние входа: {e}"),
                        }
                        drop(st);
                        refresh_login(&ui, &login.borrow());
                    }
                    LoginMsg::Done { what, result } => {
                        {
                            let mut st = login.borrow_mut();
                            st.busy = false;
                            match (what, result) {
                                (_, Err(e)) => {
                                // a failed start must not leave the add-mode watch behind
                                if what == "start" {
                                    st.watch_known = None;
                                }
                                st.notice = e
                            }
                                ("client", Ok(_)) => {
                                    st.notice.clear();
                                    st.saved_tick += 1; // closes the replace-keys form
                                }
                                ("start", Ok(v)) => {
                                    st.attempt = parse_attempt(&v).ok();
                                    st.step = "Откройте страницу входа в браузере и разрешите доступ".into();
                                }
                                ("finish", Ok(_)) => st.step = "Проверяю вход…".into(),
                                _ => {}
                            }
                            // reload the state right away (also after errors: the daemon may have changed it)
                            st.loaded = false;
                        }
                        refresh_login(&ui, &login.borrow());
                    }
                }
            }
            // add mode: a new account in the snapshot means the sign-in worked: select it and open its folders
            let added = {
                let st = login.borrow();
                st.watch_known.as_ref().and_then(|k| new_account(k, &last.borrow().accounts.iter().map(|a| a.0).collect::<Vec<_>>()))
            };
            if let Some(id) = added {
                {
                    let mut st = login.borrow_mut();
                    st.watch_known = None;
                    st.step.clear();
                    st.notice.clear();
                }
                selected.set(id);
                eff_sel.set(apply(&ui, &last.borrow(), id));
                ui.set_page("folders".into());
                refresh_login(&ui, &login.borrow());
            }
            // report: a fresh build on every open and after every change of the inputs (one at a time; the tick is the debounce)
            if ui.get_page() == "report" {
                if !r_open {
                    r_open = true;
                    report.borrow_mut().touch_open();
                    refresh_report(&ui, &report.borrow());
                }
                if dbg_note_todo {
                    dbg_note_todo = false;
                    if let Some(n) = &dbg_note {
                        ui.set_rp_note(n.as_str().into());
                        report.borrow_mut().set_note(n, now_ms());
                    }
                }
                if report.borrow().build_due(now_ms()) {
                    let (gen, req) = report.borrow_mut().begin_build();
                    refresh_report(&ui, &report.borrow());
                    let (api, rptx) = (api.clone(), rptx.clone());
                    std::thread::spawn(move || {
                        let _ = rptx.send(ReportMsg::Built(gen, api.post_json_slow(&req.path, &req.body)));
                    });
                }
                if dbg_save_todo && report.borrow().ready() {
                    dbg_save_todo = false;
                    ui.invoke_report_save();
                }
            } else {
                r_open = false;
            }
            while let Ok(msg) = rprx.try_recv() {
                match msg {
                    ReportMsg::Built(gen, res) => report.borrow_mut().apply_built(gen, res),
                    ReportMsg::Done { what, result } => report.borrow_mut().apply_action(what, result),
                }
                refresh_report(&ui, &report.borrow());
            }
            // debug hooks (see above): run the same callbacks once, after the root has loaded
            if debug_done.get() == 0 && (!debug_checks.is_empty() || debug_pick.is_some()) && !folders.borrow().rows().is_empty() {
                debug_done.set(1);
                for p in &debug_checks {
                    ui.invoke_folders_toggle_check(p.as_str().into());
                }
                if let Some(p) = &debug_pick {
                    ui.invoke_folders_pick_local(p.as_str().into());
                } else if debug_apply {
                    ui.invoke_folders_apply();
                }
            }
            if debug_done.get() == 1 && debug_pick.is_some() {
                let ready = { let st = dbg_picker.borrow(); st.open && !st.busy && !st.listing.path.is_empty() };
                if ready {
                    debug_done.set(2);
                    if let Some(c) = &debug_choose {
                        let target = dbg_picker.borrow().target.clone();
                        dbg_picker.borrow_mut().close();
                        refresh_picker(&ui, &dbg_picker.borrow(), &dbg_dirs);
                        if target == pages::fs::ROOT_TARGET {
                            ui.set_folders_root_edit(c.as_str().into());
                            ui.invoke_folders_save_root(c.as_str().into());
                        } else {
                            folders.borrow_mut().pending.set_local(&target, c);
                            refresh_folders(&ui, &folders.borrow(), &tree_model, &changes_model, &result.borrow());
                            if debug_apply { ui.invoke_folders_apply(); }
                        }
                    }
                }
            }
        });
    }
    // CULUMBUS_SNAPSHOT=/path/x.ppm: save a picture of the window after CULUMBUS_SNAPSHOT_DELAY seconds (default 2) and quit (for checking the layout without a screen grab)
    let snap_timer = slint::Timer::default();
    if let Some(path) = std::env::var_os("CULUMBUS_SNAPSHOT") {
        let ui_w = ui.as_weak();
        let delay = std::env::var("CULUMBUS_SNAPSHOT_DELAY").ok().and_then(|v| v.parse::<f64>().ok()).filter(|s| *s >= 0.0).unwrap_or(2.0);
        snap_timer.start(slint::TimerMode::SingleShot, Duration::from_secs_f64(delay), move || {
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

#[cfg(test)]
mod layout_tests {
    use super::*;
    use i_slint_backend_testing::ElementHandle;

    #[test]
    fn journal_blocks_have_height() {
        // Element lookup needs debug info (enabled in build.rs).
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        ui.set_page("journal".into());
        ui.set_journal_conflicts(ModelRc::new(VecModel::from(vec![ConflictRow { path: "a/Plan.xlsx".into(), info: "x".into() }])));
        ui.set_journal_copies(ModelRc::new(VecModel::from(vec![
            CopyRow { key: "k1".into(), when: "1".into(), path: "r".into(), side: "компьютер".into(), size: "1".into(), restorable: true },
            CopyRow { key: "k2".into(), when: "1".into(), path: "n".into(), side: "облако".into(), size: "0".into(), restorable: false },
        ])));
        // the size of the real window in the snapshots (1000x640)
        ui.window().set_size(slint::LogicalSize::new(1000.0, 640.0));
        ui.show().unwrap();
        for id in ["JournalPage::conflicts-box", "JournalPage::copies-box"] {
            let found: Vec<_> = ElementHandle::find_by_element_id(&ui, id).collect();
            assert_eq!(found.len(), 1, "{id} must exist when its model is non-empty");
            let (pos, size) = (found[0].absolute_position(), found[0].size());
            assert!(size.height > 40.0, "{id} has no height: {size:?}");
            assert!(pos.y + size.height <= 640.0, "{id} is pushed out of the window: {pos:?} {size:?}");
        }
    }

    #[test]
    fn esc_closes_the_folder_dialog() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1000.0, 640.0));
        let cancelled = Rc::new(std::cell::Cell::new(0));
        let c = cancelled.clone();
        ui.on_picker_cancel(move || c.set(c.get() + 1));
        ui.show().unwrap();
        ui.set_picker_open(true);
        slint::platform::update_timers_and_animations();
        let esc: slint::SharedString = slint::platform::Key::Escape.into();
        ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: esc.clone() });
        ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text: esc });
        assert_eq!(cancelled.get(), 1, "Esc must act as Cancel");
    }
}
