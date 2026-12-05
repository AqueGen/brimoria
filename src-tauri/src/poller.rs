use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use crate::codex::accounts::{auth_missing, auth_stamp};
use crate::store::FileGeneration;

use futures::future::join_all;
use serde::Serialize;

use crate::automation::observation::{Attempt, Owner, Ownership, QuotaState, ServiceObservation, apply_policy};
use crate::automation::lifecycle::ActionError;
use crate::automation::settings::SettingsView;
use crate::claude::{http::{Failure, Health, Operation, RequestMetadata, Source}, usage::Usage};
use crate::codex::rpc::{CodexProcess, RpcError, spawn_error_text};
use crate::domain::{self, AccountLimits, LimitWindow, ResetCredit, Service, account_key};
use crate::store::{LoginId, Store, StoredAccount, login_id, same_login};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub service: Service,
    pub key: String,
    pub email: String,
    pub plan: String,
    pub active: bool,
    pub saved: bool,
    pub disabled: bool,
    pub windows: Vec<LimitWindow>,
    pub credits: Vec<ResetCredit>,
    pub blocked: bool,
    pub headroom: f64,
    pub free_at: Option<i64>,
    pub error: Option<String>,
    pub updated_at: i64,
    pub provider: Option<ProviderMetadata>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMetadata {
    pub id: Option<String>,
    pub alias: Option<String>,
    pub identity: Option<crate::claude::credentials::ClaudeIdentity>,
    pub usage: Option<crate::claude::usage::Usage>,
    pub health: crate::claude::http::Health,
    pub request: Option<crate::claude::http::RequestMetadata>,
    pub refresh: Option<crate::claude::refresh::RefreshState>,
    pub quota_state: QuotaState,
    pub verified: bool,
    pub available_credit_count: Option<u64>,
    #[serde(skip)]
    pub quota_observed: bool,
    pub credits_associated: bool,
    #[serde(skip)]
    pub fresh_for: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub accounts: Vec<AccountView>,
    pub taken_at: i64,
    pub observations: Vec<ServiceObservation>,
}

pub trait AccountClient: Send + Sync {
    fn account(&self) -> BoxFuture<'_, Result<Option<String>, RpcError>>;
    fn limits(&self) -> BoxFuture<'_, Result<AccountLimits, RpcError>>;
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, ()>;
    fn process_identity(&self) -> Option<(u32, u64)> { None }
}

pub trait ClientFactory: Send + Sync {
    fn spawn<'a>(&'a self, home: Option<&'a Path>) -> BoxFuture<'a, io::Result<Box<dyn AccountClient>>>;
    fn sessions_clear(&self, _owned: &[(u32, u64)]) -> bool { false }
}

pub struct AppServerFactory;

struct AppServerClient(CodexProcess);

impl AccountClient for AppServerClient {
    fn account(&self) -> BoxFuture<'_, Result<Option<String>, RpcError>> {
        Box::pin(async move { Ok(self.0.client.account().await?.map(|(email, plan)| account_key(&email, &plan))) })
    }
    fn limits(&self) -> BoxFuture<'_, Result<AccountLimits, RpcError>> {
        Box::pin(self.0.client.limits())
    }
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(self.0.shutdown())
    }
    #[cfg(windows)]
    fn process_identity(&self) -> Option<(u32, u64)> {
        self.0.process_identity()
    }
}

impl ClientFactory for AppServerFactory {
    fn sessions_clear(&self, owned: &[(u32, u64)]) -> bool {
        crate::codex::session_contract::native_clear(owned)
    }

    fn spawn<'a>(&'a self, home: Option<&'a Path>) -> BoxFuture<'a, io::Result<Box<dyn AccountClient>>> {
        Box::pin(async move {
            let p = CodexProcess::spawn(home)?;
            if let Err(e) = p.client.initialize().await {
                p.shutdown().await;
                return Err(io::Error::other(e.to_string()));
            }
            Ok(Box::new(AppServerClient(p)) as Box<dyn AccountClient>)
        })
    }
}

fn rpc_failure(e: &RpcError) -> (String, Failure) {
    match e {
        RpcError::Server(m) | RpcError::InvalidRequest(m) if matches!(m.as_str(),
            "codex account authentication required" | "codex account authentication required to read rate limits"
        ) => ("needs login".into(), Failure::Unauthorized),
        RpcError::Timeout => (e.to_string(), Failure::Timeout),
        RpcError::Closed => (e.to_string(), Failure::AppServer),
        RpcError::UnsupportedIdentity => (e.to_string(), Failure::Unavailable),
        RpcError::MethodNotFound => (e.to_string(), Failure::Unavailable),
        RpcError::InvalidRequest(_) => (e.to_string(), Failure::InvalidResponse),
        RpcError::Server(_) => ("codex app-server request failed".into(), Failure::AppServer),
        RpcError::Io(_) => ("codex app-server I/O error".into(), Failure::AppServer),
        RpcError::Protocol(_) => ("unexpected codex app-server reply".into(), Failure::InvalidResponse),
    }
}

#[derive(Default)]
struct Slot {
    client: Option<Box<dyn AccountClient>>,
    stopping: Option<tokio::task::JoinHandle<()>>,
    failures: u32,
    retry_at: i64,
    error: Option<String>,
    limits: Option<AccountLimits>,
    last_success: Option<i64>,
    last_request: Option<(i64, Operation)>,
    request_failure: Option<Failure>,
    verified: bool,
    attempt: Attempt,
    generation: Option<FileGeneration>,
    unsupported_identity: bool,
}

impl Slot {
    async fn ensure(&mut self, factory: &dyn ClientFactory, home: &Path, now: i64) -> bool {
        if self.stopping.is_some() {
            self.stop().await;
        }
        if self.client.is_some() {
            return true;
        }
        if now < self.retry_at {
            return false;
        }
        match factory.spawn(Some(home)).await {
            Ok(c) => {
                self.client = Some(c);
                true
            }
            Err(e) => {
                self.fail(if e.kind()==io::ErrorKind::NotFound {spawn_error_text(&e)} else {"could not start codex app-server".into()}, now).await;
                false
            }
        }
    }

    async fn fail(&mut self, msg: String, now: i64) {
        self.stop().await;
        self.failures += 1;
        self.retry_at = now + match self.failures {
            1 => 5,
            2 => 30,
            _ => 120,
        };
        self.error = Some(msg);
    }

    fn succeed(&mut self) {
        self.failures = 0;
        self.retry_at = 0;
        self.error = None;
        self.request_failure = None;
    }

    async fn identity(&mut self, now: i64) -> Option<Option<String>> {
        self.last_request = Some((now, Operation::Profile));
        self.unsupported_identity = false;
        let r = self.client.as_ref()?.account().await;
        match r {
            Ok(k) => {
                if k.is_some() {
                    self.error = None;
                    self.request_failure = None;
                } else {
                    self.succeed();
                }
                Some(k)
            }
            Err(e) => {
                self.unsupported_identity = e == RpcError::UnsupportedIdentity;
                if !self.unsupported_identity {
                    self.attempt = Attempt::Failed;
                }
                let (message, failure) = rpc_failure(&e);
                self.request_failure = Some(failure);
                self.fail(message, now).await;
                None
            }
        }
    }

    async fn read_limits(&mut self, now: i64, owner: Option<&LoginId>) {
        let Some(c) = self.client.as_ref() else { return };
        self.last_request = Some((now, Operation::Usage));
        match c.limits().await {
            Ok(l) if l.account_id.as_deref().is_some_and(|id| owner.is_none_or(|owner| owner.account_id != id)) => {
                self.verified = false;
                self.attempt = Attempt::Failed;
                self.request_failure = Some(Failure::InvalidResponse);
                self.fail("codex quota account is unconfirmed".into(), now).await;
            }
            Ok(mut l) if l.windows.is_empty() && l.usage_allowed != Some(false) => {
                self.attempt = Attempt::Failed;
                self.request_failure = Some(Failure::InvalidResponse);
                if let Some(previous) = &self.limits {
                    l.windows = previous.windows.clone();
                }
                self.limits = Some(l);
                self.fail("codex quota readings are unavailable".into(), now).await;
            }
            Ok(l) => {
                self.attempt = Attempt::QuotaRead;
                self.limits = Some(l);
                self.last_success = Some(now);
                self.succeed();
            }
            Err(e) => {
                self.attempt = Attempt::Failed;
                let (message, failure) = rpc_failure(&e);
                self.request_failure = Some(failure);
                self.fail(message, now).await;
            }
        }
    }

    async fn stop(&mut self) {
        if let Some(c) = self.client.take() {
            self.stopping = Some(tokio::spawn(c.shutdown()));
        }
        if let Some(shutdown) = &mut self.stopping {
            let _ = shutdown.await;
            self.stopping = None;
        }
    }
}

pub struct Poller {
    store: Store,
    factory: Box<dyn ClientFactory>,
    live_home: PathBuf,
    live: Slot,
    live_key: Option<Option<String>>,
    live_stamp: Option<FileGeneration>,
    live_login: Option<LoginId>,
    stored: HashMap<String, Slot>,
    generation: u64,
}

fn view(key: &str, active: bool, saved: bool, disabled: bool, slot: Option<&Slot>, now: i64) -> AccountView {
    let (base, nth) = match key.rsplit_once(" #") {
        Some((b, n)) if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) => (b, Some(n)),
        _ => (key, None),
    };
    let (email, mut plan) = base
        .split_once(" (")
        .map(|(e, p)| (e.to_string(), p.strip_suffix(')').unwrap_or(p).to_string()))
        .unwrap_or_else(|| (base.to_string(), String::new()));
    if let Some(n) = nth {
        plan = format!("{plan} #{n}").trim().to_string();
    }
    let limits = slot.and_then(|s| s.limits.as_ref()).filter(|_| !disabled || active);
    AccountView {
        service: Service::Codex,
        key: key.to_string(),
        email,
        plan,
        active,
        saved,
        disabled,
        windows: limits
            .map(|l| {
                l.windows
                    .iter()
                    .map(|w| LimitWindow { used_percent: domain::effective_used(w, now), ..w.clone() })
                    .collect()
            })
            .unwrap_or_default(),
        credits: limits.map(|l| l.credits.clone()).unwrap_or_default(),
        blocked: false,
        headroom: 0.0,
        free_at: None,
        error: slot.and_then(|s| s.error.clone()),
        updated_at: slot.filter(|_| limits.is_some()).and_then(|s| s.last_success).unwrap_or(0),
        provider: None,
    }
}

impl Poller {
    pub fn new(store: Store, factory: impl ClientFactory + 'static, live_home: PathBuf) -> Self {
        Poller {
            store,
            factory: Box::new(factory),
            live_home,
            live: Slot::default(),
            live_key: None,
            live_stamp: None,
            live_login: None,
            stored: HashMap::new(),
            generation: 0,
        }
    }

    pub async fn reset_live(&mut self) {
        self.live.stop().await;
        self.live = Slot::default();
        self.live_key = None;
        self.live_login = None;
    }

    #[cfg(test)]
    pub async fn poll_once(&mut self, now: i64) -> Snapshot {
        self.poll_with_policy(now, &SettingsView::default()).await.unwrap()
    }

    pub(crate) async fn poll_with_policy(&mut self, now: i64, settings: &SettingsView) -> Option<Snapshot> {
        self.live.attempt = Attempt::Skipped;
        self.live.verified = false;
        let stamp = auth_stamp(&self.live_home);
        if self.live_key.is_some() && stamp != self.live_stamp {
            self.live.stop().await;
            self.live_key = None;
            self.live_login = None;
            self.live.limits = None;
            self.live.last_success = None;
        }
        let factory = &*self.factory;
        let mut fresh = self.live_key.is_some();
        let mut reread = false;
        if self.live.ensure(factory, &self.live_home, now).await
            && let Some(k) = self.live.identity(now).await
        {
            let login = k.as_deref().and_then(|k| login_id(&self.live_home, k));
            if self.live_key.as_ref() != Some(&k) {
                self.live.limits = None;
                self.live.last_success = None;
                reread = true;
            }
            self.live.verified = k.is_some();
            self.live_login = login;
            self.live_key = Some(k);
            self.live_stamp = stamp;
            fresh = true;
        }
        if self.live.unsupported_identity {
            self.live_key = None;
            self.live_login = None;
            self.live.limits = None;
            self.live.last_success = None;
            fresh = false;
        }
        let live_key = self.live_key.clone().flatten();
        let signed_out = self.live_key == Some(None) && auth_missing(&self.live_home);
        if live_key.is_none() && !signed_out {
            fresh = false;
        }
        if live_key.is_some() {
            self.live.read_limits(now, self.live_login.as_ref()).await;
        }
        if auth_stamp(&self.live_home) != stamp {
            self.reset_live().await;
            self.shutdown_all().await;
            return None;
        }

        let mut accounts = self.store.list(Service::Codex);
        let live_login = self.live_login.as_ref();
        let is_live = |a: &StoredAccount| {
            live_key.as_deref().is_some_and(|k| same_login(&a.key, login_id(&a.dir, &a.key).as_ref(), k, live_login))
        };
        let live_token_email = crate::store::credential_email(&self.live_home);
        let keep: HashMap<String, PathBuf> = accounts
            .iter()
            .filter(|a| !a.disabled && !is_live(a))
            .filter(|a| live_key.as_deref().is_none_or(|key| {
                let token_email = crate::store::credential_email(&a.dir);
                let workspace = crate::store::workspace_id(&a.dir);
                if token_email.is_some() && token_email == live_token_email
                    && (workspace.is_none() || live_login.is_none_or(|live| workspace.as_deref() == Some(live.account_id.as_str())))
                {
                    return false;
                }
                match (live_login, login_id(&a.dir, &a.key)) {
                    (Some(live), Some(saved)) => saved.account_id != live.account_id
                        || (saved.email != live.email && token_email.is_some()),
                    _ => {
                        let live_email = key.split(" (").next().unwrap_or(key);
                        let saved_email = a.key.split(" (").next().unwrap_or(&a.key);
                        !live_email.eq_ignore_ascii_case(saved_email)
                    }
                }
            }))
            .map(|a| (a.key.clone(), a.dir.clone()))
            .collect();
        let mut gone: Vec<Slot> = self.stored.extract_if(|k, _| !keep.contains_key(k)).map(|(_, s)| s).collect();
        join_all(gone.iter_mut().map(Slot::stop)).await;
        if reread
            && let Some(stamp) = stamp
            && let (Some(k), Some(id)) = (live_key.as_deref(), live_login)
            && self.store.codex_slot_for(k, &self.live_home).is_some_and(|a| login_id(&a.dir, &a.key).as_ref() == Some(id))
        {
            if self.store.save_codex_login_checked(k, &self.live_home, stamp).is_err() {
                eprintln!("brimoria: could not save the refreshed live login");
            }
            accounts = self.store.list(Service::Codex);
        }
        if fresh {
            for k in keep.keys() {
                self.stored.entry(k.clone()).or_default();
            }
            join_all(self.stored.iter_mut().map(|(k, slot)| {
                let dir = keep[k].as_path();
                async move {
                    slot.attempt = Attempt::Skipped;
                    slot.verified = false;
                    let stamp = auth_stamp(dir);
                    if slot.generation != stamp {
                        slot.stop().await;
                        *slot = Slot { generation: stamp, ..Slot::default() };
                    }
                    if slot.ensure(factory, dir, now).await {
                        let expected = login_id(dir, k);
                        match slot.identity(now).await {
                            Some(Some(key)) if same_login(k, expected.as_ref(), &key, login_id(dir, &key).as_ref()) => {
                                slot.verified = true;
                                slot.read_limits(now, expected.as_ref()).await;
                            }
                            Some(None) => {
                                slot.request_failure = Some(Failure::Unauthorized);
                                slot.fail("needs login".into(), now).await;
                            }
                            Some(Some(_)) => {
                                slot.request_failure = Some(Failure::InvalidResponse);
                                slot.fail("codex account identity is unconfirmed".into(), now).await;
                            }
                            None => (),
                        }
                        if auth_stamp(dir) != stamp {
                            slot.stop().await;
                            *slot = Slot::default();
                        }
                    }
                }
            }))
            .await;
        } else {
            for slot in self.stored.values_mut() {
                slot.attempt = Attempt::Skipped;
                slot.verified = false;
            }
            join_all(self.stored.values_mut().map(Slot::stop)).await;
        }
        if auth_stamp(&self.live_home) != stamp {
            self.reset_live().await;
            self.shutdown_all().await;
            return None;
        }

        let active_dir = accounts.iter()
            .find(|a| live_key.as_deref() == Some(a.key.as_str()) && is_live(a))
            .or_else(|| accounts.iter().find(|a| is_live(a)))
            .map(|a| &a.dir);
        let mut views: Vec<AccountView> = accounts
            .iter()
            .map(|a| {
                let active = active_dir == Some(&a.dir);
                let slot = if active { Some(&self.live) } else { self.stored.get(&a.key) };
                view(&a.key, active, true, a.disabled, slot, now)
            })
            .collect();
        if let Some(k) = live_key.as_deref().filter(|_| !views.iter().any(|v| v.active)) {
            views.push(view(k, true, false, false, Some(&self.live), now));
        }
        views.sort_by(|a, b| b.active.cmp(&a.active).then_with(|| a.key.cmp(&b.key)));
        for v in &mut views {
            let meta=if v.saved {self.store.metadata(Service::Codex,&v.key).ok()} else {None};
            let slot = if v.active { Some(&self.live) } else { self.stored.get(&v.key) };
            let limits = slot.and_then(|slot| slot.limits.as_ref());
            let requested = slot.and_then(|s| s.last_request);
            let verified = slot.is_some_and(|s| s.verified) && v.error.as_deref() != Some("needs login");
            let quota_observed = slot.is_some_and(|s| s.attempt == Attempt::QuotaRead);
            let health = if v.error.as_deref() == Some("needs login") {
                Health::NeedsLogin
            } else if !v.active && (!fresh || v.disabled || slot.is_none())
                || v.error.as_deref() == Some(crate::codex::rpc::CODEX_NOT_FOUND)
            {
                Health::Paused
            } else if verified && quota_observed {
                Health::Fresh
            } else if v.error.as_deref().is_some_and(|e| e.contains("unconfirmed")) {
                Health::UnknownIdentity
            } else if limits.is_some() {
                Health::Stale
            } else {
                Health::Unavailable
            };
            v.provider=Some(ProviderMetadata {
                id:meta.as_ref().map(|m|m.id.to_string()),alias:meta.and_then(|m|m.alias),identity:None,usage:limits.map(Usage::from),
                health,
                request:requested.map(|(timestamp, operation)|RequestMetadata {operation,source:Source::CodexAppServer,timestamp,outcome:slot.and_then(|s| s.request_failure),status:None,last_success:slot.and_then(|s| s.last_success),retry_at:slot.filter(|s| s.retry_at > now).map(|s|s.retry_at)}),refresh:None,
                quota_state: QuotaState::Unknown, verified, quota_observed,
                available_credit_count: limits.and_then(|l| l.available_credit_count),
                credits_associated: limits.is_some_and(|l| l.account_id.is_some()),
                fresh_for: 0,
            });
            apply_policy(v, settings, now);
        }
        self.generation += 1;
        let owner = self.live_login.clone().map(Owner::Codex)
            .or_else(|| live_key.map(Owner::LegacyCodex));
        let ownership = if owner.is_some() { Ownership::Verified }
            else if signed_out { Ownership::SignedOut }
            else { Ownership::Unknown };
        let attempt = if self.live.attempt == Attempt::Failed && views.iter().any(|v| v.active && v.disabled) {
            Attempt::Skipped
        } else {
            self.live.attempt
        };
        Some(Snapshot { accounts: views, taken_at: now, observations: vec![ServiceObservation {
            service: Service::Codex, generation: self.generation, settings_revision: settings.policy_revision,
            observed_at: now, ownership, owner, consecutive_failures: 0, attempt,
        }] })
    }

    pub fn live_home(&self) -> &Path {
        &self.live_home
    }

    pub fn live_key(&self) -> Option<Option<String>> {
        self.live_key.clone()
    }

    pub(crate) fn sessions_clear(&self) -> bool {
        let owners: Vec<_> = std::iter::once(&self.live).chain(self.stored.values())
            .filter_map(|slot| slot.client.as_ref()?.process_identity()).collect();
        self.factory.sessions_clear(&owners)
    }

    pub(crate) fn retry_deadline(&self, now: i64) -> Option<i64> {
        std::iter::once(&self.live).chain(self.stored.values())
            .map(|slot| slot.retry_at).filter(|deadline| *deadline > now).min()
    }

    pub(crate) fn current_owner(&self, account: &AccountView, observed: &ServiceObservation) -> Option<LoginId> {
        if self.generation != observed.generation || auth_stamp(&self.live_home) != self.live_stamp {
            return None;
        }
        if account.active {
            let Some(Owner::Codex(expected)) = &observed.owner else { return None };
            return login_id(&self.live_home, &account.key).filter(|owner| owner == expected);
        }
        let id = uuid::Uuid::parse_str(account.provider.as_ref()?.id.as_deref()?).ok()?;
        let saved = self.store.find_saved(Service::Codex, id).ok().flatten()
            .filter(|saved| !saved.disabled && saved.key == account.key)?;
        let slot = self.stored.get(&account.key)?;
        let owner = login_id(&saved.dir, &account.key)?;
        let inactive = match &observed.owner {
            Some(Owner::Codex(active)) => active != &owner,
            None => observed.ownership == Ownership::SignedOut && auth_missing(&self.live_home),
            _ => false,
        };
        (inactive && slot.verified && slot.generation == auth_stamp(&saved.dir)).then_some(owner)
    }

    pub(crate) async fn strategy_switch(
        &mut self,
        probe: &impl crate::codex::accounts::IdentityProbe,
        observed: &ServiceObservation,
        id: uuid::Uuid,
        history: Option<&crate::journal::SwitchHistory>,
        check: impl Fn() -> Result<(), ActionError> + Send + Sync,
    ) -> Result<bool, ActionError> {
        use crate::codex::accounts::{SwitchError, switch_recorded};
        check()?;
        if self.generation != observed.generation || auth_stamp(&self.live_home) != self.live_stamp {
            return Err(ActionError::Superseded);
        }
        let target = self.store.find_saved(Service::Codex, id).ok().flatten()
            .filter(|target| !target.disabled).ok_or(ActionError::Superseded)?;
        let target_stamp = auth_stamp(&target.dir);
        let target_owner = login_id(&target.dir, &target.key).ok_or(ActionError::VerificationFailed)?;
        let slot = self.stored.get(&target.key).ok_or(ActionError::Superseded)?;
        if !slot.verified || slot.generation != target_stamp {
            return Err(ActionError::Superseded);
        }
        let live_stamp = self.live_stamp;
        let active_slot = self.live_key.as_ref().and_then(|key| key.as_ref())
            .and_then(|key| self.store.codex_slot_for(key, &self.live_home));
        if let Some(active_slot) = active_slot {
            self.stop_key(&active_slot.key).await;
        }
        self.shutdown_for_switch(&target.key).await;
        switch_recorded(&self.store, probe, &self.live_home, &target.key, history, |stored, key| {
            if crate::codex::accounts::refresh_due(&self.live_home, crate::poller::unix_now()) && !self.sessions_clear() {
                return Err(ActionError::UnsafeSession);
            }
            let owner_matches = match (&observed.owner, key) {
                (Some(Owner::Codex(expected)), Some(key)) =>
                    login_id(&self.live_home, key).as_ref() == Some(expected),
                (None, None) => observed.ownership == Ownership::SignedOut && auth_missing(&self.live_home),
                _ => false,
            };
            if !owner_matches
                || auth_stamp(&self.live_home) != live_stamp
                || auth_stamp(&stored.dir) != target_stamp
                || login_id(&stored.dir, &stored.key).as_ref() != Some(&target_owner)
                || !self.store.find_saved(Service::Codex, id).ok().flatten()
                    .is_some_and(|target| !target.disabled && target.dir == stored.dir)
            {
                return Err(ActionError::Superseded);
            }
            check()
        }).await.map_err(|err| match err {
            SwitchError::Preflight(reason) => reason,
            _ => ActionError::VerificationFailed,
        })
    }

    pub async fn shutdown_for_switch(&mut self, target_key: &str) {
        self.reset_live().await;
        self.stop_key(target_key).await;
    }

    pub async fn stop_key(&mut self, key: &str) {
        if let Some(s) = self.stored.get_mut(key) {
            s.stop().await;
        }
    }

    pub async fn shutdown_all(&mut self) {
        self.live.stop().await;
        join_all(self.stored.values_mut().map(Slot::stop)).await;
    }
}

pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub(crate) fn merge_snapshot(last:&std::sync::RwLock<Snapshot>,service:Service,mut snap:Snapshot)->Snapshot {
    let mut combined=last.write().unwrap_or_else(|e|e.into_inner());
    if let Some(mut observation) = snap.observations.drain(..).find(|o| o.service == service) {
        if !observation.accept(combined.observations.iter().find(|o| o.service == service)) {
            return combined.clone();
        }
        combined.observations.retain(|o| o.service != service);
        combined.observations.push(observation);
    }
    combined.accounts.retain(|a|a.service!=service);
    combined.accounts.extend(snap.accounts.into_iter().filter(|a|a.service==service));
    combined.taken_at=combined.taken_at.max(snap.taken_at);
    combined.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{LimitWindow, account_key};
    use std::collections::HashMap;
    use std::path::PathBuf;

    #[tokio::test]
    async fn shutdown_remains_tracked_when_the_first_wait_times_out() {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        struct SlowShutdown(tokio::sync::oneshot::Receiver<()>, Arc<AtomicBool>);
        impl AccountClient for SlowShutdown {
            fn account(&self) -> BoxFuture<'_, Result<Option<String>, RpcError>> { Box::pin(async { Ok(None) }) }
            fn limits(&self) -> BoxFuture<'_, Result<AccountLimits, RpcError>> { Box::pin(async { Err(RpcError::Closed) }) }
            fn shutdown(self: Box<Self>) -> BoxFuture<'static, ()> {
                Box::pin(async move {
                    if self.0.await.is_ok() {
                        self.1.store(true, Ordering::SeqCst);
                    }
                })
            }
        }
        let (release, blocked) = tokio::sync::oneshot::channel();
        let finished = Arc::new(AtomicBool::new(false));
        let mut slot = Slot { client: Some(Box::new(SlowShutdown(blocked, finished.clone()))), ..Default::default() };
        assert!(tokio::time::timeout(std::time::Duration::from_millis(20), slot.stop()).await.is_err());
        assert!(release.send(()).is_ok());
        slot.stop().await;
        assert!(finished.load(Ordering::SeqCst));
    }
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Default)]
    struct World {
        live_key: Option<String>,
        spawned: Vec<PathBuf>,
        shut: Vec<PathBuf>,
        shut_auth: Vec<(PathBuf, String)>,
        spawn_err: HashMap<PathBuf, io::ErrorKind>,
        limits_err: HashMap<PathBuf, RpcError>,
        limits: HashMap<PathBuf, AccountLimits>,
        delay: HashMap<PathBuf, Duration>,
        reads: Vec<PathBuf>,
        in_flight: usize,
        peak: usize,
        unsafe_session: bool,
    }

    type Shared = Arc<Mutex<World>>;

    struct FakeFactory {
        w: Shared,
        live: PathBuf,
    }

    struct FakeClient {
        w: Shared,
        home: PathBuf,
        live: bool,
    }

    fn default_limits() -> AccountLimits {
        AccountLimits {
            windows: vec![LimitWindow { kind: "5h".into(), used_percent: 10.0, resets_at: None }],
            usage_allowed: Some(true), available_credit_count: None, account_id: None,
            credits: vec![],
        }
    }

    impl AccountClient for FakeClient {
        fn account(&self) -> BoxFuture<'_, Result<Option<String>, RpcError>> {
            let r = if self.live { self.w.lock().unwrap().live_key.clone() } else { std::fs::read_to_string(self.home.join("key.txt")).ok() };
            Box::pin(async move { Ok(r) })
        }
        fn limits(&self) -> BoxFuture<'_, Result<AccountLimits, RpcError>> {
            let mut w = self.w.lock().unwrap();
            w.reads.push(self.home.clone());
            let r = match w.limits_err.get(&self.home) {
                Some(e) => Err(e.clone()),
                None => Ok(w.limits.get(&self.home).cloned().unwrap_or_else(default_limits)),
            };
            let d = w.delay.get(&self.home).copied();
            w.in_flight += 1;
            w.peak = w.peak.max(w.in_flight);
            drop(w);
            let shared = self.w.clone();
            Box::pin(async move {
                if let Some(d) = d {
                    tokio::time::sleep(d).await;
                }
                shared.lock().unwrap().in_flight -= 1;
                r
            })
        }
        fn shutdown(self: Box<Self>) -> BoxFuture<'static, ()> {
            let mut w = self.w.lock().unwrap();
            w.shut.push(self.home.clone());
            w.shut_auth.push((self.home.clone(), std::fs::read_to_string(self.home.join("auth.json")).unwrap_or_default()));
            Box::pin(async {})
        }
    }

    impl ClientFactory for FakeFactory {
        fn sessions_clear(&self, _: &[(u32, u64)]) -> bool {
            !self.w.lock().unwrap().unsafe_session
        }

        fn spawn<'a>(&'a self, home: Option<&'a Path>) -> BoxFuture<'a, io::Result<Box<dyn AccountClient>>> {
            let home = home.unwrap().to_path_buf();
            let mut w = self.w.lock().unwrap();
            w.spawned.push(home.clone());
            let r: io::Result<Box<dyn AccountClient>> = match w.spawn_err.get(&home) {
                Some(k) => Err(io::Error::new(*k, "spawn failed")),
                None => Ok(Box::new(FakeClient { w: self.w.clone(), live: home == self.live, home })),
            };
            Box::pin(async move { r })
        }
    }

    const A: &str = "a@x.com (plus)";
    const B: &str = "b@x.com (pro)";
    #[tokio::test]
    async fn accepted_codex_attempts_count_once_and_unknown_permission_cannot_establish_recovery() {
        let mut e = env(&[A, B], Some(A));
        let last = std::sync::RwLock::new(Snapshot::default());
        let read = |snapshot: &Snapshot| snapshot.observations.iter().find(|o| o.service == Service::Codex).unwrap().consecutive_failures;
        let snap = e.poller.poll_once(100).await;
        assert_eq!(read(&merge_snapshot(&last, Service::Codex, snap)), 0);
        e.w.lock().unwrap().limits_err.insert(e.live.clone(), RpcError::Timeout);
        let failed = e.poller.poll_once(110).await;
        let combined = merge_snapshot(&last, Service::Codex, failed.clone());
        assert_eq!(read(&combined), 1);
        let stale = view(&combined, A);
        assert_eq!(stale.headroom, 0.0);
        assert_eq!(stale.updated_at, 100);
        assert_eq!(stale.provider.as_ref().unwrap().health, Health::Stale);
        assert_eq!(read(&merge_snapshot(&last, Service::Codex, failed.clone())), 1);
        assert_eq!(read(&merge_snapshot(&last, Service::Codex, e.poller.poll_once(111).await)), 1);
        assert_eq!(read(&merge_snapshot(&last, Service::Claude, Snapshot { taken_at: 1000, ..Snapshot::default() })), 1);
        assert_eq!(read(&merge_snapshot(&last, Service::Codex, failed)), 1);
        assert_eq!(read(&merge_snapshot(&last, Service::Codex, e.poller.poll_once(115).await)), 2);
        {
            let mut w = e.w.lock().unwrap();
            w.limits_err.clear();
            w.limits.insert(e.live.clone(), AccountLimits { usage_allowed: Some(false), ..default_limits() });
        }
        let blocked = merge_snapshot(&last, Service::Codex, e.poller.poll_once(145).await);
        assert_eq!(read(&blocked), 0);
        assert_eq!(view(&blocked, A).provider.as_ref().unwrap().quota_state, QuotaState::Exhausted);
        e.w.lock().unwrap().limits.get_mut(&e.live).unwrap().usage_allowed = None;
        let unknown = merge_snapshot(&last, Service::Codex, e.poller.poll_once(146).await);
        assert_eq!(view(&unknown, A).provider.as_ref().unwrap().quota_state, QuotaState::Unknown);
        assert_eq!(view(&unknown, A).headroom, 0.0);
        assert_eq!(view(&unknown, A).error, None);
        e.w.lock().unwrap().limits.get_mut(&e.live).unwrap().usage_allowed = Some(true);
        let recovered = merge_snapshot(&last, Service::Codex, e.poller.poll_once(147).await);
        assert_eq!(view(&recovered, A).provider.as_ref().unwrap().quota_state, QuotaState::Usable);
        assert_eq!(recovered.taken_at, 1000);
        assert_eq!(e.spawns(&e.dir(A)), 0);
        e.poller.store.set_disabled(Service::Codex, A, true).unwrap();
        e.w.lock().unwrap().limits_err.insert(e.live.clone(), RpcError::Timeout);
        let disabled = merge_snapshot(&last, Service::Codex, e.poller.poll_once(148).await);
        assert_eq!(read(&disabled), 0);
        assert!(view(&disabled, A).active && view(&disabled, A).disabled);
    }

    #[tokio::test]
    async fn auth_file_without_identity_does_not_allow_saved_copy_reads() {
        let mut env = env(&[A], None);
        std::fs::create_dir(&env.live).unwrap();
        std::fs::write(env.live.join("auth.json"), b"{}").unwrap();
        let snapshot = env.poller.poll_once(100).await;
        assert_eq!(snapshot.observations[0].ownership, Ownership::Unknown);
        assert_eq!(view(&snapshot, A).provider.as_ref().unwrap().health, Health::Paused);
        assert_eq!(env.spawns(&env.dir(A)), 0);
    }

    #[tokio::test]
    async fn mismatched_codex_usage_owner_cannot_rank_or_associate_credits() {
        let mut e = env(&[A], Some(A));
        e.write(&e.live, &auth("expected", "synthetic"));
        e.w.lock().unwrap().limits.insert(e.live.clone(), AccountLimits {
            account_id: Some("different".into()), ..default_limits()
        });
        let snap = e.poller.poll_once(100).await;
        let provider = view(&snap, A).provider.as_ref().unwrap();
        assert_eq!(provider.health, Health::UnknownIdentity);
        assert_eq!(provider.quota_state, QuotaState::Unknown);
        assert!(!provider.verified && !provider.credits_associated);
        assert!(!serde_json::to_string(&snap).unwrap().contains("different"));
    }

    #[tokio::test]
    async fn app_server_errors_are_allowlisted_without_http_status_or_raw_text() {
        let mut e=env(&[A],Some(A));e.w.lock().unwrap().limits_err.insert(e.live.clone(),RpcError::Protocol("synthetic-secret-sentinel".into()));
        let s=e.poller.poll_once(100).await;let serialized=serde_json::to_string(&s).unwrap();
        assert!(!serialized.contains("synthetic-secret-sentinel"));
        let metadata=view(&s,A).provider.as_ref().unwrap();assert!(metadata.request.as_ref().unwrap().status.is_none());assert!(matches!(metadata.request.as_ref().unwrap().source,crate::claude::http::Source::CodexAppServer));
    }
    const C: &str = "c@x.com (team)";

    struct Env {
        _t: tempfile::TempDir,
        w: Shared,
        live: PathBuf,
        poller: Poller,
        dirs: HashMap<&'static str, PathBuf>,
    }

    fn env(keys: &[&'static str], live_key: Option<&str>) -> Env {
        let t = tempfile::tempdir().unwrap();
        let store = Store::new(t.path().join("store"));
        let auth = t.path().join("auth.json");
        std::fs::write(&auth, "{}").unwrap();
        let dirs = keys.iter().map(|k| (*k, store.save_codex(k, &auth).unwrap())).collect();
        let live = t.path().join("live");
        let w: Shared = Arc::new(Mutex::new(World { live_key: live_key.map(String::from), ..World::default() }));
        let poller = Poller::new(store, FakeFactory { w: w.clone(), live: live.clone() }, live.clone());
        Env { _t: t, w, live, poller, dirs }
    }

    impl Env {
        fn dir(&self, k: &str) -> PathBuf {
            self.dirs[k].clone()
        }
        fn spawns(&self, home: &Path) -> usize {
            self.w.lock().unwrap().spawned.iter().filter(|h| *h == home).count()
        }
        fn shuts(&self, home: &Path) -> usize {
            self.w.lock().unwrap().shut.iter().filter(|h| *h == home).count()
        }
    }

    fn view<'a>(s: &'a Snapshot, key: &str) -> &'a AccountView {
        s.accounts.iter().find(|a| a.key == key).unwrap()
    }

    struct FileProbe;

    impl crate::codex::accounts::IdentityProbe for FileProbe {
        async fn identity(&self, home: &Path) -> Result<Option<String>, RpcError> {
            Ok([A, B].into_iter().find(|key| {
                login_id(home, key).is_some_and(|id| id.account_id == key[..1])
            }).map(String::from))
        }
    }

    #[tokio::test]
    async fn automation_confirms_one_codex_switch_and_rejects_superseded_or_unsafe_work() {
        use crate::automation::{decision::Mode, settings::{Change, Settings}};
        use crate::commands::{AppState, run_strategy};

        for race in ["clear", "external", "removed", "disabled", "policy", "recovery", "shutdown", "manual"] {
            let mut env = env(&[A, B], Some(A));
            std::fs::create_dir(&env.live).unwrap();
            for (key, home) in [(A, env.live.clone()), (A, env.dir(A)), (B, env.dir(B))] {
                let fixture = serde_json::json!({"tokens":{"account_id":&key[..1]}});
                std::fs::write(home.join("auth.json"), fixture.to_string()).unwrap();
            }
            env.w.lock().unwrap().limits.insert(env.live.clone(), AccountLimits {
                usage_allowed: Some(false), ..default_limits()
            });
            let saved = env.poller.store.root.clone();
            let settings = Arc::new(Settings::load(env._t.path().join("settings.json")));
            let mut snapshot = env.poller.poll_once(unix_now()).await;
            let other = ServiceObservation {
                service: Service::Claude, generation: 1, settings_revision: 0,
                observed_at: unix_now(), ownership: Ownership::SignedOut, owner: None,
                attempt: Attempt::Skipped, consecutive_failures: 0,
            };
            snapshot.observations.push(other.clone());
            let mut state = AppState::new(env.poller, Store::new(saved));
            let history_path = env._t.path().join("switch-history.sqlite");
            if race == "clear" { std::fs::create_dir(&history_path).unwrap(); }
            let history = Arc::new(crate::journal::Journal::open(history_path.clone()));
            state.journal = Some(history.clone());
            *state.last.write().unwrap() = snapshot.clone();
            match race {
                "external" => std::fs::write(env.live.join("auth.json"), r#"{"fixture":"external login"}"#).unwrap(),
                "removed" => state.store.remove(Service::Codex, B).unwrap(),
                "disabled" => state.store.set_disabled(Service::Codex, B, true).unwrap(),
                "policy" => settings.update(Service::Codex, 0, Change::Set { key: "autoSwitch".into(), value: false.into() }, &state.store).unwrap(),
                "recovery" => std::fs::write(env.live.join("auth.json.brimoria-bak"), "fixture recovery").unwrap(),
                "shutdown" => state.closing.store(true, std::sync::atomic::Ordering::SeqCst),
                "manual" => crate::commands::switch_codex(&state, &FileProbe, &env.live, Service::Codex, B).await.unwrap(),
                _ => (),
            }
            let before = std::fs::read(env.live.join("auth.json")).unwrap();
            let result = run_strategy(&state, settings.clone(), &snapshot, Service::Codex, Mode::Automatic, &FileProbe).await;
            if race == "clear" {
                let (_, event) = result.unwrap();
                assert_eq!(event.unwrap().target.key, B);
                assert_eq!(login_id(&env.live, B).unwrap().account_id, "b");
                assert!(run_strategy(&state, settings, &snapshot, Service::Codex, Mode::Automatic, &FileProbe).await.is_err());
                assert!(crate::automation::lifecycle::Lifecycle::load(env._t.path().join("activations.json"))
                    .state(Service::Codex).last_verified_activation.is_some());
            } else {
                assert!(result.is_err() || result.unwrap().1.is_none(), "{race}");
                assert!(std::fs::read(env.live.join("auth.json")).unwrap() == before, "{race}");
            }
            assert!(state.snapshot().observations.contains(&other));
            if race == "clear" { std::fs::remove_dir(&history_path).unwrap(); }
            history.close();
            let now = unix_now();
            let query = serde_json::from_value(serde_json::json!({"from":now-60,"until":now,"limit":20})).unwrap();
            let page = history.query(query).unwrap();
            let switches: Vec<_> = page.records.iter().filter(|entry| matches!(entry.kind, crate::journal::Kind::Switch { .. })).collect();
            assert_eq!(switches.len(), usize::from(race == "clear"), "{race}");
            if let Some(entry) = switches.first() {
                assert_eq!(entry.account, Some(state.store.metadata(Service::Codex, A).unwrap().id));
                assert_eq!(entry.target, Some(state.store.metadata(Service::Codex, B).unwrap().id));
            }
        }
    }

    #[tokio::test]
    async fn verified_automatic_switch_returns_to_the_recovered_primary() {
        use crate::automation::{decision::{Decision, Mode, SwitchReason}, settings::{Change, Settings}};
        use crate::commands::{AppState, run_strategy};

        let env = env(&[A, B], Some(A));
        std::fs::create_dir(&env.live).unwrap();
        for (key, home) in [(A, env.live.clone()), (A, env.dir(A)), (B, env.dir(B))] {
            std::fs::write(home.join("auth.json"), serde_json::json!({"tokens":{"account_id":&key[..1]}}).to_string()).unwrap();
        }
        let home = env.live.clone();
        env.w.lock().unwrap().limits.insert(home.clone(), AccountLimits { usage_allowed: Some(false), ..default_limits() });
        let store = Store::new(env.poller.store.root.clone());
        let state = AppState::new(env.poller, store);
        let settings = Arc::new(Settings::load(env._t.path().join("automation.json")));
        let primary = state.store.metadata(Service::Codex, A).unwrap().id;
        settings.update(Service::Codex, 0, Change::Set {
            key: "primary".into(), value: serde_json::json!({"service":"codex", "accountId": primary}),
        }, &state.store).unwrap();
        settings.update(Service::Codex, 1, Change::Set { key: "strategy".into(), value: "best".into() }, &state.store).unwrap();
        settings.update(Service::Codex, 2, Change::Set { key: "cooldownSeconds".into(), value: 0.into() }, &state.store).unwrap();
        let poll = || async {
            let policy = settings.policy(Service::Codex);
            let observation = state.poller.lock().await.poll_with_policy(unix_now(), &policy).await.unwrap();
            merge_snapshot(&state.last, Service::Codex, observation)
        };

        let first = poll().await;
        let (_, event) = run_strategy(&state, settings.clone(), &first, Service::Codex, Mode::Automatic, &FileProbe).await.unwrap();
        assert_eq!(event.unwrap().target.key, B);
        assert_eq!(login_id(&home, B).unwrap().account_id, "b");
        {
            let mut world = env.w.lock().unwrap();
            world.live_key = Some(B.to_owned());
            world.limits.remove(&home);
        }
        let recovered = poll().await;
        let (result, event) = run_strategy(&state, settings.clone(), &recovered, Service::Codex, Mode::Automatic, &FileProbe).await.unwrap();
        assert!(matches!(result.decision, Decision::Switch { detail: SwitchReason::PrimaryReturn { .. }, .. }));
        assert_eq!(event.unwrap().target.account_id, primary);
        assert_eq!(login_id(&home, A).unwrap().account_id, "a");
    }

    #[tokio::test]
    async fn codex_policy_commit_during_identity_probe_prevents_switch() {
        use crate::automation::{decision::Mode, settings::{Change, Settings}};
        use crate::commands::{AppState, run_strategy};
        struct PausedProbe {
            entered: tokio::sync::Notify,
            resume: tokio::sync::Notify,
        }
        impl crate::codex::accounts::IdentityProbe for PausedProbe {
            async fn identity(&self, home: &Path) -> Result<Option<String>, RpcError> {
                self.entered.notify_one();
                self.resume.notified().await;
                crate::codex::accounts::IdentityProbe::identity(&FileProbe, home).await
            }
        }

        let mut env = env(&[A, B], Some(A));
        std::fs::create_dir(&env.live).unwrap();
        for (key, home) in [(A, env.live.clone()), (A, env.dir(A)), (B, env.dir(B))] {
            std::fs::write(home.join("auth.json"), serde_json::json!({"tokens":{"account_id":&key[..1]}}).to_string()).unwrap();
        }
        env.w.lock().unwrap().limits.insert(env.live.clone(), AccountLimits { usage_allowed: Some(false), ..default_limits() });
        let settings = Arc::new(Settings::load(env._t.path().join("settings.json")));
        let snapshot = env.poller.poll_once(unix_now()).await;
        let store = Store::new(env.poller.store.root.clone());
        let state = AppState::new(env.poller, store);
        *state.last.write().unwrap() = snapshot.clone();
        let probe = PausedProbe { entered: tokio::sync::Notify::new(), resume: tokio::sync::Notify::new() };
        let (outcome, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(run_strategy(&state, settings.clone(), &snapshot, Service::Codex, Mode::Automatic, &probe), async {
                probe.entered.notified().await;
                settings.update(Service::Codex, 0, Change::Set { key: "autoSwitch".into(), value: false.into() }, &state.store).unwrap();
                probe.resume.notify_one();
            })
        }).await.unwrap();
        assert!(matches!(outcome, Err(ActionError::Superseded)));
        assert_eq!(login_id(&env.live, A).unwrap().account_id, "a");
    }

    #[tokio::test]
    async fn poller_never_spawns_stored_copy_of_active() {
        let mut e = env(&[A, B], Some(A));
        let s = e.poller.poll_once(0).await;
        let mut spawned = e.w.lock().unwrap().spawned.clone();
        spawned.sort();
        let mut expected = vec![e.live.clone(), e.dir(B)];
        expected.sort();
        assert_eq!(spawned, expected);
        assert_eq!(s.accounts.iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), vec![A, B]);
        assert!(view(&s, A).active && view(&s, A).saved && !view(&s, A).windows.is_empty());
        assert!(!view(&s, B).active && !view(&s, B).windows.is_empty());

        e.w.lock().unwrap().live_key = Some(B.into());
        let s = e.poller.poll_once(1).await;
        assert_eq!(e.spawns(&e.dir(A)), 1);
        assert_eq!(e.shuts(&e.dir(B)), 1);
        assert_eq!(e.spawns(&e.dir(B)), 1);
        assert_eq!(e.spawns(&e.live), 1);
        assert_eq!(s.accounts[0].key, B);
        assert!(view(&s, B).active && !view(&s, A).active);

        e.poller.poll_once(2).await;
        assert_eq!(e.spawns(&e.dir(B)), 1);
        assert_eq!(e.spawns(&e.dir(A)), 1);
    }

    #[tokio::test]
    async fn failed_client_reports_error_and_others_continue() {
        let mut e = env(&[A, B, C], Some(A));
        {
            let mut w = e.w.lock().unwrap();
            w.spawn_err.insert(e.dirs[B].clone(), io::ErrorKind::NotFound);
            w.limits_err.insert(e.dirs[C].clone(), RpcError::Server("codex account authentication required to read rate limits".into()));
        }
        let s = e.poller.poll_once(0).await;
        assert_eq!(view(&s, B).error.as_deref(), Some("codex not found"));
        assert_eq!(view(&s, C).error.as_deref(), Some("needs login"));
        assert_eq!(view(&s, A).error, None);
        assert!(!view(&s, A).windows.is_empty());
        assert_eq!(e.shuts(&e.dir(C)), 1);

        e.w.lock().unwrap().limits_err.insert(e.live.clone(), RpcError::Timeout);
        let s = e.poller.poll_once(1).await;
        assert_eq!(view(&s, A).error.as_deref(), Some(RpcError::Timeout.to_string().as_str()));
    }

    #[tokio::test]
    async fn backoff_waits_5_30_120() {
        let mut e = env(&[A, B], Some(A));
        let b = e.dir(B);
        e.w.lock().unwrap().spawn_err.insert(b.clone(), io::ErrorKind::NotFound);
        for (t, attempts) in [(0, 1), (4, 1), (5, 2), (34, 2), (35, 3), (154, 3), (155, 4), (274, 4), (275, 5)] {
            let s = e.poller.poll_once(t).await;
            assert_eq!(e.spawns(&b), attempts, "at t={t}");
            assert_eq!(view(&s, B).error.as_deref(), Some("codex not found"), "at t={t}");
        }
        e.w.lock().unwrap().spawn_err.clear();
        let s = e.poller.poll_once(395).await;
        assert_eq!(e.spawns(&b), 6);
        assert_eq!(view(&s, B).error, None);

        e.w.lock().unwrap().limits_err.insert(b.clone(), RpcError::Closed);
        e.poller.poll_once(396).await;
        assert_eq!(e.shuts(&b), 1);
        e.w.lock().unwrap().limits_err.clear();
        e.poller.poll_once(400).await;
        assert_eq!(e.spawns(&b), 6);
        let s = e.poller.poll_once(401).await;
        assert_eq!(e.spawns(&b), 7);
        assert_eq!(view(&s, B).error, None);
    }

    #[tokio::test]
    async fn past_reset_window_shows_zero_and_not_blocked() {
        let mut e = env(&[A], Some(A));
        let limits = AccountLimits {
            windows: vec![
                LimitWindow { kind: "5h".into(), used_percent: 95.0, resets_at: Some(100) },
                LimitWindow { kind: "weekly".into(), used_percent: 20.0, resets_at: None },
            ],
            usage_allowed: Some(true), available_credit_count: None, account_id: None,
            credits: vec![],
        };
        e.w.lock().unwrap().limits.insert(e.live.clone(), limits);
        let s = e.poller.poll_once(50).await;
        assert_eq!(view(&s, A).windows[0].used_percent, 95.0);
        assert!(view(&s, A).blocked);
        let s = e.poller.poll_once(200).await;
        let a = view(&s, A);
        assert_eq!(a.windows[0].used_percent, 0.0);
        assert!(!a.blocked);
        assert_eq!(a.headroom, 80.0);
        assert_eq!(a.updated_at, 200);
    }

    #[tokio::test]
    async fn unsaved_live_login_is_listed_unsaved() {
        let new = account_key("new@x.com", "free");
        let mut e = env(&[B], Some(&new));
        let s = e.poller.poll_once(0).await;
        let n = view(&s, &new);
        assert!(n.active && !n.saved && !n.disabled);
        assert_eq!((n.email.as_str(), n.plan.as_str()), ("new@x.com", "free"));
        assert_eq!(s.accounts[0].key, new);
        assert!(view(&s, B).saved && !view(&s, B).active);
        let json = serde_json::to_value(&s).unwrap();
        assert!(json["takenAt"].is_i64() && json["accounts"][0]["updatedAt"].is_i64());
    }

    #[tokio::test]
    async fn disabled_account_has_no_client() {
        let mut e = env(&[A, B, C], Some(A));
        e.poller.poll_once(0).await;
        assert_eq!(e.spawns(&e.dir(C)), 1);
        e.poller.store.set_disabled(Service::Codex, B, true).unwrap();
        e.poller.store.set_disabled(Service::Codex, C, true).unwrap();
        let s = e.poller.poll_once(1).await;
        assert_eq!(e.shuts(&e.dir(C)), 1);
        let c = view(&s, C);
        assert!(c.disabled && c.saved && !c.active && c.windows.is_empty() && c.error.is_none());
        assert!(c.provider.as_ref().unwrap().request.is_none());

        e.poller.store.remove(Service::Codex, B).unwrap();
        e.poller.store.set_disabled(Service::Codex, C, false).unwrap();
        let s = e.poller.poll_once(2).await;
        assert_eq!(e.shuts(&e.dir(B)), 1);
        assert!(s.accounts.iter().all(|a| a.key != B));
        assert_eq!(e.spawns(&e.dir(C)), 2);
    }

    #[tokio::test]
    async fn shutdown_for_switch_stops_live_and_target() {
        let mut e = env(&[A, B, C], Some(A));
        e.poller.poll_once(0).await;
        e.poller.shutdown_for_switch(B).await;
        assert_eq!(e.shuts(&e.live), 1);
        assert_eq!(e.shuts(&e.dir(B)), 1);
        assert_eq!(e.shuts(&e.dir(C)), 0);
        e.w.lock().unwrap().live_key = Some(B.into());
        e.poller.poll_once(1).await;
        assert_eq!(e.spawns(&e.live), 2);
        assert_eq!(e.spawns(&e.dir(A)), 1);
        assert_eq!(e.spawns(&e.dir(B)), 1);
        e.poller.shutdown_all().await;
        assert_eq!(e.shuts(&e.live), 2);
        assert_eq!(e.shuts(&e.dir(A)), 1);
        assert_eq!(e.shuts(&e.dir(C)), 1);
    }

    #[tokio::test]
    async fn failed_live_respawn_after_switch_spawns_no_stored_copy() {
        let mut e = env(&[A, B, C], Some(A));
        e.poller.poll_once(0).await;
        e.poller.shutdown_for_switch(B).await;
        e.w.lock().unwrap().spawn_err.insert(e.live.clone(), io::ErrorKind::NotFound);
        e.w.lock().unwrap().live_key = Some(B.into());
        let reads_before = e.w.lock().unwrap().reads.len();
        for t in [1, 3, 6] {
            let s = e.poller.poll_once(t).await;
            assert_eq!(e.spawns(&e.dir(B)), 1, "at t={t}");
            assert_eq!(e.spawns(&e.dir(A)), 0, "at t={t}");
            assert_eq!(e.spawns(&e.dir(C)), 1, "at t={t}");
            assert_eq!(e.shuts(&e.dir(C)), 1, "at t={t}");
            assert_eq!(e.w.lock().unwrap().reads.len(), reads_before, "at t={t}");
            let c = view(&s, C);
            assert!(!c.windows.is_empty() && c.error.is_none() && c.updated_at == 0);
            assert!(s.accounts.iter().all(|a| !a.active));
        }
        e.w.lock().unwrap().spawn_err.clear();
        let s = e.poller.poll_once(36).await;
        assert_eq!(e.spawns(&e.dir(B)), 1);
        assert_eq!(e.spawns(&e.dir(A)), 1);
        assert_eq!(e.spawns(&e.dir(C)), 2);
        assert!(view(&s, B).active);
        assert_eq!(view(&s, C).updated_at, 36);
    }

    #[tokio::test]
    async fn live_limits_backoff_with_known_identity_keeps_stored_clients() {
        let mut e = env(&[A, B, C], Some(A));
        std::fs::create_dir_all(&e.live).unwrap();
        std::fs::write(e.live.join("auth.json"), "x").unwrap();
        e.poller.poll_once(0).await;
        e.w.lock().unwrap().limits_err.insert(e.live.clone(), RpcError::Closed);
        let reads = |e: &Env, d: &Path| e.w.lock().unwrap().reads.iter().filter(|h| *h == d).count();
        for (i, t) in [1, 3, 6, 10].into_iter().enumerate() {
            let s = e.poller.poll_once(t).await;
            for k in [B, C] {
                assert_eq!(e.spawns(&e.dir(k)), 1, "{k} at t={t}");
                assert_eq!(e.shuts(&e.dir(k)), 0, "{k} at t={t}");
                assert_eq!(reads(&e, &e.dir(k)), i + 2, "{k} at t={t}");
                assert_eq!(view(&s, k).updated_at, t);
            }
            assert!(view(&s, A).active);
        }
        std::fs::write(e.live.join("auth.json"), "xyz").unwrap();
        let s = e.poller.poll_once(12).await;
        for k in [B, C] {
            assert_eq!(e.shuts(&e.dir(k)), 1, "{k}");
            assert_eq!(reads(&e, &e.dir(k)), 5, "{k}");
        }
        assert!(s.accounts.iter().all(|a| !a.active));
    }

    #[tokio::test]
    async fn external_login_during_live_backoff_clears_identity_and_stops_stored() {
        let mut e = env(&[A, B], Some(A));
        std::fs::create_dir_all(&e.live).unwrap();
        std::fs::write(e.live.join("auth.json"), "x").unwrap();
        e.poller.poll_once(0).await;
        e.w.lock().unwrap().limits_err.insert(e.live.clone(), RpcError::Closed);
        e.poller.poll_once(1).await;
        assert_eq!(e.spawns(&e.live), 1);
        let reads_before = e.w.lock().unwrap().reads.len();
        std::fs::write(e.live.join("auth.json"), "xyz").unwrap();
        e.w.lock().unwrap().live_key = Some(B.into());
        let s = e.poller.poll_once(2).await;
        assert_eq!(e.spawns(&e.live), 1);
        assert_eq!(e.w.lock().unwrap().reads.len(), reads_before);
        assert_eq!(e.shuts(&e.dir(B)), 1);
        assert!(s.accounts.iter().all(|a| !a.active));
    }

    #[tokio::test]
    async fn live_auth_file_change_respawns_live_and_stops_new_active_copy() {
        let mut e = env(&[A, B], Some(A));
        std::fs::create_dir_all(&e.live).unwrap();
        std::fs::write(e.live.join("auth.json"), "x").unwrap();
        e.poller.poll_once(0).await;
        e.poller.poll_once(1).await;
        assert_eq!(e.spawns(&e.live), 1);
        std::fs::write(e.live.join("auth.json"), "xyz").unwrap();
        e.w.lock().unwrap().live_key = Some(B.into());
        let s = e.poller.poll_once(2).await;
        assert_eq!(e.spawns(&e.live), 2);
        assert_eq!(e.shuts(&e.live), 1);
        assert_eq!(e.shuts(&e.dir(B)), 1);
        assert_eq!(e.spawns(&e.dir(A)), 1);
        assert!(view(&s, B).active);
    }

    #[tokio::test]
    async fn stored_accounts_are_read_in_parallel() {
        let mut e = env(&[A, B, C], Some(A));
        {
            let mut w = e.w.lock().unwrap();
            w.delay.insert(e.dirs[B].clone(), Duration::from_millis(400));
            w.delay.insert(e.dirs[C].clone(), Duration::from_millis(400));
        }
        let s = e.poller.poll_once(0).await;
        assert!(e.w.lock().unwrap().peak >= 2);
        assert!(!view(&s, B).windows.is_empty() && !view(&s, C).windows.is_empty());
    }

    #[tokio::test]
    async fn live_limits_failures_keep_growing_backoff() {
        let mut e = env(&[A], Some(A));
        e.w.lock().unwrap().limits_err.insert(e.live.clone(), RpcError::Closed);
        for (t, attempts) in [(0, 1), (4, 1), (5, 2), (34, 2), (35, 3)] {
            let s = e.poller.poll_once(t).await;
            assert_eq!(e.spawns(&e.live), attempts, "at t={t}");
            assert_eq!(view(&s, A).error, Some(RpcError::Closed.to_string()), "at t={t}");
        }
    }

    fn auth(account_id: &str, tag: &str) -> String {
        format!(r#"{{"tokens":{{"account_id":"{account_id}","access_token":"{tag}"}}}}"#)
    }

    impl Env {
        fn write(&self, home: &Path, body: &str) {
            std::fs::create_dir_all(home).unwrap();
            std::fs::write(home.join("auth.json"), body).unwrap();
        }
        fn read(&self, home: &Path) -> String {
            std::fs::read_to_string(home.join("auth.json")).unwrap()
        }
        fn keys(&self) -> Vec<String> {
            self.poller.store.list(Service::Codex).into_iter().map(|a| a.key).collect()
        }
    }

    const A_PRO: &str = "a@x.com (pro)";

    #[tokio::test]
    async fn same_login_slot_under_other_key_is_not_polled_and_takes_the_live_key() {
        let mut e = env(&[A, B], Some(A_PRO));
        e.write(&e.live, &auth("ws-1", "live"));
        e.write(&e.dir(A), &auth("ws-1", "old"));
        let s = e.poller.poll_once(0).await;
        assert_eq!(e.spawns(&e.dir(A)), 0);
        assert_eq!(e.spawns(&e.dir(B)), 1);
        assert_eq!(e.keys(), [A_PRO, B]);
        assert_eq!(e.read(&e.dir(A)), e.read(&e.live));
        let a = view(&s, A_PRO);
        assert!(a.active && a.saved);
        assert_eq!(s.accounts.len(), 2);
    }

    #[tokio::test]
    async fn same_email_other_workspace_is_polled() {
        let mut e = env(&[A, B], Some(A_PRO));
        e.write(&e.live, &auth("ws-1", "live"));
        e.write(&e.dir(A), &auth("ws-2", "other"));
        let s = e.poller.poll_once(0).await;
        assert_eq!(e.spawns(&e.dir(A)), 1);
        assert_eq!(e.keys(), [A, B]);
        assert_eq!(e.read(&e.dir(A)), auth("ws-2", "other"));
        assert!(!view(&s, A_PRO).saved && !view(&s, A).windows.is_empty());
    }

    #[tokio::test]
    async fn other_email_in_the_same_workspace_is_polled() {
        let mut e = env(&[A, B], Some(A_PRO));
        e.write(&e.live, &signed("ws-1", "live", "a@x.com"));
        e.write(&e.dir(B), &signed("ws-1", "teammate", "b@x.com"));
        let s = e.poller.poll_once(0).await;
        assert_eq!(e.spawns(&e.dir(B)), 1);
        assert_eq!(e.read(&e.dir(B)), signed("ws-1", "teammate", "b@x.com"));
        let b = view(&s, B);
        assert!(!b.active && !b.windows.is_empty());
        assert_ne!(b.provider.as_ref().unwrap().health, Health::Paused);
    }

    #[tokio::test]
    async fn live_login_copy_under_a_stale_label_is_not_polled() {
        let mut e = env(&[A, B], Some(A_PRO));
        e.write(&e.live, &signed("ws-1", "live", "a@x.com"));
        e.write(&e.dir(B), &signed("ws-1", "copy", "a@x.com"));
        e.poller.poll_once(0).await;
        assert_eq!(e.spawns(&e.dir(B)), 0);
    }

    #[tokio::test]
    async fn same_workspace_slot_without_a_token_email_is_not_polled() {
        let mut e = env(&[A, B], Some(A_PRO));
        e.write(&e.live, &signed("ws-1", "live", "a@x.com"));
        e.write(&e.dir(B), &auth("ws-1", "unknown"));
        e.poller.poll_once(0).await;
        assert_eq!(e.spawns(&e.dir(B)), 0);
    }

    #[tokio::test]
    async fn live_login_copy_without_a_workspace_id_is_not_polled() {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let mut e = env(&[A, B], Some(A_PRO));
        e.write(&e.live, &signed("ws-1", "live", "a@x.com"));
        let payload = URL_SAFE_NO_PAD.encode(r#"{"email":"a@x.com"}"#);
        e.write(&e.dir(B), &format!(r#"{{"tokens":{{"access_token":"copy","id_token":"e30.{payload}.fixture"}}}}"#));
        e.poller.poll_once(0).await;
        assert_eq!(e.spawns(&e.dir(B)), 0);
    }

    #[tokio::test]
    async fn same_token_email_in_another_workspace_is_polled() {
        let mut e = env(&[A, B], Some(A_PRO));
        e.write(&e.live, &signed("ws-1", "live", "a@x.com"));
        e.write(&e.dir(B), &signed("ws-2", "personal", "a@x.com"));
        e.poller.poll_once(0).await;
        assert_eq!(e.spawns(&e.dir(B)), 1);
    }

    fn signed(account_id: &str, tag: &str, email: &str) -> String {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"email":"{email}"}}"#));
        format!(r#"{{"tokens":{{"account_id":"{account_id}","access_token":"{tag}","id_token":"e30.{payload}.fixture"}}}}"#)
    }

    #[tokio::test]
    async fn same_key_of_another_workspace_is_polled_and_not_active() {
        let mut e = env(&[A, B], Some(A));
        e.write(&e.live, &auth("ws-2", "live"));
        e.write(&e.dir(A), &auth("ws-1", "other"));
        let s = e.poller.poll_once(0).await;
        assert_eq!(e.spawns(&e.dir(A)), 1);
        assert_eq!(e.read(&e.dir(A)), auth("ws-1", "other"));
        let rows: Vec<(bool, bool)> = s.accounts.iter().filter(|v| v.key == A).map(|v| (v.active, v.saved)).collect();
        assert_eq!(rows, [(true, false), (false, true)]);
    }

    #[tokio::test]
    async fn refreshed_live_login_is_saved_into_its_slot_after_the_slot_client_stops() {
        let mut e = env(&[A, B], Some(B));
        e.write(&e.live, &auth("ws-2", "b-live"));
        e.write(&e.dir(A), &auth("ws-1", "a-old"));
        e.write(&e.dir(B), &auth("ws-2", "b-old"));
        e.poller.poll_once(0).await;
        assert_eq!(e.read(&e.dir(B)), auth("ws-2", "b-live"));
        assert_eq!(e.spawns(&e.dir(A)), 1);

        e.write(&e.live, &auth("ws-1", "a-refreshed-token"));
        e.w.lock().unwrap().live_key = Some(A_PRO.into());
        let s = e.poller.poll_once(1).await;
        let shut: Vec<String> = e.w.lock().unwrap().shut_auth.iter().filter(|(h, _)| *h == e.dir(A)).map(|(_, a)| a.clone()).collect();
        assert_eq!(shut, [auth("ws-1", "a-old")]);
        assert_eq!(e.read(&e.dir(A)), auth("ws-1", "a-refreshed-token"));
        assert_eq!(e.read(&e.dir(B)), auth("ws-2", "b-live"));
        assert_eq!(e.keys(), [A_PRO, B]);
        assert!(view(&s, A_PRO).active && view(&s, A_PRO).saved);

        e.write(&e.live, &auth("ws-1", "a-refreshed-again"));
        e.poller.poll_once(2).await;
        assert_eq!(e.read(&e.dir(A)), auth("ws-1", "a-refreshed-again"));
        assert_eq!(e.read(&e.dir(B)), auth("ws-2", "b-live"));
        assert_eq!(e.spawns(&e.dir(A)), 1);
    }

    #[test]
    fn email_plan_split_keeps_inner_parens() {
        let v = super::view("a@x (team (eu))", false, true, false, None, 0);
        assert_eq!((v.email.as_str(), v.plan.as_str()), ("a@x", "team (eu)"));
    }

    #[test]
    fn numbered_slot_keeps_the_plan_and_shows_its_number() {
        let v = super::view("a@x (team) #2", false, true, false, None, 0);
        assert_eq!((v.email.as_str(), v.plan.as_str()), ("a@x", "team #2"));
    }
}
