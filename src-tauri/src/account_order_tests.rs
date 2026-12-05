#[test]
fn positions_swap_move_insert_reset_and_reopen_without_touching_slots() {
    let t = tempfile::tempdir().unwrap();
    let store = Store::new(t.path().join("accounts"));
    let fixture = t.path().join("fixture");
    std::fs::write(&fixture, b"{}").unwrap();
    let path_a = store.save_codex("a", &fixture).unwrap();
    let path_b = store.save_codex("b", &fixture).unwrap();
    store.set_disabled(Service::Codex, "b", true).unwrap();
    let a = store.metadata(Service::Codex, "a").unwrap().id;
    let b = store.metadata(Service::Codex, "b").unwrap().id;
    let order = AccountOrder::load(&store);
    let first = order.view();
    assert_eq!(first.codex.get(&1), Some(&a));
    let moved = order
        .edit(
            &store,
            first.revision,
            Edit::Slot {
                service: Service::Codex,
                id: a,
                position: 4,
            },
        )
        .unwrap();
    assert_eq!(moved.codex.get(&4), Some(&a));
    assert!(
        order
            .edit(
                &store,
                first.revision,
                Edit::ResetAccounts {
                    service: Service::Codex
                }
            )
            .is_err()
    );
    let swapped = order
        .edit(
            &store,
            moved.revision,
            Edit::Slot {
                service: Service::Codex,
                id: b,
                position: 4,
            },
        )
        .unwrap();
    assert_eq!(swapped.codex.get(&2), Some(&a));
    assert_eq!(swapped.codex.get(&4), Some(&b));
    store
        .set_alias(Service::Codex, "a", Some("Fixture"))
        .unwrap();
    let order = AccountOrder::load(&store);
    assert_eq!(order.view().codex, swapped.codex);
    assert!(std::fs::read(path_a.join("auth.json")).unwrap() == b"{}");
    assert!(std::fs::read(path_b.join("auth.json")).unwrap() == b"{}");
    assert!(
        store
            .find_saved(Service::Codex, b)
            .unwrap()
            .unwrap()
            .disabled
    );
}

#[test]
fn enrollment_inserts_and_removal_leaves_other_positions_intact() {
    let t = tempfile::tempdir().unwrap();
    let store = Store::new(t.path().join("accounts"));
    let fixture = t.path().join("synthetic");
    std::fs::write(&fixture, b"{}").unwrap();
    for name in ["a", "b"] {
        store.save_codex(name, &fixture).unwrap();
    }
    let a = store.metadata(Service::Codex, "a").unwrap().id;
    let b = store.metadata(Service::Codex, "b").unwrap().id;
    let order = AccountOrder::load(&store);
    let initial = order.view();
    let position = Placement {
        revision: initial.revision,
        position: 1,
    };
    order.validate_placement(Service::Codex, position).unwrap();
    store.save_codex("c", &fixture).unwrap();
    let c = store.metadata(Service::Codex, "c").unwrap().id;
    let inserted = order
        .enrolled(&store, Service::Codex, Some((c, position)))
        .unwrap();
    assert_eq!(inserted.codex, [(1, c), (2, a), (3, b)].into());
    assert_eq!(
        order.validate_placement(Service::Codex, position),
        Err(OrderIssue::Stale)
    );
    let relative = order
        .edit(
            &store,
            inserted.revision,
            Edit::Move {
                service: Service::Codex,
                id: c,
                anchor: b,
                after: true,
            },
        )
        .unwrap();
    assert_eq!(relative.codex, [(1, a), (2, b), (3, c)].into());
    store.remove(Service::Codex, "b").unwrap();
    let without_b = order.removed(Service::Codex, b).unwrap();
    assert_eq!(without_b.codex, [(1, a), (3, c)].into());
    let reset = order
        .edit(
            &store,
            without_b.revision,
            Edit::ResetAccounts {
                service: Service::Codex,
            },
        )
        .unwrap();
    assert_eq!(reset.codex, [(1, a), (2, c)].into());
}

#[test]
fn an_unreadable_inventory_preserves_positions_and_maximum_manual_slot_allows_append() {
    let t = tempfile::tempdir().unwrap();
    let store = Store::new(t.path().join("accounts"));
    let synthetic = t.path().join("synthetic");
    std::fs::write(&synthetic, b"{}").unwrap();
    store.save_codex("first", &synthetic).unwrap();
    let a = store.metadata(Service::Codex, "first").unwrap().id;
    let order = AccountOrder::load(&store);
    let moved = order
        .edit(
            &store,
            order.view().revision,
            Edit::Slot {
                service: Service::Codex,
                id: a,
                position: MAX_SLOT,
            },
        )
        .unwrap();
    let codex = store.root.join("codex");
    let parked = store.root.join("temporary-codex-fixture");
    std::fs::rename(&codex, &parked).unwrap();
    std::fs::write(&codex, b"unavailable synthetic directory").unwrap();
    let unavailable = AccountOrder::load(&store).view();
    assert_eq!(unavailable.codex, moved.codex);
    assert_eq!(unavailable.issue, Some(OrderIssue::InventoryUnavailable));
    std::fs::remove_file(&codex).unwrap();
    std::fs::rename(&parked, &codex).unwrap();
    store.save_codex("second", &synthetic).unwrap();
    let b = store.metadata(Service::Codex, "second").unwrap().id;
    let ordered = order.enrolled(&store, Service::Codex, None).unwrap();
    assert_eq!(ordered.codex, [(MAX_SLOT, a), (MAX_SLOT + 1, b)].into());
    assert_eq!(AccountOrder::load(&store).view().codex, ordered.codex);
}
