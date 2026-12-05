use super::*;
use crate::{
    automation::observation::{Attempt, Ownership, ServiceObservation},
    claude::usage::{Usage, UsageWindow},
    i18n::{Lang, notification},
    poller::ProviderMetadata,
};

fn account(
    service: Service,
    id: Uuid,
    now: i64,
    health: Health,
    quota_state: QuotaState,
) -> AccountView {
    let used = if quota_state == QuotaState::Blocked {
        94.0
    } else {
        20.0
    };
    AccountView {
        service,
        key: "fixture".into(),
        email: "same@example.test".into(),
        plan: "fixture".into(),
        active: false,
        saved: true,
        disabled: false,
        windows: vec![],
        credits: vec![],
        blocked: quota_state == QuotaState::Blocked,
        headroom: 0.0,
        free_at: None,
        error: None,
        updated_at: now,
        provider: Some(ProviderMetadata {
            id: Some(id.to_string()),
            alias: None,
            identity: None,
            usage: Some(Usage {
                usage_allowed: Some(true),
                windows: vec![
                    UsageWindow {
                        kind: "weekly".into(),
                        used_percent: Some(used),
                        resets_at: Some(500_000),
                        active: Some(true),
                    },
                    UsageWindow {
                        kind: "5h:fixture-model".into(),
                        used_percent: Some(used),
                        resets_at: None,
                        active: Some(true),
                    },
                ],
            }),
            health,
            request: None,
            refresh: None,
            quota_state,
            verified: health == Health::Fresh,
            available_credit_count: None,
            quota_observed: health == Health::Fresh,
            credits_associated: false,
            fresh_for: 0,
        }),
    }
}

fn local(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0).unwrap().with_timezone(&chrono::Local).format("%H:%M").to_string()
}

fn snapshot(now: i64, accounts: Vec<AccountView>) -> Snapshot {
    Snapshot {
        accounts,
        taken_at: now,
        observations: [Service::Codex, Service::Claude]
            .into_iter()
            .map(|service| ServiceObservation {
                service,
                generation: now as u64,
                settings_revision: 0,
                observed_at: now,
                ownership: Ownership::Verified,
                owner: None,
                attempt: Attempt::QuotaRead,
                consecutive_failures: 0,
            })
            .collect(),
    }
}

#[test]
fn observations_switches_and_reauthentication_are_deduplicated_across_restarts() {
    use crate::automation::decision::Target;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notifications.json");
    let alpha = Uuid::new_v4();
    let beta = Uuid::new_v4();
    let mut notifier = Notifier::load(path.clone());
    let ids = HashSet::new();
    let settings = SettingsView::default();
    let mut events = Vec::new();
    let mut tick = |notifier: &mut Notifier, now| {
        notifier.tick(now, &[], &[], &ids, |event| {
            events.push(event.clone());
            true
        });
    };
    let mut observe = |now, health, quota, notifier: &mut Notifier| {
        let mut renamed = account(Service::Codex, alpha, now, health, quota);
        renamed.provider.as_mut().unwrap().alias = (now > 103).then(|| "Renamed fixture".into());
        let snapshot = snapshot(
            now,
            vec![
                renamed,
                account(Service::Codex, beta, now, health, quota),
                account(Service::Claude, alpha, now, health, quota),
            ],
        );
        for service in [Service::Codex, Service::Claude] {
            notifier.observe(&snapshot, service, &settings, now);
        }
        tick(notifier, now);
    };
    observe(100, Health::Fresh, QuotaState::Usable, &mut notifier);
    observe(101, Health::Fresh, QuotaState::Blocked, &mut notifier);
    observe(102, Health::Stale, QuotaState::Unknown, &mut notifier);
    let mut notifier = Notifier::load(path.clone());
    observe(103, Health::Fresh, QuotaState::Blocked, &mut notifier);
    observe(104, Health::NeedsLogin, QuotaState::Unknown, &mut notifier);
    observe(105, Health::NeedsLogin, QuotaState::Unknown, &mut notifier);
    observe(106, Health::Stale, QuotaState::Unknown, &mut notifier);
    observe(107, Health::Fresh, QuotaState::Usable, &mut notifier);
    observe(108, Health::Fresh, QuotaState::Usable, &mut notifier);
    observe(109, Health::NeedsLogin, QuotaState::Unknown, &mut notifier);
    let switch = AutoSwitch {
        id: Uuid::new_v4(),
        target: Target {
            service: Service::Codex,
            account_id: alpha,
            key: "fixture".into(),
        },
        at: 110,
    };
    let context = Context::saved(Service::Codex, alpha, "Fixture".into());
    notifier.switched(&switch, context.clone());
    tick(&mut notifier, 110);
    let mut notifier = Notifier::load(path);
    notifier.switched(&switch, context);
    tick(&mut notifier, 111);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind, Kind::Approaching { .. }))
            .count(),
        6
    );
    assert_eq!(events.iter().filter(|event| matches!(&event.kind, Kind::Approaching { window, .. } if window.contains("fixture-model"))).count(), 3);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind, Kind::SignIn))
            .count(),
        6
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind, Kind::Usable))
            .count(),
        3
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind, Kind::AutoSwitch))
            .count(),
        1
    );
}

#[cfg(windows)]
#[test]
fn claude_local_credit_reminders_do_not_require_provider_quota_or_login() {
    use crate::{
        claude::{
            accounts::tests::setup,
            credits::{self, CreditInput},
        },
        poller::{AppServerFactory, Poller},
        store::Store,
    };
    let dir = tempfile::tempdir().unwrap();
    let (claude, account) = setup(dir.path(), usize::MAX);
    let store = || Store::new(claude.store.root.clone());
    let mut state = AppState::new(
        Poller::new(store(), AppServerFactory, dir.path().join("unused-codex")),
        store(),
    );
    state.claude = Some(claude.clone());
    let id = store().metadata(Service::Claude, &account.key).unwrap().id;
    let saved = credits::put(
        &store(),
        id,
        CreditInput {
            id: None,
            kind: "fixture grant".into(),
            granted_at: Some(0),
            expires_at: Some(1000),
            status: "available".into(),
        },
    )
    .unwrap();
    let settings = Settings::load(dir.path().join("settings.json"));
    let schedule = scheduled(&state, &settings, 100);
    assert_eq!(schedule.credits.len(), 1);
    assert_eq!(schedule.credits[0].id, saved.id);
    assert!(schedule.weekly.is_empty());
    crate::claude::credits::delete(&store(), id, Uuid::parse_str(&saved.id).unwrap()).unwrap();
    assert!(scheduled(&state, &settings, 100).credits.is_empty());
}

#[test]
fn deadlines_cover_discovery_resume_clock_changes_edits_and_disabled_weekly_quota() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notifications.json");
    let mut notifier = Notifier::load(path.clone());
    let context = Context::saved(Service::Claude, Uuid::new_v4(), "Fixture".into());
    let ids = HashSet::from([context.id.clone()]);
    let expiry = 28 * URGENT_SECONDS;
    let early = expiry - 7 * URGENT_SECONDS;
    let urgent = expiry - URGENT_SECONDS;
    let credit = |expiry| CreditReminder {
        context: context.clone(),
        id: "credit".into(),
        expiry,
    };
    let mut settings = SettingsView::default();
    let mut view = account(
        Service::Claude,
        Uuid::new_v4(),
        early,
        Health::Fresh,
        QuotaState::Usable,
    );
    view.provider
        .as_mut()
        .unwrap()
        .usage
        .as_mut()
        .unwrap()
        .windows[0]
        .resets_at = Some(early + 3600);
    assert!(weekly_reminder(&view, context.clone(), &settings, early).is_none());
    settings.effective.weekly_warning = true;
    settings.effective.weekly_warning_unused = 80.0;
    assert!(weekly_reminder(&view, context.clone(), &settings, early).is_some());
    view.disabled = true;
    assert!(weekly_reminder(&view, context.clone(), &settings, early).is_none());
    view.disabled = false;
    let weekly = [weekly_reminder(&view, context.clone(), &settings, early).unwrap()];
    let mut events = Vec::new();
    let mut tick =
        |notifier: &mut Notifier, now, credits: &[CreditReminder], weekly: &[WeeklyReminder]| {
            notifier.tick(now, credits, weekly, &ids, |event| {
                events.push(event.kind.clone());
                true
            })
        };
    assert_eq!(
        tick(&mut notifier, early - 1, &[credit(expiry)], &[]),
        early
    );
    tick(&mut notifier, early, &[credit(expiry)], &weekly);
    tick(&mut notifier, early + 1, &[credit(expiry)], &weekly);
    let mut notifier = Notifier::load(path);
    tick(&mut notifier, urgent + 60, &[credit(expiry)], &[]);
    tick(&mut notifier, expiry + 60, &[], &[]);
    tick(&mut notifier, urgent - 60, &[credit(expiry)], &[]);
    tick(&mut notifier, urgent + 61, &[credit(expiry)], &[]);
    tick(&mut notifier, urgent + 62, &[credit(urgent + 70)], &[]);
    tick(&mut notifier, urgent - 800, &[credit(urgent + 70)], &[]);
    tick(
        &mut notifier,
        urgent + 63,
        &[credit(expiry + 2 * URGENT_SECONDS)],
        &[],
    );
    assert_eq!(
        events
            .iter()
            .filter(|kind| matches!(kind, Kind::Credit { urgent: false, .. }))
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|kind| matches!(kind, Kind::Credit { urgent: true, .. }))
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|kind| matches!(kind, Kind::Weekly { .. }))
            .count(),
        1
    );
}

fn credit_leads(leads: &[u8], expiry: i64, times: &[i64]) -> (Vec<i64>, Vec<i64>) {
    let dir = tempfile::tempdir().unwrap();
    let mut notifier = Notifier::load(dir.path().join("notifications.json"));
    notifier.leads = leads.to_vec();
    let context = Context::saved(Service::Claude, Uuid::new_v4(), "Fixture".into());
    let ids = HashSet::from([context.id.clone()]);
    let credits = [CreditReminder { context, id: "credit".into(), expiry }];
    let (mut fired, mut next) = (Vec::new(), Vec::new());
    for &now in times {
        next.push(notifier.tick(now, &credits, &[], &ids, |event| {
            let Kind::Credit { .. } = event.kind else { panic!("unexpected event") };
            fired.push(now);
            true
        }));
    }
    (fired, next)
}

#[test]
fn default_leads_fire_once_each_at_seven_three_and_one_day() {
    let day = URGENT_SECONDS;
    let expiry = 30 * day;
    let times = [
        expiry - 7 * day - 10,
        expiry - 7 * day,
        expiry - 7 * day + 60,
        expiry - 3 * day,
        expiry - 3 * day + 60,
        expiry - day,
        expiry - day + 60,
        expiry - 60,
    ];
    let (fired, next) = credit_leads(&[7, 3, 1], expiry, &times);
    assert_eq!(fired, [times[1], times[3], times[5]]);
    assert_eq!(next[0], times[1]);
}

#[test]
fn credit_first_seen_inside_two_leads_fires_only_the_nearest_and_never_the_wider_one() {
    let day = URGENT_SECONDS;
    let expiry = 30 * day;
    let times = [expiry - 2 * day, expiry - day - 60, expiry - day + 60];
    let (fired, _) = credit_leads(&[7, 3, 1], expiry, &times);
    assert_eq!(fired, [times[0], times[2]]);
}

fn legacy_credit_history(label: &str, expiry: i64, pending: bool) -> (tempfile::TempDir, Context, Notifier) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notifications.json");
    let context = Context::saved(Service::Claude, Uuid::new_v4(), "Fixture".into());
    let key = reminder_key(&context, label, "credit", expiry);
    let mut records = Records::default();
    records.seen.insert(key.clone(), expiry);
    if pending {
        records.pending.insert(
            key,
            Pending {
                event: Event { context: context.clone(), kind: Kind::Credit { expiry, urgent: true } },
                attempts: 1,
                next: 0,
                end: expiry,
                reminder: true,
            },
        );
    }
    std::fs::write(&path, serde_json::to_vec(&records).unwrap()).unwrap();
    let notifier = Notifier::load(path);
    (dir, context, notifier)
}

fn run_credit(notifier: &mut Notifier, context: &Context, expiry: i64, now: i64) -> usize {
    let ids = HashSet::from([context.id.clone()]);
    let credits = [CreditReminder { context: context.clone(), id: "credit".into(), expiry }];
    let mut fired = 0;
    notifier.tick(now, &credits, &[], &ids, |_| {
        fired += 1;
        true
    });
    fired
}

#[test]
fn upgrade_with_delivered_legacy_alerts_does_not_deliver_again() {
    let day = URGENT_SECONDS;
    let expiry = 30 * day;
    let (_dir, context, mut urgent) = legacy_credit_history("creditUrgent", expiry, false);
    assert_eq!(run_credit(&mut urgent, &context, expiry, expiry - 60), 0);
    let (_dir, context, mut early) = legacy_credit_history("creditEarly", expiry, false);
    assert_eq!(run_credit(&mut early, &context, expiry, expiry - 5 * day), 0);
    assert_eq!(run_credit(&mut early, &context, expiry, expiry - 2 * day), 0);
}

#[test]
fn upgrade_with_an_undelivered_early_alert_sends_the_due_leads() {
    let day = URGENT_SECONDS;
    let expiry = 30 * day;
    let (_dir, context, mut notifier) = legacy_credit_history("creditEarly", expiry, true);
    assert_eq!(run_credit(&mut notifier, &context, expiry, expiry - 5 * day), 1);
    assert_eq!(run_credit(&mut notifier, &context, expiry, expiry - 5 * day + 60), 0);
    assert_eq!(run_credit(&mut notifier, &context, expiry, expiry - 2 * day), 1);
}

#[test]
fn upgrade_with_legacy_pending_retry_delivers_once() {
    let expiry = 30 * URGENT_SECONDS;
    let (_dir, context, mut notifier) = legacy_credit_history("creditUrgent", expiry, true);
    assert_eq!(run_credit(&mut notifier, &context, expiry, expiry - 60), 1);
    assert_eq!(run_credit(&mut notifier, &context, expiry, expiry - 30), 0);
}

#[test]
fn empty_leads_send_nothing() {
    let day = URGENT_SECONDS;
    let (fired, _) = credit_leads(&[], 10 * day, &[0, 5 * day, 10 * day - 60]);
    assert!(fired.is_empty());
}

#[test]
fn failed_delivery_has_bounded_retries_and_deleted_reminders_are_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notifications.json");
    let context = Context::saved(Service::Codex, Uuid::new_v4(), "Fixture".into());
    let mut notifier = Notifier::load(path.clone());
    let ids = HashSet::from([context.id.clone()]);
    let credits = [CreditReminder {
        context,
        id: "fixture".into(),
        expiry: 3000,
    }];
    let mut sends = 0;
    let mut tick = |notifier: &mut Notifier, now, input: &[CreditReminder]| {
        notifier.tick(now, input, &[], &ids, |_| {
            sends += 1;
            false
        });
    };
    tick(&mut notifier, 100, &credits);
    tick(&mut notifier, 159, &credits);
    let mut notifier = Notifier::load(path);
    tick(&mut notifier, 160, &credits);
    tick(&mut notifier, 460, &credits);
    tick(&mut notifier, 900, &credits);
    assert_eq!(sends, 3);

    let path = dir.path().join("deleted.json");
    let mut notifier = Notifier::load(path);
    notifier.tick(100, &credits, &[], &ids, |_| false);
    notifier.tick(160, &[], &[], &ids, |_| {
        panic!("deleted credit notification")
    });
}

#[test]
fn pending_health_events_wait_for_current_observations_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notifications.json");
    let id = Uuid::new_v4();
    let settings = SettingsView::default();
    let mut notifier = Notifier::load(path.clone());
    notifier.observe(
        &snapshot(100, vec![account(Service::Codex, id, 100, Health::NeedsLogin, QuotaState::Unknown)]),
        Service::Codex, &settings, 100,
    );
    let ids = HashSet::from([Context::saved(Service::Codex, id, "Fixture".into()).id]);
    let mut sent = 0;
    notifier.tick(100, &[], &[], &ids, |_| { sent += 1; false });
    assert_eq!(sent, 1);
    let mut notifier = Notifier::load(path);
    notifier.tick(160, &[], &[], &ids, |_| panic!("unverified sign-in reminder"));
    notifier.observe(&snapshot(160, vec![]), Service::Codex, &settings, 160);
    notifier.tick(160, &[], &[], &HashSet::new(), |_| panic!("removed account notification"));
    notifier.observe(
        &snapshot(161, vec![account(Service::Codex, id, 161, Health::Fresh, QuotaState::Usable)]),
        Service::Codex, &settings, 161,
    );
    notifier.tick(161, &[], &[], &ids, |_| panic!("account has already signed in"));
}

#[test]
fn all_notification_text_and_plural_forms_are_localized() {
    let context = Context::saved(Service::Codex, Uuid::new_v4(), "Fixture".into());
    let messages = [
        Kind::Approaching {
            window: "weekly:fixture-model".into(),
            used: 88.0,
            reset: None,
        },
        Kind::AutoSwitch,
        Kind::Usable,
        Kind::SignIn,
        Kind::Credit {
            expiry: 7_200,
            urgent: true,
        },
        Kind::Credit {
            expiry: 5 * URGENT_SECONDS,
            urgent: false,
        },
        Kind::Weekly {
            reset: 1000,
            unused: 55.0,
        },
        Kind::NoTarget {
            name: Some("Spare".into()),
            free_at: Some(3_600),
        },
    ];
    for (lang, hours, days) in [
        (Lang::En, "2 hours", "5 days"),
        (Lang::Uk, "2 години", "5 днів"),
        (Lang::Ru, "2 часа", "5 дней"),
    ] {
        let rendered: Vec<_> = messages
            .iter()
            .cloned()
            .map(|kind| {
                notification(
                    lang,
                    &Event {
                        context: context.clone(),
                        kind,
                    },
                    0,
                )
            })
            .collect();
        assert!(
            rendered
                .iter()
                .all(|(title, body)| !title.is_empty() && body.contains("Codex · Fixture"))
        );
        assert!(rendered[0].1.contains("fixture-model"));
        assert!(rendered[4].1.contains(hours) && rendered[4].1.contains(&local(7200)));
        assert!(rendered[5].1.contains(days));
        assert!(rendered[6].1.contains("55%"));
        assert!(rendered[7].1.contains("Spare") && rendered[7].1.contains(&local(3600)));
    }
}

#[test]
fn no_target_is_sent_once_per_episode_and_again_after_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let mut notifier = Notifier::load(dir.path().join("notifications.json"));
    let ids = HashSet::new();
    let settings = SettingsView::default();
    let id = Uuid::new_v4();
    let context = Context::saved(Service::Claude, id, "Active".into());
    let sent = std::cell::Cell::new(0);
    let stall = |notifier: &mut Notifier, now: i64, settings: &SettingsView| {
        notifier.no_target(context.clone(), Some(("Spare".into(), now + 600)), settings, now);
        notifier.tick(now, &[], &[], &ids, |event| {
            if matches!(event.kind, Kind::NoTarget { .. }) {
                sent.set(sent.get() + 1);
            }
            true
        });
    };
    let mut paused = settings.clone();
    paused.paused.limit_notifications = true;
    stall(&mut notifier, 100, &paused);
    stall(&mut notifier, 101, &settings);
    stall(&mut notifier, 102, &settings);
    stall(&mut notifier, 103, &settings);
    let usable = snapshot(110, vec![account(Service::Claude, id, 110, Health::Fresh, QuotaState::Usable)]);
    notifier.observe(&usable, Service::Claude, &settings, 110);
    stall(&mut notifier, 120, &settings);
    stall(&mut notifier, 121, &settings);
    assert_eq!(sent.get(), 2);
    let switch = |service| AutoSwitch {
        id: Uuid::new_v4(),
        target: crate::automation::decision::Target { service, account_id: Uuid::new_v4(), key: "other".into() },
        at: 130,
    };
    notifier.switched(&switch(Service::Codex), Context::saved(Service::Codex, Uuid::new_v4(), "Codex".into()));
    stall(&mut notifier, 131, &settings);
    assert_eq!(sent.get(), 2, "a Codex switch does not end a Claude episode");
    notifier.switched(&switch(Service::Claude), Context::saved(Service::Claude, Uuid::new_v4(), "Other".into()));
    stall(&mut notifier, 141, &settings);
    assert_eq!(sent.get(), 3);
}

#[test]
fn a_failed_no_target_retry_ends_with_its_episode() {
    let dir = tempfile::tempdir().unwrap();
    let mut notifier = Notifier::load(dir.path().join("notifications.json"));
    let ids = HashSet::new();
    let settings = SettingsView::default();
    let id = Uuid::new_v4();
    let context = Context::saved(Service::Claude, id, "Active".into());
    let attempts = std::cell::Cell::new(0);
    let mut tick = |notifier: &mut Notifier, now: i64, delivered: bool| {
        notifier.tick(now, &[], &[], &ids, |event| {
            if matches!(event.kind, Kind::NoTarget { .. }) {
                attempts.set(attempts.get() + 1);
            }
            delivered
        });
    };
    notifier.no_target(context.clone(), None, &settings, 100);
    tick(&mut notifier, 100, false);
    let usable = snapshot(110, vec![account(Service::Claude, id, 110, Health::Fresh, QuotaState::Usable)]);
    notifier.observe(&usable, Service::Claude, &settings, 110);
    notifier.no_target(context, None, &settings, 120);
    tick(&mut notifier, 120, true);
    tick(&mut notifier, 400, true);
    assert_eq!(attempts.get(), 2);
}

#[test]
fn an_automatic_switch_ends_the_episode_of_an_unsaved_live_account() {
    let dir = tempfile::tempdir().unwrap();
    let mut notifier = Notifier::load(dir.path().join("notifications.json"));
    let ids = HashSet::new();
    let settings = SettingsView::default();
    let live = Context {
        id: serde_json::to_string(&("Claude", "account", "organization")).unwrap(),
        service: Service::Claude,
        label: "Live".into(),
    };
    let sent = std::cell::Cell::new(0);
    let stall = |notifier: &mut Notifier, now: i64| {
        notifier.no_target(live.clone(), None, &settings, now);
        notifier.tick(now, &[], &[], &ids, |event| {
            if matches!(event.kind, Kind::NoTarget { .. }) {
                sent.set(sent.get() + 1);
            }
            true
        });
    };
    stall(&mut notifier, 100);
    stall(&mut notifier, 101);
    let switch = AutoSwitch {
        id: Uuid::new_v4(),
        target: crate::automation::decision::Target { service: Service::Claude, account_id: Uuid::new_v4(), key: "other".into() },
        at: 110,
    };
    notifier.switched(&switch, Context::saved(Service::Claude, Uuid::new_v4(), "Other".into()));
    stall(&mut notifier, 120);
    assert_eq!(sent.get(), 2);
}

#[test]
fn only_codex_auto_switch_notifications_explain_restarting_sessions_and_subagents() {
    let id = Uuid::new_v4();
    for (lang, restart_text) in [
        (Lang::En, "Running Codex sessions and subagents still use the previous account. Restart them to use the new account."),
        (Lang::Uk, "Запущені сеанси Codex і субагенти досі використовують попередній акаунт. Перезапустіть їх, щоб працювати з новим акаунтом."),
        (Lang::Ru, "Запущенные сеансы Codex и субагенты продолжают работать в прежнем аккаунте. Перезапустите их, чтобы использовать новый аккаунт."),
    ] {
        let render = |service| notification(lang, &Event {
            context: Context::saved(service, id, "Fixture".into()),
            kind: Kind::AutoSwitch,
        }, 0).1;
        assert_eq!(render(Service::Codex), format!("Codex · Fixture\n{restart_text}"));
        assert_eq!(render(Service::Claude), "Claude Code · Fixture");
    }
}

#[test]
fn only_counted_rows_can_invalidate_a_fresh_snapshot_at_their_reset() {
    use crate::automation::{observation::fresh, settings::Policy};
    let mut account = account(Service::Claude, Uuid::nil(), 100, Health::Fresh, QuotaState::Usable);
    let windows = &mut account.provider.as_mut().unwrap().usage.as_mut().unwrap().windows;
    windows[0].resets_at = Some(500_000);
    windows.push(UsageWindow { kind: "weekly:Idle".into(), used_percent: None, resets_at: Some(120), active: Some(false) });
    assert!(fresh(&account, 100, 130, &Policy::default()));
    account.provider.as_mut().unwrap().usage.as_mut().unwrap().windows[2].active = None;
    assert!(fresh(&account, 100, 130, &Policy::default()), "an unmeasured row without the flag has no value to expire");
    account.provider.as_mut().unwrap().usage.as_mut().unwrap().windows[1].resets_at = Some(120);
    assert!(!fresh(&account, 100, 130, &Policy::default()));
}

#[test]
fn unmeasured_rows_do_not_crowd_measured_rows_out_of_warnings() {
    let now = 1_000;
    let mut account = account(Service::Claude, Uuid::new_v4(), now, Health::Fresh, QuotaState::Usable);
    let usage = account.provider.as_mut().unwrap().usage.as_mut().unwrap();
    let mut windows: Vec<_> = (0..128).map(|i| UsageWindow { kind: format!("a{i:03}"), used_percent: None, resets_at: None, active: Some(false) }).collect();
    windows.push(UsageWindow { kind: "weekly".into(), used_percent: Some(95.0), resets_at: Some(500_000), active: Some(true) });
    usage.windows = windows;
    let dir = tempfile::tempdir().unwrap();
    let mut notifier = Notifier::load(dir.path().join("notifications.json"));
    notifier.observe(&snapshot(now, vec![account]), Service::Claude, &SettingsView::default(), now);
    let mut approaching = false;
    notifier.tick(now, &[], &[], &HashSet::new(), |event| {
        approaching |= matches!(&event.kind, Kind::Approaching { window, .. } if window == "weekly");
        true
    });
    assert!(approaching);
}

#[test]
fn queued_recovery_behind_another_update_ends_the_episode_before_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut notifier = Notifier::load(dir.path().join("notifications.json"));
    let ids = HashSet::new();
    let settings = SettingsView::default();
    let id = Uuid::new_v4();
    notifier.no_target(Context::saved(Service::Claude, id, "Active".into()), None, &settings, 100);
    notifier.tick(100, &[], &[], &ids, |_| false);
    let (sender, mut updates) = tokio::sync::mpsc::unbounded_channel();
    let usable = snapshot(110, vec![account(Service::Claude, id, 110, Health::Fresh, QuotaState::Usable)]);
    sender.send(Update::Observation(Service::Claude, usable)).ok();
    notifier.drain(Update::Recheck, &mut updates, |_| settings.clone(), || 110);
    let mut sent = 0;
    notifier.tick(400, &[], &[], &ids, |event| {
        sent += usize::from(matches!(event.kind, Kind::NoTarget { .. }));
        true
    });
    assert_eq!(sent, 0);
}
