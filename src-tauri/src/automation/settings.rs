use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::domain::Service;
use crate::i18n::{self, Lang};
use crate::store::{Store, write_atomic};

const VERSION: u64 = 1;
const MAX_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Strategy {
    #[default]
    InOrder,
    Best,
    ConsumeFirst,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GeneralWindows {
    #[default]
    Both,
    #[serde(rename = "5h")]
    FiveHour,
    Weekly,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "name", rename_all = "camelCase")]
pub enum ModelSelection {
    #[default]
    None,
    Named(String),
    All,
}

impl ModelSelection {
    pub(crate) fn normalized(mut self) -> Option<Self> {
        if let Self::Named(names) = &mut self {
            *names = names.split(',').map(model_name).collect::<Option<Vec<_>>>()?.join(", ");
        }
        Some(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountChoice {
    pub service: Service,
    pub account_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub auto_switch: bool,
    pub primary: Option<AccountChoice>,
    pub strategy: Strategy,
    pub windows: GeneralWindows,
    pub models: ModelSelection,
    pub base_threshold: f64,
    pub weekly_fallback: Option<f64>,
    pub five_hour_threshold: Option<f64>,
    pub weekly_threshold: Option<f64>,
    pub model_thresholds: BTreeMap<String, f64>,
    pub cadence_seconds: u64,
    pub cooldown_seconds: u64,
    pub hysteresis: f64,
    pub failure_count: u32,
    pub approaching_threshold: f64,
    pub weekly_warning: bool,
    pub weekly_warning_hours: u64,
    pub weekly_warning_unused: f64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            auto_switch: true,
            primary: None,
            strategy: Strategy::default(),
            windows: GeneralWindows::Both,
            models: ModelSelection::None,
            base_threshold: 90.0,
            weekly_fallback: None,
            five_hour_threshold: None,
            weekly_threshold: None,
            model_thresholds: BTreeMap::new(),
            cadence_seconds: 60,
            cooldown_seconds: 300,
            hysteresis: 10.0,
            failure_count: 3,
            approaching_threshold: 80.0,
            weekly_warning: false,
            weekly_warning_hours: 6,
            weekly_warning_unused: 40.0,
        }
    }
}

impl Policy {
    pub fn threshold(&self, kind: &str) -> f64 {
        let weekly = self.weekly_fallback.unwrap_or(self.base_threshold);
        match kind {
            "5h" => self.five_hour_threshold.unwrap_or(self.base_threshold),
            "weekly" => self.weekly_threshold.unwrap_or(weekly),
            model => self.model_threshold(model),
        }
    }

    pub fn model_threshold(&self, model: &str) -> f64 {
        self.model_thresholds
            .get(model)
            .copied()
            .or(self.weekly_fallback)
            .unwrap_or(self.base_threshold)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Field {
    AutoSwitch,
    Primary,
    Strategy,
    Windows,
    Models,
    BaseThreshold,
    WeeklyFallback,
    FiveHourThreshold,
    WeeklyThreshold,
    ModelThresholds,
    CadenceSeconds,
    CooldownSeconds,
    Hysteresis,
    FailureCount,
    ApproachingThreshold,
    WeeklyWarning,
    WeeklyWarningHours,
    WeeklyWarningUnused,
}

impl Field {
    fn parse(key: &str) -> Option<Self> {
        serde_json::from_value(json!(key)).ok()
    }

    fn key(self) -> String {
        serde_json::to_value(self)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticCode {
    UnknownSetting,
    InvalidValue,
    PrimaryMissing,
    PrimaryDisabled,
    DamagedFile,
    Unreadable,
    NewerSchema,
    RevisionConflict,
    Busy,
    SaveFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub field: Option<Field>,
    pub code: DiagnosticCode,
    pub message: &'static str,
}

impl Diagnostic {
    pub(crate) fn new(field: Option<Field>, code: DiagnosticCode) -> Self {
        use DiagnosticCode::*;
        let messages = match code {
            UnknownSetting => [
                "Unknown automation setting.",
                "Невідомий параметр автоматизації.",
                "Неизвестная настройка автоматизации.",
            ],
            InvalidValue => [
                "Invalid value for this setting.",
                "Неприпустиме значення параметра.",
                "Недопустимое значение настройки.",
            ],
            PrimaryMissing => [
                "The primary account is unavailable.",
                "Основний акаунт недоступний.",
                "Основной аккаунт недоступен.",
            ],
            PrimaryDisabled => [
                "The primary account is disabled.",
                "Основний акаунт вимкнено.",
                "Основной аккаунт отключён.",
            ],
            DamagedFile => [
                "Automation settings need repair or reset.",
                "Виправте або скиньте параметри автоматизації.",
                "Исправьте или сбросьте настройки автоматизации.",
            ],
            Unreadable => [
                "Restore read access to automation settings and restart Brimoria.",
                "Відновіть доступ до читання налаштувань автоматизації та перезапустіть Brimoria.",
                "Восстановите доступ к чтению настроек автоматизации и перезапустите Brimoria.",
            ],
            NewerSchema => [
                "These settings require a newer Brimoria version.",
                "Для цих параметрів потрібна новіша версія Brimoria.",
                "Для этих настроек требуется более новая версия Brimoria.",
            ],
            RevisionConflict => [
                "The settings changed. Reload and retry.",
                "Параметри змінилися. Оновіть їх і повторіть спробу.",
                "Настройки изменились. Обновите их и повторите попытку.",
            ],
            Busy => [
                "Brimoria is busy. Try again shortly.",
                "Brimoria виконує іншу операцію. Повторіть спробу за мить.",
                "Brimoria выполняет другую операцию. Повторите попытку через некоторое время.",
            ],
            SaveFailed => [
                "Could not save automation settings.",
                "Не вдалося зберегти параметри автоматизації.",
                "Не удалось сохранить настройки автоматизации.",
            ],
        };
        let message = messages[match i18n::current() {
            Lang::En => 0,
            Lang::Uk => 1,
            Lang::Ru => 2,
        }];
        Self {
            field,
            code,
            message,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Paused {
    pub switching: bool,
    pub limit_notifications: bool,
    pub weekly_warning: bool,
}

impl Paused {
    fn field(&mut self, field: Field) {
        match field {
            Field::ApproachingThreshold => self.limit_notifications = true,
            Field::WeeklyWarning | Field::WeeklyWarningHours | Field::WeeklyWarningUnused => {
                self.weekly_warning = true
            }
            Field::CadenceSeconds => *self = Self::all(),
            _ => self.switching = true,
        }
    }

    fn all() -> Self {
        Self {
            switching: true,
            limit_notifications: true,
            weekly_warning: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    pub revision: u64,
    pub policy_revision: u64,
    pub effective: Policy,
    pub defaults: Policy,
    pub configured_primary: Option<AccountChoice>,
    pub diagnostics: Vec<Diagnostic>,
    pub paused: Paused,
}

#[cfg(test)]
impl Default for SettingsView {
    fn default() -> Self {
        Document::Ready(Document::empty()).view(Service::Codex, 0)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Change {
    Set { key: String, value: Value },
    Reset { key: String },
    SetModel { name: String, threshold: f64 },
    ResetModel { name: String },
    ResetService,
}

pub fn model_name(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty()
        && name.len() <= 80
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || " ._:-/".contains(c)))
    .then(|| name.to_lowercase())
}

fn normalized_models(value: &Value) -> Option<Value> {
    let mut result = Map::new();
    for (name, threshold) in value.as_object()? {
        let name = model_name(name)?;
        if !percentage(threshold, 1.0, 99.9) || result.insert(name, threshold.clone()).is_some() {
            return None;
        }
    }
    Some(Value::Object(result))
}

fn percentage(value: &Value, min: f64, max: f64) -> bool {
    value
        .as_f64()
        .is_some_and(|n| n.is_finite() && (min..=max).contains(&n))
}

fn integer(value: &Value, min: u64, max: u64) -> bool {
    value.as_u64().is_some_and(|n| (min..=max).contains(&n))
}

fn validate(service: Service, field: Field, value: &Value) -> Option<Value> {
    use Field::*;
    let valid = match field {
        AutoSwitch | WeeklyWarning => value.is_boolean(),
        Primary => {
            value.is_null()
                || serde_json::from_value::<AccountChoice>(value.clone())
                    .is_ok_and(|choice| choice.service == service)
        }
        Strategy => serde_json::from_value::<self::Strategy>(value.clone()).is_ok(),
        Windows => serde_json::from_value::<GeneralWindows>(value.clone()).is_ok(),
        Models => {
            let selection = serde_json::from_value::<ModelSelection>(value.clone()).ok()?.normalized()?;
            return serde_json::to_value(selection).ok();
        }
        ModelThresholds => return normalized_models(value),
        BaseThreshold => percentage(value, 40.0, 99.9),
        WeeklyFallback => value.is_null() || percentage(value, 50.0, 99.9),
        FiveHourThreshold | WeeklyThreshold => value.is_null() || percentage(value, 1.0, 99.9),
        Hysteresis => percentage(value, 0.0, 50.0),
        ApproachingThreshold | WeeklyWarningUnused => percentage(value, 1.0, 100.0),
        CadenceSeconds => integer(value, 15, 3600),
        CooldownSeconds => integer(value, 0, 86400),
        FailureCount => integer(value, 1, 100),
        WeeklyWarningHours => integer(value, 1, 168),
    };
    valid.then(|| value.clone())
}

/// Key written by versions that could spend a free reset automatically; read and ignored.
const LEGACY_AUTO_USE_CREDIT: &str = "autoUseCredit";

fn service_key(service: Service) -> &'static str {
    match service {
        Service::Codex => "codex",
        Service::Claude => "claude",
    }
}

enum Document {
    Ready(Value),
    Damaged(Option<Vec<u8>>),
    Newer,
}

impl Document {
    fn empty() -> Value {
        json!({"version": VERSION})
    }

    fn load(path: &Path) -> Self {
        if crate::claude::paths::reject_links(path).is_err() {
            return Self::Damaged(None);
        }
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::Ready(Self::empty()),
            Err(_) => return Self::Damaged(None),
        };
        let mut bytes = Vec::new();
        if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX_BYTES {
            return Self::Damaged(None);
        }
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(root) if root["version"].as_u64() == Some(VERSION) => Self::Ready(root),
            Ok(root) if root["version"].as_u64().is_some_and(|v| v > VERSION) => Self::Newer,
            _ => Self::Damaged(Some(bytes)),
        }
    }

    fn view(&self, service: Service, revision: u64) -> SettingsView {
        let defaults = Policy::default();
        let mut effective = serde_json::to_value(&defaults).unwrap();
        let mut diagnostics = Vec::new();
        let mut paused = Paused::default();
        match self {
            Self::Ready(root) => {
                if root
                    .as_object()
                    .unwrap()
                    .keys()
                    .any(|k| !matches!(k.as_str(), "version" | "codex" | "claude"))
                {
                    diagnostics.push(Diagnostic::new(None, DiagnosticCode::UnknownSetting));
                }
                match root.get(service_key(service)) {
                    Some(Value::Object(fields)) => {
                        let mut unknown = false;
                        for (key, value) in fields {
                            if key == LEGACY_AUTO_USE_CREDIT {
                                continue;
                            }
                            let Some(field) = Field::parse(key) else {
                                unknown = true;
                                continue;
                            };
                            if let Some(value) = validate(service, field, value) {
                                effective[key] = value;
                            } else {
                                if field == Field::ModelThresholds
                                    && let Some(entries) = value.as_object()
                                {
                                    let mut accepted = Map::new();
                                    let mut seen = HashSet::new();
                                    let mut duplicates = HashSet::new();
                                    for (name, threshold) in entries {
                                        if let Some(name) = model_name(name) {
                                            if !seen.insert(name.clone()) {
                                                duplicates.insert(name.clone());
                                            }
                                            if percentage(threshold, 1.0, 99.9) {
                                                accepted.insert(name, threshold.clone());
                                            }
                                        }
                                    }
                                    accepted.retain(|name, _| !duplicates.contains(name));
                                    effective[key] = Value::Object(accepted);
                                }
                                diagnostics.push(Diagnostic::new(
                                    Some(field),
                                    DiagnosticCode::InvalidValue,
                                ));
                                paused.field(field);
                            }
                        }
                        if unknown {
                            diagnostics.push(Diagnostic::new(None, DiagnosticCode::UnknownSetting));
                        }
                    }
                    Some(_) => {
                        diagnostics.push(Diagnostic::new(None, DiagnosticCode::DamagedFile));
                        paused = Paused::all();
                    }
                    None => (),
                }
            }
            Self::Damaged(_) | Self::Newer => {
                let code = match self {
                    Self::Newer => DiagnosticCode::NewerSchema,
                    Self::Damaged(None) => DiagnosticCode::Unreadable,
                    _ => DiagnosticCode::DamagedFile,
                };
                diagnostics.push(Diagnostic::new(None, code));
                paused = Paused::all();
            }
        }
        let effective: Policy = serde_json::from_value(effective).unwrap();
        SettingsView {
            revision,
            policy_revision: revision,
            configured_primary: effective.primary,
            effective,
            defaults,
            diagnostics,
            paused,
        }
    }
}

struct State {
    revision: u64,
    policy_revisions: [u64; 2],
    document: Document,
}

pub struct Settings {
    path: PathBuf,
    state: Mutex<State>,
}

impl Settings {
    pub fn load(path: PathBuf) -> Self {
        Self {
            state: Mutex::new(State {
                revision: 0,
                policy_revisions: [0; 2],
                document: Document::load(&path),
            }),
            path,
        }
    }

    pub fn view(&self, service: Service, store: &Store) -> SettingsView {
        let mut view = self.policy(service);
        if let Some(choice) = view.configured_primary {
            let problem = match store.find_saved(choice.service, choice.account_id) {
                Ok(Some(account)) if account.disabled => Some(DiagnosticCode::PrimaryDisabled),
                Ok(Some(_)) => None,
                _ => Some(DiagnosticCode::PrimaryMissing),
            };
            if let Some(code) = problem {
                view.effective.primary = None;
                view.diagnostics
                    .push(Diagnostic::new(Some(Field::Primary), code));
            }
        }
        view
    }

    pub fn policy(&self, service: Service) -> SettingsView {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut view = state.document.view(service, state.revision);
        view.policy_revision = state.policy_revisions[usize::from(service == Service::Claude)];
        view
    }

    pub fn update(
        &self,
        service: Service,
        revision: u64,
        change: Change,
        store: &Store,
    ) -> Result<(), Diagnostic> {
        use DiagnosticCode::*;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let error = |code| Diagnostic::new(None, code);
        if revision != state.revision {
            return Err(error(RevisionConflict));
        }
        let reset_service = matches!(change, Change::ResetService);
        let mut root = match &state.document {
            Document::Ready(root) => root.clone(),
            Document::Newer => return Err(error(NewerSchema)),
            Document::Damaged(Some(bytes)) if reset_service => {
                let mut root = serde_json::from_slice::<Value>(bytes).ok().filter(Value::is_object)
                    .unwrap_or_else(|| json!({"codex": null, "claude": null}));
                root["version"] = json!(VERSION);
                root
            }
            Document::Damaged(Some(_)) => return Err(error(DamagedFile)),
            Document::Damaged(None) => return Err(error(Unreadable)),
        };
        let services = root.as_object_mut().unwrap();
        let key = service_key(service);
        if reset_service {
            services.remove(key);
        } else {
            let fields = services
                .entry(key)
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| error(DamagedFile))?;
            edit_fields(service, fields, change, store)?;
        }
        let backup_bytes = match &state.document {
            Document::Damaged(Some(bytes)) => {
                if !matches!(Document::load(&self.path), Document::Damaged(Some(ref current)) if current == bytes) {
                    return Err(error(RevisionConflict));
                }
                Some(bytes.clone())
            }
            Document::Ready(previous) if reset_service && previous.get(key).is_some_and(|fields| !fields.is_object() && !fields.is_null()) => {
                Some(serde_json::to_vec_pretty(previous).map_err(|_| error(SaveFailed))?)
            }
            _ => None,
        };
        if let Some(bytes) = backup_bytes {
            let backup = self
                .path
                .with_file_name(format!("automation-damaged-{}.json", Uuid::new_v4()));
            write_atomic(&backup, &bytes).map_err(|_| error(SaveFailed))?;
        }
        let bytes = serde_json::to_vec_pretty(&root).map_err(|_| error(SaveFailed))?;
        if bytes.len() as u64 > MAX_BYTES || crate::claude::paths::reject_links(&self.path).is_err() {
            return Err(error(SaveFailed));
        }
        write_atomic(&self.path, &bytes).map_err(|_| error(SaveFailed))?;
        state.document = Document::Ready(root);
        state.revision += 1;
        state.policy_revisions[usize::from(service == Service::Claude)] = state.revision;
        Ok(())
    }
}

fn edit_fields(
    service: Service,
    fields: &mut Map<String, Value>,
    change: Change,
    store: &Store,
) -> Result<(), Diagnostic> {
    let get_field = |key: &str| {
        Field::parse(key).ok_or_else(|| Diagnostic::new(None, DiagnosticCode::UnknownSetting))
    };
    let invalid = |field| Diagnostic::new(Some(field), DiagnosticCode::InvalidValue);
    match change {
        Change::Set { key, value } => {
            let field = get_field(&key)?;
            let value = validate(service, field, &value).ok_or_else(|| invalid(field))?;
            if field == Field::Primary
                && let Some(choice) =
                    serde_json::from_value::<Option<AccountChoice>>(value.clone()).unwrap()
                && !store
                    .find_saved(service, choice.account_id)
                    .is_ok_and(|a| a.is_some())
            {
                return Err(Diagnostic::new(Some(field), DiagnosticCode::PrimaryMissing));
            }
            fields.insert(key, value);
        }
        Change::Reset { key } => {
            get_field(&key)?;
            fields.remove(&key);
        }
        Change::SetModel { ref name, .. } | Change::ResetModel { ref name } => {
            let field = Field::ModelThresholds;
            let name = model_name(name).ok_or_else(|| invalid(field))?;
            let key = field.key();
            let models = fields
                .entry(key)
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| invalid(field))?;
            models.retain(|key, _| model_name(key).as_deref() != Some(&name));
            if let Change::SetModel { threshold, .. } = change {
                if !threshold.is_finite() || !(1.0..=99.9).contains(&threshold) {
                    return Err(invalid(field));
                }
                models.insert(name, json!(threshold));
            }
        }
        Change::ResetService => unreachable!(),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Service::{Claude, Codex};
    use tempfile::TempDir;

    fn setup() -> (TempDir, PathBuf, Store) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("automation.json");
        let store = Store::new(dir.path().join("accounts"));
        (dir, path, store)
    }

    fn set(key: &str, value: Value) -> Change {
        Change::Set {
            key: key.into(),
            value,
        }
    }

    #[test]
    fn first_run_edit_reset_and_restart_keep_services_independent() {
        let (_dir, path, store) = setup();
        let settings = Settings::load(path.clone());
        let defaults = settings.policy(Codex);
        assert_eq!(defaults.effective, defaults.defaults);
        assert!(defaults.effective.auto_switch);
        assert_eq!(defaults.paused, Paused::default());
        assert!(!path.exists());
        let edits = [
            ("autoSwitch", json!(false)),
            ("strategy", json!("consume-first")),
            ("windows", json!("weekly")),
            ("models", json!({"mode":"named","name":" Fable , Sonnet "})),
            ("baseThreshold", json!(80)),
            ("weeklyFallback", json!(71)),
            ("fiveHourThreshold", json!(60)),
            ("weeklyThreshold", json!(70)),
            ("modelThresholds", json!({" Fable ":65})),
            ("cadenceSeconds", json!(15)),
            ("cooldownSeconds", json!(0)),
            ("hysteresis", json!(0)),
            ("failureCount", json!(5)),
            ("approachingThreshold", json!(82)),
            ("weeklyWarning", json!(true)),
            ("weeklyWarningHours", json!(12)),
            ("weeklyWarningUnused", json!(45)),
        ];
        for (revision, (key, value)) in edits.iter().enumerate() {
            settings
                .update(Codex, revision as u64, set(key, value.clone()), &store)
                .unwrap();
        }
        let policy = Settings::load(path.clone()).policy(Codex).effective;
        assert_eq!(policy.models, ModelSelection::Named("fable, sonnet".into()));
        assert!(ModelSelection::Named("Fable, , Sonnet".into()).normalized().is_none());
        assert_eq!(
            [
                policy.threshold("5h"),
                policy.threshold("weekly"),
                policy.threshold("fable"),
                policy.threshold("other")
            ],
            [60.0, 70.0, 65.0, 71.0]
        );
        assert_eq!(settings.policy(Claude).effective, Policy::default());
        for (key, _) in edits {
            settings
                .update(
                    Codex,
                    settings.policy(Codex).revision,
                    Change::Reset { key: key.into() },
                    &store,
                )
                .unwrap();
        }
        assert_eq!(
            Settings::load(path).policy(Codex).effective,
            Policy::default()
        );
    }

    #[test]
    fn legacy_auto_use_credit_is_ignored_without_diagnostics_and_saving_still_works() {
        let (_dir, path, store) = setup();
        for legacy in [true, false] {
            let raw = json!({"version":1,"codex":{"autoUseCredit":legacy,"autoSwitch":false},"claude":{"autoUseCredit":legacy}});
            fs::write(&path, raw.to_string()).unwrap();
            let settings = Settings::load(path.clone());
            for service in [Codex, Claude] {
                let view = settings.policy(service);
                assert!(view.diagnostics.is_empty());
                assert_eq!(view.paused, Paused::default());
            }
            assert!(!settings.policy(Codex).effective.auto_switch);
            settings.update(Codex, 0, set("baseThreshold", json!(85)), &store).unwrap();
            let reloaded = Settings::load(path.clone()).policy(Codex);
            assert_eq!(reloaded.effective.base_threshold, 85.0);
            assert!(!reloaded.effective.auto_switch);
            assert!(reloaded.diagnostics.is_empty());
            assert!(settings.update(Codex, 1, set("autoUseCredit", json!(true)), &store).is_err());
        }
    }

    #[test]
    fn malformed_fields_retain_valid_model_entries_and_unknown_data() {
        let (_dir, path, store) = setup();
        let raw = json!({"version":1,"codex":{
            "weeklyWarningHours":"invalid","autoSwitch":false,"futureKey":[1,2],
            "modelThresholds":{"Fable":70,"sonnet":"invalid"," Duplicate ":60,"duplicate":55}
        },"claude":{"cooldownSeconds":22},"futureRoot":true});
        fs::write(&path, raw.to_string()).unwrap();
        let settings = Settings::load(path.clone());
        let codex = settings.policy(Codex);
        assert_eq!(
            codex.effective.model_thresholds,
            BTreeMap::from([("fable".into(), 70.0)])
        );
        assert!(
            !codex.effective.auto_switch && codex.paused.switching && codex.paused.weekly_warning
        );
        assert_eq!(settings.policy(Claude).effective.cooldown_seconds, 22);
        settings
            .update(
                Codex,
                0,
                Change::ResetModel {
                    name: " DUPLICATE ".into(),
                },
                &store,
            )
            .unwrap();
        settings
            .update(
                Codex,
                1,
                Change::SetModel {
                    name: "Sonnet".into(),
                    threshold: 72.0,
                },
                &store,
            )
            .unwrap();
        let repaired = Settings::load(path.clone()).policy(Codex);
        assert!(!repaired.paused.switching && repaired.paused.weekly_warning);
        assert_eq!(
            repaired.effective.model_thresholds.get("sonnet"),
            Some(&72.0)
        );
        let persisted: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(persisted["codex"]["futureKey"], raw["codex"]["futureKey"]);
        assert_eq!(persisted["futureRoot"], raw["futureRoot"]);
        assert_eq!(persisted["claude"], raw["claude"]);
    }

    #[test]
    fn corrupt_reset_backs_up_bytes_and_keeps_other_service_paused() {
        let (dir, path, store) = setup();
        fs::write(&path, b"{bad").unwrap();
        let settings = Settings::load(path.clone());
        assert_eq!(settings.policy(Codex).effective, Policy::default());
        assert_eq!(settings.policy(Codex).paused, Paused::all());
        settings
            .update(Codex, 0, Change::ResetService, &store)
            .unwrap();
        assert_eq!(
            Settings::load(path.clone()).policy(Claude).paused,
            Paused::all()
        );
        assert_eq!(settings.policy(Codex).paused, Paused::default());
        assert!(fs::read_dir(dir.path()).unwrap().flatten().any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("automation-damaged-")
                && fs::read(e.path()).unwrap() == b"{bad"
        }));
        let newer = br#"{"version":2,"codex":{"future":true}}"#;
        fs::write(&path, newer).unwrap();
        let settings = Settings::load(path.clone());
        assert_eq!(
            settings
                .update(Codex, 0, Change::ResetService, &store)
                .unwrap_err()
                .code,
            DiagnosticCode::NewerSchema
        );
        assert_eq!(fs::read(path).unwrap(), newer);
    }

    #[test]
    fn validates_primary_service_and_retains_disabled_or_removed_reference() {
        let (dir, path, store) = setup();
        let fixture = dir.path().join("synthetic.json");
        fs::write(&fixture, b"{}").unwrap();
        let key = "test@fixture.invalid (plus)";
        store.save_codex(key, &fixture).unwrap();
        let choice = AccountChoice {
            service: Codex,
            account_id: store.metadata(Codex, key).unwrap().id,
        };
        let settings = Settings::load(path);
        assert_eq!(
            settings
                .update(Claude, 0, set("primary", json!(choice)), &store)
                .unwrap_err()
                .code,
            DiagnosticCode::InvalidValue
        );
        settings
            .update(Codex, 0, set("primary", json!(choice)), &store)
            .unwrap();
        assert_eq!(settings.view(Codex, &store).effective.primary, Some(choice));
        store.set_disabled(Codex, key, true).unwrap();
        let disabled = settings.view(Codex, &store);
        assert_eq!(disabled.configured_primary, Some(choice));
        assert_eq!(disabled.effective.primary, None);
        assert_eq!(
            disabled.diagnostics[0].code,
            DiagnosticCode::PrimaryDisabled
        );
        store.remove(Codex, key).unwrap();
        assert_eq!(
            settings.view(Codex, &store).diagnostics[0].code,
            DiagnosticCode::PrimaryMissing
        );
        settings
            .update(
                Codex,
                1,
                Change::Reset {
                    key: "primary".into(),
                },
                &store,
            )
            .unwrap();
        assert_eq!(settings.policy(Codex).configured_primary, None);
    }

    #[test]
    #[cfg(windows)]
    fn plan_two_accounts_credit_records_and_recovery_survive_first_automation_start() {
        use crate::claude::{accounts::tests::setup as claude_setup, credits::{self, CreditInput}};
        let (dir, path, _) = setup();
        let (claude, slot) = claude_setup(dir.path(), usize::MAX);
        let store = &claude.store;
        let fixture = dir.path().join("fixture.json");
        fs::write(&fixture, b"{}").unwrap();
        let codex_key = "codex@fixture.invalid (plus)";
        store.save_codex(codex_key, &fixture).unwrap();
        store.set_alias(Codex, codex_key, Some("Codex workspace")).unwrap();
        store.set_alias(Claude, &slot.key, Some("Claude workspace")).unwrap();
        for (service, key) in [(Codex, codex_key), (Claude, &slot.key)] {
            store.set_disabled(service, key, true).unwrap();
        }
        let codex = store.metadata(Codex, codex_key).unwrap();
        let claude = store.metadata(Claude, &slot.key).unwrap();
        let credit = credits::put(store, claude.id, CreditInput {
            id: None, kind: "session".into(), granted_at: Some(100),
            expires_at: Some(300), status: "available".into(),
        }).unwrap();
        fs::create_dir_all(store.root.join("recovery/unclaimed/fixture")).unwrap();
        let recovery = crate::recovery::list(store).unwrap();
        assert_eq!(recovery.len(), 1);

        let reopened = Store::new(store.root.clone());
        let settings = Settings::load(path.clone());
        for service in [Codex, Claude] {
            let view = settings.view(service, &reopened);
            assert_eq!(view.effective, view.defaults);
            assert!(view.effective.auto_switch);
            assert!(!view.effective.weekly_warning);
            assert_eq!(view.paused, Paused::default());
        }
        assert!(!path.exists());
        settings.update(Codex, 0, set("baseThreshold", json!(85)), &reopened).unwrap();
        assert_eq!(reopened.metadata(Codex, codex_key).unwrap(), codex);
        assert_eq!(reopened.metadata(Claude, &slot.key).unwrap(), claude);
        assert!(reopened.find_saved(Codex, codex.id).unwrap().unwrap().disabled);
        assert!(reopened.find_saved(Claude, claude.id).unwrap().unwrap().disabled);
        assert_eq!(credits::list(&reopened, claude.id, 150).unwrap(), vec![credit]);
        assert_eq!(crate::recovery::list(&reopened).unwrap(), recovery);
    }

    #[test]
    fn rejected_racing_or_failed_updates_leave_committed_revision_and_payload() {
        let (_dir, path, store) = setup();
        let settings = Settings::load(path.clone());
        for (key, value) in [
            ("cooldownSeconds", json!(86401)),
            ("baseThreshold", json!(39.9)),
            ("cadenceSeconds", json!(15.5)),
            ("modelThresholds", json!({"A":70," a ":80})),
        ] {
            assert_eq!(
                settings
                    .update(Codex, 0, set(key, value), &store)
                    .unwrap_err()
                    .code,
                DiagnosticCode::InvalidValue
            );
        }
        let secret_like_key = "unrecognized".repeat(1024);
        let diagnostic = settings
            .update(Codex, 0, set(&secret_like_key, json!(null)), &store)
            .unwrap_err();
        assert_eq!(diagnostic.code, DiagnosticCode::UnknownSetting);
        assert!(serde_json::to_string(&diagnostic).unwrap().len() < 250);
        let results = std::thread::scope(|tasks| {
            let left =
                tasks.spawn(|| settings.update(Codex, 0, set("baseThreshold", json!(80)), &store));
            let right =
                tasks.spawn(|| settings.update(Claude, 0, set("baseThreshold", json!(85)), &store));
            [left.join().unwrap(), right.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results.into_iter().find_map(Result::err).unwrap().code,
            DiagnosticCode::RevisionConflict
        );
        let before = settings.policy(Codex);
        let bytes = fs::read(&path).unwrap();
        let blocked = path.with_extension("directory");
        fs::rename(&path, &blocked).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(
            settings
                .update(Codex, 1, set("baseThreshold", json!(70)), &store)
                .unwrap_err()
                .code,
            DiagnosticCode::SaveFailed
        );
        assert_eq!(settings.policy(Codex), before);
        assert_eq!(fs::read(blocked).unwrap(), bytes);
    }
}
