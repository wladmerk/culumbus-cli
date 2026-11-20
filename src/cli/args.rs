//! Описание командной строки (clap): команды и их справка.
use clap::{Parser, Subcommand};
use std::path::PathBuf;

pub(crate) const TOP_HELP: &str = "\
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
pub(crate) struct Cli {
    /// Machine-readable output (JSON) for commands that print results
    #[arg(long, global = true)]
    pub(crate) json: bool,
    #[command(subcommand)]
    pub(crate) cmd: Cmd,
}

#[derive(Subcommand)]
pub(crate) enum Cmd {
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
    /// Sign in to a cloud: Google (default) or Dropbox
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
        /// Which cloud: google (default) or dropbox. Dropbox needs your app's key first: `culumbus config set dropbox-key <App key>`; the sign-in is always the "paste the address" kind (the redirect addresses http://127.0.0.1:1/ and http://127.0.0.1:8484/ must be registered in your Dropbox app)
        #[arg(long, value_parser = ["google", "dropbox"], default_value = "google")]
        cloud: String,
        /// Dropbox, two-step sign-in without a terminal prompt: print the sign-in address and remember the attempt (15 minutes)
        #[arg(long, requires = "cloud", conflicts_with = "finish")]
        print_url: bool,
        /// Dropbox, second step: the whole address the browser was sent to after signing in (http://127.0.0.1:1/?code=...)
        #[arg(long, value_name = "ADDRESS")]
        finish: Option<String>,
        /// Dropbox: use a short-lived access token generated in the app console (for trying things out; it expires in a few hours, then sign in the normal way)
        #[arg(long, value_name = "TOKEN")]
        access_token: Option<String>,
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
    Logout {
        /// Account (number, label, e-mail or cloud name); not needed when there is only one
        #[arg(long)]
        account: Option<String>,
    },
    /// Show the signed-in account
    Whoami,
    /// List the connected cloud accounts
    #[command(long_about = "Print the cloud accounts culumbus knows (number, cloud, label) and whether each is signed in. Use the number or the label with `--account` on the commands that work with one account.")]
    Accounts,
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
        /// Account (number, label, e-mail or cloud name); not needed when there is only one
        #[arg(long)]
        account: Option<String>,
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
        /// Account (number, label, e-mail or cloud name); not needed when there is only one
        #[arg(long)]
        account: Option<String>,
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
        /// Account (number, label, e-mail or cloud name); not needed when there is only one
        #[arg(long)]
        account: Option<String>,
    },
    /// Stop syncing a Drive folder (local files and Drive stay as they are)
    #[command(
        long_about = "Remove the link and what culumbus remembers about it. Files on disk and in Drive are not touched.\n\
                      If you add the same folders again later, files present on both sides are treated as a conflict.",
        after_long_help = "Example:\n  culumbus remove \"1.Project\""
    )]
    Remove {
        drive_path: String,
        /// Account (number, label, e-mail or cloud name); not needed when there is only one
        #[arg(long)]
        account: Option<String>,
    },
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
    Exclude {
        drive_path: String,
        /// Account (number, label, e-mail or cloud name); not needed when there is only one
        #[arg(long)]
        account: Option<String>,
    },
    /// Bring an excluded subfolder back into the sync
    #[command(
        long_about = "Remove an exclusion and sync that subfolder again right away. If the local copy still exists, files \
                      with the same content are accepted as is; files that differ are a conflict, settled by the setting \
                      `conflict`. Only the exact path given to `exclude` can be included.",
        after_long_help = "Example:\n  culumbus include \"4.Archive/2015\""
    )]
    Include {
        drive_path: String,
        /// Account (number, label, e-mail or cloud name); not needed when there is only one
        #[arg(long)]
        account: Option<String>,
    },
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
  dropbox-key     the App key of your Dropbox app (letters and digits); needed for `culumbus login --cloud dropbox`
  lang            auto (default) | ru | en | de
                                            language of the web interface and tray menu (auto follows the system)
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
pub(crate) enum Keep {
    Cloud,
    Local,
    Both,
}

#[derive(Subcommand)]
pub(crate) enum ServiceCmd {
    /// Install, enable and (re)start the service
    Install,
    /// Stop, disable and remove the service
    Uninstall,
}

#[derive(Subcommand)]
pub(crate) enum RootCmd {
    /// Set the root (created if missing)
    Set { dir: PathBuf },
    /// Show the root
    Show,
}

#[derive(Subcommand)]
pub(crate) enum IgnoreCmd {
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
pub(crate) enum ConfigCmd {
    /// Show one setting, or all
    Get { key: Option<String> },
    /// Change a setting
    Set { key: String, value: String },
}
