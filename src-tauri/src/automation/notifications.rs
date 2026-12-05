use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
    path::PathBuf,
};

use serde::{Deserialize, Serialize};
use tauri::Manager;
#[cfg(not(windows))]
use tauri_plugin_notification::NotificationExt;
use uuid::Uuid;

use super::{
    lifecycle::{AutoSwitch, index},
    observation::{self, Owner, QuotaState},
    redemption::URGENT_SECONDS,
    settings::{Settings, SettingsView},
};
use crate::{
    claude::http::Health,
    commands::AppState,
    domain::{CreditSource, Service},
    poller::{AccountView, Snapshot, unix_now},
    store::write_atomic,
};

const MAX_RECORDS: usize = 8192;
const MAX_BYTES: u64 = 8_388_608;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Context {
    pub id: String,
    pub service: Service,
    pub label: String,
}

impl Context {
    pub fn saved(service: Service, id: Uuid, label: String) -> Self {
        Self {
            id: format!("{service:?}:{id}"),
            service,
            label,
        }
    }

    pub fn account(account: &AccountView, owner: Option<&Owner>) -> Option<Self> {
        let provider = account.provider.as_ref()?;
        let label = provider
            .alias
            .as_deref()
            .unwrap_or_else(|| {
                if account.email.is_empty() {
                    &account.key
                } else {
                    &account.email
                }
            })
            .to_owned();
        if let Some(id) = provider
            .id
            .as_deref()
            .and_then(|id| Uuid::parse_str(id).ok())
        {
            return Some(Self::saved(account.service, id, label));
        }
        let id = match owner.filter(|_| account.active)? {
            Owner::Codex(owner) => {
                serde_json::to_string(&("Codex", &owner.email, &owner.account_id)).ok()?
            }
            Owner::Claude(account, organization) => {
                serde_json::to_string(&("Claude", account, organization)).ok()?
            }
            Owner::LegacyCodex(_) => return None,
        };
        Some(Self {
            id,
            service: account.service,
            label,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum Kind {
    Approaching {
        window: String,
        used: f64,
        reset: Option<i64>,
    },
    AutoSwitch,
    Usable,
    NoTarget {
        name: Option<String>,
        free_at: Option<i64>,
    },
    SignIn,
    Credit {
        expiry: i64,
        urgent: bool,
    },
    Weekly {
        reset: i64,
        unused: f64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Event {
    pub context: Context,
    pub kind: Kind,
}

pub(crate) enum Update {
    Observation(Service, Snapshot),
    Switched(AutoSwitch, Context),
    NoTarget(Context, Option<(String, i64)>),
    Recheck,
}

pub(crate) struct CreditReminder {
    pub context: Context,
    pub id: String,
    pub expiry: i64,
}

pub(crate) struct WeeklyReminder {
    pub context: Context,
    pub reset: i64,
    pub unused: f64,
    pub lead_seconds: i64,
}

#[derive(Default)]
struct Schedule {
    credits: Vec<CreditReminder>,
    weekly: Vec<WeeklyReminder>,
    live_ids: HashSet<String>,
}

fn scheduled(state: &AppState, settings: &Settings, now: i64) -> Schedule {
    let mut schedule = Schedule::default();
    let snapshot = state.snapshot();
    let claude_accounts = state
        .claude
        .as_ref()
        .and_then(|accounts| accounts.store.claude_accounts().ok())
        .unwrap_or_default();
    for account in claude_accounts {
        let Ok(metadata) = crate::account_metadata::load(&account.dir) else {
            continue;
        };
        let label = metadata
            .alias
            .or_else(|| metadata.claude_identity.and_then(|owner| owner.email))
            .unwrap_or(account.key);
        let context = Context::saved(Service::Claude, metadata.id, label);
        schedule.live_ids.insert(context.id.clone());
        let Ok(credits) = crate::claude::credits::list(&state.store, metadata.id, now) else {
            continue;
        };
        schedule.credits.extend(
            credits
                .into_iter()
                .filter(|credit| {
                    credit.status == "available" && credit.source == CreditSource::Manual
                })
                .filter_map(|credit| {
                    Some(CreditReminder {
                        context: context.clone(),
                        id: credit.id,
                        expiry: credit.expires_at?,
                    })
                }),
        );
    }
    for service in [Service::Codex, Service::Claude] {
        let Some(observed) = snapshot.observations.iter().find(|o| o.service == service) else {
            continue;
        };
        let settings = settings.policy(service);
        if settings.policy_revision != observed.settings_revision {
            continue;
        }
        let codex_worker = if service == Service::Codex {
            state.poller.try_lock().ok()
        } else {
            None
        };
        let claude_worker = if service == Service::Claude {
            state
                .claude_poller
                .as_ref()
                .and_then(|worker| worker.try_lock().ok())
        } else {
            None
        };
        for account in snapshot
            .accounts
            .iter()
            .filter(|account| account.service == service)
        {
            let Some(context) = Context::account(account, observed.owner.as_ref()) else {
                continue;
            };
            schedule.live_ids.insert(context.id.clone());
            if !observation::fresh(account, observed.observed_at, now, &settings.effective) {
                continue;
            }
            let owner = codex_worker
                .as_ref()
                .and_then(|worker| worker.current_owner(account, observed));
            let current = owner.is_some()
                || claude_worker
                    .as_ref()
                    .is_some_and(|worker| worker.notification_current(account, observed));
            let Some(provider) = &account.provider else {
                continue;
            };
            if let Some(owner) = owner.filter(|_| provider.credits_associated) {
                let journal_owner = super::redemption::owner_key(&owner);
                schedule.credits.extend(
                    account
                        .credits
                        .iter()
                        .filter(|credit| {
                            credit.source == CreditSource::Api
                                && credit.status == "available"
                                && !credit.id.is_empty()
                                && !matches!(
                                    state
                                        .redemptions
                                        .prior_outcome(&journal_owner, &credit.id),
                                    Some(
                                        super::redemption::Outcome::Reset
                                            | super::redemption::Outcome::AlreadyRedeemed
                                            | super::redemption::Outcome::Reconciled
                                            | super::redemption::Outcome::Uncertain
                                    )
                                )
                        })
                        .filter_map(|credit| {
                            Some(CreditReminder {
                                context: context.clone(),
                                id: credit.id.clone(),
                                expiry: credit.expires_at?,
                            })
                        }),
                );
            }
            if current && let Some(reminder) = weekly_reminder(account, context, &settings, now) {
                schedule.weekly.push(reminder);
            }
        }
    }
    schedule
}

fn weekly_reminder(
    account: &AccountView,
    context: Context,
    settings: &SettingsView,
    now: i64,
) -> Option<WeeklyReminder> {
    if !settings.effective.weekly_warning || settings.paused.weekly_warning || account.disabled {
        return None;
    }
    let weekly = account
        .provider
        .as_ref()?
        .usage
        .as_ref()?
        .windows
        .iter()
        .find(|window| window.kind == "weekly")?;
    let reset = weekly.resets_at.filter(|reset| *reset > now)?;
    let unused = (100.0 - weekly.effective(now)?).max(0.0);
    (unused >= settings.effective.weekly_warning_unused).then_some(WeeklyReminder {
        context,
        reset,
        unused,
        lead_seconds: settings.effective.weekly_warning_hours as i64 * 3600,
    })
}

pub(crate) fn no_target_update(snapshot: &Snapshot, service: Service, now: i64) -> Option<Update> {
    let accounts = snapshot.accounts.iter().filter(|a| a.service == service);
    let active = accounts.clone().find(|a| a.active && a.blocked)?;
    let owner = snapshot
        .observations
        .iter()
        .find(|o| o.service == service)
        .and_then(|o| o.owner.as_ref());
    let context = Context::account(active, owner)?;
    let nearest = accounts
        .filter(|a| !a.active && a.saved && !a.disabled)
        .filter_map(|a| Some((Context::account(a, None)?.label, a.free_at.filter(|at| *at > now)?)))
        .min_by_key(|(_, at)| *at);
    Some(Update::NoTarget(context, nearest))
}

pub(crate) fn send_native(
    handle: &tauri::AppHandle,
    lang: crate::i18n::Lang,
    event: &Event,
    now: i64,
) -> bool {
    let (title, body) = crate::i18n::notification(lang, event, now);
    #[cfg(windows)]
    {
        notify_rust::Notification::new()
            .app_id(&handle.config().identifier)
            .summary(&title)
            .body(&body)
            .show()
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        handle.notification().builder().title(title).body(body).show().is_ok()
    }
}

fn presentation(event: &Event, preferences: &crate::general_settings::Preferences) -> Event {
    let mut shown = event.clone();
    if preferences.mask_identities {
        let id = event.context.id.split_once(':').map(|(_, id)| id);
        shown.context.label = crate::i18n::masked_account(preferences.lang(), id);
        if let Kind::NoTarget { name, .. } = &mut shown.kind {
            *name = name.as_ref().map(|_| crate::i18n::masked_account(preferences.lang(), None));
        }
        if let Kind::Approaching { window, .. } = &mut shown.kind {
            if !matches!(window.as_str(), "5h" | "weekly") {
                *window = crate::i18n::tr(preferences.lang(), "unknown").into();
            }
        }
    }
    shown
}

#[cfg(test)]
#[test]
fn native_notification_shields_saved_identity_and_arbitrary_scope() {
    use crate::general_settings::{Language, Preferences};
    let event = Event {
        context: Context::saved(Service::Claude, Uuid::new_v4(), "identity-sentinel".into()),
        kind: Kind::Approaching { window: "private-scope".into(), used: 85.0, reset: None },
    };
    let preferences = Preferences { mask_identities: true, language: Language::Ru, ..Preferences::default() };
    let (_, body) = crate::i18n::notification(preferences.lang(), &presentation(&event, &preferences), 0);
    assert!(body.contains("Аккаунт"));
    assert!(!body.contains("identity-sentinel"));
    assert!(!body.contains("private-scope"));
}

pub(crate) async fn run(
    handle: tauri::AppHandle,
    path: PathBuf,
    mut updates: tokio::sync::mpsc::UnboundedReceiver<Update>,
) {
    let state = handle.state::<AppState>();
    let settings = handle.state::<std::sync::Arc<Settings>>();
    let mut notifier = Notifier::load(path);
    loop {
        if state.shut_down.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        let now = unix_now();
        let mut next = now.saturating_add(30);
        if let Ok(_permit) = state.operation() {
            let schedule = scheduled(&state, &settings, now);
            notifier.leads = handle.state::<crate::general_settings::GeneralSettings>().view().effective.reset_reminder_days;
            if let Ok(update) = updates.try_recv() {
                notifier.drain(update, &mut updates, |service| settings.policy(service), unix_now);
            }
            next = notifier.tick(
                now,
                &schedule.credits,
                &schedule.weekly,
                &schedule.live_ids,
                |event| {
                    if matches!(event.kind, Kind::NoTarget { .. } | Kind::Approaching { .. })
                        && settings.policy(event.context.service).paused.limit_notifications
                    {
                        return true;
                    }
                    let preferences = handle.state::<crate::general_settings::GeneralSettings>().view().effective;
                    send_native(&handle, preferences.lang(), &presentation(event, &preferences), now)
                },
            );
        }
        tokio::select! {
            biased;
            update = updates.recv() => {
                let Some(update) = update else { break };
                let _permit = state.operations.read().await;
                if !state.closing.load(std::sync::atomic::Ordering::SeqCst) {
                    notifier.drain(update, &mut updates, |service| settings.policy(service), unix_now);
                }
            }
            _ = tokio::time::sleep(std::time::Duration::from_secs(next.saturating_sub(unix_now()).max(1) as u64)) => (),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct WindowEpisode {
    reset: Option<i64>,
    high: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct AccountHistory {
    blocked: Option<bool>,
    login: bool,
    #[serde(default)]
    stalled: bool,
    windows: BTreeMap<String, WindowEpisode>,
    last_seen: i64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    event: Event,
    attempts: u8,
    next: i64,
    end: i64,
    reminder: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Records {
    accounts: BTreeMap<String, AccountHistory>,
    seen: BTreeMap<String, i64>,
    pending: BTreeMap<String, Pending>,
}

pub(crate) struct Notifier {
    path: PathBuf,
    records: Records,
    dirty: bool,
    current: [BTreeMap<String, Health>; 2],
    pub leads: Vec<u8>,
}

#[cfg(all(windows, feature = "notification-fixture"))]
pub(crate) mod fixture;
#[cfg(test)]
mod tests;

fn reminder_key(context: &Context, label: &str, id: &str, deadline: i64) -> String {
    serde_json::to_string(&(&context.id, label, id, deadline)).unwrap_or_default()
}

fn relabel(key: &str, from: &str, to: &str) -> Option<String> {
    let mut parts: Vec<serde_json::Value> = serde_json::from_str(key).ok()?;
    if parts.get(1)?.as_str()? != from {
        return None;
    }
    parts[1] = to.into();
    serde_json::to_string(&parts).ok()
}

impl Records {
    fn migrate_legacy_credit_keys(&mut self) {
        for (key, end) in std::mem::take(&mut self.seen) {
            if let Some(lead) = relabel(&key, "creditUrgent", "creditLead1") {
                self.seen.insert(lead, end);
            } else if relabel(&key, "creditEarly", "").is_some() {
                if self.pending.contains_key(&key) {
                    continue;
                }
                for days in 2..=30 {
                    if let Some(lead) = relabel(&key, "creditEarly", &format!("creditLead{days}")) {
                        self.seen.insert(lead, end);
                    }
                }
            } else {
                self.seen.insert(key, end);
            }
        }
        for (key, pending) in std::mem::take(&mut self.pending) {
            if let Some(lead) = relabel(&key, "creditUrgent", "creditLead1") {
                self.pending.insert(lead, pending);
            } else if relabel(&key, "creditEarly", "").is_none() {
                self.pending.insert(key, pending);
            }
        }
    }
}

impl Notifier {
    pub fn load(path: PathBuf) -> Self {
        let mut records = if crate::claude::paths::reject_links(&path).is_ok() {
            std::fs::File::open(&path)
                .ok()
                .and_then(|file| {
                    let mut bytes = Vec::new();
                    file.take(MAX_BYTES + 1)
                        .read_to_end(&mut bytes)
                        .ok()
                        .filter(|size| *size as u64 <= MAX_BYTES)?;
                    serde_json::from_slice(&bytes).ok()
                })
                .unwrap_or_default()
        } else {
            Records::default()
        };
        records.migrate_legacy_credit_keys();
        Self {
            path,
            records,
            dirty: false,
            current: Default::default(),
            leads: crate::general_settings::DEFAULT_RESET_REMINDER_DAYS.to_vec(),
        }
    }

    fn save(&mut self) -> bool {
        if self.dirty {
            let Ok(bytes) = serde_json::to_vec(&self.records) else {
                return false;
            };
            if bytes.len() as u64 > MAX_BYTES || write_atomic(&self.path, &bytes).is_err() {
                return false;
            }
            self.dirty = false;
        }
        true
    }

    fn enqueue(&mut self, key: String, event: Event, now: i64, end: i64, reminder: bool) {
        if self.records.pending.len() < MAX_RECORDS && !self.records.seen.contains_key(&key) {
            if reminder && self.records.seen.len() >= MAX_RECORDS {
                return;
            }
            if reminder {
                self.records.seen.insert(key.clone(), end);
            }
            self.records.pending.insert(
                key,
                Pending {
                    event,
                    attempts: 0,
                    next: now,
                    end,
                    reminder,
                },
            );
            self.dirty = true;
        }
    }

    pub(crate) fn drain(
        &mut self,
        first: Update,
        updates: &mut tokio::sync::mpsc::UnboundedReceiver<Update>,
        policy: impl Fn(Service) -> SettingsView,
        now: impl Fn() -> i64,
    ) {
        let mut update = Some(first);
        while let Some(current) = update.take().or_else(|| updates.try_recv().ok()) {
            match current {
                Update::Observation(service, snapshot) => self.observe(&snapshot, service, &policy(service), now()),
                Update::Switched(action, context) => self.switched(&action, context),
                Update::NoTarget(context, nearest) => {
                    let view = policy(context.service);
                    self.no_target(context, nearest, &view, now())
                }
                Update::Recheck => (),
            }
        }
    }

    pub fn no_target(
        &mut self,
        context: Context,
        nearest: Option<(String, i64)>,
        settings: &SettingsView,
        now: i64,
    ) {
        if settings.paused.limit_notifications
            || (self.records.accounts.len() >= MAX_RECORDS
                && !self.records.accounts.contains_key(&context.id))
        {
            return;
        }
        let history = self.records.accounts.entry(context.id.clone()).or_default();
        if history.stalled {
            return;
        }
        history.stalled = true;
        history.last_seen = now;
        self.dirty = true;
        let (name, free_at) = nearest.unzip();
        self.enqueue(
            Uuid::new_v4().to_string(),
            Event {
                context,
                kind: Kind::NoTarget { name, free_at },
            },
            now,
            now.saturating_add(900),
            false,
        );
    }

    fn end_stall(&mut self, ends: impl Fn(&Context) -> bool) {
        let before = self.records.pending.len();
        self.records
            .pending
            .retain(|_, p| !(matches!(p.event.kind, Kind::NoTarget { .. }) && ends(&p.event.context)));
        self.dirty |= before != self.records.pending.len();
    }

    pub fn switched(&mut self, switch: &AutoSwitch, context: Context) {
        let service = switch.target.service;
        let saved = format!("{service:?}:");
        let live = format!("[\"{service:?}\"");
        for (_, history) in self
            .records
            .accounts
            .iter_mut()
            .filter(|(key, h)| h.stalled && (key.starts_with(&saved) || key.starts_with(&live)))
        {
            history.stalled = false;
            self.dirty = true;
        }
        self.end_stall(|c| c.service == service);
        let key = switch.id.to_string();
        if self.records.seen.len() >= MAX_RECORDS {
            return;
        }
        self.enqueue(
            key.clone(),
            Event {
                context,
                kind: Kind::AutoSwitch,
            },
            switch.at,
            switch.at.saturating_add(900),
            false,
        );
        if self.records.pending.contains_key(&key) {
            self.records.seen.insert(key, switch.at);
            self.dirty = true;
        }
    }

    pub fn observe(
        &mut self,
        snapshot: &Snapshot,
        service: Service,
        settings: &SettingsView,
        now: i64,
    ) {
        let Some(observed) = snapshot
            .observations
            .iter()
            .find(|o| o.service == service && o.settings_revision == settings.policy_revision)
        else {
            return;
        };
        let current = &mut self.current[index(service)];
        current.clear();
        let mut events = Vec::new();
        let mut recovered = Vec::new();
        for account in snapshot.accounts.iter().filter(|a| a.service == service) {
            let Some(provider) = &account.provider else {
                continue;
            };
            let Some(context) = Context::account(account, observed.owner.as_ref()) else {
                continue;
            };
            let fresh = observation::fresh(account, observed.observed_at, now, &settings.effective);
            if !fresh && provider.health != Health::NeedsLogin {
                continue;
            }
            current.insert(context.id.clone(), provider.health);
            if self.records.accounts.len() >= MAX_RECORDS
                && !self.records.accounts.contains_key(&context.id)
            {
                continue;
            }
            let history = self.records.accounts.entry(context.id.clone()).or_default();
            self.dirty = true;
            history.last_seen = now;
            if provider.health == Health::NeedsLogin && !history.login {
                events.push(Event {
                    context: context.clone(),
                    kind: Kind::SignIn,
                });
                history.login = true;
            }
            if !fresh {
                continue;
            }
            history.login = false;
            match provider.quota_state {
                QuotaState::Blocked | QuotaState::Exhausted => history.blocked = Some(true),
                QuotaState::Usable => {
                    if history.stalled {
                        recovered.push(context.id.clone());
                    }
                    history.stalled = false;
                    if history.blocked == Some(true) {
                        events.push(Event {
                            context: context.clone(),
                            kind: Kind::Usable,
                        });
                    }
                    history.blocked = Some(false);
                }
                QuotaState::Unknown => (),
            }
            if settings.paused.limit_notifications {
                continue;
            }
            if let Some(usage) = &provider.usage {
                for window in usage
                    .windows
                    .iter()
                    .filter(|w| w.used_percent.is_some())
                    .take(128)
                {
                    let Some(used) = window.effective(now).filter(|p| p.is_finite()) else {
                        continue;
                    };
                    let high = used >= settings.effective.approaching_threshold;
                    if high
                        && !history
                            .windows
                            .get(&window.kind)
                            .is_some_and(|prior| prior.high && prior.reset == window.resets_at)
                    {
                        events.push(Event {
                            context: context.clone(),
                            kind: Kind::Approaching {
                                window: window.kind.clone(),
                                used,
                                reset: window.resets_at,
                            },
                        });
                    }
                    if history.windows.len() < 128 || history.windows.contains_key(&window.kind) {
                        history.windows.insert(
                            window.kind.clone(),
                            WindowEpisode {
                                reset: window.resets_at,
                                high,
                            },
                        );
                    }
                }
            }
        }
        self.end_stall(|c| recovered.contains(&c.id));
        for event in events {
            let end = match &event.kind {
                Kind::Approaching {
                    reset: Some(reset), ..
                } if *reset > now => (*reset).min(now.saturating_add(900)),
                _ => now.saturating_add(900),
            };
            self.enqueue(Uuid::new_v4().to_string(), event, now, end, false);
        }
    }

    pub fn tick(
        &mut self,
        now: i64,
        credits: &[CreditReminder],
        weekly: &[WeeklyReminder],
        live_ids: &HashSet<String>,
        mut send: impl FnMut(&Event) -> bool,
    ) -> i64 {
        let prior = (
            self.records.seen.len(),
            self.records.accounts.len(),
            self.records.pending.len(),
        );
        self.records
            .seen
            .retain(|_, end| *end > now.saturating_sub(30 * URGENT_SECONDS));
        self.records.accounts.retain(|id, record| {
            live_ids.contains(id) || record.last_seen > now.saturating_sub(30 * URGENT_SECONDS)
        });
        self.records.pending.retain(|_, pending| pending.end > now);
        self.dirty |= prior
            != (
                self.records.seen.len(),
                self.records.accounts.len(),
                self.records.pending.len(),
            );

        let mut next = now.saturating_add(30);
        let mut current_reminders = HashSet::new();
        for reminder in credits.iter().filter(|reminder| reminder.expiry > now) {
            let remaining = reminder.expiry.saturating_sub(now);
            let lead_key = |days: u8| {
                reminder_key(
                    &reminder.context,
                    &format!("creditLead{days}"),
                    &reminder.id,
                    reminder.expiry,
                )
            };
            let due = |days: &&u8| remaining <= i64::from(**days) * URGENT_SECONDS;
            let Some(nearest) = self.leads.iter().filter(due).min().copied() else {
                if let Some(widest) = self.leads.iter().max() {
                    next = next.min(reminder.expiry.saturating_sub(i64::from(*widest) * URGENT_SECONDS));
                }
                continue;
            };
            if let Some(following) = self.leads.iter().filter(|days| **days < nearest).max() {
                next = next.min(reminder.expiry.saturating_sub(i64::from(*following) * URGENT_SECONDS));
            }
            for days in self.leads.iter().filter(due).filter(|days| **days != nearest) {
                if self.records.seen.len() < MAX_RECORDS
                    && self.records.seen.insert(lead_key(*days), reminder.expiry).is_none()
                {
                    self.dirty = true;
                }
            }
            let key = lead_key(nearest);
            current_reminders.insert(key.clone());
            self.enqueue(
                key,
                Event {
                    context: reminder.context.clone(),
                    kind: Kind::Credit {
                        expiry: reminder.expiry,
                        urgent: self.leads.iter().min() == Some(&nearest),
                    },
                },
                now,
                reminder.expiry,
                true,
            );
        }
        for reminder in weekly.iter().filter(|reminder| reminder.reset > now) {
            let deadline = reminder.reset.saturating_sub(reminder.lead_seconds);
            if deadline > now {
                next = next.min(deadline);
                continue;
            }
            let key = reminder_key(&reminder.context, "weekly", "", reminder.reset);
            current_reminders.insert(key.clone());
            self.enqueue(
                key,
                Event {
                    context: reminder.context.clone(),
                    kind: Kind::Weekly {
                        reset: reminder.reset,
                        unused: reminder.unused,
                    },
                },
                now,
                reminder.reset,
                true,
            );
        }
        let valid = |key: &str, pending: &Pending| {
            if pending.reminder {
                return current_reminders.contains(key);
            }
            let history = self.records.accounts.get(&pending.event.context.id);
            let current = self.current[index(pending.event.context.service)].get(&pending.event.context.id);
            match &pending.event.kind {
                Kind::SignIn => current == Some(&Health::NeedsLogin) && history.is_some_and(|history| history.login),
                Kind::Usable => {
                    current == Some(&Health::Fresh) && history.is_some_and(|history| history.blocked == Some(false) && !history.login)
                }
                Kind::NoTarget { .. } => history.is_some_and(|history| history.stalled),
                Kind::Approaching { window, reset, .. } => current == Some(&Health::Fresh) && history
                    .and_then(|h| h.windows.get(window))
                    .is_some_and(|episode| episode.high && episode.reset == *reset),
                _ => true,
            }
        };
        let due: Vec<_> = self
            .records
            .pending
            .iter()
            .filter(|(key, pending)| valid(key, pending))
            .filter_map(|(key, pending)| {
                if pending.next > now {
                    next = next.min(pending.next);
                    None
                } else {
                    Some(key.clone())
                }
            })
            .collect();
        for key in due {
            let Some(mut pending) = self.records.pending.remove(&key) else {
                continue;
            };
            self.dirty = true;
            if !self.save() {
                self.records.pending.insert(key, pending);
                return next;
            }
            pending.attempts += 1;
            if !send(&pending.event) && pending.attempts < 3 {
                pending.next = now.saturating_add(if pending.attempts == 1 { 60 } else { 300 });
                if pending.next < pending.end {
                    next = next.min(pending.next);
                    self.records.pending.insert(key, pending);
                    self.dirty = true;
                }
            }
        }
        self.save();
        next
    }
}
