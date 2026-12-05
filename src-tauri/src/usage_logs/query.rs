use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};

use super::{Index, Progress, Tokens};
use crate::domain::Service;

const TOP_PROJECTS: usize = 8;
pub(crate) const UNKNOWN: &str = "unknown";
pub(crate) const UNTRACKED: &str = "untracked";
pub(crate) const OTHER: &str = "other";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Range {
    Day,
    Week,
    Month,
}

pub(crate) struct UsageQuery {
    pub range: Range,
    pub accounts: Option<Vec<String>>,
    pub project: Option<String>,
}

#[derive(Default)]
pub(crate) struct Timeline {
    pub first: Option<i64>,
    pub switches: Vec<(i64, Option<String>, Option<String>)>,
    pub gaps: Vec<(i64, i64)>,
}

pub(crate) struct Slot {
    pub id: String,
    pub workspace: Option<String>,
    pub user: Option<String>,
}

pub(crate) struct Attribution {
    pub timeline: Timeline,
    pub slots: Vec<Slot>,
}

impl Attribution {
    fn in_gap(&self, at: i64) -> bool {
        self.timeline.gaps.iter().any(|(from, to)| *from <= at && at <= *to)
    }

    fn claude(&self, at: i64) -> String {
        let t = &self.timeline;
        if self.in_gap(at) {
            return UNKNOWN.into();
        }
        if t.first.is_none_or(|first| at < first) {
            return UNTRACKED.into();
        }
        let seen = t.switches.partition_point(|s| s.0 <= at);
        match seen.checked_sub(1) {
            Some(last) => t.switches[last].2.clone(),
            None => t.switches.first().and_then(|s| s.1.clone()),
        }
        .unwrap_or_else(|| UNKNOWN.into())
    }

    fn codex(&self, key: &str, at: i64) -> String {
        let (workspace, user) = key.split_once('|').unwrap_or((key, ""));
        if workspace.is_empty() || user.is_empty() {
            return OTHER.into();
        }
        let matching: Vec<&Slot> = self
            .slots
            .iter()
            .filter(|s| s.workspace.as_deref() == Some(workspace) && s.user.as_deref() == Some(user))
            .collect();
        match matching.as_slice() {
            [] => OTHER.into(),
            [one] => one.id.clone(),
            _ if self.in_gap(at) => UNKNOWN.into(),
            many => {
                let seen = self.timeline.switches.partition_point(|s| s.0 <= at);
                self.timeline.switches[..seen]
                    .iter()
                    .rev()
                    .filter_map(|s| s.2.as_ref())
                    .find(|target| many.iter().any(|slot| &slot.id == *target))
                    .cloned()
                    .unwrap_or_else(|| UNKNOWN.into())
            }
        }
    }
}

#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Kinds {
    total: u64,
    input: u64,
    cache_write: u64,
    cache_read: u64,
    output: u64,
    reasoning: u64,
}

impl Kinds {
    fn add(&mut self, t: &Tokens) {
        self.total += t.total();
        self.input += t.input;
        self.cache_write += t.cache_write;
        self.cache_read += t.cache_read;
        self.output += t.output;
        self.reasoning += t.reasoning;
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BucketOut {
    start: i64,
    per_account: BTreeMap<String, Kinds>,
}

#[derive(Serialize)]
pub(crate) struct ProjectOut {
    path: String,
    label: String,
    total: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Usage {
    buckets: Vec<BucketOut>,
    projects: Vec<ProjectOut>,
    other_total: u64,
    totals: BTreeMap<String, Kinds>,
    progress: Progress,
    folder_found: bool,
    folder: String,
}

fn local_day(ts: i64) -> i64 {
    let day = Local
        .timestamp_opt(ts, 0)
        .earliest()
        .map(|t| t.date_naive().and_hms_opt(0, 0, 0))
        .flatten();
    day.and_then(|d| Local.from_local_datetime(&d).earliest())
        .map_or(ts - ts.rem_euclid(86_400), |t| t.timestamp())
}

fn label(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(path)
        .to_owned()
}

pub(crate) fn answer(
    index: &Index,
    attribution: &Attribution,
    query: &UsageQuery,
    service: Service,
    now: i64,
    folder: Option<&Path>,
    progress: Progress,
) -> Usage {
    let this_hour = now.div_euclid(3600);
    let starts: Vec<i64> = match query.range {
        Range::Day => (0..24).rev().map(|k| (this_hour - k) * 3600).collect(),
        Range::Week | Range::Month => {
            let days = if matches!(query.range, Range::Week) { 7 } else { 30 };
            let today = local_day(now);
            (0..days)
                .rev()
                .map(|k| local_day(today + 12 * 3600 - k * 86_400))
                .collect()
        }
    };
    let hourly = matches!(query.range, Range::Day);
    let position: HashMap<i64, usize> = starts.iter().enumerate().map(|(i, s)| (*s, i)).collect();
    let mut buckets: Vec<BucketOut> = starts
        .iter()
        .map(|start| BucketOut {
            start: *start,
            per_account: BTreeMap::new(),
        })
        .collect();
    let mut projects: HashMap<&str, u64> = HashMap::new();
    let mut totals: BTreeMap<String, Kinds> = BTreeMap::new();
    let mut days: HashMap<i64, i64> = HashMap::new();
    let mut owners: HashMap<(i64, &str), String> = HashMap::new();
    for file in index.files.values().filter(|f| f.service == service) {
        for (bucket, tokens) in &file.buckets {
            let at = bucket.minute * 60;
            let hour = at.div_euclid(3600);
            let slot = if hourly {
                hour * 3600
            } else {
                *days.entry(hour).or_insert_with(|| local_day(hour * 3600))
            };
            let Some(&i) = position.get(&slot) else { continue };
            let account = owners
                .entry((bucket.minute, bucket.account.as_str()))
                .or_insert_with(|| match service {
                    Service::Claude => attribution.claude(at),
                    Service::Codex => attribution.codex(&bucket.account, at),
                })
                .clone();
            if query.accounts.as_ref().is_some_and(|a| !a.contains(&account)) {
                continue;
            }
            *projects.entry(&bucket.project).or_default() += tokens.total();
            if query.project.as_ref().is_some_and(|p| *p != bucket.project) {
                continue;
            }
            buckets[i].per_account.entry(account.clone()).or_default().add(tokens);
            totals.entry(account).or_default().add(tokens);
        }
    }
    let mut ranked: Vec<(&str, u64)> = projects.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let other_total = ranked.iter().skip(TOP_PROJECTS).map(|p| p.1).sum();
    let projects = ranked
        .into_iter()
        .take(TOP_PROJECTS)
        .map(|(path, total)| ProjectOut {
            path: path.to_owned(),
            label: label(path),
            total,
        })
        .collect();
    Usage {
        buckets,
        projects,
        other_total,
        totals,
        progress,
        folder_found: folder.is_some_and(|f| f.is_dir()),
        folder: folder.map(|f| f.display().to_string()).unwrap_or_default(),
    }
}
