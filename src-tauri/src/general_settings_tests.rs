use super::*;
use serde_json::json;

#[test]
fn partial_settings_keep_unknown_data_and_reset_independently() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("general.json");
    std::fs::write(&path, br#"{"version":1,"theme":"light","maskIdentities":true,"language":17,"future":{"kept":true}}"#).unwrap();
    let settings = GeneralSettings::load(path.clone());
    let initial = settings.view();
    assert_eq!(initial.effective.theme, Theme::Light);
    assert!(initial.effective.mask_identities);
    assert_eq!(initial.effective.language, Language::System);
    assert_eq!(initial.diagnostics.len(), 2);
    settings.edit(initial.revision, "theme", None).unwrap();
    assert_eq!(settings.view().effective.theme, Theme::Dark);
    assert!(settings.view().effective.mask_identities);
    let disk: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(disk["future"], json!({"kept":true}));
}

#[test]
fn retired_widget_keys_raise_no_diagnostic() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("general.json");
    std::fs::write(&path, br#"{"version":1,"showWidget":true,"widgetOnTop":false}"#).unwrap();
    assert!(GeneralSettings::load(path).view().diagnostics.is_empty());
}

#[test]
fn reset_reminder_days_default_validate_and_store_sorted() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("general.json");
    std::fs::write(&path, br#"{"version":1}"#).unwrap();
    let settings = GeneralSettings::load(path);
    let view = settings.view();
    assert_eq!(view.effective.reset_reminder_days, [7, 3, 1]);
    for bad in [json!([0]), json!([31]), json!([3, 3]), json!([1, 2, 3, 4, 5, 6]), json!([1.5]), json!("7")] {
        assert_eq!(settings.edit(0, "resetReminderDays", Some(bad)), Err(Status::InvalidValue));
    }
    let view = settings.edit(0, "resetReminderDays", Some(json!([2, 30, 5]))).unwrap();
    assert_eq!(view.effective.reset_reminder_days, [30, 5, 2]);
    let view = settings.edit(1, "resetReminderDays", Some(json!([]))).unwrap();
    assert!(view.effective.reset_reminder_days.is_empty());
}

#[test]
fn invalid_privacy_and_unreadable_schema_shield_without_replacing_the_file() {
    let root = tempfile::tempdir().unwrap();
    for (index, input) in [
        r#"{"version":1,"maskIdentities":"yes"}"#,
        "{",
        r#"{"version":2}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let path = root.path().join(format!("general-{index}.json"));
        std::fs::write(&path, input).unwrap();
        let settings = GeneralSettings::load(path.clone());
        assert!(settings.view().effective.mask_identities);
        if index > 0 {
            assert!(settings.edit(0, "theme", Some(json!("light"))).is_err());
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), input);
    }
}

#[test]
fn racing_edits_and_failed_writes_do_not_publish_lost_or_uncommitted_values() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("general.json");
    let settings = GeneralSettings::load(path.clone());
    std::thread::scope(|scope| {
        let first = scope.spawn(|| settings.edit(0, "theme", Some(json!("system"))));
        let second = scope.spawn(|| settings.edit(0, "language", Some(json!("uk"))));
        assert_ne!(
            first.join().unwrap().is_ok(),
            second.join().unwrap().is_ok()
        );
    });
    let before = settings.view();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(
        settings
            .edit(before.revision, "maskIdentities", Some(json!(true)))
            .is_err()
    );
    assert_eq!(settings.view(), before);
}

#[test]
fn recovery_requires_confirmation_and_keeps_a_backup_across_restart() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("general.json");
    let corrupt = b"{fixture-corrupt";
    std::fs::write(&path, corrupt).unwrap();
    let settings = GeneralSettings::load(path.clone());
    settings.recover_with(0, false, |_, _| panic!("cancel must not save")).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), corrupt);
    assert_eq!(settings.recover_with(0, true, |_, _| None), Err(Status::SaveFailed));
    assert!(settings.view().effective.mask_identities);
    settings.recover_with(0, true, |_, save| save().err()).unwrap();
    let backup = std::fs::read_dir(root.path()).unwrap().flatten()
        .find(|entry| entry.file_name().to_string_lossy().starts_with("general-damaged-")).unwrap();
    assert_eq!(std::fs::read(backup.path()).unwrap(), corrupt);
    assert_eq!(GeneralSettings::load(path).view().effective, Preferences::default());
}
