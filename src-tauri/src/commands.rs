use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use futures::future::join_all;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Notify, oneshot};
use tokio::task::JoinHandle;

use crate::codex::accounts::{self, AppServerProbe, IdentityProbe};
use crate::account_order::{AccountOrder, Edit as OrderEdit, OrderIssue, OrderView, Placement};
use crate::automation::decision::{self, Decision, Input, ManualStrategy, Mode, Preview};
use crate::automation::lifecycle::{ActionError, AutoSwitch, Lifecycle, StrategyResult, index};
use crate::automation::notifications::Update as NotificationUpdate;
use crate::automation::redemption::Redemptions;
use crate::automation::settings::{Change, Diagnostic, Settings, SettingsView};
use crate::codex::rpc::{CODEX_NOT_FOUND, codex_on_path, spawn_error_text};
use crate::domain::Service;
use crate::journal::{Kind as JournalKind, Reason as JournalReason, Record as JournalRecord};
use crate::poller::{Poller, Snapshot};
use crate::store::{Store, copy_atomic, login_id, same_login};
use crate::claude::{accounts::ClaudeAccounts, login as claude_login};

const CLAUDE_LATER: &str = "Claude accounts arrive in the next version";

pub struct LoginRun {
    dir: PathBuf,
    cancel: oneshot::Sender<()>,
    done: oneshot::Receiver<()>,
    claude: Option<Arc<claude_login::Interaction>>,
}

pub struct LoginJob {
    child: Child,
    dir: PathBuf,
    readers: Vec<JoinHandle<()>>,
    cancel: oneshot::Receiver<()>,
    _done: oneshot::Sender<()>,
    _serial: tokio::sync::OwnedMutexGuard<()>,
    placement: Option<Placement>,
    enrollment_only: bool,
    claude: Option<Arc<claude_login::Interaction>>,
}

pub struct AppState {
    pub poller: Arc<Mutex<Poller>>,
    pub refresh: Arc<Notify>,
    pub store: Store,
    pub(crate) order: Arc<AccountOrder>,
    pub(crate) journal: Option<Arc<crate::journal::Journal>>,
    pub login: Mutex<Option<LoginRun>>,
    login_serial: Arc<Mutex<()>>,
    login_cancelling: AtomicBool,
    pub last: Arc<RwLock<Snapshot>>,
    pub shut_down: AtomicBool,
    pub(crate) quit_requested: AtomicBool,
    pub(crate) claude: Option<Arc<ClaudeAccounts>>,
    pub(crate) claude_poller: Option<Arc<Mutex<crate::claude::poller::ClaudePoller>>>,
    pub(crate) claude_refresh: Arc<Notify>,
    pub(crate) claude_manual: AtomicBool,
    pub(crate) lifecycle: Arc<Lifecycle>,
    pub(crate) redemptions: Arc<Redemptions>,
    pub(crate) notifications: Option<tokio::sync::mpsc::UnboundedSender<NotificationUpdate>>,
    automation_activity: RwLock<[Option<AutomationOutcome>; 2]>,
    pub(crate) closing: Arc<AtomicBool>,
    pub(crate) operations: tokio::sync::RwLock<()>,
    actions: [Mutex<()>; 2],
    shutdown_gate: Mutex<()>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum AutomationOutcome {
    Deferred { reason: ActionError },
}

#[derive(Clone, Serialize)]
pub(crate) struct AutomationActivity {
    service: Service,
    outcome: Option<AutomationOutcome>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginOutput {
    pub line: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginDone {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LoginEvent {
    Output(LoginOutput),
    Done(LoginDone),
    Progress(LoginProgress),
    ClaudePrompt(claude_login::Prompt),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginProgress { pub service: Service, pub phase: &'static str }

type Emit = Arc<dyn Fn(LoginEvent) + Send + Sync>;

#[tauri::command]
pub async fn get_automation_settings(
    state: State<'_, AppState>,
    settings: State<'_, Arc<Settings>>,
    service: Service,
) -> Result<SettingsView, ()> {
    let _permit = state.operation().map_err(|_| ())?;
    Ok(settings.view(service, &state.store))
}

#[tauri::command]
pub async fn update_automation_settings(
    state: State<'_, AppState>,
    settings: State<'_, Arc<Settings>>,
    service: Service,
    revision: u64,
    change: Change,
) -> Result<SettingsView, Diagnostic> {
    let _permit = state.operation().map_err(|_| Diagnostic::new(None, crate::automation::settings::DiagnosticCode::Busy))?;
    settings.update(service, revision, change, &state.store)?;
    match service {
        Service::Codex => state.refresh.notify_one(),
        Service::Claude => state.claude_refresh.notify_one(),
    }
    state.notify(NotificationUpdate::Recheck);
    Ok(settings.view(service, &state.store))
}

impl AppState {
    pub fn new(poller: Poller, store: Store) -> Self {
        Self::with_startup(poller, store, false)
    }

    pub(crate) fn with_startup(poller: Poller, store: Store, reset_pending: bool) -> Self {
        let lifecycle = Arc::new(Lifecycle::load(store.root.with_file_name("activations.json")));
        let redemptions = Arc::new(Redemptions::load(store.root.with_file_name("redemptions.json")));
        let order = Arc::new(if reset_pending { AccountOrder::empty(&store) } else { AccountOrder::load(&store) });
        AppState {
            poller: Arc::new(Mutex::new(poller)),
            refresh: Arc::new(Notify::new()),
            store,
            order,
            journal: None,
            login: Mutex::new(None),
            login_serial: Arc::new(Mutex::new(())),
            login_cancelling: AtomicBool::new(false),
            last: Arc::new(RwLock::new(Snapshot::default())),
            shut_down: AtomicBool::new(reset_pending),
            quit_requested: AtomicBool::new(false),
            claude: None,
            claude_poller: None,
            claude_refresh: Arc::new(Notify::new()),
            claude_manual: AtomicBool::new(false),
            lifecycle,
            redemptions,
            notifications: None,
            automation_activity: Default::default(),
            closing: Arc::new(AtomicBool::new(reset_pending)),
            operations: Default::default(),
            actions: Default::default(),
            shutdown_gate: Mutex::new(()),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.last.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn operation(&self) -> Result<tokio::sync::RwLockReadGuard<'_, ()>, ActionError> {
        let permit = self.operations.try_read().map_err(|_| ActionError::Busy)?;
        if self.closing.load(Ordering::SeqCst) { return Err(ActionError::Busy); }
        Ok(permit)
    }

    pub(crate) fn report_automation(&self, handle: &AppHandle, service: Service, outcome: Option<AutomationOutcome>) {
        self.automation_activity.write().unwrap_or_else(|e| e.into_inner())[index(service)] = outcome;
        let _ = handle.emit("automation-activity", AutomationActivity { service, outcome });
    }

    fn active_key(&self, service:Service) -> String {
        self.snapshot().accounts.into_iter().find(|a| a.active && a.service==service).map(|a| a.key).unwrap_or_default()
    }
    pub(crate) fn refresh_all(&self) {
        self.refresh.notify_one();
        self.claude_refresh.notify_one();
        self.notify(NotificationUpdate::Recheck);
    }
    pub(crate) fn refresh_manual(&self) {
        self.claude_manual.store(true, Ordering::SeqCst);
        self.refresh_all();
    }
    fn claude_accounts(&self)->Result<Arc<ClaudeAccounts>,String> {self.claude.clone().ok_or_else(||"Claude provider unavailable on this platform".into())}

    pub(crate) fn wake(&self, service: Service) -> &Notify {
        match service {
            Service::Codex => &self.refresh,
            Service::Claude => &self.claude_refresh,
        }
    }

    pub(crate) fn notify(&self, update: NotificationUpdate) {
        if let Some(sender) = &self.notifications {
            let _ = sender.send(update);
        }
    }

    fn invalidate(&self, service: Service) {
        self.last.write().unwrap_or_else(|e| e.into_inner()).observations.retain(|o| o.service != service);
        self.wake(service).notify_one();
    }

    fn activated(&self, service: Service) -> i64 {
        let now = crate::poller::unix_now();
        self.lifecycle.activated(service, now);
        self.invalidate(service);
        now
    }
}

fn codex_only(service: Service) -> Result<(), String> {
    if service == Service::Claude { Err(CLAUDE_LATER.into()) } else { Ok(()) }
}

async fn locked<T, E: ToString>(st: &AppState, act: impl AsyncFnOnce(&mut Poller) -> Result<T, E>) -> Result<T, String> {
    let mut p = st.poller.lock().await;
    if st.closing.load(Ordering::SeqCst) {
        return Err("Account operation busy; retry".into());
    }
    let r = act(&mut p).await;
    st.invalidate(Service::Codex);
    drop(p);
    st.refresh_all();
    r.map_err(|e| e.to_string())
}

async fn stop_outgoing(store: &Store, p: &mut Poller) {
    if let Some(Some(k)) = p.live_key()
        && let Some(a) = store.codex_slot_for(&k, p.live_home())
    {
        p.stop_key(&a.key).await;
    }
}

fn codex_operation_error(error:accounts::SwitchError)->String {
    match error {
        accounts::SwitchError::UnknownAccount(key)=>format!("no saved Codex login for {key}"),
        accounts::SwitchError::Probe(_)=>"could not check which Codex account is signed in".into(),
        accounts::SwitchError::NotLoggedIn=>"Codex is not signed in".into(),
        accounts::SwitchError::AlreadySaved=>OrderIssue::AlreadySaved.to_string(),
        accounts::SwitchError::IdentityMismatch {..}=>"Codex login identity could not be confirmed; recovery may be required".into(),
        accounts::SwitchError::Io(_)=>"action.unavailable".into(),
        accounts::SwitchError::Preflight(reason)=>match reason {
            ActionError::Busy => "action.busy",
            ActionError::Superseded => "action.superseded",
            ActionError::UnsafeSession => "action.unsafeSession",
            ActionError::RecoveryRequired => "action.recoveryRequired",
            ActionError::VerificationFailed => "action.verificationFailed",
            ActionError::Unavailable => "action.unavailable",
            ActionError::InvalidModels => "action.invalidModels",
        }.into(),
    }
}

pub async fn switch_codex(st: &AppState, probe: &impl IdentityProbe, live_home: &Path, service: Service, key: &str) -> Result<(), String> {
    codex_only(service)?;
    locked(st, async |p: &mut Poller| {
        stop_outgoing(&st.store, p).await;
        p.shutdown_for_switch(key).await;
        accounts::switch_to_in(&st.store, probe, live_home, key).await.map_err(codex_operation_error)
    })
    .await
}

#[tauri::command]
pub(crate) async fn preview_automation(
    state: State<'_, AppState>,
    settings: State<'_, Arc<Settings>>,
    service: Service,
) -> Result<Preview, ()> {
    let snapshot = state.snapshot();
    let order = state.order.view();
    Ok(decision::preview_ordered(&Input {
        service,
        snapshot: &snapshot,
        settings: &settings.policy(service),
        engine: &state.lifecycle.state(service),
        now: crate::poller::unix_now(),
        mode: Mode::Automatic,
    }, Some(order.positions(service))))
}

#[tauri::command]
pub(crate) async fn switch_strategy(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: State<'_, Arc<Settings>>,
    service: Service,
    strategy: ManualStrategy,
    models: Option<crate::automation::settings::ModelSelection>,
) -> Result<StrategyResult, ActionError> {
    let _permit = state.operation()?;
    let models = match (strategy, models) {
        (ManualStrategy::Next, _) | (_, None) => None,
        (_, Some(models)) => Some(models.normalized().ok_or(ActionError::InvalidModels)?),
    };
    let snapshot = state.snapshot();
    let previous_order = state.order.view();
    let result = run_strategy(&state, settings.inner().clone(), &snapshot, service, Mode::Manual { strategy, models: models.as_ref() }, &AppServerProbe).await;
    let order = state.order.view();
    if order != previous_order { let _ = app.emit("account-order", order); }
    let (result, _) = result?;
    if result.changed {
        report_switch(&app, service);
    }
    Ok(result)
}

pub(crate) fn report_switch(app: &AppHandle, service: Service) {
    if service == Service::Codex {
        let _ = app.emit("codex-restart-required", ());
    }
}

pub(crate) async fn run_strategy(
    st: &AppState,
    settings: Arc<Settings>,
    snapshot: &Snapshot,
    service: Service,
    mode: Mode<'_>,
    probe: &impl IdentityProbe,
) -> Result<(StrategyResult, Option<AutoSwitch>), ActionError> {
    let order = st.order.view();
    let rotation_revision = matches!(mode, Mode::Manual { strategy: ManualStrategy::Next | ManualStrategy::NextAvailable, .. })
        .then(|| order.positions_revision(service));
    let decision = decide_with_order(st, &settings, snapshot, service, mode, &order);
    execute_strategy(st, settings, snapshot, service, mode, decision, rotation_revision, probe).await
}

pub(crate) fn strategy_decision(st: &AppState, settings: &Settings, snapshot: &Snapshot, service: Service, mode: Mode<'_>) -> Decision {
    decide_with_order(st, settings, snapshot, service, mode, &st.order.view())
}

fn decide_with_order(st: &AppState, settings: &Settings, snapshot: &Snapshot, service: Service, mode: Mode<'_>, order: &OrderView) -> Decision {
    let now = crate::poller::unix_now();
    decision::decide_ordered(&Input {
        service, snapshot, settings: &settings.policy(service),
        engine: &st.lifecycle.state(service), now, mode,
    }, Some(order.positions(service)))
}

fn switch_trigger(detail: &decision::SwitchReason) -> Option<crate::journal::SwitchTrigger> {
    let (decision::SwitchReason::OrderMove { departure: Some(departure) }
        | decision::SwitchReason::ActiveIneligible { departure }) = detail else { return None };
    match departure {
        decision::Departure::Quota { gate: crate::automation::observation::QuotaGate::Window { kind, threshold, used }, .. } => {
            Some(crate::journal::SwitchTrigger { window: crate::journal::Window::from_kind(kind).to_kind(), used: *used, threshold: *threshold })
        }
        _ => None,
    }
}

pub(crate) async fn execute_strategy(
    st: &AppState,
    settings: Arc<Settings>,
    snapshot: &Snapshot,
    service: Service,
    mode: Mode<'_>,
    decision: Decision,
    rotation_revision: Option<u64>,
    probe: &impl IdentityProbe,
) -> Result<(StrategyResult, Option<AutoSwitch>), ActionError> {
    let Decision::Switch { ref target, ref detail } = decision else {
        if matches!(mode, Mode::Manual { .. }) && let Some(journal) = &st.journal {
            journal.record(JournalRecord::new(crate::poller::unix_now(), Some(service), None,
                JournalKind::Diagnostic { refused: matches!(decision, Decision::Defer { .. }) }));
        }
        return Ok((StrategyResult { decision, changed: false }, None));
    };
    let reason = match detail {
        decision::SwitchReason::Manual { .. } => JournalReason::Strategy,
        decision::SwitchReason::PrimaryReturn { .. } => JournalReason::PrimaryReturn,
        decision::SwitchReason::ActiveIneligible { .. } | decision::SwitchReason::OrderMove { .. } => JournalReason::Automatic,
    };
    let trigger = switch_trigger(detail);
    let history = st.journal.as_ref().map(|journal| journal.switch_triggered(service, reason, trigger));
    let observed = snapshot.observations.iter().find(|o| o.service == service)
        .cloned().ok_or(ActionError::Superseded)?;
    let _action = st.actions[index(service)].try_lock().map_err(|_| ActionError::Busy)?;
    let order = st.order.clone();
    let order_view = order.view();
    let rotation_order = order_view.positions(service).clone();
    let rotation_revision = rotation_revision.unwrap_or(order_view.positions_revision(service));
    let last = st.last.clone();
    let closing = st.closing.clone();
    let login_serial = st.login_serial.clone();
    let lifecycle = st.lifecycle.clone();
    let expected = decision.clone();
    let mode = match mode {
        Mode::Automatic => None,
        Mode::Manual { strategy, models } => Some((strategy, models.cloned())),
    };
    let automatic = mode.is_none();
    let check = move || {
        if closing.load(Ordering::SeqCst) || login_serial.try_lock().is_err() {
            return Err(ActionError::Busy);
        }
        let policy = settings.policy(service);
        let latest = last.read().unwrap_or_else(|e| e.into_inner());
        let mode = mode.as_ref().map_or(Mode::Automatic, |(strategy, models)| Mode::Manual {
            strategy: *strategy, models: models.as_ref(),
        });
        if !latest.observations.contains(&observed)
            || order.view().positions_revision(service) != rotation_revision
            || decision::decide_ordered(&Input {
                service, snapshot: &latest, settings: &policy, engine: &lifecycle.state(service),
                now: crate::poller::unix_now(), mode,
            }, Some(&rotation_order)) != expected
        {
            return Err(ActionError::Superseded);
        }
        Ok(())
    };
    let initial = snapshot.observations.iter().find(|o| o.service == service).ok_or(ActionError::Superseded)?;
    let result = match service {
        Service::Codex => {
            let mut poller = st.poller.try_lock().map_err(|_| ActionError::Busy)?;
            poller.strategy_switch(probe, initial, target.account_id, history.as_deref(), check).await
                .map(|changed| (changed, changed.then(|| st.activated(service))))
        }
        Service::Claude => {
            check()?;
            let worker = st.claude_poller.as_ref().ok_or(ActionError::Unavailable)?;
            let poller = worker.try_lock().map_err(|_| ActionError::Busy)?;
            poller.strategy_switch(initial, target.account_id, history.clone(), move || check().is_ok()).await
                .map(|changed| (changed, changed.then(|| st.activated(service))))
        }
    };
    if !matches!(result, Ok((true, _))) && let Some(history) = &history {
        history.unsuccessful(result.is_err(), result == Err(ActionError::RecoveryRequired));
    }
    st.order.enrolled(&st.store, service, None);
    let (changed, at) = result?;
    Ok(strategy_result(decision, changed, at, automatic))
}

#[tauri::command]
pub(crate) fn get_account_order(state: State<'_, AppState>) -> OrderView {
    state.order.view()
}

#[tauri::command]
pub(crate) fn update_account_order(
    app: AppHandle,
    state: State<'_, AppState>,
    revision: u64,
    edit: OrderEdit,
) -> Result<OrderView, OrderIssue> {
    let _permit = state.operation().map_err(|_| OrderIssue::Busy)?;
    let _action = match edit.service() {
        Some(service) => Some(state.actions[index(service)].try_lock().map_err(|_| OrderIssue::Busy)?),
        None => None,
    };
    if state.closing.load(Ordering::SeqCst) { return Err(OrderIssue::Busy); }
    let view = state.order.edit(&state.store, revision, edit)?;
    let _ = app.emit("account-order", &view);
    Ok(view)
}

fn strategy_result(decision: Decision, changed: bool, at: Option<i64>, automatic: bool) -> (StrategyResult, Option<AutoSwitch>) {
    let event = match (&decision, at, automatic) {
        (Decision::Switch { target, .. }, Some(at), true) => Some(AutoSwitch { id: uuid::Uuid::new_v4(), target: target.clone(), at }),
        _ => None,
    };
    (StrategyResult { decision, changed }, event)
}

pub async fn save_codex_live(st: &AppState, probe: &impl IdentityProbe, live_home: &Path, service: Service) -> Result<String, String> {
    enroll_codex_live(st, probe, live_home, service, false).await
}

async fn enroll_codex_live(st: &AppState, probe: &impl IdentityProbe, live_home: &Path, service: Service, new_only: bool) -> Result<String, String> {
    codex_only(service)?;
    let current = st.active_key(Service::Codex);
    locked(st, async |p: &mut Poller| {
        stop_outgoing(&st.store, p).await;
        p.shutdown_for_switch(&current).await;
        accounts::enroll_live_in(&st.store, probe, live_home, new_only).await.map_err(codex_operation_error)
    })
    .await
}

pub async fn toggle_disabled(st: &AppState, service: Service, key: &str, on: bool) -> Result<(), String> {
    if service == Service::Claude {
        st.claude_accounts()?.set_disabled(key.to_owned(), on).await.map_err(|e| e.to_string())?;
        st.invalidate(service);
        st.notify(NotificationUpdate::Recheck);
        return Ok(());
    }
    locked(st, async |_: &mut Poller| st.store.set_disabled(service, key, on)).await
}

pub async fn remove(st: &AppState, service: Service, key: &str) -> Result<(), String> {
    if service == Service::Claude {
        st.claude_accounts()?.remove(key.to_owned()).await.map_err(|e| e.to_string())?;
        st.invalidate(service);
        st.notify(NotificationUpdate::Recheck);
        return Ok(());
    }
    locked(st, async |p: &mut Poller| {
        if service == Service::Codex {
            p.stop_key(key).await;
        }
        st.store.remove(service, key)
    })
    .await
}

fn plain_login_line(line: &str) -> String {
    let mut plain=String::new();let mut chars=line.chars();
    while let Some(c)=chars.next() {
        if c=='\u{1b}' {if chars.next()==Some('[') {for c in chars.by_ref() {if c.is_ascii_alphabetic() {break;}}}} else {plain.push(c);}
    }
    plain
}

fn login_line(line:&str)->Option<String> {
    let plain = plain_login_line(line);
    let line=plain.trim();
    if matches!(line,"Starting device code sign-in"|"Waiting for sign-in...") {return Some(line.into());}
    if line.split_whitespace().any(|word|word=="https://auth.openai.com/codex/device") {return Some("Open https://auth.openai.com/codex/device in your browser".into());}
    let code=line.strip_prefix("Enter this one-time code: ").unwrap_or(line);
    if code.len()==10 && code.as_bytes()[4]==b'-' && code.bytes().enumerate().all(|(i,c)| i==4 || c.is_ascii_uppercase() || c.is_ascii_digit()) {return Some(format!("Enter this one-time code: {code}"));}
    None
}

fn pipe_lines(
    mut r: impl AsyncRead + Unpin + Send + 'static,
    claude: Option<Arc<claude_login::Interaction>>,
    emit: Emit,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let report = |line: &[u8], partial: bool| {
            let Ok(line) = std::str::from_utf8(line) else { return false };
            if let Some(claude) = &claude {
                let plain = plain_login_line(line);
                if (!partial || !plain.contains("https://")) && let Some(prompt) = claude.observe(&plain) {
                    emit(LoginEvent::ClaudePrompt(prompt));
                    return true;
                }
            } else if let Some(line) = login_line(line) {
                emit(LoginEvent::Output(LoginOutput { line }));
            }
            false
        };
        let mut buffer=[0u8;1024];let mut line=Vec::new();let mut oversized=false;
        while let Ok(n)=r.read(&mut buffer).await {
            if n==0 {break;}
            for byte in &buffer[..n] {
                if matches!(byte, b'\n' | b'\r') {
                    if !oversized { report(&line, false); }
                    line.clear();oversized=false;
                } else if !oversized {
                    if line.len()>=4096 {line.clear();oversized=true;} else {line.push(*byte);}
                }
            }
            if claude.is_some() && !oversized && report(&line, true) { line.clear(); }
        }
        if !oversized { report(&line, false); }
    })
}

async fn remove_home(dir: &Path) {
    for _ in 0..10 {
        match std::fs::remove_dir_all(dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => tokio::time::sleep(Duration::from_millis(200)).await,
            _ => return,
        }
    }
}

async fn kill(child: &mut Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let _ = tokio::task::spawn_blocking(move || crate::codex::rpc::kill_tree(pid)).await;
    }
    let _ = child.kill().await;
}

fn failed(error: String) -> LoginDone {
    LoginDone { ok: false, key: None, error: Some(error) }
}

async fn begin_login(st: &AppState, dir: PathBuf, mut cmd: Command, emit: &Emit) -> Result<LoginJob, String> {
    begin_login_for(st, dir, &mut cmd, emit, Service::Codex).await
}

async fn begin_login_for(st: &AppState, dir: PathBuf, cmd: &mut Command, emit: &Emit, service: Service) -> Result<LoginJob, String> {
    let _action = st.actions[index(service)].try_lock().map_err(|_| "Account operation busy; retry")?;
    if st.closing.load(Ordering::SeqCst) {
        return Err("Account operation busy; retry".into());
    }
    let serial=st.login_serial.clone().try_lock_owned().map_err(|_|"a sign-in is already running".to_string())?;
    let mut slot = st.login.lock().await;
    if slot.is_some() || st.login_cancelling.load(Ordering::SeqCst) {
        return Err("a sign-in is already running".into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if service == Service::Claude {
        use std::process::Stdio;
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let mut child = match cmd.kill_on_drop(true).spawn() {
        Ok(c) => c,
        Err(e) => {
            remove_home(&dir).await;
            return Err(if service == Service::Claude { if e.kind() == io::ErrorKind::NotFound { "Claude Code not found".into() } else { "Could not start Claude sign-in".into() } } else { spawn_error_text(&e) });
        }
    };
    let claude = (service == Service::Claude).then(|| Arc::new(claude_login::Interaction::new(child.stdin.take())));
    let (cancel_tx, cancel) = oneshot::channel();
    let (done_tx, done) = oneshot::channel();
    *slot = Some(LoginRun { dir: dir.clone(), cancel: cancel_tx, done, claude: claude.clone() });
    if claude.is_some() { emit(LoginEvent::Progress(LoginProgress { service, phase: "waiting_for_browser" })); }
    let mut readers = Vec::new();
    if let Some(o) = child.stdout.take() {
        readers.push(pipe_lines(o, claude.clone(), emit.clone()));
    }
    if let Some(e) = child.stderr.take() {
        readers.push(pipe_lines(e, claude.clone(), emit.clone()));
    }
    Ok(LoginJob { child, dir, readers, cancel, _done: done_tx, _serial: serial, placement: None, enrollment_only: false, claude })
}

fn record_enrollment(state: &AppState, service: Service, id: Option<uuid::Uuid>, placement: Option<Placement>) {
    state.order.enrolled(&state.store, service, id.zip(placement));
}

async fn finish_claude_login(st: &AppState, accounts: &Arc<ClaudeAccounts>, mut job: LoginJob, alias: Option<String>, emit: &Emit) {
    let prompt_timeout = async {
        if let Some(claude) = &job.claude {
            if let Err(error) = claude.wait_for_prompt(Duration::from_secs(20)).await { return error; }
        }
        std::future::pending::<&'static str>().await
    };
    let exit = tokio::select! {
        s = job.child.wait() => Ok(Some(s)),
        _ = &mut job.cancel => Ok(None),
        error = prompt_timeout => Err(error),
    };
    let done = match exit {
        Err(error) => { kill(&mut job.child).await; Some(failed(error.into())) },
        Ok(None) => { kill(&mut job.child).await; None },
        Ok(Some(Ok(status))) if status.success() => {
            emit(LoginEvent::Progress(LoginProgress { service: Service::Claude, phase: "verifying" }));
            let result = async {
                let paths = crate::claude::paths::ClaudePaths::resolve(&job.dir, Some(&job.dir.join("config")), Some(&job.dir.join("secure")))
                    .map_err(|_| "Claude isolated profile unavailable".to_string())?;
                let verified = claude_login::verify(accounts, &paths).await.map_err(|e| e.to_string())?;
                let _action = st.actions[index(Service::Claude)].lock().await;
                if let Some(placement) = job.placement {
                    st.order.validate_placement(Service::Claude, placement).map_err(|e| e.to_string())?;
                }
                let key = claude_login::enroll(accounts, &paths, alias.as_deref(), job.enrollment_only, verified).await.map_err(|e| e.to_string())?;
                let id = accounts.store.metadata(Service::Claude, &key).ok().map(|metadata| metadata.id);
                record_enrollment(st, Service::Claude, id, job.placement);
                Ok(key)
            };
            tokio::select! {
                r=result=>Some(match r { Ok(key)=>LoginDone {ok:true,key:Some(key),error:None}, Err(e)=>failed(e) }),
                _=&mut job.cancel=>None,
            }
        },
        Ok(Some(_))=>Some(failed("Claude sign-in failed".into())),
    };
    for reader in job.readers.drain(..) { reader.abort(); let _=reader.await; }
    remove_home(&job.dir).await;
    let mut slot=st.login.lock().await;
    if slot.as_ref().is_some_and(|r| r.dir==job.dir) { *slot=None; }
    drop(slot);
    if let Some(done)=done { let ok=done.ok; emit(LoginEvent::Done(done)); if ok {st.refresh_all();} }
}

#[cfg(test)]
async fn finish_login(st: &AppState, probe: &impl IdentityProbe, job: LoginJob, emit: &Emit) {
    finish_login_with_alias(st,probe,job,emit,None).await;
}

async fn finish_login_with_alias(st: &AppState, probe: &impl IdentityProbe, mut job: LoginJob, emit: &Emit, alias: Option<String>) {
    let exit = tokio::select! {
        s = job.child.wait() => Some(s),
        _ = &mut job.cancel => None,
    };
    let Some(exit) = exit else {
        kill(&mut job.child).await;
        remove_home(&job.dir).await;
        return;
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), join_all(job.readers.drain(..))).await;
    let probed = match exit {
        Ok(s) if s.success() => {
            let r = tokio::select! {
                r = probe.identity(&job.dir) => Some(r),
                _ = &mut job.cancel => None,
            };
            let Some(r) = r else {
                remove_home(&job.dir).await;
                return;
            };
            Ok(r)
        }
        Ok(s) => Err(format!("codex login failed ({s})")),
        Err(_) => Err("Codex sign-in failed".into()),
    };
    let mut slot = st.login.lock().await;
    if slot.as_ref().is_none_or(|r| r.dir != job.dir) {
        drop(slot);
        remove_home(&job.dir).await;
        return;
    }
    let done = match probed {
        Ok(Ok(Some(key))) => {
            let _action = st.actions[index(Service::Codex)].lock().await;
            let placement = job.placement.map_or(Ok(()), |value| st.order.validate_placement(Service::Codex, value));
            if let Err(issue) = placement {
                remove_home(&job.dir).await;
                *slot = None;
                drop(slot);
                emit(LoginEvent::Done(failed(issue.to_string())));
                return;
            }
            let mut p = st.poller.lock().await;
            let live_key = match p.live_key() {
                Some(k) => k,
                None => probe.identity(p.live_home()).await.ok().flatten(),
            };
            let live_home = p.live_home().to_path_buf();
            let same = live_key
                .as_deref()
                .is_some_and(|lk| same_login(&key, login_id(&job.dir, &key).as_ref(), lk, login_id(&live_home, lk).as_ref()));
            if let Some(a) = st.store.codex_slot_for(&key, &job.dir) {
                p.stop_key(&a.key).await;
            }
            let r = st.store.enroll_codex(&key, &job.dir, alias.as_deref(), job.enrollment_only).and_then(|dir| {
                if same && !job.enrollment_only { copy_atomic(&job.dir.join("auth.json"), &live_home.join("auth.json"))?; }
                Ok(dir)
            });
            if same && r.is_ok() {
                p.reset_live().await;
            }
            drop(p);
            match r {
                Ok(dir) => {
                    let id = crate::account_metadata::load(&dir).ok().map(|metadata| metadata.id);
                    record_enrollment(st, Service::Codex, id, job.placement);
                    LoginDone { ok: true, key: Some(key), error: None }
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && job.enrollment_only => failed(OrderIssue::AlreadySaved.to_string()),
                Err(_) => failed("could not save the login".into()),
            }
        }
        Ok(Ok(None)) => failed("Codex is not signed in".into()),
        Ok(Err(_)) => failed("could not check which Codex account is signed in".into()),
        Err(e) => failed(e),
    };
    remove_home(&job.dir).await;
    *slot = None;
    drop(slot);
    let ok = done.ok;
    emit(LoginEvent::Done(done));
    if ok {
        st.refresh.notify_one();
    }
}

async fn cancel_login(st: &AppState, emit: &Emit) -> Result<(), String> {
    if st.login_cancelling.swap(true,Ordering::SeqCst) {return Ok(());}
    struct Cancelling<'a>(&'a AtomicBool);
    impl Drop for Cancelling<'_> {fn drop(&mut self) {self.0.store(false,Ordering::SeqCst);}}
    let _cancelling=Cancelling(&st.login_cancelling);
    let Some(run) = st.login.lock().await.take() else {
        return Ok(());
    };
    let _ = run.cancel.send(());
    if tokio::time::timeout(Duration::from_secs(10), run.done).await.is_err() {return Err("Sign-in cancellation is still in progress".into());}
    remove_home(&run.dir).await;
    emit(LoginEvent::Done(failed("cancelled".into())));
    Ok(())
}

pub async fn shutdown(st: &AppState) -> bool {
    let _shutdown = st.shutdown_gate.lock().await;
    if st.shut_down.load(Ordering::SeqCst) {
        return true;
    }
    st.closing.store(true, Ordering::SeqCst);
    if let Some(claude) = &st.claude {
        claude.coordinator.closed.store(true, Ordering::SeqCst);
        claude.coordinator.revision.fetch_add(1, Ordering::SeqCst);
    }
    st.refresh_all();
    let done = tokio::time::timeout(Duration::from_secs(5), async {
        let _codex_action = st.actions[index(Service::Codex)].lock().await;
        let _claude_action = st.actions[index(Service::Claude)].lock().await;
        let mut p = st.poller.lock().await;
        p.shutdown_all().await;
        if let Some(claude)=st.claude.as_ref() {
            let _gate=claude.coordinator.gate.clone().lock_owned().await;
            if !claude.coordinator.flush_memory().await {return false;}
        }
        true
    })
    .await
    .unwrap_or(false);
    if !done {
        if !st.quit_requested.load(Ordering::SeqCst) && !st.shut_down.load(Ordering::SeqCst) {
            if let Some(claude)=&st.claude {claude.coordinator.closed.store(false,Ordering::SeqCst);claude.coordinator.revision.fetch_add(1,Ordering::SeqCst);}
            st.closing.store(false, Ordering::SeqCst);
            st.refresh_all();
        }
        return false;
    }
    st.shut_down.store(true, Ordering::SeqCst);
    st.refresh_all();
    let quiet: Emit = Arc::new(|_| {});
    let _ = tokio::time::timeout(Duration::from_secs(2), cancel_login(st, &quiet)).await;
    if let Some(journal) = st.journal.clone() {
        let _ = tokio::task::spawn_blocking(move || journal.close()).await;
    }
    true
}

pub(crate) async fn quiesce_for_reset(st: &AppState) -> Result<(), crate::local_reset::Issue> {
    use crate::local_reset::Issue;
    tokio::time::timeout(Duration::from_secs(12), async {
        if let Some(claude) = &st.claude {
            let _gate = claude.coordinator.gate.lock().await;
            if claude.coordinator.has_pending_successor().await { return Err(Issue::RecoveryRequired); }
        }
        let quiet: Emit = Arc::new(|_| {});
        cancel_login(st, &quiet).await.map_err(|_| Issue::Busy)?;
        let _login = st.login_serial.lock().await;
        st.poller.lock().await.shutdown_all().await;
        Ok(())
    }).await.map_err(|_| Issue::Busy)?
}

fn emitter(app: &AppHandle) -> Emit {
    let app = app.clone();
    Arc::new(move |ev| {
        let _ = match ev {
            LoginEvent::Output(p) => app.emit("login-output", p),
            LoginEvent::Done(p) => {
                let state = app.state::<AppState>();
                let _ = app.emit("account-order", state.order.view());
                app.emit("login-done", p)
            }
            LoginEvent::Progress(p) => app.emit("login-progress", p),
            LoginEvent::ClaudePrompt(prompt) => {
                if let claude_login::Prompt::Browser { url } = &prompt {
                    let app = app.clone();
                    let url = url.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        let _ = app.opener().open_url(url, None::<&str>);
                    });
                }
                app.emit_to("main", "claude-login-prompt", prompt)
            }
        };
    })
}

#[tauri::command]
pub async fn get_snapshot(state: State<'_, AppState>) -> Result<Snapshot, String> {
    Ok(state.snapshot())
}

#[tauri::command]
pub(crate) fn get_journal_health(state: State<'_, AppState>) -> crate::journal::Health {
    state.journal.as_ref().map_or(crate::journal::Health::Unavailable, |journal| journal.health())
}

#[tauri::command]
pub(crate) async fn get_account_history(
    state: State<'_, AppState>,
    settings: State<'_, Arc<Settings>>,
    service: Service,
    id: uuid::Uuid,
    range: crate::journal::analytics::Range,
    window: Option<crate::journal::Window>,
) -> Result<crate::journal::analytics::History, crate::journal::Health> {
    let _permit = state.operation().map_err(|_| crate::journal::Health::Unavailable)?;
    use crate::journal::Health;
    let journal = state.journal.clone().ok_or(Health::Unavailable)?;
    if !state.snapshot().accounts.iter().any(|account| {
        account.service == service && account.saved
            && account.provider.as_ref().and_then(|p| p.id.as_deref())
                .and_then(|saved| uuid::Uuid::parse_str(saved).ok()) == Some(id)
    }) {
        return Err(Health::Unavailable);
    }
    let policy = settings.policy(service);
    tokio::task::spawn_blocking(move || {
        journal.history(service, id, range, window, &policy.effective, policy.paused.switching)
    }).await.map_err(|_| Health::Unavailable)?
}

#[tauri::command]
pub(crate) async fn get_accounts_history(
    state: State<'_, AppState>,
    settings: State<'_, Arc<Settings>>,
    service: Service,
    ids: Vec<uuid::Uuid>,
    range: crate::journal::analytics::Range,
    window: Option<crate::journal::Window>,
) -> Result<Vec<(uuid::Uuid, Result<crate::journal::analytics::History, crate::journal::Health>)>, crate::journal::Health> {
    let _permit = state.operation().map_err(|_| crate::journal::Health::Unavailable)?;
    use crate::journal::Health;
    let journal = state.journal.clone().ok_or(Health::Unavailable)?;
    let saved: std::collections::HashSet<uuid::Uuid> = state.snapshot().accounts.iter()
        .filter(|account| account.service == service && account.saved)
        .filter_map(|account| account.provider.as_ref().and_then(|p| p.id.as_deref()).and_then(|id| uuid::Uuid::parse_str(id).ok()))
        .collect();
    let policy = settings.policy(service);
    tokio::task::spawn_blocking(move || {
        journal.histories(service, &ids, |id| saved.contains(&id), range, window, &policy.effective, policy.paused.switching)
    }).await.map_err(|_| Health::Unavailable)
}

#[tauri::command]
pub(crate) async fn get_switch_journal(
    state: State<'_, AppState>,
    cursor: Option<crate::journal::Cursor>,
    until: Option<i64>,
    automatic_only: Option<bool>,
) -> Result<(i64, crate::journal::Page), crate::journal::Health> {
    let _permit = state.operation().map_err(|_| crate::journal::Health::Unavailable)?;
    use crate::journal::Health;
    let journal = state.journal.clone().ok_or(Health::Unavailable)?;
    tokio::task::spawn_blocking(move || journal.switches(cursor, until, automatic_only.unwrap_or(false))).await.map_err(|_| Health::Unavailable)?
}

#[tauri::command]
pub(crate) async fn query_journal(state: State<'_, AppState>, query: crate::journal::Query) -> Result<crate::journal::Page, crate::journal::Health> {
    let _permit = state.operation().map_err(|_| crate::journal::Health::Unavailable)?;
    use crate::journal::Health;
    let journal = state.journal.clone().ok_or(Health::Unavailable)?;
    tokio::task::spawn_blocking(move || journal.query(query)).await.map_err(|_| Health::Unavailable)?
}

#[tauri::command]
pub(crate) fn get_automation_activity(state: State<'_, AppState>) -> [AutomationActivity; 2] {
    let outcomes = state.automation_activity.read().unwrap_or_else(|e| e.into_inner());
    [Service::Codex, Service::Claude].map(|service| AutomationActivity { service, outcome: outcomes[index(service)] })
}

#[tauri::command]
pub async fn list_recovery(state: State<'_, AppState>) -> Result<Vec<crate::recovery::RecoveryEntry>, String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    let accounts = state.claude_accounts()?;
    let _gate = accounts.coordinator.gate.lock().await;
    let _lease = crate::claude::refresh::OperationLease::acquire(&state.store).map_err(|_| "Account operation busy; retry")?;
    crate::recovery::verified_list(&accounts).await
}

#[tauri::command]
pub async fn recover_backup(state: State<'_, AppState>, id: String, account_id: String) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    let result = crate::recovery::recover(&state.claude_accounts()?, &id, &account_id).await;
    if result.is_ok() && let Some(journal) = &state.journal {
        journal.record(JournalRecord::new(crate::poller::unix_now(), Some(Service::Claude),
            uuid::Uuid::parse_str(&account_id).ok(), JournalKind::BackupRecovered));
    }
    state.refresh_all();
    result
}

#[tauri::command]
pub async fn discard_backup(state: State<'_, AppState>, id: String, confirmed: bool) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    let accounts = state.claude_accounts()?;
    let _gate = accounts.coordinator.gate.lock().await;
    if accounts.coordinator.closed.load(Ordering::SeqCst) {return Err("Account operation busy; retry".into());}
    let _lease = crate::claude::refresh::OperationLease::acquire(&state.store).map_err(|_| "Account operation busy; retry")?;
    let _revision = crate::claude::refresh::RevisionGuard::new(&accounts.coordinator);
    let (_, path) = crate::recovery::resolve(&state.store, &id)?;
    crate::recovery::discard_selected(&state.store, &id, confirmed)?;
    accounts.coordinator.forget_backup(&path).await;
    state.refresh_all();
    Ok(())
}

pub(crate) async fn rollback_interrupted_switch(state: &AppState, id: String, confirmed: bool) -> Result<(), String> {
    if !confirmed {return Err("Confirm restoration of the interrupted live switch before retrying".into());}
    let _action = state.actions[index(Service::Claude)].try_lock().map_err(|_| "action.busy")?;
    let history = state.journal.as_ref().map(|journal| journal.switch(Service::Claude, JournalReason::Recovery));
    let result = state.claude_accounts()?.rollback_interrupted(id, history.clone()).await;
    if result.is_err() && let Some(history) = &history {
        history.unsuccessful(true, result == Err(crate::claude::accounts::AccountError::RecoveryRequired));
    }
    state.refresh_all();
    result.map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn rollback_switch(state: State<'_, AppState>, id: String, confirmed: bool) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    rollback_interrupted_switch(&state,id,confirmed).await
}

#[tauri::command]
pub fn open_main(app: tauri::AppHandle, accounts: Option<bool>) {
    if accounts == Some(true) { let _ = app.emit_to("main", "navigate-accounts", ()); }
    crate::tray::show_main(&app);
    if let Some(w) = app.get_webview_window("popup") {
        crate::tray::hide_popup(&w);
    }
}

#[tauri::command]
pub async fn refresh_now(state: State<'_, AppState>) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    state.refresh_manual();
    Ok(())
}

#[tauri::command]
pub async fn switch_account(app: AppHandle, state: State<'_, AppState>, service: Service, key: String) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    let history = state.journal.as_ref().map(|journal| journal.switch(service, JournalReason::Named));
    let _action = state.actions[index(service)].lock().await;
    let _login = state.login_serial.try_lock().map_err(|_| "a sign-in is already running")?;
    if state.closing.load(Ordering::SeqCst) {
        return Err("action.busy".into());
    }
    let changed = match service {
        Service::Claude => {
            let closing = state.closing.clone();
            let result = state.claude_accounts()?.switch_recorded(key, None, history.clone(), move |_, _| {
                if closing.load(Ordering::SeqCst) {
                    return Err(crate::claude::accounts::AccountError::Busy);
                }
                Ok(())
            }).await;
            if let Some(order) = state.order.enrolled(&state.store, service, None) {
                let _ = app.emit("account-order", order);
            }
            if result != Ok(true) && let Some(history) = &history {
                history.unsuccessful(result.is_err(), result == Err(crate::claude::accounts::AccountError::RecoveryRequired));
            }
            result.map_err(|e| e.to_string())?
        }
        Service::Codex => {
            let mut poller = state.poller.lock().await;
            stop_outgoing(&state.store, &mut poller).await;
            poller.shutdown_for_switch(&key).await;
            let result = accounts::switch_recorded(&state.store, &AppServerProbe, poller.live_home(), &key, history.as_deref(), |_, _| {
                if state.closing.load(Ordering::SeqCst) {
                    Err(ActionError::Busy)
                } else if accounts::refresh_due(poller.live_home(), crate::poller::unix_now()) && !poller.sessions_clear() {
                    Err(ActionError::UnsafeSession)
                } else {
                    Ok(())
                }
            }).await;
            if let Some(order) = state.order.enrolled(&state.store, service, None) {
                let _ = app.emit("account-order", order);
            }
            if result != Ok(true) && let Some(history) = &history {
                history.unsuccessful(result.is_err(), result == Err(accounts::SwitchError::Preflight(ActionError::RecoveryRequired)));
            }
            let result = result.map_err(codex_operation_error);
            if result == Ok(true) {
                state.activated(service);
                report_switch(&app, service);
            } else {
                state.invalidate(service);
            }
            return result.map(|_| ());
        }
    };
    if changed {
        state.activated(service);
    } else {
        state.wake(service).notify_one();
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn save_active(app: AppHandle, state: State<'_, AppState>, service: Service, placement: Option<Placement>) -> Result<String, String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    let _action = state.actions[index(service)].try_lock().map_err(|_| OrderIssue::Busy.to_string())?;
    if let Some(request) = placement {
        state.order.validate_placement(service, request).map_err(|e| e.to_string())?;
    }
    let (key, slot) = match service {
        Service::Claude => {
            let account = state.claude_accounts()?.enroll_live(None, true).await.map_err(|e| e.to_string())?;
            (account.key, Some(account.dir))
        }
        Service::Codex => {
            let home = accounts::live_home();
            let key = enroll_codex_live(&state, &AppServerProbe, &home, service, true).await?;
            let slot = state.store.codex_slot_for(&key, &home).map(|account| account.dir);
            (key, slot)
        }
    };
    let id = slot.and_then(|slot| crate::account_metadata::load(&slot).ok()).map(|metadata| metadata.id);
    record_enrollment(&state, service, id, placement);
    let _ = app.emit("account-order", state.order.view());
    state.refresh_all();
    Ok(key)
}

#[tauri::command]
pub async fn set_disabled(state: State<'_, AppState>, service: Service, key: String, on: bool) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    toggle_disabled(&state, service, &key, on).await
}

#[tauri::command]
pub async fn remove_account(app: AppHandle, state: State<'_, AppState>, service: Service, key: String) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    let _action = state.actions[index(service)].try_lock().map_err(|_| OrderIssue::Busy.to_string())?;
    let id = state.store.metadata(service, &key).ok().map(|metadata| metadata.id);
    remove(&state, service, &key).await?;
    if let Some(view) = id.and_then(|id| state.order.removed(service, id)) {
        let _ = app.emit("account-order", view);
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn legacy_preview(app: AppHandle, manual: bool) -> Result<Option<crate::legacy::View>, crate::legacy::Issue> {
    tokio::task::spawn_blocking(move || {
        let state = app.try_state::<AppState>().ok_or(crate::legacy::Issue::Busy)?;
        let _permit = state.operation().map_err(|_| crate::legacy::Issue::Busy)?;
        match app.try_state::<crate::legacy::Migration>() {
            Some(migration) => migration.preview(manual),
            None if manual => Err(crate::legacy::Issue::Unavailable),
            None => Ok(None),
        }
    }).await.map_err(|_| crate::legacy::Issue::Unavailable)?
}

#[tauri::command]
pub(crate) fn legacy_skip(app: AppHandle, id: uuid::Uuid) -> Result<(), crate::legacy::Issue> {
    let state = app.try_state::<AppState>().ok_or(crate::legacy::Issue::Busy)?;
    let _permit = state.operation().map_err(|_| crate::legacy::Issue::Busy)?;
    app.try_state::<crate::legacy::Migration>().ok_or(crate::legacy::Issue::Unavailable)?.skip(id)
}

#[tauri::command]
pub(crate) async fn legacy_apply(app: AppHandle, state: State<'_, AppState>, id: uuid::Uuid, confirmed: bool) -> Result<crate::legacy::View, crate::legacy::Issue> {
    let _permit = state.operation().map_err(|_| Issue::Busy)?;
    use crate::legacy::{Issue, Migration};
    let migration = app.try_state::<Migration>().ok_or(Issue::Unavailable)?;
    if !confirmed || state.closing.load(Ordering::SeqCst) { return Err(Issue::Busy); }
    let _codex_action = state.actions[index(Service::Codex)].try_lock().map_err(|_| Issue::Busy)?;
    let _claude_action = state.actions[index(Service::Claude)].try_lock().map_err(|_| Issue::Busy)?;
    let _codex_poller = state.poller.lock().await;
    let _claude_poller = match &state.claude_poller {
        Some(poller) => Some(poller.lock().await),
        None => None,
    };
    let _claude_gate = match &state.claude {
        Some(claude) => Some(claude.coordinator.gate.lock().await),
        None => None,
    };
    let _claude_lease = state.claude.as_ref().map(|_| crate::claude::refresh::OperationLease::acquire(&state.store))
        .transpose().map_err(|_| Issue::Busy)?;
    let result = migration.import(id, &state.store, &accounts::live_home(), state.claude.as_deref(), |service| {
        let updated = state.order.enrolled(&state.store, service, None);
        if let Some(view) = &updated { let _ = app.emit("account-order", view); }
        updated.is_none_or(|view| view.issue.is_none())
    }, || state.closing.load(Ordering::SeqCst)).await?;
    for service in [Service::Codex, Service::Claude] { state.invalidate(service); }
    state.notify(NotificationUpdate::Recheck);
    Ok(result)
}

#[tauri::command]
pub(crate) async fn start_codex_login(app: AppHandle, state: State<'_, AppState>, alias: Option<String>, placement: Option<Placement>, enrollment_only: Option<bool>) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    if let Some(request) = placement {
        state.order.validate_placement(Service::Codex, request).map_err(|e| e.to_string())?;
    }
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?.join("login").join(millis.to_string());
    if !codex_on_path() {
        return Err(CODEX_NOT_FOUND.into());
    }
    let emit = emitter(&app);
    let mut job = begin_login(&state, dir.clone(), accounts::login_command(&dir), &emit).await?;
    job.placement = placement;
    job.enrollment_only = placement.is_some() || enrollment_only.unwrap_or(false);
    tauri::async_runtime::spawn(async move {
        let st = app.state::<AppState>();
        finish_login_with_alias(&st, &AppServerProbe, job, &emit, alias).await;
    });
    Ok(())
}

#[tauri::command]
pub async fn cancel_codex_login(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    cancel_login(&state, &emitter(&app)).await
}

#[tauri::command]
pub(crate) async fn start_claude_login(app: AppHandle, state: State<'_, AppState>, alias: Option<String>, placement: Option<Placement>, enrollment_only: Option<bool>) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    if let Some(request) = placement {
        state.order.validate_placement(Service::Claude, request).map_err(|e| e.to_string())?;
    }
    let accounts=state.claude.clone().ok_or_else(|| "Claude provider unavailable on this platform".to_string())?;
    let executable=std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|p|p.join(if cfg!(windows) {"claude.exe"} else {"claude"})).find(|p|p.is_file()))
        .ok_or_else(|| "Claude Code not found".to_string())?;
    let dir=app.path().app_data_dir().map_err(|_| "Application data unavailable".to_string())?.join("login").join(uuid::Uuid::new_v4().to_string());
    claude_login::prepare(&dir).map_err(|e|e.to_string())?;
    let mut command=claude_login::command(&executable,&dir).map_err(|e|e.to_string())?;
    let emit=emitter(&app);
    let mut job=match begin_login_for(&state,dir.clone(),&mut command,&emit,Service::Claude).await {Ok(job)=>job,Err(error)=>{remove_home(&dir).await;return Err(error);}};
    job.placement = placement;
    job.enrollment_only = placement.is_some() || enrollment_only.unwrap_or(false);
    tauri::async_runtime::spawn(async move { let st=app.state::<AppState>(); finish_claude_login(&st,&accounts,job,alias,&emit).await; });
    Ok(())
}

#[tauri::command]
pub async fn cancel_account_login(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    cancel_login(&state, &emitter(&app)).await
}

#[tauri::command]
pub(crate) async fn open_claude_login_url(app: AppHandle, state: State<'_, AppState>) -> Result<(), &'static str> {
    let url = state.login.lock().await.as_ref()
        .and_then(|run| run.claude.as_ref())
        .and_then(|claude| claude.url.get()).cloned()
        .ok_or("login.claudeOpenFailed")?;
    tokio::task::spawn_blocking(move || app.opener().open_url(url.as_str(), None::<&str>))
        .await.map_err(|_| "login.claudeOpenFailed")?.map_err(|_| "login.claudeOpenFailed")
}

#[tauri::command]
pub(crate) async fn submit_claude_login_code(state: State<'_, AppState>, code: String) -> Result<(), &'static str> {
    let claude = state.login.lock().await.as_ref().and_then(|run| run.claude.clone())
        .ok_or("login.claudeInputUnavailable")?;
    claude.submit(&code).await
}

#[tauri::command]
pub(crate) async fn start_account_login(app:AppHandle,state:State<'_,AppState>,service:Service,alias:Option<String>,placement:Option<Placement>,enrollment_only:Option<bool>)->Result<(),String> {
    match service {Service::Codex=>start_codex_login(app,state,alias,placement,enrollment_only).await, Service::Claude=>start_claude_login(app,state,alias,placement,enrollment_only).await}
}

fn key_for_id(store:&Store,service:Service,id:uuid::Uuid)->Result<String,String> {
    let accounts=if service==Service::Claude {store.claude_accounts().map_err(|_|"Claude account store unavailable".to_string())?} else {store.list(service)};
    for account in accounts {if store.metadata(service,&account.key).map_err(|_|"Account metadata unavailable".to_string())?.id==id {return Ok(account.key);}}
    Err("Account not saved".into())
}

#[tauri::command]
pub async fn list_manual_credits(state: State<'_, AppState>, account_id: uuid::Uuid) -> Result<Vec<crate::domain::ResetCredit>, String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    crate::claude::credits::list(&state.store, account_id, crate::claude::now())
}

#[tauri::command]
pub async fn put_manual_credit(state: State<'_, AppState>, account_id: uuid::Uuid, credit: crate::claude::credits::CreditInput) -> Result<crate::domain::ResetCredit, String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    let accounts = state.claude_accounts()?;
    let _gate = accounts.coordinator.gate.lock().await;
    if accounts.coordinator.closed.load(Ordering::SeqCst) {return Err("Account operation busy; retry".into());}
    let _revision = crate::claude::refresh::RevisionGuard::new(&accounts.coordinator);
    let result = crate::claude::credits::put_with_confirmation(&state.store, account_id, credit, crate::claude::now());
    state.refresh_all();
    let (record, confirmation) = result?;
    if let (Some(journal), Some(proof)) = (&state.journal, confirmation) {
        journal.credit(proof.id, Service::Claude, Some(account_id), crate::journal::CreditSource::ClaudeManual, proof.at);
    }
    Ok(record)
}

#[tauri::command]
pub async fn delete_manual_credit(state: State<'_, AppState>, account_id: uuid::Uuid, id: uuid::Uuid) -> Result<(), String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    let accounts = state.claude_accounts()?;
    let _gate = accounts.coordinator.gate.lock().await;
    if accounts.coordinator.closed.load(Ordering::SeqCst) {return Err("Account operation busy; retry".into());}
    let _revision = crate::claude::refresh::RevisionGuard::new(&accounts.coordinator);
    let result = crate::claude::credits::delete(&state.store, account_id, id);
    state.refresh_all(); result
}

#[tauri::command]
pub async fn list_account_aliases(state:State<'_,AppState>,service:Service)->Result<Vec<(uuid::Uuid,Option<String>)>,String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    state.store.aliases(service).map_err(|_|"Account metadata unavailable".into())
}

#[tauri::command]
pub async fn set_account_alias(state:State<'_,AppState>,service:Service,id:uuid::Uuid,alias:Option<String>)->Result<(),String> {
    let _permit = state.operation().map_err(|_| "action.busy")?;
    if service==Service::Claude {
        let accounts=state.claude_accounts()?; let _gate=accounts.coordinator.gate.lock().await;
        let _lease=crate::claude::refresh::OperationLease::acquire(&accounts.store).map_err(|_|"Claude account operation is busy".to_string())?;
        let key=key_for_id(&state.store,service,id)?;
        state.store.set_alias(service,&key,alias.as_deref()).map_err(|_|"Invalid or ambiguous account alias".to_string())?;
        accounts.coordinator.revision.fetch_add(1,Ordering::SeqCst);
    } else {
        let _poller=state.poller.lock().await;
        let key=key_for_id(&state.store,service,id)?;
        state.store.set_alias(service,&key,alias.as_deref()).map_err(|_|"Invalid or ambiguous account alias".to_string())?;
    }
    state.refresh_all();Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex::rpc::RpcError;
    use crate::domain::AccountLimits;
    use crate::poller::{AccountClient, AppServerFactory, BoxFuture, ClientFactory};
    use std::process::Stdio;
    use std::time::Instant;

    fn quota_departure(kind: &str) -> decision::Departure {
        decision::Departure::Quota {
            gate: crate::automation::observation::QuotaGate::Window { kind: kind.into(), threshold: 90.0, used: 95.0 },
            exhausted: false,
        }
    }

    #[test]
    fn trigger_window_is_sanitized_and_primary_return_has_none() {
        let scoped = switch_trigger(&decision::SwitchReason::ActiveIneligible { departure: quota_departure("weekly:Secret Model") }).unwrap();
        assert!(scoped.window.starts_with("weekly:#") && !scoped.window.contains("Secret"), "{}", scoped.window);
        let known = switch_trigger(&decision::SwitchReason::ActiveIneligible { departure: quota_departure("weekly:Opus") }).unwrap();
        assert_eq!(known.window, "weekly:opus");
        let plain = switch_trigger(&decision::SwitchReason::OrderMove { departure: Some(quota_departure("5h")) }).unwrap();
        assert_eq!((plain.window.as_str(), plain.used, plain.threshold), ("5h", 95.0, 90.0));
        assert!(switch_trigger(&decision::SwitchReason::PrimaryReturn { departure: Some(quota_departure("5h")) }).is_none());
    }

    type Log = Arc<std::sync::Mutex<Vec<String>>>;

    fn push(log: &Log, s: impl Into<String>) {
        log.lock().unwrap().push(s.into());
    }

    struct FakeFactory {
        log: Log,
        live: PathBuf,
    }

    struct FakeClient {
        log: Log,
        name: &'static str,
        home: PathBuf,
    }

    impl AccountClient for FakeClient {
        fn account(&self) -> BoxFuture<'_, Result<Option<String>, RpcError>> {
            let key = std::fs::read_to_string(self.home.join("auth.json")).ok().and_then(|body| {
                serde_json::from_str::<serde_json::Value>(&body)
                    .map_or_else(|_| Some(body), |value| value["key"].as_str().map(String::from))
            });
            Box::pin(async move { Ok(key) })
        }
        fn limits(&self) -> BoxFuture<'_, Result<AccountLimits, RpcError>> {
            Box::pin(async { Ok(AccountLimits {
                windows: vec![crate::domain::LimitWindow { kind: "5h".into(), used_percent: 10.0, resets_at: None }],
                usage_allowed: Some(true), credits: vec![], available_credit_count: None, account_id: None,
            }) })
        }
        fn shutdown(self: Box<Self>) -> BoxFuture<'static, ()> {
            let msg = match self.name {
                "stored" => format!("shutdown stored:{}", std::fs::read_to_string(self.home.join("auth.json")).unwrap_or_default()),
                n => format!("shutdown {n}"),
            };
            push(&self.log, msg);
            Box::pin(async {})
        }
    }

    impl ClientFactory for FakeFactory {
        fn spawn<'a>(&'a self, home: Option<&'a Path>) -> BoxFuture<'a, io::Result<Box<dyn AccountClient>>> {
            let name = if home == Some(self.live.as_path()) { "live" } else { "stored" };
            push(&self.log, format!("spawn {name}"));
            let c: Box<dyn AccountClient> = Box::new(FakeClient { log: self.log.clone(), name, home: home.unwrap().to_path_buf() });
            Box::pin(async move { Ok(c) })
        }
    }

    struct FileProbe {
        log: Log,
        delay: Duration,
    }

    impl IdentityProbe for FileProbe {
        async fn identity(&self, home: &Path) -> Result<Option<String>, RpcError> {
            push(&self.log, "probe");
            tokio::time::sleep(self.delay).await;
            Ok(std::fs::read_to_string(home.join("auth.json")).ok())
        }
    }

    const A: &str = "a@x.com (plus)";
    const B: &str = "b@x.com (pro)";

    struct Env {
        t: tempfile::TempDir,
        log: Log,
        live: PathBuf,
        st: Arc<AppState>,
    }

    fn env() -> Env {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("accounts");
        let live = t.path().join("live");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::write(live.join("auth.json"), A).unwrap();
        let src = t.path().join("b.json");
        std::fs::write(&src, B).unwrap();
        let store = Store::new(root.clone());
        store.save_codex(B, &src).unwrap();
        let log: Log = Default::default();
        let poller = Poller::new(Store::new(root), FakeFactory { log: log.clone(), live: live.clone() }, live.clone());
        Env { t, log, live, st: Arc::new(AppState::new(poller, store)) }
    }

    #[tokio::test]
    async fn reset_excludes_running_workers_and_blocks_new_provider_and_updater_permits() {
        let e = env();
        let poll = e.st.operation().unwrap();
        let update = e.st.operation().unwrap();
        assert!(e.st.operations.try_write().is_err());
        drop(poll);
        assert!(e.st.operations.try_write().is_err());
        drop(update);
        let reset = e.st.operations.try_write().unwrap();
        assert!(matches!(e.st.operation(), Err(ActionError::Busy)));
        assert!(quiesce_for_reset(&e.st).await.is_ok());
        e.st.closing.store(true, Ordering::SeqCst);
        drop(reset);
        assert!(matches!(e.st.operation(), Err(ActionError::Busy)));
        assert!(std::fs::read(e.live.join("auth.json")).unwrap() == A.as_bytes());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn reopened_switch_recovery_requires_confirmation_preserves_divergence_and_restores_known_pair() {
        use crate::claude::{accounts::tests::setup, credentials::CredentialDocument, transaction::{Transaction,Expected}};
        for divergent in [false,true] {
            let mut e=env();
            let (accounts,target)=setup(&e.t.path().join("claude"),usize::MAX);
            accounts.store.save_claude(&accounts.live,None).unwrap();
            let before=std::fs::read(&accounts.live.credentials).unwrap();
            let old=CredentialDocument::read(&accounts.live.credentials).unwrap();
            let old_id=old.identity(&accounts.live.global_config).unwrap();
            let next=CredentialDocument::read(&target.dir.join(".credentials.json")).unwrap();
            let next_id=crate::account_metadata::load(&target.dir).unwrap().claude_identity.unwrap();
            let tx=Transaction::prepare_checked(&accounts.live,&target.dir.join(".credentials.json"),&target.dir.join("oauth-account.json"),&accounts.store.root.join("recovery/switch"),Expected{live:Some((&old,&old_id)),target:(&next,&next_id)}).unwrap();
            tx.interrupt_after_credentials().unwrap_err();
            let id=crate::recovery::list(&accounts.store).unwrap()[0].id.clone();
            assert!(crate::recovery::discard(&accounts.store,&id,true).is_err());
            let st=Arc::get_mut(&mut e.st).unwrap();
            st.store=Store::new(accounts.store.root.clone());st.claude=Some(accounts.clone());
            assert!(rollback_interrupted_switch(&e.st,id.clone(),false).await.is_err());
            if divergent {std::fs::write(&accounts.live.credentials,br#"{"claudeAiOauth":{"accessToken":"synthetic-external"}}"#).unwrap();}
            let result=rollback_interrupted_switch(&e.st,id,true).await;
            if divergent {assert!(result.is_err());assert_eq!(crate::recovery::list(&accounts.store).unwrap().len(),1);}
            else {result.unwrap();assert!(std::fs::read(&accounts.live.credentials).unwrap()==before);assert!(crate::recovery::list(&accounts.store).unwrap().is_empty());}
        }
    }

    async fn refreshed(st: &AppState) -> bool {
        tokio::time::timeout(Duration::from_millis(50), st.refresh.notified()).await.is_ok()
    }

    #[tokio::test]
    async fn switch_rejects_claude_without_touching_poller() {
        let e = env();
        let probe = FileProbe { log: e.log.clone(), delay: Duration::ZERO };
        let r = switch_codex(&e.st, &probe, &e.live, Service::Claude, B).await;
        assert_eq!(r, Err(CLAUDE_LATER.to_string()));
        assert!(e.log.lock().unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(e.live.join("auth.json")).unwrap(), A);
    }

    #[tokio::test]
    async fn simultaneous_active_services_route_by_service_and_survive_independent_publication() {
        let e=env();std::fs::write(e.live.join("auth.json"),serde_json::json!({"key":A,"tokens":{"account_id":"fixture-account"}}).to_string()).unwrap();let codex=e.st.poller.lock().await.poll_once(100).await;
        let mut claude=codex.accounts.iter().find(|a|a.active).unwrap().clone();claude.service=Service::Claude;claude.key="claude-active".into();
        crate::poller::merge_snapshot(&e.st.last,Service::Claude,Snapshot {accounts:vec![claude],taken_at:100,observations:vec![]});
        crate::poller::merge_snapshot(&e.st.last,Service::Codex,codex);
        assert_eq!(e.st.active_key(Service::Claude),"claude-active");assert_eq!(e.st.active_key(Service::Codex),A);
        assert_eq!(e.st.snapshot().accounts.iter().filter(|a|a.active).count(),2);
        assert!(key_for_id(&e.st.store,Service::Claude,uuid::Uuid::new_v4()).is_err());
    }

    #[tokio::test]
    async fn switch_holds_poller_lock_and_stops_clients_before_swap() {
        let e = env();
        e.st.poller.lock().await.poll_once(0).await;
        e.log.lock().unwrap().clear();
        let sw = tokio::spawn({
            let (st, live) = (e.st.clone(), e.live.clone());
            let probe = FileProbe { log: e.log.clone(), delay: Duration::from_millis(150) };
            async move { switch_codex(&st, &probe, &live, Service::Codex, B).await }
        });
        let probing = async {
            while !e.log.lock().unwrap().iter().any(|s| s == "probe") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), probing).await.unwrap();
        let poll = tokio::spawn({
            let st = e.st.clone();
            async move { st.poller.lock().await.poll_once(1).await }
        });
        assert_eq!(sw.await.unwrap(), Ok(()));
        poll.await.unwrap();
        let log = e.log.lock().unwrap().clone();
        assert_eq!(log[..5], ["shutdown live", "shutdown stored:b@x.com (pro)", "probe", "probe", "spawn live"]);
        assert_eq!(std::fs::read_to_string(e.live.join("auth.json")).unwrap(), B);
        assert!(refreshed(&e.st).await);
    }

    #[tokio::test]
    async fn switch_failure_returns_text_and_still_refreshes() {
        let e = env();
        let probe = FileProbe { log: e.log.clone(), delay: Duration::ZERO };
        let r = switch_codex(&e.st, &probe, &e.live, Service::Codex, "nobody (free)").await;
        assert_eq!(r, Err("no saved Codex login for nobody (free)".to_string()));
        assert!(refreshed(&e.st).await);
    }

    #[tokio::test]
    async fn save_active_saves_probed_live_login() {
        let e = env();
        let probe = FileProbe { log: e.log.clone(), delay: Duration::ZERO };
        assert_eq!(save_codex_live(&e.st, &probe, &e.live, Service::Codex).await, Ok(A.to_string()));
        assert!(e.st.store.list(Service::Codex).iter().any(|a| a.key == A));
        assert!(refreshed(&e.st).await);
    }

    #[tokio::test]
    async fn remove_stops_the_slot_client_before_deleting() {
        let e = env();
        e.st.poller.lock().await.poll_once(0).await;
        let dir = e.st.store.list(Service::Codex)[0].dir.clone();
        assert_eq!(remove(&e.st, Service::Codex, B).await, Ok(()));
        assert!(e.log.lock().unwrap().iter().any(|s| s == "shutdown stored:b@x.com (pro)"));
        assert!(!dir.exists());
        assert!(refreshed(&e.st).await);
    }

    struct LoginProbe(Option<&'static str>);

    impl IdentityProbe for LoginProbe {
        async fn identity(&self, home: &Path) -> Result<Option<String>, RpcError> {
            if self.0.is_some() {
                std::fs::write(home.join("auth.json"), "fresh").unwrap();
            }
            Ok(self.0.map(String::from))
        }
    }

    fn shell(args: &[&str]) -> Command {
        let mut c = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.arg("/C").args(args);
            c
        } else {
            let mut c = Command::new("sh");
            c.arg("-c").arg(args.join(" "));
            c
        };
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        c
    }

    fn recorder() -> (Emit, Arc<std::sync::Mutex<Vec<LoginEvent>>>) {
        let events: Arc<std::sync::Mutex<Vec<LoginEvent>>> = Default::default();
        let sink = events.clone();
        (Arc::new(move |ev| sink.lock().unwrap().push(ev)), events)
    }

    fn done_events(events: &std::sync::Mutex<Vec<LoginEvent>>) -> Vec<LoginDone> {
        events.lock().unwrap().iter().filter_map(|e| if let LoginEvent::Done(d) = e { Some(d.clone()) } else { None }).collect()
    }
    #[test]
    fn login_output_allowlist_rejects_arbitrary_text_queries_and_secret_sentinels() {
        for line in ["synthetic-private-output", "accessToken=synthetic-private-output", "https://auth.openai.com/codex/device?token=synthetic-private-output", "https://claude.ai/oauth/authorize?code=synthetic-private-output"] {assert!(login_line(line).is_none());}
        assert!(login_line("\u{1b}[32mABCD-12345\u{1b}[0m").is_some());
        assert_eq!(login_line("Open https://auth.openai.com/codex/device in your browser").as_deref(),Some("Open https://auth.openai.com/codex/device in your browser"));
    }

    #[tokio::test]
    async fn claude_fixture_process_exposes_only_the_oauth_link_and_accepts_code_on_stdin() {
        const URL: &str = "https://claude.com/cai/oauth/authorize?code=true&response_type=code&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback";
        let e = env();
        let dir = e.t.path().join("login/browser");
        let (emit, events) = recorder();
        let mut command = if cfg!(windows) {
            let mut command = Command::new("powershell.exe");
            command.args(["-NoProfile", "-NonInteractive", "-Command"]).arg(format!(
                "[Console]::Error.WriteLine('synthetic-private-output'); [Console]::Error.WriteLine('If the browser didn''t open, visit: {URL}'); [Console]::Out.Write('Paste code here if prompted > '); if ([Console]::ReadLine() -ne 'fixture-code') {{ exit 1 }}"
            ));
            command
        } else {
            let mut command = Command::new("sh");
            command.arg("-c").arg(format!(
                "printf '%s\\n' 'synthetic-private-output' '{URL}' >&2; printf 'Paste code here if prompted > '; read -r code && test \"$code\" = fixture-code"
            ));
            command
        };
        let mut job = begin_login_for(&e.st, dir, &mut command, &emit, Service::Claude).await.unwrap();
        let interaction = job.claude.as_ref().unwrap();
        interaction.wait_for_prompt(Duration::from_secs(5)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let prompts = events.lock().unwrap().iter().filter(|event| matches!(event, LoginEvent::ClaudePrompt(_))).count();
                if prompts == 2 { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(interaction.url.get().unwrap().as_str(), URL);
        assert_eq!(interaction.submit("two\nlines").await, Err("login.invalidClaudeCode"));
        interaction.submit("fixture-code").await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(5), job.child.wait()).await.unwrap().unwrap().success());
        for reader in job.readers { reader.await.unwrap(); }
        assert!(events.lock().unwrap().iter().all(|event| matches!(event, LoginEvent::Progress(_) | LoginEvent::ClaudePrompt(_))));
    }

    #[tokio::test]
    async fn claude_fixture_process_accepts_a_second_code_after_a_rejected_one() {
        const URL: &str = "https://claude.ai/oauth/authorize?code=true&client_id=11111111-2222-3333-4444-555555555555";
        let e = env();
        let dir = e.t.path().join("login/retry");
        let (emit, events) = recorder();
        let mut command = if cfg!(windows) {
            let mut command = Command::new("powershell.exe");
            command.args(["-NoProfile", "-NonInteractive", "-Command"]).arg(format!(
                "[Console]::Error.WriteLine('If the browser didn''t open, visit: {URL}'); [Console]::Out.Write('Paste code here if prompted > '); if ([Console]::ReadLine() -ne 'bad-code') {{ exit 1 }}; [Console]::Error.WriteLine('Invalid code. Please make sure the full code was copied'); if ([Console]::ReadLine() -ne 'fixture-code') {{ exit 1 }}"
            ));
            command
        } else {
            let mut command = Command::new("sh");
            command.arg("-c").arg(format!(
                "printf '%s\\n' '{URL}' >&2; printf 'Paste code here if prompted > '; read -r code && test \"$code\" = bad-code && echo 'Invalid code. Please make sure the full code was copied' >&2 && read -r code && test \"$code\" = fixture-code"
            ));
            command
        };
        let mut job = begin_login_for(&e.st, dir, &mut command, &emit, Service::Claude).await.unwrap();
        let interaction = job.claude.as_ref().unwrap();
        interaction.wait_for_prompt(Duration::from_secs(5)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !events.lock().unwrap().iter().any(|event| matches!(event, LoginEvent::ClaudePrompt(claude_login::Prompt::Code))) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        interaction.submit("bad-code").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !events.lock().unwrap().iter().any(|event| matches!(event, LoginEvent::ClaudePrompt(claude_login::Prompt::Rejected))) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        interaction.submit("fixture-code").await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(5), job.child.wait()).await.unwrap().unwrap().success());
        for reader in job.readers { reader.await.unwrap(); }
    }

    #[tokio::test]
    async fn unrecognized_claude_output_times_out_without_forwarding_it() {
        let interaction = Arc::new(claude_login::Interaction::new(None));
        let (emit, events) = recorder();
        let output = b"https://claude.ai/oauth/authorize?code=synthetic-private-output\nhttps://claude.ai.example.test/oauth/authorize\nhttps://claude.ai/oauth/authorize?access_token=synthetic-private-output\nhttps://claude.ai/oauth/authorize?redirect_uri=https%3A%2F%2Fexample.test\n";
        pipe_lines(output.as_slice(), Some(interaction.clone()), emit).await.unwrap();
        assert_eq!(interaction.wait_for_prompt(Duration::from_millis(5)).await, Err(claude_login::TIMEOUT));
        assert!(events.lock().unwrap().is_empty());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn claude_fake_child_isolated_success_and_secret_output_is_discarded() {
        let e=env(); let (accounts,target)=crate::claude::accounts::tests::setup(&e.t.path().join("claude"),0);
        let (emit,events)=recorder(); let dir=e.t.path().join("login/claude");
        let paths=claude_login::prepare(&dir).unwrap();
        let source=crate::claude::accounts::tests::profile(&e.t.path().join("fake-result"),"org-b");
        copy_atomic(&source.credentials,&paths.credentials).unwrap(); copy_atomic(&source.global_config,&paths.global_config).unwrap();
        let before=std::fs::read(&accounts.live.credentials).unwrap();
        let mut command=shell(&["echo","synthetic-private-output"]);
        let job=begin_login_for(&e.st,dir.clone(),&mut command,&emit,Service::Claude).await.unwrap();
        finish_claude_login(&e.st,&accounts,job,Some("Fixture".into()),&emit).await;
        assert!(!dir.exists()); assert!(e.st.login.lock().await.is_none());
        let done=done_events(&events); assert_eq!(done.len(),1); assert!(done[0].ok); assert_eq!(done[0].key.as_ref(),Some(&target.key));
        assert!(!events.lock().unwrap().iter().any(|e| matches!(e,LoginEvent::Output(_))));
        assert!(!serde_json::to_string(&done).unwrap().contains("synthetic"));
        assert!(std::fs::read(&accounts.live.credentials).unwrap()==before);
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn claude_failed_or_missing_child_and_invalid_result_cleanup_without_raw_errors() {
        let e=env(); let (accounts,_)=crate::claude::accounts::tests::setup(&e.t.path().join("claude"),0);
        let (emit,events)=recorder();
        for (i,args) in [["exit","1"],["exit","0"]].into_iter().enumerate() {
            let dir=e.t.path().join(format!("login/fail-{i}")); claude_login::prepare(&dir).unwrap();
            let job=begin_login_for(&e.st,dir.clone(),&mut shell(&args),&emit,Service::Claude).await.unwrap();
            finish_claude_login(&e.st,&accounts,job,None,&emit).await; assert!(!dir.exists());
        }
        assert!(done_events(&events).iter().all(|d|!d.ok));
        let dir=e.t.path().join("login/missing");
        let mut missing=Command::new(e.t.path().join("missing-claude.exe"));
        assert_eq!(begin_login_for(&e.st,dir.clone(),&mut missing,&emit,Service::Claude).await.err(),Some("Claude Code not found".into()));
        assert!(!dir.exists());
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn claude_cancel_kills_only_its_child_cleans_home_and_blocks_second_enrollment() {
        let e=env(); let (accounts,_)=crate::claude::accounts::tests::setup(&e.t.path().join("claude"),0); let (emit,events)=recorder();
        let dir=e.t.path().join("login/cancel"); claude_login::prepare(&dir).unwrap();
        let mut command=Command::new("powershell.exe"); command.args(["-NoProfile","-Command","Start-Sleep -Seconds 30"]);
        let job=begin_login_for(&e.st,dir.clone(),&mut command,&emit,Service::Claude).await.unwrap();
        assert!(begin_login(&e.st,e.t.path().join("login/other"),shell(&["echo","x"]),&emit).await.is_err());
        let (_,cancelled)=tokio::join!(finish_claude_login(&e.st,&accounts,job,None,&emit),cancel_login(&e.st,&emit)); cancelled.unwrap();
        assert!(!dir.exists()); assert!(e.st.login.lock().await.is_none()); assert!(done_events(&events).iter().all(|d|!d.ok));
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn shutdown_during_claude_verification_cancels_enrollment_and_cleans_isolated_home() {
        use crate::claude::{accounts::{AccountError,IdentityProbe as ClaudeProbe},credentials::{CredentialDocument,ClaudeIdentity}};
        struct Slow(Arc<Notify>);
        impl ClaudeProbe for Slow {fn identity<'a>(&'a self,_:&'a CredentialDocument)->BoxFuture<'a,Result<ClaudeIdentity,AccountError>> {Box::pin(async move {self.0.notify_one();std::future::pending().await})}}
        let mut e=env();let (accounts,_)=crate::claude::accounts::tests::setup(&e.t.path().join("claude"),0);
        let mut accounts=Arc::try_unwrap(accounts).ok().unwrap();let verifying=Arc::new(Notify::new());accounts.probe=Arc::new(Slow(verifying.clone()));let accounts=Arc::new(accounts);
        Arc::get_mut(&mut e.st).unwrap().claude=Some(accounts.clone());
        let (emit,_)=recorder();let dir=e.t.path().join("login/shutdown");let paths=claude_login::prepare(&dir).unwrap();let source=crate::claude::accounts::tests::profile(&e.t.path().join("result"),"org-b");
        copy_atomic(&source.credentials,&paths.credentials).unwrap();copy_atomic(&source.global_config,&paths.global_config).unwrap();
        let job=begin_login_for(&e.st,dir.clone(),&mut shell(&["exit","0"]),&emit,Service::Claude).await.unwrap();
        let ((),stopped)=tokio::join!(finish_claude_login(&e.st,&accounts,job,None,&emit),async {verifying.notified().await;shutdown(&e.st).await});
        assert!(stopped);assert!(!dir.exists());assert!(e.st.login.lock().await.is_none());assert_eq!(accounts.store.claude_accounts().unwrap().len(),1);
    }

    #[tokio::test]
    async fn login_success_saves_account_and_removes_temp_home() {
        let e = env();
        let (emit, events) = recorder();
        let dir = e.t.path().join("login").join("1");
        let job = begin_login(&e.st, dir.clone(), shell(&["echo", "Waiting", "for", "sign-in..."]), &emit).await.unwrap();
        assert!(dir.is_dir());
        finish_login(&e.st, &LoginProbe(Some("new@x.com (free)")), job, &emit).await;
        assert!(!dir.exists());
        assert!(e.st.login.lock().await.is_none());
        assert!(events.lock().unwrap().iter().any(|e| matches!(e, LoginEvent::Output(o) if o.line.trim() == "Waiting for sign-in...")));
        assert_eq!(done_events(&events), [LoginDone { ok: true, key: Some("new@x.com (free)".into()), error: None }]);
        let saved = e.st.store.list(Service::Codex).into_iter().find(|a| a.key == "new@x.com (free)").unwrap();
        assert_eq!(std::fs::read_to_string(saved.dir.join("auth.json")).unwrap(), "fresh");
        assert!(refreshed(&e.st).await);
        let json = serde_json::to_value(LoginDone { ok: false, key: None, error: Some("x".into()) }).unwrap();
        assert_eq!(json, serde_json::json!({ "ok": false, "error": "x" }));
    }

    #[tokio::test]
    async fn login_failure_removes_temp_home() {
        let e = env();
        let (emit, events) = recorder();
        let fail = if cfg!(windows) { ["exit", "1"] } else { ["false", ""] };
        let ok = if cfg!(windows) { ["exit", "0"] } else { ["true", ""] };
        for (i, (args, probe)) in [(fail, LoginProbe(Some(A))), (ok, LoginProbe(None))].into_iter().enumerate() {
            let dir = e.t.path().join("login").join(i.to_string());
            let job = begin_login(&e.st, dir.clone(), shell(&args), &emit).await.unwrap();
            finish_login(&e.st, &probe, job, &emit).await;
            assert!(!dir.exists(), "case {i}");
            assert!(e.st.login.lock().await.is_none());
        }
        let done = done_events(&events);
        assert_eq!(done.len(), 2);
        assert!(done.iter().all(|d| !d.ok && d.key.is_none() && d.error.is_some()));
        assert_eq!(e.st.store.list(Service::Codex).len(), 1);
    }

    #[tokio::test]
    async fn login_cancel_kills_child_and_removes_temp_home() {
        let e = env();
        let (emit, events) = recorder();
        let dir = e.t.path().join("login").join("1");
        let long = if cfg!(windows) {
            shell(&["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 30"])
        } else {
            shell(&["sleep", "30"])
        };
        let job = begin_login(&e.st, dir.clone(), long, &emit).await.unwrap();
        let other = e.t.path().join("login").join("2");
        let second = begin_login(&e.st, other.clone(), shell(&["echo", "x"]), &emit).await;
        assert_eq!(second.err(), Some("a sign-in is already running".to_string()));
        assert!(!other.exists());
        let task = tokio::spawn({
            let st = e.st.clone();
            let emit = emit.clone();
            async move { finish_login(&st, &LoginProbe(Some(A)), job, &emit).await }
        });
        let t = Instant::now();
        assert_eq!(cancel_login(&e.st, &emit).await, Ok(()));
        tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
        assert!(t.elapsed() < Duration::from_secs(10));
        assert!(!dir.exists());
        assert!(e.st.login.lock().await.is_none());
        assert_eq!(done_events(&events), [LoginDone { ok: false, key: None, error: Some("cancelled".into()) }]);
        assert_eq!(e.st.store.list(Service::Codex).len(), 1);
    }

    #[tokio::test]
    async fn login_of_stored_key_stops_its_client_before_saving() {
        let e = env();
        e.st.poller.lock().await.poll_once(0).await;
        let (emit, events) = recorder();
        let dir = e.t.path().join("login").join("1");
        let ok = if cfg!(windows) { ["exit", "0"] } else { ["true", ""] };
        let job = begin_login(&e.st, dir.clone(), shell(&ok), &emit).await.unwrap();
        finish_login(&e.st, &LoginProbe(Some(B)), job, &emit).await;
        assert!(e.log.lock().unwrap().iter().any(|s| s == "shutdown stored:b@x.com (pro)"));
        let b = e.st.store.list(Service::Codex).into_iter().find(|a| a.key == B).unwrap();
        assert_eq!(std::fs::read_to_string(b.dir.join("auth.json")).unwrap(), "fresh");
        assert_eq!(done_events(&events), [LoginDone { ok: true, key: Some(B.into()), error: None }]);
        assert!(!dir.exists());
    }

    struct JsonProbe(&'static str, String);

    impl IdentityProbe for JsonProbe {
        async fn identity(&self, home: &Path) -> Result<Option<String>, RpcError> {
            std::fs::write(home.join("auth.json"), &self.1).unwrap();
            Ok(Some(self.0.into()))
        }
    }

    fn keyed_auth(key: &str, ws: &str, tag: &str) -> String {
        serde_json::json!({ "key": key, "tokens": { "account_id": ws, "access_token": tag } }).to_string()
    }

    async fn live_a_with_slot(e: &Env) -> String {
        let old = keyed_auth(A, "ws-a", "old");
        std::fs::write(e.live.join("auth.json"), &old).unwrap();
        let src = e.t.path().join("a.json");
        std::fs::write(&src, &old).unwrap();
        e.st.store.save_codex(A, &src).unwrap();
        e.st.poller.lock().await.poll_once(0).await;
        e.log.lock().unwrap().clear();
        old
    }

    async fn sign_in(e: &Env, probe: JsonProbe) {
        let (emit, _) = recorder();
        let ok = if cfg!(windows) { ["exit", "0"] } else { ["true", ""] };
        let job = begin_login(&e.st, e.t.path().join("login").join("1"), shell(&ok), &emit).await.unwrap();
        finish_login(&e.st, &probe, job, &emit).await;
    }

    fn slot_text(e: &Env, key: &str) -> String {
        let a = e.st.store.list(Service::Codex).into_iter().find(|a| a.key == key).unwrap();
        std::fs::read_to_string(a.dir.join("auth.json")).unwrap()
    }

    #[tokio::test]
    async fn fresh_sign_in_of_the_live_login_replaces_live_and_slot() {
        let e = env();
        live_a_with_slot(&e).await;
        let new = keyed_auth(A, "ws-a", "new");
        sign_in(&e, JsonProbe(A, new.clone())).await;
        e.st.poller.lock().await.poll_once(1).await;
        assert_eq!(slot_text(&e, A), new);
        assert_eq!(std::fs::read_to_string(e.live.join("auth.json")).unwrap(), new);
    }

    #[tokio::test]
    async fn sign_in_of_another_login_leaves_live_alone() {
        let e = env();
        let old = live_a_with_slot(&e).await;
        let b = keyed_auth(B, "ws-b", "new");
        sign_in(&e, JsonProbe(B, b.clone())).await;
        e.st.poller.lock().await.poll_once(1).await;
        assert_eq!(slot_text(&e, B), b);
        assert_eq!(slot_text(&e, A), old);
        assert_eq!(std::fs::read_to_string(e.live.join("auth.json")).unwrap(), old);
        let log = e.log.lock().unwrap().clone();
        assert!(log.iter().any(|s| s == "shutdown stored:b@x.com (pro)"));
        assert!(!log.iter().any(|s| s == "shutdown live" || s == "spawn live"), "{log:?}");
    }

    #[tokio::test]
    async fn shutdown_cancels_the_login_only_after_the_poller_stopped_and_runs_once() {
        let e = env();
        let (emit, _) = recorder();
        let long = if cfg!(windows) {
            shell(&["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 30"])
        } else {
            shell(&["sleep", "30"])
        };
        let job = begin_login(&e.st, e.t.path().join("login").join("1"), long, &emit).await.unwrap();
        let task = tokio::spawn({
            let (st, emit) = (e.st.clone(), emit.clone());
            async move { finish_login(&st, &LoginProbe(Some(A)), job, &emit).await }
        });
        let busy = e.st.poller.lock().await;
        assert!(!shutdown(&e.st).await);
        assert!(e.st.login.lock().await.is_some());
        drop(busy);
        assert!(shutdown(&e.st).await);
        tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
        assert!(e.st.login.lock().await.is_none());
        let t = Instant::now();
        assert!(shutdown(&e.st).await);
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn failed_update_quiescence_reopens_claude_operations_for_retry() {
        let mut e=env();let (accounts,target)=crate::claude::accounts::tests::setup(&e.t.path().join("claude"),usize::MAX);
        Arc::get_mut(&mut e.st).unwrap().claude=Some(accounts.clone());
        let busy=accounts.coordinator.gate.lock().await;
        assert!(!shutdown(&e.st).await);
        assert!(!accounts.coordinator.closed.load(Ordering::SeqCst));
        drop(busy);
        accounts.set_disabled(target.key,true).await.unwrap();
    }

    struct StuckProbe(Log);

    impl IdentityProbe for StuckProbe {
        async fn identity(&self, home: &Path) -> Result<Option<String>, RpcError> {
            std::fs::write(home.join("auth.json"), "fresh").unwrap();
            push(&self.0, "probing");
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(Some("late@x.com (free)".into()))
        }
    }

    #[tokio::test]
    async fn sign_in_cannot_start_during_a_same_provider_action() {
        let e = env();
        let _action = e.st.actions[index(Service::Codex)].lock().await;
        let (emit, _) = recorder();
        let home = e.t.path().join("login").join("blocked");
        let args = if cfg!(windows) { ["exit", "0"] } else { ["true", ""] };
        let result = begin_login(&e.st, home.clone(), shell(&args), &emit).await;
        assert_eq!(result.err().as_deref(), Some("Account operation busy; retry"));
        assert!(!home.exists());
    }

    #[tokio::test]
    async fn login_cancel_during_probe_saves_nothing() {
        let e = env();
        let (emit, events) = recorder();
        let dir = e.t.path().join("login").join("1");
        let ok = if cfg!(windows) { ["exit", "0"] } else { ["true", ""] };
        let job = begin_login(&e.st, dir.clone(), shell(&ok), &emit).await.unwrap();
        let probe_log: Log = Default::default();
        let task = tokio::spawn({
            let (st, emit, probe) = (e.st.clone(), emit.clone(), StuckProbe(probe_log.clone()));
            async move { finish_login(&st, &probe, job, &emit).await }
        });
        let probing = async {
            while probe_log.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), probing).await.unwrap();
        let other = e.t.path().join("login").join("2");
        let second = begin_login(&e.st, other.clone(), shell(&ok), &emit).await;
        assert_eq!(second.err(), Some("a sign-in is already running".to_string()));
        assert!(!other.exists());
        assert_eq!(cancel_login(&e.st, &emit).await, Ok(()));
        tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
        assert!(!dir.exists());
        assert!(e.st.login.lock().await.is_none());
        assert_eq!(e.st.store.list(Service::Codex).len(), 1);
        assert_eq!(done_events(&events), [LoginDone { ok: false, key: None, error: Some("cancelled".into()) }]);
    }

    #[tokio::test]
    #[ignore]
    async fn live_check_real_live_home_empty_store() {
        let t = tempfile::tempdir().unwrap();
        let mut p = Poller::new(Store::new(t.path().join("accounts")), AppServerFactory, accounts::live_home());
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let t0 = Instant::now();
        let s = p.poll_once(now()).await;
        let first = t0.elapsed();
        let t1 = Instant::now();
        let s2 = p.poll_once(now()).await;
        let second = t1.elapsed();
        p.shutdown_all().await;
        for (n, s) in [(1, &s), (2, &s2)] {
            println!(
                "poll {n}: accounts={} active={:?} saved={:?} windows={:?} error={:?}",
                s.accounts.len(),
                s.accounts.iter().map(|a| a.active).collect::<Vec<_>>(),
                s.accounts.iter().map(|a| a.saved).collect::<Vec<_>>(),
                s.accounts.iter().map(|a| a.windows.len()).collect::<Vec<_>>(),
                s.accounts.iter().map(|a| a.error.is_some()).collect::<Vec<_>>(),
            );
        }
        println!("first={first:?} second={second:?}");
        assert_eq!(s.accounts.len(), 1);
        let a = &s.accounts[0];
        assert!(a.active && !a.saved && !a.windows.is_empty() && a.error.is_none());
        assert!(second < Duration::from_secs(1));
    }
}
