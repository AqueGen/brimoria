use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    claude::{accounts::ClaudeAccounts, paths::reject_links},
    domain::Service,
    store::{Store, write_atomic},
};

mod source;
#[cfg(all(test, windows))]
#[path = "legacy_tests.rs"]
mod tests;
use source::{Candidate, discover};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Source {
    ClaudeBackup,
    CodexBackup,
    Cxswap,
}

const SOURCES: [Source; 3] = [Source::ClaudeBackup, Source::CodexBackup, Source::Cxswap];

impl Source {
    fn service(self) -> Service {
        match self {
            Self::ClaudeBackup => Service::Claude,
            _ => Service::Codex,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Issue {
    Busy,
    Changed,
    Unavailable,
}

#[derive(Clone, Copy, Debug)]
enum Rejected {
    Unsupported,
    Unsafe,
    Custody,
    Changed,
    Verification,
    Storage,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Counts {
    eligible: usize,
    imported: usize,
    skipped: usize,
    unsupported: usize,
    retryable: usize,
    conflicts: usize,
    custody: usize,
    unsafe_entries: usize,
    changed: usize,
    verification: usize,
}

impl Counts {
    fn reject(&mut self, reason: Rejected) {
        match reason {
            Rejected::Unsupported => self.unsupported += 1,
            reason => {
                self.retryable += 1;
                match reason {
                    Rejected::Custody => self.custody += 1,
                    Rejected::Unsafe => self.unsafe_entries += 1,
                    Rejected::Changed => self.changed += 1,
                    Rejected::Verification => self.verification += 1,
                    _ => {}
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Completion {
    #[default]
    Pending,
    Missing,
    Done,
}

#[derive(Clone, Serialize, Deserialize)]
struct Ledger {
    version: u8,
    prompted: bool,
    sources: [Completion; 3],
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            version: 1,
            prompted: false,
            sources: [Completion::Pending; 3],
        }
    }
}

struct Batch {
    id: Uuid,
    sources: [Counts; 3],
    accounts: [Vec<Candidate>; 3],
    scanned: [bool; 3],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct View {
    id: Uuid,
    sources: [(Source, Counts); 3],
}

impl Batch {
    fn view(&self) -> View {
        View {
            id: self.id,
            sources: std::array::from_fn(|i| (SOURCES[i], self.sources[i].clone())),
        }
    }
}

pub(crate) struct Migration {
    home: PathBuf,
    path: PathBuf,
    ledger: Mutex<Ledger>,
    pending: Mutex<Option<Batch>>,
    suppressed: bool,
    unavailable: bool,
    operations: tokio::sync::Mutex<()>,
}

fn read_ledger(path: &Path) -> Result<Ledger, Issue> {
    reject_links(path).map_err(|_| Issue::Unavailable)?;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
        Ok(meta) if meta.is_file() && meta.len() <= 4096 => {
            let bytes = fs::read(path).map_err(|_| Issue::Unavailable)?;
            let ledger: Ledger = serde_json::from_slice(&bytes).map_err(|_| Issue::Unavailable)?;
            if ledger.version != 1 {
                return Err(Issue::Unavailable);
            }
            Ok(ledger)
        }
        _ => Err(Issue::Unavailable),
    }
}

impl Migration {
    pub fn start(home: PathBuf, data: &Path, store: &Store) -> Self {
        let path = data.join("legacy-import.json");
        let suppression = data.join("legacy-import-suppressed");
        let suppressed = !matches!(fs::symlink_metadata(suppression),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound);
        let loaded = read_ledger(&path);
        let unavailable =
            loaded.is_err() || !home.is_absolute() || source::clean_staging(store).is_err();
        let state = Self {
            home,
            path,
            ledger: Mutex::new(loaded.unwrap_or_default()),
            pending: Mutex::new(None),
            suppressed,
            unavailable,
            operations: tokio::sync::Mutex::new(()),
        };
        if !suppressed && !unavailable && !state.ledger.lock().unwrap().prompted {
            let _ = state.scan(false);
        }
        state
    }

    fn save(&self, ledger: &Ledger) -> Result<(), Issue> {
        let bytes = serde_json::to_vec(ledger).map_err(|_| Issue::Unavailable)?;
        write_atomic(&self.path, &bytes).map_err(|_| Issue::Unavailable)
    }

    fn scan(&self, manual: bool) -> Result<Option<View>, Issue> {
        let mut ledger = self.ledger.lock().unwrap();
        let mut next = ledger.clone();
        let mut batch = Batch {
            id: Uuid::new_v4(),
            sources: std::array::from_fn(|_| Counts::default()),
            accounts: std::array::from_fn(|_| Vec::new()),
            scanned: [false; 3],
        };
        for (i, source) in SOURCES.into_iter().enumerate() {
            if next.sources[i] == Completion::Done {
                continue;
            }
            batch.scanned[i] = true;
            let (candidates, counts, present) = discover(&self.home, source);
            next.sources[i] = if present {
                Completion::Pending
            } else {
                Completion::Missing
            };
            batch.sources[i] = counts;
            batch.accounts[i] = candidates;
        }
        next.prompted = true;
        let show = manual
            || batch
                .sources
                .iter()
                .any(|counts| counts.eligible + counts.retryable + counts.unsupported > 0);
        if let Err(issue) = self.save(&next) {
            if !manual && !show {
                return Ok(None);
            }
            return Err(issue);
        }
        *ledger = next;
        let result = show.then(|| batch.view());
        *self.pending.lock().unwrap() = show.then_some(batch);
        Ok(result)
    }

    pub fn preview(&self, manual: bool) -> Result<Option<View>, Issue> {
        let _operation = self.operations.try_lock().map_err(|_| Issue::Busy)?;
        if self.suppressed {
            return if manual {
                Err(Issue::Unavailable)
            } else {
                Ok(None)
            };
        }
        if self.unavailable {
            return Err(Issue::Unavailable);
        }
        if manual {
            return self.scan(true);
        }
        Ok(self.pending.lock().unwrap().as_ref().map(Batch::view))
    }

    pub fn skip(&self, id: Uuid) -> Result<(), Issue> {
        let _operation = self.operations.try_lock().map_err(|_| Issue::Busy)?;
        let mut pending = self.pending.lock().unwrap();
        if pending.as_ref().is_none_or(|batch| batch.id != id) {
            return Err(Issue::Changed);
        }
        *pending = None;
        Ok(())
    }

    pub async fn import(
        &self,
        id: Uuid,
        store: &Store,
        codex_home: &Path,
        claude: Option<&ClaudeAccounts>,
        mut committed: impl FnMut(Service) -> bool + Send,
        cancelled: impl Fn() -> bool + Send + Sync,
    ) -> Result<View, Issue> {
        let _operation = self.operations.try_lock().map_err(|_| Issue::Busy)?;
        if self.suppressed || self.unavailable {
            return Err(Issue::Unavailable);
        }
        let mut batch = {
            let mut pending = self.pending.lock().unwrap();
            if pending.as_ref().is_none_or(|batch| batch.id != id) {
                return Err(Issue::Changed);
            }
            pending.take().unwrap()
        };
        let mut next = self.ledger.lock().unwrap().clone();
        for (i, source) in SOURCES.into_iter().enumerate() {
            if !batch.scanned[i] || next.sources[i] == Completion::Missing {
                continue;
            }
            let counts = &mut batch.sources[i];
            let mut order_available = true;
            for candidate in &batch.accounts[i] {
                if cancelled() || !order_available {
                    counts.reject(Rejected::Storage);
                    continue;
                }
                match candidate.admit(store, codex_home, claude, &cancelled).await {
                    Ok((added, conflict)) => {
                        counts.conflicts += usize::from(conflict);
                        if added {
                            counts.imported += 1;
                        } else {
                            counts.skipped += 1;
                        }
                        order_available = committed(source.service());
                        if !order_available {
                            counts.reject(Rejected::Storage);
                        }
                    }
                    Err(reason) => counts.reject(reason),
                }
            }
            if counts.retryable == 0 {
                next.sources[i] = Completion::Done;
            }
            if self.save(&next).is_err() {
                counts.reject(Rejected::Storage);
                next.sources[i] = Completion::Pending;
            }
            *self.ledger.lock().unwrap() = next.clone();
        }
        Ok(batch.view())
    }
}
