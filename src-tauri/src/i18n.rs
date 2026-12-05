use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Uk,
    Ru,
}

pub fn pick(locale: Option<&str>) -> Lang {
    let l = locale.unwrap_or("").to_ascii_lowercase();
    if l.starts_with("uk") {
        Lang::Uk
    } else if l.starts_with("ru") {
        Lang::Ru
    } else {
        Lang::En
    }
}

pub fn current() -> Lang {
    static LANG: OnceLock<Lang> = OnceLock::new();
    *LANG.get_or_init(|| pick(sys_locale::get_locale().as_deref()))
}

pub(crate) fn masked_account(lang: Lang, id: Option<&str>) -> String {
    let name = match lang {
        Lang::En => "Account",
        Lang::Uk => "Акаунт",
        Lang::Ru => "Аккаунт",
    };
    match id.and_then(|id| uuid::Uuid::parse_str(id).ok()) {
        Some(id) => format!("{name} {}", &id.simple().to_string()[..8]),
        None => name.into(),
    }
}

pub fn tr(lang: Lang, key: &str) -> &'static str {
    match (lang, key) {
        (Lang::Uk, "unknown") => "невідомо",
        (Lang::Ru, "unknown") => "неизвестно",
        (_, "unknown") => "unknown",
        (Lang::Uk, "open") => "Відкрити Brimoria",
        (Lang::Uk, "refresh") => "Оновити",
        (Lang::Uk, "quit") => "Вийти",
        (Lang::Uk, "no_active") => "Brimoria - Codex: немає активного акаунта",
        (Lang::Ru, "open") => "Открыть Brimoria",
        (Lang::Ru, "refresh") => "Обновить",
        (Lang::Ru, "quit") => "Выйти",
        (Lang::Ru, "no_active") => "Brimoria - Codex: нет активного аккаунта",
        (_, "open") => "Open Brimoria",
        (_, "refresh") => "Refresh",
        (_, "quit") => "Quit",
        (_, "no_active") => "Brimoria - Codex: no active account",
        _ => "",
    }
}

pub fn error_text(lang: Lang, raw: &str) -> String {
    match (lang, raw) {
        (Lang::Uk, "needs login") => "потрібен вхід",
        (Lang::Ru, "needs login") => "нужен вход",
        (_, "needs login") => "needs login",
        (Lang::Uk, "codex not found") => "CLI не знайдено",
        (Lang::Ru, "codex not found") => "CLI не найден",
        (_, "codex not found") => "CLI not found",
        (Lang::Uk, "codex app-server did not answer in time") => "Codex не відповів вчасно",
        (Lang::Ru, "codex app-server did not answer in time") => "Codex не ответил вовремя",
        (_, "codex app-server did not answer in time") => "Codex did not answer in time",
        (Lang::Uk, "codex app-server closed") => "Codex несподівано закрився",
        (Lang::Ru, "codex app-server closed") => "Codex неожиданно закрылся",
        (_, "codex app-server closed") => "Codex closed unexpectedly",
        _ => raw,
    }
    .to_string()
}

fn plural(
    lang: Lang,
    number: i64,
    english: [&str; 2],
    ukrainian: [&str; 3],
    russian: [&str; 3],
) -> String {
    let index = match (number % 10, number % 100) {
        (_, 11..=14) => 2,
        (1, _) => 0,
        (2..=4, _) => 1,
        _ => 2,
    };
    let unit = match lang {
        Lang::En => english[usize::from(number != 1)],
        Lang::Uk => ukrainian[index],
        Lang::Ru => russian[index],
    };
    format!("{number} {unit}")
}

fn deadline(lang: Lang, seconds: i64) -> Option<String> {
    let date = chrono::DateTime::from_timestamp(seconds, 0)?.with_timezone(&chrono::Local);
    let format = match lang {
        Lang::En => "%Y-%m-%d %H:%M",
        Lang::Uk | Lang::Ru => "%d.%m.%Y %H:%M",
    };
    Some(date.format(format).to_string())
}

fn window_name(lang: Lang, window: &str) -> String {
    let (kind, model) = window
        .split_once(':')
        .map_or((window, None), |(kind, model)| (kind, Some(model)));
    let name = match (lang, kind) {
        (Lang::En, "5h") => "5-hour limit",
        (Lang::Uk, "5h") => "5-годинний ліміт",
        (Lang::Ru, "5h") => "5-часовой лимит",
        (Lang::En, "weekly") => "weekly limit",
        (Lang::Uk, "weekly") => "тижневий ліміт",
        (Lang::Ru, "weekly") => "недельный лимит",
        (Lang::En, _) => "usage limit",
        (Lang::Uk, _) => "ліміт використання",
        (Lang::Ru, _) => "лимит использования",
    };
    model.map_or_else(|| name.to_owned(), |model| format!("{name} ({model})"))
}

pub(crate) fn notification(
    lang: Lang,
    event: &crate::automation::notifications::Event,
    now: i64,
) -> (String, String) {
    use crate::{automation::notifications::Kind, domain::Service};

    let service = match event.context.service {
        Service::Claude => "Claude Code",
        Service::Codex => "Codex",
    };
    let account = format!("{service} · {}", event.context.label);
    let (titles, details) = match &event.kind {
        Kind::Approaching { window, used, .. } => {
            let name = window_name(lang, window);
            let details = match lang {
                Lang::En => format!("{name} is {used:.0}% used."),
                Lang::Uk => format!("Використано {used:.0}% ({name})."),
                Lang::Ru => format!("Использовано {used:.0}% ({name})."),
            };
            (
                [
                    "Approaching the limit",
                    "Ліміт майже вичерпано",
                    "Лимит почти исчерпан",
                ],
                details,
            )
        }
        Kind::AutoSwitch => (
            [
                "Account switched automatically",
                "Акаунт змінено автоматично",
                "Аккаунт сменён автоматически",
            ],
            match (event.context.service, lang) {
                (Service::Codex, Lang::En) => "Running Codex sessions and subagents still use the previous account. Restart them to use the new account.",
                (Service::Codex, Lang::Uk) => "Запущені сеанси Codex і субагенти досі використовують попередній акаунт. Перезапустіть їх, щоб працювати з новим акаунтом.",
                (Service::Codex, Lang::Ru) => "Запущенные сеансы Codex и субагенты продолжают работать в прежнем аккаунте. Перезапустите их, чтобы использовать новый аккаунт.",
                (Service::Claude, _) => "",
            }.to_owned(),
        ),
        Kind::Usable => (
            [
                "Account available again",
                "Акаунт знову доступний",
                "Аккаунт снова доступен",
            ],
            String::new(),
        ),
        Kind::NoTarget { name, free_at } => {
            let details = match (name, free_at.and_then(|at| deadline(lang, at))) {
                (Some(name), Some(date)) => match lang {
                    Lang::En => format!("{name} frees up at {date}."),
                    Lang::Uk => format!("{name} звільниться о {date}."),
                    Lang::Ru => format!("{name} освободится в {date}."),
                },
                _ => String::new(),
            };
            (
                [
                    "All accounts are at their limit",
                    "Усі акаунти досягли ліміту",
                    "Все аккаунты достигли лимита",
                ],
                details,
            )
        }
        Kind::SignIn => (
            ["Sign in again", "Увійдіть знову", "Войдите снова"],
            String::new(),
        ),
        Kind::Credit { expiry, .. } => {
            let span = expiry.saturating_sub(now).max(1);
            let duration = if span <= 86400 {
                plural(
                    lang,
                    span.saturating_add(3599) / 3600,
                    ["hour", "hours"],
                    ["година", "години", "годин"],
                    ["час", "часа", "часов"],
                )
            } else {
                plural(
                    lang,
                    span.saturating_add(86399) / 86400,
                    ["day", "days"],
                    ["день", "дні", "днів"],
                    ["день", "дня", "дней"],
                )
            };
            let details = match lang {
                Lang::En => format!("Time left to use this reset credit · {duration}"),
                Lang::Uk => {
                    format!("Час до завершення дії кредиту на скидання ліміту · {duration}")
                }
                Lang::Ru => {
                    format!("Время до окончания действия кредита на сброс лимита · {duration}")
                }
            };
            (
                [
                    "Reset credit expiring",
                    "Спливає термін дії кредиту",
                    "Истекает срок действия кредита",
                ],
                deadline(lang, *expiry)
                    .map_or_else(|| details.clone(), |date| format!("{details} ({date})")),
            )
        }
        Kind::Weekly { reset, unused } => {
            let details = match lang {
                Lang::En => format!("{unused:.0}% of the weekly quota remains unused."),
                Lang::Uk => format!("Залишилося {unused:.0}% невикористаної тижневої квоти."),
                Lang::Ru => format!("Осталось {unused:.0}% неиспользованной недельной квоты."),
            };
            (
                [
                    "Weekly quota resets soon",
                    "Тижнева квота скоро оновиться",
                    "Недельная квота скоро обновится",
                ],
                deadline(lang, *reset)
                    .map_or_else(|| details.clone(), |date| format!("{details} {date}")),
            )
        }
    };
    let title = titles[match lang {
        Lang::En => 0,
        Lang::Uk => 1,
        Lang::Ru => 2,
    }]
    .to_owned();
    let body = if details.is_empty() {
        account
    } else {
        format!("{account}\n{details}")
    };
    (title, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_follows_the_locale_prefix() {
        assert_eq!(pick(Some("uk-UA")), Lang::Uk);
        assert_eq!(pick(Some("ru_RU")), Lang::Ru);
        assert_eq!(pick(Some("en-US")), Lang::En);
        assert_eq!(pick(Some("de-DE")), Lang::En);
        assert_eq!(pick(None), Lang::En);
    }

    #[test]
    fn menu_strings_per_language() {
        assert_eq!(tr(Lang::En, "quit"), "Quit");
        assert_eq!(tr(Lang::Uk, "quit"), "Вийти");
        assert_eq!(tr(Lang::Ru, "quit"), "Выйти");
    }

    #[test]
    fn unknown_errors_pass_through() {
        assert_eq!(error_text(Lang::Uk, "needs login"), "потрібен вхід");
        assert_eq!(error_text(Lang::Uk, "boom"), "boom");
        assert_eq!(
            error_text(Lang::Ru, "codex app-server closed"),
            "Codex неожиданно закрылся"
        );
    }
}
