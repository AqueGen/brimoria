use std::future::Future;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::watch;

use crate::codex::rpc::set_job_kill_on_close;
use crate::commands::{self, AppState};

pub const PLACEHOLDER_PUBKEY: &str = "REPLACE_WITH_PUBLIC_KEY";
const FIRST_CHECK: Duration = Duration::from_secs(30);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

pub fn enabled(pubkey: &str) -> bool {
    if pubkey == PLACEHOLDER_PUBKEY { return false; }
    STANDARD.decode(pubkey).ok().and_then(|key| String::from_utf8(key).ok())
        .is_some_and(|key| minisign_verify::PublicKey::decode(&key).is_ok())
}

pub fn delay_before_check(checks_done: u32) -> Duration {
    if checks_done == 0 { FIRST_CHECK } else { CHECK_EVERY }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Ready(String),
    Installing(String),
}

impl Phase {
    pub fn downloaded(&self, version: &str) -> Phase {
        match self {
            Phase::Installing(_) => self.clone(),
            _ => Phase::Ready(version.to_string()),
        }
    }

    pub fn begin_install(&self) -> Option<Phase> {
        match self {
            Phase::Ready(v) => Some(Phase::Installing(v.clone())),
            _ => None,
        }
    }

    pub fn install_failed(&self) -> Phase {
        match self {
            Phase::Installing(v) => Phase::Ready(v.clone()),
            _ => self.clone(),
        }
    }

    pub fn ready_version(&self) -> Option<&str> {
        match self {
            Phase::Ready(v) | Phase::Installing(v) => Some(v),
            Phase::Idle => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum InstallError {
    Busy,
    AfterShutdown(String),
}

pub async fn install_after_shutdown(
    shutdown: impl Future<Output = bool>,
    set_kill_on_close: impl Fn(bool) -> io::Result<()>,
    install: impl FnOnce() -> Result<(), String>,
) -> Result<(), InstallError> {
    if !shutdown.await {
        return Err(InstallError::Busy);
    }
    let r = match set_kill_on_close(false) {
        Ok(()) => install(),
        Err(e) => Err(e.to_string()),
    };
    r.map_err(InstallError::AfterShutdown)
}

pub struct UpdaterState {
    phase: Mutex<Phase>,
    payload: Mutex<Option<(Update, Vec<u8>)>>,
    configured: bool,
    schedule: Schedule,
    requests: Requests,
}

struct Schedule(watch::Sender<bool>);

impl Schedule {
    async fn wait(&self, changes: &mut watch::Receiver<bool>, delay: Duration) -> bool {
        if !*changes.borrow_and_update() {
            let _ = changes.changed().await;
            return false;
        }
        tokio::select! {
            biased;
            _ = changes.changed() => false,
            _ = tokio::time::sleep(delay) => *self.0.borrow(),
        }
    }
}

#[derive(Default)]
struct Requests {
    completed: std::sync::atomic::AtomicU64,
    last: tokio::sync::Mutex<Option<Check>>,
}

impl Requests {
    async fn run(&self, work: impl Future<Output = Check>) -> Check {
        use std::sync::atomic::Ordering;
        let ticket = self.completed.load(Ordering::Acquire);
        let mut last = self.last.lock().await;
        if ticket != self.completed.load(Ordering::Acquire)
            && let Some(result) = *last
        {
            return result;
        }
        let result = work.await;
        if result != Check::Skipped {
            *last = Some(result);
            self.completed.fetch_add(1, Ordering::Release);
        }
        result
    }
}

impl UpdaterState {
    pub fn new(configured: bool, automatic: bool) -> Self {
        Self {
            phase: Mutex::default(),
            payload: Mutex::default(),
            configured,
            schedule: Schedule(watch::channel(automatic).0),
            requests: Requests::default(),
        }
    }

    pub fn automatic(&self, automatic: bool) {
        self.schedule.0.send_if_modified(|enabled| {
            let changed = *enabled != automatic;
            *enabled = automatic;
            changed
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Check {
    Ready,
    Current,
    Failed,
    Unconfigured,
    Skipped,
}

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    version: String,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const DEADLINE: Duration = Duration::from_secs(300);

async fn check_and_download(app: &AppHandle, background: bool) -> Check {
    let (Some(state), Some(st)) = (app.try_state::<AppState>(), app.try_state::<UpdaterState>()) else { return Check::Skipped };
    let Ok(_permit) = state.operation() else { return Check::Skipped };
    if !st.configured { return Check::Unconfigured; }
    let may_start = || !background || *st.schedule.0.borrow();
    st.requests.run(async { tokio::time::timeout(DEADLINE, async {
        if lock(&st.phase).ready_version().is_some() { return Check::Ready; }
        if !may_start() { return Check::Skipped; }
        let Ok(updater) = app.updater_builder().timeout(REQUEST_TIMEOUT).build() else { return Check::Failed };
        let update = match updater.check().await {
            Ok(Some(update)) => update,
            Ok(None) => return Check::Current,
            Err(_) => return Check::Failed,
        };
        if !may_start() { return Check::Skipped; }
        let Ok(bytes) = update.download(|_, _| {}, || {}).await else { return Check::Failed };
        let version = update.version.clone();
        *lock(&st.payload) = Some((update, bytes));
        let mut phase = lock(&st.phase);
        *phase = phase.downloaded(&version);
        drop(phase);
        let _ = app.emit("update-ready", UpdateInfo { version });
        Check::Ready
    }).await.unwrap_or(Check::Failed) }).await
}

pub fn spawn_checks(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<UpdaterState>();
        let mut schedule = state.schedule.0.subscribe();
        let mut done = 0;
        loop {
            if !state.schedule.wait(&mut schedule, delay_before_check(done)).await {
                done = 0;
                continue;
            }
            match check_and_download(&app, true).await {
                Check::Ready | Check::Unconfigured => return,
                Check::Skipped => done = 0,
                _ => done = 1,
            }
        }
    });
}

#[tauri::command]
pub fn update_is_configured(up: State<'_, UpdaterState>) -> bool {
    up.configured
}

#[tauri::command]
pub async fn check_for_update(app: AppHandle) -> Check {
    check_and_download(&app, false).await
}

#[tauri::command]
pub fn get_update_state(up: State<'_, UpdaterState>) -> Option<UpdateInfo> {
    lock(&up.phase).ready_version().map(|v| UpdateInfo { version: v.to_string() })
}

#[tauri::command]
pub async fn install_update(app: AppHandle, st: State<'_, AppState>, up: State<'_, UpdaterState>) -> Result<(), String> {
    let _permit = st.operation().map_err(|_| "update_busy")?;
    {
        let mut phase = lock(&up.phase);
        let Some(next) = phase.begin_install() else {
            return Err("no update is ready".into());
        };
        *phase = next;
    }
    let Some((update, bytes)) = lock(&up.payload).take() else {
        let mut phase = lock(&up.phase);
        *phase = phase.install_failed();
        return Err("no update is ready".into());
    };
    let result =
        install_after_shutdown(commands::shutdown(&st), set_job_kill_on_close, || update.install(&bytes).map_err(|e| e.to_string())).await;
    match result {
        Ok(()) => {}
        Err(InstallError::Busy) => {
            *lock(&up.payload) = Some((update, bytes));
            let mut phase = lock(&up.phase);
            *phase = phase.install_failed();
            return Err("update_busy".into());
        }
        Err(InstallError::AfterShutdown(e)) => {
            eprintln!("update install failed after shutdown: {e}");
            app.restart();
        }
    }
    #[cfg(target_os = "macos")]
    app.restart();
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_or_empty_pubkey_disables_the_updater() {
        assert!(!enabled(PLACEHOLDER_PUBKEY));
        assert!(!enabled("  "));
        assert!(!enabled(&STANDARD.encode("fixture public key comment without a key")));
        let mut public_key = [0u8; 42];
        public_key[..2].copy_from_slice(b"Ed");
        assert!(enabled(&STANDARD.encode(format!("fixture public key\n{}", STANDARD.encode(public_key)))));
    }

    fn run(shutdown_done: bool, install: Result<(), String>) -> (Result<(), InstallError>, Vec<String>) {
        let log = std::cell::RefCell::new(Vec::new());
        let r = tauri::async_runtime::block_on(install_after_shutdown(
            async { shutdown_done },
            |on| {
                log.borrow_mut().push(format!("kill_on_close {on}"));
                Ok(())
            },
            || {
                log.borrow_mut().push("install".into());
                install
            },
        ));
        (r, log.into_inner())
    }

    #[test]
    fn install_waits_for_a_completed_shutdown() {
        assert_eq!(run(false, Ok(())), (Err(InstallError::Busy), vec![]));
        assert_eq!(run(true, Ok(())), (Ok(()), vec!["kill_on_close false".into(), "install".into()]));
        assert_eq!(
            run(true, Err("bad".into())),
            (
                Err(InstallError::AfterShutdown("bad".into())),
                vec!["kill_on_close false".into(), "install".into()]
            )
        );
    }

    #[test]
    fn schedule_is_30_seconds_then_every_6_hours() {
        assert_eq!(delay_before_check(0), Duration::from_secs(30));
        assert_eq!(delay_before_check(1), Duration::from_secs(6 * 3600));
        assert_eq!(delay_before_check(50), Duration::from_secs(6 * 3600));
    }

    #[tokio::test]
    async fn disabled_scheduler_waits_and_manual_checks_coalesce() {
        let state = UpdaterState::new(true, false);
        let mut updates = state.schedule.0.subscribe();
        assert!(tokio::time::timeout(Duration::from_millis(20), state.schedule.wait(&mut updates, Duration::ZERO)).await.is_err());
        let (started, waiting) = tokio::sync::oneshot::channel();
        let (finish, release) = tokio::sync::oneshot::channel();
        let first = state.requests.run(async {
            started.send(()).unwrap();
            release.await.unwrap();
            Check::Ready
        });
        let simultaneous = async {
            waiting.await.unwrap();
            let check = state.requests.run(async { panic!("simultaneous request started new work") });
            let completion = async {
                tokio::task::yield_now().await;
                finish.send(()).unwrap();
            };
            tokio::join!(check, completion).0
        };
        assert_eq!(tokio::join!(first, simultaneous), (Check::Ready, Check::Ready));
        assert_eq!(state.requests.run(async { Check::Failed }).await, Check::Failed);
        assert_eq!(state.requests.run(async { Check::Current }).await, Check::Current);
        state.automatic(true);
        assert!(state.schedule.wait(&mut updates, Duration::ZERO).await);
        let deferred = state.schedule.wait(&mut updates, CHECK_EVERY);
        let disable = async {
            tokio::task::yield_now().await;
            state.automatic(false);
        };
        assert!(!tokio::join!(deferred, disable).0);
    }

    #[test]
    fn phase_moves_idle_ready_installing_and_back_on_failure() {
        let p = Phase::Idle;
        assert_eq!(p.ready_version(), None);
        assert_eq!(p.begin_install(), None);
        let p = p.downloaded("0.2.0");
        assert_eq!(p, Phase::Ready("0.2.0".into()));
        let i = p.begin_install().unwrap();
        assert_eq!(i, Phase::Installing("0.2.0".into()));
        assert_eq!(i.begin_install(), None);
        assert_eq!(i.downloaded("0.3.0"), i);
        assert_eq!(i.ready_version(), Some("0.2.0"));
        assert_eq!(i.install_failed(), p);
        assert_eq!(p.downloaded("0.3.0"), Phase::Ready("0.3.0".into()));
    }
}
