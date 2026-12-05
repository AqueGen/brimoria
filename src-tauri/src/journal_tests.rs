use super::*;

#[test]
fn journal_reopens_and_pages_unique_out_of_order_records() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("journal.sqlite3");
    let now = unix_now();
    let journal = Journal::open(path.clone());
    let account = Uuid::new_v4();
    let mut first = Record::new(
        now - 5,
        Some(Service::Claude),
        Some(account),
        Kind::Credit {
            source: CreditSource::ClaudeManual,
        },
    );
    let later = Record::new(
        now,
        Some(Service::Claude),
        Some(account),
        Kind::Gap {
            reason: Gap::Missing,
            through: None,
        },
    );
    journal.record(later);
    journal.record(first.clone());
    journal.record(first.clone());
    first.at = now - RETENTION - 1;
    first.id = Uuid::new_v4();
    journal.record(first);
    journal.close();
    let reopened = Journal::open(path);
    let page = reopened
        .query(Query {
            from: now - RETENTION,
            until: now + 1,
            service: Some(Service::Claude),
            account: Some(account),
            cursor: None,
            limit: 1,
        })
        .unwrap();
    assert_eq!(page.records[0].at, now - 5);
    let next = reopened
        .query(Query {
            from: now - RETENTION,
            until: now + 1,
            service: Some(Service::Claude),
            account: Some(account),
            cursor: page.next,
            limit: 1,
        })
        .unwrap();
    assert_eq!(next.records.len(), 1);
    assert_eq!(next.records[0].at, now);
    assert!(next.next.is_none());
    reopened.close();
}

#[test]
fn unconfirmed_operation_recovers_as_a_gap_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.sqlite3");
    let now = unix_now();
    let id = Uuid::new_v4();
    let mut db = open_writer(&path, now).unwrap();
    let pending = Record {
        id,
        ..Record::new(now, Some(Service::Codex), None, Kind::Pending)
    };
    apply_batch(&mut db, &[pending], now).unwrap();
    drop(db);
    let mut db = open_writer(&path, now).unwrap();
    let page = read_page(
        &db,
        &Query {
            from: now - 1,
            until: now + 1,
            service: None,
            account: None,
            cursor: None,
            limit: 10,
        },
        now,
    )
    .unwrap();
    assert!(page.records.iter().any(|r| r.id == id
        && matches!(
            r.kind,
            Kind::Gap {
                reason: Gap::Unproven,
                ..
            }
        )));
    assert!(
        !page
            .records
            .iter()
            .any(|r| matches!(r.kind, Kind::Switch { .. }))
    );
    let confirmed = Record {
        id,
        ..Record::new(
            now,
            Some(Service::Codex),
            None,
            Kind::Credit {
                source: CreditSource::CodexConfirmed,
            },
        )
    };
    apply_batch(&mut db, &[confirmed.clone(), confirmed], now).unwrap();
    let page = read_page(
        &db,
        &Query {
            from: now - 1,
            until: now + 1,
            service: None,
            account: None,
            cursor: None,
            limit: 10,
        },
        now,
    )
    .unwrap();
    assert_eq!(
        page.records
            .iter()
            .filter(|record| matches!(record.kind, Kind::Credit { .. }))
            .count(),
        1
    );
}

fn query(from: i64, until: i64) -> Query {
    Query {
        from,
        until,
        service: None,
        account: None,
        cursor: None,
        limit: 256,
    }
}

#[test]
fn switch_trigger_round_trips_and_is_absent_for_manual_and_old_rows() {
    let root = tempfile::tempdir().unwrap();
    let journal = Arc::new(Journal::open(root.path().join("journal.sqlite")));
    let trigger = SwitchTrigger { window: "5h".into(), used: 91.4, threshold: 90.0 };
    let auto = journal.switch_triggered(Service::Claude, Reason::Automatic, Some(trigger.clone()));
    auto.prepare(None, Some(Uuid::new_v4()));
    auto.committed();
    let manual = journal.switch(Service::Codex, Reason::Named);
    manual.prepare(None, Some(Uuid::new_v4()));
    manual.committed();
    journal.close();
    let now = unix_now();
    let page = journal.query(query(now - 60, now)).unwrap();
    let found = |service| {
        page.records.iter().find_map(|r| match (&r.kind, r.service) {
            (Kind::Switch { trigger, .. }, Some(s)) if s == service => Some(trigger.clone()),
            _ => None,
        })
    };
    assert_eq!(found(Service::Claude), Some(Some(trigger)));
    assert_eq!(found(Service::Codex), Some(None));
    let old: Kind = serde_json::from_str(r#"{"kind":"switch","reason":"automatic"}"#).unwrap();
    assert!(matches!(old, Kind::Switch { trigger: None, .. }));
    let json = serde_json::to_string(&Kind::Switch { reason: Reason::Named, trigger: None }).unwrap();
    assert!(!json.contains("trigger"));
}

#[test]
fn unavailable_storage_recovers_the_verified_switch_without_enriching_unknown_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.sqlite3");
    std::fs::create_dir(&path).unwrap();
    let journal = Arc::new(Journal::open(path.clone()));
    let target = Uuid::new_v4();
    let switch = journal.switch(Service::Codex, Reason::Named);
    switch.prepare(None, Some(target));
    switch.committed();
    let timeout = std::time::Instant::now() + Duration::from_secs(5);
    while journal.health() == Health::Starting && std::time::Instant::now() < timeout {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(journal.health(), Health::Unavailable);
    std::fs::remove_dir(&path).unwrap();
    journal.close();
    let now = unix_now();
    let page = journal.query(query(now - 60, now)).unwrap();
    assert_eq!(page.records.len(), 1);
    let record = &page.records[0];
    assert_eq!((record.account, record.target), (None, Some(target)));
    assert!(matches!(
        record.kind,
        Kind::Switch {
            reason: Reason::Named,
            ..
        }
    ));
}

#[test]
fn corrupted_full_and_overlapping_storage_returns_typed_results() {
    let root = tempfile::tempdir().unwrap();
    let now = unix_now();
    let unreadable = root.path().join("broken.sqlite");
    std::fs::write(&unreadable, "synthetic non-database file").unwrap();
    assert_eq!(open_writer(&unreadable, now).err(), Some(Health::Corrupt));
    let path = root.path().join("usable.sqlite");
    let mut writer = open_writer(&path, now).unwrap();
    let reader = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let row = Record::new(
        now,
        Some(Service::Codex),
        None,
        Kind::Gap {
            reason: Gap::Missing,
            through: None,
        },
    );
    let tx = writer.transaction().unwrap();
    insert(&tx, &row).unwrap();
    assert!(
        read_page(&reader, &query(now - 1, now), now)
            .unwrap()
            .records
            .is_empty()
    );
    tx.commit().unwrap();
    assert_eq!(
        read_page(&reader, &query(now - 1, now), now)
            .unwrap()
            .records
            .len(),
        1
    );
    let page_count: i64 = writer
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .unwrap();
    let _: i64 = writer
        .query_row(
            &format!("PRAGMA max_page_count = {page_count}"),
            [],
            |row| row.get(0),
        )
        .unwrap();
    let rows: Vec<_> = (0..1000)
        .map(|_| Record {
            id: Uuid::new_v4(),
            ..row.clone()
        })
        .collect();
    assert_eq!(
        classify(apply_batch(&mut writer, &rows, now).unwrap_err()),
        Health::Full
    );
    assert_eq!(
        read_page(&reader, &query(now - 1, now), now)
            .unwrap()
            .records
            .len(),
        1
    );
}

#[test]
fn overlapping_gap_stays_queryable_and_its_cursor_is_based_on_persisted_order() {
    let root = tempfile::tempdir().unwrap();
    let now = unix_now();
    let mut db = open_writer(&root.path().join("journal.sqlite"), now).unwrap();
    let gap = Record::new(
        now - RETENTION - 10,
        None,
        None,
        Kind::Gap {
            reason: Gap::BacklogLost,
            through: Some(now - 3),
        },
    );
    let sample = Record::new(
        now - 1,
        Some(Service::Codex),
        None,
        Kind::Gap {
            reason: Gap::Missing,
            through: None,
        },
    );
    apply_batch(&mut db, &[gap.clone(), sample.clone()], now).unwrap();
    let mut range = query(now - 5, now);
    range.limit = 1;
    let first = read_page(&db, &range, now).unwrap();
    assert_eq!(
        (first.records[0].id, first.records[0].at),
        (gap.id, now - 5)
    );
    range.cursor = first.next;
    let next = read_page(&db, &range, now).unwrap();
    assert_eq!(next.records[0].id, sample.id);
    assert!(next.next.is_none());
}

#[test]
fn abandoned_switch_and_explicit_refusal_have_distinct_outcomes_from_commit() {
    let root = tempfile::tempdir().unwrap();
    let journal = Arc::new(Journal::open(root.path().join("journal.sqlite")));
    let refused = journal.switch(Service::Codex, Reason::Named);
    drop(refused);
    let pending = journal.switch(Service::Claude, Reason::Automatic);
    pending.prepare(None, Some(Uuid::new_v4()));
    drop(pending);
    journal.close();
    let now = unix_now();
    let page = journal.query(query(now - 60, now)).unwrap();
    assert_eq!(page.records.len(), 2);
    assert!(
        page.records
            .iter()
            .any(|record| matches!(record.kind, Kind::Diagnostic { refused: true }))
    );
    assert!(page.records.iter().any(|record| matches!(
        record.kind,
        Kind::Gap {
            reason: Gap::Unproven,
            ..
        }
    )));
}

#[test]
fn accepted_measurements_and_external_same_email_changes_keep_verified_uuid_association() {
    use crate::{
        automation::observation::ServiceObservation,
        claude::{
            http,
            usage::{Usage, UsageWindow},
        },
        poller::ProviderMetadata,
    };
    let directory = tempfile::tempdir().unwrap();
    let journal = Journal::open(directory.path().join("journal.sqlite3"));
    let now = unix_now();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let snapshot = |generation, at, owner: &str, id, fresh| Snapshot {
        taken_at: at,
        accounts: vec![AccountView {
            service: Service::Claude,
            key: "private-key".into(),
            email: "same@example.invalid".into(),
            plan: "private-plan".into(),
            active: true,
            saved: true,
            disabled: false,
            windows: vec![],
            credits: vec![],
            blocked: false,
            headroom: 75.0,
            free_at: None,
            error: None,
            updated_at: at,
            provider: Some(ProviderMetadata {
                id: Some(Uuid::to_string(&id)),
                alias: Some("private-alias".into()),
                identity: None,
                usage: Some(Usage {
                    usage_allowed: Some(true),
                    windows: vec![
                        UsageWindow {
                            kind: "5h".into(),
                            used_percent: Some(25.0),
                            resets_at: Some(now + 300),
                            active: Some(true),
                        },
                        UsageWindow {
                            kind: "weekly:private-scope".into(),
                            used_percent: Some(55.0),
                            resets_at: None,
                            active: Some(true),
                        },
                    ],
                }),
                health: if fresh {
                    http::Health::Fresh
                } else {
                    http::Health::Stale
                },
                request: None,
                refresh: None,
                quota_state: QuotaState::Usable,
                verified: true,
                quota_observed: fresh,
                available_credit_count: None,
                credits_associated: false,
                fresh_for: 0,
            }),
        }],
        observations: vec![ServiceObservation {
            service: Service::Claude,
            generation,
            settings_revision: 0,
            observed_at: at,
            ownership: Ownership::Verified,
            owner: Some(Owner::Claude(owner.into(), "same-email-workspace".into())),
            attempt: if fresh {
                Attempt::QuotaRead
            } else {
                Attempt::Skipped
            },
            consecutive_failures: 0,
        }],
    };
    let first = snapshot(1, now - 2, "actual-owner-one", a, true);
    journal.observe(Service::Claude, &first);
    journal.observe(Service::Claude, &first);
    journal.observe(
        Service::Claude,
        &snapshot(2, now - 1, "actual-owner-two", b, true),
    );
    journal.observe(
        Service::Claude,
        &snapshot(3, now, "actual-owner-two", b, false),
    );
    journal.close();
    let page = journal.query(query(now - 10, now)).unwrap();
    assert_eq!(
        page.records
            .iter()
            .filter(|record| matches!(
                record.kind,
                Kind::Quota {
                    used: Some(25.0),
                    ..
                }
            ))
            .count(),
        2
    );
    assert!(page.records.iter().any(|record| matches!(
        record.kind,
        Kind::Gap {
            reason: Gap::Skipped,
            ..
        }
    )));
    assert!(page.records.iter().any(|record| record.account == Some(a)
        && record.target == Some(b)
        && matches!(
            record.kind,
            Kind::Switch {
                reason: Reason::External,
                ..
            }
        )));
    let serialized = serde_json::to_string(&page).unwrap();
    for sentinel in [
        "actual-owner",
        "example.invalid",
        "private-key",
        "private-alias",
        "private-scope",
        "same-email-workspace",
    ] {
        assert!(!serialized.contains(sentinel));
    }
}
