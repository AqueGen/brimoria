use super::{
    credentials::{ClaudeIdentity, CredentialDocument, CredentialError, supported_storage},
    http::{ClaudeClient, Transport},
    locks::{ClaudeFileLocks, LockError},
    paths::ClaudePaths,
    refresh::{OperationLease, Ownership, RefreshCoordinator},
    sessions::{SessionState, Sessions},
    transaction::Transaction,
};
use crate::{
    account_metadata,
    domain::Service,
    store::{Store, StoreLease, StoredAccount, copy_atomic},
};
use futures::future::BoxFuture;
use std::{path::Path, sync::Arc, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccountError {
    Unsupported,
    Busy,
    SessionBusy,
    UnknownIdentity,
    Changed,
    NotFound,
    PreservationFailed,
    VerificationFailed,
    RecoveryRequired,
    Store,
    AlreadySaved,
}
impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unsupported => "Claude storage is unsupported on this platform",
            Self::Busy => "Claude account operation is busy; retry",
            Self::SessionBusy => "Claude session safety could not be confirmed; close sessions and retry",
            Self::UnknownIdentity => "Claude identity is unconfirmed; sign in and retry",
            Self::Changed => "Claude login changed; retry",
            Self::NotFound => "Claude account not saved",
            Self::PreservationFailed => "Could not preserve the outgoing Claude login",
            Self::VerificationFailed => {
                "Claude activation could not be verified; previous login restored"
            }
            Self::RecoveryRequired => "Claude recovery is required before retrying",
            Self::Store => "Claude account store unavailable",
            Self::AlreadySaved => "order.alreadySaved",
        })
    }
}
pub(crate) trait IdentityProbe: Send + Sync {
    fn profile<'a>(&'a self, auth: &'a CredentialDocument, now: i64) -> BoxFuture<'a, super::http::ReadResult<ClaudeIdentity>> {
        Box::pin(async move {
            let value=self.identity(auth).await.ok();
            let success=value.is_some();
            super::http::ReadResult {value,health:if success {super::http::Health::Fresh} else {super::http::Health::Unavailable},request:super::http::RequestMetadata {operation:super::http::Operation::Profile,source:super::http::Source::OAuthProfile,timestamp:now,outcome:if success {None} else {Some(super::http::Failure::Unavailable)},status:None,last_success:success.then_some(now),retry_at:None}}
        })
    }
    fn identity<'a>(
        &'a self,
        auth: &'a CredentialDocument,
    ) -> BoxFuture<'a, Result<ClaudeIdentity, AccountError>>;
}
impl<T: Transport> IdentityProbe for ClaudeClient<T> {
    fn profile<'a>(&'a self, auth: &'a CredentialDocument, now: i64) -> BoxFuture<'a, super::http::ReadResult<ClaudeIdentity>> {Box::pin(ClaudeClient::profile(self,auth,now))}
    fn identity<'a>(
        &'a self,
        auth: &'a CredentialDocument,
    ) -> BoxFuture<'a, Result<ClaudeIdentity, AccountError>> {
        Box::pin(async move {
            self.profile(auth, super::now())
                .await
                .value
                .ok_or(AccountError::UnknownIdentity)
        })
    }
}

pub(crate) struct ClaudeAccounts {
    pub(crate) store: Store,
    pub(crate) live: ClaudePaths,
    pub(crate) coordinator: Arc<RefreshCoordinator>,
    pub(crate) probe: Arc<dyn IdentityProbe>,
    pub(crate) sessions: Arc<dyn Sessions>,
}

impl ClaudeAccounts {
    pub(crate) async fn rollback_interrupted(self: &Arc<Self>, id: String, history: Option<Arc<crate::journal::SwitchHistory>>) -> Result<(), AccountError> {
        supported_storage().map_err(|_| AccountError::Unsupported)?;
        let this=self.clone();
        tokio::spawn(async move {
            let _gate=this.coordinator.gate.lock().await;
            if this.coordinator.closed.load(std::sync::atomic::Ordering::SeqCst) {return Err(AccountError::Busy);}
            let _lease=OperationLease::acquire(&this.store).map_err(|_|AccountError::Busy)?;
            let _revision=super::refresh::RevisionGuard::new(&this.coordinator);
            let (group,dir)=crate::recovery::resolve(&this.store,&id).map_err(|_|AccountError::RecoveryRequired)?;
            if group != "switch" {return Err(AccountError::RecoveryRequired);}
            let tx=Transaction::open(&this.live,&dir).map_err(|_|AccountError::RecoveryRequired)?;
            this.clear(None)?;
            let mut target = None;
            if let Ok(old)=CredentialDocument::read(&dir.join("old-credentials")) {
                let local=old.identity(&dir.join("old-config")).map_err(|_|AccountError::UnknownIdentity)?;
                let actual=this.probe.identity(&old).await?;
                if !actual.same_owner(&local) {return Err(AccountError::UnknownIdentity);}
                let slot=this.store.claude_accounts().map_err(|_|AccountError::Store)?.into_iter().find(|a| {
                    account_metadata::load(&a.dir).is_ok_and(|m|m.claude_identity.is_some_and(|id|id.same_owner(&actual)))
                        && CredentialDocument::read(&a.dir.join(".credentials.json")).is_ok_and(|a|a.same_as(&old))
                }).ok_or(AccountError::Changed)?;
                this.clear(Some(&slot.dir))?;
                super::grant_binding::invalidate(&slot.dir, &old).map_err(|_|AccountError::Store)?;
                target = account_metadata::load(&slot.dir).ok().map(|metadata| metadata.id);
            }
            this.clear(None)?;
            if let Some(history) = &history {
                let source = CredentialDocument::read(&dir.join("new-credentials")).ok()
                    .and_then(|auth| auth.identity(&dir.join("new-config")).ok())
                    .and_then(|owner| this.saved_owner_id(&owner));
                let changed = tx.rollback_recorded(|changed, matches_new| {
                    if changed { history.prepare(source.filter(|_| matches_new), target); }
                }).map_err(|_|AccountError::RecoveryRequired)?;
                if changed { history.committed(); } else { history.unsuccessful(false, false); }
            } else {
                tx.rollback().map_err(|_|AccountError::RecoveryRequired)?;
            }
            crate::recovery::discard(&this.store,&id,true).map_err(|_|AccountError::RecoveryRequired)
        }).await.map_err(|_|AccountError::RecoveryRequired)?
    }
    pub(crate) async fn recover_backup(self: &Arc<Self>, id: String, account_id: String) -> Result<(), AccountError> {
        supported_storage().map_err(|_| AccountError::Unsupported)?;
        let this = self.clone();
        tokio::spawn(async move {
            let _gate = this.coordinator.gate.lock().await;
            if this.coordinator.closed.load(std::sync::atomic::Ordering::SeqCst) {return Err(AccountError::Busy);}
            let _lease = OperationLease::acquire(&this.store).map_err(|_| AccountError::Busy)?;
            let _revision = super::refresh::RevisionGuard::new(&this.coordinator);
            let (group, dir) = crate::recovery::resolve(&this.store, &id).map_err(|_| AccountError::RecoveryRequired)?;
            let slot = this.store.claude_accounts().map_err(|_| AccountError::Store)?.into_iter()
                .find(|a| account_metadata::load(&a.dir).is_ok_and(|m| m.id.to_string() == account_id)).ok_or(AccountError::NotFound)?;
            let current = CredentialDocument::read(&slot.dir.join(".credentials.json")).map_err(|_| AccountError::UnknownIdentity)?;
            let candidate_path = match group.as_str() {"refresh"=>dir.join("successor"), "unclaimed"=>dir.join("credentials"), _=>return Err(AccountError::RecoveryRequired)};
            let candidate = CredentialDocument::read(&candidate_path).map_err(|_| AccountError::RecoveryRequired)?;
            let mut origin = None;
            if group == "refresh" {
                let manifest = super::credentials::read_object(&dir.join("manifest.json")).map_err(|_| AccountError::RecoveryRequired)?;
                if manifest["version"] != 1 || manifest["account_id"].as_str() != Some(account_id.as_str()) || manifest["state"] != "pending" {return Err(AccountError::RecoveryRequired);}
                let predecessor = CredentialDocument::read(&dir.join("predecessor")).map_err(|_| AccountError::RecoveryRequired)?;
                if !current.same_as(&predecessor) && !current.same_as(&candidate) {return Err(AccountError::Changed);}
                origin = Some(predecessor);
            } else if !current.same_as(&candidate) {return Err(AccountError::Changed);}
            if !this.adoption_permits(&slot.dir, &current, &candidate).await {return Err(AccountError::SessionBusy);}
            let published = origin.is_some() && current.same_as(&candidate);
            if !published && !this.successor_matches(&slot.dir, &candidate).await {return Err(AccountError::UnknownIdentity);}
            if !CredentialDocument::read(&candidate_path).is_ok_and(|a| a.same_as(&candidate)) || !this.adoption_permits(&slot.dir, &current, &candidate).await {return Err(AccountError::Changed);}
            this.coordinator.publish(&slot.dir, &current, &candidate, origin.as_ref().unwrap_or(&current)).map_err(|_| AccountError::RecoveryRequired)?;
            if !CredentialDocument::read(&slot.dir.join(".credentials.json")).is_ok_and(|a| a.same_as(&candidate)) {return Err(AccountError::RecoveryRequired);}
            crate::recovery::discard(&this.store, &id, true).map_err(|_| AccountError::RecoveryRequired)?;
            this.coordinator.forget_backup(&dir).await;
            Ok(())
        }).await.map_err(|_| AccountError::RecoveryRequired)?
    }
    fn pending_activation(&self) -> Result<(), AccountError> {
        match std::fs::read_dir(self.store.root.join("recovery/refresh")) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.map_err(|_| AccountError::RecoveryRequired)?;
                    let manifest =
                        super::credentials::read_object(&entry.path().join("manifest.json"))
                            .map_err(|_| AccountError::RecoveryRequired)?;
                    if !matches!(
                        manifest["state"].as_str(),
                        Some("invalid_grant" | "invalid_client")
                    ) {
                        return Err(AccountError::RecoveryRequired);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(AccountError::RecoveryRequired),
        }
        let unclaimed = self.store.root.join("recovery/unclaimed");
        match std::fs::read_dir(&unclaimed) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return Err(AccountError::RecoveryRequired);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(AccountError::RecoveryRequired),
        }
        match std::fs::read_dir(self.store.root.join("recovery/switch")) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.map_err(|_| AccountError::RecoveryRequired)?;
                    let manifest =
                        super::credentials::read_object(&entry.path().join("manifest.json"))
                            .map_err(|_| AccountError::RecoveryRequired)?;
                    if !matches!(manifest["phase"].as_str(), Some("Published" | "RolledBack")) {
                        return Err(AccountError::RecoveryRequired);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(AccountError::RecoveryRequired),
        }
        Ok(())
    }
    fn clear(&self, slot: Option<&Path>) -> Result<(), AccountError> {
        let mut homes = vec![self.live.config_home.as_path()];
        if let Some(p) = slot {
            homes.push(p);
        }
        if self.sessions.state(&homes) == SessionState::Clear {
            Ok(())
        } else {
            Err(AccountError::SessionBusy)
        }
    }
    fn clear_for_refresh(&self, slot: &Path, auth: &CredentialDocument) -> Result<(), AccountError> {
        let live = self.live.config_home.as_path();
        let state = match self.private_since(slot, auth) {
            Some(ms) => self.sessions.state_before(&[slot], &[live], ms),
            None => self.sessions.state(&[live, slot]),
        };
        if state == SessionState::Clear { Ok(()) } else { Err(AccountError::SessionBusy) }
    }
    fn private_since(&self, slot: &Path, auth: &CredentialDocument) -> Option<i64> {
        super::grant_binding::private_since(slot, auth).or_else(|| {
            let live = CredentialDocument::read(&self.live.credentials).ok()?;
            if live.same_lineage(auth) {
                return None;
            }
            let modified = std::fs::metadata(&self.live.credentials).ok()?.modified().ok()?;
            Some(modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64)
        })
    }
    pub(crate) fn find(&self, key: &str) -> Result<StoredAccount, AccountError> {
        self.store
            .claude_accounts()
            .map_err(|_| AccountError::Store)?
            .into_iter()
            .find(|a| a.key == key)
            .ok_or(AccountError::NotFound)
    }
    pub(super) async fn verified(
        &self,
        paths: &ClaudePaths,
    ) -> Result<(CredentialDocument, ClaudeIdentity), AccountError> {
        let (auth, local) = Self::local_login(paths)?;
        self.verify_login(paths, auth, local).await
    }

    fn local_login(paths: &ClaudePaths) -> Result<(CredentialDocument, ClaudeIdentity), AccountError> {
        let auth = CredentialDocument::read(&paths.credentials)
            .map_err(|_| AccountError::UnknownIdentity)?;
        let local = auth.identity(&paths.global_config)
            .map_err(|_| AccountError::UnknownIdentity)?;
        Ok((auth, local))
    }

    async fn verify_login(
        &self,
        paths: &ClaudePaths,
        auth: CredentialDocument,
        local: ClaudeIdentity,
    ) -> Result<(CredentialDocument, ClaudeIdentity), AccountError> {
        let remote = self.probe.identity(&auth).await;
        if !CredentialDocument::read(&paths.credentials).is_ok_and(|current| current.same_as(&auth))
            || !auth
                .identity(&paths.global_config)
                .is_ok_and(|current| current.same_owner(&local))
        {
            return Err(AccountError::Changed);
        }
        let remote = remote?;
        if !remote.same_owner(&local) {
            return Err(AccountError::UnknownIdentity);
        }
        Ok((auth, remote))
    }
    fn unclaimed(&self) -> Result<(), AccountError> {
        let locks = super::locks::ClaudeFileLocks::acquire(
            &self.live,
            std::time::Duration::from_millis(250),
        )
        .map_err(|_| AccountError::PreservationFailed)?;
        let dir = self
            .store
            .root
            .join("recovery")
            .join("unclaimed")
            .join(uuid::Uuid::new_v4().to_string());
        super::private_fs::private_dir(&dir).map_err(|_| AccountError::PreservationFailed)?;
        copy_atomic(&self.live.credentials, &dir.join("credentials"))
            .map_err(|_| AccountError::PreservationFailed)?;
        if self.live.global_config.exists() {
            copy_atomic(&self.live.global_config, &dir.join("config"))
                .map_err(|_| AccountError::PreservationFailed)?;
        }
        if !locks.healthy() {
            return Err(AccountError::PreservationFailed);
        }
        Err(AccountError::RecoveryRequired)
    }
    async fn save_inner(&self, alias: Option<&str>, new_only: bool) -> Result<StoredAccount, AccountError> {
        self.clear(None)?;
        let (auth, identity) = self.verified(&self.live).await?;
        self.clear(None)?;
        match self.store.enroll_claude(&self.live, alias, Some((&auth, &identity)), new_only) {
            Ok(saved) => super::grant_binding::record(&saved.dir, &auth, None)
                .map(|()| saved)
                .map_err(|_| AccountError::PreservationFailed),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let unbound = self.store.claude_accounts().unwrap_or_default().into_iter().find(|a| {
                    crate::account_metadata::load(&a.dir).is_ok_and(|m| m.claude_identity.is_some_and(|i| i.same_owner(&identity)))
                        && CredentialDocument::read(&a.dir.join(".credentials.json")).is_ok_and(|c| c.same_as(&auth))
                        && !super::grant_binding::bound(&a.dir, &auth)
                });
                if let Some(slot) = unbound {
                    super::grant_binding::record(&slot.dir, &auth, None).map_err(|_| AccountError::PreservationFailed)?;
                }
                Err(AccountError::AlreadySaved)
            }
            Err(_) => Err(AccountError::PreservationFailed),
        }
    }
    #[cfg(all(test, windows))]
    pub(crate) async fn save_live(
        self: &Arc<Self>,
        alias: Option<String>,
    ) -> Result<StoredAccount, AccountError> {
        self.enroll_live(alias, false).await
    }

    pub(crate) async fn enroll_live(
        self: &Arc<Self>,
        alias: Option<String>,
        new_only: bool,
    ) -> Result<StoredAccount, AccountError> {
        supported_storage().map_err(|_| AccountError::Unsupported)?;
        let this = self.clone();
        tokio::spawn(async move {
            let _gate = this.coordinator.gate.lock().await;
            if this
                .coordinator
                .closed
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(AccountError::Busy);
            }
            let _lease = OperationLease::acquire(&this.store).map_err(|_| AccountError::Busy)?;
            let _revision = super::refresh::RevisionGuard::new(&this.coordinator);
            this.save_inner(alias.as_deref(), new_only).await
        })
        .await
        .map_err(|_| AccountError::RecoveryRequired)?
    }
    #[cfg(test)]
    pub(crate) async fn switch_to(self: &Arc<Self>, key: String) -> Result<(), AccountError> {
        self.switch_checked(key, None, |_, _| Ok(())).await.map(|_| ())
    }

    async fn switch_locks(
        &self,
        target: &ClaudePaths,
    ) -> Result<(StoreLease, ClaudeFileLocks), AccountError> {
        let started = std::time::Instant::now();
        let timeout = Duration::from_secs(9);
        loop {
            let lease = self.store.mutation().map_err(|_| AccountError::Busy)?;
            let wait = Duration::from_millis(250).min(timeout.saturating_sub(started.elapsed()));
            match ClaudeFileLocks::acquire_profiles(&self.live, Some(target), wait) {
                Ok(locks) => return Ok((lease, locks)),
                Err(LockError::Busy) if started.elapsed() < timeout => (),
                Err(_) => return Err(AccountError::Busy),
            }
            drop(lease);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[cfg(test)]
    pub(crate) async fn switch_checked(
        self: &Arc<Self>,
        key: String,
        expected_revision: Option<u64>,
        check: impl Fn(&StoredAccount, Option<&(CredentialDocument, ClaudeIdentity)>) -> Result<(), AccountError> + Send + 'static,
    ) -> Result<bool, AccountError> {
        self.switch_recorded(key, expected_revision, None, check).await
    }

    pub(crate) async fn switch_recorded(
        self: &Arc<Self>,
        key: String,
        expected_revision: Option<u64>,
        history: Option<Arc<crate::journal::SwitchHistory>>,
        check: impl Fn(&StoredAccount, Option<&(CredentialDocument, ClaudeIdentity)>) -> Result<(), AccountError> + Send + 'static,
    ) -> Result<bool, AccountError> {
        supported_storage().map_err(|_| AccountError::Unsupported)?;
        let this = self.clone();
        tokio::spawn(async move {
            let _gate = this.coordinator.gate.lock().await;
            if this
                .coordinator
                .closed
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(AccountError::Busy);
            }
            let _lease = OperationLease::acquire(&this.store).map_err(|_| AccountError::Busy)?;
            if expected_revision.is_some_and(|revision| this.coordinator.revision.load(std::sync::atomic::Ordering::SeqCst) != revision) {
                return Err(AccountError::Changed);
            }
            let _revision = super::refresh::RevisionGuard::new(&this.coordinator);
            this.pending_activation()?;
            let target = this.find(&key)?;
            if target.disabled {
                return Err(AccountError::Changed);
            }
            let target_paths = ClaudePaths {
                config_home: target.dir.clone(),
                credentials: target.dir.join(".credentials.json"),
                global_config: target.dir.join("oauth-account.json"),
            };
            let target_auth = CredentialDocument::read(&target_paths.credentials)
                .map_err(|_| AccountError::UnknownIdentity)?;
            match CredentialDocument::read(&target.dir.join(".refresh-refused")) {
                Ok(refused) if target_auth.same_lineage(&refused) => return Err(AccountError::RecoveryRequired),
                Ok(_) | Err(CredentialError::Absent) => (),
                Err(_) => return Err(AccountError::RecoveryRequired),
            }
            let metadata = account_metadata::load(&target.dir).map_err(|_| AccountError::Store)?;
            let expected = metadata.claude_identity.ok_or(AccountError::UnknownIdentity)?;
            if !this
                .probe
                .identity(&target_auth)
                .await?
                .same_owner(&expected)
            {
                return Err(AccountError::UnknownIdentity);
            }
            let root = this.store.root.join("recovery").join("switch");
            super::private_fs::private_dir(&root).map_err(|_| AccountError::Store)?;
            for path in [
                Some(this.live.config_home.as_path()),
                this.live.credentials.parent(),
                this.live.global_config.parent(),
            ]
            .into_iter()
            .flatten()
            {
                match std::fs::metadata(path) {
                    Ok(m) if m.is_dir() => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        super::private_fs::private_dir(path).map_err(|_| AccountError::Store)?
                    }
                    _ => return Err(AccountError::Store),
                }
            }
            let mut retries = 2;
            let mut outgoing_owner = None;
            let mut released = None;
            let transaction_dir = loop {
                let verification = match Self::local_login(&this.live) {
                    Ok((auth, local)) => {
                        let owner = outgoing_owner.get_or_insert_with(|| local.clone());
                        if !local.same_owner(owner) {
                            return Err(AccountError::Changed);
                        }
                        this.verify_login(&this.live, auth, local).await
                    }
                    Err(error) => Err(error),
                };
                let before = match verification {
                    Ok(pair) => Some(pair),
                    Err(AccountError::Changed) if expected_revision.is_none() && retries > 0 => {
                        retries -= 1;
                        continue;
                    }
                    Err(AccountError::Changed) => return Err(AccountError::Changed),
                    Err(_) if matches!(CredentialDocument::read(&this.live.credentials), Err(CredentialError::Absent)) => {
                        if outgoing_owner.is_some() {
                            return Err(AccountError::Changed);
                        }
                        None
                    }
                    Err(_) if expected_revision.is_some() => return Err(AccountError::UnknownIdentity),
                    Err(_) => return this.unclaimed().map(|_| false),
                };
                check(&target, before.as_ref())?;

                let (_store_lease, locks) = this.switch_locks(&target_paths).await?;
                if !CredentialDocument::read(&target_paths.credentials).is_ok_and(|auth| auth.same_as(&target_auth)) {
                    return Err(AccountError::Changed);
                }
                match (before.as_ref(), CredentialDocument::read(&this.live.credentials)) {
                    (Some((auth, owner)), Ok(current)) if current.identity(&this.live.global_config).is_ok_and(|id| id.same_owner(owner)) => {
                        if !current.same_as(auth) {
                            if expected_revision.is_some() || retries == 0 {
                                return Err(AccountError::Changed);
                            }
                            retries -= 1;
                            continue;
                        }
                    }
                    (None, Err(CredentialError::Absent)) => (),
                    _ => return Err(AccountError::Changed),
                }
                check(&target, before.as_ref())?;
                let source = history.as_ref().and_then(|_| before.as_ref())
                    .and_then(|(_, owner)| this.saved_owner_id(owner));
                if let Some((auth, owner)) = &before {
                    if owner.same_owner(&expected) {
                        return Ok(false);
                    }
                    let slot = this.store.capture_claude_locked(&this.live, None, Some((auth, owner)), &locks)
                        .map_err(|_| AccountError::PreservationFailed)?;
                    released = Some((slot.dir, CredentialDocument { value: auth.value.clone() }));
                }

                let mut tx = Transaction::prepare_switch(
                    &this.live,
                    &target_paths,
                    &root,
                    super::transaction::Expected {
                        live: before.as_ref().map(|(auth, id)| (auth, id)),
                        target: (&target_auth, &expected),
                    },
                    &locks,
                )
                .map_err(|_| AccountError::RecoveryRequired)?;
                if let Err(error) = check(&target, before.as_ref()) {
                    tx.rollback_locked(&locks).map_err(|_| AccountError::RecoveryRequired)?;
                    return Err(error);
                }
                if let Some(history) = &history { history.prepare(source, Some(metadata.id)); }
                if super::grant_binding::invalidate(&target_paths.config_home, &target_auth).is_err() {
                    tx.rollback_locked(&locks).map_err(|_| AccountError::RecoveryRequired)?;
                    return Err(AccountError::Store);
                }
                if tx.publish_locked(&locks).is_err() {
                    Transaction::open(&this.live, tx.directory())
                        .and_then(|mut tx| tx.rollback_locked(&locks))
                        .map_err(|_| AccountError::RecoveryRequired)?;
                    return Err(AccountError::VerificationFailed);
                }
                break tx.directory().to_path_buf();
            };
            let mut landed = this.verified(&this.live).await;
            for _ in 0..2 {
                if !matches!(landed, Err(AccountError::Changed)) {
                    break;
                }
                landed = this.verified(&this.live).await;
            }
            if !landed.is_ok_and(|(_, id)| id.same_owner(&expected)) {
                Transaction::open(&this.live, &transaction_dir)
                    .and_then(Transaction::rollback)
                    .map_err(|_| AccountError::RecoveryRequired)?;
                return Err(AccountError::VerificationFailed);
            }
            if let Some(history) = &history { history.committed(); }
            if let Some((slot, auth)) = released {
                let _ = super::grant_binding::record(&slot, &auth, Some(super::grant_binding::now_ms()));
            }
            Ok(true)
        })
        .await
        .map_err(|_| AccountError::RecoveryRequired)?
    }

    fn saved_owner_id(&self, owner: &ClaudeIdentity) -> Option<uuid::Uuid> {
        self.store.claude_accounts().ok()?.into_iter().find_map(|slot| {
            let metadata = account_metadata::load(&slot.dir).ok()?;
            metadata.claude_identity.is_some_and(|stored| stored.same_owner(owner)).then_some(metadata.id)
        })
    }
    pub(crate) async fn remove(self: &Arc<Self>, key: String) -> Result<(), AccountError> {
        let this = self.clone();
        tokio::spawn(async move {
            let _gate = this.coordinator.gate.lock().await;
            if this
                .coordinator
                .closed
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(AccountError::Busy);
            }
            let _lease = OperationLease::acquire(&this.store).map_err(|_| AccountError::Busy)?;
            let _revision = super::refresh::RevisionGuard::new(&this.coordinator);
            let a = this.find(&key)?;
            this.clear(Some(&a.dir))?;
            this.store
                .remove(Service::Claude, &key)
                .map_err(|_| AccountError::Store)
        })
        .await
        .map_err(|_| AccountError::RecoveryRequired)?
    }
    pub(crate) async fn set_disabled(
        self: &Arc<Self>,
        key: String,
        on: bool,
    ) -> Result<(), AccountError> {
        let _gate = self.coordinator.gate.lock().await;
        if self
            .coordinator
            .closed
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(AccountError::Busy);
        }
        let _lease = OperationLease::acquire(&self.store).map_err(|_| AccountError::Busy)?;
        self.find(&key)?;
        let _revision = super::refresh::RevisionGuard::new(&self.coordinator);
        self.store
            .set_disabled(Service::Claude, &key, on)
            .map_err(|_| AccountError::Store)
    }
}

impl Ownership for ClaudeAccounts {
    fn adoption_permits<'a>(&'a self, slot: &'a Path, auth: &'a CredentialDocument, successor: &'a CredentialDocument) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            if self.clear_for_refresh(slot, auth).is_err() {return false;}
            let Ok(meta) = account_metadata::load(slot) else {return false;};
            let Some(id) = meta.claude_identity else {return false;};
            match CredentialDocument::read(&self.live.credentials) {
                Ok(live) => {
                    if live.same_lineage(auth) || live.same_lineage(successor) {return false;}
                    let Ok((current, active)) = self.verified(&self.live).await else {return false;};
                    if active.same_owner(&id) || current.same_lineage(auth) || current.same_lineage(successor) {return false;}
                }
                Err(CredentialError::Absent) => (),
                Err(_) => return false,
            }
            self.clear_for_refresh(slot, auth).is_ok() && CredentialDocument::read(&slot.join(".credentials.json")).is_ok_and(|a| a.same_as(auth))
        })
    }
    fn successor_matches<'a>(
        &'a self,
        slot: &'a Path,
        auth: &'a CredentialDocument,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let Ok(meta) = account_metadata::load(slot) else {
                return false;
            };
            let Some(expected) = meta.claude_identity else {
                return false;
            };
            self.probe
                .identity(auth)
                .await
                .is_ok_and(|id| id.same_owner(&expected))
        })
    }
    fn permits<'a>(&'a self, slot: &'a Path, auth: &'a CredentialDocument) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            if self.clear_for_refresh(slot, auth).is_err() {
                return false;
            }
            let Ok(meta) = account_metadata::load(slot) else {
                return false;
            };
            let Some(id) = meta.claude_identity else {
                return false;
            };
            if auth.expired(crate::poller::unix_now()) {
                if !super::grant_binding::bound(slot, auth) {
                    return false;
                }
            } else {
                let Ok(actual) = self.probe.identity(auth).await else {
                    return false;
                };
                if !actual.same_owner(&id) {
                    return false;
                }
            }
            match CredentialDocument::read(&self.live.credentials) {
                Ok(live) => {
                    if live.same_lineage(auth) {
                        return false;
                    }
                    let Ok((current, active)) = self.verified(&self.live).await else {
                        return false;
                    };
                    if active.same_owner(&id) || current.same_lineage(auth) {
                        return false;
                    }
                }
                Err(CredentialError::Absent) => (),
                Err(_) => return false,
            }
            self.clear_for_refresh(slot, auth).is_ok()
                && CredentialDocument::read(&slot.join(".credentials.json"))
                    .is_ok_and(|a| a.same_as(auth))
        })
    }
}

#[cfg(all(test, windows))]
pub(crate) mod tests {
    use super::*;
    use crate::claude::{credentials::read_object, credentials::tests::fixture};
    use crate::store::write_atomic;
    use std::{
        fs,
        sync::atomic::{AtomicUsize, Ordering},
    };
    pub(crate) struct Clear;
    impl Sessions for Clear {
        fn state(&self, _: &[&Path]) -> SessionState {
            SessionState::Clear
        }
    }
    pub(crate) struct Probe {
        pub calls: AtomicUsize,
        pub fail_at: usize,
    }
    impl IdentityProbe for Probe {
        fn identity<'a>(
            &'a self,
            a: &'a CredentialDocument,
        ) -> BoxFuture<'a, Result<ClaudeIdentity, AccountError>> {
            Box::pin(async move {
                if self.calls.fetch_add(1, Ordering::SeqCst) + 1 == self.fail_at {
                    return Err(AccountError::UnknownIdentity);
                }
                Ok(ClaudeIdentity {
                    account_uuid: "account-1".into(),
                    organization_uuid: a.value["fixtureOrg"]
                        .as_str()
                        .ok_or(AccountError::UnknownIdentity)?
                        .into(),
                    email: Some("same@example.test".into()),
                    subscription: Some("pro".into()),
                })
            })
        }
    }
    pub(crate) fn profile(home: &Path, org: &str) -> ClaudePaths {
        let p = fixture(home, org, "pro");
        let mut a = read_object(&p.credentials).unwrap();
        a["fixtureOrg"] = org.into();
        a["claudeAiOauth"]["accessToken"] = format!("synthetic-{org}").into();
        a["claudeAiOauth"]["refreshToken"] = format!("synthetic-grant-{org}").into();
        write_atomic(&p.credentials, &serde_json::to_vec(&a).unwrap()).unwrap();
        p
    }
    pub(crate) fn setup(root: &Path, fail_at: usize) -> (Arc<ClaudeAccounts>, StoredAccount) {
        let live = profile(&root.join("live"), "org-a");
        let target = profile(&root.join("target"), "org-b");
        let store = Store::new(root.join("managed"));
        let a = store.save_claude(&target, None).unwrap();
        (
            Arc::new(ClaudeAccounts {
                store,
                live,
                coordinator: Arc::new(RefreshCoordinator::default()),
                probe: Arc::new(Probe {
                    calls: AtomicUsize::new(0),
                    fail_at,
                }),
                sessions: Arc::new(Clear),
            }),
            a,
        )
    }
    #[tokio::test]
    async fn same_email_switch_records_verified_distinct_workspace_slots() {
        let temp = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(temp.path(), usize::MAX);
        let outgoing = accounts.save_live(None).await.unwrap();
        let source_id = account_metadata::load(&outgoing.dir).unwrap().id;
        let target_id = account_metadata::load(&target.dir).unwrap().id;
        let journal = Arc::new(crate::journal::Journal::open(temp.path().join("journal.sqlite")));
        let history = journal.switch(Service::Claude, crate::journal::Reason::Named);
        assert_eq!(accounts.switch_recorded(target.key, None, Some(history), |_, _| Ok(())).await, Ok(true));
        journal.close();
        let now = crate::poller::unix_now();
        let query = serde_json::from_value(serde_json::json!({"from":now-60,"until":now,"limit":20})).unwrap();
        let page = journal.query(query).unwrap();
        assert_eq!(page.records.len(), 1);
        assert_eq!((page.records[0].account, page.records[0].target), (Some(source_id), Some(target_id)));
        assert!(matches!(page.records[0].kind, crate::journal::Kind::Switch { reason: crate::journal::Reason::Named, .. }));
    }

    #[tokio::test]
    async fn named_switch_does_not_activate_a_disabled_target() {
        let temp = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(temp.path(), usize::MAX);
        let original = std::fs::read(&accounts.live.credentials).unwrap();
        accounts.set_disabled(target.key.clone(), true).await.unwrap();
        assert_eq!(accounts.switch_to(target.key).await, Err(AccountError::Changed));
        assert!(std::fs::read(&accounts.live.credentials).unwrap() == original);
    }

    #[tokio::test]
    async fn unsaved_outgoing_is_preserved_with_latest_rotation_and_config_survives() {
        let t = tempfile::tempdir().unwrap();
        let (a, target) = setup(t.path(), 0);
        let mut fresh = read_object(&a.live.credentials).unwrap();
        fresh["claudeAiOauth"]["refreshToken"] = "synthetic-rotated".into();
        write_atomic(&a.live.credentials, &serde_json::to_vec(&fresh).unwrap()).unwrap();
        let target_auth = CredentialDocument::read(&target.dir.join(".credentials.json")).unwrap();
        super::super::grant_binding::record(&target.dir, &target_auth, Some(1)).unwrap();
        a.switch_to(target.key.clone()).await.unwrap();
        let slots = a.store.claude_accounts().unwrap();
        assert_eq!(slots.len(), 2);
        assert!(super::super::grant_binding::bound(&target.dir, &target_auth), "activation keeps the identity proof");
        assert_eq!(super::super::grant_binding::private_since(&target.dir, &target_auth), None, "activation ends exclusivity");
        let outgoing = slots.iter().find(|s| s.key != target.key).unwrap();
        assert!(read_object(&outgoing.dir.join(".credentials.json")).unwrap() == fresh);
        let released = super::super::grant_binding::private_since(&outgoing.dir, &CredentialDocument { value: fresh.clone() }).unwrap();
        let live_replaced = fs::metadata(&a.live.credentials).unwrap().modified().unwrap()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        assert!(released >= live_replaced, "the outgoing grant is dated from after the live file was replaced");
        let config = read_object(&a.live.global_config).unwrap();
        assert!(config["projects"]["keep"] == true);
        assert!(
            CredentialDocument::read(&a.live.credentials)
                .unwrap()
                .identity(&a.live.global_config)
                .unwrap()
                .organization_uuid
                == "org-b"
        );
    }
    #[tokio::test]
    async fn unconfirmed_landed_identity_rolls_back_without_losing_outgoing() {
        let t = tempfile::tempdir().unwrap();
        let (a, target) = setup(t.path(), 3);
        let before = fs::read(&a.live.credentials).unwrap();
        assert_eq!(
            a.switch_to(target.key).await,
            Err(AccountError::VerificationFailed)
        );
        assert!(fs::read(&a.live.credentials).unwrap() == before);
    }
    #[tokio::test]
    async fn active_and_same_lineage_saved_copies_never_qualify_for_refresh() {
        let t = tempfile::tempdir().unwrap();
        let (a, target) = setup(t.path(), 0);
        let live = a.store.save_claude(&a.live, None).unwrap();
        let auth = CredentialDocument::read(&live.dir.join(".credentials.json")).unwrap();
        assert!(!a.permits(&live.dir, &auth).await);
        let inactive = CredentialDocument::read(&target.dir.join(".credentials.json")).unwrap();
        assert!(a.permits(&target.dir, &inactive).await);
        let mut shared = inactive.value.clone();
        shared["claudeAiOauth"]["refreshToken"] =
            auth.value["claudeAiOauth"]["refreshToken"].clone();
        write_atomic(
            &target.dir.join(".credentials.json"),
            &serde_json::to_vec(&shared).unwrap(),
        )
        .unwrap();
        assert!(
            !a.permits(&target.dir, &CredentialDocument { value: shared })
                .await
        );
    }
    #[tokio::test]
    async fn an_expired_saved_copy_can_refresh_without_a_profile_probe() {
        struct ExpiredFails;
        impl IdentityProbe for ExpiredFails {
            fn identity<'a>(&'a self, a: &'a CredentialDocument) -> BoxFuture<'a, Result<ClaudeIdentity, AccountError>> {
                Box::pin(async move {
                    if a.expired(crate::poller::unix_now()) { return Err(AccountError::UnknownIdentity); }
                    Probe { calls: AtomicUsize::new(0), fail_at: usize::MAX }.identity(a).await
                })
            }
        }
        let t = tempfile::tempdir().unwrap();
        let live = profile(&t.path().join("live"), "org-a");
        let saved = profile(&t.path().join("target"), "org-b");
        let store = Store::new(t.path().join("managed"));
        let target = store.save_claude(&saved, None).unwrap();
        let a = ClaudeAccounts { store, live, coordinator: Arc::new(RefreshCoordinator::default()), probe: Arc::new(ExpiredFails), sessions: Arc::new(Clear) };
        let mut expired = read_object(&target.dir.join(".credentials.json")).unwrap();
        expired["claudeAiOauth"]["expiresAt"] = 1_000.into();
        write_atomic(&target.dir.join(".credentials.json"), &serde_json::to_vec(&expired).unwrap()).unwrap();
        let expired = CredentialDocument { value: expired };
        assert!(!a.permits(&target.dir, &expired).await, "no binding, no probe-less refresh");
        let mut other = expired.value.clone();
        other["claudeAiOauth"]["refreshToken"] = "another-accounts-grant".into();
        super::super::grant_binding::record(&target.dir, &CredentialDocument { value: other.clone() }, Some(1)).unwrap();
        assert!(!a.permits(&target.dir, &expired).await, "a binding for another grant does not count");
        super::super::grant_binding::record(&target.dir, &expired, Some(1)).unwrap();
        assert!(a.permits(&target.dir, &expired).await);
        write_atomic(&target.dir.join(".credentials.json"), &serde_json::to_vec(&other).unwrap()).unwrap();
        assert!(!a.permits(&target.dir, &CredentialDocument { value: other }).await, "a swapped credential is refused");
        let live = a.store.save_claude(&a.live, None).unwrap();
        let mut stale_live = read_object(&live.dir.join(".credentials.json")).unwrap();
        stale_live["claudeAiOauth"]["expiresAt"] = 1_000.into();
        assert!(!a.permits(&live.dir, &CredentialDocument { value: stale_live }).await);
    }
    #[tokio::test]
    async fn refresh_census_keeps_the_slot_strict_and_dates_live_sessions_from_the_binding() {
        #[derive(Default)]
        struct Recorder(std::sync::Mutex<Vec<(usize, usize, Option<i64>)>>);
        impl Sessions for Recorder {
            fn state(&self, homes: &[&Path]) -> SessionState {
                self.0.lock().unwrap().push((homes.len(), 0, None));
                SessionState::Clear
            }
            fn state_before(&self, strict: &[&Path], homes: &[&Path], before: i64) -> SessionState {
                self.0.lock().unwrap().push((strict.len(), homes.len(), Some(before)));
                SessionState::Clear
            }
        }
        let t = tempfile::tempdir().unwrap();
        let (mut accounts, target) = setup(t.path(), 0);
        let recorder = Arc::new(Recorder::default());
        Arc::get_mut(&mut accounts).unwrap().sessions = recorder.clone();
        let auth = CredentialDocument::read(&target.dir.join(".credentials.json")).unwrap();
        super::super::grant_binding::record(&target.dir, &auth, Some(4242)).unwrap();
        accounts.clear_for_refresh(&target.dir, &auth).unwrap();
        fs::remove_file(&accounts.live.credentials).unwrap();
        fs::remove_file(target.dir.join("grant-binding.json")).unwrap();
        accounts.clear_for_refresh(&target.dir, &auth).unwrap();
        assert_eq!(*recorder.0.lock().unwrap(), vec![(1, 1, Some(4242)), (2, 0, None)]);
    }
    pub(crate) struct SessionFixture(pub(crate) SessionState);
    impl Sessions for SessionFixture {
        fn state(&self, _: &[&Path]) -> SessionState {
            self.0
        }
    }

    #[tokio::test]
    async fn session_census_does_not_block_switching_but_still_guards_refresh_remove_and_save() {
        for state in [SessionState::Owned, SessionState::Unknown] {
            let t = tempfile::tempdir().unwrap();
            let (mut accounts, target) = setup(t.path(), 0);
            Arc::get_mut(&mut accounts).unwrap().sessions = Arc::new(SessionFixture(state));
            let before = fs::read(&accounts.live.credentials).unwrap();
            let inactive = CredentialDocument::read(&target.dir.join(".credentials.json")).unwrap();
            assert!(!accounts.permits(&target.dir, &inactive).await);
            assert_eq!(accounts.remove(target.key.clone()).await, Err(AccountError::SessionBusy));
            assert_eq!(accounts.save_live(None).await.err(), Some(AccountError::SessionBusy));
            accounts.set_disabled(target.key.clone(), true).await.unwrap();
            assert!(accounts.find(&target.key).unwrap().disabled);
            accounts.set_disabled(target.key.clone(), false).await.unwrap();

            accounts.switch_to(target.key.clone()).await.unwrap();
            let outgoing = accounts.store.claude_accounts().unwrap().into_iter()
                .find(|slot| slot.key != target.key).unwrap();
            assert!(fs::read(outgoing.dir.join(".credentials.json")).unwrap() == before);
            assert!(accounts.verified(&accounts.live).await.unwrap().1.organization_uuid == "org-b");
            assert!(!accounts.permits(&target.dir, &inactive).await);
        }
    }

    fn rotate_fixture(path: &Path) {
        let mut fresh = read_object(path).unwrap();
        fresh["claudeAiOauth"]["accessToken"] = "synthetic-session-access".into();
        fresh["claudeAiOauth"]["refreshToken"] = "synthetic-session-grant".into();
        write_atomic(path, &serde_json::to_vec(&fresh).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn session_rotation_during_a_profile_request_rechecks_the_new_generation() {
        struct RotatingProbe {
            paths: ClaudePaths,
            probe: Probe,
        }
        impl IdentityProbe for RotatingProbe {
            fn identity<'a>(
                &'a self,
                auth: &'a CredentialDocument,
            ) -> BoxFuture<'a, Result<ClaudeIdentity, AccountError>> {
                Box::pin(async move {
                    if self.probe.calls.load(Ordering::SeqCst) + 1 == self.probe.fail_at {
                        let _locks = ClaudeFileLocks::acquire(&self.paths, Duration::ZERO).unwrap();
                        rotate_fixture(&self.paths.credentials);
                    }
                    self.probe.identity(auth).await
                })
            }
        }

        for rotated_before_publication in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let (mut accounts, target) = setup(t.path(), 0);
            let paths = accounts.live.clone();
            let fixture = Arc::get_mut(&mut accounts).unwrap();
            fixture.sessions = Arc::new(SessionFixture(SessionState::Owned));
            fixture.probe = Arc::new(RotatingProbe {
                paths,
                probe: Probe {
                    calls: AtomicUsize::new(0),
                    fail_at: if rotated_before_publication { 2 } else { 3 },
                },
            });
            accounts.switch_to(target.key.clone()).await.unwrap();
            let outgoing = accounts.store.claude_accounts().unwrap().into_iter()
                .find(|slot| slot.key != target.key).unwrap();
            let rotated = if rotated_before_publication {
                outgoing.dir.join(".credentials.json")
            } else {
                accounts.live.credentials.clone()
            };
            assert!(read_object(&rotated).unwrap()["claudeAiOauth"]["refreshToken"] == "synthetic-session-grant");
            assert!(accounts.verified(&accounts.live).await.unwrap().1.organization_uuid == "org-b");
        }
    }

    #[tokio::test]
    async fn session_refresh_winning_the_locks_is_captured_or_supersedes_a_stale_observation() {
        for observed in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let (mut accounts, target) = setup(t.path(), 0);
            Arc::get_mut(&mut accounts).unwrap().sessions = Arc::new(SessionFixture(SessionState::Owned));
            let paths = accounts.live.clone();
            let session_locks = ClaudeFileLocks::acquire(&paths, Duration::ZERO).unwrap();
            let original = fs::read(&paths.credentials).unwrap();
            let (go, refresh) = std::sync::mpsc::channel();
            let session = std::thread::spawn(move || {
                refresh.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(session_locks.healthy());
                rotate_fixture(&paths.credentials);
                fs::read(&paths.credentials).unwrap()
            });
            let checks = AtomicUsize::new(0);
            let revision = observed.then(|| accounts.coordinator.revision.load(Ordering::SeqCst));
            let result = accounts.switch_checked(target.key.clone(), revision, move |_, _| {
                if checks.fetch_add(1, Ordering::SeqCst) == 0 {
                    go.send(()).unwrap();
                }
                Ok(())
            }).await;
            let rotated = session.join().unwrap();
            assert!(rotated != original);
            if observed {
                assert_eq!(result, Err(AccountError::Changed));
                assert!(fs::read(&accounts.live.credentials).unwrap() == rotated);
                assert_eq!(accounts.store.claude_accounts().unwrap().len(), 1);
            } else {
                assert_eq!(result, Ok(true));
                let outgoing = accounts.store.claude_accounts().unwrap().into_iter()
                    .find(|slot| slot.key != target.key).unwrap();
                assert!(fs::read(outgoing.dir.join(".credentials.json")).unwrap() == rotated);
                assert!(accounts.verified(&accounts.live).await.unwrap().1.organization_uuid == "org-b");
            }
        }
    }

    #[tokio::test]
    async fn waiting_session_rechecks_the_new_generation_after_switch_publication() {
        let t = tempfile::tempdir().unwrap();
        let (mut accounts, target) = setup(t.path(), 0);
        Arc::get_mut(&mut accounts).unwrap().sessions = Arc::new(SessionFixture(SessionState::Owned));
        let paths = accounts.live.clone();
        let original = CredentialDocument::read(&paths.credentials).unwrap();
        let (resume, session_waits) = std::sync::mpsc::channel();
        let (contended, acknowledged) = std::sync::mpsc::channel();
        let session = std::thread::spawn(move || {
            session_waits.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(ClaudeFileLocks::acquire(&paths, Duration::ZERO).err(), Some(LockError::Busy));
            contended.send(()).unwrap();
            let _locks = ClaudeFileLocks::acquire(&paths, Duration::from_secs(5)).unwrap();
            let current = CredentialDocument::read(&paths.credentials).unwrap();
            assert!(!current.same_as(&original));
            assert!(current.identity(&paths.global_config).unwrap().organization_uuid == "org-b");
        });
        let checks = AtomicUsize::new(0);
        let acknowledged = std::sync::Mutex::new(acknowledged);
        let revision = accounts.coordinator.revision.load(Ordering::SeqCst);
        assert_eq!(accounts.switch_checked(target.key, Some(revision), move |_, _| {
            if checks.fetch_add(1, Ordering::SeqCst) == 2 {
                resume.send(()).unwrap();
                acknowledged.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            }
            Ok(())
        }).await, Ok(true));
        session.join().unwrap();
    }
    #[tokio::test]
    async fn self_switch_and_active_removal_leave_live_files_intact() {
        let t = tempfile::tempdir().unwrap();
        let (a, _) = setup(t.path(), 0);
        let live = a.save_live(None).await.unwrap();
        let saved = CredentialDocument::read(&live.dir.join(".credentials.json")).unwrap();
        assert!(super::super::grant_binding::bound(&live.dir, &saved), "save current records the identity proof");
        assert_eq!(super::super::grant_binding::private_since(&live.dir, &saved), None);
        fs::remove_file(live.dir.join("grant-binding.json")).unwrap();
        assert_eq!(a.enroll_live(None, true).await.err(), Some(AccountError::AlreadySaved));
        assert!(super::super::grant_binding::bound(&live.dir, &saved), "a repeated save repairs a lost binding");
        let before = fs::read(&a.live.credentials).unwrap();
        a.switch_to(live.key.clone()).await.unwrap();
        a.remove(live.key).await.unwrap();
        assert!(fs::read(&a.live.credentials).unwrap() == before);
    }
    #[tokio::test]
    async fn unattributed_outgoing_is_preserved_unclaimed_and_never_overwritten() {
        let t = tempfile::tempdir().unwrap();
        let (a, target) = setup(t.path(), 2);
        let before = fs::read(&a.live.credentials).unwrap();
        assert_eq!(
            a.switch_to(target.key).await,
            Err(AccountError::RecoveryRequired)
        );
        assert!(fs::read(&a.live.credentials).unwrap() == before);
        assert_eq!(
            fs::read_dir(a.store.root.join("recovery/unclaimed"))
                .unwrap()
                .count(),
            1
        );
    }
    #[tokio::test]
    async fn missing_live_home_can_activate_a_verified_target() {
        let t = tempfile::tempdir().unwrap();
        let (a, target) = setup(t.path(), 0);
        let mut a = Arc::try_unwrap(a).ok().unwrap();
        a.live = ClaudePaths::resolve(&t.path().join("missing"), None, None).unwrap();
        let a = Arc::new(a);
        a.switch_to(target.key).await.unwrap();
        assert!(a.verified(&a.live).await.unwrap().1.organization_uuid == "org-b");
    }
    #[tokio::test]
    async fn target_identity_mismatch_refuses_without_touching_live() {
        let t = tempfile::tempdir().unwrap();
        let (a, target) = setup(t.path(), 0);
        let before = fs::read(&a.live.credentials).unwrap();
        let mut wrong = read_object(&target.dir.join(".credentials.json")).unwrap();
        wrong["fixtureOrg"] = "foreign".into();
        write_atomic(
            &target.dir.join(".credentials.json"),
            &serde_json::to_vec(&wrong).unwrap(),
        )
        .unwrap();
        assert_eq!(
            a.switch_to(target.key).await,
            Err(AccountError::UnknownIdentity)
        );
        assert!(fs::read(&a.live.credentials).unwrap() == before);
    }
    #[tokio::test]
    async fn unresolved_refresh_successor_blocks_activation_without_erasing_entry() {
        let t = tempfile::tempdir().unwrap();
        let (a, target) = setup(t.path(), 0);
        let before = fs::read(&a.live.credentials).unwrap();
        let recovery = a
            .store
            .root
            .join("recovery/refresh")
            .join(uuid::Uuid::new_v4().to_string());
        super::super::private_fs::private_dir(&recovery).unwrap();
        write_atomic(&recovery.join("manifest.json"), br#"{"state":"pending"}"#).unwrap();
        assert_eq!(
            a.switch_to(target.key).await,
            Err(AccountError::RecoveryRequired)
        );
        assert!(recovery.join("manifest.json").exists());
        assert!(fs::read(&a.live.credentials).unwrap() == before);
    }
}
