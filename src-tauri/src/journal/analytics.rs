use std::collections::BTreeSet;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Band, Cursor, Health, Journal, Kind, Page, PageFilter, Query, Scope, Window};
use crate::automation::settings::{GeneralWindows, ModelSelection, Policy};
use crate::domain::Service;
use crate::poller::unix_now;

const DAY: i64 = 86_400;
const FIT_SPAN: i64 = 30 * 60;
const MAX_SCAN: usize = 32_768;
const MAX_DETAILS: usize = 512;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Range {
    Day,
    Week,
    Month,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "status", content = "at", rename_all = "camelCase")]
enum Forecast {
    Uncertain,
    Exhausted,
    Estimate(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Detail {
    Point {
        at: i64,
        used: f64,
        cycle: usize,
    },
    Gap {
        at: i64,
        through: i64,
    },
    Reset {
        at: i64,
    },
    Incoming {
        at: i64,
    },
    Outgoing {
        at: i64,
    },
    Credit {
        at: i64,
        source: super::CreditSource,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct History {
    from: i64,
    until: i64,
    window: Window,
    windows: Vec<Window>,
    details: Vec<Detail>,
    latest: Option<(i64, f64)>,
    forecast: Forecast,
    switch_threshold: Option<f64>,
    partial: bool,
}

fn read_windows(
    db: &rusqlite::Connection,
    service: Service,
    id: Uuid,
    from: i64,
    now: i64,
) -> rusqlite::Result<Vec<Window>> {
    let mut statement = db.prepare(
        "SELECT DISTINCT json_extract(body,'$.window') FROM records
         WHERE provider=?1 AND account=?2 AND at BETWEEN ?3 AND ?4
           AND json_extract(body,'$.kind')='quota'
         ORDER BY 1 LIMIT 64",
    )?;
    let mut windows = vec![Window::from_kind("5h"), Window::from_kind("weekly")];
    for window in statement.query_map(
        params![super::provider(service), id.to_string(), from, now],
        |row| row.get::<_, String>(0),
    )? {
        let window = serde_json::from_str(&window?).map_err(|_| rusqlite::Error::InvalidQuery)?;
        if !windows.contains(&window) {
            windows.push(window);
        }
    }
    Ok(windows)
}

impl Journal {
    pub(crate) fn history(
        &self,
        service: Service,
        id: Uuid,
        range: Range,
        selection: Option<Window>,
        policy: &Policy,
        switching_paused: bool,
    ) -> Result<History, Health> {
        self.history_at(service, id, range, selection, policy, switching_paused, unix_now())
    }

    pub(crate) fn histories(
        &self,
        service: Service,
        ids: &[Uuid],
        saved: impl Fn(Uuid) -> bool,
        range: Range,
        selection: Option<Window>,
        policy: &Policy,
        switching_paused: bool,
    ) -> Vec<(Uuid, Result<History, Health>)> {
        ids.iter()
            .map(|&id| {
                let history = if saved(id) {
                    self.history(service, id, range, selection, policy, switching_paused)
                } else {
                    Err(Health::Unavailable)
                };
                (id, history)
            })
            .collect()
    }

    pub(crate) fn history_at(
        &self,
        service: Service,
        id: Uuid,
        range: Range,
        selection: Option<Window>,
        policy: &Policy,
        switching_paused: bool,
        now: i64,
    ) -> Result<History, Health> {
        let from = now
            - match range {
                Range::Day => DAY,
                Range::Week => 7 * DAY,
                Range::Month => super::RETENTION,
            };
        self.read(|db| {
            let snapshot = db.unchecked_transaction()?;
            let windows = read_windows(&snapshot, service, id, from, now)?;
            let window = selection
                .filter(|window| windows.contains(window))
                .unwrap_or(windows[0]);
            let mut query = Query {
                from,
                until: now,
                service: Some(service),
                account: Some(id),
                cursor: None,
                limit: super::QUERY_LIMIT,
            };
            let mut records = Vec::new();
            let mut partial = matches!(self.health(), Health::Gaps);
            loop {
                let page = super::filtered_page(&snapshot, &query, now, PageFilter::Window(window))?;
                records.extend(page.records);
                query.cursor = page.next;
                if query.cursor.is_none() {
                    break;
                }
                if records.len() >= MAX_SCAN {
                    partial = true;
                    break;
                }
            }
            let max_gap = (policy.cadence_seconds as i64 * 2).clamp(120, 600);
            let (mut details, samples) = history_details(records, id, max_gap);
            details.sort_by_key(|detail| match *detail {
                Detail::Point { at, .. }
                | Detail::Gap { at, .. }
                | Detail::Reset { at }
                | Detail::Incoming { at }
                | Detail::Outgoing { at }
                | Detail::Credit { at, .. } => at,
            });
            let latest = details.iter().rev().find_map(|detail| match *detail {
                Detail::Point { at, used, .. } => Some((at, used)),
                _ => None,
            });
            partial |= details
                .iter()
                .any(|detail| matches!(detail, Detail::Gap { .. }));
            let events_trimmed = details
                .iter()
                .filter(|detail| !matches!(detail, Detail::Point { .. }))
                .count()
                >= MAX_DETAILS / 2;
            let forecast = forecast(&samples, now, max_gap);
            Ok(History {
                from,
                until: now,
                window,
                windows,
                details: bound_details(details),
                latest,
                forecast,
                switch_threshold: (!switching_paused)
                    .then(|| switch_threshold(window, policy))
                    .flatten(),
                partial: partial || events_trimmed,
            })
        })
    }

    pub(crate) fn switch_timeline(
        &self,
        service: Service,
    ) -> Result<(Option<i64>, Vec<(i64, Option<Uuid>, Option<Uuid>)>, Vec<(i64, i64)>), Health> {
        let provider = super::provider(service);
        self.read(|db| {
            let first = db.query_row(
                "SELECT MIN(at) FROM records WHERE state>0 AND provider=?1",
                [provider],
                |row| row.get::<_, Option<i64>>(0),
            )?;
            let id = |value: Option<String>| value.and_then(|text| Uuid::parse_str(&text).ok());
            let mut statement = db.prepare(
                "SELECT at,account,target FROM records
                 WHERE state>0 AND provider=?1 AND json_extract(body,'$.kind')='switch'
                 ORDER BY at,id",
            )?;
            let rows = statement
                .query_map([provider], |row| {
                    Ok((row.get(0)?, id(row.get(1)?), id(row.get(2)?)))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut statement = db.prepare(
                "SELECT at,end_at FROM records
                 WHERE state>0 AND (provider=?1 OR provider IS NULL) AND end_at>at
                   AND json_extract(body,'$.kind')='gap'
                   AND json_extract(body,'$.reason') IN ('interrupted','unproven','backlogLost')
                 ORDER BY at",
            )?;
            let gaps = statement
                .query_map([provider], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((first, rows, gaps))
        })
    }

    pub(crate) fn switches(
        &self,
        cursor: Option<Cursor>,
        until: Option<i64>,
        automatic_only: bool,
    ) -> Result<(i64, Page), Health> {
        let now = unix_now();
        let until = until.unwrap_or(now).min(now);
        self.read(|db| {
            super::filtered_page(
                db,
                &Query {
                    from: now - super::RETENTION,
                    until,
                    service: None,
                    account: None,
                    cursor,
                    limit: 20,
                },
                now,
                if automatic_only { PageFilter::AutomaticSwitches } else { PageFilter::Switches },
            )
            .map(|page| (until, page))
        })
    }
}

fn switch_threshold(window: Window, policy: &Policy) -> Option<f64> {
    if !policy.auto_switch {
        return None;
    }
    let band = match window.band {
        Band::FiveHour => "5h",
        Band::Weekly => "weekly",
        Band::Other => return None,
    };
    let Some(scope) = window.scope else {
        return match (window.band, policy.windows) {
            (Band::FiveHour, GeneralWindows::Weekly) | (Band::Weekly, GeneralWindows::FiveHour) => {
                None
            }
            _ => Some(policy.threshold(band)),
        };
    };
    let named: Vec<_> = match &policy.models {
        ModelSelection::Named(names) => names
            .split(',')
            .filter_map(crate::automation::settings::model_name)
            .collect(),
        _ => Vec::new(),
    };
    let known = match scope {
        Scope::Opus => "opus",
        Scope::Sonnet => "sonnet",
        Scope::Fable => "fable",
        Scope::Haiku => "haiku",
        Scope::Reported(_) => "",
    };
    let matches = |name: &str| Window::from_kind(&format!("{band}:{name}")) == window;
    let configured = policy.model_thresholds.keys().find(|name| matches(name));
    if let Some(name) = configured {
        return Some(policy.model_threshold(name));
    }
    (policy.models == ModelSelection::All || named.iter().any(|name| matches(name)))
        .then(|| policy.model_threshold(known))
}

#[derive(Clone, Copy)]
struct Sample {
    at: i64,
    used: f64,
    reset: Option<i64>,
}

fn history_details(
    records: Vec<super::Record>,
    id: Uuid,
    max_gap: i64,
) -> (Vec<Detail>, Vec<Sample>) {
    let mut details = Vec::new();
    let mut samples = Vec::<Sample>::new();
    let mut cycle = 0;
    let mut previous = None::<Sample>;
    let mut blocked_until = i64::MIN;
    let mut records = records;
    records.sort_by_key(|entry| {
        (
            entry.at,
            matches!(
                entry.kind,
                Kind::Gap { .. } | Kind::Credit { .. } | Kind::Quota { used: None, .. }
            ),
        )
    });
    for entry in records {
        let at = entry.at;
        match entry.kind {
            Kind::Quota {
                used: Some(used),
                reset,
                ..
            } if at > blocked_until => {
                if let Some(prior) = previous {
                    let reset_at = prior
                        .reset
                        .filter(|reset| *reset <= at && *reset > prior.at);
                    let reset_changed = prior.reset != reset || prior.used - used >= 1.0;
                    if reset_at.is_some() || reset_changed {
                        details.push(Detail::Reset {
                            at: reset_at.unwrap_or(at),
                        });
                        samples.clear();
                        cycle += 1;
                    }
                    if at - prior.at > max_gap
                        || (at == prior.at && (used != prior.used || reset != prior.reset))
                    {
                        details.push(Detail::Gap {
                            at: prior.at,
                            through: at,
                        });
                        samples.clear();
                        cycle += 1;
                        if at == prior.at {
                            blocked_until = at;
                        }
                    }
                }
                let sample = Sample { at, used, reset };
                if at > blocked_until && samples.last().is_none_or(|prior| prior.at != at) {
                    samples.push(sample);
                    details.push(Detail::Point { at, used, cycle });
                }
                previous = Some(sample);
            }
            Kind::Quota { used: None, .. } | Kind::Gap { .. } => {
                let through = match entry.kind {
                    Kind::Gap { through, .. } => through.unwrap_or(at),
                    _ => at,
                };
                details.push(Detail::Gap { at, through });
                blocked_until = blocked_until.max(through);
                samples.clear();
                cycle += 1;
            }
            Kind::Credit { source } => {
                details.push(Detail::Credit { at, source });
                blocked_until = blocked_until.max(at);
                samples.clear();
                cycle += 1;
            }
            Kind::Switch { .. } => {
                if entry.account == Some(id) {
                    details.push(Detail::Outgoing { at });
                }
                if entry.target == Some(id) {
                    details.push(Detail::Incoming { at });
                }
            }
            _ => {}
        }
    }
    (details, samples)
}

fn forecast(samples: &[Sample], now: i64, max_gap: i64) -> Forecast {
    let Some(last) = samples.last().filter(|last| now - last.at <= max_gap) else {
        return Forecast::Uncertain;
    };
    let Some(reset) = last.reset.filter(|reset| *reset > now) else {
        return Forecast::Uncertain;
    };
    if last.used >= 100.0 {
        return Forecast::Exhausted;
    }
    let fresh = &samples[samples.partition_point(|sample| sample.at < now - FIT_SPAN)..];
    if fresh.len() < 3 {
        return Forecast::Uncertain;
    }
    let n = fresh.len() as f64;
    let x = |sample: &Sample| (sample.at - last.at) as f64;
    let mean_x = fresh.iter().map(x).sum::<f64>() / n;
    let mean_y = fresh.iter().map(|sample| sample.used).sum::<f64>() / n;
    let covariance = fresh
        .iter()
        .map(|sample| (x(sample) - mean_x) * (sample.used - mean_y))
        .sum::<f64>();
    let variance = fresh
        .iter()
        .map(|sample| (x(sample) - mean_x).powi(2))
        .sum::<f64>();
    let slope = covariance / variance;
    let delta = (100.0 - mean_y) / slope + mean_x;
    if slope > 0.0 && delta.is_finite() && delta < (reset - last.at) as f64 {
        let at = last.at + delta.ceil() as i64;
        if at >= now && at < reset {
            return Forecast::Estimate(at);
        }
    }
    Forecast::Uncertain
}

fn bound_details(details: Vec<Detail>) -> Vec<Detail> {
    if details.len() <= MAX_DETAILS {
        return details;
    }
    let points = details
        .iter()
        .filter(|detail| matches!(detail, Detail::Point { .. }))
        .count();
    let events = details.len() - points;
    let event_budget = events.min(MAX_DETAILS / 2);
    let point_budget = MAX_DETAILS - event_budget;
    let keep = |count: usize, budget: usize| -> BTreeSet<_> {
        (0..budget.min(count))
            .map(|i| {
                if count <= budget {
                    i
                } else {
                    i * (count - 1) / (budget - 1)
                }
            })
            .collect()
    };
    let indices = [keep(points, point_budget), keep(events, event_budget)];
    let mut seen = [0, 0];
    details
        .into_iter()
        .filter(|detail| {
            let kind = usize::from(!matches!(detail, Detail::Point { .. }));
            let index = seen[kind];
            seen[kind] += 1;
            indices[kind].contains(&index)
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn seed(journal: &Journal, now: i64, service: Service, id: Uuid) {
    use super::{CreditSource, Gap, Reason, Record};
    use crate::automation::observation::QuotaState;
    let sample = |at, used, reset, kind| {
        journal.record(Record::new(
            at,
            Some(service),
            Some(id),
            Kind::Quota {
                window: Window::from_kind(kind),
                used,
                reset: Some(reset),
                state: QuotaState::Usable,
            },
        ));
    };
    sample(now - 10 * DAY, Some(37.0), now - 10 * DAY + 600, "5h");
    sample(now - 3 * DAY, Some(42.0), now - 3 * DAY + 600, "5h");
    sample(now - 900, Some(90.0), now - 850, "5h");
    sample(now - 800, Some(15.0), now + 3600, "5h");
    for (offset, used) in [(180, 60.0), (120, 65.0), (60, 70.0)] {
        sample(now - offset, Some(used), now + 3600, "5h");
        sample(now - offset, Some(used / 2.0), now + DAY, "weekly");
        sample(now - offset * 3, Some(25.0), now + DAY, "weekly:Fable");
    }
    journal.record(Record::new(
        now - 360,
        Some(service),
        Some(id),
        Kind::Gap {
            reason: Gap::Missing,
            through: Some(now - 320),
        },
    ));
    journal.credit(
        Uuid::new_v4(),
        service,
        Some(id),
        match service {
            Service::Claude => CreditSource::ClaudeManual,
            Service::Codex => CreditSource::CodexConfirmed,
        },
        now - 240,
    );
    let mut incoming = Record::new(
        now - 640,
        Some(service),
        Some(Uuid::new_v4()),
        Kind::Switch {
            reason: Reason::Automatic,
            trigger: None,
        },
    );
    incoming.target = Some(id);
    journal.record(incoming);
    journal.record(Record::new(
        now - 30,
        Some(service),
        Some(id),
        Kind::Switch {
            reason: Reason::External,
            trigger: None,
        },
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_history_uses_both_providers_windows_ranges_and_neutral_switch_endpoints() {
        let root = tempfile::tempdir().unwrap();
        let journal = Journal::open(root.path().join("history.sqlite3"));
        let now = unix_now();
        let id = Uuid::new_v4();
        for service in [Service::Claude, Service::Codex] {
            seed(&journal, now, service, id);
        }
        journal.close();
        for service in [Service::Claude, Service::Codex] {
            let day = journal
                .history(service, id, Range::Day, None, &Policy::default(), false)
                .unwrap();
            let week = journal
                .history(service, id, Range::Week, None, &Policy::default(), false)
                .unwrap();
            let month = journal
                .history(service, id, Range::Month, None, &Policy::default(), false)
                .unwrap();
            let point_count = |history: &History| {
                history
                    .details
                    .iter()
                    .filter(|detail| matches!(detail, Detail::Point { .. }))
                    .count()
            };
            assert_eq!(point_count(&week), point_count(&day) + 1);
            assert_eq!(point_count(&month), point_count(&week) + 1);
            assert!(
                day.partial
                    && day
                        .details
                        .iter()
                        .any(|e| matches!(e, Detail::Credit { .. }))
            );
            assert!(
                day.details
                    .iter()
                    .any(|e| matches!(e, Detail::Reset { .. }))
            );
            assert!(
                day.details
                    .iter()
                    .any(|e| matches!(e, Detail::Incoming { .. }))
            );
            assert!(
                day.details
                    .iter()
                    .any(|e| matches!(e, Detail::Outgoing { .. }))
            );
            assert_eq!(day.forecast, Forecast::Estimate(now + 300));
            assert_eq!(day.switch_threshold, Some(90.0));
            let scoped = journal
                .history(
                    service,
                    id,
                    Range::Day,
                    Some(Window::from_kind("weekly:Fable")),
                    &Policy::default(),
                    false,
                )
                .unwrap();
            assert_eq!(scoped.latest.map(|(_, value)| value), Some(25.0));
            assert_eq!(scoped.forecast, Forecast::Uncertain);
            assert_eq!(scoped.switch_threshold, None);
        }
        let (_, page) = journal.switches(None, None, false).unwrap();
        assert_eq!(page.records.len(), 4);
        assert!(page.records.iter().any(|event| event.target.is_none()));
        let (_, automatic) = journal.switches(None, None, true).unwrap();
        assert_eq!(automatic.records.len(), 2);
        assert!(automatic.records.iter().all(|event| matches!(event.kind, Kind::Switch { reason: super::super::Reason::Automatic, .. })));
    }

    #[test]
    fn many_ids_give_one_result_each_and_unknown_ids_fail_alone() {
        let root = tempfile::tempdir().unwrap();
        let journal = Journal::open(root.path().join("history.sqlite3"));
        let now = unix_now();
        let (first, second, unknown) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        seed(&journal, now, Service::Codex, first);
        seed(&journal, now, Service::Codex, second);
        journal.close();
        let results = journal.histories(
            Service::Codex,
            &[first, unknown, second],
            |id| id != unknown,
            Range::Day,
            None,
            &Policy::default(),
            false,
        );
        let ids: Vec<_> = results.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, [first, unknown, second]);
        assert!(results[0].1.as_ref().unwrap().latest.is_some());
        assert_eq!(results[0].1.as_ref().unwrap().latest, results[2].1.as_ref().unwrap().latest);
        assert!(matches!(results[1].1, Err(Health::Unavailable)));
    }

    #[test]
    fn forecast_rejects_sparse_flat_stale_and_past_reset_fits() {
        let now = 100_000;
        let mut samples = [Sample {
            at: now - 120,
            used: 60.0,
            reset: Some(now + 3_000),
        }; 3];
        samples[1].at += 60;
        samples[2].at = now;
        assert_eq!(forecast(&samples, now, 120), Forecast::Uncertain);
        samples[1].used = 65.0;
        samples[2].used = 70.0;
        assert_eq!(forecast(&samples[..2], now, 120), Forecast::Uncertain);
        assert_eq!(forecast(&samples, now + 121, 120), Forecast::Uncertain);
        assert_eq!(forecast(&samples, now, 120), Forecast::Estimate(now + 360));
        samples[2].reset = Some(now + 300);
        assert_eq!(forecast(&samples, now, 120), Forecast::Uncertain);
        samples[2].used = 100.0;
        assert_eq!(forecast(&samples, now, 120), Forecast::Exhausted);
        samples[2].reset = None;
        assert_eq!(forecast(&samples, now, 120), Forecast::Uncertain);
    }
}
