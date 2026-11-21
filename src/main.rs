//! culumbus: двусторонняя синхронизация папок Google Drive (демон + CLI). Описание: docs/CLI-SPEC.md.
mod cli;
use cli::{account::*, args::*, commands::*, links::*, misc::*, util::*};
use clap::Parser;
use culumbus::{
    daemon, tray,
};
use std::process::ExitCode;


fn main() -> ExitCode {
    // `culumbus status | head`: закрытый конвейер не должен давать панику (Rust по умолчанию игнорирует SIGPIPE)
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    culumbus::crash::install_hook();
    let cli = Cli::parse();
    culumbus::legacy::migrate(); // следы прежнего имени gdsync: перенести настройки, убрать старые службы
    let _ = culumbus::config::dir().and_then(|d| culumbus::config::migrate_account_files_in(&d)); // вход прежней версии: копия в accounts/1/
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

fn run(cli: Cli) -> Result<u8, String> {
    let json = cli.json;
    if matches!(cli.cmd, Cmd::Pause | Cmd::Resume) {
        return set_pause(matches!(cli.cmd, Cmd::Pause), json);
    }
    match cli.cmd {
        Cmd::Daemon => daemon::run().map(|_| 0),
        Cmd::Stop => stop_cmd(json),
        Cmd::Conflicts => conflicts_cmd(json),
        Cmd::Resolve { drive_path, keep } => resolve_cmd(json, drive_path, keep),
        Cmd::Tray => tray::run().map(|_| 0),
        Cmd::Service { action } => service(action).map(|_| 0),
        Cmd::SelfUpdate { check } => self_update(check).map(|_| 0),
        Cmd::Login { client_file, no_login, manual, cloud, print_url, finish, access_token } => if cloud == "dropbox" { login_dropbox_cmd(json, print_url, finish, access_token) } else { login_cmd(json, client_file, no_login, manual) },
        Cmd::Logout { account } => logout_cmd(account),
        Cmd::Whoami => whoami_cmd(json),
        Cmd::Accounts => accounts_cmd(json),
        Cmd::Tree { path, depth, files, account } => tree_cmd_run(json, path, depth, files, account),
        Cmd::RootFiles { action, account } => root_files_cmd(json, action, account),
        Cmd::Root { action } => root_cmd(json, action),
        Cmd::Add { drive_path, to, exclude, account } => add_cmd(json, drive_path, to, exclude, account),
        Cmd::Remove { drive_path, account } => remove_cmd(json, drive_path, account),
        Cmd::Exclude { drive_path, account } => exclude_cmd(json, drive_path, account),
        Cmd::Include { drive_path, account } => include_cmd(json, drive_path, account),
        Cmd::Pause | Cmd::Resume => unreachable!("handled below"),
        Cmd::Ui { print, start, tailscale } => ui_cmd(json, print, start, tailscale),
        Cmd::Report { title, note, with_paths, output, github, yes } => report_cmd(json, title, note, with_paths, output, github, yes),
        Cmd::Log { limit, link, kind, problems, clear } => log_cmd(json, limit, link, kind, problems, clear),
        Cmd::Ignore { action } => ignore_cmd(json, action),
        Cmd::List => list_cmd(json),
        Cmd::Sync { path, dry_run, allow_deletes } => sync_cmd(json, path, dry_run, allow_deletes),
        Cmd::Status => {
            let conn = db()?;
            status(&conn, json).map(|_| 0)
        }
        Cmd::Config { action } => config_cmd(json, action),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use culumbus::config;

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
