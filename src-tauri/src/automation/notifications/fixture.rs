use std::{path::PathBuf, time::Duration};

use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use uuid::Uuid;

use super::{Context, Event, Kind, send_native};
use crate::{domain::Service, i18n::pick, poller::unix_now, store::write_atomic};

const IDENTIFIER: &str = "io.github.aquegen.brimoria.notification-fixture";

pub(crate) fn run() {
    let context = tauri::generate_context!();
    if context.config().identifier != IDENTIFIER || !context.config().app.windows.is_empty() {
        panic!("Build the notification fixture with the notification fixture config");
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let root = std::env::var_os("BRIMORIA_NOTIFICATION_FIXTURE_DIR").map(PathBuf::from)
                .filter(|path| path.is_absolute() && path.is_dir())
                .ok_or("Set BRIMORIA_NOTIFICATION_FIXTURE_DIR to an existing absolute temporary directory")?;
            crate::claude::paths::reject_links(&root)?;
            let locale = std::env::var("BRIMORIA_NOTIFICATION_FIXTURE_LANG").ok();
            let lang = pick(locale.as_deref());
            for label in ["main", "popup"] {
                WebviewWindowBuilder::new(app, label, WebviewUrl::External("about:blank".parse()?))
                    .title("Brimoria Notification Fixture")
                    .data_directory(root.join("webview").join(label))
                    .visible(false)
                    .skip_taskbar(true)
                    .build()?;
            }
            let app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let now = unix_now();
                let hidden = ["main", "popup"].into_iter().all(|label| {
                    app.get_webview_window(label).is_some_and(|window| matches!(window.is_visible(), Ok(false)))
                });
                let event = Event {
                    context: Context::saved(Service::Codex, Uuid::new_v4(), "Notification fixture".into()),
                    kind: Kind::Credit { expiry: now + 7200, urgent: true },
                };
                let dispatched = hidden && send_native(&app, lang, &event, now);
                let receipt = serde_json::json!({"windowsHidden": hidden, "nativeDispatchAccepted": dispatched});
                let _ = write_atomic(&root.join("notification-fixture-receipt.json"), receipt.to_string().as_bytes());
                tokio::time::sleep(Duration::from_secs(45)).await;
                app.exit(0);
            });
            Ok(())
        })
        .run(context)
        .expect("could not run the notification fixture");
}
