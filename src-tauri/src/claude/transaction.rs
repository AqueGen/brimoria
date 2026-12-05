use super::{
    credentials::{ClaudeIdentity, CredentialDocument, CredentialError, read_object},
    locks::ClaudeFileLocks,
    paths::{ClaudePaths, reject_links},
    private_fs::private_dir,
};
use crate::store::{copy_atomic, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransactionError {
    Absent,
    Corrupt,
    Unreadable,
    Busy,
    Changed,
    RecoveryRequired,
    Interrupted,
}

impl From<CredentialError> for TransactionError {
    fn from(e: CredentialError) -> Self {
        match e {
            CredentialError::Absent => Self::Absent,
            CredentialError::Corrupt | CredentialError::UnknownIdentity => Self::Corrupt,
            _ => Self::Unreadable,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u8,
    credentials: PathBuf,
    config: PathBuf,
    old_credentials: bool,
    old_config: bool,
    phase: Phase,
}
#[derive(Serialize, Deserialize)]
enum Phase {
    Prepared,
    Credentials,
    Config,
    Published,
    Restoring,
    RolledBack,
}

pub(crate) struct Transaction {
    dir: PathBuf,
    paths: ClaudePaths,
    manifest: Manifest,
    target: Option<(PathBuf, PathBuf, CredentialDocument, Value)>,
}

pub(crate) struct Expected<'a> {
    pub live: Option<(&'a CredentialDocument, &'a ClaudeIdentity)>,
    pub target: (&'a CredentialDocument, &'a ClaudeIdentity),
}

fn matches_owner(account:&Value,identity:&ClaudeIdentity)->bool {
    account["accountUuid"].as_str()==Some(identity.account_uuid.as_str()) && account["organizationUuid"].as_str()==Some(identity.organization_uuid.as_str())
}

const SHARED: &[&str] = &[
    "mcpOAuth",
    "mcpOAuthClientConfig",
    "mcpXaaIdp",
    "mcpXaaIdpConfig",
    "pluginSecrets",
];

fn optional_object(path: &Path) -> Result<Option<Value>, TransactionError> {
    match read_object(path) {
        Ok(v) => Ok(Some(v)),
        Err(CredentialError::Absent) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn equal_files(a: &Path, b: &Path) -> Result<bool, TransactionError> {
    reject_links(a)
        .and_then(|_| reject_links(b))
        .map_err(|_| TransactionError::RecoveryRequired)?;
    let read = |p: &Path| -> Result<Option<Vec<u8>>, TransactionError> {
        match fs::metadata(p) {
            Ok(m) if !m.is_file() || m.len() > 1_048_576 => Err(TransactionError::RecoveryRequired),
            Ok(_) => fs::read(p)
                .map(Some)
                .map_err(|_| TransactionError::RecoveryRequired),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(TransactionError::RecoveryRequired),
        }
    };
    Ok(read(a)? == read(b)?)
}

impl Transaction {
    #[cfg(test)]
    pub(crate) fn interrupt_after_credentials(self) -> Result<(), TransactionError> {self.publish_until(1)}

    pub(crate) fn directory(&self) -> &Path {
        &self.dir
    }

    #[cfg(test)]
    pub(crate) fn prepare(
        paths: &ClaudePaths,
        target: &Path,
        oauth_account: &Path,
        recovery_root: &Path,
    ) -> Result<Self, TransactionError> {
        Self::prepare_until(paths, target, oauth_account, recovery_root, usize::MAX, None)
    }

    #[cfg(test)]
    pub(crate) fn prepare_checked(paths: &ClaudePaths, target: &Path, oauth_account: &Path, recovery_root: &Path, expected:Expected<'_>) -> Result<Self, TransactionError> {
        Self::prepare_until(paths, target, oauth_account, recovery_root, usize::MAX, Some(expected))
    }

    pub(crate) fn prepare_switch(
        live: &ClaudePaths,
        target: &ClaudePaths,
        recovery_root: &Path,
        expected: Expected<'_>,
        locks: &ClaudeFileLocks,
    ) -> Result<Self, TransactionError> {
        Self::prepare_locked(
            live,
            (&target.credentials, &target.global_config),
            recovery_root,
            usize::MAX,
            Some(expected),
            locks,
        )
    }

    #[cfg(test)]
    fn prepare_until(
        paths: &ClaudePaths,
        target: &Path,
        oauth_account: &Path,
        recovery_root: &Path,
        stop: usize,
        expected: Option<Expected<'_>>,
    ) -> Result<Self, TransactionError> {
        let locks = ClaudeFileLocks::acquire(paths, Duration::from_millis(250))
            .map_err(|_| TransactionError::Busy)?;
        Self::prepare_locked(paths, (target, oauth_account), recovery_root, stop, expected, &locks)
    }

    fn prepare_locked(
        paths: &ClaudePaths,
        (target, oauth_account): (&Path, &Path),
        recovery_root: &Path,
        stop: usize,
        expected: Option<Expected<'_>>,
        locks: &ClaudeFileLocks,
    ) -> Result<Self, TransactionError> {
        for path in [
            &paths.credentials,
            &paths.global_config,
            target,
            oauth_account,
            recovery_root,
        ] {
            reject_links(path).map_err(|_| TransactionError::Unreadable)?;
        }
        let live = optional_object(&paths.credentials)?;
        let global = optional_object(&paths.global_config)?;
        let mut composed = CredentialDocument::read(target)?.value;
        let account = read_object(oauth_account)?;
        let target_proof = expected.as_ref().map(|_| (target.to_path_buf(), oauth_account.to_path_buf(), CredentialDocument {value:composed.clone()}, account.clone()));
        if let Some(expected)=expected {
            if live.as_ref()!=expected.live.map(|(auth,_)|&auth.value) || composed!=expected.target.0.value || !matches_owner(&account,expected.target.1) {return Err(TransactionError::Changed);}
            if let Some((_,id))=expected.live {
                if !global.as_ref().is_some_and(|config|matches_owner(&config["oauthAccount"],id)) {return Err(TransactionError::Changed);}
            }
        }
        if super::credentials::text(&account["accountUuid"]).is_none()
            || super::credentials::text(&account["organizationUuid"]).is_none()
        {
            return Err(TransactionError::Corrupt);
        }
        for key in SHARED {
            composed.as_object_mut().unwrap().remove(*key);
            if let Some(value) = live.as_ref().and_then(|v| v.get(*key)) {
                composed[*key] = value.clone();
            }
        }
        let mut config = global.clone().unwrap_or_else(|| json!({}));
        config["oauthAccount"] = account;
        let dir = recovery_root.join(uuid::Uuid::new_v4().to_string());
        private_dir(&dir).map_err(|_| TransactionError::Unreadable)?;
        let manifest = Manifest {
            version: 1,
            credentials: paths.credentials.clone(),
            config: paths.global_config.clone(),
            old_credentials: live.is_some(),
            old_config: global.is_some(),
            phase: Phase::Prepared,
        };
        let tx = Self {
            dir,
            paths: paths.clone(),
            manifest,
            target: target_proof,
        };
        let stage = || -> Result<(), TransactionError> {
            if live.is_some() {
                copy_atomic(&paths.credentials, &tx.dir.join("old-credentials"))
                    .map_err(|_| TransactionError::RecoveryRequired)?;
            }
            if stop == 0 {
                return Err(TransactionError::Interrupted);
            }
            if global.is_some() {
                copy_atomic(&paths.global_config, &tx.dir.join("old-config"))
                    .map_err(|_| TransactionError::RecoveryRequired)?;
            }
            if stop == 1 {
                return Err(TransactionError::Interrupted);
            }
            write_atomic(
                &tx.dir.join("new-credentials"),
                &serde_json::to_vec(&composed).map_err(|_| TransactionError::RecoveryRequired)?,
            )
            .map_err(|_| TransactionError::RecoveryRequired)?;
            if stop == 2 {
                return Err(TransactionError::Interrupted);
            }
            write_atomic(
                &tx.dir.join("new-config"),
                &serde_json::to_vec(&config).map_err(|_| TransactionError::RecoveryRequired)?,
            )
            .map_err(|_| TransactionError::RecoveryRequired)?;
            if stop == 3 {
                return Err(TransactionError::Interrupted);
            }
            Ok(())
        };
        stage()?;
        if !locks.healthy()
            || optional_object(&paths.credentials)? != live
            || optional_object(&paths.global_config)? != global
        {
            return Err(TransactionError::Changed);
        }
        tx.persist()?;
        if stop == 4 {
            return Err(TransactionError::Interrupted);
        }
        Ok(tx)
    }

    pub(crate) fn open(paths: &ClaudePaths, dir: &Path) -> Result<Self, TransactionError> {
        reject_links(dir).map_err(|_| TransactionError::RecoveryRequired)?;
        let id = dir
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
            .ok_or(TransactionError::RecoveryRequired)?;
        if id.is_nil() {
            return Err(TransactionError::RecoveryRequired);
        }
        let value = read_object(&dir.join("manifest.json"))
            .map_err(|_| TransactionError::RecoveryRequired)?;
        let manifest: Manifest =
            serde_json::from_value(value).map_err(|_| TransactionError::RecoveryRequired)?;
        if manifest.version != 1
            || manifest.credentials != paths.credentials
            || manifest.config != paths.global_config
        {
            return Err(TransactionError::RecoveryRequired);
        }
        for (file, required) in [
            ("new-credentials", true),
            ("new-config", true),
            ("old-credentials", manifest.old_credentials),
            ("old-config", manifest.old_config),
        ] {
            if required {
                read_object(&dir.join(file)).map_err(|_| TransactionError::RecoveryRequired)?;
            } else if dir
                .join(file)
                .try_exists()
                .map_err(|_| TransactionError::RecoveryRequired)?
            {
                return Err(TransactionError::RecoveryRequired);
            }
        }
        Ok(Self {
            dir: dir.to_owned(),
            paths: paths.clone(),
            manifest,
            target: None,
        })
    }

    fn persist(&self) -> Result<(), TransactionError> {
        write_atomic(
            &self.dir.join("manifest.json"),
            &serde_json::to_vec(&self.manifest).map_err(|_| TransactionError::RecoveryRequired)?,
        )
        .map_err(|_| TransactionError::RecoveryRequired)
    }

    #[cfg(test)]
    fn publish(self) -> Result<(), TransactionError> {
        self.publish_until(usize::MAX)
    }

    #[cfg(test)]
    fn publish_until(mut self, stop: usize) -> Result<(), TransactionError> {
        let target = self.target.as_ref().map(|(credentials, account, _, _)| ClaudePaths {
            config_home: credentials.parent().unwrap().to_path_buf(),
            credentials: credentials.clone(),
            global_config: account.clone(),
        });
        let locks = ClaudeFileLocks::acquire_profiles(&self.paths, target.as_ref(), Duration::from_millis(250))
            .map_err(|_| TransactionError::Busy)?;
        self.publish_until_locked(stop, &locks)
    }

    pub(crate) fn publish_locked(&mut self, locks: &ClaudeFileLocks) -> Result<(), TransactionError> {
        self.publish_until_locked(usize::MAX, locks)
    }

    fn publish_until_locked(&mut self, stop: usize, locks: &ClaudeFileLocks) -> Result<(), TransactionError> {
        if let Some((credentials, account, auth, identity)) = &self.target {
            if !CredentialDocument::read(credentials).is_ok_and(|a| a.same_as(auth)) || read_object(account)? != *identity {return Err(TransactionError::Changed);}
        }
        if !matches!(self.manifest.phase, Phase::Prepared) {
            return Err(TransactionError::RecoveryRequired);
        }
        if !equal_files(&self.paths.credentials, &self.dir.join("old-credentials"))?
            || !equal_files(&self.paths.global_config, &self.dir.join("old-config"))?
        {
            return Err(TransactionError::Changed);
        }
        if stop == 0 {
            return Err(TransactionError::Interrupted);
        }
        if !locks.healthy() {
            return Err(TransactionError::Busy);
        }
        copy_atomic(&self.dir.join("new-credentials"), &self.paths.credentials)
            .map_err(|_| TransactionError::RecoveryRequired)?;
        if stop == 1 {
            return Err(TransactionError::Interrupted);
        }
        self.manifest.phase = Phase::Credentials;
        self.persist()?;
        if stop == 4 {
            return Err(TransactionError::Interrupted);
        }
        if !locks.healthy()
            || !equal_files(&self.paths.credentials, &self.dir.join("new-credentials"))?
            || !equal_files(&self.paths.global_config, &self.dir.join("old-config"))?
        {
            return Err(TransactionError::RecoveryRequired);
        }
        copy_atomic(&self.dir.join("new-config"), &self.paths.global_config)
            .map_err(|_| TransactionError::RecoveryRequired)?;
        if stop == 2 {
            return Err(TransactionError::Interrupted);
        }
        self.manifest.phase = Phase::Config;
        self.persist()?;
        if stop == 5 {
            return Err(TransactionError::Interrupted);
        }
        if !locks.healthy()
            || !equal_files(&self.paths.credentials, &self.dir.join("new-credentials"))?
            || !equal_files(&self.paths.global_config, &self.dir.join("new-config"))?
        {
            return Err(TransactionError::RecoveryRequired);
        }
        self.manifest.phase = Phase::Published;
        self.persist()?;
        if stop == 3 {
            return Err(TransactionError::Interrupted);
        }
        Ok(())
    }

    pub(crate) fn rollback(mut self) -> Result<(), TransactionError> {
        let locks = ClaudeFileLocks::acquire(&self.paths, Duration::from_millis(250))
            .map_err(|_| TransactionError::Busy)?;
        self.rollback_locked(&locks)
    }

    pub(crate) fn rollback_recorded(mut self, before: impl FnOnce(bool, bool)) -> Result<bool, TransactionError> {
        let locks = ClaudeFileLocks::acquire(&self.paths, Duration::from_millis(250))
            .map_err(|_| TransactionError::Busy)?;
        let old_credentials = equal_files(&self.paths.credentials, &self.dir.join("old-credentials"))?;
        let old_config = equal_files(&self.paths.global_config, &self.dir.join("old-config"))?;
        let new_credentials = equal_files(&self.paths.credentials, &self.dir.join("new-credentials"))?;
        let new_config = equal_files(&self.paths.global_config, &self.dir.join("new-config"))?;
        let changed = !old_credentials || !old_config;
        if (old_credentials || new_credentials) && (old_config || new_config) {
            before(changed, new_credentials && new_config);
        }
        self.rollback_locked(&locks)?;
        Ok(changed)
    }

    pub(crate) fn rollback_locked(&mut self, locks: &ClaudeFileLocks) -> Result<(), TransactionError> {
        for (live, old, new) in [
            (
                &self.paths.credentials,
                "old-credentials",
                "new-credentials",
            ),
            (&self.paths.global_config, "old-config", "new-config"),
        ] {
            if !equal_files(live, &self.dir.join(old))? && !equal_files(live, &self.dir.join(new))?
            {
                return Err(TransactionError::RecoveryRequired);
            }
        }
        self.manifest.phase = Phase::Restoring;
        self.persist()?;
        for (live, old, new, existed) in [
            (
                &self.paths.credentials,
                "old-credentials",
                "new-credentials",
                self.manifest.old_credentials,
            ),
            (
                &self.paths.global_config,
                "old-config",
                "new-config",
                self.manifest.old_config,
            ),
        ] {
            if !locks.healthy() {
                return Err(TransactionError::RecoveryRequired);
            }
            if equal_files(live, &self.dir.join(old))? {
                continue;
            }
            if !equal_files(live, &self.dir.join(new))? {
                return Err(TransactionError::RecoveryRequired);
            }
            if existed {
                copy_atomic(&self.dir.join(old), live)
                    .map_err(|_| TransactionError::RecoveryRequired)?;
            } else {
                fs::remove_file(live).map_err(|_| TransactionError::RecoveryRequired)?;
            }
        }
        self.manifest.phase = Phase::RolledBack;
        if !locks.healthy()
            || !equal_files(&self.paths.credentials, &self.dir.join("old-credentials"))?
            || !equal_files(&self.paths.global_config, &self.dir.join("old-config"))?
        {
            return Err(TransactionError::RecoveryRequired);
        }
        self.persist()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn target_rotation_after_staging_is_refused_before_live_publication() {
        let (t,p,c,a) = fixture();
        let before = fs::read(&p.credentials).unwrap();
        let live = CredentialDocument::read(&p.credentials).unwrap();
        let old = live.identity(&p.global_config).unwrap();
        let target = CredentialDocument::read(&c).unwrap();
        let identity = ClaudeIdentity {account_uuid:"new".into(), organization_uuid:"org".into(), email:None, subscription:None};
        let tx = Transaction::prepare_checked(&p,&c,&a,&t.path().join("recovery"),Expected{live:Some((&live,&old)),target:(&target,&identity)}).unwrap();
        fs::write(&c, json!({"claudeAiOauth":{"accessToken":"synthetic-rotated"}}).to_string()).unwrap();
        assert_eq!(tx.publish().err(),Some(TransactionError::Changed));
        assert!(fs::read(&p.credentials).unwrap() == before);
    }

    fn fixture() -> (tempfile::TempDir, ClaudePaths, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let p = ClaudePaths::resolve(t.path(), None, None).unwrap();
        fs::create_dir_all(&p.config_home).unwrap();
        fs::write(&p.credentials, json!({"claudeAiOauth":{"accessToken":"old-fixture"},"mcpOAuth":{"current":true},"pluginSecrets":{"current":true},"unknown":"old-owner"}).to_string()).unwrap();
        fs::write(&p.global_config, json!({"oauthAccount":{"accountUuid":"old","organizationUuid":"org"},"projects":{"keep":true},"settings":[1,2]}).to_string()).unwrap();
        let target = t.path().join("target");
        fs::create_dir(&target).unwrap();
        let cred = target.join("fixture");
        let cfg = target.join("config");
        fs::write(&cred, json!({"claudeAiOauth":{"accessToken":"new-fixture"},"mcpOAuth":{"stale":true},"mcpXaaIdp":"removed-live","trustedDeviceToken":"target-only","unknown":"new-owner"}).to_string()).unwrap();
        fs::write(
            &cfg,
            json!({"accountUuid":"new","organizationUuid":"org"}).to_string(),
        )
        .unwrap();
        (t, p, cred, cfg)
    }

    #[test]
    fn all_publication_boundaries_are_restart_recoverable() {
        for stop in 0..=5 {
            let (t, p, c, a) = fixture();
            let old_c = fs::read(&p.credentials).unwrap();
            let old_g = fs::read(&p.global_config).unwrap();
            let tx = Transaction::prepare(&p, &c, &a, &t.path().join("recovery")).unwrap();
            let recovery = tx.dir.clone();
            assert!(tx.publish_until(stop).is_err());
            let reopened = Transaction::open(&p, &recovery).unwrap();
            reopened.rollback().unwrap();
            assert!(fs::read(&p.credentials).unwrap() == old_c);
            assert!(fs::read(&p.global_config).unwrap() == old_g);
        }
    }
    #[test]
    fn config_only_live_or_target_identity_drift_is_refused_under_locks() {
        for target_drift in [false,true] {
            for field in ["accountUuid","organizationUuid"] {
                let (t,p,c,a)=fixture();let live=CredentialDocument::read(&p.credentials).unwrap();let target=CredentialDocument::read(&c).unwrap();
                let old=live.identity(&p.global_config).unwrap();let next=ClaudeIdentity {account_uuid:"new".into(),organization_uuid:"org".into(),email:None,subscription:None};
                let path=if target_drift {&a} else {&p.global_config};let mut changed=read_object(path).unwrap();
                if target_drift {changed[field]="external".into();} else {changed["oauthAccount"][field]="external".into();}
                write_atomic(path,&serde_json::to_vec(&changed).unwrap()).unwrap();let before=fs::read(&p.credentials).unwrap();
                let result=Transaction::prepare_checked(&p,&c,&a,&t.path().join("recovery"),Expected {live:Some((&live,&old)),target:(&target,&next)});
                assert_eq!(result.err(),Some(TransactionError::Changed));assert!(fs::read(&p.credentials).unwrap()==before);assert!(read_object(path).unwrap()==changed);
            }
        }
    }

    #[test]
    fn all_staging_boundaries_leave_the_live_generation_untouched() {
        for stop in 0..=4 {
            let (t, p, c, a) = fixture();
            let old_c = fs::read(&p.credentials).unwrap();
            let old_g = fs::read(&p.global_config).unwrap();
            assert_eq!(
                Transaction::prepare_until(&p, &c, &a, &t.path().join("recovery"), stop, None).err(),
                Some(TransactionError::Interrupted)
            );
            assert!(fs::read(&p.credentials).unwrap() == old_c);
            assert!(fs::read(&p.global_config).unwrap() == old_g);
        }
    }

    #[test]
    fn composition_preserves_unrelated_config_and_field_ownership() {
        let (t, p, c, a) = fixture();
        Transaction::prepare(&p, &c, &a, &t.path().join("recovery"))
            .unwrap()
            .publish()
            .unwrap();
        let v = read_object(&p.credentials).unwrap();
        assert_eq!(v["unknown"], "new-owner");
        assert_eq!(v["trustedDeviceToken"], "target-only");
        assert_eq!(v["mcpOAuth"]["current"], true);
        assert!(v.get("mcpXaaIdp").is_none());
        assert_eq!(v["pluginSecrets"]["current"], true);
        let g = read_object(&p.global_config).unwrap();
        assert_eq!(g["projects"]["keep"], true);
        assert_eq!(g["settings"], json!([1, 2]));
        assert_eq!(g["oauthAccount"]["accountUuid"], "new");
    }

    #[test]
    fn rollback_never_overwrites_external_generation_or_loses_backups() {
        let (t, p, c, a) = fixture();
        let tx = Transaction::prepare(&p, &c, &a, &t.path().join("recovery")).unwrap();
        let dir = tx.dir.clone();
        tx.publish_until(1).unwrap_err();
        fs::write(
            &p.credentials,
            br#"{"claudeAiOauth":{"accessToken":"external-fixture"}}"#,
        )
        .unwrap();
        let outside = fs::read(&p.credentials).unwrap();
        assert_eq!(
            Transaction::open(&p, &dir).unwrap().rollback().err(),
            Some(TransactionError::RecoveryRequired)
        );
        assert!(fs::read(&p.credentials).unwrap() == outside);
        assert!(dir.join("old-credentials").exists());
        assert!(dir.join("new-credentials").exists());
    }

    #[test]
    fn missing_config_is_distinct_from_corrupt_and_unreadable() {
        let (t, p, c, a) = fixture();
        fs::remove_file(&p.global_config).unwrap();
        let tx = Transaction::prepare(&p, &c, &a, &t.path().join("recovery")).unwrap();
        let dir = tx.dir.clone();
        tx.publish_until(2).unwrap_err();
        Transaction::open(&p, &dir).unwrap().rollback().unwrap();
        assert!(!p.global_config.exists());
        fs::write(&p.global_config, b"invalid fixture").unwrap();
        assert_eq!(
            Transaction::prepare(&p, &c, &a, &t.path().join("recovery")).err(),
            Some(TransactionError::Corrupt)
        );
        fs::remove_file(&p.global_config).unwrap();
        fs::create_dir(&p.global_config).unwrap();
        assert_eq!(
            Transaction::prepare(&p, &c, &a, &t.path().join("recovery")).err(),
            Some(TransactionError::Unreadable)
        );
    }

    #[test]
    fn corrupt_journal_or_staging_copy_is_recovery_required() {
        let (t, p, c, a) = fixture();
        let tx = Transaction::prepare(&p, &c, &a, &t.path().join("recovery")).unwrap();
        fs::write(tx.dir.join("manifest.json"), b"corrupt").unwrap();
        assert_eq!(
            Transaction::open(&p, &tx.dir).err(),
            Some(TransactionError::RecoveryRequired)
        );
    }

    #[cfg(windows)]
    #[test]
    fn failed_rollback_preserves_copies_and_can_resume() {
        use std::os::windows::fs::OpenOptionsExt;
        let (t, p, c, a) = fixture();
        let tx = Transaction::prepare(&p, &c, &a, &t.path().join("recovery")).unwrap();
        let dir = tx.dir.clone();
        tx.publish_until(2).unwrap_err();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&p.credentials)
            .unwrap();
        assert_eq!(
            Transaction::open(&p, &dir).unwrap().rollback().err(),
            Some(TransactionError::RecoveryRequired)
        );
        assert!(dir.join("old-credentials").is_file());
        drop(held);
        Transaction::open(&p, &dir).unwrap().rollback().unwrap();
        assert!(equal_files(&p.credentials, &dir.join("old-credentials")).unwrap());
        assert!(equal_files(&p.global_config, &dir.join("old-config")).unwrap());
    }

    #[test]
    fn failed_journal_publication_and_external_change_before_commit_are_safe() {
        let (t, p, c, a) = fixture();
        let tx = Transaction::prepare(&p, &c, &a, &t.path().join("recovery")).unwrap();
        let dir = tx.dir.clone();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

            let held = fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(dir.join("manifest.json"))
                .unwrap();
            assert_eq!(tx.publish().err(), Some(TransactionError::RecoveryRequired));
            drop(held);
        }
        #[cfg(not(windows))]
        drop(tx);
        Transaction::open(&p, &dir).unwrap().rollback().unwrap();
        let tx = Transaction::prepare(&p, &c, &a, &t.path().join("recovery")).unwrap();
        fs::write(&p.global_config, b"{}").unwrap();
        assert_eq!(tx.publish().err(), Some(TransactionError::Changed));
        assert_eq!(fs::read(&p.global_config).unwrap(), b"{}");
    }
}
