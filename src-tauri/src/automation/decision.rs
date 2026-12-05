use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::observation::{self, Ownership, Quota, QuotaGate, QuotaState};
use super::settings::{ModelSelection, SettingsView, Strategy};
use crate::claude::http::Health;
use crate::domain::Service;
use crate::poller::{AccountView, Snapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ManualStrategy {
    Next,
    NextAvailable,
    Best,
    ConsumeFirst,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineState {
    pub last_verified_activation: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
pub enum Mode<'a> {
    Automatic,
    Manual {
        strategy: ManualStrategy,
        models: Option<&'a ModelSelection>,
    },
}

pub struct Input<'a> {
    pub service: Service,
    pub snapshot: &'a Snapshot,
    pub settings: &'a SettingsView,
    pub engine: &'a EngineState,
    pub now: i64,
    pub mode: Mode<'a>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub service: Service,
    pub account_id: Uuid,
    pub key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StayReason {
    AutoSwitchOff,
    ActiveUsable,
    PrimaryAlreadyActive,
    CurrentWins,
    NoEligibleTarget,
    NoActiveAccount,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "reason",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Deferral {
    SettingsDamaged,
    NoObservation,
    StaleObservation,
    UnknownOwner,
    ActiveQuotaUnknown,
    Cooldown { remaining_seconds: u64 },
    RecoveryRequired,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "reason",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Departure {
    Quota { gate: QuotaGate, exhausted: bool },
    Failures { consecutive: u32, threshold: u32 },
    ActiveDisabled,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "reason",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SwitchReason {
    Manual { strategy: ManualStrategy },
    PrimaryReturn { departure: Option<Departure> },
    OrderMove { departure: Option<Departure> },
    ActiveIneligible { departure: Departure },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Decision {
    Stay {
        reason: StayReason,
    },
    Defer {
        detail: Deferral,
    },
    Switch {
        target: Target,
        detail: SwitchReason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ExecutionCheck {
    OwnershipAndGeneration,
    SettingsAndObservation,
    SavedTarget,
    PendingOperationsAndRecovery,
    ExternalSessions,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub decision: Decision,
    pub execution_checks: Vec<ExecutionCheck>,
    pub next: Option<Target>,
}

pub fn preview(input: &Input<'_>) -> Preview {
    preview_ordered(input, None)
}

pub(crate) fn preview_ordered(input: &Input<'_>, positions: Option<&crate::account_order::Positions>) -> Preview {
    use ExecutionCheck::*;
    let decision = decide_ordered(input, positions);
    let execution_checks = match decision {
        Decision::Switch { .. } => {
            let mut checks = vec![OwnershipAndGeneration, SettingsAndObservation, SavedTarget, PendingOperationsAndRecovery];
            if input.service == Service::Codex {
                checks.push(ExternalSessions);
            }
            checks
        }
        _ => vec![],
    };
    Preview {
        decision,
        execution_checks,
        next: next_target(input, positions),
    }
}

pub(crate) fn next_target(input: &Input<'_>, positions: Option<&crate::account_order::Positions>) -> Option<Target> {
    let observed = input.snapshot.observations.iter().find(|o| o.service == input.service)?;
    let policy = &input.settings.effective;
    if observed.settings_revision != input.settings.policy_revision {
        return None;
    }
    let accounts = candidates(input, observed.observed_at, &policy.models);
    let eligible = accounts.iter().filter(|a| a.enabled_target() && a.quota.state == QuotaState::Usable && a.quota.has_margin);
    let primary = policy.primary.filter(|p| p.service == input.service && policy.strategy != Strategy::InOrder)
        .and_then(|primary| eligible.clone().find(|a| a.id == Some(primary.account_id)));
    let winner = if policy.strategy == Strategy::InOrder {
        eligible.min_by(|a, b| by_position(positions, a, b))
    } else {
        primary.or_else(|| rank(eligible, policy.strategy))
    };
    winner.and_then(Candidate::target)
}

fn candidates<'a>(input: &Input<'a>, observed_at: i64, models: &ModelSelection) -> Vec<Candidate<'a>> {
    let policy = &input.settings.effective;
    input
        .snapshot
        .accounts
        .iter()
        .filter(|a| a.service == input.service)
        .map(|account| {
            let id = account
                .provider
                .as_ref()
                .and_then(|p| p.id.as_deref())
                .and_then(|id| Uuid::parse_str(id).ok());
            let quota = if observation::fresh(account, observed_at, input.now, policy) {
                account
                    .provider
                    .as_ref()
                    .and_then(|p| p.usage.as_ref())
                    .map_or_else(Quota::default, |usage| {
                        observation::assess(input.service, usage, policy, models, input.now)
                    })
            } else {
                Quota::default()
            };
            Candidate { account, id, quota }
        })
        .collect()
}

struct Candidate<'a> {
    account: &'a AccountView,
    id: Option<Uuid>,
    quota: Quota,
}

impl Candidate<'_> {
    fn target(&self) -> Option<Target> {
        self.id
            .filter(|_| self.account.saved)
            .map(|account_id| Target {
                service: self.account.service,
                account_id,
                key: self.account.key.clone(),
            })
    }

    fn verified(&self) -> bool {
        self.account.provider.as_ref().is_some_and(|p| p.verified)
    }

    fn enabled_target(&self) -> bool {
        !self.account.active
            && self.id.is_some()
            && self.account.saved
            && !self.account.disabled
            && self.verified()
    }
}

pub fn decide(input: &Input<'_>) -> Decision {
    decide_ordered(input, None)
}

pub(crate) fn decide_ordered(input: &Input<'_>, positions: Option<&crate::account_order::Positions>) -> Decision {
    let Some(observed) = input
        .snapshot
        .observations
        .iter()
        .find(|o| o.service == input.service)
    else {
        return Decision::Defer {
            detail: Deferral::NoObservation,
        };
    };
    let policy = &input.settings.effective;
    if observed.settings_revision != input.settings.policy_revision
        || !(0..=policy.cadence_seconds as i64)
            .contains(&input.now.saturating_sub(observed.observed_at))
    {
        return Decision::Defer {
            detail: Deferral::StaleObservation,
        };
    }
    if observed.ownership == Ownership::Unknown {
        return Decision::Defer {
            detail: Deferral::UnknownOwner,
        };
    }
    let models = match input.mode {
        Mode::Manual {
            models: Some(models),
            ..
        } => models,
        _ => &policy.models,
    };
    let accounts = candidates(input, observed.observed_at, models);
    let current = accounts.iter().find(|a| a.account.active);
    if current.is_some_and(|a| {
        a.account
            .provider
            .as_ref()
            .is_some_and(|p| p.health == Health::RecoveryRequired)
    }) {
        return Decision::Defer {
            detail: Deferral::RecoveryRequired,
        };
    }
    if current.is_some_and(|a| {
        a.account
            .provider
            .as_ref()
            .is_some_and(|p| p.health == Health::UnknownIdentity)
    }) {
        return Decision::Defer {
            detail: Deferral::UnknownOwner,
        };
    }
    match input.mode {
        Mode::Manual { strategy, .. } => manual(&accounts, current, strategy, positions),
        Mode::Automatic => automatic(input, &accounts, current, observed.consecutive_failures, positions),
    }
}

fn rotation<'a>(
    accounts: &'a [Candidate<'a>],
    current: Option<&Candidate<'_>>,
    quota_aware: bool,
    positions: Option<&crate::account_order::Positions>,
) -> Option<&'a Candidate<'a>> {
    let order = |a: &Candidate<'_>, b: &Candidate<'_>| by_position(positions, a, b);
    let mut candidates: Vec<_> = accounts
        .iter()
        .filter(|a| a.enabled_target() && (!quota_aware || a.quota.state == QuotaState::Usable))
        .collect();
    candidates.sort_by(|a, b| order(a, b));
    current
        .filter(|a| a.account.saved)
        .and_then(|current| {
            candidates
                .iter()
                .copied()
                .find(|a| order(a, current).is_gt())
        })
        .or_else(|| candidates.first().copied())
}

fn by_position(
    positions: Option<&crate::account_order::Positions>,
    a: &Candidate<'_>,
    b: &Candidate<'_>,
) -> std::cmp::Ordering {
    let position = |candidate: &Candidate<'_>| positions
        .and_then(|positions| positions.iter().find(|(_, id)| Some(**id) == candidate.id)
            .map(|(position, _)| *position))
        .unwrap_or(u32::MAX);
    position(a).cmp(&position(b)).then_with(|| saved_order(a, b))
}

fn saved_order(a: &Candidate<'_>, b: &Candidate<'_>) -> std::cmp::Ordering {
    a.account
        .key
        .cmp(&b.account.key)
        .then_with(|| a.id.cmp(&b.id))
}

fn rank<'a>(
    eligible: impl Iterator<Item = &'a Candidate<'a>>,
    strategy: Strategy,
) -> Option<&'a Candidate<'a>> {
    eligible.min_by(|a, b| {
        let reset_order = match strategy {
            Strategy::Best | Strategy::InOrder => std::cmp::Ordering::Equal,
            Strategy::ConsumeFirst => match (a.quota.weekly_reset, b.quota.weekly_reset) {
                (Some(left), Some(right)) => left.cmp(&right),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            },
        };
        let headroom = || {
            b.quota
                .headroom
                .unwrap_or_default()
                .total_cmp(&a.quota.headroom.unwrap_or_default())
        };
        let current = || b.account.active.cmp(&a.account.active);
        let tied_weekly = strategy == Strategy::ConsumeFirst
            && a.quota.weekly_reset.is_some()
            && a.quota.weekly_reset == b.quota.weekly_reset;
        reset_order
            .then_with(|| {
                if tied_weekly {
                    current().then_with(headroom)
                } else {
                    headroom().then_with(current)
                }
            })
            .then_with(|| saved_order(a, b))
    })
}

fn manual(
    accounts: &[Candidate<'_>],
    current: Option<&Candidate<'_>>,
    strategy: ManualStrategy,
    positions: Option<&crate::account_order::Positions>,
) -> Decision {
    let winner = match strategy {
        ManualStrategy::Next | ManualStrategy::NextAvailable => {
            rotation(accounts, current, strategy == ManualStrategy::NextAvailable, positions)
        }
        ManualStrategy::Best | ManualStrategy::ConsumeFirst => {
            let eligible = accounts.iter().filter(|a| {
                a.quota.state == QuotaState::Usable
                    && !a.account.disabled
                    && (a.account.active || a.enabled_target())
            });
            rank(
                eligible,
                if strategy == ManualStrategy::Best {
                    Strategy::Best
                } else {
                    Strategy::ConsumeFirst
                },
            )
        }
    };
    if winner.is_some_and(|a| a.account.active) {
        Decision::Stay {
            reason: StayReason::CurrentWins,
        }
    } else {
        switch_or_stay(winner, SwitchReason::Manual { strategy })
    }
}

fn switch_or_stay(winner: Option<&Candidate<'_>>, detail: SwitchReason) -> Decision {
    match winner.and_then(Candidate::target) {
        Some(target) => Decision::Switch { target, detail },
        None => Decision::Stay {
            reason: StayReason::NoEligibleTarget,
        },
    }
}

fn automatic(
    input: &Input<'_>,
    accounts: &[Candidate<'_>],
    current: Option<&Candidate<'_>>,
    failures: u32,
    positions: Option<&crate::account_order::Positions>,
) -> Decision {
    let policy = &input.settings.effective;
    if input.settings.paused.switching {
        return Decision::Defer {
            detail: Deferral::SettingsDamaged,
        };
    }
    if !policy.auto_switch {
        return Decision::Stay {
            reason: StayReason::AutoSwitchOff,
        };
    }
    let Some(current) = current else {
        return Decision::Stay {
            reason: StayReason::NoActiveAccount,
        };
    };
    let exhausted = current.quota.state == QuotaState::Exhausted;
    let departure = if let Some(gate) = current.quota.gate.clone() {
        Some(Departure::Quota { gate, exhausted })
    } else if current.account.disabled {
        Some(Departure::ActiveDisabled)
    } else if failures >= policy.failure_count {
        Some(Departure::Failures {
            consecutive: failures,
            threshold: policy.failure_count,
        })
    } else {
        None
    };
    if departure.is_none() && current.quota.state == QuotaState::Unknown {
        return Decision::Defer {
            detail: Deferral::ActiveQuotaUnknown,
        };
    }

    let mut eligible = accounts.iter().filter(|a| {
        a.enabled_target() && a.quota.state == QuotaState::Usable && a.quota.has_margin
    });
    let in_order = policy.strategy == Strategy::InOrder;
    let primary = policy.primary.filter(|p| p.service == input.service && !in_order);
    let current_primary = primary.is_some_and(|p| Some(p.account_id) == current.id);
    let primary_target =
        primary.and_then(|primary| eligible.clone().find(|a| a.id == Some(primary.account_id)));
    let (winner, detail) = if in_order {
        let mut ranked: Vec<_> = eligible.filter(|a| a.id != current.id).collect();
        ranked.sort_by(|a, b| by_position(positions, a, b));
        let higher = ranked
            .first()
            .copied()
            .filter(|a| current.account.saved && by_position(positions, a, current).is_lt());
        if departure.is_some() {
            (ranked.first().copied(), SwitchReason::OrderMove { departure })
        } else if higher.is_some() {
            (higher, SwitchReason::OrderMove { departure: None })
        } else {
            return Decision::Stay { reason: StayReason::ActiveUsable };
        }
    } else if primary_target.is_some() {
        (primary_target, SwitchReason::PrimaryReturn { departure })
    } else if let Some(departure) = departure {
        (
            rank(&mut eligible, policy.strategy),
            SwitchReason::ActiveIneligible { departure },
        )
    } else {
        let reason = if current_primary {
            StayReason::PrimaryAlreadyActive
        } else {
            StayReason::ActiveUsable
        };
        return Decision::Stay { reason };
    };
    if winner.is_some()
        && !exhausted
        && let Some(activated) = input.engine.last_verified_activation
    {
        let elapsed = input.now.saturating_sub(activated).max(0) as u64;
        let remaining_seconds = policy.cooldown_seconds.saturating_sub(elapsed);
        if remaining_seconds > 0 {
            return Decision::Defer {
                detail: Deferral::Cooldown { remaining_seconds },
            };
        }
    }
    switch_or_stay(winner, detail)
}

#[cfg(test)]
mod tests;
