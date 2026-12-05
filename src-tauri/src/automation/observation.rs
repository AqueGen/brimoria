use serde::{Deserialize, Serialize};

use super::settings::{GeneralWindows, ModelSelection, Policy, SettingsView, model_name};
use crate::claude::{http::Health, usage::Usage};
use crate::domain::Service;
use crate::poller::AccountView;
use crate::store::LoginId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Ownership {
    Verified,
    SignedOut,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    Codex(LoginId),
    Claude(String, String),
    LegacyCodex(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Attempt {
    #[default]
    Skipped,
    Failed,
    QuotaRead,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceObservation {
    pub service: Service,
    pub generation: u64,
    pub settings_revision: u64,
    pub observed_at: i64,
    pub ownership: Ownership,
    pub consecutive_failures: u32,
    #[serde(skip)]
    pub owner: Option<Owner>,
    #[serde(skip)]
    pub attempt: Attempt,
}

impl ServiceObservation {
    pub(crate) fn accept(&mut self, previous: Option<&Self>) -> bool {
        if previous.is_some_and(|old| old.generation >= self.generation) {
            return false;
        }
        let same_owner = previous.filter(|old| old.owner == self.owner && self.owner.is_some());
        self.consecutive_failures = match (self.attempt, self.owner.is_some(), same_owner) {
            (Attempt::Failed, true, previous) => {
                previous.map_or(1, |old| old.consecutive_failures.saturating_add(1))
            }
            (Attempt::Skipped, true, Some(old)) => old.consecutive_failures,
            _ => 0,
        };
        true
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuotaState {
    #[default]
    Unknown,
    Usable,
    Blocked,
    Exhausted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cause", rename_all = "camelCase")]
pub enum QuotaGate {
    ProviderDenial,
    Window {
        kind: String,
        threshold: f64,
        used: f64,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Quota {
    pub state: QuotaState,
    pub gate: Option<QuotaGate>,
    pub headroom: Option<f64>,
    pub weekly_reset: Option<i64>,
    pub has_margin: bool,
    pub free_at: Option<i64>,
}

pub fn assess(
    service: Service,
    usage: &Usage,
    policy: &Policy,
    models: &ModelSelection,
    now: i64,
) -> Quota {
    let mut quota = Quota::default();
    if usage.usage_allowed == Some(false) {
        quota.state = QuotaState::Exhausted;
        quota.gate = Some(QuotaGate::ProviderDenial);
        let windows = Usage { windows: usage.windows.clone(), usage_allowed: None };
        quota.free_at = assess(service, &windows, policy, models, now).free_at;
        return quota;
    }
    let mut measured_gate = false;
    let mut unknown = false;
    let mut margin = true;
    let mut general: Option<f64> = None;
    let mut free_at: Option<i64> = None;
    let mut free_unknown = false;
    for window in usage.windows.iter().filter(|w| w.counts()) {
        let is_general = matches!(window.kind.as_str(), "5h" | "weekly");
        let model = window
            .kind
            .split_once(':')
            .filter(|(kind, _)| matches!(*kind, "5h" | "weekly"))
            .and_then(|(_, name)| model_name(name));
        let binds = match window.kind.as_str() {
            "5h" => policy.windows != GeneralWindows::Weekly,
            "weekly" => policy.windows != GeneralWindows::FiveHour,
            _ => model.as_ref().is_some_and(|name| {
                policy.model_thresholds.contains_key(name)
                    || match models {
                        ModelSelection::None => false,
                        ModelSelection::All => true,
                        ModelSelection::Named(selected) => {
                            selected.split(',').filter_map(model_name).any(|selected| selected == *name)
                        }
                    }
            }),
        };
        let measured = window
            .effective(now)
            .filter(|p| p.is_finite() && *p >= 0.0);
        if window.kind == "weekly" {
            quota.weekly_reset = window.resets_at.filter(|reset| *reset > now);
        }
        if let Some(used) = measured.filter(|_| is_general) {
            general = Some(general.map_or(used, |previous| previous.max(used)));
        }
        if !binds {
            continue;
        }
        let Some(used) = measured else {
            unknown = true;
            continue;
        };
        measured_gate = true;
        let threshold = model.as_deref().map_or_else(
            || policy.threshold(&window.kind),
            |name| policy.model_threshold(name),
        );
        if used >= threshold {
            match window.resets_at {
                Some(reset) => free_at = free_at.max(Some(reset)),
                None => free_unknown = true,
            }
        }
        let exhausted = used >= 100.0;
        if (used >= threshold && quota.gate.is_none())
            || (exhausted && quota.state != QuotaState::Exhausted)
        {
            quota.gate = Some(QuotaGate::Window {
                kind: window.kind.clone(),
                threshold,
                used,
            });
            quota.state = if exhausted {
                QuotaState::Exhausted
            } else {
                QuotaState::Blocked
            };
        }
        margin &= used <= threshold - policy.hysteresis.min(threshold);
    }
    if quota.gate.is_some() {
        quota.free_at = free_at.filter(|_| !free_unknown);
        return quota;
    }
    if service == Service::Codex && usage.usage_allowed != Some(true) {
        return quota;
    }
    if measured_gate
        && !unknown
        && let Some(worst) = general
    {
        quota.state = QuotaState::Usable;
        quota.headroom = Some((100.0 - worst).max(0.0));
        quota.has_margin = margin;
    }
    quota
}

pub(crate) fn fresh(account: &AccountView, observed_at: i64, now: i64, policy: &Policy) -> bool {
    let fresh_for = account.provider.as_ref().map_or(0, |p| p.fresh_for);
    account
        .provider
        .as_ref()
        .is_some_and(|p| p.verified && p.quota_observed && p.health == Health::Fresh)
        && (0..=fresh_for).contains(&observed_at.saturating_sub(account.updated_at))
        && (0..=if fresh_for > 0 { fresh_for } else { policy.cadence_seconds as i64 }).contains(&now.saturating_sub(account.updated_at))
        && !account
            .provider
            .as_ref()
            .and_then(|p| p.usage.as_ref())
            .is_some_and(|usage| {
                usage.windows.iter().filter(|w| w.used_percent.is_some()).any(|w| {
                    w.resets_at
                        .is_some_and(|reset| account.updated_at < reset && reset <= now)
                })
            })
}

pub(crate) fn apply_policy(account: &mut AccountView, settings: &SettingsView, now: i64) {
    let policy = &settings.effective;
    let quota = if fresh(account, now, now, policy) {
        account
            .provider
            .as_ref()
            .and_then(|p| p.usage.as_ref())
            .map_or_else(Quota::default, |u| {
                assess(account.service, u, policy, &policy.models, now)
            })
    } else {
        Quota::default()
    };
    if let Some(provider) = account.provider.as_mut() {
        provider.quota_state = quota.state;
    }
    account.blocked = matches!(quota.state, QuotaState::Blocked | QuotaState::Exhausted);
    account.headroom = quota.headroom.unwrap_or(0.0);
    account.free_at = if account.blocked { quota.free_at } else { None };
}
