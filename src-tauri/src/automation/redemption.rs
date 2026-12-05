use std::{io::Read, path::PathBuf};

use serde::Deserialize;
use uuid::Uuid;

use crate::{journal, store::LoginId};

pub(crate) const URGENT_SECONDS: i64 = 24 * 60 * 60;

pub(crate) fn owner_key(owner: &LoginId) -> String {
    serde_json::json!([owner.email, owner.account_id]).to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
    Unsupported,
    Uncertain,
    Reconciled,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attempt {
    owner: String,
    credit: String,
    key: Uuid,
    outcome: Outcome,
    local_account: Option<Uuid>,
    confirmed_at: Option<i64>,
}

#[derive(Default, Deserialize)]
struct Records {
    attempts: Vec<Attempt>,
}

/// Read-only view of `redemptions.json`, written by earlier versions that could spend a reset.
pub(crate) struct Redemptions {
    attempts: Vec<Attempt>,
}

impl Redemptions {
    pub fn load(path: PathBuf) -> Self {
        let mut bytes = Vec::new();
        let attempts = crate::claude::paths::reject_links(&path)
            .ok()
            .and_then(|()| std::fs::File::open(&path).ok())
            .and_then(|file| file.take(8_388_609).read_to_end(&mut bytes).ok())
            .filter(|size| *size <= 8_388_608)
            .and_then(|_| serde_json::from_slice::<Records>(&bytes).ok())
            .unwrap_or_default()
            .attempts;
        Self { attempts }
    }

    pub(crate) fn publish_history(&self, history: &journal::Journal, now: i64) {
        let source = |outcome| match outcome {
            Outcome::Reset => Some(journal::CreditSource::CodexConfirmed),
            Outcome::Reconciled => Some(journal::CreditSource::CodexReconciled),
            _ => None,
        };
        for attempt in &self.attempts {
            if let (Some(source), Some(at)) = (source(attempt.outcome), attempt.confirmed_at)
                && at >= now - 30 * URGENT_SECONDS
            {
                history.credit(attempt.key, crate::domain::Service::Codex, attempt.local_account, source, at);
            }
        }
    }

    pub fn prior_outcome(&self, owner: &str, credit: &str) -> Option<Outcome> {
        self.attempts
            .iter()
            .find(|attempt| attempt.owner == owner && attempt.credit == credit)
            .map(|attempt| attempt.outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_written_by_earlier_versions_is_still_read() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("redemptions.json");
        std::fs::write(
            &path,
            format!(
                r#"{{"attempts":[{{"owner":"o","credit":"c","key":"{}","expiresAt":9,"outcome":"reset","confirmedAt":5}}],"exhausted":["o"]}}"#,
                Uuid::new_v4()
            ),
        )
        .unwrap();
        let journal = Redemptions::load(path);
        assert_eq!(journal.prior_outcome("o", "c"), Some(Outcome::Reset));
        assert_eq!(journal.prior_outcome("o", "other"), None);
        assert_eq!(Redemptions::load(directory.path().join("missing.json")).prior_outcome("o", "c"), None);
    }
}
