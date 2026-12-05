use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::PathBuf,
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt;

use crate::{i18n::Lang, store::write_atomic};

const VERSION: u64 = 1;
const MAX_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Theme {
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ProviderView {
    Both,
    Codex,
    Claude,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum OrganizationTags {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Language {
    System,
    En,
    Uk,
    Ru,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preferences {
    pub theme: Theme,
    pub provider_view: ProviderView,
    pub organization_tags: OrganizationTags,
    pub mask_identities: bool,
    pub language: Language,
    pub automatic_update_checks: bool,
    pub popup_shortcut: String,
    pub record_request_diagnostics: bool,
    #[serde(default = "default_reset_reminder_days")]
    pub reset_reminder_days: Vec<u8>,
}

pub(crate) const DEFAULT_RESET_REMINDER_DAYS: [u8; 3] = [7, 3, 1];

fn default_reset_reminder_days() -> Vec<u8> {
    DEFAULT_RESET_REMINDER_DAYS.to_vec()
}

fn valid_reminder_days(value: &Value) -> bool {
    let Some(days) = value.as_array().filter(|days| days.len() <= 5) else {
        return false;
    };
    let days: Option<Vec<u64>> = days.iter().map(Value::as_u64).collect();
    days.is_some_and(|days| days.iter().all(|day| (1..=30).contains(day)) && days.windows(2).all(|pair| pair[0] > pair[1]))
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            provider_view: ProviderView::Both,
            organization_tags: OrganizationTags::Auto,
            mask_identities: false,
            language: Language::System,
            automatic_update_checks: true,
            popup_shortcut: "Ctrl+Alt+B".into(),
            record_request_diagnostics: false,
            reset_reminder_days: default_reset_reminder_days(),
        }
    }
}

impl Preferences {
    pub fn lang(&self) -> Lang {
        match self.language {
            Language::System => crate::i18n::current(),
            Language::En => Lang::En,
            Language::Uk => Lang::Uk,
            Language::Ru => Lang::Ru,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Status {
    InvalidValue,
    UnknownSetting,
    DamagedFile,
    Unreadable,
    NewerSchema,
    RevisionConflict,
    SaveFailed,
    Busy,
    AutostartUnavailable,
    #[cfg(windows)]
    ShortcutConflict,
    #[cfg(windows)]
    ShortcutUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GeneralView {
    pub revision: u64,
    pub effective: Preferences,
    pub defaults: Preferences,
    pub diagnostics: Vec<(Option<String>, Status)>,
    pub autostart: Option<bool>,
}

enum Document {
    Ready(Value),
    Unavailable(Status),
}

struct StateData {
    revision: u64,
    document: Document,
    autostart: Option<bool>,
    shortcut_issue: Option<Status>,
}

pub(crate) struct GeneralSettings {
    path: PathBuf,
    state: Mutex<StateData>,
}

fn valid(key: &str, value: &Value, defaults: &Value) -> bool {
    if key == "popupShortcut" {
        return value.as_str().is_some_and(|shortcut| {
            shortcut.len() <= 48
                && shortcut
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'+')
                && (shortcut.is_empty() || shortcut.contains('+'))
        });
    }
    if key == "resetReminderDays" && !valid_reminder_days(value) {
        return false;
    }
    let mut fields = defaults.clone();
    fields[key] = value.clone();
    serde_json::from_value::<Preferences>(fields).is_ok()
}

impl Document {
    fn load(path: &std::path::Path) -> Self {
        read_document(path).map(|(document, _)| document).unwrap_or_else(Self::Unavailable)
    }
}

fn read_document(path: &std::path::Path) -> Result<(Document, Vec<u8>), Status> {
    crate::claude::paths::reject_links(path).map_err(|_| Status::Unreadable)?;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok((Document::Ready(json!({"version": VERSION})), Vec::new()));
        }
        Err(_) => return Err(Status::Unreadable),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|_| Status::Unreadable)?;
    if bytes.len() as u64 > MAX_BYTES { return Err(Status::Unreadable); }
    let document = match serde_json::from_slice::<Value>(&bytes) {
        Ok(root) if root["version"].as_u64() == Some(VERSION) => Document::Ready(root),
        Ok(root) if root["version"].as_u64().is_some_and(|version| version > VERSION) => {
            Document::Unavailable(Status::NewerSchema)
        }
        _ => Document::Unavailable(Status::DamagedFile),
    };
    Ok((document, bytes))
}

const RETIRED: &[&str] = &["showWidget", "widgetOnTop"];

impl StateData {
    fn view(&self) -> GeneralView {
        let defaults = Preferences::default();
        let mut fields = serde_json::to_value(&defaults).unwrap();
        let mut diagnostics = Vec::new();
        match &self.document {
            Document::Ready(root) => {
                if root
                    .as_object()
                    .unwrap()
                    .keys()
                    .any(|key| key != "version" && !RETIRED.contains(&key.as_str()) && fields.get(key).is_none())
                {
                    diagnostics.push((None, Status::UnknownSetting));
                }
                for (key, value) in root.as_object().unwrap() {
                    if fields.get(key).is_none() {
                        continue;
                    }
                    if valid(key, value, &fields) {
                        fields[key] = value.clone();
                    } else {
                        diagnostics.push((Some(key.clone()), Status::InvalidValue));
                        if key == "maskIdentities" {
                            fields[key] = json!(true);
                        }
                    }
                }
            }
            Document::Unavailable(code) => {
                fields["maskIdentities"] = json!(true);
                diagnostics.push((None, *code));
            }
        }
        if let Some(issue) = self.shortcut_issue {
            diagnostics.push((Some("popupShortcut".into()), issue));
        }
        GeneralView {
            revision: self.revision,
            effective: serde_json::from_value(fields).unwrap(),
            defaults,
            diagnostics,
            autostart: self.autostart,
        }
    }
}

impl GeneralSettings {
    pub fn load(path: PathBuf) -> Self {
        let document = Document::load(&path);
        Self {
            path,
            state: Mutex::new(StateData {
                revision: 0,
                document,
                autostart: None,
                shortcut_issue: None,
            }),
        }
    }

    pub fn view(&self) -> GeneralView {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .view()
    }

    pub fn initialise_autostart(&self, registered: Option<bool>) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .autostart = registered;
    }

    #[cfg(test)]
    fn edit(&self, revision: u64, key: &str, value: Option<Value>) -> Result<GeneralView, Status> {
        self.edit_with(revision, key, value, |_, save| save())
    }

    #[cfg(windows)]
    pub fn initialise_shortcut(&self, shortcut: Result<&crate::shortcut::Shortcut, Status>) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let current = state.view();
        if matches!(state.document, Document::Ready(_))
            && !current.diagnostics.iter().any(|(field, _)| field.as_deref() == Some("popupShortcut"))
        {
            state.shortcut_issue = shortcut.and_then(|shortcut| shortcut.change(&current.effective.popup_shortcut, || Ok(()))).err();
        }
    }

    fn edit_with(
        &self, revision: u64, key: &str, value: Option<Value>,
        apply: impl FnOnce(&Value, &dyn Fn() -> Result<(), Status>) -> Result<(), Status>,
    ) -> Result<GeneralView, Status> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if revision != state.revision {
            return Err(Status::RevisionConflict);
        }
        let defaults = serde_json::to_value(Preferences::default()).unwrap();
        if defaults.get(key).is_none() {
            return Err(Status::UnknownSetting);
        }
        let Document::Ready(root) = &state.document else {
            return Err(match state.document {
                Document::Unavailable(status) => status,
                _ => unreachable!(),
            });
        };
        let mut root = root.clone();
        if let Some(mut value) = value {
            if let Some(days) = value.as_array_mut().filter(|_| key == "resetReminderDays") {
                days.sort_by(|a, b| b.as_u64().cmp(&a.as_u64()));
            }
            if !valid(key, &value, &defaults) {
                return Err(Status::InvalidValue);
            }
            root[key] = value;
        } else {
            root.as_object_mut().unwrap().remove(key);
        }
        let bytes = serde_json::to_vec_pretty(&root).map_err(|_| Status::SaveFailed)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Status::SaveFailed);
        }
        apply(root.get(key).unwrap_or(&defaults[key]), &|| {
            write_atomic(&self.path, &bytes).map_err(|_| Status::SaveFailed)
        })?;
        state.document = Document::Ready(root);
        if key == "popupShortcut" { state.shortcut_issue = None; }
        state.revision += 1;
        Ok(state.view())
    }

    fn recover_with(
        &self, revision: u64, confirmed: bool,
        apply: impl FnOnce(&Preferences, &dyn Fn() -> Result<(), Status>) -> Option<Status>,
    ) -> Result<GeneralView, Status> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if revision != state.revision { return Err(Status::RevisionConflict); }
        if !confirmed { return Ok(state.view()); }
        if !matches!(state.document, Document::Unavailable(Status::DamagedFile)) {
            return Err(Status::RevisionConflict);
        }
        let (root, bytes) = read_document(&self.path)?;
        if !matches!(root, Document::Unavailable(Status::DamagedFile)) {
            return Err(Status::RevisionConflict);
        }
        let mut root = serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        root["version"] = json!(VERSION);
        let state_after_recovery = StateData {
            revision: state.revision,
            document: Document::Ready(root.clone()),
            autostart: state.autostart,
            shortcut_issue: None,
        };
        let saved = std::cell::Cell::new(false);
        let save = || -> Result<(), Status> {
            let backup = self.path.with_file_name(format!("general-damaged-{}.json", uuid::Uuid::new_v4()));
            write_atomic(&backup, &bytes).map_err(|_| Status::SaveFailed)?;
            write_atomic(&self.path, &serde_json::to_vec_pretty(&root).unwrap()).map_err(|_| Status::SaveFailed)?;
            saved.set(true);
            Ok(())
        };
        let issue = apply(&state_after_recovery.view().effective, &save);
        if !saved.get() { return Err(Status::SaveFailed); }
        state.shortcut_issue = issue;
        state.document = Document::Ready(root);
        state.revision += 1;
        Ok(state.view())
    }

    fn edit_autostart(
        &self,
        revision: u64,
        enabled: bool,
        app: &AppHandle,
    ) -> Result<GeneralView, Status> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if revision != state.revision {
            return Err(Status::RevisionConflict);
        }
        let registration = app.autolaunch();
        let current = registration
            .is_enabled()
            .map_err(|_| Status::AutostartUnavailable)?;
        if current != enabled {
            if enabled {
                registration.enable()
            } else {
                registration.disable()
            }
            .map_err(|_| Status::AutostartUnavailable)?;
        }
        if registration.is_enabled().ok() != Some(enabled) {
            return Err(Status::AutostartUnavailable);
        }
        state.autostart = Some(enabled);
        state.revision += 1;
        Ok(state.view())
    }
}

#[tauri::command]
pub(crate) fn get_general_settings(settings: State<'_, GeneralSettings>) -> GeneralView {
    settings.view()
}

#[tauri::command]
pub(crate) fn update_general_settings(
    app: AppHandle,
    settings: State<'_, GeneralSettings>,
    revision: u64,
    key: String,
    value: Option<Value>,
) -> Result<GeneralView, Status> {
    let state = app.state::<crate::commands::AppState>();
    let _permit = state.operation().map_err(|_| Status::Busy)?;
    let view = if key == "autostart" {
        let enabled = match value {
            Some(Value::Bool(enabled)) => enabled,
            None => true,
            _ => return Err(Status::InvalidValue),
        };
        settings.edit_autostart(revision, enabled, &app)?
    } else {
        settings.edit_with(revision, &key, value, |next, save| {
            #[cfg(windows)]
            if key == "popupShortcut" {
                let binding = next.as_str().ok_or(Status::InvalidValue)?;
                if let Some(registration) = app.try_state::<crate::shortcut::Shortcut>() {
                    return registration.change(binding, save);
                }
                if !binding.is_empty() { return Err(Status::ShortcutUnavailable); }
            }
            save()?;
            Ok(())
        })?
    };
    publish(&app, &view);
    Ok(view)
}

#[tauri::command]
pub(crate) fn recover_general_settings(
    app: AppHandle, settings: State<'_, GeneralSettings>, revision: u64, confirmed: bool,
) -> Result<GeneralView, Status> {
    let state = app.state::<crate::commands::AppState>();
    let _permit = state.operation().map_err(|_| Status::Busy)?;
    let view = settings.recover_with(revision, confirmed, |_preferences, save| {
        #[cfg(windows)]
        if let Some(shortcut) = app.try_state::<crate::shortcut::Shortcut>() {
            match shortcut.change(&_preferences.popup_shortcut, save) {
                Ok(()) => return None,
                Err(Status::SaveFailed) => return Some(Status::SaveFailed),
                Err(issue) => { let _ = save(); return Some(issue); }
            }
        }
        let _ = save();
        #[cfg(windows)]
        return Some(Status::ShortcutUnavailable);
        #[cfg(not(windows))]
        None
    })?;
    if confirmed { publish(&app, &view); }
    Ok(view)
}

fn publish(app: &AppHandle, view: &GeneralView) {
    if let Some(updater) = app.try_state::<crate::updater::UpdaterState>() {
        updater.automatic(view.effective.automatic_update_checks);
    }
    let _ = app.emit("general-settings", view);
    if let Some(state) = app.try_state::<crate::commands::AppState>() {
        crate::tray::apply_presentation(app, &state.snapshot());
        state.notify(crate::automation::notifications::Update::Recheck);
    }
}

#[cfg(test)]
#[path = "general_settings_tests.rs"]
mod tests;
