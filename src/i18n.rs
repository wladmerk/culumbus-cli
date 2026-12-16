//! Язык значка в трее: настройка `lang` (auto | ru | en | de). Веб-интерфейс переводится в браузере
//! (`web/js/i18n-*.js`), здесь только то, что рисует сама программа. Ключ перевода — русская строка.

use rusqlite::Connection;

const TABLE: &[(&str, &str, &str)] = &[
    ("Демон не запущен", "The daemon is not running", "Der Daemon läuft nicht"),
    ("Нужен вход в Google", "Google sign-in needed", "Google-Anmeldung nötig"),
    ("Синхронизация на паузе", "Sync is paused", "Synchronisierung pausiert"),
    ("Все аккаунты на паузе", "All accounts are paused", "Alle Konten pausiert"),
    ("Синхронизация…", "Syncing…", "Synchronisierung…"),
    ("Была авария: откройте интерфейс и отправьте отчёт", "There was a crash: open the interface and send a report", "Es gab einen Absturz: Oberfläche öffnen und Bericht senden"),
    ("Ошибка последнего прохода", "The last pass failed", "Der letzte Durchlauf ist fehlgeschlagen"),
    ("Есть проблемы или конфликты: откройте журнал", "There are problems or conflicts: open the activity log", "Es gibt Probleme oder Konflikte: Protokoll öffnen"),
    ("Всё синхронизировано", "Everything is in sync", "Alles synchronisiert"),
    ("Запуск…", "Starting…", "Start…"),
    ("Открыть culumbus", "Open culumbus", "culumbus öffnen"),
    ("Синхронизировать сейчас", "Sync now", "Jetzt synchronisieren"),
    ("Продолжить", "Resume", "Fortsetzen"),
    ("Пауза", "Pause", "Pause"),
    ("Выйти из culumbus", "Quit culumbus", "culumbus beenden"),
    ("Скрыть значок", "Hide the icon", "Symbol ausblenden"),
];

/// Язык по настройке; `auto` берёт язык сеанса (`LC_ALL`, `LC_MESSAGES`, `LANG`), по умолчанию английский.
pub fn resolve(setting: &str) -> &'static str {
    match setting {
        "ru" => "ru",
        "en" => "en",
        "de" => "de",
        _ => {
            for v in ["LC_ALL", "LC_MESSAGES", "LANG"] {
                if let Ok(s) = std::env::var(v) {
                    if s.is_empty() || s == "C" || s == "POSIX" {
                        continue;
                    }
                    return match s.get(..2) {
                        Some("ru") => "ru",
                        Some("de") => "de",
                        _ => "en",
                    };
                }
            }
            "en"
        }
    }
}

pub fn current(conn: &Connection) -> &'static str {
    resolve(&crate::config::get(conn, "lang").unwrap_or_else(|_| "auto".into()))
}

/// Переводит русскую строку; неизвестная возвращается как есть. Две строки с числами разбираются здесь же.
pub fn tr(lang: &str, ru: &str) -> String {
    if lang == "ru" {
        return ru.to_string();
    }
    // " (на паузе: N из M)" tail added by the tray for partly paused accounts
    if let Some((head, tail)) = ru.rsplit_once(" (на паузе: ") {
        if let Some((n, m)) = tail.strip_suffix(')').and_then(|t| t.split_once(" из ")) {
            let suffix = if lang == "de" { format!(" (pausiert: {n} von {m})") } else { format!(" (paused: {n} of {m})") };
            return tr(lang, head) + &suffix;
        }
    }
    let pick = |en: String, de: String| if lang == "de" { de } else { en };
    if let Some(rest) = ru.strip_prefix("Синхронизация: ") {
        if let Some((done, total)) = rest.split_once(" из ") {
            return pick(format!("Syncing: {done} of {total}"), format!("Synchronisierung: {done} von {total}"));
        }
    }
    if let Some(l) = ru.strip_prefix("Проблема с аккаунтом: ") {
        return pick(format!("Problem with the account: {l}"), format!("Problem mit dem Konto: {l}"));
    }
    if let Some(n) = ru.strip_prefix("Конфликтов ждёт вашего решения: ") {
        return pick(format!("Conflicts waiting for your decision: {n}"), format!("Konflikte warten auf Ihre Entscheidung: {n}"));
    }
    match TABLE.iter().find(|r| r.0 == ru) {
        Some(r) => pick(r.1.to_string(), r.2.to_string()),
        None => ru.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_the_tray_texts() {
        assert_eq!(tr("ru", "Пауза"), "Пауза");
        assert_eq!(tr("en", "Синхронизация: 3 из 10"), "Syncing: 3 of 10");
        assert_eq!(tr("de", "Синхронизация: 3 из 10"), "Synchronisierung: 3 von 10");
        assert_eq!(tr("en", "Конфликтов ждёт вашего решения: 2"), "Conflicts waiting for your decision: 2");
        assert_eq!(tr("de", "Всё синхронизировано"), "Alles synchronisiert");
        assert_eq!(tr("en", "Проблема с аккаунтом: Dropbox"), "Problem with the account: Dropbox");
        assert_eq!(tr("en", "Всё синхронизировано (на паузе: 1 из 2)"), "Everything is in sync (paused: 1 of 2)");
        assert_eq!(tr("en", "Все аккаунты на паузе"), "All accounts are paused");
        assert_eq!(tr("en", "что-то новое"), "что-то новое", "unknown text is left as it is");
    }

    #[test]
    fn language_setting_wins_over_the_environment() {
        assert_eq!(resolve("de"), "de");
        assert_eq!(resolve("ru"), "ru");
    }
}
