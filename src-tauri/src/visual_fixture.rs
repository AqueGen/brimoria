use crate::domain::Service;
use crate::journal::{
    Cursor, Health, Journal, Kind, Page, Reason, Record, SwitchTrigger, Window,
    analytics::{History, Range},
};
use std::path::PathBuf;
use tauri::{LogicalSize, Manager, WebviewWindowBuilder};
use uuid::Uuid;

struct HistoryTime(i64);

fn seed_history(journal: &Journal, now: i64, service: Service, id: Uuid, alternate: Uuid) {
    use crate::automation::observation::QuotaState;

    let sample = |at, used, reset, kind| {
        journal.record(Record::new(at, Some(service), Some(id), Kind::Quota {
            window: Window::from_kind(kind),
            used: Some(used),
            reset: Some(reset),
            state: QuotaState::Usable,
        }));
    };
    let boundary = now - 2 * 3600;
    for step in 0..120 {
        sample(boundary - (120 - step) * 60, 8.0 + step as f64 * 0.72, boundary, "5h");
    }
    for step in 0..120 {
        let at = boundary + step * 60;
        sample(at, 4.0 + step as f64 * 0.49, now + 8040, "5h");
        sample(at, 22.0 + step as f64 * 0.16, now + 3 * 86400, "weekly");
        if service == Service::Claude {
            sample(at, 24.0 + step as f64 * 0.12, now + 3 * 86400, "weekly:Fable");
        }
    }
    let mut outgoing = Record::new(boundary - 60, Some(service), Some(id), Kind::Switch {
        reason: Reason::Automatic,
        trigger: Some(SwitchTrigger { window: "5h".into(), used: 91.4, threshold: 90.0 }),
    });
    outgoing.target = Some(alternate);
    journal.record(outgoing);
    let mut incoming = Record::new(boundary, Some(service), Some(alternate), Kind::Switch { reason: Reason::PrimaryReturn, trigger: None });
    incoming.target = Some(id);
    journal.record(incoming);
}

#[tauri::command]
async fn get_account_history(
    journal: tauri::State<'_, Journal>,
    clock: tauri::State<'_, HistoryTime>,
    service: Service,
    id: Uuid,
    range: Range,
    window: Option<Window>,
) -> Result<History, Health> {
    journal.history_at(service, id, range, window, &Default::default(), false, clock.0)
}

#[tauri::command]
async fn get_accounts_history(
    journal: tauri::State<'_, Journal>,
    clock: tauri::State<'_, HistoryTime>,
    service: Service,
    ids: Vec<Uuid>,
    range: Range,
    window: Option<Window>,
) -> Result<Vec<(Uuid, Result<History, Health>)>, Health> {
    Ok(ids.into_iter()
        .map(|id| (id, journal.history_at(service, id, range, window, &Default::default(), false, clock.0)))
        .collect())
}

#[tauri::command]
async fn get_switch_journal(
    journal: tauri::State<'_, Journal>,
    cursor: Option<Cursor>,
    until: Option<i64>,
    automatic_only: Option<bool>,
) -> Result<(i64, Page), Health> {
    journal.switches(cursor, until, automatic_only.unwrap_or(false))
}

#[tauri::command]
async fn get_token_usage(
    clock: tauri::State<'_, HistoryTime>,
    service: Service,
    range: String,
    accounts: Option<Vec<String>>,
    project: Option<String>,
) -> Result<serde_json::Value, Health> {
    let ids = match service {
        Service::Codex => ["bb92fd32-8e94-4955-90ee-c2ec1b72394b", "175f55d4-17ec-43b1-ac70-ad55b76c50cb"],
        _ => ["8c960858-ea16-4f84-abf9-a44ba472a989", "10000000-0000-4000-8000-000000000001"],
    };
    let (count, step) = match range.as_str() {
        "day" => (24, 3600),
        "month" => (30, 86400),
        _ => (7, 86400),
    };
    let end = clock.0 / step * step;
    let kinds = |n: i64| {
        let (input, cache_write, output) = (20_000 * n, 90_000 * n, 30_000 * n);
        serde_json::json!({
            "total": input + cache_write + output, "input": input, "cacheWrite": cache_write,
            "cacheRead": 4_000_000 * n, "output": output, "reasoning": 0
        })
    };
    let keep = |key: &str| accounts.as_ref().is_none_or(|list| list.iter().any(|k| k == key));
    let buckets: Vec<_> = (0..count)
        .map(|i| {
            let per: serde_json::Map<_, _> = ids
                .iter()
                .enumerate()
                .filter(|(_, id)| keep(id))
                .map(|(n, id)| (id.to_string(), kinds(1 + (i * 3 + n as i64 * 5) % 7)))
                .collect();
            serde_json::json!({ "start": end - (count - 1 - i) * step, "perAccount": per })
        })
        .collect();
    let totals: serde_json::Map<_, _> = ids
        .iter()
        .filter(|id| keep(id))
        .map(|id| {
            let sum = |key: &str| -> i64 {
                buckets.iter().filter_map(|b| b["perAccount"][*id][key].as_i64()).sum()
            };
            let all = ["total", "input", "cacheWrite", "cacheRead", "output", "reasoning"];
            (id.to_string(), serde_json::Value::Object(all.iter().map(|k| (k.to_string(), sum(k).into())).collect()))
        })
        .collect();
    let projects: Vec<_> = [("E:\\work\\brimoria", "brimoria", 9_000_000), ("E:\\work\\site", "site", 4_500_000)]
        .into_iter()
        .filter(|(path, ..)| project.as_deref().is_none_or(|p| p == *path))
        .map(|(path, label, total)| serde_json::json!({ "path": path, "label": label, "total": total }))
        .collect();
    Ok(serde_json::json!({
        "buckets": buckets, "projects": projects, "otherTotal": 400_000, "totals": totals,
        "progress": { "done": 12, "total": 12, "bytes": 0, "running": false, "indexed": true },
        "folderFound": true, "folder": "~/.claude/projects"
    }))
}

#[tauri::command]
fn visual_fixture_shortcut(
    app: tauri::AppHandle,
    binding: String,
) -> Result<(), crate::general_settings::Status> {
    app.try_state::<crate::shortcut::Shortcut>()
        .ok_or(crate::general_settings::Status::ShortcutUnavailable)?
        .change(&binding, || Ok(()))
}

#[tauri::command]
fn visual_fixture_popup_state(app: tauri::AppHandle) -> Option<(bool, bool, i32, i32)> {
    let popup = app.get_webview_window("popup")?;
    let position = popup.outer_position().ok()?;
    Some((
        popup.is_visible().ok()?,
        popup.is_focused().ok()?,
        position.x,
        position.y,
    ))
}

#[tauri::command]
fn visual_fixture_window(app: tauri::AppHandle, width: u32) -> Result<(), &'static str> {
    let main = app
        .get_webview_window("main")
        .ok_or("missing fixture window")?;
    let popup = app
        .get_webview_window("popup")
        .ok_or("missing fixture popup")?;
    match width {
        0 => {
            crate::tray::show_popup(&app);
            Ok(())
        }
        560 | 760 | 1400 => {
            let _ = popup.hide();
            main.set_size(LogicalSize::new(
                width,
                match width {
                    560 => 420,
                    760 => 560,
                    _ => 900,
                },
            ))
        }
        _ => return Err("invalid fixture width"),
    }
    .map_err(|_| "could not resize fixture window")
}

pub fn run() {
    let context = tauri::generate_context!();
    if context.config().identifier != "io.github.aquegen.brimoria.visual-fixture"
        || context
            .config()
            .app
            .windows
            .iter()
            .any(|window| window.create)
    {
        panic!("Run with tauri.visual-fixture.conf.json");
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_positioner::init())
        .invoke_handler(tauri::generate_handler![
            visual_fixture_window,
            get_account_history,
            get_accounts_history,
            get_switch_journal,
            get_token_usage,
            visual_fixture_shortcut,
            visual_fixture_popup_state
        ])
        .setup(|app| {
            let root = std::env::var_os("BRIMORIA_VISUAL_FIXTURE_DIR")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute() && path.is_dir())
                .ok_or(
                    "Set BRIMORIA_VISUAL_FIXTURE_DIR to a dedicated absolute temporary directory",
                )?;
            crate::claude::paths::reject_links(&root)?;
            let path = root.join("history.sqlite3");
            let history = Journal::open(path);
            let now = crate::poller::unix_now();
            for (service, id, alternate) in [
                (Service::Codex, "bb92fd32-8e94-4955-90ee-c2ec1b72394b", "175f55d4-17ec-43b1-ac70-ad55b76c50cb"),
                (Service::Claude, "8c960858-ea16-4f84-abf9-a44ba472a989", "10000000-0000-4000-8000-000000000001"),
            ] {
                seed_history(&history, now, service, Uuid::parse_str(id)?, Uuid::parse_str(alternate)?);
            }
            history.close();
            app.manage(history);
            app.manage(HistoryTime(now));
            let dev_url = app
                .config()
                .build
                .dev_url
                .as_ref()
                .ok_or("missing dev URL")?;
            if !matches!(dev_url.host_str(), Some("localhost" | "127.0.0.1")) {
                return Err("the fixture requires a loopback dev URL".into());
            }
            for window in &app.config().app.windows {
                let builder = WebviewWindowBuilder::from_config(app, window)?
                    .data_directory(root.join("webview"))
                    .initialization_script("window.__BRIMORIA_VISUAL_FIXTURE__ = true;");
                let hidden = window.label == "main"
                    && std::env::var_os("BRIMORIA_VISUAL_FIXTURE_HIDDEN").is_some();
                let webview = builder.visible(window.visible && !hidden).build()?;
                if window.label == "popup" {
                    let popup = webview.clone();
                    webview.on_window_event(move |event| {
                        if let tauri::WindowEvent::Focused(false) = event {
                            crate::tray::hide_popup(&popup);
                        }
                    });
                }
            }
            crate::tray::build(app.handle())?;
            if let Ok(shortcut) = crate::shortcut::Shortcut::start(app.handle().clone()) {
                let binding = std::env::var("BRIMORIA_VISUAL_FIXTURE_SHORTCUT").unwrap_or_default();
                let _ = shortcut.change(&binding, || Ok(()));
                app.manage(shortcut);
            }
            Ok(())
        })
        .build(context)
        .expect("could not build the native visual fixture")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                if let Some(shortcut) = app.try_state::<crate::shortcut::Shortcut>() {
                    shortcut.close();
                }
            }
        });
}
