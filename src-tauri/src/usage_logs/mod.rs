mod query;
mod scan;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::domain::Service;
use crate::journal::Health;
use crate::poller::unix_now;

pub(crate) use query::{Attribution, Range, Slot, Timeline, Usage, UsageQuery};
pub(crate) use scan::Roots;

const KEEP_DAYS: i64 = 31;
const REFRESH: Duration = Duration::from_secs(60);
const INDEX_VERSION: u32 = 3;

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub(crate) struct Tokens {
    input: u64,
    cache_write: u64,
    cache_read: u64,
    output: u64,
    reasoning: u64,
}

impl Tokens {
    fn add(&mut self, other: &Tokens) {
        self.input += other.input;
        self.cache_write += other.cache_write;
        self.cache_read += other.cache_read;
        self.output += other.output;
        self.reasoning += other.reasoning;
    }

    fn total(&self) -> u64 {
        self.input + self.cache_write + self.output + self.reasoning
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Bucket {
    minute: i64,
    account: String,
    project: String,
    model: String,
}

mod pairs {
    use super::{Bucket, Tokens};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashMap;

    pub fn serialize<S: Serializer>(
        map: &HashMap<Bucket, Tokens>,
        out: S,
    ) -> Result<S::Ok, S::Error> {
        map.iter().collect::<Vec<_>>().serialize(out)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<HashMap<Bucket, Tokens>, D::Error> {
        Ok(Vec::<(Bucket, Tokens)>::deserialize(input)?
            .into_iter()
            .collect())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct FileState {
    service: Service,
    size: u64,
    mtime: i64,
    offset: u64,
    cwd: String,
    account: String,
    user: String,
    model: String,
    last_total: u64,
    check: u64,
    head: u64,
    ids: HashSet<u64>,
    #[serde(with = "pairs")]
    buckets: HashMap<Bucket, Tokens>,
}

impl FileState {
    fn fresh(service: Service) -> Self {
        Self {
            service,
            size: 0,
            mtime: 0,
            offset: 0,
            cwd: String::new(),
            account: String::new(),
            user: String::new(),
            model: String::new(),
            last_total: 0,
            check: 0,
            head: 0,
            ids: HashSet::new(),
            buckets: HashMap::new(),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Index {
    version: u32,
    files: HashMap<String, FileState>,
}

#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Progress {
    pub done: usize,
    pub total: usize,
    pub bytes: u64,
    pub running: bool,
    pub indexed: bool,
}

pub(crate) struct Shared {
    index: Mutex<Index>,
    progress: Mutex<Progress>,
    roots: Roots,
    path: Option<PathBuf>,
    stopped: AtomicBool,
    bytes: AtomicU64,
    done: AtomicUsize,
    saved_at: AtomicU64,
    dirty: AtomicBool,
}

pub(crate) struct UsageLogs {
    shared: Arc<Shared>,
    nudge: Mutex<Option<mpsc::Sender<()>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl UsageLogs {
    pub fn start(roots: Roots, path: Option<PathBuf>) -> Self {
        let loaded = path.as_deref().and_then(load).unwrap_or_default();
        let shared = Arc::new(Shared {
            progress: Mutex::new(Progress {
                indexed: !loaded.files.is_empty(),
                ..Progress::default()
            }),
            index: Mutex::new(loaded),
            roots,
            path,
            stopped: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            done: AtomicUsize::new(0),
            saved_at: AtomicU64::new(0),
            dirty: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel();
        let worker = shared.clone();
        let handle = thread::Builder::new()
            .name("brimoria-usage-logs".into())
            .spawn(move || {
                lower_priority();
                let mut projects = scan::Projects::default();
                loop {
                    scan::pass(&worker, unix_now(), &mut projects, false);
                    match rx.recv_timeout(REFRESH) {
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        _ => while rx.try_recv().is_ok() {},
                    }
                }
            })
            .ok();
        Self {
            shared,
            nudge: Mutex::new(Some(tx)),
            worker: Mutex::new(handle),
        }
    }

    pub fn manual(index: Index, roots: Roots, path: Option<PathBuf>) -> Self {
        Self {
            shared: Arc::new(Shared {
                index: Mutex::new(index),
                progress: Mutex::new(Progress {
                    indexed: true,
                    ..Progress::default()
                }),
                roots,
                path,
                stopped: AtomicBool::new(false),
                bytes: AtomicU64::new(0),
                done: AtomicUsize::new(0),
                saved_at: AtomicU64::new(0),
                dirty: AtomicBool::new(false),
            }),
            nudge: Mutex::new(None),
            worker: Mutex::new(None),
        }
    }

    pub fn refresh(&self) {
        if let Some(tx) = self.nudge.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

    pub fn scan_once(&self) {
        scan::pass(&self.shared, unix_now(), &mut scan::Projects::default(), true);
    }

    pub fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    pub fn close(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.nudge.lock().unwrap().take();
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
    }
}

impl Shared {
    pub fn progress(&self) -> Progress {
        *self.progress.lock().unwrap()
    }

    pub fn answer(&self, attribution: &Attribution, query: &UsageQuery, service: Service) -> Usage {
        let index = self.index.lock().unwrap();
        let folder = match service {
            Service::Claude => self.roots.claude.as_deref(),
            Service::Codex => self.roots.codex.as_deref(),
        };
        query::answer(
            &index,
            attribution,
            query,
            service,
            unix_now(),
            folder,
            self.progress(),
        )
    }
}

impl Drop for UsageLogs {
    fn drop(&mut self) {
        self.close();
    }
}

fn load(path: &Path) -> Option<Index> {
    crate::claude::paths::reject_links(path).ok()?;
    let index: Index = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (index.version == INDEX_VERSION).then_some(index)
}

fn save(shared: &Shared) {
    let Some(path) = &shared.path else { return };
    if shared.stopped.load(Ordering::SeqCst) {
        return;
    }
    shared.saved_at.store(unix_now().max(0) as u64, Ordering::Relaxed);
    let was_dirty = shared.dirty.swap(false, Ordering::SeqCst);
    let bytes = {
        let mut index = shared.index.lock().unwrap();
        index.version = INDEX_VERSION;
        serde_json::to_vec(&*index)
    };
    if !bytes.is_ok_and(|bytes| crate::store::write_atomic(path, &bytes).is_ok()) && was_dirty {
        shared.dirty.store(true, Ordering::SeqCst);
    }
}

#[cfg(windows)]
fn lower_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    };
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

#[cfg(not(windows))]
fn lower_priority() {}

pub(crate) fn roots(live_codex: PathBuf) -> Roots {
    let claude = std::env::home_dir().and_then(|home| {
        let config = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
        crate::claude::paths::ClaudePaths::resolve(&home, config.as_deref(), None).ok()
    });
    Roots {
        claude: claude.map(|paths| paths.config_home.join("projects")),
        codex: Some(live_codex.join("sessions")),
    }
}

pub(crate) fn attribution(
    journal: &crate::journal::Journal,
    store: &crate::store::Store,
    service: Service,
) -> Result<Attribution, Health> {
    let (first, rows, gaps) = journal.switch_timeline(service)?;
    let switches = rows
        .into_iter()
        .map(|(at, source, target)| (at, source.map(|id| id.to_string()), target.map(|id| id.to_string())))
        .collect();
    let slots = if service == Service::Codex {
        store
            .list(Service::Codex)
            .into_iter()
            .filter_map(|slot| {
                let id = crate::account_metadata::load(&slot.dir).ok()?.id.to_string();
                Some(Slot {
                    id,
                    workspace: crate::store::workspace_id(&slot.dir),
                    user: crate::store::credential_user_id(&slot.dir),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(Attribution {
        timeline: Timeline { first, switches, gaps },
        slots,
    })
}

#[tauri::command]
pub(crate) async fn get_token_usage(
    logs: tauri::State<'_, UsageLogs>,
    state: tauri::State<'_, crate::commands::AppState>,
    service: Service,
    range: Range,
    accounts: Option<Vec<String>>,
    project: Option<String>,
) -> Result<Usage, Health> {
    logs.refresh();
    let journal = state.journal.clone().ok_or(Health::Unavailable)?;
    let logs = logs.shared();
    let store = crate::store::Store::new(state.store.root.clone());
    tokio::task::spawn_blocking(move || {
        Ok(logs.answer(
            &attribution(&journal, &store, service)?,
            &UsageQuery {
                range,
                accounts,
                project,
            },
            service,
        ))
    })
    .await
    .map_err(|_| Health::Unavailable)?
}
