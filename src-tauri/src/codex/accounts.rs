use std::fmt;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

use crate::codex::rpc::{CodexProcess, RpcError};
use crate::domain::{Service, account_key};
use crate::automation::lifecycle::ActionError;
use crate::store::{FileGeneration, Store, copy_atomic_tracked, file_generation, login_id, same_login};

pub trait IdentityProbe {
    fn identity(&self, home: &Path) -> impl Future<Output = Result<Option<String>, RpcError>> + Send;
}

pub struct AppServerProbe;

impl IdentityProbe for AppServerProbe {
    async fn identity(&self, home: &Path) -> Result<Option<String>, RpcError> {
        let p = CodexProcess::spawn(Some(home)).map_err(|e| RpcError::Io(e.to_string()))?;
        let r = async {
            p.client.initialize().await?;
            p.client.account().await
        }
        .await;
        p.shutdown().await;
        Ok(r?.map(|(email, plan)| account_key(&email, &plan)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchError {
    UnknownAccount(String),
    Probe(String),
    NotLoggedIn,
    AlreadySaved,
    IdentityMismatch { expected: String, got: Probed },
    Io(String),
    Preflight(crate::automation::lifecycle::ActionError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probed {
    Account(String),
    NotLoggedIn,
    Unconfirmed(String),
}

impl fmt::Display for SwitchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SwitchError::UnknownAccount(k) => write!(f, "no saved Codex login for {k}"),
            SwitchError::Probe(m) => write!(f, "could not check which Codex account is signed in: {m}"),
            SwitchError::NotLoggedIn => write!(f, "Codex is not signed in"),
            SwitchError::AlreadySaved => write!(f, "order.alreadySaved"),
            SwitchError::IdentityMismatch { expected, got } => {
                write!(f, "the saved login for {expected} ")?;
                match got {
                    Probed::Account(k) => write!(f, "belongs to {k}")?,
                    Probed::NotLoggedIn => write!(f, "is not signed in")?,
                    Probed::Unconfirmed(e) => write!(f, "could not be confirmed ({e})")?,
                }
                write!(f, "; the previous login was restored")
            }
            SwitchError::Io(m) => write!(f, "file error: {m}"),
            SwitchError::Preflight(reason) => write!(f, "Codex activation deferred ({reason:?})"),
        }
    }
}

impl std::error::Error for SwitchError {}

fn io_err(e: io::Error) -> SwitchError {
    SwitchError::Io(e.to_string())
}

fn user_home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

pub fn live_home() -> PathBuf {
    match std::env::var_os("CODEX_HOME") {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => user_home().join(".codex"),
    }
}

pub(crate) fn auth_stamp(home: &Path) -> Option<FileGeneration> {
    file_generation(&home.join("auth.json")).ok()
}

pub(crate) fn auth_missing(home: &Path) -> bool {
    let path = home.join("auth.json");
    crate::claude::paths::reject_links(&path).is_ok()
        && matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

async fn probe_live(probe: &impl IdentityProbe, home: &Path) -> Result<Option<(String, FileGeneration)>, SwitchError> {
    let stamp = auth_stamp(home);
    let missing = stamp.is_none() && auth_missing(home);
    let key = probe.identity(home).await.map_err(|e| SwitchError::Probe(e.to_string()))?;
    match (key, stamp) {
        (Some(key), Some(stamp)) if auth_stamp(home) == Some(stamp) => Ok(Some((key, stamp))),
        (None, None) if missing && auth_missing(home) => Ok(None),
        _ => Err(SwitchError::Preflight(ActionError::VerificationFailed)),
    }
}

pub async fn switch_to_in(store: &Store, probe: &impl IdentityProbe, live_home: &Path, target_key: &str) -> Result<(), SwitchError> {
    switch_checked(store, probe, live_home, target_key, |_, _| Ok(())).await.map(|_| ())
}

pub(crate) async fn switch_checked(
    store: &Store,
    probe: &impl IdentityProbe,
    live_home: &Path,
    target_key: &str,
    check: impl Fn(&crate::store::StoredAccount, Option<&str>) -> Result<(), crate::automation::lifecycle::ActionError> + Send,
) -> Result<bool, SwitchError> {
    switch_recorded(store, probe, live_home, target_key, None, check).await
}

pub(crate) async fn switch_recorded(
    store: &Store,
    probe: &impl IdentityProbe,
    live_home: &Path,
    target_key: &str,
    history: Option<&crate::journal::SwitchHistory>,
    check: impl Fn(&crate::store::StoredAccount, Option<&str>) -> Result<(), crate::automation::lifecycle::ActionError> + Send,
) -> Result<bool, SwitchError> {
    let target = store
        .list(Service::Codex)
        .into_iter()
        .find(|a| a.key == target_key)
        .ok_or_else(|| SwitchError::UnknownAccount(target_key.to_string()))?;
    let defer = SwitchError::Preflight;
    if target.disabled {
        return Err(defer(ActionError::Superseded));
    }
    let target_stamp = auth_stamp(&target.dir).ok_or_else(|| defer(ActionError::VerificationFailed))?;
    let target_id = login_id(&target.dir, target_key);
    let is_target = |k: &str| same_login(k, login_id(live_home, k).as_ref(), target_key, target_id.as_ref());
    let live = live_home.join("auth.json");
    let bak = live_home.join("auth.json.brimoria-bak");
    match fs::symlink_metadata(&bak) {
        Ok(_) => return Err(defer(ActionError::RecoveryRequired)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(io_err(e)),
    }
    let before = probe_live(probe, live_home).await?;
    let key = before.as_ref().map(|(key, _)| key.as_str());
    let live_stamp = before.as_ref().map(|(_, stamp)| *stamp);
    let still_current = || {
        let live_matches = match live_stamp {
            Some(generation) => file_generation(&live).is_ok_and(|current| current == generation),
            None => auth_missing(live_home),
        };
        let target_matches = store.list(Service::Codex).iter().any(|saved| saved.key == target_key && saved.dir == target.dir && !saved.disabled)
            && auth_stamp(&target.dir) == Some(target_stamp);
        if !live_matches || !target_matches {
            return Err(defer(ActionError::Superseded));
        }
        check(&target, key).map_err(defer)
    };
    still_current()?;
    let endpoints = history.map(|history| {
        let source = key.and_then(|key| store.codex_slot_for(key, live_home))
            .and_then(|slot| crate::account_metadata::load(&slot.dir).ok()).map(|metadata| metadata.id);
        let target = crate::account_metadata::load(&target.dir).ok().map(|metadata| metadata.id);
        (history, source, target)
    });
    if before.as_ref().is_some_and(|(key, _)| is_target(key)) {
        return Ok(false);
    }
    fs::create_dir_all(live_home).map_err(io_err)?;
    let lock = auth_lock(live_home).map_err(io_err)?;
    if let Some((key, stamp)) = &before {
        store.save_codex_login_checked(key, live_home, *stamp).map_err(io_err)?;
    }
    let backup = if let Some(stamp) = live_stamp {
        Some(copy_atomic_tracked(&live, &bak, stamp).map_err(io_err)?)
    } else { None };
    if let Err(reason) = still_current() {
        if backup.is_some() {
            let _ = fs::remove_file(&bak);
        }
        return Err(reason);
    }
    if let Some((history, source, target)) = endpoints {
        history.prepare(source, target);
    }
    let installed = match copy_atomic_tracked(&target.dir.join("auth.json"), &live, target_stamp) {
        Ok(generation) => generation,
        Err(error) => {
            if backup.is_some() {
                let _ = fs::remove_file(&bak);
            }
            return Err(io_err(error));
        }
    };
    drop(lock);
    let landing = probe.identity(live_home).await;
    if auth_stamp(live_home) != Some(installed) {
        return Err(defer(ActionError::RecoveryRequired));
    }
    let got = match landing {
        Ok(Some(k)) if is_target(&k) => {
            let _ = fs::remove_file(&bak);
            if let Some(history) = history { history.committed(); }
            return Ok(true);
        }
        Ok(Some(k)) => {
            if key != Some(k.as_str()) {
                let _ = store.save_codex_login_checked(&k, live_home, installed);
            }
            Probed::Account(k)
        }
        Ok(None) => Probed::NotLoggedIn,
        Err(e) => Probed::Unconfirmed(e.to_string()),
    };
    let _lock = auth_lock(live_home).map_err(|_| defer(ActionError::RecoveryRequired))?;
    if auth_stamp(live_home) != Some(installed)
        || backup.is_some_and(|generation| !file_generation(&bak).is_ok_and(|current| current == generation))
    {
        return Err(defer(ActionError::RecoveryRequired));
    }
    let restored = match backup {
        Some(stamp) => copy_atomic_tracked(&bak, &live, stamp).map(|_| ()),
        None => fs::remove_file(&live),
    };
    restored.map_err(|_| defer(ActionError::RecoveryRequired))?;
    if backup.is_some() {
        let _ = fs::remove_file(&bak);
    }
    Err(SwitchError::IdentityMismatch { expected: target_key.to_string(), got })
}

// Codex exchanges the refresh token outside auth.lock when the access token is within 5 minutes of expiry
// (codex-rs login/src/auth/manager.rs, rust-v0.172.0); a switch in that window can strand the outgoing login.
pub(crate) fn refresh_due(home: &Path, now: i64) -> bool {
    crate::store::access_token_expiry(home).is_some_and(|exp| exp >= now - 120 && exp <= now + 600)
}

// Codex serializes its own auth.json writes on this file (codex-rs login/src/auth/storage.rs lock_for_write, rust-v0.172.0).
fn auth_lock(home: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new().create(true).truncate(false).write(true).open(home.join("auth.lock"))?;
    file.lock()?;
    Ok(file)
}

pub async fn save_live_in(store: &Store, probe: &impl IdentityProbe, live_home: &Path) -> Result<String, SwitchError> {
    enroll_live_in(store, probe, live_home, false).await
}

pub(crate) async fn enroll_live_in(store: &Store, probe: &impl IdentityProbe, live_home: &Path, new_only: bool) -> Result<String, SwitchError> {
    let (key, stamp) = probe_live(probe, live_home).await?
        .ok_or(SwitchError::NotLoggedIn)?;
    store.save_codex_live_slot(&key, live_home, stamp, new_only).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            SwitchError::AlreadySaved
        } else {
            io_err(error)
        }
    })?;
    Ok(key)
}

pub fn login_command(tmp_home: &Path) -> Command {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", "codex", "login", "--device-auth"]);
        c
    } else {
        let mut c = Command::new("codex");
        c.args(["login", "--device-auth"]);
        c
    };
    cmd.env("CODEX_HOME", tmp_home)
        .env_remove("RUST_LOG")
        .env_remove("RUST_BACKTRACE")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn refresh_window_covers_only_the_minutes_around_expiry() {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let dir = tempfile::tempdir().unwrap();
        let now = 1_800_000_000;
        let due = |exp: i64| {
            let payload = URL_SAFE_NO_PAD.encode(serde_json::json!({"exp": exp}).to_string());
            let body = serde_json::json!({"tokens": {"access_token": format!("h.{payload}.s")}});
            fs::write(dir.path().join("auth.json"), body.to_string()).unwrap();
            refresh_due(dir.path(), now)
        };
        assert!(due(now + 60));
        assert!(due(now - 60));
        assert!(!due(now + 1800));
        assert!(!due(now - 600));
        fs::write(dir.path().join("auth.json"), "{}").unwrap();
        assert!(!refresh_due(dir.path(), now));
    }

    struct FakeProbe {
        owners: HashMap<Vec<u8>, String>,
        refresh: HashMap<Vec<u8>, Vec<u8>>,
        fail_from: usize,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl FakeProbe {
        fn new(pairs: &[(&str, &str)]) -> Self {
            let owners = pairs.iter().map(|(b, k)| (b.as_bytes().to_vec(), k.to_string())).collect();
            FakeProbe { owners, refresh: HashMap::new(), fail_from: usize::MAX, calls: Default::default() }
        }
    }

    impl IdentityProbe for FakeProbe {
        async fn identity(&self, home: &Path) -> Result<Option<String>, RpcError> {
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= self.fail_from {
                return Err(RpcError::Closed);
            }
            let path = home.join("auth.json");
            let Ok(b) = fs::read(&path) else {
                return Ok(None);
            };
            let key = self.owners.get(&b).cloned().unwrap_or_else(|| "stranger".into());
            if let Some(newer) = self.refresh.get(&b) {
                fs::write(&path, newer).unwrap();
            }
            Ok(Some(key))
        }
    }

    struct Env {
        _t: tempfile::TempDir,
        store: Store,
        home: PathBuf,
        scratch: PathBuf,
    }

    fn env() -> Env {
        let t = tempfile::tempdir().unwrap();
        let store = Store::new(t.path().join("accounts"));
        let home = t.path().join("live");
        let scratch = t.path().join("scratch");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        Env { store, home, scratch, _t: t }
    }

    impl Env {
        fn slot(&self, key: &str, body: &str) {
            let p = self.scratch.join("src.json");
            fs::write(&p, body).unwrap();
            self.store.save_codex(key, &p).unwrap();
        }
        fn slot_bytes(&self, key: &str) -> Vec<u8> {
            let a = self.store.list(Service::Codex).into_iter().find(|a| a.key == key).unwrap();
            fs::read(a.dir.join("auth.json")).unwrap()
        }
        fn live(&self, body: &str) {
            fs::write(self.home.join("auth.json"), body).unwrap();
        }
        fn live_bytes(&self) -> Vec<u8> {
            fs::read(self.home.join("auth.json")).unwrap()
        }
        fn all_slots(&self) -> Vec<(String, Vec<u8>)> {
            self.store.list(Service::Codex).into_iter().map(|a| (a.key.clone(), self.slot_bytes(&a.key))).collect()
        }
    }

    const A: &str = "a@x.com (plus)";
    const B: &str = "b@x.com (team)";

    #[tokio::test]
    async fn switch_copies_fresh_live_back_first() {
        let e = env();
        e.slot(A, "a-old");
        e.slot(B, "b");
        e.live("a-fresh");
        let p = FakeProbe::new(&[("a-old", A), ("a-fresh", A), ("b", B)]);
        switch_to_in(&e.store, &p, &e.home, B).await.unwrap();
        assert_eq!(e.slot_bytes(A), b"a-fresh");
        assert_eq!(e.live_bytes(), b"b");
        assert!(!e.home.join("auth.json.brimoria-bak").exists());
        assert_eq!(e.slot_bytes(B), b"b");
    }

    #[tokio::test]
    async fn switch_creates_missing_live_home() {
        let e = env();
        e.slot(B, "b");
        let home = e.home.join("never-ran");
        let p = FakeProbe::new(&[("b", B)]);
        switch_to_in(&e.store, &p, &home, B).await.unwrap();
        assert_eq!(fs::read(home.join("auth.json")).unwrap(), b"b");
    }

    #[tokio::test]
    async fn switch_mismatch_preserves_a_refreshed_live_file_for_recovery() {
        let e = env();
        let c = "c@x.com (pro)";
        e.slot(A, "a");
        e.slot(B, "c-old");
        e.live("a");
        let mut p = FakeProbe::new(&[("a", A), ("c-old", c)]);
        p.refresh.insert(b"c-old".to_vec(), b"c-refreshed".to_vec());
        let r = switch_to_in(&e.store, &p, &e.home, B).await;
        assert_eq!(r, Err(SwitchError::Preflight(ActionError::RecoveryRequired)));
        assert!(e.live_bytes() == b"c-refreshed");
        assert!(fs::read(e.home.join("auth.json.brimoria-bak")).unwrap() == b"a");
        assert!(e.slot_bytes(A) == b"a");
    }

    #[tokio::test]
    async fn a_changed_live_file_during_the_landing_probe_is_never_rolled_back() {
        for signed_in in [true, false] {
            let e = env();
            e.slot(B, "wrong-account");
            if signed_in {
                e.live("old-live");
            }
            let mut probe = FakeProbe::new(&[("old-live", A), ("wrong-account", A)]);
            probe.refresh.insert(b"wrong-account".to_vec(), b"new-live".to_vec());
            let result = switch_to_in(&e.store, &probe, &e.home, B).await;
            assert_eq!(result, Err(SwitchError::Preflight(crate::automation::lifecycle::ActionError::RecoveryRequired)));
            assert!(e.live_bytes() == b"new-live");
            let backup = e.home.join("auth.json.brimoria-bak");
            if signed_in {
                assert!(fs::read(backup).unwrap() == b"old-live");
                assert!(e.slot_bytes(A) == b"old-live");
            } else {
                assert!(!backup.exists());
            }
        }
    }

    #[tokio::test]
    async fn named_switch_rejects_disabled_target_and_unattributed_live_file() {
        use crate::automation::lifecycle::ActionError;
        let e = env();
        e.slot(B, "target");
        e.live("old-live");
        e.store.set_disabled(Service::Codex, B, true).unwrap();
        let probe = FakeProbe::new(&[("old-live", A), ("target", B)]);
        assert_eq!(switch_to_in(&e.store, &probe, &e.home, B).await, Err(SwitchError::Preflight(ActionError::Superseded)));
        assert!(e.live_bytes() == b"old-live");
        e.store.set_disabled(Service::Codex, B, false).unwrap();
        struct SignedOut;
        impl IdentityProbe for SignedOut {
            async fn identity(&self, _: &Path) -> Result<Option<String>, RpcError> { Ok(None) }
        }
        assert_eq!(switch_to_in(&e.store, &SignedOut, &e.home, B).await, Err(SwitchError::Preflight(ActionError::VerificationFailed)));
        assert!(e.live_bytes() == b"old-live");
    }

    #[tokio::test]
    async fn named_switch_and_save_refuse_a_live_file_changed_during_identity_probe() {
        let e = env();
        e.slot(A, "original");
        e.slot(B, "target");
        let mut probe = FakeProbe::new(&[("old-live", A), ("target", B)]);
        probe.refresh.insert(b"old-live".to_vec(), b"different-live".to_vec());
        e.live("old-live");
        let expected = SwitchError::Preflight(ActionError::VerificationFailed);
        assert_eq!(switch_to_in(&e.store, &probe, &e.home, B).await, Err(expected.clone()));
        assert!(e.live_bytes() == b"different-live");
        e.live("old-live");
        assert_eq!(save_live_in(&e.store, &probe, &e.home).await, Err(expected));
        assert!(e.live_bytes() == b"different-live");
        assert!(e.slot_bytes(A) == b"original");
        assert!(e.slot_bytes(B) == b"target");
        assert!(!e.home.join("auth.json.brimoria-bak").exists());
    }

    #[tokio::test]
    async fn switch_unconfirmed_restores_and_reads_well() {
        let e = env();
        e.slot(A, "a");
        e.slot(B, "b");
        e.live("a");
        let mut p = FakeProbe::new(&[("a", A), ("b", B)]);
        p.fail_from = 1;
        let r = switch_to_in(&e.store, &p, &e.home, B).await.unwrap_err();
        assert_eq!(r, SwitchError::IdentityMismatch { expected: B.into(), got: Probed::Unconfirmed(RpcError::Closed.to_string()) });
        assert_eq!(
            r.to_string(),
            format!("the saved login for {B} could not be confirmed (codex app-server closed); the previous login was restored")
        );
        assert_eq!(e.live_bytes(), b"a");
    }

    #[tokio::test]
    async fn switch_restores_on_identity_mismatch() {
        let e = env();
        e.slot(A, "a");
        e.slot(B, "b-really-c");
        e.live("a");
        let p = FakeProbe::new(&[("a", A), ("b-really-c", "c@x.com (pro)")]);
        let r = switch_to_in(&e.store, &p, &e.home, B).await;
        assert_eq!(r, Err(SwitchError::IdentityMismatch { expected: B.into(), got: Probed::Account("c@x.com (pro)".into()) }));
        assert_eq!(e.live_bytes(), b"a");

        fs::remove_file(e.home.join("auth.json")).unwrap();
        let r = switch_to_in(&e.store, &p, &e.home, B).await;
        assert!(matches!(r, Err(SwitchError::IdentityMismatch { .. })));
        assert!(!e.home.join("auth.json").exists());
        assert_eq!(e.slot_bytes(A), b"a");
    }

    #[tokio::test]
    async fn switch_unsaved_live_saves_it_first() {
        let e = env();
        e.slot(B, "b");
        e.live("x");
        let x = "x@x.com (free)";
        let p = FakeProbe::new(&[("x", x), ("b", B)]);
        switch_to_in(&e.store, &p, &e.home, B).await.unwrap();
        assert_eq!(e.slot_bytes(x), b"x");
        assert_eq!(e.live_bytes(), b"b");
    }

    #[tokio::test]
    async fn switch_aborts_when_live_probe_fails() {
        let e = env();
        e.slot(A, "a");
        e.slot(B, "b");
        e.live("a-fresh");
        let slots = e.all_slots();
        let mut p = FakeProbe::new(&[("a", A), ("a-fresh", A), ("b", B)]);
        p.fail_from = 0;
        let r = switch_to_in(&e.store, &p, &e.home, B).await;
        assert!(matches!(r, Err(SwitchError::Probe(_))));
        assert_eq!(e.live_bytes(), b"a-fresh");
        assert_eq!(e.all_slots(), slots);
        assert!(!e.home.join("auth.json.brimoria-bak").exists());
    }

    #[tokio::test]
    async fn switch_to_same_account_is_noop() {
        let e = env();
        e.slot(A, "a-old");
        e.live("a-fresh");
        let p = FakeProbe::new(&[("a-old", A), ("a-fresh", A)]);
        switch_to_in(&e.store, &p, &e.home, A).await.unwrap();
        assert_eq!(e.live_bytes(), b"a-fresh");
        assert_eq!(e.slot_bytes(A), b"a-old");
        assert!(!e.home.join("auth.json.brimoria-bak").exists());

        let r = switch_to_in(&e.store, &p, &e.home, B).await;
        assert_eq!(r, Err(SwitchError::UnknownAccount(B.into())));
        assert_eq!(e.live_bytes(), b"a-fresh");
    }

    #[tokio::test]
    async fn save_live_saves_under_probed_key() {
        let e = env();
        let p = FakeProbe::new(&[("a", A)]);
        assert_eq!(save_live_in(&e.store, &p, &e.home).await, Err(SwitchError::NotLoggedIn));
        e.live("a");
        assert_eq!(save_live_in(&e.store, &p, &e.home).await.unwrap(), A);
        assert_eq!(e.slot_bytes(A), b"a");
    }

    fn auth(account_id: &str, tag: &str) -> String {
        format!(r#"{{"tokens":{{"account_id":"{account_id}","access_token":"{tag}"}}}}"#)
    }

    #[tokio::test]
    async fn switch_and_save_write_into_same_login_slot_without_duplicate() {
        let e = env();
        let pro = "a@x.com (pro)";
        let (old, fresh, newer) = (auth("ws-1", "old"), auth("ws-1", "fresh"), auth("ws-1", "newer"));
        e.slot(A, &old);
        e.slot(B, "b");
        e.live(&fresh);
        let p = FakeProbe::new(&[(&old, A), (&fresh, pro), (&newer, pro), ("b", B)]);
        switch_to_in(&e.store, &p, &e.home, B).await.unwrap();
        assert_eq!(e.all_slots(), vec![(pro.to_string(), fresh.clone().into_bytes()), (B.to_string(), b"b".to_vec())]);

        e.live(&newer);
        assert_eq!(save_live_in(&e.store, &p, &e.home).await.unwrap(), pro);
        assert_eq!(e.all_slots(), vec![(pro.to_string(), newer.into_bytes()), (B.to_string(), b"b".to_vec())]);
    }

    #[tokio::test]
    async fn switch_to_same_login_under_other_key_is_noop() {
        let e = env();
        let (old, fresh) = (auth("ws-1", "old"), auth("ws-1", "fresh"));
        e.slot(A, &old);
        e.live(&fresh);
        let p = FakeProbe::new(&[(&old, A), (&fresh, "a@x.com (pro)")]);
        switch_to_in(&e.store, &p, &e.home, A).await.unwrap();
        assert_eq!(e.live_bytes(), fresh.as_bytes());
        assert_eq!(e.all_slots(), vec![(A.to_string(), old.into_bytes())]);
    }

    #[tokio::test]
    async fn same_key_of_another_workspace_gets_its_own_slot_and_switches() {
        let e = env();
        let team = "a@x.com (team)";
        let (ws1, ws2) = (auth("ws-1", "one"), auth("ws-2", "two"));
        e.slot(team, &ws1);
        e.slot(B, "b");
        e.live(&ws2);
        let p = FakeProbe::new(&[(&ws1, team), (&ws2, team), ("b", B)]);
        switch_to_in(&e.store, &p, &e.home, B).await.unwrap();
        let two = format!("{team} #2");
        assert_eq!(
            e.all_slots(),
            vec![(team.to_string(), ws1.clone().into_bytes()), (two.clone(), ws2.clone().into_bytes()), (B.to_string(), b"b".to_vec())]
        );

        e.live(&ws2);
        switch_to_in(&e.store, &p, &e.home, team).await.unwrap();
        assert_eq!(e.live_bytes(), ws1.as_bytes());
        assert_eq!(e.slot_bytes(team), ws1.as_bytes());
        assert_eq!(e.slot_bytes(&two), ws2.as_bytes());
        assert_eq!(e.all_slots().len(), 3);
    }

    #[test]
    fn login_command_runs_device_auth_in_tmp_home() {
        let home = Path::new("tmp-home");
        let cmd = login_command(home);
        let std = cmd.as_std();
        let args: Vec<_> = std.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        if cfg!(windows) {
            assert_eq!(std.get_program(), "cmd");
            assert_eq!(args, ["/C", "codex", "login", "--device-auth"]);
        } else {
            assert_eq!(std.get_program(), "codex");
            assert_eq!(args, ["login", "--device-auth"]);
        }
        let envs: Vec<_> = std.get_envs().collect();
        let os = std::ffi::OsStr::new;
        assert_eq!(envs, [(os("CODEX_HOME"), Some(home.as_os_str())), (os("RUST_BACKTRACE"), None), (os("RUST_LOG"), None)]);
    }
}
