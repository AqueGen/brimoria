use super::*;

#[test]
fn only_codex_switch_previews_list_external_session_checks() {
    for service in [Service::Claude, Service::Codex] {
        let snapshot = snapshot(service, vec![
            account(service, "active", 1, true, 100.0, None),
            account(service, "target", 2, false, 2.0, None),
        ]);
        let preview = preview(&Input {
            service,
            snapshot: &snapshot,
            settings: &SettingsView::default(),
            engine: &EngineState::default(),
            now: NOW,
            mode: Mode::Automatic,
        });
        assert!(matches!(preview.decision, Decision::Switch { .. }));
        assert_eq!(preview.execution_checks.contains(&ExecutionCheck::ExternalSessions), service == Service::Codex);
    }
}
use crate::domain::CreditSource;
use crate::automation::observation::{Attempt, Owner, ServiceObservation};
use crate::automation::settings::{AccountChoice, GeneralWindows, Policy};
use crate::claude::usage::{Usage, UsageWindow};
use crate::domain::ResetCredit;
use crate::poller::ProviderMetadata;

const NOW: i64 = 200;

fn window(kind: &str, used: Option<f64>, resets_at: Option<i64>) -> UsageWindow {
    UsageWindow {
        kind: kind.into(),
        active: Some(true),
        used_percent: used,
        resets_at,
    }
}

fn account(
    service: Service,
    key: &str,
    id: u128,
    active: bool,
    used: f64,
    weekly: Option<i64>,
) -> AccountView {
    let mut windows = vec![window("5h", Some(used), None)];
    if let Some(reset) = weekly {
        windows.push(window("weekly", Some(used), Some(reset)));
    }
    AccountView {
        service,
        key: key.into(),
        email: String::new(),
        plan: String::new(),
        active,
        saved: true,
        disabled: false,
        windows: vec![],
        credits: vec![],
        blocked: false,
        headroom: 0.0,
        free_at: None,
        error: None,
        updated_at: NOW,
        provider: Some(ProviderMetadata {
            id: Some(Uuid::from_u128(id).to_string()),
            alias: Some(format!("alias-{}", 10 - id)),
            identity: None,
            health: Health::Fresh,
            request: None,
            refresh: None,
            usage: Some(Usage {
                windows,
                usage_allowed: (service == Service::Codex).then_some(true),
            }),
            quota_state: QuotaState::Unknown,
            verified: true,
            quota_observed: true,
            available_credit_count: None,
            credits_associated: false,
            fresh_for: 0,
        }),
    }
}

fn snapshot(service: Service, accounts: Vec<AccountView>) -> Snapshot {
    Snapshot {
        accounts,
        taken_at: 900,
        observations: vec![ServiceObservation {
            service,
            generation: 7,
            settings_revision: 0,
            observed_at: NOW,
            ownership: Ownership::Verified,
            owner: Some(Owner::LegacyCodex("fixture".into())),
            consecutive_failures: 0,
            attempt: Attempt::QuotaRead,
        }],
    }
}

fn usage(account: &mut AccountView) -> &mut Usage {
    account.provider.as_mut().unwrap().usage.as_mut().unwrap()
}

fn target(result: Decision) -> Option<String> {
    match result {
        Decision::Switch { target, .. } => Some(target.key),
        _ => None,
    }
}

fn auto(
    service: Service,
    snapshot: &Snapshot,
    settings: &SettingsView,
    engine: &EngineState,
) -> Decision {
    decide(&Input {
        service,
        snapshot,
        settings,
        engine,
        now: NOW,
        mode: Mode::Automatic,
    })
}

fn choose(
    snapshot: &Snapshot,
    strategy: ManualStrategy,
    settings: &SettingsView,
    models: Option<&ModelSelection>,
) -> Decision {
    decide(&Input {
        service: snapshot.observations[0].service,
        snapshot,
        settings,
        engine: &EngineState::default(),
        now: NOW,
        mode: Mode::Manual { strategy, models },
    })
}

#[test]
fn configured_positions_drive_rotation_without_changing_quota_ranking() {
    for service in [Service::Codex, Service::Claude] {
        let snapshot = snapshot(service, vec![
            account(service, "active", 1, true, 100.0, Some(1_000)),
            account(service, "alphabetical winner", 2, false, 10.0, Some(1_000)),
            account(service, "saved next", 3, false, 10.0, Some(1_000)),
        ]);
        let settings = SettingsView::default();
        let engine = EngineState::default();
        let positions = [(1, Uuid::from_u128(2)), (2, Uuid::from_u128(1)), (5, Uuid::from_u128(3))].into();
        let choose = |strategy| target(decide_ordered(&Input {
            service, snapshot: &snapshot, settings: &settings, engine: &engine, now: NOW,
            mode: Mode::Manual { strategy, models: None },
        }, Some(&positions))).unwrap();
        assert_eq!(choose(ManualStrategy::Next), "saved next");
        assert_eq!(choose(ManualStrategy::NextAvailable), "saved next");
        assert_eq!(choose(ManualStrategy::Best), "alphabetical winner");
        assert_eq!(choose(ManualStrategy::ConsumeFirst), "alphabetical winner");
    }
}

#[test]
fn eligibility_uses_binding_window_precedence_and_measured_general_headroom() {
    let policy = Policy {
        base_threshold: 90.0,
        weekly_fallback: Some(80.0),
        five_hour_threshold: Some(40.0),
        weekly_threshold: Some(75.0),
        model_thresholds: [("fable".into(), 55.0)].into(),
        ..Policy::default()
    };
    let quota = |windows, allowed, models: &ModelSelection| {
        observation::assess(
            Service::Codex,
            &Usage {
                windows,
                usage_allowed: allowed,
            },
            &policy,
            models,
            NOW,
        )
    };
    let missing = quota(
        vec![window("5h", Some(15.0), None)],
        Some(true),
        &ModelSelection::All,
    );
    assert_eq!(
        (missing.state, missing.headroom),
        (QuotaState::Usable, Some(85.0))
    );
    let unknown = quota(
        vec![
            window("5h", Some(15.0), None),
            window("weekly", None, Some(NOW + 20)),
        ],
        Some(true),
        &ModelSelection::All,
    );
    assert_eq!(
        (unknown.state, unknown.headroom),
        (QuotaState::Unknown, None)
    );
    let cases = [
        ("5h", 40.0, ModelSelection::None, 40.0),
        ("weekly", 75.0, ModelSelection::None, 75.0),
        ("weekly:FABLE", 55.0, ModelSelection::None, 55.0),
        (
            "weekly:Sonnet",
            80.0,
            ModelSelection::Named("Sonnet".into()),
            80.0,
        ),
        ("5h:Sonnet", 80.0, ModelSelection::All, 80.0),
    ];
    for (kind, used, selection, threshold) in cases {
        let result = quota(
            vec![
                window("5h", Some(15.0), None),
                window(kind, Some(used), None),
            ],
            Some(true),
            &selection,
        );
        assert_eq!(result.state, QuotaState::Blocked);
        assert_eq!(
            result.gate,
            Some(QuotaGate::Window {
                kind: kind.into(),
                threshold,
                used
            })
        );
    }
    let mut nullable = window("weekly:Sonnet", Some(9.0), None);
    nullable.used_percent = None;
    let result = quota(
        vec![window("5h", Some(10.0), None), nullable.clone()],
        Some(true),
        &ModelSelection::All,
    );
    assert_eq!(result.state, QuotaState::Unknown);
    nullable.used_percent = Some(9.0);
    nullable.active = Some(false);
    let result = quota(
        vec![window("5h", Some(10.0), None), k_weekly(55.0), nullable],
        Some(true),
        &ModelSelection::All,
    );
    assert_eq!(result.headroom, Some(45.0));
    assert_eq!(
        quota(vec![], Some(false), &ModelSelection::None).gate,
        Some(QuotaGate::ProviderDenial)
    );
    assert_eq!(
        quota(
            vec![window("5h", Some(0.0), None)],
            None,
            &ModelSelection::None
        )
        .state,
        QuotaState::Unknown
    );

    let mut policy = policy;
    policy.windows = GeneralWindows::FiveHour;
    let usage = Usage {
        windows: vec![window("5h", Some(5.0), None), k_weekly(96.0)],
        usage_allowed: None,
    };
    let assessed =
        observation::assess(Service::Claude, &usage, &policy, &ModelSelection::None, NOW);
    assert_eq!(
        (assessed.state, assessed.headroom),
        (QuotaState::Usable, Some(4.0))
    );
}

fn k_weekly(used: f64) -> UsageWindow {
    window("weekly", Some(used), Some(NOW + 60))
}

#[test]
fn free_at_is_the_latest_reset_of_the_blocking_windows() {
    let policy = Policy { base_threshold: 90.0, ..Policy::default() };
    let free_at = |windows, allowed, models: &ModelSelection| {
        let quota = observation::assess(
            Service::Claude,
            &Usage { windows, usage_allowed: allowed },
            &policy,
            models,
            NOW,
        );
        (quota.state, quota.free_at)
    };
    let all = ModelSelection::All;
    let blocked = QuotaState::Blocked;
    assert_eq!(
        free_at(vec![window("5h", Some(95.0), Some(NOW + 100))], Some(true), &all),
        (blocked, Some(NOW + 100))
    );
    assert_eq!(
        free_at(
            vec![window("5h", Some(95.0), Some(NOW + 100)), window("weekly", Some(91.0), Some(NOW + 900))],
            Some(true),
            &all
        ),
        (blocked, Some(NOW + 900))
    );
    assert_eq!(
        free_at(
            vec![window("5h", Some(95.0), Some(NOW + 100)), window("weekly", Some(10.0), Some(NOW + 900))],
            Some(true),
            &all
        ),
        (blocked, Some(NOW + 100))
    );
    assert_eq!(
        free_at(
            vec![window("5h", Some(10.0), Some(NOW + 100)), window("weekly:Sonnet", Some(95.0), Some(NOW + 700))],
            Some(true),
            &all
        ),
        (blocked, Some(NOW + 700))
    );
    assert_eq!(
        free_at(
            vec![window("5h", Some(10.0), Some(NOW + 100)), window("weekly:Sonnet", Some(95.0), Some(NOW + 700))],
            Some(true),
            &ModelSelection::None
        ),
        (QuotaState::Usable, None)
    );
    assert_eq!(
        free_at(vec![window("5h", Some(95.0), None)], Some(true), &all),
        (blocked, None)
    );
    assert_eq!(free_at(vec![], Some(false), &all), (QuotaState::Exhausted, None));
    assert_eq!(
        free_at(vec![window("5h", Some(100.0), Some(NOW + 300))], Some(false), &all),
        (QuotaState::Exhausted, Some(NOW + 300))
    );
    assert_eq!(
        free_at(vec![window("5h", Some(10.0), Some(NOW + 300))], Some(false), &all),
        (QuotaState::Exhausted, None)
    );
}

#[test]
fn rotation_wraps_in_saved_key_order_and_quota_aware_actions_use_a_one_shot_model() {
    let service = Service::Codex;
    let z = account(service, "z", 1, true, 90.0, None);
    let mut a = account(service, "a", 2, false, 99.0, None);
    let mut b = account(service, "b", 3, false, 10.0, None);
    let mut c = account(service, "c", 4, false, 0.0, None);
    let mut d = account(service, "d", 5, false, 1.0, None);
    a.provider.as_mut().unwrap().quota_observed = false;
    usage(&mut b)
        .windows
        .push(window("weekly:Fable", Some(91.0), None));
    c.disabled = true;
    d.provider.as_mut().unwrap().verified = false;
    let mut snap = snapshot(service, vec![z, b, d, c, a]);
    let settings = SettingsView::default();
    assert_eq!(
        target(choose(&snap, ManualStrategy::Next, &settings, None)).as_deref(),
        Some("a")
    );
    assert_eq!(
        target(choose(
            &snap,
            ManualStrategy::NextAvailable,
            &settings,
            None
        ))
        .as_deref(),
        Some("b")
    );
    let models = ModelSelection::Named("Sonnet, Fable".into());
    assert_eq!(
        choose(
            &snap,
            ManualStrategy::NextAvailable,
            &settings,
            Some(&models)
        ),
        Decision::Stay {
            reason: StayReason::NoEligibleTarget
        }
    );
    assert_eq!(
        target(choose(&snap, ManualStrategy::Best, &settings, None)).as_deref(),
        Some("b")
    );
    snap.observations[0].ownership = Ownership::Unknown;
    assert_eq!(
        choose(&snap, ManualStrategy::Next, &settings, None),
        Decision::Defer {
            detail: Deferral::UnknownOwner
        }
    );
}

#[test]
fn best_and_consume_first_resolve_headroom_reset_and_ties_deterministically() {
    let service = Service::Claude;
    let current = account(service, "m", 1, true, 25.0, Some(NOW + 100));
    let a = account(service, "a", 2, false, 25.0, Some(NOW + 100));
    let b = account(service, "b", 3, false, 48.0, Some(NOW + 50));
    let c = account(service, "c", 4, false, 5.0, Some(NOW));
    let d = account(service, "d", 5, false, 5.0, None);
    let settings = SettingsView::default();
    let mut snap = snapshot(service, vec![current, b, d, c, a]);
    assert_eq!(
        target(choose(&snap, ManualStrategy::Best, &settings, None)).as_deref(),
        Some("c")
    );
    assert_eq!(
        target(choose(&snap, ManualStrategy::ConsumeFirst, &settings, None)).as_deref(),
        Some("b")
    );
    usage(&mut snap.accounts[1]).windows[1].resets_at = Some(NOW + 100);
    assert_eq!(
        choose(&snap, ManualStrategy::ConsumeFirst, &settings, None),
        Decision::Stay {
            reason: StayReason::CurrentWins
        }
    );
    usage(&mut snap.accounts[0]).windows[0].used_percent = Some(5.0);
    usage(&mut snap.accounts[0]).windows[1].used_percent = Some(5.0);
    assert_eq!(
        choose(&snap, ManualStrategy::Best, &settings, None),
        Decision::Stay {
            reason: StayReason::CurrentWins
        }
    );
    for account in &mut snap.accounts {
        for window in &mut usage(account).windows {
            if window.kind == "weekly" {
                window.resets_at = Some(NOW - 1);
            }
        }
    }
    usage(&mut snap.accounts[0]).windows[0].used_percent = Some(25.0);
    assert_eq!(
        target(choose(&snap, ManualStrategy::ConsumeFirst, &settings, None)).as_deref(),
        Some("c")
    );
}

#[test]
fn primary_hysteresis_cooldown_and_failure_rules_apply_to_both_services() {
    for service in [Service::Codex, Service::Claude] {
        let mut snap = snapshot(
            service,
            vec![
                account(service, "live", 1, true, 90.0, None),
                account(service, "primary", 2, false, 80.1, None),
                account(service, "best", 3, false, 5.0, None),
            ],
        );
        let mut settings = SettingsView::default();
        settings.effective.strategy = Strategy::Best;
        settings.effective.primary = Some(AccountChoice {
            service,
            account_id: Uuid::from_u128(2),
        });
        let cooling = EngineState {
            last_verified_activation: Some(NOW - 30),
            ..EngineState::default()
        };
        let idle = EngineState::default();
        assert_eq!(
            auto(service, &snap, &settings, &cooling),
            Decision::Defer {
                detail: Deferral::Cooldown {
                    remaining_seconds: 270
                }
            }
        );
        assert_eq!(
            target(auto(service, &snap, &settings, &idle)).as_deref(),
            Some("best")
        );
        usage(&mut snap.accounts[1]).windows[0].used_percent = Some(80.0);
        assert_eq!(
            target(auto(service, &snap, &settings, &idle)).as_deref(),
            Some("primary")
        );
        usage(&mut snap.accounts[0]).windows[0].used_percent = Some(100.0);
        assert_eq!(
            target(auto(service, &snap, &settings, &cooling)).as_deref(),
            Some("primary")
        );
        snap.accounts[1].disabled = true;
        settings.effective.five_hour_threshold = Some(5.0);
        usage(&mut snap.accounts[2]).windows[0].used_percent = Some(0.0);
        assert_eq!(
            target(auto(service, &snap, &settings, &cooling)).as_deref(),
            Some("best")
        );
        snap.accounts[0].provider.as_mut().unwrap().health = Health::NeedsLogin;
        snap.observations[0].consecutive_failures = 2;
        assert_eq!(
            auto(service, &snap, &settings, &idle),
            Decision::Defer {
                detail: Deferral::ActiveQuotaUnknown
            }
        );
        snap.observations[0].consecutive_failures = 3;
        assert!(matches!(
            auto(service, &snap, &settings, &idle),
            Decision::Switch {
                detail: SwitchReason::ActiveIneligible {
                    departure: Departure::Failures { consecutive: 3, .. }
                },
                ..
            }
        ));
        snap.accounts[0].disabled = true;
        assert!(matches!(
            auto(service, &snap, &settings, &idle),
            Decision::Switch {
                detail: SwitchReason::ActiveIneligible {
                    departure: Departure::ActiveDisabled
                },
                ..
            }
        ));
    }
}

#[test]
fn preview_and_execution_share_a_pure_decision_and_credits_never_change_it() {
    let service = Service::Codex;
    let mut active = account(service, "active", 1, true, 100.0, None);
    active.provider.as_mut().unwrap().credits_associated = true;
    for (id, expires_at, status) in [
        ("over", Some(NOW + 86401), "available"),
        ("today", Some(NOW + 86400), "available"),
        ("now", Some(NOW), "available"),
        ("undated", None, "available"),
        ("spent", Some(NOW + 1), "redeemed"),
    ] {
        active.credits.push(ResetCredit {
            id: id.into(),
            kind: "codexRateLimits".into(),
            granted_at: None,
            expires_at,
            status: status.into(),
            source: CreditSource::Api,
        });
    }
    let snap = snapshot(
        service,
        vec![active, account(service, "target", 2, false, 2.0, None)],
    );
    let mut settings = SettingsView::default();
    let idle = EngineState::default();
    assert_eq!(
        target(auto(service, &snap, &settings, &idle)).as_deref(),
        Some("target")
    );
    let input = Input {
        service,
        snapshot: &snap,
        settings: &settings,
        engine: &idle,
        now: NOW,
        mode: Mode::Automatic,
    };
    let bytes = || serde_json::to_vec(&(&snap, &settings, &idle)).unwrap();
    let before = bytes();
    let execution_decision = decide(&input);
    for _ in 0..4 {
        let preview = preview(&input);
        assert_eq!(preview.decision, execution_decision);
        assert!(
            preview
                .execution_checks
                .contains(&ExecutionCheck::ExternalSessions)
        );
        assert!(matches!(preview.decision, Decision::Switch { .. }));
    }
    assert_eq!(bytes(), before);
    let mut snap = snap;
    usage(&mut snap.accounts[0]).windows[0].used_percent = Some(90.0);
    assert_eq!(
        target(auto(service, &snap, &settings, &idle)).as_deref(),
        Some("target")
    );
    settings.paused.switching = true;
    assert_eq!(
        auto(service, &snap, &settings, &idle),
        Decision::Defer {
            detail: Deferral::SettingsDamaged
        }
    );
}

#[test]
fn preview_cannot_infer_new_quota_from_clock_or_other_service_publication() {
    let service = Service::Codex;
    let s = snapshot(
        service,
        vec![
            account(service, "live", 1, true, 10.0, None),
            account(service, "target", 2, false, 99.0, Some(NOW + 1)),
        ],
    );
    let settings = SettingsView::default();
    let engine = EngineState::default();
    let mut input = Input {
        service,
        snapshot: &s,
        settings: &settings,
        engine: &engine,
        now: NOW + 1,
        mode: Mode::Manual {
            strategy: ManualStrategy::NextAvailable,
            models: None,
        },
    };
    assert_eq!(
        decide(&input),
        Decision::Stay {
            reason: StayReason::NoEligibleTarget
        }
    );
    input.now = NOW + 61;
    assert_eq!(
        decide(&input),
        Decision::Defer {
            detail: Deferral::StaleObservation
        }
    );
}

fn in_order(accounts: Vec<AccountView>, order: &[u128], engine: &EngineState, primary: Option<u128>) -> Decision {
    let snap = snapshot(Service::Codex, accounts);
    let mut settings = SettingsView::default();
    settings.effective.primary = primary.map(|id| AccountChoice { service: Service::Codex, account_id: Uuid::from_u128(id) });
    let positions: crate::account_order::Positions = order.iter().enumerate()
        .map(|(i, id)| (i as u32, Uuid::from_u128(*id))).collect();
    decide_ordered(&Input {
        service: Service::Codex, snapshot: &snap, settings: &settings, engine, now: NOW, mode: Mode::Automatic,
    }, Some(&positions))
}

#[test]
fn in_order_departure_picks_first_eligible_by_position() {
    let accounts = || vec![
        account(Service::Codex, "a", 1, true, 100.0, None),
        account(Service::Codex, "b", 2, false, 1.0, None),
        account(Service::Codex, "c", 3, false, 50.0, None),
    ];
    let idle = EngineState::default();
    assert_eq!(target(in_order(accounts(), &[3, 2, 1], &idle, None)).as_deref(), Some("c"));
    assert_eq!(target(in_order(accounts(), &[2, 3, 1], &idle, None)).as_deref(), Some("b"));
}

#[test]
fn in_order_returns_to_a_higher_eligible_account_and_stays_on_the_highest() {
    let accounts = || vec![
        account(Service::Codex, "a", 1, false, 10.0, None),
        account(Service::Codex, "b", 2, true, 10.0, None),
        account(Service::Codex, "c", 3, false, 10.0, None),
    ];
    let idle = EngineState::default();
    let d = in_order(accounts(), &[1, 3, 2], &idle, None);
    assert!(matches!(d, Decision::Switch { detail: SwitchReason::OrderMove { departure: None }, .. }));
    assert_eq!(target(d).as_deref(), Some("a"));
    assert_eq!(target(in_order(accounts(), &[3, 1, 2], &idle, None)).as_deref(), Some("c"));
    assert_eq!(
        in_order(accounts(), &[2, 1, 3], &idle, None),
        Decision::Stay { reason: StayReason::ActiveUsable }
    );
    let mut busy = accounts();
    busy[0].disabled = true;
    assert_eq!(target(in_order(busy, &[1, 3, 2], &idle, None)).as_deref(), Some("c"));
}

#[test]
fn in_order_return_waits_for_cooldown_and_ignores_primary() {
    let accounts = || vec![
        account(Service::Codex, "a", 1, false, 10.0, None),
        account(Service::Codex, "b", 2, true, 10.0, None),
        account(Service::Codex, "c", 3, false, 10.0, None),
    ];
    let cooling = EngineState { last_verified_activation: Some(NOW - 30), ..EngineState::default() };
    assert_eq!(
        in_order(accounts(), &[1, 3, 2], &cooling, None),
        Decision::Defer { detail: Deferral::Cooldown { remaining_seconds: 270 } }
    );
    let idle = EngineState::default();
    assert_eq!(
        in_order(accounts(), &[2, 1, 3], &idle, Some(3)),
        Decision::Stay { reason: StayReason::ActiveUsable }
    );
    assert_eq!(target(in_order(accounts(), &[1, 3, 2], &idle, Some(3))).as_deref(), Some("a"));
}

#[test]
fn next_target_names_the_departure_target_without_a_departure() {
    let accounts = || vec![
        account(Service::Codex, "a", 1, true, 10.0, None),
        account(Service::Codex, "b", 2, false, 60.0, None),
        account(Service::Codex, "c", 3, false, 5.0, None),
        account(Service::Codex, "full", 4, false, 100.0, None),
    ];
    let snap = snapshot(Service::Codex, accounts());
    let mut settings = SettingsView::default();
    let positions: crate::account_order::Positions = [4u128, 2, 3, 1].iter().enumerate()
        .map(|(i, id)| (i as u32, Uuid::from_u128(*id))).collect();
    let next = |settings: &SettingsView| next_target(&Input {
        service: Service::Codex, snapshot: &snap, settings, engine: &EngineState::default(), now: NOW, mode: Mode::Automatic,
    }, Some(&positions)).map(|t| t.key);
    settings.effective.strategy = Strategy::InOrder;
    assert_eq!(next(&settings).as_deref(), Some("b"));
    settings.effective.strategy = Strategy::Best;
    assert_eq!(next(&settings).as_deref(), Some("c"));
    settings.effective.primary = Some(AccountChoice { service: Service::Codex, account_id: Uuid::from_u128(2) });
    assert_eq!(next(&settings).as_deref(), Some("b"));
    let lone = snapshot(Service::Codex, vec![account(Service::Codex, "a", 1, true, 10.0, None)]);
    assert_eq!(next_target(&Input {
        service: Service::Codex, snapshot: &lone, settings: &settings, engine: &EngineState::default(), now: NOW, mode: Mode::Automatic,
    }, None), None);
}

#[test]
fn next_target_waits_for_an_observation_of_the_current_settings() {
    let snap = snapshot(Service::Codex, vec![
        account(Service::Codex, "a", 1, true, 10.0, None),
        account(Service::Codex, "b", 2, false, 5.0, None),
    ]);
    let mut settings = SettingsView::default();
    settings.policy_revision = 1;
    assert_eq!(next_target(&Input {
        service: Service::Codex, snapshot: &snap, settings: &settings, engine: &EngineState::default(), now: NOW, mode: Mode::Automatic,
    }, None), None);
}

#[test]
fn a_claude_reading_past_its_read_interval_is_stale_at_decision_and_commit_time() {
    let service = Service::Claude;
    let mut active = account(service, "active", 1, true, 100.0, None);
    active.updated_at = 555;
    active.provider.as_mut().unwrap().fresh_for = 180;
    let mut inactive = account(service, "target", 2, false, 2.0, None);
    inactive.updated_at = 100;
    inactive.provider.as_mut().unwrap().fresh_for = 600;
    let mut snap = snapshot(service, vec![active, inactive]);
    snap.observations[0].observed_at = 690;
    let settings = SettingsView::default();
    let engine = EngineState::default();
    let at = |now| decide_ordered(&Input { service, snapshot: &snap, settings: &settings, engine: &engine, now, mode: Mode::Automatic }, None);
    let expected = at(690);
    assert_eq!(target(expected.clone()).as_deref(), Some("target"));
    assert_ne!(at(705), expected, "the commit-time recheck at 705 sees a 605 s old inactive reading as stale");
    assert!(target(at(705)).is_none());
    assert!(observation::fresh(&snap.accounts[0], 690, 705, &settings.effective), "a 150 s old active reading still decides");
}
