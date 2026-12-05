use super::{
    credentials::{CredentialDocument, read_object},
    http::ReqwestTransport,
    private_fs::private_dir,
};
use crate::{
    account_metadata,
    store::{Store, write_atomic},
};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshState {
    NotNeeded,
    Deferred,
    Refreshed,
    NeedsLogin,
    InvalidClient,
    RecoveryRequired,
    Changed,
    Busy,
}

pub(crate) trait Ownership: Send + Sync {
    fn permits<'a>(&'a self, slot: &'a Path, auth: &'a CredentialDocument) -> BoxFuture<'a, bool>;
    fn adoption_permits<'a>(&'a self, slot: &'a Path, auth: &'a CredentialDocument, _successor: &'a CredentialDocument) -> BoxFuture<'a, bool> {self.permits(slot, auth)}
    fn successor_matches<'a>(
        &'a self,
        slot: &'a Path,
        auth: &'a CredentialDocument,
    ) -> BoxFuture<'a, bool>;
}

pub(crate) struct RefreshReply {
    pub status: u16,
    pub body: Vec<u8>,
}
pub(crate) trait RefreshTransport: Send + Sync {
    fn post<'a>(&'a self, grant: &'a str) -> BoxFuture<'a, Result<RefreshReply, ()>>;
}

impl RefreshTransport for ReqwestTransport {
    fn post<'a>(&'a self, grant: &'a str) -> BoxFuture<'a, Result<RefreshReply, ()>> {
        Box::pin(async move {
            let body = json!({"grant_type":"refresh_token", "refresh_token":grant, "client_id":"9d1c250a-e61b-44d9-88ed-5944d1962f5e"});
            let mut response = self
                .client
                .post("https://platform.claude.com/v1/oauth/token")
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&body).map_err(|_| ())?)
                .send()
                .await
                .map_err(|_| ())?;
            let status = response.status().as_u16();
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
                if body.len().saturating_add(chunk.len()) > 1_048_576 {
                    return Err(());
                }
                body.extend_from_slice(&chunk);
            }
            Ok(RefreshReply { status, body })
        })
    }
}

pub(crate) struct OperationLease {
    _file: fs::File,
}
impl OperationLease {
    pub(crate) fn acquire(store: &Store) -> Result<Self, RefreshState> {
        private_dir(&store.root).map_err(|_| RefreshState::Busy)?;
        let path = store.root.join(".claude-operation.lock");
        super::paths::reject_links(&path).map_err(|_| RefreshState::Busy)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|_| RefreshState::Busy)?;
        file.try_lock().map_err(|_| RefreshState::Busy)?;
        Ok(Self { _file: file })
    }
}

#[derive(Serialize, Deserialize)]
struct Intent {
    version: u8,
    account_id: uuid::Uuid,
    state: String,
}

pub(crate) struct RefreshCoordinator {
    pub(crate) gate: Arc<Mutex<()>>,
    memory: Mutex<HashMap<PathBuf, CredentialDocument>>,
    persistence: Arc<dyn Persistence>,
    pub(crate) revision: AtomicU64,
    pub(crate) closed: AtomicBool,
}
trait Persistence: Send + Sync {
    fn save(&self, path: &Path, auth: &CredentialDocument) -> Result<(), ()>;
}
struct Files;
impl Persistence for Files {
    fn save(&self, path: &Path, auth: &CredentialDocument) -> Result<(), ()> {
        persist(path, auth)
    }
}
impl Default for RefreshCoordinator {
    fn default() -> Self {
        Self {
            gate: Arc::new(Mutex::new(())),
            memory: Mutex::new(HashMap::new()),
            persistence: Arc::new(Files),
            revision: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        }
    }
}
pub(crate) struct RevisionGuard<'a>(&'a AtomicU64);
impl<'a> RevisionGuard<'a> {
    pub(crate) fn new(coordinator: &'a RefreshCoordinator) -> Self {
        coordinator.revision.fetch_add(1, Ordering::SeqCst);
        Self(&coordinator.revision)
    }
}
impl Drop for RevisionGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl RefreshCoordinator {
    pub(crate) fn publish(
        &self,
        slot: &Path,
        expected: &CredentialDocument,
        successor: &CredentialDocument,
        predecessor: &CredentialDocument,
    ) -> Result<(), ()> {
        let paths = super::paths::ClaudePaths {
            config_home: slot.to_owned(),
            credentials: slot.join(".credentials.json"),
            global_config: slot.join(".claude.json"),
        };
        let locks = super::locks::ClaudeFileLocks::acquire(&paths, Duration::from_millis(250))
            .map_err(|_| ())?;
        if !locks.healthy()
            || !CredentialDocument::read(&paths.credentials).is_ok_and(|a| a.same_as(expected))
        {
            return Err(());
        }
        self.persistence.save(&paths.credentials, successor)?;
        super::grant_binding::advance(slot, predecessor, successor).map_err(|_| ())
    }
    pub(crate) async fn flush_memory(&self) -> bool {
        let mut memory = self.memory.lock().await;
        memory.retain(|dir, auth| self.persistence.save(&dir.join("successor"), auth).is_err());
        memory.is_empty()
    }
    pub(crate) async fn forget_backup(&self, path: &Path) {
        self.memory.lock().await.remove(path);
    }
    pub(crate) async fn has_pending_successor(&self) -> bool {
        !self.memory.lock().await.is_empty()
    }
    pub(crate) async fn refresh(
        self: &Arc<Self>,
        store: Store,
        key: String,
        transport: Arc<dyn RefreshTransport>,
        ownership: Arc<dyn Ownership>,
        now: i64,
        force: bool,
    ) -> RefreshState {
        let expected = store
            .claude_accounts()
            .ok()
            .and_then(|accounts| accounts.into_iter().find(|a| a.key == key))
            .and_then(|a| CredentialDocument::read(&a.dir.join(".credentials.json")).ok());
        let this = self.clone();
        tokio::spawn(async move {
            let _gate = this.gate.lock().await;
            if this.closed.load(Ordering::SeqCst) {
                return RefreshState::Deferred;
            }
            let Ok(_lease) = OperationLease::acquire(&store) else {
                return RefreshState::Busy;
            };
            let _revision = RevisionGuard::new(&this);
            let r = this
                .run(&store, &key, &*transport, &*ownership, now, force, expected)
                .await;
            if r == RefreshState::Refreshed {
                this.revision.fetch_add(1, Ordering::SeqCst);
            }
            r
        })
        .await
        .unwrap_or(RefreshState::RecoveryRequired)
    }

    async fn run(
        &self,
        store: &Store,
        key: &str,
        transport: &dyn RefreshTransport,
        ownership: &dyn Ownership,
        now: i64,
        force: bool,
        expected: Option<CredentialDocument>,
    ) -> RefreshState {
        let Ok(accounts) = store.claude_accounts() else {
            return RefreshState::Deferred;
        };
        let Some(slot) = accounts.into_iter().find(|a| a.key == key && !a.disabled) else {
            return RefreshState::Deferred;
        };
        let Ok(auth) = CredentialDocument::read(&slot.dir.join(".credentials.json")) else {
            return RefreshState::Deferred;
        };
        if !expected.is_some_and(|a| auth.same_as(&a)) {
            return RefreshState::Changed;
        }
        match CredentialDocument::read(&slot.dir.join(".refresh-refused")) {
            Ok(refused) if auth.same_lineage(&refused) => return RefreshState::NeedsLogin,
            Ok(_) | Err(super::credentials::CredentialError::Absent) => (),
            Err(_) => return RefreshState::RecoveryRequired,
        }
        let Ok(meta) = account_metadata::load(&slot.dir) else {
            return RefreshState::Deferred;
        };
        let root = store.root.join("recovery").join("refresh");
        if super::paths::reject_links(&root).is_err() {
            return RefreshState::RecoveryRequired;
        }
        let entries = match fs::read_dir(&root) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if private_dir(&root).is_err() {
                    return RefreshState::RecoveryRequired;
                }
                match fs::read_dir(&root) {
                    Ok(e) => e,
                    Err(_) => return RefreshState::RecoveryRequired,
                }
            }
            Err(_) => return RefreshState::RecoveryRequired,
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return RefreshState::RecoveryRequired;
            };
            let dir = entry.path();
            let Ok(v) = read_object(&dir.join("manifest.json")) else {
                return RefreshState::RecoveryRequired;
            };
            let Ok(intent) = serde_json::from_value::<Intent>(v) else {
                return RefreshState::RecoveryRequired;
            };
            if intent.version != 1 {
                return RefreshState::RecoveryRequired;
            }
            if intent.account_id != meta.id {
                continue;
            }
            let predecessor = CredentialDocument::read(&dir.join("predecessor"));
            if matches!(intent.state.as_str(), "invalid_grant" | "invalid_client") {
                let Ok(predecessor) = predecessor else {
                    return RefreshState::RecoveryRequired;
                };
                if !auth.same_lineage(&predecessor) {
                    continue;
                }
                return if intent.state == "invalid_grant" {
                    RefreshState::NeedsLogin
                } else {
                    RefreshState::InvalidClient
                };
            }
            let successor = CredentialDocument::read(&dir.join("successor"))
                .ok()
                .or_else(|| {
                    self.memory.try_lock().ok().and_then(|m| {
                        m.get(&dir).map(|a| CredentialDocument {
                            value: a.value.clone(),
                        })
                    })
                });
            let (Ok(predecessor), Some(successor)) = (predecessor, successor) else {
                return RefreshState::RecoveryRequired;
            };
            if !auth.same_as(&predecessor) && !auth.same_as(&successor) {
                return RefreshState::RecoveryRequired;
            }
            if !ownership.adoption_permits(&slot.dir, &auth, &successor).await {
                return RefreshState::Deferred;
            }
            if !auth.same_as(&successor) && !ownership.successor_matches(&slot.dir, &successor).await {
                return RefreshState::RecoveryRequired;
            }
            if !ownership.adoption_permits(&slot.dir, &auth, &successor).await {
                return RefreshState::Deferred;
            }
            let published = if auth.same_as(&successor) {
                super::grant_binding::advance(&slot.dir, &predecessor, &successor).map_err(|_| ())
            } else {
                self.publish(&slot.dir, &auth, &successor, &predecessor)
            };
            if published.is_err() {
                return RefreshState::RecoveryRequired;
            }
            if fs::remove_dir_all(&dir).is_err() {
                return RefreshState::RecoveryRequired;
            }
            self.memory.lock().await.remove(&dir);
            return RefreshState::Refreshed;
        }
        if !ownership.permits(&slot.dir, &auth).await {return RefreshState::Deferred;}
        if !force && !auth.expires_soon(now) {
            return RefreshState::NotNeeded;
        }
        let Some(grant) = auth.refresh_grant() else {
            return RefreshState::NeedsLogin;
        };
        let dir = root.join(uuid::Uuid::new_v4().to_string());
        if private_dir(&dir).is_err() {
            return RefreshState::RecoveryRequired;
        }
        let mut intent = Intent {
            version: 1,
            account_id: meta.id,
            state: "pending".into(),
        };
        if persist(&dir.join("predecessor"), &auth).is_err() || write_intent(&dir, &intent).is_err()
        {
            return RefreshState::RecoveryRequired;
        }
        if !ownership.permits(&slot.dir, &auth).await
            || !CredentialDocument::read(&slot.dir.join(".credentials.json"))
                .is_ok_and(|a| a.same_as(&auth))
        {
            let _ = fs::remove_dir_all(&dir);
            return RefreshState::Changed;
        }
        let reply = tokio::time::timeout(Duration::from_secs(8), transport.post(grant)).await;
        let Ok(Ok(reply)) = reply else {
            return RefreshState::RecoveryRequired;
        };
        if reply.body.len() > 1_048_576 {
            return RefreshState::RecoveryRequired;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&reply.body) else {
            return RefreshState::RecoveryRequired;
        };
        if matches!(reply.status, 400 | 401 | 403) {
            let state = match v["error"].as_str() {
                Some("invalid_grant") => RefreshState::NeedsLogin,
                Some("invalid_client") => RefreshState::InvalidClient,
                _ => return RefreshState::RecoveryRequired,
            };
            intent.state = if state == RefreshState::NeedsLogin {
                "invalid_grant"
            } else {
                "invalid_client"
            }
            .into();
            let _ = write_intent(&dir, &intent);
            return state;
        }
        if !(200..300).contains(&reply.status) {
            return RefreshState::RecoveryRequired;
        }
        let Some(successor) = auth.successor(&v, now) else {
            return RefreshState::RecoveryRequired;
        };
        let backed_up = self
            .persistence
            .save(&dir.join("successor"), &successor)
            .is_ok();
        if !backed_up {
            self.memory.lock().await.insert(
                dir.clone(),
                CredentialDocument {
                    value: successor.value.clone(),
                },
            );
        }
        if !ownership.successor_matches(&slot.dir, &successor).await {
            return RefreshState::RecoveryRequired;
        }
        if !ownership.adoption_permits(&slot.dir, &auth, &successor).await
            || !CredentialDocument::read(&slot.dir.join(".credentials.json"))
                .is_ok_and(|a| a.same_as(&auth))
        {
            return RefreshState::RecoveryRequired;
        }
        if self.publish(&slot.dir, &auth, &successor, &auth).is_err() {
            return RefreshState::RecoveryRequired;
        }
        if fs::remove_dir_all(&dir).is_err() {
            return RefreshState::RecoveryRequired;
        }
        self.memory.lock().await.remove(&dir);
        RefreshState::Refreshed
    }
}

fn persist(path: &Path, auth: &CredentialDocument) -> Result<(), ()> {
    write_atomic(path, &serde_json::to_vec(&auth.value).map_err(|_| ())?).map_err(|_| ())
}
fn write_intent(dir: &Path, intent: &Intent) -> Result<(), ()> {
    write_atomic(
        &dir.join("manifest.json"),
        &serde_json::to_vec(intent).map_err(|_| ())?,
    )
    .map_err(|_| ())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::claude::credentials::tests::fixture;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn restart_and_manual_adopt_valid_successor_when_predecessor_is_expired_without_new_post() {
        use crate::claude::accounts::{AccountError, IdentityProbe};
        struct Expired(bool);
        impl IdentityProbe for Expired {
            fn identity<'a>(&'a self, a: &'a CredentialDocument) -> BoxFuture<'a, Result<crate::claude::credentials::ClaudeIdentity,AccountError>> {
                Box::pin(async move {
                    if a.bearer() == "synthetic-org-b" || (self.0 && a.bearer() == "synthetic-issued-successor") {return Err(AccountError::UnknownIdentity);}
                    Ok(crate::claude::credentials::ClaudeIdentity{account_uuid:"account-1".into(),organization_uuid:a.value["fixtureOrg"].as_str().unwrap().into(),email:Some("same@example.test".into()),subscription:Some("pro".into())})
                })
            }
        }
        for (manual,published) in [(false,false),(true,false),(false,true),(true,true)] {
            let t=tempfile::tempdir().unwrap();
            let (mut accounts,slot)=crate::claude::accounts::tests::setup(t.path(),usize::MAX);
            Arc::get_mut(&mut accounts).unwrap().probe=Arc::new(Expired(published));
            let original=CredentialDocument::read(&slot.dir.join(".credentials.json")).unwrap();
            let successor=original.successor(&json!({"access_token":"synthetic-issued-successor","refresh_token":"synthetic-next","expires_in":3600}),100).unwrap();
            let dir=accounts.store.root.join("recovery/refresh").join(uuid::Uuid::new_v4().to_string());
            private_dir(&dir).unwrap();
            persist(&dir.join("predecessor"),&original).unwrap();persist(&dir.join("successor"),&successor).unwrap();
            let account_id=account_metadata::load(&slot.dir).unwrap().id;
            write_intent(&dir,&Intent{version:1,account_id,state:"pending".into()}).unwrap();
            crate::claude::grant_binding::record(&slot.dir,&original,Some(77)).unwrap();
            if published {persist(&slot.dir.join(".credentials.json"),&successor).unwrap();}
            let transport=success();
            if manual {
                let id=crate::recovery::list(&accounts.store).unwrap()[0].id.clone();
                crate::recovery::recover(&accounts,&id,&account_id.to_string()).await.unwrap();
            } else {
                assert_eq!(accounts.coordinator.refresh(Store::new(accounts.store.root.clone()),slot.key.clone(),transport.clone(),accounts.clone(),100,true).await,RefreshState::Refreshed);
            }
            assert_eq!(transport.calls.load(Ordering::SeqCst),0);
            assert!(!dir.exists());
            assert!(CredentialDocument::read(&slot.dir.join(".credentials.json")).unwrap().same_as(&successor));
            assert_eq!(crate::claude::grant_binding::private_since(&slot.dir,&successor),Some(77),"the successor keeps the original boundary, also after an interrupted publication with an expired successor");
        }
    }
    struct Owner(bool);
    impl Ownership for Owner {
        fn permits<'a>(&'a self, _: &'a Path, _: &'a CredentialDocument) -> BoxFuture<'a, bool> {
            Box::pin(async move { self.0 })
        }
        fn successor_matches<'a>(
            &'a self,
            _: &'a Path,
            _: &'a CredentialDocument,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async move { self.0 })
        }
    }
    struct Fake {
        calls: AtomicUsize,
        status: u16,
        body: Value,
        delay: Duration,
    }
    impl RefreshTransport for Fake {
        fn post<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<RefreshReply, ()>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(self.delay).await;
                Ok(RefreshReply {
                    status: self.status,
                    body: serde_json::to_vec(&self.body).unwrap(),
                })
            })
        }
    }
    fn fake(status: u16, body: Value) -> Arc<Fake> {
        Arc::new(Fake {
            calls: AtomicUsize::new(0),
            status,
            body,
            delay: Duration::from_millis(30),
        })
    }
    fn success() -> Arc<Fake> {
        fake(
            200,
            json!({"access_token":"synthetic-successor", "refresh_token":"synthetic-next-grant", "expires_in":3600}),
        )
    }
    fn setup() -> (tempfile::TempDir, Store, String, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let p = fixture(&t.path().join("source"), "org", "pro");
        let store = Store::new(t.path().join("managed"));
        let a = store.save_claude(&p, None).unwrap();
        (t, store, a.key, a.dir)
    }
    #[tokio::test]
    async fn discarded_uncertain_refresh_never_replays_predecessor_after_restart() {
        let (_t,store,key,slot)=setup();
        let auth=CredentialDocument::read(&slot.join(".credentials.json")).unwrap();
        let dir=store.root.join("recovery/refresh").join(uuid::Uuid::new_v4().to_string());
        private_dir(&dir).unwrap();persist(&dir.join("predecessor"),&auth).unwrap();
        write_intent(&dir,&Intent{version:1,account_id:account_metadata::load(&slot).unwrap().id,state:"pending".into()}).unwrap();
        let id=crate::recovery::list(&store).unwrap()[0].id.clone();
        crate::recovery::discard_selected(&store,&id,true).unwrap();
        let coordinator=Arc::new(RefreshCoordinator::default());let transport=success();
        assert_eq!(coordinator.refresh(Store::new(store.root.clone()),key,transport.clone(),Arc::new(Owner(true)),100,true).await,RefreshState::NeedsLogin);
        assert_eq!(transport.calls.load(Ordering::SeqCst),0);
    }
    #[tokio::test]
    async fn active_session_owned_unknown_and_disabled_make_zero_calls() {
        let (_t, st, key, _) = setup();
        let c = Arc::new(RefreshCoordinator::default());
        let f = success();
        for _ in 0..3 {
            assert_eq!(
                c.refresh(
                    Store::new(st.root.clone()),
                    key.clone(),
                    f.clone(),
                    Arc::new(Owner(false)),
                    100,
                    true
                )
                .await,
                RefreshState::Deferred
            );
        }
        st.set_disabled(crate::domain::Service::Claude, &key, true)
            .unwrap();
        assert_eq!(
            c.refresh(st, key, f.clone(), Arc::new(Owner(true)), 100, true)
                .await,
            RefreshState::Deferred
        );
        assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn concurrent_refreshes_consume_once_and_preserve_unknown_fields() {
        let (_t, st, key, dir) = setup();
        let c = Arc::new(RefreshCoordinator::default());
        let f = success();
        let (a, b) = tokio::join!(
            c.refresh(
                Store::new(st.root.clone()),
                key.clone(),
                f.clone(),
                Arc::new(Owner(true)),
                100,
                true
            ),
            c.refresh(st, key, f.clone(), Arc::new(Owner(true)), 100, true)
        );
        assert_eq!(a, RefreshState::Refreshed);
        assert_eq!(b, RefreshState::Changed);
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        let saved = CredentialDocument::read(&dir.join(".credentials.json")).unwrap();
        assert!(saved.value["unknown"]["keep"] == true);
        assert!(super::super::grant_binding::private_since(&dir, &saved).is_some(), "a refreshed grant is bound to its slot");
        assert_eq!(
            saved.value["claudeAiOauth"]["expiresAt"].as_i64(),
            Some(3_700_000)
        );
    }
    #[tokio::test]
    async fn ambiguous_outcomes_block_replay_across_restart_without_secret_errors() {
        for (status, body) in [
            (500, json!({"error":"synthetic-secret"})),
            (200, json!({"access_token":"incomplete"})),
            (400, json!({"error":"other"})),
        ] {
            let (_t, st, key, _) = setup();
            let f = fake(status, body);
            for _ in 0..2 {
                let c = Arc::new(RefreshCoordinator::default());
                let r = c
                    .refresh(
                        Store::new(st.root.clone()),
                        key.clone(),
                        f.clone(),
                        Arc::new(Owner(true)),
                        100,
                        true,
                    )
                    .await;
                assert_eq!(r, RefreshState::RecoveryRequired);
                assert!(!serde_json::to_string(&r).unwrap().contains("synthetic"));
            }
            assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        }
    }
    #[tokio::test]
    async fn revoked_grant_and_invalid_client_remain_distinct() {
        for (code, state) in [
            ("invalid_grant", RefreshState::NeedsLogin),
            ("invalid_client", RefreshState::InvalidClient),
        ] {
            let (_t, st, key, _) = setup();
            let c = Arc::new(RefreshCoordinator::default());
            let f = fake(400, json!({"error":code}));
            assert_eq!(
                c.refresh(st, key, f, Arc::new(Owner(true)), 100, true)
                    .await,
                state
            );
        }
    }
    #[tokio::test]
    async fn cancellation_does_not_drop_a_sent_grants_successor() {
        let (_t, st, key, dir) = setup();
        let c = Arc::new(RefreshCoordinator::default());
        let f = success();
        let count = f.clone();
        let task = tokio::spawn(async move {
            c.refresh(st, key, f, Arc::new(Owner(true)), 100, true)
                .await
        });
        while count.calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        task.abort();
        tokio::time::sleep(Duration::from_millis(150)).await;
        let a = CredentialDocument::read(&dir.join(".credentials.json")).unwrap();
        assert!(a.bearer() == "synthetic-successor");
    }
    struct Deny {
        backup: bool,
    }
    impl Persistence for Deny {
        fn save(&self, path: &Path, auth: &CredentialDocument) -> Result<(), ()> {
            if path
                .file_name()
                .is_some_and(|s| s == ".credentials.json" || self.backup && s == "successor")
            {
                Err(())
            } else {
                persist(path, auth)
            }
        }
    }
    #[tokio::test]
    async fn failed_canonical_save_adopts_durable_successor_after_restart_without_post() {
        let (_t, st, key, dir) = setup();
        let f = success();
        let c = Arc::new(RefreshCoordinator {
            persistence: Arc::new(Deny { backup: false }),
            ..Default::default()
        });
        assert_eq!(
            c.refresh(
                Store::new(st.root.clone()),
                key.clone(),
                f.clone(),
                Arc::new(Owner(true)),
                100,
                true
            )
            .await,
            RefreshState::RecoveryRequired
        );
        let restarted = Arc::new(RefreshCoordinator::default());
        assert_eq!(
            restarted
                .refresh(st, key, f.clone(), Arc::new(Owner(true)), 100, true)
                .await,
            RefreshState::Refreshed
        );
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        assert!(
            CredentialDocument::read(&dir.join(".credentials.json"))
                .unwrap()
                .bearer()
                == "synthetic-successor"
        );
    }
    #[tokio::test]
    async fn both_writes_fail_keeps_memory_and_blocks_next_grant() {
        let (_t, st, key, _) = setup();
        let f = success();
        let c = Arc::new(RefreshCoordinator {
            persistence: Arc::new(Deny { backup: true }),
            ..Default::default()
        });
        for _ in 0..2 {
            assert_eq!(
                c.refresh(
                    Store::new(st.root.clone()),
                    key.clone(),
                    f.clone(),
                    Arc::new(Owner(true)),
                    100,
                    true
                )
                .await,
                RefreshState::RecoveryRequired
            );
        }
        assert_eq!(c.memory.lock().await.len(), 1);
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        assert!(!c.flush_memory().await);
        let mut c = Arc::try_unwrap(c).ok().unwrap();
        c.persistence = Arc::new(Files);
        assert!(c.flush_memory().await);
        assert!(c.memory.lock().await.is_empty());
    }
    #[test]
    fn expiry_uses_milliseconds_and_five_minute_skew() {
        let (_t, _, _, dir) = setup();
        let mut a = CredentialDocument::read(&dir.join(".credentials.json")).unwrap();
        a.value["claudeAiOauth"]["expiresAt"] = 400_001.into();
        assert!(!a.expires_soon(100));
        a.value["claudeAiOauth"]["expiresAt"] = 400_000.into();
        assert!(a.expires_soon(100));
    }
    struct Action(Box<dyn Fn() + Send + Sync>);
    impl RefreshTransport for Action {
        fn post<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<RefreshReply, ()>> {
            Box::pin(async move {
                (self.0)();
                Ok(RefreshReply {
                    status: 200,
                    body: serde_json::to_vec(
                        &json!({"access_token":"synthetic-successor","expires_in":3600}),
                    )
                    .unwrap(),
                })
            })
        }
    }
    #[tokio::test]
    async fn removal_during_request_never_resurrects_slot_and_successor_is_durable() {
        let (_t, st, key, dir) = setup();
        let removed = dir.clone();
        let transport = Arc::new(Action(Box::new(move || {
            fs::remove_dir_all(&removed).unwrap();
        })));
        let root = st.root.clone();
        let c = Arc::new(RefreshCoordinator::default());
        assert_eq!(
            c.refresh(st, key, transport, Arc::new(Owner(true)), 100, true)
                .await,
            RefreshState::RecoveryRequired
        );
        assert!(!dir.exists());
        let entry = fs::read_dir(root.join("recovery/refresh"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(CredentialDocument::read(&entry.join("successor")).is_ok());
    }
    #[tokio::test]
    async fn changed_canonical_generation_is_not_overwritten_after_post() {
        let (_t, st, key, dir) = setup();
        let path = dir.join(".credentials.json");
        let changed = path.clone();
        let transport = Arc::new(Action(Box::new(move || {
            let mut doc = CredentialDocument::read(&changed).unwrap();
            doc.value["claudeAiOauth"]["accessToken"] = "synthetic-external".into();
            persist(&changed, &doc).unwrap();
        })));
        let c = Arc::new(RefreshCoordinator::default());
        assert_eq!(
            c.refresh(st, key, transport, Arc::new(Owner(true)), 100, true)
                .await,
            RefreshState::RecoveryRequired
        );
        assert!(CredentialDocument::read(&path).unwrap().bearer() == "synthetic-external");
    }
    #[tokio::test]
    async fn http_request_holds_no_claude_file_locks() {
        let (t, st, key, _) = setup();
        let paths = fixture(&t.path().join("profile"), "org", "pro");
        let transport = Arc::new(Action(Box::new(move || {
            let lease =
                super::super::locks::ClaudeFileLocks::acquire(&paths, Duration::from_millis(50))
                    .unwrap();
            assert!(lease.healthy());
        })));
        let c = Arc::new(RefreshCoordinator::default());
        assert_eq!(
            c.refresh(st, key, transport, Arc::new(Owner(true)), 100, true)
                .await,
            RefreshState::Refreshed
        );
    }
    #[tokio::test]
    async fn corrupt_recovery_manifest_blocks_all_grants_without_erasing_backup() {
        let (_t, st, key, _) = setup();
        let root = st
            .root
            .join("recovery/refresh")
            .join(uuid::Uuid::new_v4().to_string());
        private_dir(&root).unwrap();
        fs::write(root.join("manifest.json"), b"corrupt").unwrap();
        fs::write(root.join("successor"), b"surviving-fixture").unwrap();
        let f = success();
        let c = Arc::new(RefreshCoordinator::default());
        assert_eq!(
            c.refresh(st, key, f.clone(), Arc::new(Owner(true)), 100, true)
                .await,
            RefreshState::RecoveryRequired
        );
        assert_eq!(f.calls.load(Ordering::SeqCst), 0);
        assert!(root.join("successor").exists());
    }
}
