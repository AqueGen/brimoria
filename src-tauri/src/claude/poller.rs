use super::{
    accounts::ClaudeAccounts,
    credentials::{ClaudeIdentity, CredentialDocument, CredentialError},
    http::{ClaudeClient, Health, ReadResult, RequestMetadata, Transport},
    refresh::{RefreshState, RefreshTransport},
    usage::Usage,
};
use crate::{
    account_metadata,
    automation::{
        observation::{Attempt, Owner, Ownership, QuotaState, ServiceObservation, apply_policy},
        settings::SettingsView,
    },
    domain::{LimitWindow, Service},
    poller::{AccountView, ProviderMetadata, Snapshot},
};
use futures::future::{BoxFuture, join_all};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
};

pub(crate) trait UsageReader: Send + Sync {
    fn usage<'a>(
        &'a self,
        auth: &'a CredentialDocument,
        now: i64,
        last: Option<i64>,
    ) -> BoxFuture<'a, ReadResult<Usage>>;
    fn usage_if<'a>(
        &'a self,
        auth: &'a CredentialDocument,
        now: i64,
        last: Option<i64>,
        current: &'a (dyn Fn() -> bool + Sync),
    ) -> BoxFuture<'a, Option<ReadResult<Usage>>> {
        Box::pin(async move { if current() { Some(self.usage(auth, now, last).await) } else { None } })
    }
}
impl<T: Transport> UsageReader for ClaudeClient<T> {
    fn usage<'a>(
        &'a self,
        auth: &'a CredentialDocument,
        now: i64,
        last: Option<i64>,
    ) -> BoxFuture<'a, ReadResult<Usage>> {
        Box::pin(self.usage(auth, now, last))
    }
    fn usage_if<'a>(
        &'a self,
        auth: &'a CredentialDocument,
        now: i64,
        last: Option<i64>,
        current: &'a (dyn Fn() -> bool + Sync),
    ) -> BoxFuture<'a, Option<ReadResult<Usage>>> {
        Box::pin(self.usage_if(auth, now, last, current))
    }
}
struct Cache {
    auth: CredentialDocument,
    owner: Option<ClaudeIdentity>,
    usage: Option<Usage>,
    request: Option<RequestMetadata>,
    health: Health,
    retry_at: i64,
    proven: bool,
    observed: bool,
}
#[derive(Clone, Copy, PartialEq)]
enum Proof {
    Verified,
    Unknown,
    Foreign,
}
impl Cache {
    fn same_owner(&self, owner: Option<&ClaudeIdentity>) -> bool {
        self.owner.as_ref().zip(owner).is_some_and(|(a, b)| a.same_owner(b))
    }
}
// Usage endpoint budget measured by ccswap 1.2.0 (poll_policy.py): about 28-30 reads per trailing hour per identity.
const ACTIVE_READ_S: i64 = 180;
const INACTIVE_READ_S: i64 = 600;
const MANUAL_READ_S: i64 = 60;
const LIMITED_FLOOR_S: i64 = 360;
const LIMITED_CAP_S: i64 = 1800;
const LIMITED_WINDOW_S: i64 = 3600;
const RETRY_AFTER_MARGIN_S: i64 = 60;
fn read_interval(active: bool) -> i64 {
    if active { ACTIVE_READ_S } else { INACTIVE_READ_S }
}
fn pace(candidate: &Candidate) -> String {
    candidate.identity.as_ref().map_or_else(|| candidate.key.clone(), |id| format!("{}/{}", id.account_uuid, id.organization_uuid))
}
struct Throttle {
    interval: i64,
    limited_at: i64,
    until: i64,
}
fn next_interval(previous: Option<&Throttle>, now: i64) -> i64 {
    previous.filter(|t| now - t.limited_at < LIMITED_WINDOW_S)
        .map_or(LIMITED_FLOOR_S, |t| (t.interval * 3 / 2).clamp(LIMITED_FLOOR_S, LIMITED_CAP_S))
}
fn limited_wait(previous: Option<&Throttle>, now: i64, retry_at: Option<i64>) -> Throttle {
    let until = retry_at.map_or(0, |at| at + RETRY_AFTER_MARGIN_S).max(now + next_interval(previous, now));
    Throttle { interval: (until - now).min(LIMITED_CAP_S), limited_at: now, until }
}
pub(crate) struct ClaudePoller {
    pub(crate) accounts: Arc<ClaudeAccounts>,
    reader: Arc<dyn UsageReader>,
    transport: Arc<dyn RefreshTransport>,
    cache: HashMap<String, Cache>,
    throttle: HashMap<String, Throttle>,
    profile_waits: HashMap<String, Throttle>,
    reads: HashMap<String, i64>,
    samples: HashMap<String, (Usage, i64, bool)>,
    generation: u64,
    live_owner: Option<(CredentialDocument, ClaudeIdentity)>,
    profile_retry: Vec<(CredentialDocument, i64)>,
    live_throttle: Vec<(CredentialDocument, Throttle)>,
    poll_revision: u64,
    active_key: Option<String>,
    pub(crate) manual: bool,
}
struct Candidate {
    key: String,
    path: PathBuf,
    active: bool,
    saved: bool,
    disabled: bool,
    identity: Option<ClaudeIdentity>,
    id: Option<String>,
    alias: Option<String>,
}

impl ClaudePoller {
    pub(crate) fn new(
        accounts: Arc<ClaudeAccounts>,
        reader: Arc<dyn UsageReader>,
        transport: Arc<dyn RefreshTransport>,
    ) -> Self {
        Self {
            accounts,
            reader,
            transport,
            cache: HashMap::new(),
            throttle: HashMap::new(),
            profile_waits: HashMap::new(),
            reads: HashMap::new(),
            samples: HashMap::new(),
            generation: 0,
            live_owner: None,
            profile_retry: Vec::new(),
            live_throttle: Vec::new(),
            poll_revision: 0,
            active_key: None,
            manual: false,
        }
    }
    #[cfg(test)]
    pub(crate) async fn poll_once(&mut self, now: i64) -> Option<(Snapshot, u64)> {
        self.poll_with_policy(now, &SettingsView::default()).await
    }

    pub(crate) async fn poll_with_policy(&mut self, now: i64, settings: &SettingsView) -> Option<(Snapshot, u64)> {
        if self.accounts.coordinator.closed.load(Ordering::SeqCst) {
            return None;
        }
        let saved = self.accounts.store.claude_accounts();
        let live = CredentialDocument::read(&self.accounts.live.credentials);
        let proven_live = self.live_owner.as_ref().filter(|(before, owner)| {
            live.as_ref().is_ok_and(|auth| before.same_as(auth)
                && auth.identity(&self.accounts.live.global_config).is_ok_and(|id| id.same_owner(owner)))
        }).map(|(_, id)| id.clone());
        let live_profile = if proven_live.is_none()
            && let Ok(auth) = &live
            && !self.profile_retry.iter().any(|(previous, deadline)| previous.same_as(auth) && now < *deadline)
            && !self.live_throttle.iter().any(|(limited, t)| t.until > now && limited.same_lineage(auth))
        {
            Some(self.accounts.probe.profile(auth, now).await)
        } else {
            None
        };
        let identity = proven_live.or_else(|| live_profile.as_ref().and_then(|r|r.value.clone()).filter(|remote| {
            live.as_ref().is_ok_and(|auth| auth.identity(&self.accounts.live.global_config).is_ok_and(|local|local.same_owner(remote)) && CredentialDocument::read(&self.accounts.live.credentials).is_ok_and(|current|current.same_as(auth)))
        }));
        let attributable = identity.clone().or_else(|| {
            if live_profile.as_ref().is_some_and(|p| p.value.is_some()) {
                return None;
            }
            self.live_owner.as_ref().filter(|(before, owner)| {
                live.as_ref().is_ok_and(|auth| before.same_as(auth)
                    && auth.identity(&self.accounts.live.global_config).is_ok_and(|id| id.same_owner(owner)))
            }).map(|(_, id)| id.clone())
        });
        let mut candidates = Vec::new();
        let mut refresh_states = HashMap::new();
        let store_error = saved.is_err();
        for a in saved.unwrap_or_default() {
            let Ok(meta) = account_metadata::load(&a.dir) else {
                continue;
            };
            let active = attributable
                .as_ref()
                .zip(meta.claude_identity.as_ref())
                .is_some_and(|(l, s)| l.same_owner(s));
            let duplicate = live
                .as_ref()
                .ok()
                .zip(CredentialDocument::read(&a.dir.join(".credentials.json")).ok())
                .is_some_and(|(l, s)| l.same_lineage(&s));
            if duplicate && !active {
                continue;
            }
            if active && candidates.iter().any(|c: &Candidate| c.active) {
                continue;
            }
            let retry = self.cache.get(&a.key).map_or(0, |c| c.retry_at);
            if !active
                && !a.disabled
                && (attributable.is_some() || matches!(live, Err(CredentialError::Absent)))
                && now >= retry
            {
                let state = self
                    .accounts
                    .coordinator
                    .refresh(
                        crate::store::Store::new(self.accounts.store.root.clone()),
                        a.key.clone(),
                        self.transport.clone(),
                        self.accounts.clone(),
                        now,
                        self.cache
                            .get(&a.key)
                            .is_some_and(|c| c.health == Health::NeedsLogin),
                    )
                    .await;
                refresh_states.insert(a.key.clone(), state);
            }
            candidates.push(Candidate {
                key: a.key,
                path: if active {
                    self.accounts.live.credentials.clone()
                } else {
                    a.dir.join(".credentials.json")
                },
                active,
                saved: true,
                disabled: a.disabled,
                identity: if active {
                    attributable.clone()
                } else {
                    meta.claude_identity
                },
                id: Some(meta.id.to_string()),
                alias: meta.alias,
            });
        }
        if !matches!(live, Err(CredentialError::Absent)) && !candidates.iter().any(|a| a.active) {
            candidates.push(Candidate {
                key: "claude:live".into(),
                path: self.accounts.live.credentials.clone(),
                active: true,
                saved: false,
                disabled: false,
                identity: attributable.clone(),
                id: None,
                alias: None,
            });
        }
        let revision = self.accounts.coordinator.revision.load(Ordering::SeqCst);
        let reader = &self.reader;
        let cache = &self.cache;
        let throttle = &self.throttle;
        let reads = &self.reads;
        let accounts = &self.accounts;
        let unverified_live = !matches!(live, Err(CredentialError::Absent)) && identity.is_none();
        let unknown_ownership = !matches!(live, Err(CredentialError::Absent)) && attributable.is_none();
        let live_profile = &live_profile;
        let refresh_states_ref = &refresh_states;
        let manual = std::mem::take(&mut self.manual);
        let previous_active = self.active_key.as_deref();
        let requests = std::sync::Mutex::new(Vec::new());
        let dispatched = &requests;
        let profile_limits = std::sync::Mutex::new(Vec::new());
        let profile_limited = &profile_limits;
        let profile_waits = &self.profile_waits;
        let verified_live = live.as_ref().ok();
        let results = join_all(candidates.iter().map(|candidate| async move {
            if !candidate.active && unknown_ownership {return None;}
            if candidate.disabled && !candidate.active
                || matches!(refresh_states_ref.get(&candidate.key), Some(RefreshState::RecoveryRequired | RefreshState::InvalidClient | RefreshState::NeedsLogin))
            {
                return None;
            }
            let Ok(auth) = CredentialDocument::read(&candidate.path) else {
                return None;
            };
            if candidate.active && !verified_live.is_some_and(|live| live.same_as(&auth)) {
                return None;
            }
            let old = cache.get(&candidate.key).filter(|c| c.auth.same_as(&auth));
            let owned = cache.get(&candidate.key).filter(|c| c.auth.same_as(&auth) || c.same_owner(candidate.identity.as_ref()));
            if candidate.active && unverified_live {
                return live_profile.as_ref().map(|profile| {
                    let mut request = profile.request.clone();
                    request.last_success = owned.and_then(|cache| cache.request.as_ref()).and_then(|r| r.last_success);
                    (auth, ReadResult {
                        value: None,
                        health: if profile.health == Health::Fresh { Health::UnknownIdentity } else { profile.health },
                        request,
                    }, Proof::Unknown)
                });
            }
            if old.is_some_and(|c| c.retry_at > now) {
                return None;
            }
            if !candidate.active && candidate.identity.is_none() {
                return None;
            }
            let pace = pace(candidate);
            if throttle.get(&pace).is_some_and(|t| t.until > now) {
                return None;
            }
            let proven = !candidate.active && old.is_some_and(|c| c.proven && c.same_owner(candidate.identity.as_ref()));
            let due = reads.get(&pace).is_none_or(|&at| now >= at + read_interval(candidate.active)
                || candidate.active && (previous_active != Some(pace.as_str()) || manual && now >= at + MANUAL_READ_S));
            if !due && (candidate.active || proven) {
                return None;
            }
            if !candidate.active && !proven {
                if profile_waits.get(&candidate.key).is_some_and(|t| t.until > now) {
                    return None;
                }
                let profile = accounts.probe.profile(&auth,now).await;
                if profile.request.outcome == Some(super::http::Failure::RateLimited) {
                    profile_limited.lock().unwrap().push((candidate.key.clone(), profile.request.retry_at));
                }
                let actual = profile.value;
                if !actual
                    .as_ref()
                    .zip(candidate.identity.as_ref())
                    .is_some_and(|(a, b)| a.same_owner(b))
                {
                    let proof = if actual.is_some() { Proof::Foreign } else { Proof::Unknown };
                    let last = owned.filter(|_| proof != Proof::Foreign)
                        .and_then(|c| c.request.as_ref())
                        .and_then(|r| r.last_success);
                    let mut request=profile.request;
                    request.last_success=last;
                    if request.outcome.is_none() {request.outcome=Some(super::http::Failure::InvalidResponse);request.last_success=None;}
                    request.retry_at=Some(request.retry_at.unwrap_or(now+60));
                    return Some((
                        auth,
                        ReadResult {
                            value: None,
                            health: if profile.health == Health::NeedsLogin {Health::NeedsLogin} else if last.is_some() {
                                Health::Stale
                            } else {
                                Health::Unavailable
                            },
                            request,
                        },
                        proof,
                    ));
                }
                if let Some(slot) = candidate.path.parent()
                    && CredentialDocument::read(&candidate.path).is_ok_and(|c| c.same_as(&auth))
                {
                    let _ = super::grant_binding::record_if_absent(slot, &auth);
                }
                if !due {
                    let mut request = profile.request;
                    request.last_success = owned.and_then(|c| c.request.as_ref()).and_then(|r| r.last_success);
                    return Some((auth, ReadResult { value: None, health: profile.health, request }, Proof::Verified));
                }
            }
            let last = owned
                .and_then(|c| c.request.as_ref())
                .and_then(|r| r.last_success);
            let current = || !candidate.active || CredentialDocument::read(&candidate.path).is_ok_and(|c| c.same_as(&auth));
            let Some(result) = reader.usage_if(&auth, now, last, &current).await else {
                return None;
            };
            dispatched.lock().unwrap().push((pace, candidate.identity.clone(),result.request.outcome.is_some(), result.request.outcome == Some(super::http::Failure::RateLimited), result.request.retry_at));
            if !CredentialDocument::read(&candidate.path).is_ok_and(|c| c.same_as(&auth)) {
                return None;
            }
            Some((auth, result, Proof::Verified))
        }))
        .await;
        for (key, retry_at) in profile_limits.into_inner().unwrap_or_default() {
            let wait = limited_wait(self.profile_waits.get(&key), now, retry_at);
            self.profile_waits.insert(key, wait);
        }
        for (pace, owner, failed, limited, retry_at) in requests.into_inner().unwrap_or_default() {
            self.reads.insert(pace.clone(), now);
            if failed {
                if let Some(sample) = self.samples.get_mut(&pace) {
                    sample.2 = false;
                }
                for cache in self.cache.values_mut().filter(|c| c.same_owner(owner.as_ref())) {
                    cache.observed = false;
                }
            }
            if limited {
                let throttle = limited_wait(self.throttle.get(&pace), now, retry_at);
                self.throttle.insert(pace, throttle);
            } else if let Some(t) = self.throttle.get_mut(&pace).filter(|t| now - t.limited_at < LIMITED_WINDOW_S) {
                t.interval = next_interval(Some(&*t), now);
                t.until = now + t.interval;
            } else {
                self.throttle.remove(&pace);
            }
        }
        if revision != self.accounts.coordinator.revision.load(Ordering::SeqCst) {
            return None;
        }
        match (
            &live,
            CredentialDocument::read(&self.accounts.live.credentials),
        ) {
            (Ok(before), Ok(after)) if before.same_as(&after) => {
                if attributable.as_ref().is_some_and(|id| {
                    !after
                        .identity(&self.accounts.live.global_config)
                        .is_ok_and(|local| local.same_owner(id))
                }) {
                    return None;
                }
            }
            (Err(before), Err(after)) if *before == after => (),
            _ => return None,
        }
        if let Some(profile) = live_profile
            && let Ok(auth) = CredentialDocument::read(&self.accounts.live.credentials)
        {
            self.profile_retry.retain(|(previous, deadline)| *deadline > now && !previous.same_as(&auth));
            self.live_throttle.retain(|(_, t)| t.until > now || now - t.limited_at < LIMITED_WINDOW_S);
            let wait = if profile.request.outcome == Some(super::http::Failure::RateLimited) {
                let same = self.live_throttle.iter().position(|(limited, _)| limited.same_lineage(&auth));
                let throttle = limited_wait(same.map(|i| &self.live_throttle[i].1), now, profile.request.retry_at);
                let until = throttle.until;
                if let Some(i) = same {
                    self.live_throttle.remove(i);
                }
                self.live_throttle.push((CredentialDocument { value: auth.value.clone() }, throttle));
                until
            } else {
                profile.request.retry_at.unwrap_or(now + 60)
            };
            if profile.request.outcome.is_some() {
                self.profile_retry.push((auth, wait));
            }
        }
        let signed_out = matches!(live, Err(CredentialError::Absent));
        self.live_owner = live.ok().zip(attributable.clone());
        let owner = attributable.map(|id| Owner::Claude(id.account_uuid, id.organization_uuid));
        let ownership = if signed_out { Ownership::SignedOut }
            else if owner.is_some() { Ownership::Verified }
            else { Ownership::Unknown };
        let mut attempt = Attempt::Skipped;
        let mut views = Vec::new();
        let active_pace = candidates.iter().find(|c| c.active).map(pace);
        for (candidate, result) in candidates.into_iter().zip(results) {
            let key = candidate.key.clone();
            let pace = pace(&candidate);
            let fetched = result.is_some();
            let quota_observed = result.as_ref().is_some_and(|(_, result, _)| result.value.is_some());
            let usage_attempted = result.as_ref().is_some_and(|(_, result, _)| result.request.operation == super::http::Operation::Usage);
            let limited = result.as_ref().is_some_and(|(_, result, _)| result.request.outcome == Some(super::http::Failure::RateLimited));
            if candidate.active && let Some((_, result, _)) = &result {
                attempt = if quota_observed { Attempt::QuotaRead }
                    else if !candidate.disabled && result.request.outcome.is_some() && !limited { Attempt::Failed }
                    else { Attempt::Skipped };
            }
            if let Some((auth, mut result, proof)) = result {
                let removed = self.cache.remove(&key);
                let (owner, previous, proven) = match (proof, removed) {
                    (Proof::Foreign, _) | (Proof::Unknown, None) => (None, None, false),
                    (Proof::Verified, removed) => (
                        candidate.identity.clone(),
                        removed.filter(|c| c.same_owner(candidate.identity.as_ref())).and_then(|c| c.usage),
                        true,
                    ),
                    (Proof::Unknown, Some(c)) => {
                        let proven = c.proven && c.auth.same_as(&auth);
                        (c.owner, c.usage, proven)
                    }
                };
                let usage = result.value.or(previous);
                if quota_observed && candidate.identity.is_some() && let Some(usage) = &usage {
                    self.samples.insert(pace.clone(), (usage.clone(), now, true));
                }
                let retry_at = if limited && !usage_attempted && !candidate.active
                    && let Some(at) = self.profile_waits.get(&key).map(|t| t.until)
                {
                    result.request.retry_at = Some(at);
                    at
                } else if limited {
                    let at = self.throttle.get(&pace).map_or(now + LIMITED_FLOOR_S, |t| t.until);
                    result.request.retry_at = Some(at);
                    at
                } else {
                    result
                        .request
                        .retry_at
                        .unwrap_or(if result.request.outcome.is_some() {
                            now + 60
                        } else {
                            0
                        })
                };
                self.cache.insert(
                    key.clone(),
                    Cache {
                        auth,
                        owner,
                        usage,
                        request: Some(result.request),
                        health: result.health,
                        retry_at,
                        proven,
                        observed: quota_observed,
                    },
                );
            }
            let kept = self
                .cache
                .get(&key)
                .filter(|_| !candidate.disabled || candidate.active);
            let cache = kept.filter(|c| {
                    CredentialDocument::read(&candidate.path).is_ok_and(|a| a.same_as(&c.auth))
                });
            let carried = if candidate.active { kept } else { cache.filter(|c| c.proven) }
                .filter(|c| c.same_owner(candidate.identity.as_ref()));
            let cached = !fetched && carried.is_some() && cache.is_some_and(|c| c.observed);
            let reused = (!quota_observed && !cached && candidate.identity.is_some()
                && if candidate.active { identity.is_some() } else { cache.is_some_and(|c| c.proven) }
                && cache.is_none_or(|c| c.request.as_ref().is_none_or(|r| r.operation != super::http::Operation::Usage)))
                .then(|| self.samples.get(&pace)).flatten();
            let quota_observed = quota_observed || cached || reused.is_some_and(|(_, _, ok)| *ok);
            let usage = reused.map(|(u, _, _)| u.clone()).or_else(|| carried.and_then(|c| c.usage.clone()));
            let refresh = refresh_states.get(&key).copied();
            let unknown = candidate.active && identity.is_none();
            let health = if refresh == Some(RefreshState::NeedsLogin) {
                Health::NeedsLogin
            } else if refresh == Some(RefreshState::InvalidClient) {
                Health::Unavailable
            } else if refresh == Some(RefreshState::RecoveryRequired) {
                Health::RecoveryRequired
            } else if !candidate.active && (unknown_ownership || candidate.disabled) {
                Health::Paused
            } else if cache.is_some_and(|c| c.health == Health::NeedsLogin) {
                Health::NeedsLogin
            } else if unknown && candidate.identity.is_none() {
                Health::UnknownIdentity
            } else if reused.is_some_and(|(_, _, ok)| *ok) {
                Health::Fresh
            } else if !quota_observed && usage.is_some() {
                Health::Stale
            } else {
                cache.map_or(Health::Unavailable, |c| c.health)
            };
            let error = if store_error {
                Some("Claude account store unavailable".into())
            } else if health == Health::NeedsLogin {
                Some("needs login".into())
            } else if refresh == Some(RefreshState::InvalidClient) {
                Some("Claude OAuth client rejected".into())
            } else if unknown {
                Some("Claude identity is unconfirmed; sign in and retry".into())
            } else if refresh == Some(RefreshState::RecoveryRequired) {
                Some("Claude recovery is required before retrying".into())
            } else if !matches!(health, Health::Fresh) && !candidate.disabled {
                Some("Claude usage unavailable".into())
            } else {
                None
            };
            let windows = usage
                .as_ref()
                .map(|u| {
                    u.windows
                        .iter()
                        .filter_map(|w| {
                            w.effective(now).map(|used_percent| LimitWindow {
                                kind: w.kind.clone(),
                                used_percent,
                                resets_at: w.resets_at,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let updated_at = reused.map(|(_, at, _)| *at).or_else(|| carried
                .and_then(|c| c.request.as_ref())
                .and_then(|r| r.last_success))
                .unwrap_or(0);
            let verified = !matches!(health, Health::NeedsLogin | Health::UnknownIdentity | Health::Paused | Health::RecoveryRequired)
                && if candidate.active { identity.is_some() } else { cache.is_some() && (usage_attempted || cached || reused.is_some()) };
            let mut view = AccountView {
                service: Service::Claude,
                key: key.clone(),
                email: candidate
                    .identity
                    .as_ref()
                    .and_then(|i| i.email.clone())
                    .unwrap_or_default(),
                plan: candidate
                    .identity
                    .as_ref()
                    .and_then(|i| i.subscription.clone())
                    .unwrap_or_default(),
                active: candidate.active,
                saved: candidate.saved,
                disabled: candidate.disabled,
                windows,
                credits: candidate.id.as_ref().and_then(|id| uuid::Uuid::parse_str(id).ok()).and_then(|id| super::credits::list(&self.accounts.store, id, now).ok()).unwrap_or_default(),
                blocked: false,
                headroom: 0.0,
                free_at: None,
                error,
                updated_at,
                provider: Some(ProviderMetadata {
                    id: candidate.id,
                    alias: candidate.alias,
                    identity: candidate.identity,
                    usage,
                    health,
                    request: cache.and_then(|c| c.request.clone()),
                    refresh,
                    quota_state: QuotaState::Unknown,
                    verified,
                    quota_observed,
                    available_credit_count: None,
                    credits_associated: false,
                    fresh_for: read_interval(candidate.active),
                }),
            };
            apply_policy(&mut view, settings, now);
            views.push(view);
        }
        self.cache
            .retain(|key, _| views.iter().any(|v| &v.key == key));
        views.sort_by(|a, b| b.active.cmp(&a.active).then_with(|| a.key.cmp(&b.key)));
        self.active_key = active_pace;
        self.generation += 1;
        self.poll_revision = revision;
        Some((
            Snapshot {
                accounts: views,
                taken_at: now,
                observations: vec![ServiceObservation {
                    service: Service::Claude, generation: self.generation, settings_revision: settings.policy_revision,
                    observed_at: now, ownership, owner, consecutive_failures: 0, attempt,
                }],
            },
            revision,
        ))
    }

    pub(crate) fn retry_deadline(&self, now: i64) -> Option<i64> {
        self.cache.values().map(|cache| cache.retry_at)
            .chain(self.profile_retry.iter().map(|(_, deadline)| *deadline))
            .filter(|deadline| *deadline > now).min()
    }

    pub(crate) fn notification_current(&self, account: &AccountView, observed: &ServiceObservation) -> bool {
        if self.generation != observed.generation
            || self.accounts.coordinator.revision.load(Ordering::SeqCst) != self.poll_revision
        {
            return false;
        }
        let Some(cache) = self.cache.get(&account.key) else { return false };
        if account.active {
            return self.live_owner.as_ref().is_some_and(|(prior, owner)| {
                prior.same_as(&cache.auth) && CredentialDocument::read(&self.accounts.live.credentials)
                    .is_ok_and(|auth| auth.same_as(prior)
                        && auth.identity(&self.accounts.live.global_config).is_ok_and(|current| current.same_owner(owner)))
            });
        }
        let active = CredentialDocument::read(&self.accounts.live.credentials);
        let same_live = match (active, &self.live_owner) {
            (Ok(current), Some((prior, owner))) => current.same_as(prior)
                && current.identity(&self.accounts.live.global_config).is_ok_and(|actual| actual.same_owner(owner)),
            (Err(CredentialError::Absent), None) => observed.ownership == Ownership::SignedOut,
            _ => false,
        };
        same_live && self.accounts.find(&account.key).is_ok_and(|saved| {
            !saved.disabled && CredentialDocument::read(&saved.dir.join(".credentials.json"))
                .is_ok_and(|auth| auth.same_as(&cache.auth))
        })
    }

    pub(crate) async fn strategy_switch(
        &self,
        observed: &ServiceObservation,
        id: uuid::Uuid,
        history: Option<Arc<crate::journal::SwitchHistory>>,
        check: impl Fn() -> bool + Send + 'static,
    ) -> Result<bool, crate::automation::lifecycle::ActionError> {
        use super::accounts::AccountError;
        use crate::automation::lifecycle::ActionError;

        if !check() || self.generation != observed.generation {
            return Err(ActionError::Superseded);
        }
        let live = CredentialDocument::read(&self.accounts.live.credentials);
        if self.profile_retry.iter().any(|(auth, retry)| *retry > crate::poller::unix_now() && live.as_ref().is_ok_and(|l| l.same_as(auth))) {
            return Err(ActionError::Busy);
        }
        let target = self.accounts.store.find_saved(Service::Claude, id).ok().flatten()
            .filter(|target| !target.disabled).ok_or(ActionError::Superseded)?;
        let target_auth = CredentialDocument::read(&target.dir.join(".credentials.json")).ok()
            .filter(|auth| self.cache.get(&target.key).is_some_and(|cached| auth.same_as(&cached.auth)))
            .ok_or(ActionError::Superseded)?;
        let active = self.live_owner.as_ref().map(|(auth, owner)| {
            CredentialDocument::read(&self.accounts.live.credentials).ok()
                .filter(|current| current.same_as(auth))
                .map(|current| (current, owner.clone()))
                .ok_or(ActionError::Superseded)
        }).transpose()?;
        let signed_out = observed.ownership == Ownership::SignedOut;
        self.accounts.switch_recorded(target.key, Some(self.poll_revision), history, move |target, before| {
            let active_matches = match (&active, before) {
                (Some((auth, owner)), Some((current, actual))) =>
                    auth.same_as(current) && owner.same_owner(actual),
                (None, None) => signed_out,
                _ => false,
            };
            if !active_matches || target.disabled
                || !account_metadata::load(&target.dir).is_ok_and(|meta| meta.id == id)
                || !CredentialDocument::read(&target.dir.join(".credentials.json")).is_ok_and(|current| current.same_as(&target_auth))
                || !check()
            {
                return Err(AccountError::Changed);
            }
            Ok(())
        }).await.map_err(|error| match error {
            AccountError::Busy => ActionError::Busy,
            AccountError::Changed | AccountError::NotFound => ActionError::Superseded,
            AccountError::RecoveryRequired => ActionError::RecoveryRequired,
            _ => ActionError::VerificationFailed,
        })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::super::{
        accounts::tests::{SessionFixture, setup},
        credentials::read_object,
        http::{Failure, Operation, Reply, Source},
        refresh::RefreshReply,
    };
    use super::*;
    use std::{
        sync::{Mutex, atomic::AtomicUsize},
        time::Duration,
    };
    struct Reader {
        seen: Mutex<Vec<String>>,
        change: Option<PathBuf>,
    }
    impl UsageReader for Reader {
        fn usage<'a>(
            &'a self,
            auth: &'a CredentialDocument,
            now: i64,
            _: Option<i64>,
        ) -> BoxFuture<'a, ReadResult<Usage>> {
            Box::pin(async move {
                self.seen.lock().unwrap().push(
                    auth.value["fixtureOrg"]
                        .as_str()
                        .unwrap_or("unknown")
                        .into(),
                );
                if let Some(path) = &self.change {
                    crate::store::write_atomic(path,br#"{"oauthAccount":{"accountUuid":"changed","organizationUuid":"changed"}}"#).unwrap();
                }
                ReadResult {
                    value: Some(Usage {
                        windows: vec![super::super::usage::UsageWindow {
                            kind: "5h".into(),
                            used_percent: None,
                            resets_at: None,
                            active: Some(true),
                        }],
                        usage_allowed: None,
                    }),
                    health: Health::Fresh,
                    request: RequestMetadata {
                        operation: Operation::Usage,
                        source: Source::OAuthUsage,
                        timestamp: now,
                        outcome: None,
                        status: Some(200),
                        last_success: Some(now),
                        retry_at: None,
                    },
                }
            })
        }
    }
    struct Refresh(AtomicUsize);
    impl RefreshTransport for Refresh {
        fn post<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<RefreshReply, ()>> {
            Box::pin(async move {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(())
            })
        }
    }
    fn fresh(path: &std::path::Path) {
        let mut a = read_object(path).unwrap();
        a["claudeAiOauth"]["expiresAt"] = 10_000_000.into();
        crate::store::write_atomic(path, &serde_json::to_vec(&a).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn automation_uses_verified_claude_transaction_and_rejects_changed_generations() {
        use crate::{automation::{decision::{ManualStrategy, Mode}, settings::Settings}, commands::{AppState, run_strategy}, poller::{AppServerFactory, Poller, unix_now}, store::Store};

        struct Measured;
        impl UsageReader for Measured {
            fn usage<'a>(&'a self, auth: &'a CredentialDocument, now: i64, _: Option<i64>) -> BoxFuture<'a, ReadResult<Usage>> {
                Box::pin(async move {
                    let exhausted = auth.value["fixtureOrg"] == "org-a";
                    ReadResult {
                        value: Some(Usage {
                            windows: vec![super::super::usage::UsageWindow {
                                kind: "5h".into(), used_percent: Some(if exhausted { 100.0 } else { 0.0 }),
                                resets_at: Some(now + 3600), active: Some(true),
                            }],
                            usage_allowed: Some(!exhausted),
                        }),
                        health: Health::Fresh,
                        request: RequestMetadata {
                            operation: Operation::Usage, source: Source::OAuthUsage, timestamp: now,
                            outcome: None, status: Some(200), last_success: Some(now), retry_at: None,
                        },
                    }
                })
            }
        }

        for race in ["running-auto", "running-manual", "external", "disabled", "recovery", "busy", "verification"] {
            let t = tempfile::tempdir().unwrap();
            let (mut accounts, target) = setup(t.path(), if race == "verification" { 5 } else { usize::MAX });
            let running = matches!(race, "running-auto" | "running-manual");
            if running {
                Arc::get_mut(&mut accounts).unwrap().sessions = Arc::new(SessionFixture(super::super::sessions::SessionState::Owned));
            }
            for path in [&accounts.live.credentials, &target.dir.join(".credentials.json")] {
                let mut fixture = read_object(path).unwrap();
                fixture["claudeAiOauth"]["expiresAt"] = ((unix_now() + 86400) * 1000).into();
                crate::store::write_atomic(path, &serde_json::to_vec(&fixture).unwrap()).unwrap();
            }
            let mut worker = ClaudePoller::new(accounts.clone(), Arc::new(Measured), Arc::new(Refresh(AtomicUsize::new(0))));
            let (snapshot, _) = worker.poll_once(unix_now()).await.unwrap();
            let root = accounts.store.root.clone();
            let codex_home = t.path().join("unused-codex");
            let mut state = AppState::new(Poller::new(Store::new(root.clone()), AppServerFactory, codex_home.clone()), Store::new(root));
            state.claude = Some(accounts.clone());
            state.claude_poller = Some(Arc::new(tokio::sync::Mutex::new(worker)));
            *state.last.write().unwrap() = snapshot.clone();
            match race {
                "external" => {
                    let external = super::super::accounts::tests::profile(&t.path().join("external"), "org-c");
                    crate::store::copy_atomic(&external.credentials, &accounts.live.credentials).unwrap();
                    crate::store::copy_atomic(&external.global_config, &accounts.live.global_config).unwrap();
                }
                "disabled" => accounts.set_disabled(target.key.clone(), true).await.unwrap(),
                "recovery" => {
                    let pending = accounts.store.root.join("recovery/refresh/pending");
                    std::fs::create_dir_all(&pending).unwrap();
                    std::fs::write(pending.join("manifest.json"), r#"{"state":"pending"}"#).unwrap();
                }
                _ => (),
            }
            let _busy = if race == "busy" { Some(state.claude_poller.as_ref().unwrap().lock().await) } else { None };
            let before = CredentialDocument::read(&accounts.live.credentials).unwrap();
            let settings = Arc::new(Settings::load(t.path().join("settings.json")));
            let mode = if race == "running-manual" {
                Mode::Manual { strategy: ManualStrategy::Best, models: None }
            } else {
                Mode::Automatic
            };
            let result = tokio::time::timeout(Duration::from_secs(5),
                run_strategy(&state, settings.clone(), &snapshot, Service::Claude, mode, &crate::codex::accounts::AppServerProbe)
            ).await.unwrap();
            if running {
                let (result, event) = result.unwrap();
                assert!(result.changed);
                if race == "running-auto" {
                    assert_eq!(event.unwrap().target.key, target.key);
                } else {
                    assert!(event.is_none());
                }
                assert_eq!(read_object(&accounts.live.credentials).unwrap()["fixtureOrg"], "org-b");
                assert!(run_strategy(&state, settings, &snapshot, Service::Claude, Mode::Automatic, &crate::codex::accounts::AppServerProbe).await.is_err());
            } else {
                assert!(result.is_err(), "{race}");
                assert!(CredentialDocument::read(&accounts.live.credentials).unwrap().same_as(&before), "{race}");
            }
            assert!(!codex_home.exists());
        }
    }
    #[tokio::test]
    async fn typed_profile_failures_and_refresh_rejections_remain_actionable() {
        struct FailingProfile(u16);
        impl Transport for FailingProfile {
            fn get<'a>(&'a self,_:Operation,_:&'a str)->BoxFuture<'a,Result<Reply,Failure>> {Box::pin(async move {Ok(Reply{status:self.0,retry_after:Some("120".into()),body:b"{}".to_vec()})})}
        }
        for status in [401,429] {
            let t=tempfile::tempdir().unwrap();let (mut accounts,target)=setup(t.path(),usize::MAX);
            std::fs::remove_file(&accounts.live.credentials).unwrap();fresh(&target.dir.join(".credentials.json"));
            Arc::get_mut(&mut accounts).unwrap().probe=Arc::new(ClaudeClient::with_transport(FailingProfile(status)));
            let reader=Arc::new(Reader{seen:Mutex::new(vec![]),change:None});
            let mut p=ClaudePoller::new(accounts,reader.clone(),Arc::new(Refresh(AtomicUsize::new(0))));
            let (s,_)=p.poll_once(100).await.unwrap();let a=&s.accounts[0];let meta=a.provider.as_ref().unwrap();
            assert_eq!(meta.request.as_ref().unwrap().status,Some(status));
            assert_eq!(meta.request.as_ref().unwrap().retry_at,Some(if status==429 {460} else {220}));
            assert_eq!(meta.health,if status==401 {Health::NeedsLogin} else {Health::Unavailable});
            assert!(reader.seen.lock().unwrap().is_empty());
        }
        for state in ["invalid_grant","invalid_client"] {
            let t=tempfile::tempdir().unwrap();let (accounts,target)=setup(t.path(),usize::MAX);
            fresh(&target.dir.join(".credentials.json"));
            let dir=accounts.store.root.join("recovery/refresh").join(uuid::Uuid::new_v4().to_string());
            super::super::private_fs::private_dir(&dir).unwrap();
            crate::store::copy_atomic(&target.dir.join(".credentials.json"),&dir.join("predecessor")).unwrap();
            let id=crate::account_metadata::load(&target.dir).unwrap().id;
            crate::store::write_atomic(&dir.join("manifest.json"),&serde_json::to_vec(&serde_json::json!({"version":1,"account_id":id,"state":state})).unwrap()).unwrap();
            let mut p=ClaudePoller::new(accounts,Arc::new(Reader{seen:Mutex::new(vec![]),change:None}),Arc::new(Refresh(AtomicUsize::new(0))));
            let (s,_)=p.poll_once(100).await.unwrap();let a=s.accounts.iter().find(|a|a.key==target.key).unwrap();
            assert_eq!(a.provider.as_ref().unwrap().health,if state=="invalid_grant" {Health::NeedsLogin} else {Health::Unavailable});
            assert!(a.error.is_some());
        }
    }
    #[tokio::test]
    async fn unknown_rotated_live_owner_suspends_all_stored_profile_usage_and_refresh_reads() {
        let t=tempfile::tempdir().unwrap();
        let (accounts,_)=setup(t.path(),1);
        accounts.store.save_claude(&accounts.live,None).unwrap();
        let mut live=read_object(&accounts.live.credentials).unwrap();
        live["claudeAiOauth"]["accessToken"]="synthetic-external-rotation".into();
        live["claudeAiOauth"]["refreshToken"]="synthetic-external-grant".into();
        crate::store::write_atomic(&accounts.live.credentials,&serde_json::to_vec(&live).unwrap()).unwrap();
        let reader=Arc::new(Reader{seen:Mutex::new(vec![]),change:None});
        let refresh=Arc::new(Refresh(AtomicUsize::new(0)));
        let mut poller=ClaudePoller::new(accounts,reader.clone(),refresh.clone());
        let (snapshot,_)=poller.poll_once(100).await.unwrap();
        assert!(reader.seen.lock().unwrap().is_empty());
        assert_eq!(refresh.0.load(Ordering::SeqCst),0);
        assert!(snapshot.accounts.iter().filter(|a| !a.active).all(|a| a.provider.as_ref().unwrap().health != Health::Fresh));
    }
    #[tokio::test]
    async fn corrupted_persisted_display_labels_cannot_escape_in_combined_snapshot() {
        let t=tempfile::tempdir().unwrap();let (accounts,target)=setup(t.path(),usize::MAX);
        let auth=CredentialDocument::read(&target.dir.join(".credentials.json")).unwrap();
        let mut meta=crate::account_metadata::load(&target.dir).unwrap();
        meta.claude_identity.as_mut().unwrap().subscription=Some(auth.bearer().into());
        crate::account_metadata::save(&target.dir,&meta).unwrap();
        let reader=Arc::new(Reader{seen:Mutex::new(vec![]),change:None});
        let mut p=ClaudePoller::new(accounts,reader,Arc::new(Refresh(AtomicUsize::new(0))));
        let (snapshot,_)=p.poll_once(100).await.unwrap();
        let text=serde_json::to_string(&snapshot).unwrap();
        assert!(!text.contains(auth.bearer()));
        assert!(!text.contains(auth.refresh_grant().unwrap()));
    }
    #[tokio::test]
    async fn active_saved_copy_is_never_read_or_refreshed_and_unknown_measurements_stay_null() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), 0);
        fresh(&target.dir.join(".credentials.json"));
        accounts.save_live(None).await.unwrap();
        let reader = Arc::new(Reader {
            seen: Mutex::new(vec![]),
            change: None,
        });
        let refresh = Arc::new(Refresh(AtomicUsize::new(0)));
        let mut p = ClaudePoller::new(accounts, reader.clone(), refresh.clone());
        let (s, _) = p.poll_once(100).await.unwrap();
        assert_eq!(s.accounts.iter().filter(|a| a.active).count(), 1);
        assert_eq!(s.accounts.len(), 2);
        assert_eq!(
            reader
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.as_str() == "org-a")
                .count(),
            1
        );
        assert_eq!(refresh.0.load(Ordering::SeqCst), 0);
        assert!(
            s.accounts
                .iter()
                .all(|a| a.windows.is_empty() && a.headroom == 0.0)
        );
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"used_percent\":null"));
        assert!(!json.contains("synthetic"));
        assert!(!json.contains(".credentials"));
    }
    #[tokio::test]
    async fn unknown_active_identity_suspends_all_refresh_and_disabled_slots_are_not_read() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), 0);
        accounts
            .store
            .set_disabled(Service::Claude, &target.key, true)
            .unwrap();
        std::fs::write(&accounts.live.global_config, b"bad").unwrap();
        let reader = Arc::new(Reader {
            seen: Mutex::new(vec![]),
            change: None,
        });
        let refresh = Arc::new(Refresh(AtomicUsize::new(0)));
        let mut p = ClaudePoller::new(accounts, reader.clone(), refresh.clone());
        let (s, _) = p.poll_once(100).await.unwrap();
        assert_eq!(refresh.0.load(Ordering::SeqCst), 0);
        assert!(reader.seen.lock().unwrap().is_empty());
        assert!(
            s.accounts
                .iter()
                .find(|a| a.active)
                .unwrap()
                .provider
                .as_ref()
                .unwrap()
                .identity
                .is_none()
        );
    }
    #[tokio::test]
    async fn a_matching_profile_probe_heals_a_missing_identity_binding() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), usize::MAX);
        let reader = Arc::new(Reader { seen: Mutex::new(vec![]), change: None });
        let refresh = Arc::new(Refresh(AtomicUsize::new(0)));
        fresh(&target.dir.join(".credentials.json"));
        let saved = CredentialDocument::read(&target.dir.join(".credentials.json")).unwrap();
        assert!(!super::super::grant_binding::bound(&target.dir, &saved));
        let mut p = ClaudePoller::new(accounts, reader, refresh);
        p.poll_once(100).await.unwrap();
        let saved = CredentialDocument::read(&target.dir.join(".credentials.json")).unwrap();
        assert!(super::super::grant_binding::bound(&target.dir, &saved));
    }
    #[tokio::test]
    async fn known_signed_out_home_still_allows_proven_inactive_refresh() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, _) = setup(t.path(), 0);
        std::fs::remove_file(&accounts.live.credentials).unwrap();
        let reader = Arc::new(Reader {
            seen: Mutex::new(vec![]),
            change: None,
        });
        let refresh = Arc::new(Refresh(AtomicUsize::new(0)));
        let mut p = ClaudePoller::new(accounts, reader, refresh.clone());
        let (s, _) = p.poll_once(100).await.unwrap();
        assert_eq!(refresh.0.load(Ordering::SeqCst), 1);
        assert!(!s.accounts.iter().any(|a| a.active));
        assert_eq!(s.observations[0].ownership, Ownership::SignedOut);
    }
    #[tokio::test]
    async fn external_identity_change_invalidates_in_flight_usage() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), 0);
        fresh(&target.dir.join(".credentials.json"));
        let reader = Arc::new(Reader {
            seen: Mutex::new(vec![]),
            change: Some(accounts.live.global_config.clone()),
        });
        let mut p = ClaudePoller::new(accounts, reader, Arc::new(Refresh(AtomicUsize::new(0))));
        assert!(p.poll_once(100).await.is_none());
    }
    struct Slow;
    impl Transport for Slow {
        fn get<'a>(&'a self, _: Operation, _: &'a str) -> BoxFuture<'a, Result<Reply, Failure>> {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Err(Failure::Timeout)
            })
        }
    }
    struct Failing(AtomicUsize);
    impl UsageReader for Failing {
        fn usage<'a>(
            &'a self,
            _: &'a CredentialDocument,
            now: i64,
            last: Option<i64>,
        ) -> BoxFuture<'a, ReadResult<Usage>> {
            Box::pin(async move {
                let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
                ReadResult {
                    value: first.then(|| Usage {
                        windows: vec![super::super::usage::UsageWindow {
                            kind: "5h".into(),
                            used_percent: Some(12.0),
                            resets_at: None,
                            active: Some(true),
                        }],
                        usage_allowed: Some(true),
                    }),
                    health: if first { Health::Fresh } else { Health::Stale },
                    request: RequestMetadata {
                        operation: Operation::Usage,
                        source: Source::OAuthUsage,
                        timestamp: now,
                        outcome: (!first).then_some(Failure::Timeout),
                        status: None,
                        last_success: if first { Some(now) } else { last },
                        retry_at: None,
                    },
                }
            })
        }
    }
    struct Throttled {
        reads: AtomicUsize,
        ok: Vec<usize>,
        retry_after: i64,
    }
    impl Throttled {
        fn new(ok: &[usize], retry_after: i64) -> Arc<Self> {
            Arc::new(Self { reads: AtomicUsize::new(0), ok: ok.to_vec(), retry_after })
        }
    }
    impl UsageReader for Throttled {
        fn usage<'a>(&'a self, _: &'a CredentialDocument, now: i64, last: Option<i64>) -> BoxFuture<'a, ReadResult<Usage>> {
            Box::pin(async move {
                let ok = self.ok.contains(&self.reads.fetch_add(1, Ordering::SeqCst));
                ReadResult {
                    value: ok.then(|| Usage {
                        windows: vec![super::super::usage::UsageWindow { kind: "5h".into(), used_percent: Some(12.0), resets_at: None, active: Some(true) }],
                        usage_allowed: Some(true),
                    }),
                    health: if ok { Health::Fresh } else { Health::Stale },
                    request: RequestMetadata {
                        operation: Operation::Usage,
                        source: Source::OAuthUsage,
                        timestamp: now,
                        outcome: (!ok).then_some(Failure::RateLimited),
                        status: (!ok).then_some(429),
                        last_success: if ok { Some(now) } else { last },
                        retry_at: (!ok).then_some(now + self.retry_after),
                    },
                }
            })
        }
    }
    #[tokio::test]
    async fn a_slot_holding_another_owner_drops_the_previous_owner_usage() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), usize::MAX);
        let slot = target.dir.join(".credentials.json");
        fresh(&slot);
        let mut p = ClaudePoller::new(accounts, Arc::new(Failing(AtomicUsize::new(0))), Arc::new(Refresh(AtomicUsize::new(0))));
        let (s, _) = p.poll_once(100).await.unwrap();
        assert_eq!(s.accounts.iter().find(|a| a.key == target.key).unwrap().windows[0].used_percent, 12.0);
        let mut other = read_object(&slot).unwrap();
        other["fixtureOrg"] = "org-c".into();
        other["claudeAiOauth"]["refreshToken"] = "synthetic-grant-org-c".into();
        crate::store::write_atomic(&slot, &serde_json::to_vec(&other).unwrap()).unwrap();
        let (s, _) = p.poll_once(200).await.unwrap();
        let row = s.accounts.iter().find(|a| a.key == target.key).unwrap();
        let meta = row.provider.as_ref().unwrap();
        assert!(row.windows.is_empty() && meta.usage.is_none(), "org-b usage must not stay on an org-c credential");
        assert_eq!(meta.request.as_ref().unwrap().last_success, None);
    }
    #[tokio::test]
    async fn a_failed_profile_during_rotation_hides_but_keeps_the_last_usage() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), 2);
        accounts.set_disabled(target.key, true).await.unwrap();
        let live = accounts.live.credentials.clone();
        let mut p = ClaudePoller::new(accounts, Arc::new(Failing(AtomicUsize::new(0))), Arc::new(Refresh(AtomicUsize::new(0))));
        let (s, _) = p.poll_once(100).await.unwrap();
        assert_eq!(s.accounts.iter().find(|a| a.active).unwrap().windows[0].used_percent, 12.0);
        let mut rotated = read_object(&live).unwrap();
        rotated["claudeAiOauth"]["refreshToken"] = "synthetic-rotated-same-owner".into();
        crate::store::write_atomic(&live, &serde_json::to_vec(&rotated).unwrap()).unwrap();
        let (s, _) = p.poll_once(200).await.unwrap();
        let active = s.accounts.iter().find(|a| a.active).unwrap();
        assert!(active.windows.is_empty(), "usage stays hidden while the owner is unknown");
        let (s, _) = p.poll_once(1_000).await.unwrap();
        let active = s.accounts.iter().find(|a| a.active).unwrap();
        assert_eq!(active.windows[0].used_percent, 12.0, "the same owner gets the last usage back");
    }
    #[tokio::test]
    async fn a_parked_live_sample_is_never_shown_for_another_owner() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), 2);
        accounts.set_disabled(target.key, true).await.unwrap();
        let (credentials, config) = (accounts.live.credentials.clone(), accounts.live.global_config.clone());
        let mut p = ClaudePoller::new(accounts, Arc::new(Failing(AtomicUsize::new(0))), Arc::new(Refresh(AtomicUsize::new(0))));
        let (s, _) = p.poll_once(100).await.unwrap();
        assert_eq!(s.accounts.iter().find(|a| a.active).unwrap().windows[0].used_percent, 12.0);
        let other = super::super::accounts::tests::profile(&t.path().join("other"), "org-c");
        crate::store::copy_atomic(&other.credentials, &credentials).unwrap();
        crate::store::copy_atomic(&other.global_config, &config).unwrap();
        let (s, _) = p.poll_once(200).await.unwrap();
        assert!(s.accounts.iter().find(|a| a.active).unwrap().windows.is_empty());
        let (s, _) = p.poll_once(1_000).await.unwrap();
        let active = s.accounts.iter().find(|a| a.active).unwrap();
        assert_eq!(active.provider.as_ref().unwrap().identity.as_ref().unwrap().organization_uuid, "org-c");
        assert!(active.windows.is_empty(), "org-a usage must not appear as org-c usage");
    }
    #[tokio::test]
    async fn a_saved_slot_hides_old_usage_until_its_new_credential_is_verified() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), 3);
        let slot = target.dir.join(".credentials.json");
        fresh(&slot);
        let mut p = ClaudePoller::new(accounts, Arc::new(Failing(AtomicUsize::new(0))), Arc::new(Refresh(AtomicUsize::new(0))));
        let row = |s: &Snapshot| s.accounts.iter().find(|a| a.key == target.key).unwrap().windows.clone();
        let (s, _) = p.poll_once(100).await.unwrap();
        assert_eq!(row(&s)[0].used_percent, 12.0);
        let mut rotated = read_object(&slot).unwrap();
        rotated["claudeAiOauth"]["refreshToken"] = "synthetic-rotated-org-b".into();
        crate::store::write_atomic(&slot, &serde_json::to_vec(&rotated).unwrap()).unwrap();
        let (s, _) = p.poll_once(200).await.unwrap();
        assert!(row(&s).is_empty(), "hidden while the new credential owner is unknown");
        let (s, _) = p.poll_once(1_000).await.unwrap();
        assert_eq!(row(&s)[0].used_percent, 12.0, "shown again once the same owner is verified");
    }
    #[tokio::test]
    async fn rate_limits_back_off_by_half_again_up_to_half_an_hour_and_are_not_account_failures() {
        for (retry_after, expected) in [(0, [360, 540, 810, 1215, 1800, 1800]), (900, [960, 1440, 1800, 1800, 1800, 1800])] {
            let t = tempfile::tempdir().unwrap();
            let (accounts, target) = setup(t.path(), 0);
            accounts.set_disabled(target.key, true).await.unwrap();
            let reader = Throttled::new(&[0], retry_after);
            let mut p = ClaudePoller::new(accounts, reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
            let last = std::sync::RwLock::new(Snapshot::default());
            let live = p.accounts.live.credentials.clone();
            p.poll_once(100).await.unwrap();
            let mut now = 280;
            let mut waits = vec![];
            for round in 0..6 {
                let (s, _) = p.poll_once(now).await.unwrap();
                let active = s.accounts.iter().find(|a| a.active).unwrap();
                assert_eq!(active.windows[0].used_percent, 12.0, "the last good value stays visible");
                assert_eq!(active.provider.as_ref().unwrap().health, Health::Stale);
                let at = active.provider.as_ref().and_then(|p| p.request.as_ref()).and_then(|r| r.retry_at).unwrap();
                waits.push(at - now);
                let accepted = crate::poller::merge_snapshot(&last, Service::Claude, s);
                assert_eq!(accepted.observations[0].consecutive_failures, 0, "a rate limit is not an account failure");
                if round == 0 {
                    let mut rotated = read_object(&live).unwrap();
                    rotated["claudeAiOauth"]["refreshToken"] = "synthetic-rotated-same-owner".into();
                    crate::store::write_atomic(&live, &serde_json::to_vec(&rotated).unwrap()).unwrap();
                    let (s, _) = p.poll_once(now + 60).await.unwrap();
                    let active = s.accounts.iter().find(|a| a.active).unwrap();
                    assert_eq!(active.windows[0].used_percent, 12.0, "also after the token rotates");
                    assert_eq!(active.provider.as_ref().unwrap().request, None, "a rotated token shows no request metadata of the previous token");
                }
                p.manual = true;
                p.poll_once(at - 1).await.unwrap();
                now = at;
            }
            assert_eq!(reader.reads.load(Ordering::SeqCst), 7, "no read inside a wait, a manual refresh included");
            assert_eq!(waits, expected);
        }
    }
    struct Counting(Mutex<Vec<String>>);
    impl super::super::accounts::IdentityProbe for Counting {
        fn identity<'a>(&'a self, auth: &'a CredentialDocument) -> BoxFuture<'a, Result<ClaudeIdentity, super::super::accounts::AccountError>> {
            Box::pin(async move {
                self.0.lock().unwrap().push(auth.value["fixtureOrg"].as_str().unwrap_or_default().into());
                super::super::accounts::tests::Probe { calls: AtomicUsize::new(0), fail_at: usize::MAX }.identity(auth).await
            })
        }
    }
    impl Counting {
        fn count(&self, org: &str) -> usize {
            self.0.lock().unwrap().iter().filter(|s| s.as_str() == org).count()
        }
    }
    struct Limited(Counting, &'static [&'static str], i64);
    impl super::super::accounts::IdentityProbe for Limited {
        fn profile<'a>(&'a self, auth: &'a CredentialDocument, now: i64) -> BoxFuture<'a, ReadResult<ClaudeIdentity>> {
            Box::pin(async move {
                self.0.0.lock().unwrap().push(auth.value["fixtureOrg"].as_str().unwrap_or_default().into());
                if !self.1.contains(&auth.value["fixtureOrg"].as_str().unwrap_or_default()) {
                    let value = self.identity(auth).await.ok();
                    return ReadResult { value, health: Health::Fresh, request: RequestMetadata {
                        operation: Operation::Profile, source: Source::OAuthProfile, timestamp: now,
                        outcome: None, status: Some(200), last_success: Some(now), retry_at: None,
                    } };
                }
                ReadResult { value: None, health: Health::Unavailable, request: RequestMetadata {
                    operation: Operation::Profile, source: Source::OAuthProfile, timestamp: now,
                    outcome: Some(Failure::RateLimited), status: Some(429), last_success: None,
                    retry_at: (self.2 > 0).then_some(now + self.2),
                } }
            })
        }
        fn identity<'a>(&'a self, auth: &'a CredentialDocument) -> BoxFuture<'a, Result<ClaudeIdentity, super::super::accounts::AccountError>> {
            Box::pin(async move {
                super::super::accounts::tests::Probe { calls: AtomicUsize::new(0), fail_at: usize::MAX }.identity(auth).await
            })
        }
    }
    #[tokio::test]
    async fn each_live_login_keeps_its_own_profile_429_wait() {
        let t = tempfile::tempdir().unwrap();
        let (mut accounts, target) = setup(t.path(), usize::MAX);
        accounts.set_disabled(target.key, true).await.unwrap();
        let probe = Arc::new(Limited(Counting(Mutex::new(vec![])), &["org-a", "org-c"], 0));
        Arc::get_mut(&mut accounts).unwrap().probe = probe.clone();
        let (credentials, config) = (accounts.live.credentials.clone(), accounts.live.global_config.clone());
        let mut p = ClaudePoller::new(accounts, Arc::new(Reader { seen: Mutex::new(vec![]), change: None }), Arc::new(Refresh(AtomicUsize::new(0))));
        let sign_in = |org: &str| {
            let login = super::super::accounts::tests::profile(&t.path().join(format!("login-{org}")), org);
            crate::store::copy_atomic(&login.credentials, &credentials).unwrap();
            crate::store::copy_atomic(&login.global_config, &config).unwrap();
        };
        p.poll_once(100).await.unwrap();
        sign_in("org-c");
        p.poll_once(160).await.unwrap();
        assert_eq!((probe.0.count("org-a"), probe.0.count("org-c")), (1, 1));
        sign_in("org-a");
        p.poll_once(220).await.unwrap();
        p.poll_once(400).await.unwrap();
        assert_eq!(probe.0.count("org-a"), 1, "B's 429 does not replace A's wait until 460");
        p.poll_once(460).await.unwrap();
        assert_eq!(probe.0.count("org-a"), 2);
    }
    #[tokio::test]
    async fn a_429_on_one_live_login_does_not_hold_back_the_probe_of_another() {
        let t = tempfile::tempdir().unwrap();
        let (mut accounts, target) = setup(t.path(), usize::MAX);
        fresh(&target.dir.join(".credentials.json"));
        let probe = Arc::new(Limited(Counting(Mutex::new(vec![])), &["org-a"], 0));
        Arc::get_mut(&mut accounts).unwrap().probe = probe.clone();
        let (credentials, config) = (accounts.live.credentials.clone(), accounts.live.global_config.clone());
        let reader = Arc::new(Reader { seen: Mutex::new(vec![]), change: None });
        let mut p = ClaudePoller::new(accounts, reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
        let reads = |org: &str| reader.seen.lock().unwrap().iter().filter(|s| s.as_str() == org).count();
        p.poll_once(100).await.unwrap();
        p.poll_once(160).await.unwrap();
        assert_eq!(probe.0.count("org-a"), 1, "the 429 holds back A's next probe");
        assert_eq!(reads("org-b"), 0, "stored accounts wait while the live owner is unknown");
        let other = super::super::accounts::tests::profile(&t.path().join("other"), "org-c");
        crate::store::copy_atomic(&other.credentials, &credentials).unwrap();
        crate::store::copy_atomic(&other.global_config, &config).unwrap();
        let (s, _) = p.poll_once(220).await.unwrap();
        assert_eq!(probe.0.count("org-c"), 1, "a distinct login gets its own first probe");
        let active = s.accounts.iter().find(|a| a.active).unwrap();
        assert_eq!(active.provider.as_ref().unwrap().identity.as_ref().unwrap().organization_uuid, "org-c");
        assert_eq!(reads("org-b"), 1, "stored-account polling resumes");
    }
    #[tokio::test]
    async fn a_saved_account_profile_429_keeps_its_retry_after_deadline() {
        let t = tempfile::tempdir().unwrap();
        let (mut accounts, target) = setup(t.path(), usize::MAX);
        fresh(&target.dir.join(".credentials.json"));
        let probe = Arc::new(Limited(Counting(Mutex::new(vec![])), &["org-b"], 900));
        Arc::get_mut(&mut accounts).unwrap().probe = probe.clone();
        let mut p = ClaudePoller::new(accounts, Arc::new(Reader { seen: Mutex::new(vec![]), change: None }), Arc::new(Refresh(AtomicUsize::new(0))));
        p.poll_once(100).await.unwrap();
        assert_eq!(probe.0.count("org-b"), 1);
        for now in [500, 800, 1000] {
            p.poll_once(now).await.unwrap();
        }
        assert_eq!(probe.0.count("org-b"), 1, "Retry-After 900 plus margin holds the probe until 1060");
        p.poll_once(1060).await.unwrap();
        assert_eq!(probe.0.count("org-b"), 2);
    }
    #[tokio::test]
    async fn a_saved_profile_429_whose_poll_is_discarded_keeps_its_wait_for_the_account() {
        let t = tempfile::tempdir().unwrap();
        let (mut accounts, target) = setup(t.path(), usize::MAX);
        let slot = target.dir.join(".credentials.json");
        fresh(&slot);
        let probe = Arc::new(Limited(Counting(Mutex::new(vec![])), &["org-b"], 900));
        Arc::get_mut(&mut accounts).unwrap().probe = probe.clone();
        let coordinator = accounts.coordinator.clone();
        struct Bumping(Arc<Reader>, Arc<super::super::refresh::RefreshCoordinator>);
        impl UsageReader for Bumping {
            fn usage<'a>(&'a self, auth: &'a CredentialDocument, now: i64, last: Option<i64>) -> BoxFuture<'a, ReadResult<Usage>> {
                self.1.revision.fetch_add(1, Ordering::SeqCst);
                self.0.usage(auth, now, last)
            }
        }
        let reader = Arc::new(Bumping(Arc::new(Reader { seen: Mutex::new(vec![]), change: None }), coordinator));
        let mut p = ClaudePoller::new(accounts, reader, Arc::new(Refresh(AtomicUsize::new(0))));
        assert!(p.poll_once(100).await.is_none(), "the revision change discards this poll");
        assert_eq!(probe.0.count("org-b"), 1);
        let mut rotated = read_object(&slot).unwrap();
        rotated["claudeAiOauth"]["refreshToken"] = "synthetic-rotated-same-owner".into();
        crate::store::write_atomic(&slot, &serde_json::to_vec(&rotated).unwrap()).unwrap();
        for now in [500, 1000] {
            let _ = p.poll_once(now).await;
        }
        assert_eq!(probe.0.count("org-b"), 1, "a rotated document still waits for Retry-After until 1060");
        let _ = p.poll_once(1060).await;
        assert_eq!(probe.0.count("org-b"), 2);
    }
    #[tokio::test]
    async fn the_live_profile_is_probed_once_per_credential_document() {
        let t = tempfile::tempdir().unwrap();
        let (mut accounts, target) = setup(t.path(), usize::MAX);
        accounts.set_disabled(target.key, true).await.unwrap();
        let probe = Arc::new(Counting(Mutex::new(vec![])));
        Arc::get_mut(&mut accounts).unwrap().probe = probe.clone();
        let (credentials, config) = (accounts.live.credentials.clone(), accounts.live.global_config.clone());
        let mut p = ClaudePoller::new(accounts, Arc::new(Reader { seen: Mutex::new(vec![]), change: None }), Arc::new(Refresh(AtomicUsize::new(0))));
        let owner = |s: &Snapshot| s.accounts.iter().find(|a| a.active).unwrap().provider.as_ref().unwrap().identity.as_ref().map(|i| i.organization_uuid.clone());
        for tick in 0..10 {
            let (s, _) = p.poll_once(100 + tick * 60).await.unwrap();
            assert_eq!(owner(&s).as_deref(), Some("org-a"));
        }
        assert_eq!(probe.count("org-a"), 1);
        let mut rotated = read_object(&credentials).unwrap();
        rotated["claudeAiOauth"]["refreshToken"] = "synthetic-rotated-same-owner".into();
        crate::store::write_atomic(&credentials, &serde_json::to_vec(&rotated).unwrap()).unwrap();
        for now in [700, 760] {
            let (s, _) = p.poll_once(now).await.unwrap();
            assert_eq!(owner(&s).as_deref(), Some("org-a"));
        }
        assert_eq!(probe.count("org-a"), 2, "a rotated token is proven once");
        let other = super::super::accounts::tests::profile(&t.path().join("other"), "org-c");
        crate::store::copy_atomic(&other.credentials, &credentials).unwrap();
        crate::store::copy_atomic(&other.global_config, &config).unwrap();
        for now in [820, 880] {
            let (s, _) = p.poll_once(now).await.unwrap();
            assert_eq!(owner(&s).as_deref(), Some("org-c"));
        }
        assert_eq!(probe.count("org-c"), 1, "a switched account is proven once");
        assert_eq!(probe.count("org-a"), 2);
    }
    #[tokio::test]
    async fn ten_one_minute_ticks_stay_inside_the_usage_budget() {
        let t = tempfile::tempdir().unwrap();
        let (mut accounts, target) = setup(t.path(), usize::MAX);
        fresh(&target.dir.join(".credentials.json"));
        let probe = Arc::new(Counting(Mutex::new(vec![])));
        Arc::get_mut(&mut accounts).unwrap().probe = probe.clone();
        let reader = Arc::new(Reader { seen: Mutex::new(vec![]), change: None });
        let mut p = ClaudePoller::new(accounts, reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
        let reads = |org: &str| reader.seen.lock().unwrap().iter().filter(|s| s.as_str() == org).count();
        for tick in 0..10 {
            let (s, _) = p.poll_once(100 + tick * 60).await.unwrap();
            let inactive = s.accounts.iter().find(|a| a.key == target.key).unwrap();
            assert!(inactive.provider.as_ref().unwrap().verified, "a cached proven reading keeps the account a target");
        }
        assert!(reads("org-a") <= 4, "active reads: {}", reads("org-a"));
        assert_eq!(reads("org-b"), 1);
        assert_eq!(probe.count("org-b"), 1);
        let before = reads("org-a");
        p.manual = true;
        p.poll_once(670).await.unwrap();
        assert_eq!(reads("org-a"), before, "a manual refresh waits a minute after the last read");
        p.manual = true;
        p.poll_once(700).await.unwrap();
        assert_eq!(reads("org-a"), before + 1);
    }
    #[tokio::test]
    async fn a_newly_active_account_is_read_on_the_next_tick_unless_it_waits_after_a_429() {
        struct ByOrg {
            seen: Mutex<Vec<(String, i64)>>,
            limited: Option<&'static str>,
        }
        impl UsageReader for ByOrg {
            fn usage<'a>(&'a self, auth: &'a CredentialDocument, now: i64, last: Option<i64>) -> BoxFuture<'a, ReadResult<Usage>> {
                Box::pin(async move {
                    let org = auth.value["fixtureOrg"].as_str().unwrap_or_default().to_string();
                    let ok = self.limited != Some(org.as_str());
                    self.seen.lock().unwrap().push((org, now));
                    ReadResult {
                        value: ok.then(|| Usage {
                            windows: vec![super::super::usage::UsageWindow { kind: "5h".into(), used_percent: Some(12.0), resets_at: None, active: Some(true) }],
                            usage_allowed: Some(true),
                        }),
                        health: if ok { Health::Fresh } else { Health::Unavailable },
                        request: RequestMetadata {
                            operation: Operation::Usage, source: Source::OAuthUsage, timestamp: now,
                            outcome: (!ok).then_some(Failure::RateLimited), status: Some(if ok { 200 } else { 429 }),
                            last_success: if ok { Some(now) } else { last }, retry_at: (!ok).then_some(now),
                        },
                    }
                })
            }
        }
        for limited in [None, Some("org-b")] {
            let t = tempfile::tempdir().unwrap();
            let (accounts, target) = setup(t.path(), usize::MAX);
            let slot = target.dir.join(".credentials.json");
            fresh(&slot);
            let (credentials, config) = (accounts.live.credentials.clone(), accounts.live.global_config.clone());
            let reader = Arc::new(ByOrg { seen: Mutex::new(vec![]), limited });
            let mut p = ClaudePoller::new(accounts, reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
            let reads = || reader.seen.lock().unwrap().iter().filter(|(org, _)| org == "org-b").map(|(_, at)| *at).collect::<Vec<_>>();
            p.poll_once(100).await.unwrap();
            assert_eq!(reads(), [100]);
            crate::store::copy_atomic(&slot, &credentials).unwrap();
            let landed = super::super::accounts::tests::profile(&t.path().join("landed"), "org-b");
            crate::store::copy_atomic(&landed.global_config, &config).unwrap();
            let (s, _) = p.poll_once(130).await.unwrap();
            assert_eq!(s.accounts.iter().find(|a| a.active).unwrap().key, target.key);
            p.poll_once(190).await.unwrap();
            if limited.is_none() {
                assert_eq!(reads(), [100, 130], "read on the tick right after the switch, then on schedule");
            } else {
                assert_eq!(reads(), [100], "no read during the 429 wait");
                p.poll_once(460).await.unwrap();
                assert_eq!(reads(), [100, 460], "read once the wait is over");
            }
        }
    }
    #[tokio::test]
    async fn saving_or_rotating_the_live_account_keeps_its_read_schedule_and_429_wait() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), usize::MAX);
        accounts.set_disabled(target.key, true).await.unwrap();
        let reader = Throttled::new(&[0, 2], 0);
        let mut p = ClaudePoller::new(accounts.clone(), reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
        let reads = || reader.reads.load(Ordering::SeqCst);
        p.poll_once(100).await.unwrap();
        p.poll_once(280).await.unwrap();
        assert_eq!(reads(), 2, "the second read gets a 429 and waits until 640");
        let saved = accounts.save_live(None).await.unwrap();
        for now in [300, 400, 600] {
            let (s, _) = p.poll_once(now).await.unwrap();
            assert_eq!(s.accounts.iter().find(|a| a.active).unwrap().key, saved.key);
            assert_eq!(reads(), 2, "saving the live account does not end the 429 wait at {now}");
        }
        p.poll_once(640).await.unwrap();
        assert_eq!(reads(), 3);
    }
    #[tokio::test]
    async fn the_last_usage_stays_decision_grade_across_a_rotation_or_a_save_until_its_interval() {
        use crate::automation::{observation::fresh as decision_fresh, settings::Policy};
        let policy = Policy::default();
        for save in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let (accounts, target) = setup(t.path(), usize::MAX);
            accounts.set_disabled(target.key, true).await.unwrap();
            let reader = Throttled::new(&[0], 0);
            let mut p = ClaudePoller::new(accounts.clone(), reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
            p.poll_once(100).await.unwrap();
            if save {
                accounts.save_live(None).await.unwrap();
            } else {
                let live = accounts.live.credentials.clone();
                let mut rotated = read_object(&live).unwrap();
                rotated["claudeAiOauth"]["refreshToken"] = "synthetic-rotated-same-owner".into();
                crate::store::write_atomic(&live, &serde_json::to_vec(&rotated).unwrap()).unwrap();
            }
            let (s, _) = p.poll_once(130).await.unwrap();
            let active = s.accounts.iter().find(|a| a.active).unwrap().clone();
            assert_eq!(reader.reads.load(Ordering::SeqCst), 1);
            assert_eq!((active.updated_at, active.windows.len()), (100, 1), "save: {save}");
            assert!(decision_fresh(&active, 130, 130, &policy), "save: {save}");
            assert_eq!(active.provider.as_ref().unwrap().quota_state, QuotaState::Usable);
            assert!(!decision_fresh(&active, 281, 281, &policy), "stale once older than 180 s without a read");
        }
    }
    #[tokio::test]
    async fn saving_the_live_account_during_a_usage_429_wait_keeps_the_sample_out_of_decisions() {
        use crate::automation::{observation::fresh as decision_fresh, settings::Policy};
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), usize::MAX);
        accounts.set_disabled(target.key, true).await.unwrap();
        let reader = Throttled::new(&[0], 0);
        let mut p = ClaudePoller::new(accounts.clone(), reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
        p.poll_once(100).await.unwrap();
        p.manual = true;
        p.poll_once(160).await.unwrap();
        assert_eq!(reader.reads.load(Ordering::SeqCst), 2);
        let saved = accounts.save_live(None).await.unwrap();
        let (s, _) = p.poll_once(170).await.unwrap();
        let active = s.accounts.iter().find(|a| a.active).unwrap().clone();
        assert_eq!(reader.reads.load(Ordering::SeqCst), 2);
        assert_eq!(active.key, saved.key);
        assert_eq!((active.updated_at, active.windows.len()), (100, 1), "the sample stays visible");
        assert!(!decision_fresh(&active, 170, 170, &Policy::default()), "not decision-grade until a successful read");
    }
    #[tokio::test]
    async fn an_active_429_during_an_unrelated_account_update_keeps_the_cache_out_of_decisions() {
        use crate::automation::{observation::fresh as decision_fresh, settings::Policy};
        struct Bumping(Arc<Throttled>, Arc<super::super::refresh::RefreshCoordinator>);
        impl UsageReader for Bumping {
            fn usage<'a>(&'a self, auth: &'a CredentialDocument, now: i64, last: Option<i64>) -> BoxFuture<'a, ReadResult<Usage>> {
                Box::pin(async move {
                    let result = self.0.usage(auth, now, last).await;
                    if result.request.outcome.is_some() {
                        self.1.revision.fetch_add(1, Ordering::SeqCst);
                    }
                    result
                })
            }
        }
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), usize::MAX);
        accounts.set_disabled(target.key, true).await.unwrap();
        let throttled = Throttled::new(&[0], 0);
        let reader = Arc::new(Bumping(throttled.clone(), accounts.coordinator.clone()));
        let mut p = ClaudePoller::new(accounts, reader, Arc::new(Refresh(AtomicUsize::new(0))));
        p.poll_once(100).await.unwrap();
        p.manual = true;
        assert!(p.poll_once(160).await.is_none(), "the revision change discards this poll");
        let (s, _) = p.poll_once(170).await.unwrap();
        let active = s.accounts.iter().find(|a| a.active).unwrap().clone();
        assert_eq!(throttled.reads.load(Ordering::SeqCst), 2);
        assert_eq!((active.updated_at, active.windows.len()), (100, 1), "the values stay visible");
        assert!(!decision_fresh(&active, 170, 170, &Policy::default()), "not decision-grade until a successful read");
    }
    #[tokio::test]
    async fn removing_a_just_saved_slot_during_its_failing_read_keeps_the_live_cache_out_of_decisions() {
        use crate::automation::{observation::fresh as decision_fresh, settings::Policy};
        struct Removing(Arc<Throttled>, Arc<ClaudeAccounts>, Mutex<Option<String>>);
        impl UsageReader for Removing {
            fn usage<'a>(&'a self, auth: &'a CredentialDocument, now: i64, last: Option<i64>) -> BoxFuture<'a, ReadResult<Usage>> {
                Box::pin(async move {
                    let result = self.0.usage(auth, now, last).await;
                    let key = self.2.lock().unwrap().take();
                    if let Some(key) = key.filter(|_| result.request.outcome.is_some()) {
                        self.1.remove(key).await.unwrap();
                    }
                    result
                })
            }
        }
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), usize::MAX);
        accounts.set_disabled(target.key, true).await.unwrap();
        let throttled = Throttled::new(&[0], 0);
        let reader = Arc::new(Removing(throttled.clone(), accounts.clone(), Mutex::new(None)));
        let mut p = ClaudePoller::new(accounts.clone(), reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
        p.poll_once(100).await.unwrap();
        let saved = accounts.save_live(None).await.unwrap();
        *reader.2.lock().unwrap() = Some(saved.key);
        p.manual = true;
        assert!(p.poll_once(160).await.is_none(), "the removal discards this poll");
        let (s, _) = p.poll_once(170).await.unwrap();
        let active = s.accounts.iter().find(|a| a.active).unwrap().clone();
        assert_eq!((throttled.reads.load(Ordering::SeqCst), active.key.as_str()), (2, "claude:live"));
        assert_eq!((active.updated_at, active.windows.len()), (100, 1), "the values stay visible");
        assert!(!decision_fresh(&active, 170, 170, &Policy::default()), "the old live cache waits for a successful read");
    }
    #[tokio::test]
    async fn a_discarded_failure_of_another_login_keeps_the_restored_owner_fresh() {
        use crate::automation::{observation::fresh as decision_fresh, settings::Policy};
        struct Restoring(Arc<Throttled>, ClaudePaths, ClaudePaths);
        impl UsageReader for Restoring {
            fn usage<'a>(&'a self, auth: &'a CredentialDocument, now: i64, last: Option<i64>) -> BoxFuture<'a, ReadResult<Usage>> {
                Box::pin(async move {
                    let result = self.0.usage(auth, now, last).await;
                    if result.request.outcome.is_some() {
                        crate::store::copy_atomic(&self.2.credentials, &self.1.credentials).unwrap();
                        crate::store::copy_atomic(&self.2.global_config, &self.1.global_config).unwrap();
                    }
                    result
                })
            }
        }
        use crate::claude::paths::ClaudePaths;
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), usize::MAX);
        accounts.set_disabled(target.key, true).await.unwrap();
        let mut backup = accounts.live.clone();
        backup.credentials = t.path().join("backup-credentials.json");
        backup.global_config = t.path().join("backup-config.json");
        crate::store::copy_atomic(&accounts.live.credentials, &backup.credentials).unwrap();
        crate::store::copy_atomic(&accounts.live.global_config, &backup.global_config).unwrap();
        let throttled = Throttled::new(&[0], 0);
        let reader = Arc::new(Restoring(throttled.clone(), accounts.live.clone(), backup));
        let live = accounts.live.clone();
        let mut p = ClaudePoller::new(accounts, reader, Arc::new(Refresh(AtomicUsize::new(0))));
        p.poll_once(100).await.unwrap();
        let other = super::super::accounts::tests::profile(&t.path().join("login-c"), "org-c");
        crate::store::copy_atomic(&other.credentials, &live.credentials).unwrap();
        crate::store::copy_atomic(&other.global_config, &live.global_config).unwrap();
        assert!(p.poll_once(160).await.is_none(), "restoring A discards B's poll");
        assert_eq!(throttled.reads.load(Ordering::SeqCst), 2, "B's read was sent and failed");
        let (s, _) = p.poll_once(170).await.unwrap();
        let active = s.accounts.iter().find(|a| a.active).unwrap().clone();
        assert_eq!(active.provider.as_ref().unwrap().identity.as_ref().unwrap().organization_uuid, "org-a");
        assert_eq!(active.updated_at, 100);
        assert!(decision_fresh(&active, 170, 170, &Policy::default()), "B's failure does not touch A's quota");
    }
    #[tokio::test]
    async fn a_login_replaced_during_the_saved_account_refresh_is_not_read_under_the_previous_owner() {
        use crate::claude::paths::ClaudePaths;
        struct Swap(AtomicUsize, ClaudePaths, ClaudePaths);
        impl RefreshTransport for Swap {
            fn post<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<RefreshReply, ()>> {
                Box::pin(async move {
                    if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                        crate::store::copy_atomic(&self.2.credentials, &self.1.credentials).unwrap();
                        crate::store::copy_atomic(&self.2.global_config, &self.1.global_config).unwrap();
                    }
                    Err(())
                })
            }
        }
        let t = tempfile::tempdir().unwrap();
        let (accounts, _) = setup(t.path(), usize::MAX);
        let replacement = super::super::accounts::tests::profile(&t.path().join("replacement"), "org-c");
        let swap = Arc::new(Swap(AtomicUsize::new(0), accounts.live.clone(), replacement));
        let reader = Arc::new(Reader { seen: Mutex::new(vec![]), change: None });
        let mut p = ClaudePoller::new(accounts, reader.clone(), swap.clone());
        let reads = |org: &str| reader.seen.lock().unwrap().iter().filter(|s| s.as_str() == org).count();
        let _ = p.poll_once(100).await;
        assert_eq!(swap.0.load(Ordering::SeqCst), 1, "the saved-account refresh ran and replaced the login");
        assert_eq!((reads("org-a"), reads("org-c")), (0, 0), "B's credentials are not read under A's pace key");
        p.poll_once(160).await.unwrap();
        assert_eq!(reads("org-c"), 1, "B is read once it is verified");
    }
    #[tokio::test]
    async fn a_live_login_replaced_while_the_active_read_is_queued_is_not_sent() {
        use crate::claude::paths::ClaudePaths;
        struct Queued(Reader, ClaudePaths, ClaudePaths);
        impl UsageReader for Queued {
            fn usage<'a>(&'a self, auth: &'a CredentialDocument, now: i64, last: Option<i64>) -> BoxFuture<'a, ReadResult<Usage>> {
                self.0.usage(auth, now, last)
            }
            fn usage_if<'a>(&'a self, auth: &'a CredentialDocument, now: i64, last: Option<i64>, current: &'a (dyn Fn() -> bool + Sync)) -> BoxFuture<'a, Option<ReadResult<Usage>>> {
                Box::pin(async move {
                    crate::store::copy_atomic(&self.2.credentials, &self.1.credentials).unwrap();
                    crate::store::copy_atomic(&self.2.global_config, &self.1.global_config).unwrap();
                    if current() { Some(self.0.usage(auth, now, last).await) } else { None }
                })
            }
        }
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), usize::MAX);
        accounts.set_disabled(target.key, true).await.unwrap();
        let replacement = super::super::accounts::tests::profile(&t.path().join("replacement"), "org-c");
        let reader = Arc::new(Queued(Reader { seen: Mutex::new(vec![]), change: None }, accounts.live.clone(), replacement));
        let mut p = ClaudePoller::new(accounts, reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
        assert!(p.poll_once(100).await.is_none());
        assert!(reader.0.seen.lock().unwrap().is_empty(), "the outgoing login is not queried after it was replaced");
    }
    #[tokio::test]
    async fn a_429_whose_result_is_dropped_by_a_mid_flight_rotation_still_sets_the_wait() {
        struct Rotating(Arc<Throttled>, std::path::PathBuf);
        impl UsageReader for Rotating {
            fn usage<'a>(&'a self, auth: &'a CredentialDocument, now: i64, last: Option<i64>) -> BoxFuture<'a, ReadResult<Usage>> {
                Box::pin(async move {
                    let result = self.0.usage(auth, now, last).await;
                    if result.request.outcome.is_some() {
                        let mut rotated = read_object(&self.1).unwrap();
                        rotated["claudeAiOauth"]["refreshToken"] = format!("synthetic-rotated-{now}").into();
                        crate::store::write_atomic(&self.1, &serde_json::to_vec(&rotated).unwrap()).unwrap();
                    }
                    result
                })
            }
        }
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), usize::MAX);
        accounts.set_disabled(target.key, true).await.unwrap();
        let throttled = Throttled::new(&[0, 2], 0);
        let reader = Arc::new(Rotating(throttled.clone(), accounts.live.credentials.clone()));
        let mut p = ClaudePoller::new(accounts, reader, Arc::new(Refresh(AtomicUsize::new(0))));
        let reads = || throttled.reads.load(Ordering::SeqCst);
        p.poll_once(100).await.unwrap();
        let _ = p.poll_once(280).await;
        assert_eq!(reads(), 2, "the 429 at 280 is dropped because the live document rotated mid-flight");
        for now in [340, 460, 600] {
            let _ = p.poll_once(now).await;
            assert_eq!(reads(), 2, "no request before the 429 deadline at 640, tick {now}");
        }
        p.poll_once(640).await.unwrap();
        assert_eq!(reads(), 3);
    }
    #[tokio::test]
    async fn a_same_owner_rotation_keeps_the_read_interval_and_manual_cooldown() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), usize::MAX);
        accounts.set_disabled(target.key, true).await.unwrap();
        let reader = Throttled::new(&[0, 1], 0);
        let mut p = ClaudePoller::new(accounts.clone(), reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
        let reads = || reader.reads.load(Ordering::SeqCst);
        p.poll_once(100).await.unwrap();
        let live = accounts.live.credentials.clone();
        let mut rotated = read_object(&live).unwrap();
        rotated["claudeAiOauth"]["refreshToken"] = "synthetic-rotated-same-owner".into();
        crate::store::write_atomic(&live, &serde_json::to_vec(&rotated).unwrap()).unwrap();
        p.manual = true;
        p.poll_once(130).await.unwrap();
        assert_eq!(reads(), 1, "a rotation inside the manual cooldown sends no request");
        p.poll_once(250).await.unwrap();
        assert_eq!(reads(), 1, "a rotation inside the read interval sends no request");
        p.poll_once(280).await.unwrap();
        assert_eq!(reads(), 2);
    }
    #[tokio::test]
    async fn a_cached_reading_stays_decision_grade_until_its_interval_and_a_429_delay_makes_it_stale() {
        use crate::automation::{observation::fresh as decision_fresh, settings::Policy};
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), 0);
        accounts.set_disabled(target.key, true).await.unwrap();
        let reader = Throttled::new(&[0, 2], 0);
        let mut p = ClaudePoller::new(accounts, reader.clone(), Arc::new(Refresh(AtomicUsize::new(0))));
        let policy = Policy::default();
        let mut check = async |now: i64| {
            let (s, _) = p.poll_once(now).await.unwrap();
            let active = s.accounts.iter().find(|a| a.active).unwrap().clone();
            (decision_fresh(&active, now, now, &policy), active.provider.unwrap().quota_state)
        };
        assert_eq!(check(100).await, (true, QuotaState::Usable));
        assert_eq!(check(250).await, (true, QuotaState::Usable), "150 s old");
        assert_eq!(check(280).await.0, false, "429");
        assert_eq!(check(340).await.0, false, "waiting after a 429");
        assert_eq!(check(640).await, (true, QuotaState::Usable), "read again after the wait");
        assert_eq!(check(790).await.0, true);
        assert_eq!(check(890).await, (false, QuotaState::Unknown), "the post-429 wait outlives the reading");
        assert_eq!(reader.reads.load(Ordering::SeqCst), 3);
    }
    #[tokio::test]
    async fn failed_read_retains_stale_usage_last_success_and_applies_backoff() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), 0);
        accounts.set_disabled(target.key, true).await.unwrap();
        let reader = Arc::new(Failing(AtomicUsize::new(0)));
        let mut p = ClaudePoller::new(
            accounts,
            reader.clone(),
            Arc::new(Refresh(AtomicUsize::new(0))),
        );
        let last = std::sync::RwLock::new(Snapshot::default());
        let (first, _) = p.poll_once(100).await.unwrap();
        crate::poller::merge_snapshot(&last, Service::Claude, first);
        let (s, _) = p.poll_once(280).await.unwrap();
        let active = s.accounts.iter().find(|a| a.active).unwrap();
        assert_eq!(active.updated_at, 100);
        assert_eq!(active.headroom, 0.0);
        assert_eq!(active.windows[0].used_percent, 12.0);
        assert_eq!(active.provider.as_ref().unwrap().health, Health::Stale);
        let accepted = crate::poller::merge_snapshot(&last, Service::Claude, s.clone());
        assert_eq!(accepted.observations[0].consecutive_failures, 1);
        assert_eq!(crate::poller::merge_snapshot(&last, Service::Claude, s).observations[0].consecutive_failures, 1);
        let (skipped, _) = p.poll_once(290).await.unwrap();
        assert_eq!(crate::poller::merge_snapshot(&last, Service::Claude, skipped).observations[0].consecutive_failures, 1);
        assert_eq!(reader.0.load(Ordering::SeqCst), 2);
    }
    #[tokio::test]
    async fn codex_publication_is_independent_of_a_claude_timeout() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), 0);
        fresh(&target.dir.join(".credentials.json"));
        let mut p = ClaudePoller::new(
            accounts,
            Arc::new(ClaudeClient::with_transport(Slow)),
            Arc::new(Refresh(AtomicUsize::new(0))),
        );
        let pending = tokio::spawn(async move { p.poll_once(100).await });
        let last = std::sync::RwLock::new(Snapshot::default());
        let snap = crate::poller::merge_snapshot(
            &last,
            Service::Codex,
            Snapshot {
                accounts: vec![],
                taken_at: 101,
                observations: vec![],
            },
        );
        assert_eq!(snap.taken_at, 101);
        assert!(!pending.is_finished());
        pending.abort();
    }
}
