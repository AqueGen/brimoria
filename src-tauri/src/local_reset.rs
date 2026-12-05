use std::{
    fs::{self, File, Metadata},
    io::{ErrorKind, Read},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::SeqCst},
};

use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_autostart::ManagerExt;
use uuid::Uuid;

use crate::{
    claude::paths::reject_links,
    codex::accounts::live_home,
    commands::{self, AppState},
    store::write_atomic,
};

const MARKER: &str = "reset-in-progress";
const SUPPRESSION: &str = "legacy-import-suppressed";
const VERSION: &[u8] = b"1\n";
const TREES: &[&str] = &["accounts", "login"];
const FILES: &[&str] = &[
    ".window-state.json",
    "widget-placed",
    "account-order.json",
    "activations.json",
    "automation.json",
    "general.json",
    "legacy-import.json",
    "notifications.json",
    "quota-journal.sqlite3",
    "quota-journal.sqlite3-journal",
    "quota-journal.sqlite3-shm",
    "quota-journal.sqlite3-wal",
    "redemptions.json",
    "request-trace.json",
    "settings.json",
    "token-usage-index.json",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Issue {
    Busy,
    RecoveryRequired,
    UnsafePath,
    Unavailable,
    Incomplete,
}

#[derive(Default)]
pub(crate) struct ResetState {
    pending: AtomicBool,
}

impl ResetState {
    pub fn new(pending: bool) -> Self {
        Self {
            pending: AtomicBool::new(pending),
        }
    }
}

fn marker(path: &Path) -> Result<bool, Issue> {
    if metadata(path)?.is_none() {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(3).read_to_end(&mut bytes))
        .map_err(|_| Issue::Unavailable)?;
    if bytes != VERSION {
        return Err(Issue::UnsafePath);
    }
    Ok(true)
}

fn metadata(path: &Path) -> Result<Option<Metadata>, Issue> {
    reject_links(path).map_err(|_| Issue::UnsafePath)?;
    match fs::symlink_metadata(path) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Issue::Unavailable),
    }
}

fn canonical(path: &Path) -> Result<PathBuf, Issue> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(Issue::UnsafePath);
    }
    match path.canonicalize() {
        Ok(result) => Ok(result),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Ok(canonical(path.parent().ok_or(Issue::UnsafePath)?)?
                .join(path.file_name().ok_or(Issue::UnsafePath)?))
        }
        Err(_) => Err(Issue::UnsafePath),
    }
}

fn overlaps(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    let (a, b) = (
        PathBuf::from(a.as_os_str().to_ascii_lowercase()),
        PathBuf::from(b.as_os_str().to_ascii_lowercase()),
    );
    a.starts_with(&b) || b.starts_with(&a)
}

fn protected_paths() -> Result<Vec<PathBuf>, Issue> {
    let home = std::env::home_dir().ok_or(Issue::UnsafePath)?;
    let mut paths = vec![
        live_home(),
        home.join(".codex"),
        home.join(".claude"),
        home.join(".claude.json"),
        home.join(".claude-swap-backup"),
        home.join(".codex-swap"),
    ];
    paths.extend(
        ["CLAUDE_CONFIG_DIR", "CLAUDE_SECURESTORAGE_CONFIG_DIR"]
            .into_iter()
            .filter_map(std::env::var_os)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from),
    );
    Ok(paths)
}

fn settings_backup(name: &str) -> bool {
    ["general-damaged-", "automation-damaged-"]
        .iter()
        .any(|prefix| {
            name.strip_prefix(prefix)
                .and_then(|name| name.strip_suffix(".json"))
                .and_then(|id| Uuid::parse_str(id).ok())
                .is_some()
        })
}

fn inspect_tree(path: &Path) -> Result<(), Issue> {
    let mut pending = vec![path.to_owned()];
    while let Some(path) = pending.pop() {
        if let Some(meta) = metadata(&path)? {
            if meta.is_dir() {
                for entry in fs::read_dir(path).map_err(|_| Issue::Unavailable)? {
                    pending.push(entry.map_err(|_| Issue::Unavailable)?.path());
                }
            } else if !meta.is_file() {
                return Err(Issue::UnsafePath);
            }
        }
    }
    Ok(())
}

fn inventory(root: &Path, excluded: &[PathBuf]) -> Result<Vec<(PathBuf, bool)>, Issue> {
    if !metadata(root)?.is_some_and(|meta| meta.is_dir()) {
        return Err(Issue::UnsafePath);
    }
    let canonical_root = canonical(root)?;
    for path in excluded {
        if overlaps(&canonical_root, &canonical(path)?) {
            return Err(Issue::UnsafePath);
        }
    }
    marker(&root.join(MARKER))?;
    marker(&root.join(SUPPRESSION))?;
    let mut entries = Vec::new();
    for name in TREES {
        let path = root.join(name);
        if metadata(&path)?.is_some_and(|meta| !meta.is_dir()) {
            return Err(Issue::UnsafePath);
        }
        inspect_tree(&path)?;
        entries.push((path, true));
    }
    for name in FILES {
        let path = root.join(name);
        if let Some(meta) = metadata(&path)? {
            if !meta.is_file() {
                return Err(Issue::UnsafePath);
            }
            entries.push((path, false));
        }
    }
    for entry in fs::read_dir(root).map_err(|_| Issue::Unavailable)? {
        let entry = entry.map_err(|_| Issue::Unavailable)?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| settings_backup(name))
        {
            let path = entry.path();
            if !metadata(&path)?.is_some_and(|meta| meta.is_file()) {
                return Err(Issue::UnsafePath);
            }
            entries.push((path, false));
        }
    }
    entries.sort_unstable();
    Ok(entries)
}

fn begin(root: &Path, excluded: &[PathBuf]) -> Result<(), Issue> {
    inventory(root, excluded)?;
    write_atomic(&root.join(MARKER), VERSION).map_err(|_| Issue::Unavailable)
}

fn finish(
    root: &Path,
    excluded: &[PathBuf],
    defaults: impl FnOnce() -> Result<(), Issue>,
) -> Result<(), Issue> {
    if !marker(&root.join(MARKER))? {
        return Err(Issue::UnsafePath);
    }
    let targets = inventory(root, excluded)?;
    write_atomic(&root.join(SUPPRESSION), VERSION).map_err(|_| Issue::Incomplete)?;
    for (path, tree) in targets {
        let Some(meta) = metadata(&path)? else {
            continue;
        };
        if meta.is_dir() != tree || (!tree && !meta.is_file()) {
            return Err(Issue::UnsafePath);
        }
        let result = if tree {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        result.map_err(|_| Issue::Incomplete)?;
    }
    defaults()?;
    fs::remove_file(root.join(MARKER)).map_err(|_| Issue::Incomplete)
}

fn restore_defaults(app: &AppHandle) -> Result<(), Issue> {
    let registration = app.autolaunch();
    if registration.is_enabled().ok() != Some(true) {
        registration.enable().map_err(|_| Issue::Incomplete)?;
        if registration.is_enabled().ok() != Some(true) {
            return Err(Issue::Incomplete);
        }
    }
    for label in ["main", "popup"] {
        if let Some(window) = app.get_webview_window(label) {
            window
                .clear_all_browsing_data()
                .map_err(|_| Issue::Incomplete)?;
        }
    }
    Ok(())
}

pub(crate) fn resume_on_start(app: &AppHandle, root: &Path) -> bool {
    match marker(&root.join(MARKER)) {
        Ok(false) => false,
        Ok(true) => protected_paths()
            .and_then(|excluded| finish(root, &excluded, || restore_defaults(app)))
            .is_err(),
        Err(_) => true,
    }
}

pub(crate) fn check_recovery(root: &Path, codex: &Path) -> Result<(), Issue> {
    let backup = codex.join("auth.json.brimoria-bak");
    match fs::symlink_metadata(backup) {
        Ok(_) => return Err(Issue::RecoveryRequired),
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        Err(_) => return Err(Issue::Unavailable),
    }
    for group in ["refresh", "switch", "codex"] {
        let path = root.join("accounts/recovery").join(group);
        if let Some(meta) = metadata(&path)? {
            if !meta.is_dir() {
                return Err(Issue::RecoveryRequired);
            }
            if fs::read_dir(path)
                .map_err(|_| Issue::Unavailable)?
                .next()
                .is_some()
            {
                return Err(Issue::RecoveryRequired);
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn get_local_reset_state(reset: State<'_, ResetState>) -> bool {
    reset.pending.load(SeqCst)
}

#[tauri::command]
pub(crate) async fn reset_local_data(
    app: AppHandle,
    state: State<'_, AppState>,
    reset: State<'_, ResetState>,
    confirmed: bool,
) -> Result<(), Issue> {
    if !confirmed {
        return Ok(());
    }
    let _exclusive = state.operations.try_write().map_err(|_| Issue::Busy)?;
    let root = app.path().app_data_dir().map_err(|_| Issue::Unavailable)?;
    let excluded = protected_paths()?;
    if !reset.pending.load(SeqCst) {
        if state.closing.load(SeqCst) || state.quit_requested.load(SeqCst) {
            return Err(Issue::Busy);
        }
        inventory(&root, &excluded)?;
        check_recovery(&root, &live_home())?;
        state.closing.store(true, SeqCst);
        if let Some(claude) = &state.claude {
            claude.coordinator.closed.store(true, SeqCst);
        }
        let prepared = async {
            commands::quiesce_for_reset(&state).await?;
            check_recovery(&root, &live_home())?;
            begin(&root, &excluded)
        }
        .await;
        if let Err(issue) = prepared {
            if let Some(claude) = &state.claude {
                claude.coordinator.closed.store(false, SeqCst);
            }
            state.closing.store(false, SeqCst);
            state.refresh_all();
            return Err(issue);
        }
        reset.pending.store(true, SeqCst);
        state.shut_down.store(true, SeqCst);
        state.refresh_all();
        #[cfg(windows)]
        if let Some(shortcut) = app.try_state::<crate::shortcut::Shortcut>() {
            shortcut.close();
        }
        if let Some(logs) = app.try_state::<crate::usage_logs::UsageLogs>() {
            logs.close();
        }
        if let Some(journal) = state.journal.clone() {
            tokio::task::spawn_blocking(move || journal.close())
                .await
                .map_err(|_| Issue::Incomplete)?;
        }
    }
    let worker_app = app.clone();
    tokio::task::spawn_blocking(move || finish(&root, &excluded, || restore_defaults(&worker_app)))
        .await
        .map_err(|_| Issue::Incomplete)?
        .map_err(|_| Issue::Incomplete)?;
    app.request_restart();
    Ok(())
}

#[cfg(test)]
#[path = "local_reset_tests.rs"]
mod tests;
