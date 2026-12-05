use std::{path::PathBuf, sync::Mutex};

use serde::{Deserialize, Serialize};

use super::decision::{Decision, EngineState, Target};
use crate::{domain::Service, store::write_atomic};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ActionError {
    Busy,
    Superseded,
    UnsafeSession,
    RecoveryRequired,
    VerificationFailed,
    Unavailable,
    InvalidModels,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AutoSwitch {
    pub id: uuid::Uuid,
    pub target: Target,
    pub at: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StrategyResult {
    pub decision: Decision,
    pub changed: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct Activations {
    codex: Option<i64>,
    claude: Option<i64>,
}

#[derive(Default)]
struct Evaluation {
    generation: u64,
    failures: u32,
    retry_at: i64,
}

pub(crate) struct Lifecycle {
    path: PathBuf,
    activations: Mutex<Activations>,
    evaluations: [Mutex<Evaluation>; 2],
}

impl Lifecycle {
    pub fn load(path: PathBuf) -> Self {
        let activations = crate::claude::paths::reject_links(&path)
            .and_then(|()| std::fs::read(&path))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            activations: Mutex::new(activations),
            evaluations: Default::default(),
        }
    }

    pub fn state(&self, service: Service) -> EngineState {
        let times = self.activations.lock().unwrap_or_else(|e| e.into_inner());
        EngineState {
            last_verified_activation: match service {
                Service::Codex => times.codex,
                Service::Claude => times.claude,
            },
        }
    }

    pub fn activated(&self, service: Service, at: i64) {
        let mut times = self.activations.lock().unwrap_or_else(|e| e.into_inner());
        match service {
            Service::Codex => times.codex = Some(at),
            Service::Claude => times.claude = Some(at),
        }
        if serde_json::to_vec(&*times)
            .ok()
            .is_none_or(|bytes| write_atomic(&self.path, &bytes).is_err())
        {
            eprintln!("brimoria: could not persist the last activation time");
        }
    }

    pub fn evaluate(&self, service: Service, generation: u64, now: i64) -> bool {
        let mut evaluation = self.evaluations[index(service)]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if generation <= evaluation.generation {
            return false;
        }
        evaluation.generation = generation;
        now >= evaluation.retry_at
    }

    pub fn finished(&self, service: Service, now: i64, failed: bool) {
        let mut evaluation = self.evaluations[index(service)]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if failed {
            evaluation.failures = evaluation.failures.saturating_add(1);
            evaluation.retry_at = now.saturating_add(match evaluation.failures {
                1 => 5,
                2 => 30,
                _ => 120,
            });
        } else {
            evaluation.failures = 0;
            evaluation.retry_at = 0;
        }
    }
}

pub(crate) fn index(service: Service) -> usize {
    usize::from(service == Service::Claude)
}

pub(crate) async fn wait(wake: &tokio::sync::Notify, now: i64, cadence: u64, retry: Option<i64>) {
    let seconds = retry.map_or(cadence, |at| {
        cadence.min(at.saturating_sub(now).max(1) as u64)
    });
    tokio::select! {
        _ = tokio::time::sleep(std::time::Duration::from_secs(seconds)) => (),
        _ = wake.notified() => (),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn slow_round_refreshes_coalesce_and_action_retries_require_new_observations() {
        let wake = tokio::sync::Notify::new();
        let pending_poll = async {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        tokio::join!(pending_poll, async {
            wake.notify_one();
            wake.notify_one();
            wake.notify_one();
        });
        wait(&wake, 100, 60, Some(105)).await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                wait(&wake, 100, 60, Some(105))
            )
            .await
            .is_err()
        );

        let temp = tempfile::tempdir().unwrap();
        let lifecycle = Lifecycle::load(temp.path().join("activations.json"));
        assert!(lifecycle.evaluate(Service::Codex, 1, 100));
        lifecycle.finished(Service::Codex, 100, true);
        assert!(!lifecycle.evaluate(Service::Codex, 2, 101));
        assert!(!lifecycle.evaluate(Service::Codex, 2, 105));
        assert!(lifecycle.evaluate(Service::Claude, 1, 101));
        assert!(lifecycle.evaluate(Service::Codex, 3, 105));
    }
}
