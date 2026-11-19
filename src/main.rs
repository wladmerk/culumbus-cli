//! culumbus: двусторонняя синхронизация папок Google Drive (демон + CLI). Описание: docs/CLI-SPEC.md.
use clap::{Parser, Subcommand};
use culumbus::{
    auth, cache, config, daemon, drive, events, pending, state, tray,
    sync::{self, CycleOpts, Report},
    tree,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const TOP_HELP: &str = "\
SERVER OVER TAILSCALE (no screen, e.g. a Raspberry Pi)
  culumbus ui --tailscale                           the link to open the interface from your laptop or phone
  culumbus login --manual                           sign in without a browser on the server (paste the address back)

QUICK START
  culumbus login --client-file client_secret.json   sign in (once; see `culumbus login --help`)
  culumbus tree --depth 2                           look at your Drive
  culumbus root set ~/GoogleDrive                   where synced folders will live
  culumbus add \"1.Project\"                          Drive 1.Project  <->  ~/GoogleDrive/1.Project
  culumbus add sync-test --to ~/GDriveTest          or choose the local folder yourself
  culumbus exclude \"1.Project/Archive\"             leave a subfolder out of a link
  culumbus ignore add \"*.log\"                       never sync files matching a pattern
  culumbus root-files on                            also sync files lying directly in the Drive root
  culumbus service install                          start the daemon at login (or run `culumbus daemon`)
  culumbus ui                                       open the web interface
  culumbus status                                   check on it (also: culumbus log, culumbus pause / resume)

HOW IT WORKS
  A link is one Drive folder plus one local folder, kept identical in both directions.
  The daemon watches the local folders (inotify) and polls Drive every `poll-interval` seconds.
  Google Docs, Sheets and Slides appear on disk as .docx/.xlsx/.pptx (setting `docs-format`);
  editing the file uploads it back into the same Google document.
  A subfolder can be left out of a link (`culumbus exclude`): it is then ignored on both sides.
  Lock files, temp files and your own patterns are never synced (`culumbus ignore`).
  A file that exists on both sides with the same content is accepted as is, without any transfer.
  Renames and moves are recognised and replayed on the other side; deletions only go to the
  trash (OS trash on disk, Drive trash in the cloud), nothing is destroyed.
  If the same file changed on both sides, the setting `conflict` decides who wins (cloud by
  default); the losing copy is first saved in ~/.local/share/culumbus/conflicts/.
  A pass that would delete more than 100 items, or more than 20% of a link (when more than 5),
  is stopped until you run `culumbus sync --allow-deletes`.

FILES
  ~/.config/culumbus/client.json   OAuth client (from Google Cloud Console)
  ~/.config/culumbus/token.json    saved sign-in (mode 0600)
  ~/.config/culumbus/state.db      links, settings and what was synced
  ~/.local/share/culumbus/conflicts/   copies of the losing side of conflicts
  $XDG_RUNTIME_DIR/culumbus.sock   how the CLI talks to the daemon

EXIT CODES
  0 ok   1 error   2 the pass finished with problems or the delete guard stopped a link

Details for a command: `culumbus help <command>`.";

#[derive(Parser)]
#[command(
    name = "culumbus",
    version,
    about = "Two-way sync of Google Drive folders (daemon + CLI)",
    long_about = "Two-way sync of Google Drive folders with local folders, as a background daemon \
                  and a command line client.",
    after_long_help = TOP_HELP
)]
struct Cli {
    /// Machine-readable output (JSON) for commands that print results
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon in the foreground (for `systemd --user`)
    #[command(
        long_about = "Run the sync loop in the foreground: poll Drive every `poll-interval` seconds, watch the \
                      local folders of all links (inotify) and run a pass after each change.\n\
                      Only one daemon can run at a time. Normally it is started by the systemd user service \
                      (`culumbus service install`). Logs go to stderr (under systemd: journalctl --user -u culumbus).",
        after_long_help = "Examples:\n  culumbus daemon            run in this terminal, stop with Ctrl+C\n  culumbus stop              stop it from another terminal"
    )]
    Daemon,
    /// Stop the running daemon
    #[command(
        long_about = "Ask the running daemon to exit. A pass that is already running finishes first.\n\
                      If the daemon runs as a systemd service it is not restarted by this (the exit is clean); \
                      use `systemctl --user stop culumbus` to also keep it stopped."
    )]
    Stop,
    /// Install or remove the systemd user service
    #[command(
        long_about = "install: write ~/.config/systemd/user/culumbus.service for THIS binary, enable it and (re)start it. \
                      Run it again after replacing the binary.\n\
                      uninstall: stop, disable and remove the service.\n\
                      The service runs while you are logged in; to keep it running without a session: \
                      loginctl enable-linger $USER.",
        after_long_help = "Examples:\n  culumbus service install\n  journalctl --user -u culumbus -f      follow the log\n  culumbus service uninstall"
    )]
    Service {
        #[command(subcommand)]
        action: ServiceCmd,
    },
    /// Sign in to Google (opens a browser)
    #[command(
        long_about = "Open the browser for the Google sign-in (OAuth, full Drive access) and save the refresh token \
                      in ~/.config/culumbus/token.json (mode 0600).\n\
                      You need an OAuth client of type \"Desktop app\" from Google Cloud Console (APIs & Services -> \
                      Credentials). Pass its JSON file once with --client-file; it is copied to \
                      ~/.config/culumbus/client.json. If Google returns no refresh token, remove the app in your Google \
                      account permissions and sign in again.",
        after_long_help = "Examples:\n  culumbus login --client-file ~/Downloads/client_secret_123.json\n  culumbus login                       later, with the client already saved\n  culumbus login --manual              on a server without a browser (see below)\n\nWith --manual nothing is opened and no port is listened on: the address of the Google page is printed, you open it in a browser on any computer, \
sign in and agree, and Google sends that browser to an address that does not load (http://127.0.0.1:1/?code=...). Copy that whole address from the browser bar and paste it into the terminal."
    )]
    Login {
        /// Desktop OAuth client file from Google Cloud Console (copied to the config dir)
        #[arg(long)]
        client_file: Option<PathBuf>,
        /// Only save --client-file, do not sign in now (used by the installer)
        #[arg(long, requires = "client_file")]
        no_login: bool,
        /// No browser here (server): print the sign-in address, open it on any computer, paste the final address back
        #[arg(long)]
        manual: bool,
    },
    /// Update culumbus from its git clone and restart the service
    #[command(
        name = "self-update",
        long_about = "Update from the clone this copy was installed from (the path is saved by install.sh in \
                      ~/.config/culumbus/source-dir): `git pull --ff-only`, rebuild, install and restart the service. \
                      Sign-in, links and settings are kept. With --check nothing is changed: it only says whether \
                      the clone is behind its remote.",
        after_long_help = "Examples:\n  culumbus self-update --check\n  culumbus self-update"
    )]
    SelfUpdate {
        /// Only check whether an update is available
        #[arg(long)]
        check: bool,
    },
    /// Forget the saved sign-in (links and files stay)
    #[command(long_about = "Remove ~/.config/culumbus/token.json. Links, settings and local files are kept; \
                            the daemon will report `needs_reauth` until you run `culumbus login` again.")]
    Logout,
    /// Show the signed-in account
    Whoami,
    /// Show the Drive folder tree; synced folders are marked with ●
    #[command(
        long_about = "Print the folder tree of your Drive (My Drive). Folders that belong to a link are marked with ●, \
                      the root of a link also shows its local folder.\n\
                      The first run reads the whole Drive (can take a minute or two); later runs only fetch changes.",
        after_long_help = "Examples:\n  culumbus tree                              top-level folders\n  culumbus tree --depth 3                    three levels\n  culumbus tree \"1.Project\" --files           one folder, with files"
    )]
    Tree {
        /// Start folder on Drive
        path: Option<String>,
        /// How many levels to show
        #[arg(long, default_value_t = 2)]
        depth: usize,
        /// Show files too
        #[arg(long)]
        files: bool,
    },
    /// Local root folder for `add` without --to
    #[command(
        long_about = "Set or show the local root folder. `culumbus add <drive path>` without --to keeps the folder under \
                      this root with the same path as on Drive. Any name works (no e-mail in the path).",
        after_long_help = "Examples:\n  culumbus root set ~/GoogleDrive\n  culumbus root show"
    )]
    Root {
        #[command(subcommand)]
        action: RootCmd,
    },
    /// Sync the files that lie directly in the Drive root (not in a folder)
    #[command(
        name = "root-files",
        long_about = "Files that lie directly in the root of My Drive (outside any folder) cannot be a link of their own. \
                      `culumbus root-files on` syncs all of them with the files that lie directly in your root folder \
                      (`culumbus root set`); subfolders of the root folder are not touched by this. `off` stops it: \
                      files stay where they are. `status` shows the state. Ignore rules and the conflict policy apply as usual.",
        after_long_help = "Examples:\n  culumbus root-files on\n  culumbus root-files status\n  culumbus root-files off"
    )]
    RootFiles {
        /// on | off | status
        #[arg(value_parser = ["on", "off", "status"])]
        action: String,
    },
    /// Start syncing a Drive folder (does the first sync)
    #[command(
        long_about = "Create a link between a Drive folder and a local folder and run the first sync.\n\
                      Without --to the local folder is <root>/<drive path> (see `culumbus root set`); with --to you choose it.\n\
                      Links must not overlap: neither the Drive folders nor the local folders may contain one another.\n\
                      First sync: an empty local folder is filled from Drive. A file that exists on both sides with the same \
                      content (md5) is accepted as is; one that differs is a conflict, settled by the setting `conflict` \
                      (the losing copy is saved first). To sync only part of a folder, add the subfolders as separate links \
                      or use `culumbus exclude`.\n\
                      --exclude leaves subfolders out already for the first sync (so big ones are never downloaded).",
        after_long_help = "Examples:\n  culumbus add \"1.Project\"                      into <root>/1.Project\n  culumbus add \"1.Project/Docs\" --to ~/Docs      into a folder you choose\n  culumbus add \"4.Archive\" --exclude Programm --exclude \"Изучение языков\"\n  culumbus tree                                 find the Drive path"
    )]
    Add {
        /// Folder path on Drive, e.g. "1.Project/Docs"
        drive_path: String,
        /// Local folder (default: <root>/<drive path>)
        #[arg(long)]
        to: Option<PathBuf>,
        /// Leave this subfolder out from the start (repeatable); path inside the link, e.g. "Docs/old"
        #[arg(long = "exclude", value_name = "SUBPATH")]
        exclude: Vec<String>,
    },
    /// Stop syncing a Drive folder (local files and Drive stay as they are)
    #[command(
        long_about = "Remove the link and what culumbus remembers about it. Files on disk and in Drive are not touched.\n\
                      If you add the same folders again later, files present on both sides are treated as a conflict.",
        after_long_help = "Example:\n  culumbus remove \"1.Project\""
    )]
    Remove { drive_path: String },
    /// Leave a subfolder (or file) of a link out of the sync
    #[command(
        long_about = "Exclude a subfolder or file of a link: it is ignored on both sides, nothing is downloaded, uploaded \
                      or deleted for it, and culumbus forgets that it was synced. Files already on disk and in Drive stay as \
                      they are (delete the local copy yourself if you do not need it).\n\
                      The path is the Drive path as shown by `culumbus tree`, inside a link. A local-only folder that is not \
                      on Drive yet can be excluded too, to keep it from being uploaded.\n\
                      Undo with `culumbus include`.",
        after_long_help = "Examples:\n  culumbus exclude \"4.Archive/2015\"\n  culumbus tree \"4.Archive\" --depth 2      excluded folders are marked ✗\n  culumbus list                             shows the exclusions of each link"
    )]
    Exclude { drive_path: String },
    /// Bring an excluded subfolder back into the sync
    #[command(
        long_about = "Remove an exclusion and sync that subfolder again right away. If the local copy still exists, files \
                      with the same content are accepted as is; files that differ are a conflict, settled by the setting \
                      `conflict`. Only the exact path given to `exclude` can be included.",
        after_long_help = "Example:\n  culumbus include \"4.Archive/2015\""
    )]
    Include { drive_path: String },
    /// Open the web interface in the browser (--tailscale: the link for other devices)
    #[command(
        long_about = "Print the address of the web interface (with the access token) and open it in the default browser. \
                      The interface is served by the daemon on 127.0.0.1 (settings ui-port and ui-listen); the token in \
                      ~/.config/culumbus/ui-token protects it. To reach it from other devices use `culumbus ui --tailscale`: it publishes the \
                      port through `tailscale serve` (your Tailscale network only), allows the machine name in ui-hosts and prints \
                      the https link with the token.",
        after_long_help = "Examples:\n  culumbus ui\n  culumbus ui --tailscale   the link for your phone or laptop on the same Tailscale network (for a server)\n  culumbus ui --print     only print the address\n  culumbus ui --start     start the daemon if it was stopped, then open (used by the application shortcut)"
    )]
    Ui {
        /// Do not open the browser, only print the address
        #[arg(long)]
        print: bool,
        /// Start the daemon first if it is not running (for launchers and shortcuts)
        #[arg(long)]
        start: bool,
        /// Print the link for other devices on your Tailscale network (sets up `tailscale serve` and `ui-hosts` if needed)
        #[arg(long)]
        tailscale: bool,
    },
    /// Run the system tray icon (normally started by its own service)
    #[command(
        long_about = "Show a status icon in the system tray (StatusNotifierItem: GNOME with the AppIndicator extension, KDE, \
                      waybar and other panels with a tray module). Blue check: all synced; arrows: syncing; grey pause: paused; \
                      red mark: a problem, a conflict or no sign-in. Click opens the web interface, the menu has sync now and \
                      pause. Normally started by the user service culumbus-tray, which `culumbus config set tray on` installs and \
                      starts; the process ends by itself when the setting is switched off. On a bar without systemd integration \
                      (e.g. Hyprland) start it from the compositor config: `exec-once = culumbus tray`.",
        after_long_help = "Examples:\n  culumbus config set tray on     show the icon (installs and starts the service)\n  culumbus config set tray off    hide it\n  culumbus tray                   run in this terminal (needs `culumbus config set tray on` first)"
    )]
    Tray,
    /// List conflicts waiting for your decision (setting `conflict=ask`)
    #[command(
        long_about = "With `culumbus config set conflict ask` a file changed on both sides is left alone until you decide. \
                      This lists such files with both versions' size and time. Decide with `culumbus resolve` or in the web \
                      interface (page Journal)."
    )]
    Conflicts,
    /// Decide a waiting conflict: keep the cloud version, this computer's, or both
    #[command(
        long_about = "Pick the winner for one file that waits for a decision (see `culumbus conflicts`). The losing version is \
                      saved first in ~/.local/share/culumbus/conflicts/, as always. `both` keeps this computer's file under a new \
                      name `... (conflict N)` and downloads the cloud version under the original name. The choice is applied \
                      at once if the daemon runs, otherwise at the next pass.",
        after_long_help = "Examples:\n  culumbus conflicts\n  culumbus resolve \"1.Project/report.docx\" --keep local"
    )]
    Resolve {
        /// The file, as Drive path (as shown by `culumbus conflicts`)
        drive_path: String,
        /// Which version to keep
        #[arg(long, value_enum)]
        keep: Keep,
    },
    /// Show what was synced recently (the activity log)
    #[command(
        long_about = "Show the most recent events: what was downloaded, uploaded, trashed, renamed, which conflicts were \
                      settled (and where the losing copy was saved), what was adopted without a transfer, and errors. \
                      Newest first. The log keeps the last 5000 events; many similar events of one pass are folded into one.",
        after_long_help = "Examples:\n  culumbus log --problems --clear   delete warnings and errors from the log\n  culumbus log\n  culumbus log --limit 100 --kind download\n  culumbus log --problems          warnings and errors only\n  culumbus log --link \"2.Thema\" --json"
    )]
    Log {
        /// How many events
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// Only this link (Drive path)
        #[arg(long)]
        link: Option<String>,
        /// Only this kind: download, upload, trash_cloud, trash_local, rename, conflict, conflict_copy, adopt, guard, error
        #[arg(long)]
        kind: Option<String>,
        /// Only warnings and errors
        #[arg(long)]
        problems: bool,
        /// Delete the matching events instead of showing them (files and synchronization are not affected)
        #[arg(long)]
        clear: bool,
    },
    /// Prepare a problem report for GitHub (secrets and file names are removed; nothing is sent by itself)
    #[command(
        long_about = "Build a report about a problem: version, system, state, settings and the latest warnings, errors and \
                      events. Tokens, keys, e-mail, host names and your home folder are removed, and file and folder names \
                      are hidden unless you pass --with-paths. By default the text is only printed, so you can read it. \
                      With --github it is shown and, after you confirm, sent as an issue to the project on GitHub using \
                      the `gh` tool (if `gh` is not signed in, the address of the prefilled issue page is printed instead).",
        after_long_help = "Examples:\n  culumbus report\n  culumbus report --note \"sync stops on a big folder\" --output report.md\n  culumbus report --github"
    )]
    Report {
        /// Short title of the problem (default: taken from the last error)
        #[arg(long)]
        title: Option<String>,
        /// What happened, in your words
        #[arg(long)]
        note: Option<String>,
        /// Keep file and folder names from the log in the report
        #[arg(long)]
        with_paths: bool,
        /// Write the report to this file instead of printing it
        #[arg(long)]
        output: Option<PathBuf>,
        /// Create the issue on GitHub (asks first; `--yes` skips the question)
        #[arg(long)]
        github: bool,
        /// Do not ask for confirmation
        #[arg(long)]
        yes: bool,
    },
    /// Pause synchronization (the daemon keeps running)
    #[command(
        long_about = "Stop all automatic synchronization: no passes, nothing is uploaded, downloaded or deleted. A pass that \
                      is running stops between two actions (what is done stays done). The pause survives a restart of \
                      the daemon. While paused, `culumbus sync` refuses (`--dry-run` still works). Undo with `culumbus resume`."
    )]
    Pause,
    /// Resume synchronization after a pause
    #[command(long_about = "Clear the pause and check everything right away.")]
    Resume,
    /// Ignore rules: files that must never be synced
    #[command(
        long_about = "Files matching an ignore rule are left out of the sync on both sides: not uploaded, not downloaded, \
                      never deleted. Rules use the gitignore syntax and apply to every link; paths are relative to the \
                      folder of the link.\n\
                      A built-in list (switch off with `culumbus config set ignore-defaults off`) already covers lock files \
                      and temporary files: .~lock.*# (LibreOffice), ~$* (MS Office), *.swp, *~, .#*, .goutputstream-*, \
                      *.tmp, *.part, *.crdownload, Thumbs.db, desktop.ini, .DS_Store, .Trash-*, .sync-exclude.lst.\n\
                      Adding a rule does not delete anything: files already synced stay in Drive and on disk, they just \
                      stop being synced. Removing the rule syncs them again from the next pass.\n\
                      Syntax: `*.log` any depth; `/build` only at the root of a link; `cache/` folders only; \
                      `**/node_modules`; `!keep.log` takes a file back (later rules win).",
        after_long_help = "Examples:\n  culumbus ignore add \"*.log\"\n  culumbus ignore add \"/build\"\n  culumbus ignore list\n  culumbus ignore check \"docs/.~lock.report.docx#\"   which rule (if any) matches\n  culumbus ignore remove \"*.log\""
    )]
    Ignore {
        #[command(subcommand)]
        action: IgnoreCmd,
    },
    /// List links
    #[command(long_about = "List all links: Drive folder, local folder, number of synced items, the time of the last pass and the excluded subfolders.")]
    List,
    /// Run a sync pass now (through the daemon if it is running)
    #[command(
        long_about = "Run a pass for all links (or one) right now. If the daemon is running the pass goes through it \
                      (passes are queued, never concurrent); otherwise it runs in this process.\n\
                      --dry-run only prints the plan and changes nothing.\n\
                      The delete guard stops a link that would delete more than 100 items, or more than 20% of it (when \
                      more than 5); check the plan, then use --allow-deletes. If the local folder of a link is missing \
                      (for example an unmounted disk) the link is skipped with an error instead of deleting everything.\n\
                      Exit code: 0 ok, 2 problems or the guard stopped a link, 1 error.",
        after_long_help = "Examples:\n  culumbus sync --dry-run            what would happen\n  culumbus sync                      do it now\n  culumbus sync \"1.Project\"           only this link\n  culumbus sync --allow-deletes      go on after the guard stopped a link"
    )]
    Sync {
        /// Only this link (Drive path)
        path: Option<String>,
        /// Only show the plan
        #[arg(long)]
        dry_run: bool,
        /// Continue although the mass-delete guard stopped a link
        #[arg(long)]
        allow_deletes: bool,
    },
    /// Daemon state, last pass and problems
    #[command(
        long_about = "Show whether you are signed in, whether the daemon runs (and how many folders it watches), the number \
                      of links, the main settings and the result of the last pass per link, including errors and \
                      skipped items. Works without the daemon, from the last saved result.\n\
                      Daemon states: idle, error (retrying with growing pauses), needs_reauth (run `culumbus login`)."
    )]
    Status,
    /// Settings: conflict, poll-interval, quiet-period, docs-format, root
    #[command(
        long_about = "Show or change settings. `config get` without a key lists all of them.",
        after_long_help = "\
SETTINGS
  conflict        cloud (default) | local | ask
                                            who wins when the same file changed on both sides; the losing
                                            copy is saved first. ask: the file is left alone until you
                                            decide (`culumbus conflicts`, `culumbus resolve`, or the web interface)
  poll-interval   5..3600, default 30       seconds between Drive polls (changes on disk are seen at once)
  quiet-period    0..600, default 30        seconds a Google Doc must be quiet in the cloud before we
                                            act on it (it may still be saving)
  docs-format     office (default) | opendocument
                                            Google Docs on disk as docx/xlsx/pptx or odt/ods/odp;
                                            can only be changed while there are no links
  root            a path                    local root for `culumbus add` without --to
  ignore-defaults on (default) | off        the built-in ignore list (lock and temp files);
                                            your own rules: `culumbus ignore`
  tray            off (default) | on        icon in the system tray (own service; `culumbus tray` runs it by hand)
  tray-style      auto (default) | light | dark | color
                                            icon colours: auto follows the desktop theme (white icon on a dark
                                            panel, black on a light one); light = for dark panels, dark = for light panels
  ui-port         8484 (default); 0 = off   port of the web interface (restart the daemon to apply)
  ui-listen       127.0.0.1 (default)       address of the web interface; keep it local
  ui-hosts        host names, comma separated
                                            extra names the interface answers to, e.g. the Tailscale name

Examples:
  culumbus config get
  culumbus config set conflict local
  culumbus config set poll-interval 12"
    )]
    Config {
        #[command(subcommand)]
        action: ConfigCmd,
    },
}

#[derive(Subcommand)]
#[derive(clap::ValueEnum, Clone, Copy)]
enum Keep {
    Cloud,
    Local,
    Both,
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Install, enable and (re)start the service
    Install,
    /// Stop, disable and remove the service
    Uninstall,
}

#[derive(Subcommand)]
enum RootCmd {
    /// Set the root (created if missing)
    Set { dir: PathBuf },
    /// Show the root
    Show,
}

#[derive(Subcommand)]
enum IgnoreCmd {
    /// Add a pattern (gitignore syntax)
    Add { pattern: String },
    /// Remove one of your patterns
    Remove { pattern: String },
    /// Show the built-in list and your patterns
    List,
    /// Tell whether a path inside a link would be ignored, and by which rule (end a folder with /)
    Check { path: String },
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Show one setting, or all
    Get { key: Option<String> },
    /// Change a setting
    Set { key: String, value: String },
}

fn main() -> ExitCode {
    // `culumbus status | head`: закрытый конвейер не должен давать панику (Rust по умолчанию игнорирует SIGPIPE)
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    culumbus::crash::install_hook();
    let cli = Cli::parse();
    culumbus::legacy::migrate(); // следы прежнего имени gdsync: перенести настройки, убрать старые службы
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

fn db() -> Result<Connection, String> {
    let dir = config::dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    state::open_db(&config::db_path()?.to_string_lossy())
}

/// Поднимает остановленный демон: службой systemd, если она установлена, иначе процессом `culumbus daemon`; ждёт до 15 секунд.
/// Ссылка для доступа через Tailscale: имя этого узла, `tailscale serve` на порт интерфейса, имя в `ui-hosts`.
/// Интерфейс остаётся на 127.0.0.1: наружу его выставляет только Tailscale, и только для вашей сети.
fn tailscale_link(conn: &rusqlite::Connection, port: &str) -> Result<String, String> {
    let ts = |args: &[&str]| std::process::Command::new("tailscale").args(args).stdin(std::process::Stdio::null()).output();
    let st = ts(&["status", "--json"]).map_err(|e| format!("tailscale is not installed or not in PATH ({e}): https://tailscale.com/download"))?;
    let v: Value = serde_json::from_slice(&st.stdout).map_err(|_| "tailscale is not running: start it with `sudo tailscale up`".to_string())?;
    if v["BackendState"].as_str() != Some("Running") {
        return Err(format!("tailscale is not connected (state: {}): run `sudo tailscale up`", v["BackendState"].as_str().unwrap_or("unknown")));
    }
    let name = v["Self"]["DNSName"].as_str().unwrap_or("").trim_end_matches('.').to_string();
    if name.is_empty() {
        return Err("tailscale gave no name for this machine: enable MagicDNS and HTTPS in the Tailscale admin console".into());
    }
    // публикация порта интерфейса в сети tailnet по https
    let status = ts(&["serve", "status"]).map(|o| String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr)).unwrap_or_default();
    if !status.contains(&format!("127.0.0.1:{port}")) && !status.contains(&format!("localhost:{port}")) {
        if !status.contains("No serve config") {
            return Err(format!("tailscale serve is already used for something else:\n{status}\nadd it by hand: tailscale serve --bg --https=8443 http://127.0.0.1:{port}"));
        }
        let r = ts(&["serve", "--bg", &format!("http://127.0.0.1:{port}")]).map_err(|e| e.to_string())?;
        if !r.status.success() {
            return Err(format!(
                "tailscale serve failed: {}\nIf it asks for permission: sudo tailscale set --operator=$USER; if HTTPS is off, enable it in the Tailscale admin console (DNS, HTTPS Certificates)",
                String::from_utf8_lossy(&r.stderr).trim()
            ));
        }
    }
    // имя должно быть в списке разрешённых, иначе демон ответит 421; список он читает при старте
    let hosts = config::get(conn, "ui-hosts")?;
    if !hosts.split(',').any(|h| h.trim() == name) {
        let new = if hosts.is_empty() { name.clone() } else { format!("{hosts},{name}") };
        config::set(conn, "ui-hosts", &new)?;
        let unit = std::env::var("HOME").map(|h| Path::new(&h).join(".config/systemd/user/culumbus.service").is_file()).unwrap_or(false);
        let restarted = unit
            && std::process::Command::new("systemctl").args(["--user", "restart", "culumbus.service"]).status().map_or(false, |s| s.success());
        if restarted {
            let t = std::time::Instant::now();
            while !daemon::is_running() && t.elapsed() < Duration::from_secs(15) {
                std::thread::sleep(Duration::from_millis(200));
            }
            eprintln!("note: the name {name} was added to ui-hosts and the daemon restarted");
        } else {
            eprintln!("note: the name {name} was added to ui-hosts: restart the daemon (culumbus stop, then culumbus daemon) so it takes effect");
        }
    }
    Ok(format!("https://{name}/?token={}", culumbus::web::ensure_token()?))
}

fn start_daemon(conn: &rusqlite::Connection) -> Result<(), String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let unit = |n: &str| Path::new(&home).join(".config/systemd/user").join(n).is_file();
    let quiet = |c: &mut std::process::Command| c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().ok();
    if unit("culumbus.service") {
        quiet(std::process::Command::new("systemctl").args(["--user", "start", "culumbus.service"]));
    } else {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        std::process::Command::new(exe)
            .arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("could not start the daemon: {e}"))?;
    }
    if unit("culumbus-tray.service") && config::get(conn, "tray").map_or(false, |v| v == "on") {
        quiet(std::process::Command::new("systemctl").args(["--user", "start", "culumbus-tray.service"]));
    }
    let t = std::time::Instant::now();
    while !daemon::is_running() {
        if t.elapsed() > Duration::from_secs(15) {
            return Err("the daemon did not start in 15 seconds: see `journalctl --user -u culumbus`".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn out(json: bool, human: impl FnOnce() -> String, v: impl FnOnce() -> Value) {
    if json {
        println!("{}", v());
    } else {
        println!("{}", human());
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(data).map_err(|e| e.to_string())
}

fn abs(p: &Path) -> Result<PathBuf, String> {
    Ok(if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().map_err(|e| e.to_string())?.join(p) })
}

fn ago(t: u64) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let d = now.saturating_sub(t);
    match d {
        0..=89 => format!("{d}s ago"),
        90..=5399 => format!("{} min ago", d / 60),
        _ => format!("{} h ago", d / 3600),
    }
}

fn about(access: &str) -> Result<(String, String), String> {
    let r = drive::get(access, "https://www.googleapis.com/drive/v3/about", &[("fields", "user(emailAddress,displayName)")])?;
    let j: Value = r.into_json().map_err(|e| e.to_string())?;
    let g = |k: &str| j["user"][k].as_str().unwrap_or("").to_string();
    Ok((g("emailAddress"), g("displayName")))
}

fn need_login(conn: &Connection) -> Result<(), String> {
    let n: i64 = conn.query_row("SELECT count(*) FROM accounts WHERE id=1", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if n == 0 {
        Err("not signed in: run `culumbus login`".into())
    } else {
        Ok(())
    }
}

/// Печать итогов прохода. Код возврата: 0 всё хорошо, 2 есть ошибки или сработала защита.
fn print_reports(reports: &[Report], json: bool, dry: bool) -> u8 {
    if json {
        println!("{}", json!({"ok": reports.iter().all(Report::ok), "reports": reports.iter().map(Report::to_json).collect::<Vec<_>>()}));
    } else if reports.is_empty() {
        println!("no links: add one with `culumbus add <drive path>`");
    } else {
        for r in reports {
            println!("{}", r.summary());
            for l in &r.lines {
                println!("  {l}");
            }
            for s in r.skipped.iter().take(10) {
                println!("  skipped: {s}");
            }
            for e in r.errors.iter().take(10) {
                println!("  error: {e}");
            }
            if let Some(d) = &r.conflict_dir {
                println!("  conflict copies: {d}");
            }
        }
        if dry {
            println!("(dry run: nothing was changed)");
        }
    }
    if reports.iter().all(Report::ok) {
        0
    } else {
        2
    }
}

/// Проход: через демона, если он работает (проходы идут по очереди), иначе в этом процессе.
fn do_sync(conn: &mut Connection, only: Option<String>, dry_run: bool, allow_deletes: bool, json: bool) -> Result<u8, String> {
    if !dry_run && config::is_paused(conn) {
        return Err("synchronization is paused: run `culumbus resume` (a dry run still works)".into());
    }
    let reports = if daemon::is_running() {
        let r = daemon::request(
            &json!({"cmd": "sync", "path": only, "dry_run": dry_run, "allow_deletes": allow_deletes}),
            Duration::from_secs(3600),
        )?;
        if r["ok"].as_bool() != Some(true) {
            return Err(r["error"].as_str().unwrap_or("sync failed").to_string());
        }
        r["reports"]
            .as_array()
            .map(|a| a.iter().map(report_from_json).collect())
            .unwrap_or_default()
    } else {
        let res = sync::cycle(conn, &CycleOpts { only, dry_run, allow_deletes }, &sync::Live::default());
        if !dry_run {
            sync::record_pass(conn, &res);
        }
        res?
    };
    Ok(print_reports(&reports, json, dry_run))
}

fn report_from_json(v: &Value) -> Report {
    let strs = |k: &str| -> Vec<String> {
        v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    Report {
        link: v["link"].as_str().unwrap_or("").into(),
        counts: v["counts"]
            .as_object()
            .map(|o| o.iter().map(|(k, n)| (k.clone(), n.as_u64().unwrap_or(0) as usize)).collect())
            .unwrap_or_default(),
        lines: strs("lines"),
        moves: v["moves"].as_u64().unwrap_or(0) as usize,
        applied: v["applied"].as_bool().unwrap_or(false),
        recorded: v["recorded"].as_u64().unwrap_or(0) as usize,
        deleted: v["deleted"].as_u64().unwrap_or(0) as usize,
        skipped: strs("skipped"),
        errors: strs("errors"),
        conflicts: v["conflicts"].as_u64().unwrap_or(0) as usize,
        pending: v["pending"].as_u64().unwrap_or(0) as usize,
        unsupported: v["unsupported"].as_u64().unwrap_or(0) as usize,
        hot: v["hot"].as_u64().unwrap_or(0) as usize,
        adopted: v["adopted"].as_u64().unwrap_or(0) as usize,
        ignored: v["ignored"].as_u64().unwrap_or(0) as usize,
        conflict_dir: v["conflict_dir"].as_str().map(String::from),
        guard: v["guard"].as_str().map(String::from),
        error: v["error"].as_str().map(String::from),
    }
}

fn set_pause(paused: bool, json: bool) -> Result<u8, String> {
    let conn = db()?;
    if daemon::is_running() {
        let r = daemon::request(&json!({"cmd": if paused { "pause" } else { "resume" }}), Duration::from_secs(30))?;
        if r["ok"].as_bool() != Some(true) {
            return Err(r["error"].as_str().unwrap_or("failed").to_string());
        }
    } else {
        config::set_paused(&conn, paused)?; // демон прочтёт флаг при запуске
    }
    out(
        json,
        || if paused { "paused: nothing syncs until `culumbus resume`".to_string() } else { "resumed".to_string() },
        || json!({"paused": paused}),
    );
    Ok(0)
}

/// Дата и время по местному часовому поясу.
fn fmt_local(ts: i64) -> String {
    // SAFETY: localtime_r пишет только в переданный tm; нулевой tm допустим как начальное значение.
    unsafe {
        let t: libc::time_t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

fn run(cli: Cli) -> Result<u8, String> {
    let json = cli.json;
    if matches!(cli.cmd, Cmd::Pause | Cmd::Resume) {
        return set_pause(matches!(cli.cmd, Cmd::Pause), json);
    }
    match cli.cmd {
        Cmd::Daemon => daemon::run().map(|_| 0),
        Cmd::Stop => {
            daemon::request(&json!({"cmd": "stop"}), Duration::from_secs(30))?;
            println!("daemon stopped");
            Ok(0)
        }
        Cmd::Conflicts => {
            let conn = db()?;
            let rows = pending::list(&conn)?;
            if json {
                println!("{}", json!({"conflicts": rows}));
            } else if rows.is_empty() {
                println!("no conflicts are waiting for a decision");
            } else {
                for r in &rows {
                    let t = |k: &str| r[k].as_i64().map_or("-".to_string(), fmt_local);
                    let sz = |k: &str| r[k].as_i64().map_or("-".to_string(), |n| format!("{n} B"));
                    println!(
                        "{}\n    this computer: {} {}   cloud: {} {}{}",
                        r["drive_path"].as_str().unwrap_or(""),
                        sz("local_size"),
                        t("local_mtime"),
                        sz("cloud_size"),
                        t("cloud_modified"),
                        r["choice"].as_str().map_or(String::new(), |c| format!("   decided: {c}, applied at the next pass"))
                    );
                }
            }
            Ok(0)
        }
        Cmd::Resolve { drive_path, keep } => {
            let conn = db()?;
            let (link_id, path) = pending::locate(&conn, &drive_path)?;
            let choice = match keep {
                Keep::Cloud => "cloud",
                Keep::Local => "local",
                Keep::Both => "both",
            };
            pending::set_choice(&conn, link_id, &path, choice)?;
            if daemon::is_running() {
                let _ = daemon::request(&json!({"cmd": "sync"}), Duration::from_secs(3600));
            }
            out(json, || format!("{drive_path}: keeping {choice}"), || json!({"drive_path": drive_path, "keep": choice}));
            Ok(0)
        }
        Cmd::Tray => tray::run().map(|_| 0),
        Cmd::Service { action } => service(action).map(|_| 0),
        Cmd::SelfUpdate { check } => self_update(check).map(|_| 0),
        Cmd::Login { client_file, no_login, manual } => {
            let conn = db()?;
            if let Some(f) = client_file {
                let text = std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
                auth::load_client(&text)?;
                write_private(&config::client_path()?, text.as_bytes())?;
                if no_login {
                    println!("OAuth client saved to {}", config::client_path()?.display());
                    return Ok(0);
                }
            }
            let cp = config::client_path()?;
            let text = std::fs::read_to_string(&cp).map_err(|_| {
                format!(
                    "no OAuth client at {}: create a Desktop app client in Google Cloud Console and run `culumbus login --client-file <file>`",
                    cp.display()
                )
            })?;
            let c = auth::load_client(&text)?;
            let t = if manual {
                let redirect = "http://127.0.0.1:1";
                let (url, verifier, state) = auth::begin(&c, redirect)?;
                println!("1. Open this address in a browser on any computer and sign in:\n\n{url}\n");
                println!("2. Google then sends the browser to an address that does not load (it starts with {redirect}/?code=). Copy the WHOLE address from the browser bar.");
                eprint!("3. Paste it here and press Enter: ");
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
                let (code, st) = culumbus::web::parse_redirect(&line)?;
                if st != state {
                    return Err("this address belongs to another sign-in attempt: run `culumbus login --manual` again and use the new address".into());
                }
                auth::finish(&c, &code, redirect, &verifier)?
            } else {
                auth::login(&c)?
            };
            let rt = t
                .refresh
                .ok_or("Google returned no refresh token: remove the app in your Google account permissions and retry")?;
            write_private(&config::token_path()?, json!({ "refresh_token": rt }).to_string().as_bytes())?;
            let (email, name) = about(&t.access)?;
            config::ensure_account(&conn, &email)?;
            if daemon::is_running() {
                let _ = daemon::request(&json!({"cmd": "reload"}), Duration::from_secs(3600));
            }
            out(json, || format!("signed in as {name} <{email}>"), || json!({"email": email, "name": name}));
            Ok(0)
        }
        Cmd::Logout => {
            let p = config::token_path()?;
            match std::fs::remove_file(&p) {
                Ok(()) => println!("signed out (token removed); links and files are untouched"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("not signed in"),
                Err(e) => return Err(format!("{}: {e}", p.display())),
            }
            Ok(0)
        }
        Cmd::Whoami => {
            let access = config::access_token()?;
            let (email, name) = about(&access)?;
            if let Ok(conn) = db() {
                let _ = config::ensure_account(&conn, &email); // интерфейс показывает почту из базы
            }
            out(json, || format!("{name} <{email}>"), || json!({"email": email, "name": name}));
            Ok(0)
        }
        Cmd::Tree { path, depth, files } => {
            let mut conn = db()?;
            need_login(&conn)?;
            tree_cmd(&mut conn, path, depth, files, json)?;
            Ok(0)
        }
        Cmd::RootFiles { action } => {
            let mut conn = db()?;
            if action == "status" {
                let l = config::root_files_link(&conn)?;
                out(
                    json,
                    || match &l {
                        Some(l) => format!("on: files of the Drive root <-> {}", l.local_dir),
                        None => "off".into(),
                    },
                    || json!({"enabled": l.is_some(), "local_dir": l.as_ref().map(|l| l.local_dir.clone())}),
                );
                return Ok(0);
            }
            need_login(&conn)?;
            config::set_root_files(&conn, action == "on")?;
            if action == "on" {
                if !json {
                    println!("files of the Drive root are now synced; syncing now...");
                }
                return do_sync(&mut conn, None, false, false, json);
            }
            out(json, || "stopped: the files stay where they are".into(), || json!({"enabled": false}));
            Ok(0)
        }
        Cmd::Root { action } => {
            let conn = db()?;
            match action {
                RootCmd::Set { dir } => {
                    let v = config::set(&conn, "root", &abs(&dir)?.to_string_lossy())?;
                    std::fs::create_dir_all(&v).map_err(|e| format!("{v}: {e}"))?;
                    out(json, || format!("root: {v}"), || json!({"root": v}));
                }
                RootCmd::Show => {
                    let v = config::get(&conn, "root")?;
                    out(json, || if v.is_empty() { "root is not set: `culumbus root set <dir>`".into() } else { format!("root: {v}") }, || json!({"root": v}));
                }
            }
            Ok(0)
        }
        Cmd::Add { drive_path, to, exclude } => {
            let mut conn = db()?;
            need_login(&conn)?;
            let dp = config::normalize_drive_path(&drive_path)?;
            let local = match to {
                Some(t) => abs(&t)?,
                None => {
                    let root = config::get(&conn, "root")?;
                    if root.is_empty() {
                        return Err("no local folder: pass --to <dir> or set a root with `culumbus root set <dir>`".into());
                    }
                    Path::new(&root).join(&dp)
                }
            };
            check_drive_path(&mut conn, &dp, true)?;
            // исключения проверяем до создания связи (опечатка не должна оставить половину сделанного)
            let mut rels: Vec<String> = vec![];
            for x in &exclude {
                let n = config::normalize_drive_path(x)?;
                let rel = n.strip_prefix(&format!("{dp}/")).unwrap_or(&n).to_string();
                check_drive_path(&mut conn, &format!("{dp}/{rel}"), false)?;
                if !rels.contains(&rel) {
                    rels.push(rel);
                }
            }
            std::fs::create_dir_all(&local).map_err(|e| format!("{}: {e}", local.display()))?;
            let (link, adopted) = config::add_link(&conn, &dp, &local.to_string_lossy())?;
            for rel in &rels {
                config::add_exclusion(&conn, &link, rel)?;
            }
            if !json {
                println!("link: {} <-> {}", link.drive_path, link.local_dir);
                if !rels.is_empty() {
                    println!("  excluding: {}", rels.join(", "));
                }
                if adopted > 0 {
                    println!("  kept {adopted} earlier synced entries as the starting point");
                }
                println!("first sync...");
            }
            do_sync(&mut conn, Some(dp), false, false, json)
        }
        Cmd::Remove { drive_path } => {
            let conn = db()?;
            match config::remove_link(&conn, &drive_path)? {
                Some(l) => out(json, || format!("removed link {} <-> {} (files untouched)", l.drive_path, l.local_dir), || json!({"removed": l.drive_path})),
                None => return Err(format!("no link for `{drive_path}`")),
            }
            Ok(0)
        }
        Cmd::Exclude { drive_path } => {
            let mut conn = db()?;
            let (link, rel) = config::locate(&conn, &drive_path)?;
            // путь должен существовать на Диске или в локальной папке связи: опечатка не должна тихо ничего не значить
            if !Path::new(&link.local_dir).join(&rel).exists() {
                need_login(&conn)?;
                check_drive_path(&mut conn, &if link.drive_path == "/" { rel.clone() } else { format!("{}/{rel}", link.drive_path) }, false)?;
            }
            config::add_exclusion(&conn, &link, &rel)?;
            let n = state::forget_under(&mut conn, link.id, &rel)?;
            let link = config::Link { drive_path: if link.drive_path == "/" { String::new() } else { link.drive_path.clone() }, ..link };
            out(
                json,
                || {
                    format!(
                        "excluded {}/{rel} (forgot {n} synced entries); files on disk and in Drive are untouched.\n\
                         The local copy stays where it is: delete it yourself if you do not need it. Undo: culumbus include \"{}/{rel}\"",
                        link.drive_path, link.drive_path
                    )
                },
                || json!({"link": link.drive_path, "excluded": rel, "forgotten": n}),
            );
            Ok(0)
        }
        Cmd::Include { drive_path } => {
            let mut conn = db()?;
            need_login(&conn)?;
            let (link, rel) = config::locate(&conn, &drive_path)?;
            if !config::remove_exclusion(&conn, &link, &rel)? {
                let ex = config::exclusions(&conn, link.id)?;
                return Err(match ex.iter().find(|e| config::is_excluded(&rel, std::slice::from_ref(e))) {
                    Some(e) => format!("`{}/{rel}` is inside the excluded `{}/{e}`: include that one instead", link.drive_path, link.drive_path),
                    None => format!("`{}/{rel}` is not excluded", link.drive_path),
                });
            }
            if !json {
                println!("included {}/{rel}; syncing it now...", if link.drive_path == "/" { "" } else { &link.drive_path });
            }
            do_sync(&mut conn, (link.drive_path != "/").then_some(link.drive_path), false, false, json)
        }
        Cmd::Pause | Cmd::Resume => unreachable!("handled below"),
        Cmd::Ui { print, start, tailscale } => {
            let conn = db()?;
            let port = config::get(&conn, "ui-port")?;
            if port == "0" {
                return Err("the web interface is off: culumbus config set ui-port 8484, then restart the daemon".into());
            }
            if tailscale {
                if start && !daemon::is_running() {
                    start_daemon(&conn)?;
                }
                let url = tailscale_link(&conn, &port)?;
                out(json, || url.clone(), || json!({"url": url}));
                return Ok(0);
            }
            let url = format!("http://127.0.0.1:{port}/?token={}", culumbus::web::ensure_token()?);
            if start && !daemon::is_running() {
                start_daemon(&conn)?;
            }
            if !daemon::is_running() {
                eprintln!("note: the daemon is not running, start it first (`culumbus daemon` or `culumbus service install`)");
            }
            out(json, || url.clone(), || json!({"url": url}));
            if !print && !json {
                let _ = std::process::Command::new("xdg-open").arg(&url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
            }
            Ok(0)
        }
        Cmd::Report { title, note, with_paths, output, github, yes } => {
            let conn = db()?;
            let st = daemon::request(&json!({"cmd": "status"}), std::time::Duration::from_secs(2)).ok();
            let r = culumbus::report::build(&conn, st.as_ref(), title.as_deref().unwrap_or(""), note.as_deref().unwrap_or(""), with_paths);
            if json {
                println!("{}", json!({"title": r.title, "body": r.body, "url": culumbus::report::new_issue_url(&r)}));
                return Ok(0);
            }
            if let Some(f) = &output {
                write_private(f, format!("# {}\n\n{}", r.title, r.body).as_bytes())?;
                eprintln!("report saved to {}", f.display());
            } else {
                println!("# {}\n\n{}", r.title, r.body);
            }
            if github {
                if !yes {
                    eprint!("\nSend this as an issue to github.com/{}? [y/N] ", culumbus::report::REPO);
                    let mut a = String::new();
                    std::io::stdin().read_line(&mut a).map_err(|e| e.to_string())?;
                    if !matches!(a.trim().to_lowercase().as_str(), "y" | "yes" | "д" | "да") {
                        eprintln!("not sent");
                        return Ok(0);
                    }
                }
                if culumbus::report::gh_ready() {
                    println!("{}", culumbus::report::submit_gh(&r)?);
                } else {
                    eprintln!("`gh` is not installed or not signed in (`gh auth login`); open this address and press \"Submit new issue\":");
                    println!("{}", culumbus::report::new_issue_url(&r));
                }
            }
            Ok(0)
        }
        Cmd::Log { limit, link, kind, problems, clear } => {
            let conn = db()?;
            let link = link.map(|l| config::normalize_drive_path(&l)).transpose()?;
            if clear {
                if link.is_some() {
                    return Err("--clear does not take --link".into());
                }
                let n = events::clear(&conn, kind.as_deref(), problems)?;
                out(json, || format!("cleared {n} event(s)"), || json!({"cleared": n}));
                return Ok(0);
            }
            let rows = events::list(&conn, &events::Filter { link, kind, problems, before_id: None, after_id: None, since_ts: None }, limit)?;
            if json {
                println!("{}", json!({"events": rows.iter().map(|(id, e)| e.to_json(*id)).collect::<Vec<_>>()}));
            } else if rows.is_empty() {
                println!("no events yet");
            } else {
                for (_, e) in &rows {
                    let mark = match e.level.as_str() {
                        "error" => "!!",
                        "warn" => " !",
                        _ => "  ",
                    };
                    let place = if e.path.is_empty() { e.link.clone() } else { format!("{}/{}", e.link, e.path) };
                    println!("{} {mark} {:<13} {place}{}", fmt_local(e.ts), e.kind, if e.detail.is_empty() { String::new() } else { format!("  ({})", e.detail) });
                }
            }
            Ok(0)
        }
        Cmd::Ignore { action } => {
            let conn = db()?;
            match action {
                IgnoreCmd::Add { pattern } => {
                    let p = config::add_ignore(&conn, &pattern)?;
                    out(
                        json,
                        || format!("ignoring `{p}` from now on; files already synced stay where they are (Drive and disk), they are just no longer synced"),
                        || json!({"added": p}),
                    );
                }
                IgnoreCmd::Remove { pattern } => {
                    if !config::remove_ignore(&conn, &pattern)? {
                        return Err(format!(
                            "no rule `{}` (see `culumbus ignore list`; the built-in list is switched off with `culumbus config set ignore-defaults off`)",
                            pattern.trim()
                        ));
                    }
                    out(json, || format!("removed `{}`; matching files are synced again from the next pass", pattern.trim()), || json!({"removed": pattern.trim()}));
                }
                IgnoreCmd::List => {
                    let defaults_on = config::get(&conn, "ignore-defaults")? == "on";
                    let mine = config::ignore_rules(&conn)?;
                    if json {
                        println!("{}", json!({"defaults_on": defaults_on, "defaults": culumbus::rules::DEFAULTS, "rules": mine}));
                    } else {
                        if defaults_on {
                            println!("built-in (ignore-defaults = on): {}", culumbus::rules::DEFAULTS.join("  "));
                        } else {
                            println!("built-in list is off (culumbus config set ignore-defaults on)");
                        }
                        if mine.is_empty() {
                            println!("your rules: none (culumbus ignore add <pattern>)");
                        } else {
                            println!("your rules:");
                            for r in &mine {
                                println!("  {r}");
                            }
                        }
                    }
                }
                IgnoreCmd::Check { path } => {
                    let rules = config::rules(&conn)?;
                    let is_dir = path.ends_with('/');
                    let rel = path.trim_end_matches('/');
                    let hit = rules.which(rel, is_dir);
                    out(
                        json,
                        || match &hit {
                            Some(p) => format!("ignored by `{p}`"),
                            None => "not ignored".to_string(),
                        },
                        || json!({"path": rel, "ignored": hit.is_some(), "rule": hit}),
                    );
                }
            }
            Ok(0)
        }
        Cmd::List => {
            let conn = db()?;
            let mut links = config::links(&conn)?;
            links.extend(config::pick_links(&conn)?);
            let last: Option<Value> = config::get_raw(&conn, "last_pass")?.and_then(|s| serde_json::from_str(&s).ok());
            let rows: Vec<Value> = links
                .iter()
                .map(|l| {
                    let n: i64 = conn.query_row("SELECT count(*) FROM nodes WHERE link_id=?1", [l.id], |r| r.get(0)).unwrap_or(0);
                    let rep = last.as_ref().and_then(|v| v["reports"].as_array()).and_then(|a| a.iter().find(|r| r["link"] == l.drive_path.as_str()));
                    let ex = config::exclusions(&conn, l.id).unwrap_or_default();
                    let picked = if l.pick { config::picks(&conn, l.id).unwrap_or_default() } else { vec![] };
                    json!({"drive_path": l.drive_path, "local_dir": l.local_dir, "synced_items": n, "excluded": ex,
                           "files_only": l.pick, "picked": picked, "last_pass": last.as_ref().map(|v| v["time"].clone()), "last_report": rep})
                })
                .collect();
            if json {
                println!("{}", json!({"links": rows}));
            } else if rows.is_empty() {
                println!("no links: add one with `culumbus add <drive path>`");
            } else {
                for r in &rows {
                    let when = r["last_pass"].as_u64().map(ago).unwrap_or_else(|| "never synced".into());
                    println!("{} <-> {}   ({} items, {when})", r["drive_path"].as_str().unwrap_or(""), r["local_dir"].as_str().unwrap_or(""), r["synced_items"]);
                    let pk: Vec<&str> = r["picked"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
                    if r["files_only"] == true {
                        println!("    only the selected files (no subfolders): {}", pk.join(", "));
                    }
                    let ex: Vec<&str> = r["excluded"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
                    if !ex.is_empty() {
                        println!("    excluding: {}", ex.join(", "));
                    }
                }
            }
            Ok(0)
        }
        Cmd::Sync { path, dry_run, allow_deletes } => {
            let mut conn = db()?;
            need_login(&conn)?;
            do_sync(&mut conn, path, dry_run, allow_deletes, json)
        }
        Cmd::Status => {
            let conn = db()?;
            status(&conn, json).map(|_| 0)
        }
        Cmd::Config { action } => {
            let conn = db()?;
            match action {
                ConfigCmd::Get { key: Some(k) } => {
                    let v = config::get(&conn, &k)?;
                    out(json, || v.clone(), || json!({k.clone(): v}));
                }
                ConfigCmd::Get { key: None } => {
                    let all: Vec<(&str, String, &str)> =
                        config::KEYS.iter().map(|(k, _, h)| (*k, config::get(&conn, k).unwrap_or_default(), *h)).collect();
                    if json {
                        println!("{}", Value::Object(all.iter().map(|(k, v, _)| (k.to_string(), json!(v))).collect()));
                    } else {
                        for (k, v, h) in &all {
                            println!("{k:14} = {v:<12} # {h}");
                        }
                    }
                }
                ConfigCmd::Set { key, value } => {
                    let v = config::set(&conn, &key, &value)?;
                    if key == "tray" {
                        tray::apply(v == "on");
                    }
                    out(json, || format!("{key} = {v}"), || json!({key.clone(): v}));
                }
            }
            Ok(0)
        }
    }
}

/// Путь есть на Диске (папка, а при `folder_only == false` и файл)? Подсказывает ближайшее имя, если нет.
fn check_drive_path(conn: &mut Connection, dp: &str, folder_only: bool) -> Result<(), String> {
    let access = config::access_token()?;
    let mode = config::get(conn, "docs-format")?;
    let root = tree::root_id(&access)?;
    let (items, _) = cache::refresh(conn, &access, 1, false)?;
    let tr = tree::build(&items, &root, &mode);
    if tr.list.iter().any(|(i, p)| p == dp && (!folder_only || i.is_folder())) {
        return Ok(());
    }
    let top = dp.split('/').next().unwrap_or("");
    let near: Vec<&str> = tr.list.iter().filter(|(i, p)| i.is_folder() && !p.contains('/') && p.to_lowercase().contains(&top.to_lowercase())).map(|(_, p)| p.as_str()).take(5).collect();
    Err(format!("no folder `{dp}` on Drive{}", if near.is_empty() { String::new() } else { format!(" (similar: {})", near.join(", ")) }))
}

fn tree_cmd(conn: &mut Connection, path: Option<String>, depth: usize, files: bool, json: bool) -> Result<(), String> {
    let access = config::access_token()?;
    let mode = config::get(conn, "docs-format")?;
    let root = tree::root_id(&access)?;
    let _ = config::put_raw(conn, "drive_root", &root); // интерфейс строит дерево по этому корню
    let (items, _) = cache::refresh(conn, &access, 1, false)?;
    let tr = tree::build(&items, &root, &mode);
    let base = match &path {
        Some(p) => config::normalize_drive_path(p)?,
        None => String::new(),
    };
    if !base.is_empty() && !tr.list.iter().any(|(i, p)| *p == base && i.is_folder()) {
        return Err(format!("no folder `{base}` on Drive"));
    }
    let links = config::links(conn)?;
    // исключённые подпапки как полные пути Диска
    let mut ex_abs: Vec<String> = vec![];
    for l in &links {
        for rel in config::exclusions(conn, l.id)? {
            ex_abs.push(format!("{}/{rel}", l.drive_path));
        }
    }
    let mut rows: Vec<(&String, bool)> = tr
        .list
        .iter()
        .filter(|(i, p)| {
            let rel = if base.is_empty() { Some(p.as_str()) } else { p.strip_prefix(&format!("{base}/")) };
            rel.map_or(false, |r| (files || i.is_folder()) && r.matches('/').count() < depth)
        })
        .map(|(i, p)| (p, i.is_folder()))
        .collect();
    rows.sort_by_key(|(p, _)| p.to_lowercase());
    let mark = |p: &str| links.iter().find(|l| config::overlaps(&l.drive_path, p) && (l.drive_path == p || p.starts_with(&format!("{}/", l.drive_path))));
    if json {
        let v: Vec<Value> = rows
            .iter()
            .map(|(p, f)| {
                let ex = config::is_excluded(p, &ex_abs);
                json!({"path": p, "folder": f, "synced": mark(p).is_some() && !ex, "excluded": ex})
            })
            .collect();
        println!("{}", json!({"items": v}));
        return Ok(());
    }
    for (p, folder) in rows {
        let rel = if base.is_empty() { p.as_str() } else { &p[base.len() + 1..] };
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let indent = "  ".repeat(rel.matches('/').count());
        let tag = if config::is_excluded(p, &ex_abs) {
            if ex_abs.iter().any(|e| *e == *p) { "  ✗ excluded".to_string() } else { "  ✗".to_string() }
        } else {
            match mark(p) {
                Some(l) if l.drive_path == *p => format!("  ● {}", l.local_dir),
                Some(_) => "  ●".to_string(),
                None => String::new(),
            }
        };
        println!("{indent}{name}{}{tag}", if folder { "/" } else { "" });
    }
    Ok(())
}

fn status(conn: &Connection, json: bool) -> Result<(), String> {
    let live = daemon::request(&json!({"cmd": "status"}), Duration::from_secs(5)).ok();
    let last: Option<Value> = config::get_raw(conn, "last_pass")?.and_then(|s| serde_json::from_str(&s).ok());
    let mut links = config::links(conn)?;
    links.extend(config::pick_links(conn)?);
    let signed_in = config::token_path().map(|p| p.exists()).unwrap_or(false);
    if json {
        println!(
            "{}",
            json!({"signed_in": signed_in, "daemon": live, "links": links.len(), "last_pass": last,
                   "conflict": config::get(conn, "conflict")?, "poll_interval": config::get(conn, "poll-interval")?})
        );
        return Ok(());
    }
    println!("account : {}", if signed_in { "signed in" } else { "not signed in (run `culumbus login`)" });
    let paused_flag = config::is_paused(conn);
    match &live {
        Some(d) => println!(
            "daemon  : running (pid {}, {}, up {} min, {} passes, watching {} folders)",
            d["pid"], d["state"].as_str().unwrap_or("?"), d["uptime_s"].as_u64().unwrap_or(0) / 60, d["passes"], d["watching"]
        ),
        None => println!("daemon  : not running (`culumbus daemon`, or `culumbus service install`)"),
    }
    if let Some(d) = &live {
        let p = &d["progress"];
        if p["active"] == true {
            let cur = p["current"].as_str().unwrap_or("");
            println!(
                "  now     : {} {} {}",
                p["phase"].as_str().unwrap_or(""),
                p["link"].as_str().unwrap_or(""),
                if p["total"].as_u64().unwrap_or(0) > 0 { format!("{}/{} {cur}", p["done"], p["total"]) } else { cur.to_string() }
            );
        } else if let Some(s) = d["next_poll_in_s"].as_u64() {
            println!("  next    : check of Drive in {s} s");
        }
    }
    if paused_flag {
        println!("  PAUSED  : nothing syncs until `culumbus resume`{}", if live.is_none() { " (applies when the daemon starts)" } else { "" });
    }
    if let Some(f) = live.as_ref().and_then(|d| d["watch_failed"].as_array()).filter(|a| !a.is_empty()) {
        println!("  no live watching (polling only): {}", f.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "));
    }
    println!("links   : {}", links.len());
    println!("settings: conflict={}, poll-interval={}s", config::get(conn, "conflict")?, config::get(conn, "poll-interval")?);
    match last {
        Some(v) => {
            println!("last pass: {}", v["time"].as_u64().map(ago).unwrap_or_default());
            if let Some(e) = v["error"].as_str() {
                println!("  error: {e}");
            }
            for r in v["reports"].as_array().into_iter().flatten() {
                println!("  {}", report_from_json(r).summary());
                for e in r["errors"].as_array().into_iter().flatten().take(3) {
                    println!("    error: {}", e.as_str().unwrap_or(""));
                }
            }
        }
        None => println!("last pass: never"),
    }
    Ok(())
}

fn self_update(check: bool) -> Result<(), String> {
    let marker = config::dir()?.join("source-dir");
    let dir = PathBuf::from(
        std::fs::read_to_string(&marker)
            .map_err(|_| format!("{} not found: this copy was not installed with install.sh from a clone", marker.display()))?
            .trim(),
    );
    if !dir.join("install.sh").is_file() {
        return Err(format!("{} has no install.sh any more; run install.sh from your clone again", dir.display()));
    }
    let git = |args: &[&str]| -> Result<String, String> {
        let o = std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().map_err(|e| format!("git: {e}"))?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
        } else {
            Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()))
        }
    };
    git(&["fetch", "--quiet"])?;
    let behind: u32 = git(&["rev-list", "--count", "HEAD..@{u}"])
        .map_err(|_| format!("{} has no upstream branch (no GitHub remote yet): set one with `git push -u origin master`", dir.display()))?
        .parse().map_err(|_| "cannot count new commits".to_string())?;
    if behind == 0 {
        println!("already up to date ({})", git(&["rev-parse", "--short", "HEAD"])?);
        return Ok(());
    }
    println!("{behind} new commit(s) available");
    if check {
        return Ok(());
    }
    git(&["pull", "--ff-only", "--quiet"])?;
    let st = std::process::Command::new(dir.join("install.sh")).arg("--update").status().map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("install.sh --update failed".into());
    }
    println!("updated to {}", git(&["rev-parse", "--short", "HEAD"])?);
    Ok(())
}

fn service(action: ServiceCmd) -> Result<(), String> {
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    let unit_dir = PathBuf::from(&home).join(".config/systemd/user");
    let unit = unit_dir.join("culumbus.service");
    let ctl = |args: &[&str]| -> Result<(), String> {
        let st = std::process::Command::new("systemctl").arg("--user").args(args).status().map_err(|e| format!("systemctl: {e}"))?;
        if st.success() {
            Ok(())
        } else {
            Err(format!("systemctl --user {} failed", args.join(" ")))
        }
    };
    match action {
        ServiceCmd::Install => {
            culumbus::desktop::write_daemon_unit()?;
            ctl(&["daemon-reload"])?;
            ctl(&["enable", "culumbus.service"])?;
            ctl(&["restart", "culumbus.service"])?; // уже работающая служба должна подхватить новый бинарник
            println!("installed and started: {} (logs: journalctl --user -u culumbus)", unit.display());
            if db().ok().map_or(false, |c| config::get(&c, "tray").map_or(false, |v| v == "on")) {
                tray::apply(true); // значок на новом бинарнике
            }
        }
        ServiceCmd::Uninstall => {
            tray::remove_unit();
            let _ = ctl(&["disable", "--now", "culumbus.service"]);
            let _ = std::fs::remove_file(&unit);
            ctl(&["daemon-reload"])?;
            println!("service removed");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn help_covers_everything() {
        let cmd = Cli::command();
        let top = cmd.clone().render_long_help().to_string();
        assert!(top.contains("QUICK START") && top.contains("EXIT CODES"));
        // у каждой команды есть описание, у каждой настройки есть строка в справке `config`
        for sc in cmd.get_subcommands().filter(|c| c.get_name() != "help") {
            assert!(sc.get_about().is_some(), "no description for `{}`", sc.get_name());
            assert!(top.contains(sc.get_name()), "`{}` missing from the top help", sc.get_name());
        }
        let cfg = cmd.find_subcommand("config").unwrap().clone().render_long_help().to_string();
        for (key, _, _) in config::KEYS {
            assert!(cfg.contains(key), "setting `{key}` is not described in `culumbus config --help`");
        }
    }
}
