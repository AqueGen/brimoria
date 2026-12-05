use super::*;

struct Fixture {
    _dir: tempfile::TempDir,
    data: PathBuf,
    codex: PathBuf,
    protected: Vec<PathBuf>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("app");
        let codex = dir.path().join("live-codex");
        let claude = dir.path().join("live-claude");
        let legacy = dir.path().join("legacy");
        let protected = vec![codex.clone(), claude.clone(), legacy.clone()];
        for dir in [&data, &codex, &claude, &legacy] {
            fs::create_dir(dir).unwrap();
        }
        for (path, bytes) in [
            (codex.join("auth.json"), b"synthetic-codex".as_slice()),
            (
                claude.join(".credentials.json"),
                b"synthetic-claude".as_slice(),
            ),
            (legacy.join("auth.json"), b"synthetic-legacy".as_slice()),
            (data.join("unrelated.json"), b"unrelated".as_slice()),
        ] {
            fs::write(path, bytes).unwrap();
        }
        for name in TREES {
            fs::create_dir(data.join(name)).unwrap();
            fs::write(data.join(name).join("fixture"), b"app data").unwrap();
        }
        for name in FILES {
            fs::write(data.join(name), b"owned").unwrap();
        }
        Self {
            _dir: dir,
            data,
            codex,
            protected,
        }
    }

    fn assert_preserved(&self) {
        assert!(fs::read(self.codex.join("auth.json")).unwrap() == b"synthetic-codex");
        assert!(
            fs::read(self.protected[1].join(".credentials.json")).unwrap() == b"synthetic-claude"
        );
        assert!(fs::read(self.protected[2].join("auth.json")).unwrap() == b"synthetic-legacy");
        assert_eq!(
            fs::read(self.data.join("unrelated.json")).unwrap(),
            b"unrelated"
        );
    }
}

#[test]
fn inventory_preserves_unrelated_paths_and_resume_completes_after_an_interruption() {
    let fixture = Fixture::new();
    let backup = fixture
        .data
        .join(format!("general-damaged-{}.json", Uuid::new_v4()));
    fs::write(&backup, b"backup").unwrap();
    assert_eq!(
        finish(&fixture.data, &fixture.protected, || panic!(
            "unconfirmed reset"
        )),
        Err(Issue::UnsafePath)
    );
    assert!(backup.exists());
    assert!(fixture.data.join("accounts").is_dir());

    begin(&fixture.data, &fixture.protected).unwrap();
    assert!(marker(&fixture.data.join(MARKER)).unwrap());
    fs::remove_file(fixture.data.join("general.json")).unwrap();
    assert_eq!(
        finish(&fixture.data, &fixture.protected, || Err(Issue::Incomplete)),
        Err(Issue::Incomplete)
    );
    assert!(marker(&fixture.data.join(MARKER)).unwrap());
    assert!(!backup.exists());

    let defaults = std::cell::Cell::new(false);
    finish(&fixture.data, &fixture.protected, || {
        defaults.set(true);
        Ok(())
    })
    .unwrap();
    assert!(defaults.get());
    assert!(!marker(&fixture.data.join(MARKER)).unwrap());
    assert!(marker(&fixture.data.join(SUPPRESSION)).unwrap());
    assert!(
        FILES
            .iter()
            .chain(TREES)
            .all(|name| !fixture.data.join(name).exists())
    );
    assert!(
        !crate::general_settings::GeneralSettings::load(fixture.data.join("general.json"))
            .view()
            .effective
            .record_request_diagnostics
    );
    fixture.assert_preserved();
}

#[test]
fn refuses_a_live_home_inside_the_app_root_and_detects_unresolved_backup_custody() {
    let fixture = Fixture::new();
    let overlap = fixture.data.join("accounts/live-codex");
    assert_eq!(begin(&fixture.data, &[overlap]), Err(Issue::UnsafePath));
    assert!(!fixture.data.join(MARKER).exists());
    assert!(fixture.data.join("accounts/fixture").is_file());
    fs::write(
        fixture.codex.join("auth.json.brimoria-bak"),
        b"fixture switch",
    )
    .unwrap();
    assert_eq!(
        check_recovery(&fixture.data, &fixture.codex),
        Err(Issue::RecoveryRequired)
    );
    fs::remove_file(fixture.codex.join("auth.json.brimoria-bak")).unwrap();
    for group in ["switch", "refresh", "codex"] {
        let dir = fixture.data.join("accounts/recovery").join(group);
        fs::create_dir_all(dir.join("pending")).unwrap();
        assert_eq!(
            check_recovery(&fixture.data, &fixture.codex),
            Err(Issue::RecoveryRequired)
        );
        fs::remove_dir(dir.join("pending")).unwrap();
    }
    assert_eq!(check_recovery(&fixture.data, &fixture.codex), Ok(()));
    fixture.assert_preserved();
}

#[test]
fn plan_three_upgrade_preserves_settings_and_accounts_until_custody_is_resolved() {
    use crate::{
        account_order::AccountOrder,
        automation::settings::Settings,
        domain::Service,
        journal::{Journal, Kind, Record},
        store::Store,
    };
    let fixture = Fixture::new();
    let store = Store::new(fixture.data.join("accounts"));
    let login = "owner@example.test (plus)";
    store
        .save_codex(login, &fixture.codex.join("auth.json"))
        .unwrap();
    store
        .set_alias(Service::Codex, login, Some("Fixture alias"))
        .unwrap();
    let id = store.metadata(Service::Codex, login).unwrap().id;
    let settings = fixture.data.join("automation.json");
    fs::write(&settings, br#"{"version":1,"codex":{"autoSwitch":false,"baseThreshold":73},"future":{"retained":true}}"#).unwrap();
    fs::write(
        fixture.data.join("settings.json"),
        br#"{"autostartInitialised":true}"#,
    )
    .unwrap();
    let journal_path = fixture.data.join("quota-journal.sqlite3");
    for suffix in ["", "-journal", "-wal", "-shm"] {
        fs::remove_file(fixture.data.join(format!("quota-journal.sqlite3{suffix}"))).unwrap();
    }
    let journal = Journal::open(journal_path.clone());
    let now = crate::poller::unix_now();
    journal.record(Record::new(
        now,
        Some(Service::Codex),
        Some(id),
        Kind::BackupRecovered,
    ));
    journal.close();
    let query =
        serde_json::from_value(serde_json::json!({"from":now-60,"until":now,"limit":20})).unwrap();
    assert_eq!(journal.query(query).unwrap().records.len(), 1);

    let pending = fixture.data.join("accounts/recovery/switch/pending");
    fs::create_dir_all(&pending).unwrap();
    assert_eq!(
        check_recovery(&fixture.data, &fixture.codex),
        Err(Issue::RecoveryRequired)
    );
    assert_eq!(
        AccountOrder::load(&store)
            .view()
            .positions(Service::Codex)
            .get(&1),
        Some(&id)
    );
    assert_eq!(
        store
            .metadata(Service::Codex, login)
            .unwrap()
            .alias
            .as_deref(),
        Some("Fixture alias")
    );
    let policy = Settings::load(settings.clone())
        .view(Service::Codex, &store)
        .effective;
    assert!(!policy.auto_switch);
    assert_eq!(policy.base_threshold, 73.0);
    assert!(fixture.data.join("settings.json").is_file());

    fs::remove_dir(pending).unwrap();
    assert_eq!(check_recovery(&fixture.data, &fixture.codex), Ok(()));
    begin(&fixture.data, &fixture.protected).unwrap();
    finish(&fixture.data, &fixture.protected, || Ok(())).unwrap();
    let fresh = AccountOrder::load(&store);
    assert!(fresh.view().positions(Service::Codex).is_empty());
    assert!(
        Settings::load(settings)
            .view(Service::Codex, &store)
            .effective
            .auto_switch
    );
    assert!(!journal_path.exists());
    #[cfg(windows)]
    assert!(
        crate::legacy::Migration::start(fixture.protected[2].clone(), &fixture.data, &store)
            .preview(false)
            .unwrap()
            .is_none()
    );
    fixture.assert_preserved();
}

#[cfg(windows)]
#[test]
fn denied_deletion_retains_resume_marker_and_retries() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let fixture = Fixture::new();
    let path = fixture.data.join("general.json");
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path)
        .unwrap();
    begin(&fixture.data, &fixture.protected).unwrap();
    assert_eq!(
        finish(&fixture.data, &fixture.protected, || panic!(
            "reset is incomplete"
        )),
        Err(Issue::Incomplete)
    );
    assert!(marker(&fixture.data.join(MARKER)).unwrap());
    assert!(path.is_file());
    drop(held);
    finish(&fixture.data, &fixture.protected, || Ok(())).unwrap();
    assert!(!path.exists());
    assert!(!marker(&fixture.data.join(MARKER)).unwrap());
    fixture.assert_preserved();
}

#[cfg(windows)]
#[test]
#[ignore = "requires permission to create a junction in a temporary fixture"]
fn reset_refuses_junction_inside_owned_tree() {
    let fixture = Fixture::new();
    let link = fixture.data.join("accounts/junction");
    let result = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:BRIMORIA_RESET_LINK -Target $env:BRIMORIA_RESET_TARGET | Out-Null"])
        .env("BRIMORIA_RESET_LINK", &link).env("BRIMORIA_RESET_TARGET", &fixture.codex).output().unwrap();
    assert!(result.status.success(), "fixture junction creation failed");
    assert_eq!(
        begin(&fixture.data, &fixture.protected),
        Err(Issue::UnsafePath)
    );
    assert!(!fixture.data.join(MARKER).exists());
    assert!(fixture.data.join("accounts/fixture").is_file());
    fixture.assert_preserved();
}
