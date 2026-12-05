pub mod codex;
pub mod account_metadata;
mod account_order;
pub mod automation;
pub mod recovery;
pub mod claude;
pub mod commands;
pub mod domain;
mod general_settings;
#[cfg(windows)]
mod shortcut;
pub mod i18n;
mod journal;
mod legacy;
mod local_reset;
pub mod poller;
pub mod store;
mod support;
mod usage_logs;
pub mod tray;
pub mod updater;

#[cfg(all(windows, debug_assertions, feature = "visual-fixture"))]
mod visual_fixture;
#[cfg(all(feature = "visual-fixture", not(all(windows, debug_assertions))))]
compile_error!("The visual fixture requires a Windows debug build");

#[cfg(all(not(windows), feature = "notification-fixture"))]
compile_error!("The installed notification fixture is available on Windows");

use std::sync::{Arc, Mutex, atomic::Ordering};

use tauri::{Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_autostart::ManagerExt;

use crate::commands::{AppState, AutomationOutcome};
use crate::automation::{decision::Mode, notifications::{self, Context, Update}, settings::Settings};
use crate::domain::Service;
use crate::poller::{AppServerFactory, Poller};
use crate::store::Store;

fn init_autostart(app: &tauri::AppHandle, data: &std::path::Path) {
    if cfg!(debug_assertions) {
        return;
    }
    let flag = data.join("settings.json");
    if claude::paths::reject_links(&flag).is_err() || flag.exists() {
        return;
    }
    let _ = std::fs::create_dir_all(data);
    if app.autolaunch().is_enabled().ok() == Some(true) || app.autolaunch().enable().is_ok() {
        let _ = store::write_atomic(&flag, br#"{"autostartInitialised":true}"#);
    }
}

fn launched_hidden<I: IntoIterator<Item = String>>(args: I) -> bool {
    args.into_iter().any(|a| a == "--hidden")
}

async fn provider_worker(handle: tauri::AppHandle, service: Service, publication: Arc<Mutex<()>>) {
    let state = handle.state::<AppState>();
    let settings = handle.state::<Arc<Settings>>().inner().clone();
    let wake = state.wake(service);
    let publish = |snapshot: poller::Snapshot| {
        let generation = snapshot.observations.first()?.generation;
        let _publication = publication.lock().unwrap_or_else(|e| e.into_inner());
        let combined = poller::merge_snapshot(&state.last, service, snapshot);
        if !combined.observations.iter().any(|o| o.service == service && o.generation == generation) {
            return None;
        }
        if let Some(journal) = &state.journal {
            journal.observe(service, &combined);
        }
        let _ = handle.emit("snapshot", combined.clone());
        tray::update(&handle, &combined);
        Some((combined, generation))
    };
    loop {
        if state.shut_down.load(Ordering::SeqCst) {
            return;
        }
        if state.closing.load(Ordering::SeqCst) {
            wake.notified().await;
            continue;
        }
        let Ok(permit) = state.operation() else {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            continue;
        };
        let now = poller::unix_now();
        let policy = settings.policy(service);
        let current = || !state.closing.load(Ordering::SeqCst)
            && settings.policy(service).policy_revision == policy.policy_revision;
        let (accepted, retry) = match service {
            Service::Codex => {
                let mut worker = state.poller.lock().await;
                let snapshot = if current() { worker.poll_with_policy(now, &policy).await } else { None };
                let accepted = snapshot.filter(|_| current()).and_then(publish);
                (accepted, worker.retry_deadline(poller::unix_now()))
            }
            Service::Claude => {
                let Some(worker) = &state.claude_poller else { return };
                let mut worker = worker.lock().await;
                worker.manual |= state.claude_manual.swap(false, Ordering::SeqCst);
                let snapshot = if current() { worker.poll_with_policy(now, &policy).await } else { None };
                let _gate = worker.accounts.coordinator.gate.lock().await;
                let accepted = snapshot
                    .filter(|(_, revision)| current()
                        && *revision == worker.accounts.coordinator.revision.load(Ordering::SeqCst))
                    .and_then(|(snapshot, _)| publish(snapshot));
                (accepted, worker.retry_deadline(poller::unix_now()))
            }
        };
        if let Some((snapshot, generation)) = accepted {
            if handle.state::<general_settings::GeneralSettings>().view().effective.record_request_diagnostics {
                handle.state::<support::Trace>().observe(service, &snapshot);
            }
            state.notify(Update::Observation(service, snapshot.clone()));
            if state.lifecycle.evaluate(service, generation, poller::unix_now()) {
                run_automatic_action(&handle, &state, &settings, &snapshot, service).await;
            }
        }
        let now = poller::unix_now();
        let cadence = settings.policy(service).effective.cadence_seconds;
        drop(permit);
        automation::lifecycle::wait(wake, now, cadence, retry).await;
    }
}

async fn run_automatic_action(handle: &tauri::AppHandle, state: &AppState, settings: &Arc<Settings>, snapshot: &poller::Snapshot, service: Service) {
    let decision = commands::strategy_decision(state, settings, snapshot, service, Mode::Automatic);
    let stalled = matches!(decision, crate::automation::decision::Decision::Stay { reason: crate::automation::decision::StayReason::NoEligibleTarget });
    let previous_order = state.order.view();
    let result = commands::execute_strategy(state, settings.clone(), snapshot, service, Mode::Automatic, decision, None, &codex::accounts::AppServerProbe).await;
    let order = state.order.view();
    if order != previous_order { let _ = handle.emit("account-order", order); }
    state.lifecycle.finished(service, poller::unix_now(), result.is_err());
    match result {
        Ok((_, Some(event))) => {
            state.report_automation(handle, service, None);
            commands::report_switch(handle, service);
            let context = snapshot.accounts.iter()
                .find(|account| account.service == service && account.key == event.target.key)
                .and_then(|account| Context::account(account, None))
                .unwrap_or_else(|| Context::saved(service, event.target.account_id, event.target.key.clone()));
            let _ = handle.emit("auto-switch", &event);
            state.notify(Update::Switched(event, context));
        }
        Err(reason) => {
            state.report_automation(handle, service, Some(AutomationOutcome::Deferred { reason }));
            let _ = handle.emit("automation-deferred", (service, reason));
        }
        _ if stalled => {
            if let Some(update) = notifications::no_target_update(snapshot, service, poller::unix_now()) {
                state.notify(update);
            }
        }
        _ => (),
    }
}

#[cfg(any(target_os = "macos", test))]
const PATH_MARK: &str = "__BRIMORIA_PATH__";

#[cfg(any(target_os = "macos", test))]
fn extract_marked_path(out: &str) -> Option<&str> {
    let rest = out.split_once(PATH_MARK)?.1;
    let path = rest.split_once(PATH_MARK)?.0.trim();
    (!path.is_empty()).then_some(path)
}

#[cfg(target_os = "macos")]
fn adopt_login_shell_path() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let script = format!("printf '%s' {PATH_MARK}; printf '%s' \"$PATH\"; printf '%s' {PATH_MARK}");
    let Ok(mut child) = Command::new(shell).args(["-ilc", &script]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
    else {
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        return;
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            if extract_marked_path(&String::from_utf8_lossy(&out)).is_some() {
                break;
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&out).into_owned());
    });
    let out = rx.recv_timeout(Duration::from_secs(3)).ok();
    let _ = child.kill();
    let _ = child.wait();
    match out.as_deref().and_then(extract_marked_path) {
        Some(path) => unsafe { std::env::set_var("PATH", path) },
        None => eprintln!("brimoria: could not read PATH from the login shell, keeping the inherited PATH"),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
static BACKEND_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[tauri::command]
fn backend_ready() -> bool {
    BACKEND_READY.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn run() {
    #[cfg(all(windows, debug_assertions, feature = "visual-fixture"))]
    if cfg!(feature = "visual-fixture") {
        return visual_fixture::run();
    }
    #[cfg(all(windows, feature = "notification-fixture"))]
    if cfg!(feature = "notification-fixture") {
        return notifications::fixture::run();
    }
    #[cfg(target_os = "macos")]
    adopt_login_shell_path();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| tray::show_main(app)))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_positioner::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--hidden"])))
        .setup(|app| {
            #[cfg(windows)]
            if let Err(e) = codex::rpc::kill_children_on_exit() {
                eprintln!("brimoria: could not tie child processes to the app: {e}");
            }
            let data = app.path().app_data_dir()?;
            let reset_pending = local_reset::resume_on_start(app.handle(), &data);
            app.manage(local_reset::ResetState::new(reset_pending));
            if !reset_pending && claude::paths::reject_links(&data.join("login")).is_ok() {
                let _ = std::fs::remove_dir_all(data.join("login"));
            }
            let root = data.join("accounts");
            if !reset_pending { std::fs::create_dir_all(&root)?; }
            let poller = Poller::new(Store::new(root.clone()), AppServerFactory, codex::accounts::live_home());
            let mut state = AppState::with_startup(poller, Store::new(root.clone()), reset_pending);
            #[cfg(windows)]
            if !reset_pending && let Some(home) = std::env::home_dir() {
                app.manage(legacy::Migration::start(home, &data, &state.store));
            }
            if !reset_pending {
                let journal = Arc::new(journal::Journal::open(data.join("quota-journal.sqlite3")));
                state.redemptions.publish_history(&journal, poller::unix_now());
                state.journal = Some(journal);
            }
            let (notifications_tx, notifications_rx) = tokio::sync::mpsc::unbounded_channel();
            state.notifications = Some(notifications_tx);
            let settings = std::sync::Arc::new(automation::settings::Settings::load(data.join("automation.json")));
            app.manage(settings.clone());
            #[cfg(windows)]
            if !reset_pending {
                use std::sync::Arc;
                let home=std::env::home_dir().ok_or("Home unavailable")?;
                let config=std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from);
                let secure=std::env::var_os("CLAUDE_SECURESTORAGE_CONFIG_DIR").map(std::path::PathBuf::from);
                if let (Ok(paths),Ok(transport))=(claude::paths::ClaudePaths::resolve(&home,config.as_deref(),secure.as_deref()),claude::http::ReqwestTransport::new()) {
                    let transport=Arc::new(transport);
                    let client=Arc::new(claude::http::ClaudeClient::with_transport(transport.clone()));
                    let accounts=Arc::new(claude::accounts::ClaudeAccounts {store:Store::new(root),live:paths,coordinator:Arc::new(claude::refresh::RefreshCoordinator::default()),probe:client.clone(),sessions:Arc::new(claude::sessions::NativeSessions)});
                    state.claude_poller=Some(Arc::new(tokio::sync::Mutex::new(claude::poller::ClaudePoller::new(accounts.clone(),client,transport))));
                    state.claude=Some(accounts);
                }
            }
            if !reset_pending {
                app.manage(usage_logs::UsageLogs::start(usage_logs::roots(codex::accounts::live_home()), Some(data.join("token-usage-index.json"))));
            }
            app.manage(state);
            #[cfg(windows)]
            {
                let state = app.state::<AppState>();
                if let Some(journal) = &state.journal && let Ok(slots) = state.store.claude_accounts() {
                    let cutoff = poller::unix_now() - journal::RETENTION;
                    for slot in slots {
                        let Ok(metadata) = account_metadata::load(&slot.dir) else { continue };
                        for proof in claude::credits::confirmations(&slot.dir).filter(|proof| proof.at >= cutoff) {
                            journal.credit(proof.id, Service::Claude, Some(metadata.id), journal::CreditSource::ClaudeManual, proof.at);
                        }
                    }
                }
            }
            if !reset_pending { init_autostart(app.handle(), &data); }
            let general = general_settings::GeneralSettings::load(data.join("general.json"));
            general.initialise_autostart(app.autolaunch().is_enabled().ok());
            let configured = app.config().plugins.0.get("updater").is_some_and(|updater| {
                updater.get("pubkey").and_then(|key| key.as_str()).is_some_and(updater::enabled)
                    && updater.get("endpoints").and_then(|urls| urls.as_array()).is_some_and(|urls| !urls.is_empty())
            });
            app.manage(updater::UpdaterState::new(configured, general.view().effective.automatic_update_checks));
            if !reset_pending && cfg!(not(debug_assertions)) && configured {
                updater::spawn_checks(app.handle().clone());
            }
            #[cfg(windows)]
            if !reset_pending { match shortcut::Shortcut::start(app.handle().clone()) {
                Ok(shortcut) => {
                    general.initialise_shortcut(Ok(&shortcut));
                    app.manage(shortcut);
                }
                Err(issue) => general.initialise_shortcut(Err(issue)),
            }}
            app.manage(general);
            app.manage(support::Trace::load(data.join("request-trace.json")));
            tray::build(app.handle())?;
            if let Some(main) = app.get_webview_window("main") {
                if !reset_pending && launched_hidden(std::env::args()) {
                    let _ = main.hide();
                }
                let w = main.clone();
                main.on_window_event(move |e| {
                    if let WindowEvent::CloseRequested { api, .. } = e {
                        api.prevent_close();
                        let _ = w.hide();
                    }
                });
            }
            if let Some(popup) = app.get_webview_window("popup") {
                let w = popup.clone();
                popup.on_window_event(move |e| {
                    if let WindowEvent::Focused(false) = e {
                        tray::hide_popup(&w);
                    }
                });
            }
            if !reset_pending {
                let publication = Arc::new(Mutex::new(()));
                tauri::async_runtime::spawn(notifications::run(app.handle().clone(), data.join("notifications.json"), notifications_rx));
                for service in [Service::Codex, Service::Claude] {
                    tauri::async_runtime::spawn(provider_worker(app.handle().clone(), service, publication.clone()));
                }
            }
            BACKEND_READY.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            backend_ready,
            commands::get_snapshot,
            general_settings::get_general_settings,
            general_settings::update_general_settings,
            general_settings::recover_general_settings,
            support::get_support_summary,
            local_reset::get_local_reset_state,
            local_reset::reset_local_data,
            commands::get_account_order,
            commands::update_account_order,
            commands::get_journal_health,
            commands::get_account_history,
            commands::get_accounts_history,
            commands::get_switch_journal,
            usage_logs::get_token_usage,
            commands::query_journal,
            commands::get_automation_activity,
            commands::get_automation_settings,
            commands::update_automation_settings,
            commands::preview_automation,
            commands::switch_strategy,
            commands::list_recovery,
            commands::recover_backup,
            commands::discard_backup,
            commands::rollback_switch,
            commands::list_manual_credits,
            commands::put_manual_credit,
            commands::delete_manual_credit,
            commands::refresh_now,
            commands::open_main,
            commands::switch_account,
            commands::save_active,
            commands::set_disabled,
            commands::remove_account,
            commands::legacy_preview,
            commands::legacy_skip,
            commands::legacy_apply,
            commands::start_codex_login,
            commands::cancel_codex_login,
            commands::start_claude_login,
            commands::open_claude_login_url,
            commands::submit_claude_login_code,
            commands::cancel_account_login,
            commands::start_account_login,
            commands::list_account_aliases,
            commands::set_account_alias,
            updater::get_update_state,
            updater::update_is_configured,
            updater::check_for_update,
            updater::install_update,
        ])
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|app, event| {
            if let RunEvent::ExitRequested {api,..} = &event {
                let state=app.state::<AppState>();
                if !state.shut_down.load(std::sync::atomic::Ordering::SeqCst) {
                    api.prevent_exit();
                    if !state.quit_requested.swap(true,std::sync::atomic::Ordering::SeqCst) {
                        let app=app.clone();
                        tauri::async_runtime::spawn(async move {
                            while !commands::shutdown(&app.state::<AppState>()).await {tokio::time::sleep(std::time::Duration::from_millis(250)).await;}
                            app.exit(0);
                        });
                    }
                }
            }
            if let RunEvent::Exit = event {
                #[cfg(windows)]
                if let Some(shortcut) = app.try_state::<shortcut::Shortcut>() { shortcut.close(); }
                tauri::async_runtime::block_on(commands::shutdown(&app.state::<AppState>()));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{extract_marked_path, launched_hidden, PATH_MARK};

    #[test]
    fn path_is_taken_between_markers() {
        let out = format!("motd noise{PATH_MARK}/usr/bin:/opt/bin{PATH_MARK}trailing");
        assert_eq!(extract_marked_path(&out), Some("/usr/bin:/opt/bin"));
        assert_eq!(extract_marked_path("no markers"), None);
        assert_eq!(extract_marked_path(&format!("{PATH_MARK}{PATH_MARK}")), None);
        assert_eq!(extract_marked_path(&format!("{PATH_MARK}/a")), None);
    }

    #[test]
    fn hidden_flag_is_detected() {
        assert!(launched_hidden(["brimoria.exe".to_string(), "--hidden".to_string()]));
        assert!(!launched_hidden(["brimoria.exe".to_string()]));
    }
}
