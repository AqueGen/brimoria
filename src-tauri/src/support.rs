use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::PathBuf,
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use tauri::State;
use uuid::Uuid;

use crate::{
    automation::settings::{Diagnostic, Settings},
    claude::{
        http::{Health, RequestMetadata},
        paths::reject_links,
    },
    commands::AppState,
    domain::Service,
    general_settings::{GeneralSettings, Status},
    journal,
    poller::Snapshot,
    store::{Store, write_atomic},
};

const LIMIT: usize = 100;
const MAX_BYTES: u64 = 96 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    correlation_id: Option<Uuid>,
    service: Service,
    account: usize,
    active: bool,
    health: Health,
    verified: bool,
    request: Option<RequestMetadata>,
}

#[derive(Default)]
struct Recent {
    requests: Vec<Request>,
    unavailable: bool,
}

pub(crate) struct Trace {
    path: PathBuf,
    recent: Mutex<Recent>,
}

impl Trace {
    pub fn load(path: PathBuf) -> Self {
        let requests = (|| {
            reject_links(&path)?;
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
                Err(error) => return Err(error),
            };
            let mut bytes = Vec::new();
            file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let requests: Vec<Request> = serde_json::from_slice(&bytes)?;
            Ok::<_, std::io::Error>(
                requests
                    .into_iter()
                    .rev()
                    .take(LIMIT)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect(),
            )
        })();
        let unavailable = requests.is_err();
        Self {
            path,
            recent: Mutex::new(Recent {
                requests: requests.unwrap_or_default(),
                unavailable,
            }),
        }
    }

    pub fn observe(&self, service: Service, snapshot: &Snapshot) {
        let Some(observation) = snapshot
            .observations
            .iter()
            .find(|item| item.service == service)
        else {
            return;
        };
        let mut recent = self
            .recent
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let before = recent.requests.len();
        for mut entry in requests(snapshot, service).filter(|entry| {
            entry
                .request
                .as_ref()
                .is_some_and(|request| request.timestamp == observation.observed_at)
        }) {
            if recent.requests.iter().any(|old| {
                old.service == entry.service
                    && old.account == entry.account
                    && old.request == entry.request
            }) {
                continue;
            }
            entry.correlation_id = Some(Uuid::new_v4());
            recent.requests.push(entry);
        }
        if recent.requests.len() == before {
            return;
        }
        let overflow = recent.requests.len().saturating_sub(LIMIT);
        recent.requests.drain(..overflow);
        recent.unavailable = reject_links(&self.path)
            .and_then(|()| write_atomic(&self.path, &serde_json::to_vec(&recent.requests)?))
            .is_err();
    }
}

fn requests(snapshot: &Snapshot, service: Service) -> impl Iterator<Item = Request> + '_ {
    snapshot
        .accounts
        .iter()
        .filter(move |row| row.service == service)
        .enumerate()
        .filter_map(move |(index, row)| {
            let provider = row.provider.as_ref()?;
            Some(Request {
                correlation_id: None,
                service,
                account: index + 1,
                active: row.active,
                health: provider.health,
                verified: provider.verified,
                request: provider.request.clone(),
            })
        })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Provider {
    service: Service,
    settings: Vec<Diagnostic>,
    requests: Vec<Request>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    app: &'static str,
    version: &'static str,
    platform: &'static str,
    general_settings: Vec<(Option<String>, Status)>,
    providers: [Provider; 2],
    recovery_entries: Option<usize>,
    history: Option<journal::Health>,
    recording: bool,
    trace_unavailable: bool,
    recent_requests: Vec<Request>,
}

#[tauri::command]
pub(crate) fn get_support_summary(
    state: State<'_, AppState>,
    general: State<'_, GeneralSettings>,
    settings: State<'_, std::sync::Arc<Settings>>,
    trace: State<'_, Trace>,
) -> Result<Summary, &'static str> {
    let _permit = state.operation().map_err(|_| "busy")?;
    let snapshot = state.snapshot();
    let general = general.view();
    let recent = trace
        .recent
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    Ok(Summary {
        app: "Brimoria",
        version: env!("CARGO_PKG_VERSION"),
        platform: std::env::consts::OS,
        general_settings: general.diagnostics,
        providers: [Service::Codex, Service::Claude].map(|service| Provider {
            service,
            settings: settings.view(service, &state.store).diagnostics,
            requests: requests(&snapshot, service)
                .take(LIMIT)
                .map(|mut entry| {
                    if entry.request.is_some() {
                        entry.correlation_id = Some(
                            recent
                                .requests
                                .iter()
                                .rev()
                                .find(|old| {
                                    old.service == service
                                        && old.account == entry.account
                                        && old.request == entry.request
                                })
                                .and_then(|old| old.correlation_id)
                                .unwrap_or_else(Uuid::new_v4),
                        );
                    }
                    entry
                })
                .collect(),
        }),
        recovery_entries: recovery_count(&state.store).ok(),
        history: state.journal.as_ref().map(|journal| journal.health()),
        recording: general.effective.record_request_diagnostics,
        trace_unavailable: recent.unavailable,
        recent_requests: recent.requests.clone(),
    })
}

fn recovery_count(store: &Store) -> std::io::Result<usize> {
    let mut count = 0usize;
    for group in ["refresh", "unclaimed", "switch", "codex"] {
        let path = store.root.join("recovery").join(group);
        reject_links(&path)?;
        match std::fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries {
                    entry?;
                    count += 1;
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        automation::observation::{Attempt, Ownership, ServiceObservation},
        claude::http::{Failure, Operation, Source},
        poller::{AccountView, ProviderMetadata},
    };

    #[test]
    fn trace_uses_typed_fields_only_and_preserves_the_bound_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("request-trace.json");
        let trace = Trace::load(path.clone());
        let mut snapshot = Snapshot {
            accounts: vec![AccountView {
                service: Service::Claude,
                key: "fixture-credential-sentinel".into(),
                email: "fixture-identity-sentinel".into(),
                plan: "fixture-header-sentinel".into(),
                active: true,
                saved: true,
                disabled: false,
                windows: vec![],
                credits: vec![],
                blocked: false,
                headroom: 0.,
                free_at: None,
                error: Some("fixture-path-and-error-sentinel".into()),
                updated_at: 1,
                provider: Some(ProviderMetadata {
                    id: Some("fixture-id-sentinel".into()),
                    alias: Some("fixture-alias-sentinel".into()),
                    identity: None,
                    usage: None,
                    health: Health::Stale,
                    refresh: None,
                    quota_state: Default::default(),
                    verified: true,
                    available_credit_count: None,
                    quota_observed: false,
                    credits_associated: false,
                    fresh_for: 0,
                    request: Some(RequestMetadata {
                        operation: Operation::Usage,
                        source: Source::OAuthUsage,
                        timestamp: 1,
                        outcome: Some(Failure::RateLimited),
                        status: Some(429),
                        last_success: None,
                        retry_at: Some(300),
                    }),
                }),
            }],
            taken_at: 1,
            observations: vec![ServiceObservation {
                service: Service::Claude,
                generation: 1,
                settings_revision: 0,
                observed_at: 1,
                ownership: Ownership::Verified,
                consecutive_failures: 1,
                owner: None,
                attempt: Attempt::Failed,
            }],
        };
        assert!(!path.exists());
        for second in 1..=105 {
            snapshot.observations[0].observed_at = second;
            snapshot.accounts[0]
                .provider
                .as_mut()
                .unwrap()
                .request
                .as_mut()
                .unwrap()
                .timestamp = second;
            trace.observe(Service::Claude, &snapshot);
            trace.observe(Service::Claude, &snapshot);
        }
        trace.observe(Service::Codex, &snapshot);
        let disk = std::fs::read_to_string(&path).unwrap();
        assert!(!disk.contains("sentinel"));
        let opened = Trace::load(path);
        let recent = opened.recent.lock().unwrap();
        assert!(!recent.unavailable);
        assert_eq!(recent.requests.len(), LIMIT);
        assert_eq!(
            recent
                .requests
                .first()
                .unwrap()
                .request
                .as_ref()
                .unwrap()
                .timestamp,
            6
        );
        assert!(
            recent
                .requests
                .iter()
                .all(|entry| entry.correlation_id.is_some())
        );
    }
}
