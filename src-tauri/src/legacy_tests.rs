use super::*;
use crate::{
    account_order::AccountOrder,
    claude::{
        accounts::{AccountError, IdentityProbe},
        credentials::{ClaudeIdentity, CredentialDocument},
        paths::ClaudePaths,
        refresh::RefreshCoordinator,
        sessions::{SessionState, Sessions},
    },
    domain::account_key,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::Arc;

const EMAIL: &str = "same@example.test";
const ACCOUNT: &str = "40c71ea2-e55b-47ad-be5f-bec9c0e8bae5";
const ORG: &str = "4f864938-a656-4ec3-a207-0ea37bbf6647";
const OTHER_ORG: &str = "1bf5bba1-91f5-4697-89b9-7860abb2a7b6";

fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn document(path: &Path, value: Value) {
    write(path, serde_json::to_vec(&value).unwrap());
}

fn codex(workspace: &str) -> Value {
    let claims = json!({"email": EMAIL, "https://api.openai.com/auth": {
        "chatgpt_account_id": workspace, "chatgpt_plan_type": "pro",
    }});
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
    json!({"auth_mode":"chatgpt","tokens":{
        "account_id":workspace, "id_token":format!("e30.{payload}.fixture"),
        "access_token": format!("synthetic-access-{workspace}"), "refresh_token": format!("synthetic-refresh-{workspace}"),
    }})
}

fn claude_auth(label: &str) -> Value {
    json!({"claudeAiOauth":{
        "accessToken": format!("synthetic-access-{label}"), "refreshToken": format!("synthetic-refresh-{label}"),
        "subscriptionType": "pro",
    }})
}

fn claude_config(organization: &str) -> Value {
    json!({"oauthAccount": {"accountUuid": ACCOUNT, "organizationUuid": organization, "emailAddress": EMAIL}})
}

struct Probe;
impl IdentityProbe for Probe {
    fn identity<'a>(
        &'a self,
        auth: &'a CredentialDocument,
    ) -> BoxFuture<'a, Result<ClaudeIdentity, AccountError>> {
        Box::pin(async move {
            let organization_uuid = if auth.bearer().ends_with("-other") {
                OTHER_ORG
            } else {
                ORG
            };
            Ok(ClaudeIdentity {
                account_uuid: ACCOUNT.into(),
                organization_uuid: organization_uuid.into(),
                email: Some(EMAIL.into()),
                subscription: None,
            })
        })
    }
}

struct NoSessions;
impl Sessions for NoSessions {
    fn state(&self, _: &[&Path]) -> SessionState {
        SessionState::Clear
    }
}

struct Fixture {
    temp: tempfile::TempDir,
    home: PathBuf,
    data: PathBuf,
    codex: PathBuf,
    claude: ClaudeAccounts,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = temp.path().join("app");
        let codex = home.join(".codex");
        fs::create_dir_all(&data).unwrap();
        let live = ClaudePaths::resolve(&home, None, None).unwrap();
        document(&codex.join("auth.json"), self::codex("live-workspace"));
        document(&live.credentials, claude_auth("live"));
        document(&live.global_config, claude_config(ORG));
        let claude = ClaudeAccounts {
            store: Store::new(data.join("accounts")),
            live,
            coordinator: Arc::new(RefreshCoordinator::default()),
            probe: Arc::new(Probe),
            sessions: Arc::new(NoSessions),
        };
        Self {
            temp,
            home,
            data,
            codex,
            claude,
        }
    }

    fn migration(&self) -> Migration {
        Migration::start(self.home.clone(), &self.data, &self.claude.store)
    }
    fn backup(&self) -> PathBuf {
        self.home.join(".claude-swap-backup")
    }

    fn cx(&self, name: &str, workspace: &str) -> PathBuf {
        let path = self.home.join(".codex-swap/accounts").join(name);
        document(&path.join("auth.json"), codex(workspace));
        write(&path.join("key.txt"), account_key(EMAIL, "pro"));
        path
    }

    fn codex_backup(&self, n: u32, workspace: &str) -> PathBuf {
        let path = self
            .backup()
            .join(format!("codex/credentials/account-{n}.json"));
        document(&path, codex(workspace));
        path
    }

    fn claude_backup(&self, n: u32, label: &str, org: &str) -> PathBuf {
        let path = self
            .backup()
            .join(format!("credentials/.creds-{n}-{EMAIL}.enc"));
        write(
            &path,
            STANDARD.encode(serde_json::to_vec(&claude_auth(label)).unwrap()),
        );
        document(
            &self
                .backup()
                .join(format!("configs/.claude-config-{n}-{EMAIL}.json")),
            claude_config(org),
        );
        path
    }

    fn file_snapshot(&self, root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        assert!(root.starts_with(self.temp.path()));
        let mut files = Vec::new();
        for item in fs::read_dir(root).unwrap().map(Result::unwrap) {
            if item.file_type().unwrap().is_dir() {
                files.extend(self.file_snapshot(&item.path()));
            } else {
                files.push((item.path(), fs::read(item.path()).unwrap()));
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files
    }
}

#[tokio::test]
async fn upgrade_preserves_existing_metadata_and_appends_roster_order_without_source_writes() {
    let f = Fixture::new();
    let store = &f.claude.store;
    let original = f.cx("already-saved", "workspace-existing");
    let existing_key = account_key(EMAIL, "pro");
    store
        .enroll_codex(&existing_key, &original, Some("Existing alias"), true)
        .unwrap();
    store
        .set_disabled(Service::Codex, &existing_key, true)
        .unwrap();
    let old_id = store.metadata(Service::Codex, &existing_key).unwrap().id;
    let order = AccountOrder::load(store);
    f.codex_backup(2, "workspace-two");
    f.codex_backup(3, "workspace-three");
    f.codex_backup(4, "different-from-live");
    f.codex_backup(5, "workspace-managed-session");
    document(
        &f.backup().join("codex/sequence.json"),
        json!({"accounts":{
        "2": {"email":EMAIL,"accountId":"workspace-two","disabled":true,"alias":"Existing alias"},
        "3": {"email":EMAIL,"accountId":"workspace-three","alias":"Third workspace"},
        "4": {"email":EMAIL,"accountId":"different-from-live"},
        "5": {"email":EMAIL,"accountId":"workspace-managed-session"}
    }, "sequence":[3,2,4,5], "activeAccountNumber":4}),
    );
    fs::create_dir_all(f.backup().join("codex/sessions/5-slot")).unwrap();
    f.claude_backup(7, "other", OTHER_ORG);
    f.claude_backup(8, "live", ORG);
    document(
        &f.backup().join("sequence.json"),
        json!({"accounts":{
        "7": {"email":EMAIL,"uuid":ACCOUNT,"organizationUuid":OTHER_ORG,"alias":"Claude work"},
        "8": {"email":EMAIL,"uuid":ACCOUNT,"organizationUuid":ORG}
    }, "sequence":[7,8], "activeAccountNumber":8}),
    );
    let api = f.home.join(".codex-swap/accounts/external");
    document(&api.join("auth.json"), json!({"auth_mode":"api_key"}));
    write(&api.join("key.txt"), existing_key.as_bytes());
    let expected = f.file_snapshot(&f.home);
    let migration = f.migration();
    let preview = migration.preview(false).unwrap().unwrap();
    assert_eq!(
        preview.sources[0].1.eligible, 2,
        "{:?}",
        preview.sources[0].1
    );
    assert_eq!(preview.sources[1].1.custody, 1);
    let report = migration
        .import(
            preview.id,
            store,
            &f.codex,
            Some(&f.claude),
            |service| {
                order
                    .enrolled(store, service, None)
                    .is_none_or(|view| view.issue.is_none())
            },
            || false,
        )
        .await
        .unwrap();
    assert_eq!(report.sources[0].1.imported, 2);
    assert_eq!(report.sources[1].1.imported, 2);
    assert_eq!(report.sources[1].1.retryable, 2);
    assert_eq!(report.sources[1].1.conflicts, 1);
    assert_eq!(report.sources[2].1.skipped, 1);
    assert_eq!(report.sources[2].1.unsupported, 1);
    let saved = store.metadata(Service::Codex, &existing_key).unwrap();
    assert_eq!(saved.id, old_id);
    assert_eq!(saved.alias.as_deref(), Some("Existing alias"));
    assert!(
        store
            .list(Service::Codex)
            .iter()
            .find(|account| account.key == existing_key)
            .unwrap()
            .disabled
    );
    let ordered: Vec<_> = order.view().codex.values().copied().collect();
    assert_eq!(ordered[0], old_id);
    let third = store
        .find_saved(Service::Codex, ordered[1])
        .unwrap()
        .unwrap();
    assert_eq!(
        store
            .metadata(Service::Codex, &third.key)
            .unwrap()
            .alias
            .as_deref(),
        Some("Third workspace")
    );
    assert!(
        store
            .find_saved(Service::Codex, ordered[2])
            .unwrap()
            .unwrap()
            .disabled
    );
    assert!(expected == f.file_snapshot(&f.home));
    let serialized = serde_json::to_string(&report).unwrap();
    assert!(
        !serialized.contains(EMAIL)
            && !serialized.contains("workspace-three")
            && !serialized.contains("synthetic")
    );
}

#[tokio::test]
async fn fresh_retry_detects_a_source_race_and_recovers_after_partial_commit() {
    let f = Fixture::new();
    let store = &f.claude.store;
    f.cx("01", "workspace-first");
    let changing = f.cx("02", "workspace-before");
    let migration = f.migration();
    let initial = migration.preview(false).unwrap().unwrap();
    document(&changing.join("auth.json"), codex("workspace-after"));
    let first = migration
        .import(
            initial.id,
            store,
            &f.codex,
            Some(&f.claude),
            |_| true,
            || false,
        )
        .await
        .unwrap();
    assert_eq!(first.sources[2].1.imported, 1, "{:?}", first.sources[2].1);
    assert_eq!(first.sources[2].1.changed, 1);
    let second_preview = migration.preview(true).unwrap().unwrap();
    let second = migration
        .import(
            second_preview.id,
            store,
            &f.codex,
            Some(&f.claude),
            |_| false,
            || false,
        )
        .await
        .unwrap();
    assert_eq!(second.sources[2].1.skipped, 1);
    assert_eq!(second.sources[2].1.retryable, 2);
    let restarted = f.migration();
    assert!(restarted.preview(false).unwrap().is_none());
    let retry = restarted.preview(true).unwrap().unwrap();
    let final_report = restarted
        .import(
            retry.id,
            store,
            &f.codex,
            Some(&f.claude),
            |_| true,
            || false,
        )
        .await
        .unwrap();
    assert_eq!(final_report.sources[2].1.imported, 1);
    assert_eq!(final_report.sources[2].1.skipped, 1);
    assert_eq!(store.list(Service::Codex).len(), 2);
    assert_eq!(
        restarted.preview(true).unwrap().unwrap().sources[2]
            .1
            .eligible,
        0
    );
}

#[test]
#[ignore = "requires permission to create a junction in the Windows fixture home"]
fn linked_source_is_refused() {
    let f = Fixture::new();
    let outside = f.temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let linked = f.home.join(".codex-swap/accounts/linked");
    fs::create_dir_all(linked.parent().unwrap()).unwrap();
    let link = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:BRIMORIA_LINK_FIXTURE -Target $env:BRIMORIA_TARGET_FIXTURE | Out-Null"])
        .env("BRIMORIA_LINK_FIXTURE", &linked).env("BRIMORIA_TARGET_FIXTURE", &outside).output().unwrap();
    assert!(link.status.success(), "fixture junction creation failed");
    let migration = f.migration();
    let preview = migration.preview(false).unwrap().unwrap();
    assert_eq!(preview.sources[2].1.unsafe_entries, 1);
}

#[test]
fn skip_missing_sources_and_reset_suppress_automatic_discovery() {
    let f = Fixture::new();
    assert!(f.migration().preview(false).unwrap().is_none());
    f.cx("discovered-later", "new-workspace");
    let migration = f.migration();
    assert!(migration.preview(false).unwrap().is_none());
    let preview = migration.preview(true).unwrap().unwrap();
    assert_eq!(preview.sources[2].1.eligible, 1);
    migration.skip(preview.id).unwrap();
    assert!(f.migration().preview(false).unwrap().is_none());
    write(&f.data.join("legacy-import-suppressed"), b"");
    assert!(f.migration().preview(false).unwrap().is_none());
    assert!(matches!(
        f.migration().preview(true),
        Err(Issue::Unavailable)
    ));
}

#[test]
fn preview_refuses_traversal_duplicate_metadata_and_oversized_backups() {
    let f = Fixture::new();
    let path = f.backup().join("sequence.json");
    document(
        &path,
        json!({"accounts":{"1":{"email":"../unsafe@example.test","uuid":ACCOUNT,
        "organizationUuid":ORG}}, "sequence":[1]}),
    );
    assert_eq!(
        source::discover(&f.home, Source::ClaudeBackup)
            .1
            .unsupported,
        1
    );
    write(&path, br#"{"accounts":{},"accounts":{},"sequence":[]}"#);
    assert_eq!(
        source::discover(&f.home, Source::ClaudeBackup)
            .1
            .unsupported,
        1
    );
    let cx = f.cx("oversized", "workspace");
    fs::OpenOptions::new()
        .write(true)
        .open(cx.join("auth.json"))
        .unwrap()
        .set_len(1_048_577)
        .unwrap();
    let (candidates, counts, _) = source::discover(&f.home, Source::Cxswap);
    assert!(candidates.is_empty());
    assert_eq!(counts.unsupported, 1);
}
