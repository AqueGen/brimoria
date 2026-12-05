use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use rusqlite::{Connection, Error, ErrorCode, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    automation::{
        lifecycle::index,
        observation::{Attempt, Owner, Ownership, QuotaState},
    },
    domain::Service,
    poller::{AccountView, Snapshot, unix_now},
};

pub(crate) const RETENTION: i64 = 30 * 86_400;
const PAGE_BYTES: u32 = 4096;
const MAX_PAGES: u32 = 32_768;
const QUEUE_LIMIT: usize = 2048;
const BATCH_LIMIT: usize = 128;
const QUERY_LIMIT: usize = 256;
const RETRY_INTERVAL: Duration = Duration::from_secs(2);
const PRUNE_INTERVAL: Duration = Duration::from_secs(900);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Health {
    Ready,
    Starting,
    Unavailable,
    Corrupt,
    Full,
    Gaps,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Band {
    FiveHour,
    Weekly,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Scope {
    Opus,
    Sonnet,
    Fable,
    Haiku,
    Reported([u8; 16]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Window {
    band: Band,
    scope: Option<Scope>,
}

impl Window {
    pub(crate) fn from_kind(kind: &str) -> Self {
        let (period, label) = kind.split_once(':').unwrap_or((kind, ""));
        let band = match period {
            "5h" => Band::FiveHour,
            "weekly" => Band::Weekly,
            _ => Band::Other,
        };
        let label = if band == Band::Other { kind } else { label };
        let scope = match label.to_ascii_lowercase().as_str() {
            "" => None,
            "opus" => Some(Scope::Opus),
            "sonnet" => Some(Scope::Sonnet),
            "fable" => Some(Scope::Fable),
            "haiku" => Some(Scope::Haiku),
            _ => {
                let digest = ring::digest::digest(&ring::digest::SHA256, label.as_bytes());
                Some(Scope::Reported(digest.as_ref()[..16].try_into().unwrap()))
            }
        };
        Self { band, scope }
    }

    pub(crate) fn to_kind(self) -> String {
        let scope = self.scope.map(|scope| match scope {
            Scope::Opus => "opus".to_owned(),
            Scope::Sonnet => "sonnet".to_owned(),
            Scope::Fable => "fable".to_owned(),
            Scope::Haiku => "haiku".to_owned(),
            Scope::Reported(digest) => format!("#{:02x}{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2], digest[3]),
        });
        match (self.band, scope) {
            (Band::FiveHour, None) => "5h".to_owned(),
            (Band::Weekly, None) => "weekly".to_owned(),
            (Band::FiveHour, Some(scope)) => format!("5h:{scope}"),
            (Band::Weekly, Some(scope)) => format!("weekly:{scope}"),
            (Band::Other, scope) => scope.unwrap_or_default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Reason {
    Named,
    Strategy,
    Automatic,
    PrimaryReturn,
    Recovery,
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CreditSource {
    CodexConfirmed,
    CodexReconciled,
    ClaudeManual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Gap {
    Failed,
    Skipped,
    Missing,
    Unproven,
    Interrupted,
    BacklogLost,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SwitchTrigger {
    pub window: String,
    pub used: f64,
    pub threshold: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Kind {
    Quota {
        window: Window,
        used: Option<f64>,
        reset: Option<i64>,
        state: QuotaState,
    },
    Gap {
        reason: Gap,
        through: Option<i64>,
    },
    Switch {
        reason: Reason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trigger: Option<SwitchTrigger>,
    },
    Credit {
        source: CreditSource,
    },
    BackupRecovered,
    Diagnostic {
        refused: bool,
    },
    Pending,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Record {
    pub id: Uuid,
    pub at: i64,
    pub service: Option<Service>,
    pub account: Option<Uuid>,
    pub target: Option<Uuid>,
    #[serde(flatten)]
    pub kind: Kind,
}

impl Record {
    pub fn new(at: i64, service: Option<Service>, account: Option<Uuid>, kind: Kind) -> Self {
        Self {
            id: Uuid::new_v4(),
            at,
            service,
            account,
            target: None,
            kind,
        }
    }

    fn state(&self) -> i64 {
        match self.kind {
            Kind::Pending => 0,
            Kind::Gap {
                reason: Gap::Unproven,
                ..
            } => 1,
            _ => 2,
        }
    }

    fn end_at(&self) -> i64 {
        match self.kind {
            Kind::Gap {
                through: Some(through),
                ..
            } => through.max(self.at),
            _ => self.at,
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) struct Cursor {
    at: i64,
    id: Uuid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Query {
    from: i64,
    until: i64,
    service: Option<Service>,
    account: Option<Uuid>,
    cursor: Option<Cursor>,
    limit: usize,
}

#[derive(Serialize)]
pub(crate) struct Page {
    pub(crate) records: Vec<Record>,
    next: Option<Cursor>,
}

struct Queue {
    records: VecDeque<Record>,
    lost: Option<(i64, i64)>,
    health: Health,
    stop: bool,
}

impl Queue {
    fn lost(&mut self, from: i64, to: i64) {
        self.lost = Some(self.lost.map_or((from, to), |(earliest, latest)| {
            (from.min(earliest), to.max(latest))
        }));
    }
}

struct Dispatch {
    queue: Mutex<Queue>,
    ready: Condvar,
}

#[derive(Default)]
struct ObservationState {
    generation: u64,
    active: Option<(Option<Owner>, Option<Uuid>)>,
}

pub(crate) struct Journal {
    path: PathBuf,
    writer: Mutex<Option<thread::JoinHandle<()>>>,
    dispatch: Arc<Dispatch>,
    observation: Mutex<[ObservationState; 2]>,
}

impl Journal {
    pub fn open(path: PathBuf) -> Self {
        let queue = Queue {
            records: VecDeque::new(),
            lost: None,
            health: Health::Starting,
            stop: false,
        };
        let dispatch = Arc::new(Dispatch {
            queue: Mutex::new(queue),
            ready: Condvar::new(),
        });
        let input = dispatch.clone();
        let output = path.clone();
        let writer = thread::Builder::new()
            .name("brimoria-journal".into())
            .spawn(move || run(&output, &input))
            .ok();
        if writer.is_none() {
            dispatch.queue.lock().unwrap().health = Health::Unavailable;
        }
        Self {
            path,
            writer: Mutex::new(writer),
            dispatch,
            observation: Mutex::default(),
        }
    }

    pub fn health(&self) -> Health {
        self.dispatch.queue.lock().unwrap().health
    }

    pub fn record(&self, record: Record) {
        let mut queue = self.dispatch.queue.lock().unwrap();
        if queue.stop {
            return;
        }
        if queue.records.len() == QUEUE_LIMIT {
            queue.lost(record.at, record.at);
            if queue.health == Health::Ready {
                queue.health = Health::Gaps;
            }
        } else {
            queue.records.push_back(record);
        }
        self.dispatch.ready.notify_one();
    }

    pub fn close(&self) {
        let mut writer = self.writer.lock().unwrap();
        if let Some(join) = writer.take() {
            self.dispatch.queue.lock().unwrap().stop = true;
            self.dispatch.ready.notify_one();
            let _ = join.join();
        }
    }

    pub fn query(&self, query: Query) -> Result<Page, Health> {
        self.read(|db| read_page(db, &query, unix_now()))
    }

    fn read<T>(&self, query: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, Health> {
        reject_links(&self.path)?;
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(classify)?;
        db.busy_timeout(Duration::from_millis(125))
            .map_err(classify)?;
        query(&db).map_err(classify)
    }

    pub fn credit(
        &self,
        id: Uuid,
        service: Service,
        account: Option<Uuid>,
        source: CreditSource,
        at: i64,
    ) {
        self.record(Record {
            id,
            ..Record::new(at, Some(service), account, Kind::Credit { source })
        });
    }

    pub fn observe(&self, service: Service, snapshot: &Snapshot) {
        let Some(observed) = snapshot
            .observations
            .iter()
            .find(|entry| entry.service == service)
        else {
            return;
        };
        let mut state = self.observation.lock().unwrap();
        let state = &mut state[index(service)];
        if observed.generation <= state.generation {
            return;
        }
        state.generation = observed.generation;
        let rows = snapshot
            .accounts
            .iter()
            .filter(|row| row.service == service);
        if rows.clone().next().is_none() {
            self.record(Record::new(
                observed.observed_at,
                Some(service),
                None,
                Kind::Gap {
                    reason: Gap::Missing,
                    through: None,
                },
            ));
        }
        if observed.ownership == Ownership::Verified
            && let Some(owner) = observed.owner.as_ref()
        {
            let account = rows.clone().find(|row| row.active).and_then(saved_id);
            if let Some((previous, from)) = &state.active
                && (account.is_some() || from.is_some())
                && previous
                    .as_ref()
                    .map_or(*from != account, |previous| previous != owner)
            {
                let mut record = Record::new(
                    observed.observed_at,
                    Some(service),
                    *from,
                    Kind::Switch {
                        reason: Reason::External,
                        trigger: None,
                    },
                );
                record.target = account;
                self.record(record);
            }
            state.active = Some((Some(owner.clone()), account));
        } else if state
            .active
            .as_ref()
            .is_some_and(|(owner, _)| owner.is_some())
        {
            state.active = None;
        }
        for row in rows {
            let account = saved_id(row);
            let provider = row.provider.as_ref();
            let usage = provider
                .filter(|provider| {
                    provider.verified
                        && provider.quota_observed
                        && provider.health == crate::claude::http::Health::Fresh
                        && row.updated_at == observed.observed_at
                })
                .and_then(|provider| {
                    provider
                        .usage
                        .as_ref()
                        .map(|usage| (provider.quota_state, usage))
                });
            let Some((quota, usage)) = usage else {
                let reason = if observed.attempt == Attempt::Failed
                    || provider
                        .is_some_and(|p| p.request.as_ref().is_some_and(|r| r.outcome.is_some_and(|o| o != crate::claude::http::Failure::RateLimited)))
                {
                    Gap::Failed
                } else {
                    Gap::Skipped
                };
                self.record(Record::new(
                    observed.observed_at,
                    Some(service),
                    account,
                    Kind::Gap {
                        reason,
                        through: None,
                    },
                ));
                continue;
            };
            let mut windows = HashSet::new();
            for window in &usage.windows {
                let kind = Window::from_kind(&window.kind);
                if !windows.insert(kind) {
                    continue;
                }
                let used = window.used_percent.filter(|value| {
                    value.is_finite()
                        && *value >= 0.0
                        && window.resets_at.is_none_or(|reset| reset > row.updated_at)
                });
                self.record(Record::new(
                    row.updated_at,
                    Some(service),
                    account,
                    Kind::Quota {
                        window: kind,
                        used,
                        reset: window.resets_at,
                        state: if used.is_some() {
                            quota
                        } else {
                            QuotaState::Unknown
                        },
                    },
                ));
            }
            for window in [Window::from_kind("5h"), Window::from_kind("weekly")] {
                if !windows.contains(&window) {
                    self.record(Record::new(
                        row.updated_at,
                        Some(service),
                        account,
                        Kind::Quota {
                            window,
                            used: None,
                            reset: None,
                            state: QuotaState::Unknown,
                        },
                    ));
                }
            }
        }
    }

    pub fn switch(self: &Arc<Self>, service: Service, reason: Reason) -> Arc<SwitchHistory> {
        self.switch_triggered(service, reason, None)
    }

    pub fn switch_triggered(
        self: &Arc<Self>,
        service: Service,
        reason: Reason,
        trigger: Option<SwitchTrigger>,
    ) -> Arc<SwitchHistory> {
        Arc::new(SwitchHistory {
            journal: self.clone(),
            service,
            reason,
            trigger,
            id: Uuid::new_v4(),
            prepared: Mutex::new(None),
            finished: AtomicBool::new(false),
        })
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        self.close();
    }
}

pub(crate) fn saved_id(row: &AccountView) -> Option<Uuid> {
    let provider = row
        .provider
        .as_ref()
        .filter(|provider| row.saved && provider.verified)?;
    Uuid::parse_str(provider.id.as_deref()?).ok()
}

pub(crate) struct SwitchHistory {
    journal: Arc<Journal>,
    service: Service,
    reason: Reason,
    trigger: Option<SwitchTrigger>,
    id: Uuid,
    prepared: Mutex<Option<(Option<Uuid>, Option<Uuid>)>>,
    finished: AtomicBool,
}

impl SwitchHistory {
    pub fn prepare(&self, source: Option<Uuid>, target: Option<Uuid>) {
        *self.prepared.lock().unwrap() = Some((source, target));
        self.publish(source, target, Kind::Pending);
    }

    pub fn committed(&self) {
        if let Some((source, target)) = self.prepared.lock().unwrap().take() {
            self.finished.store(true, Ordering::Release);
            self.journal.observation.lock().unwrap()[index(self.service)].active =
                Some((None, target));
            self.publish(
                source,
                target,
                Kind::Switch {
                    reason: self.reason,
                    trigger: self.trigger.clone(),
                },
            );
        }
    }

    pub fn unsuccessful(&self, refused: bool, uncertain: bool) {
        if self.finished.swap(true, Ordering::AcqRel) {
            return;
        }
        let prepared = self.prepared.lock().unwrap().take();
        let (source, target) = prepared.unwrap_or_default();
        let kind = if uncertain && prepared.is_some() {
            Kind::Gap {
                reason: Gap::Unproven,
                through: None,
            }
        } else {
            Kind::Diagnostic { refused }
        };
        self.publish(source, target, kind);
    }

    fn publish(&self, source: Option<Uuid>, target: Option<Uuid>, kind: Kind) {
        self.journal.record(Record {
            id: self.id,
            target,
            ..Record::new(unix_now(), Some(self.service), source, kind)
        });
    }
}

impl Drop for SwitchHistory {
    fn drop(&mut self) {
        self.unsuccessful(true, true);
    }
}

fn classify(error: Error) -> Health {
    match error.sqlite_error_code() {
        Some(ErrorCode::DiskFull) => Health::Full,
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Health::Corrupt,
        _ => Health::Unavailable,
    }
}

fn reject_links(path: &Path) -> Result<(), Health> {
    let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
        return Err(Health::Unavailable);
    };
    for file in [
        path.to_owned(),
        path.with_file_name(format!("{filename}-journal")),
        path.with_file_name(format!("{filename}-wal")),
        path.with_file_name(format!("{filename}-shm")),
    ] {
        crate::claude::paths::reject_links(&file).map_err(|_| Health::Unavailable)?;
    }
    Ok(())
}

fn open_writer(path: &Path, now: i64) -> Result<Connection, Health> {
    reject_links(path)?;
    let mut db = Connection::open(path).map_err(classify)?;
    db.busy_timeout(Duration::from_millis(125))
        .map_err(classify)?;
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(classify)?;
    if version > 1 {
        return Err(Health::Unavailable);
    }
    db.pragma_update(None, "page_size", PAGE_BYTES)
        .map_err(classify)?;
    let page_size: u32 = db
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .map_err(classify)?;
    let max_pages = (MAX_PAGES * PAGE_BYTES) / page_size;
    let cap: u32 = db
        .query_row(&format!("PRAGMA max_page_count = {max_pages}"), [], |row| {
            row.get(0)
        })
        .map_err(classify)?;
    if cap > max_pages {
        return Err(Health::Full);
    }
    db.pragma_update(None, "journal_mode", "DELETE")
        .map_err(classify)?;
    db.pragma_update(None, "synchronous", "FULL")
        .map_err(classify)?;
    let tx = db.transaction().map_err(classify)?;
    if version == 0 {
        tx.execute_batch(
            "CREATE TABLE records (id TEXT PRIMARY KEY, at INTEGER NOT NULL, end_at INTEGER NOT NULL, provider TEXT, account TEXT, target TEXT, state INTEGER NOT NULL, body TEXT NOT NULL);
             CREATE INDEX journal_time ON records(at,id);
             CREATE INDEX journal_retention ON records(end_at);
             CREATE INDEX journal_gap_end ON records(end_at) WHERE end_at>at;
             CREATE TABLE writer (key INTEGER PRIMARY KEY CHECK (key=1), dirty INTEGER NOT NULL, last_at INTEGER NOT NULL);
             PRAGMA user_version = 1;"
        ).map_err(classify)?;
    }
    let previous = tx
        .query_row("SELECT dirty,last_at FROM writer WHERE key=1", [], |row| {
            Ok((row.get::<_, bool>(0)?, row.get::<_, i64>(1)?))
        })
        .optional()
        .map_err(classify)?;
    if let Some((true, last)) = previous {
        let kind = Kind::Gap {
            reason: Gap::Unproven,
            through: None,
        };
        let body = serde_json::to_string(&kind).map_err(|_| Health::Corrupt)?;
        tx.execute("UPDATE records SET state=1,body=?1 WHERE state=0", [body])
            .map_err(classify)?;
        insert(
            &tx,
            &Record::new(
                last.clamp(now.saturating_sub(RETENTION), now),
                None,
                None,
                Kind::Gap {
                    reason: Gap::Interrupted,
                    through: Some(now),
                },
            ),
        )
        .map_err(classify)?;
    }
    tx.execute(
        "DELETE FROM records WHERE end_at < ?1",
        [now.saturating_sub(RETENTION)],
    )
    .map_err(classify)?;
    tx.execute(
        "INSERT OR REPLACE INTO writer(key,dirty,last_at) VALUES (1,1,?1)",
        [now],
    )
    .map_err(classify)?;
    tx.commit().map_err(classify)?;
    Ok(db)
}

fn provider(service: Service) -> &'static str {
    match service {
        Service::Claude => "claude",
        Service::Codex => "codex",
    }
}

fn insert(db: &Connection, record: &Record) -> rusqlite::Result<()> {
    let body = serde_json::to_string(&record.kind)
        .map_err(|error| Error::ToSqlConversionFailure(Box::new(error)))?;
    db.execute(
        "INSERT INTO records(id,at,end_at,provider,account,target,state,body) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(id) DO UPDATE SET at=excluded.at,end_at=excluded.end_at,provider=excluded.provider,account=excluded.account,target=excluded.target,state=excluded.state,body=excluded.body
         WHERE records.state < excluded.state",
        params![record.id.to_string(), record.at, record.end_at(), record.service.map(provider), record.account.map(|id| id.to_string()),
            record.target.map(|id| id.to_string()), record.state(), body],
    )?;
    Ok(())
}

fn apply_batch(db: &mut Connection, records: &[Record], now: i64) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    let after = now.saturating_sub(RETENTION);
    tx.execute("DELETE FROM records WHERE end_at < ?1", [after])?;
    for record in records.iter().filter(|record| record.end_at() >= after) {
        insert(&tx, record)?;
    }
    tx.execute(
        "UPDATE writer SET last_at=max(last_at,?1) WHERE key=1",
        [now],
    )?;
    tx.commit()
}

fn run(path: &Path, dispatch: &Dispatch) {
    let mut connection = None;
    loop {
        let mut queue = dispatch.queue.lock().unwrap();
        if connection.is_some() && !queue.stop && queue.records.is_empty() && queue.lost.is_none() {
            queue = dispatch
                .ready
                .wait_timeout(queue, PRUNE_INTERVAL)
                .unwrap()
                .0;
        }
        let lost = queue.lost.take();
        let mut records: Vec<_> = queue.records.iter().take(BATCH_LIMIT).cloned().collect();
        let count = records.len();
        let stop = queue.stop;
        drop(queue);
        if let Some((from, to)) = lost {
            records.push(Record::new(
                from,
                None,
                None,
                Kind::Gap {
                    reason: Gap::BacklogLost,
                    through: Some(to),
                },
            ));
        }
        let now = unix_now();
        let result = (|| {
            if connection.is_none() {
                connection = Some(open_writer(path, now)?);
            }
            apply_batch(connection.as_mut().unwrap(), &records, now).map_err(classify)
        })();
        let mut queue = dispatch.queue.lock().unwrap();
        match result {
            Ok(()) => {
                queue.records.drain(..count);
                queue.health = if lost.is_some() || queue.health == Health::Gaps {
                    Health::Gaps
                } else {
                    Health::Ready
                };
                if stop && queue.records.is_empty() && queue.lost.is_none() {
                    drop(queue);
                    let db = connection.unwrap();
                    let _ = db.execute("UPDATE writer SET dirty=0 WHERE key=1 AND NOT EXISTS (SELECT 1 FROM records WHERE state=0)", []);
                    return;
                }
            }
            Err(health) => {
                queue.health = health;
                if let Some((from, to)) = lost {
                    queue.lost(from, to);
                }
                if stop {
                    return;
                }
                drop(queue);
                thread::sleep(RETRY_INTERVAL);
            }
        }
    }
}

fn read_page(db: &Connection, query: &Query, now: i64) -> rusqlite::Result<Page> {
    filtered_page(db, query, now, PageFilter::All)
}

enum PageFilter {
    All,
    Window(Window),
    Switches,
    AutomaticSwitches,
}

fn filtered_page(db: &Connection, query: &Query, now: i64, filter: PageFilter) -> rusqlite::Result<Page> {
    if !matches!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?,
        1
    ) {
        return Err(Error::InvalidQuery);
    }
    let limit = query.limit.clamp(1, QUERY_LIMIT);
    let newest_first = !matches!(filter, PageFilter::All);
    let switches = matches!(filter, PageFilter::Switches | PageFilter::AutomaticSwitches);
    let automatic_only = matches!(filter, PageFilter::AutomaticSwitches);
    let window = if let PageFilter::Window(window) = filter { Some(window) } else { None };
    let order = if newest_first {
        "AND (at,id)<(?5,?6) ORDER BY at DESC,id DESC"
    } else {
        "AND (at,id)>(?5,?6) ORDER BY at,id"
    };
    let mut statement = db.prepare(&format!(
        "SELECT id,at,provider,account,target,body FROM records
         WHERE state>0 AND (at>=?1 OR (end_at>at AND end_at>=?1)) AND at<=?2 AND ?1<=?2
           AND (?3 IS NULL OR provider=?3 OR provider IS NULL)
           AND (?4 IS NULL OR account=?4 OR target=?4 OR provider IS NULL)
           AND (NOT ?9 OR json_extract(body,'$.kind')='switch')
           AND (NOT ?10 OR json_extract(body,'$.reason') IN ('automatic','primaryReturn'))
           AND (?8 IS NULL OR (json_extract(body,'$.kind') IN ('gap','switch','credit')
                  OR json_extract(body,'$.window')=?8))
           {order} LIMIT ?7"
    ))?;
    let at = query.cursor.map_or(if newest_first { i64::MAX } else { i64::MIN }, |cursor| cursor.at);
    let id = query
        .cursor
        .map(|cursor| cursor.id.to_string())
        .unwrap_or_default();
    let from = query.from.max(now.saturating_sub(RETENTION));
    let until = query.until.min(now);
    let rows = statement.query_map(
        params![
            from,
            until,
            query.service.map(provider),
            query.account.map(|id| id.to_string()),
            at,
            id,
            (limit + 1) as i64,
            window.map(|window| serde_json::to_string(&window).unwrap()),
            switches,
            automatic_only
        ],
        |row| {
            let id: String = row.get(0)?;
            let service: Option<String> = row.get(2)?;
            let account: Option<String> = row.get(3)?;
            let target: Option<String> = row.get(4)?;
            let body: String = row.get(5)?;
            Ok(Record {
                id: Uuid::parse_str(&id).map_err(|_| Error::InvalidQuery)?,
                at: row.get(1)?,
                service: match service.as_deref() {
                    Some("codex") => Some(Service::Codex),
                    Some("claude") => Some(Service::Claude),
                    None => None,
                    _ => return Err(Error::InvalidQuery),
                },
                account: account
                    .map(|id| Uuid::parse_str(&id))
                    .transpose()
                    .map_err(|_| Error::InvalidQuery)?,
                target: target
                    .map(|id| Uuid::parse_str(&id))
                    .transpose()
                    .map_err(|_| Error::InvalidQuery)?,
                kind: serde_json::from_str(&body).map_err(|_| Error::InvalidQuery)?,
            })
        },
    )?;
    let mut records = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let next = (records.len() > limit).then(|| {
        records.pop();
        let last = records.last().unwrap();
        Cursor {
            at: last.at,
            id: last.id,
        }
    });
    for record in &mut records {
        if let Kind::Gap {
            through: Some(through),
            ..
        } = &mut record.kind
        {
            record.at = record.at.max(from);
            *through = (*through).min(until).max(record.at);
        }
    }
    Ok(Page { records, next })
}

pub(crate) mod analytics;

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;
