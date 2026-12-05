use super::paths::{ClaudePaths, reject_links};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockError {
    Busy,
    Malformed,
    Unreadable,
    Compromised,
}

trait Clock {
    fn now(&self) -> SystemTime;
    fn ticks(&self) -> Duration;
    fn sleep(&self, duration: Duration);
}
struct RealClock(std::time::Instant);
impl Clock for RealClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
    fn ticks(&self) -> Duration {
        self.0.elapsed()
    }
    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

pub(crate) fn suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    identity: [u64; 2],
    modified: SystemTime,
}

fn stamp(path: &Path) -> Result<Stamp, LockError> {
    reject_links(path).map_err(|_| LockError::Malformed)?;
    let m = fs::symlink_metadata(path).map_err(|_| LockError::Unreadable)?;
    if !m.is_dir() {
        return Err(LockError::Malformed);
    }
    Ok(Stamp {
        identity: file_identity(&directory_file(path, false).map_err(|_| LockError::Unreadable)?)
            .map_err(|_| LockError::Unreadable)?,
        modified: m.modified().map_err(|_| LockError::Unreadable)?,
    })
}

fn directory_file(path: &Path, writable: bool) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES,
        };
        options
            .access_mode(FILE_READ_ATTRIBUTES | if writable { FILE_WRITE_ATTRIBUTES } else { 0 })
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    #[cfg(not(windows))]
    {
        let _ = writable;
        options.read(true);
    }
    options.open(path)
}

fn file_identity(file: &fs::File) -> io::Result<[u64; 2]> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok([
            u64::from(info.dwVolumeSerialNumber),
            u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
        ])
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata()?;
        Ok([m.dev(), m.ino()])
    }
}

#[cfg(test)]
fn touch(path: &Path, now: SystemTime) -> io::Result<()> {
    directory_file(path, true)?.set_modified(now)
}

fn takeover(
    path: &Path,
    observed: Stamp,
    stale: Duration,
    now: SystemTime,
) -> Result<bool, LockError> {
    let gate = suffix(path, ".takeover");
    match fs::create_dir(&gate) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(_) => return Err(LockError::Unreadable),
    }
    let result = (|| {
        if suffix(path, ".owner")
            .try_exists()
            .map_err(|_| LockError::Unreadable)?
        {
            return Ok(false);
        }
        let current = stamp(path)?;
        if current != observed || now.duration_since(current.modified).unwrap_or_default() <= stale
        {
            return Ok(false);
        }
        match fs::remove_dir(path) {
            Ok(()) => Ok(true),
            Err(_) => Ok(false),
        }
    })();
    let _ = fs::remove_dir(gate);
    result
}

pub(crate) struct DirectoryLock {
    path: PathBuf,
    identity: [u64; 2],
    handle: fs::File,
    stop: Option<mpsc::Sender<()>>,
    heartbeat: Option<thread::JoinHandle<()>>,
    compromised: Arc<AtomicBool>,
}

impl DirectoryLock {
    pub(crate) fn acquire(
        path: &Path,
        timeout: Duration,
        stale: Duration,
    ) -> Result<Self, LockError> {
        let mut guard =
            Self::acquire_with(path, timeout, stale, &RealClock(std::time::Instant::now()))?;
        let (tx, rx) = mpsc::channel();
        let path = guard.path.clone();
        let identity = guard.identity;
        let handle = guard
            .handle
            .try_clone()
            .map_err(|_| LockError::Unreadable)?;
        let bad = guard.compromised.clone();
        guard.stop = Some(tx);
        guard.heartbeat = Some(thread::spawn(move || {
            while rx.recv_timeout(Duration::from_secs(3)) == Err(mpsc::RecvTimeoutError::Timeout) {
                if !stamp(&path).is_ok_and(|s| s.identity == identity)
                    || handle.set_modified(SystemTime::now()).is_err()
                {
                    bad.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }));
        Ok(guard)
    }

    fn acquire_with(
        path: &Path,
        timeout: Duration,
        stale: Duration,
        clock: &dyn Clock,
    ) -> Result<Self, LockError> {
        reject_links(path).map_err(|_| LockError::Malformed)?;
        let start = clock.ticks();
        loop {
            match fs::create_dir(path) {
                Ok(()) => {
                    let handle = directory_file(path, true).map_err(|_| LockError::Unreadable)?;
                    let identity = file_identity(&handle).map_err(|_| LockError::Unreadable)?;
                    if handle.set_modified(clock.now()).is_err() {
                        let _ = fs::remove_dir(path);
                        return Err(LockError::Unreadable);
                    }
                    return Ok(Self {
                        path: path.to_owned(),
                        identity,
                        handle,
                        stop: None,
                        heartbeat: None,
                        compromised: Arc::new(AtomicBool::new(false)),
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(_) => return Err(LockError::Unreadable),
            }
            let elapsed = clock.ticks().saturating_sub(start);
            if elapsed >= timeout {
                return Err(LockError::Busy);
            }
            match stamp(path) {
                Ok(s) => {
                    if clock.now().duration_since(s.modified).unwrap_or_default() > stale
                        && takeover(path, s, stale, clock.now())?
                    {
                        continue;
                    }
                }
                Err(e) if matches!(path.try_exists(), Ok(false)) => {
                    let _ = e;
                }
                Err(e) => return Err(e),
            }
            clock.sleep(Duration::from_millis(25).min(timeout.saturating_sub(elapsed)));
        }
    }

    pub(crate) fn healthy(&self) -> bool {
        !self.compromised.load(Ordering::SeqCst)
            && stamp(&self.path).is_ok_and(|s| s.identity == self.identity)
    }

    #[cfg(test)]
    fn pulse(&self, now: SystemTime) -> Result<(), LockError> {
        if !self.healthy() {
            return Err(LockError::Compromised);
        }
        self.handle
            .set_modified(now)
            .map_err(|_| LockError::Unreadable)
    }
}

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.heartbeat.take() {
            let _ = handle.join();
        }
        if self.healthy() {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

pub(crate) struct ClaudeFileLocks {
    guards: Vec<DirectoryLock>,
}
impl ClaudeFileLocks {
    pub(crate) fn acquire(paths: &ClaudePaths, timeout: Duration) -> Result<Self, LockError> {
        Self::acquire_profiles(paths, None, timeout)
    }

    pub(crate) fn acquire_profiles(
        live: &ClaudePaths,
        target: Option<&ClaudePaths>,
        timeout: Duration,
    ) -> Result<Self, LockError> {
        let start = std::time::Instant::now();
        let mut profiles = vec![live];
        profiles.extend(target);
        profiles.sort_by(|a, b| a.config_home.cmp(&b.config_home));
        profiles.dedup_by(|a, b| a.config_home == b.config_home);
        let mut locks = Self { guards: Vec::new() };
        for paths in profiles {
            let canonical = fs::canonicalize(&paths.config_home).map_err(|_| LockError::Unreadable)?;
            for (path, stale) in [
                (paths.config_home.join(".oauth_refresh.lock"), 60),
                (suffix(&canonical, ".lock"), 60),
                (suffix(&paths.global_config, ".lock"), 10),
            ] {
                locks.guards.push(DirectoryLock::acquire(
                    &path,
                    timeout.saturating_sub(start.elapsed()),
                    Duration::from_secs(stale),
                )?);
            }
        }
        Ok(locks)
    }
    pub(crate) fn healthy(&self) -> bool {
        self.guards.iter().all(DirectoryLock::healthy)
    }
}

impl Drop for ClaudeFileLocks {
    fn drop(&mut self) {
        while self.guards.pop().is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct FakeClock(AtomicU64);
    impl Clock for FakeClock {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH + Duration::from_millis(self.0.load(Ordering::SeqCst))
        }
        fn ticks(&self) -> Duration {
            Duration::from_millis(self.0.load(Ordering::SeqCst))
        }
        fn sleep(&self, duration: Duration) {
            self.0
                .fetch_add(duration.as_millis() as u64, Ordering::SeqCst);
        }
    }

    #[test]
    fn fresh_lock_timeout_is_bounded_and_malformed_lock_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("lock");
        fs::create_dir(&path).unwrap();
        let clock = FakeClock(AtomicU64::new(100_000));
        touch(&path, clock.now()).unwrap();
        assert_eq!(
            DirectoryLock::acquire_with(
                &path,
                Duration::from_millis(75),
                Duration::from_secs(60),
                &clock
            )
            .err(),
            Some(LockError::Busy)
        );
        assert!(clock.0.load(Ordering::SeqCst) <= 100_075);
        fs::remove_dir(&path).unwrap();
        fs::write(&path, b"bad lock").unwrap();
        assert_eq!(
            DirectoryLock::acquire_with(
                &path,
                Duration::from_secs(1),
                Duration::from_secs(60),
                &clock
            )
            .err(),
            Some(LockError::Malformed)
        );
    }

    #[test]
    fn heartbeat_stale_takeover_and_generation_safe_drop() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("lock");
        fs::create_dir(&path).unwrap();
        let clock = FakeClock(AtomicU64::new(200_000));
        touch(&path, SystemTime::UNIX_EPOCH + Duration::from_secs(1)).unwrap();
        let guard = DirectoryLock::acquire_with(
            &path,
            Duration::from_secs(1),
            Duration::from_secs(60),
            &clock,
        )
        .unwrap();
        guard.pulse(clock.now()).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            clock.now()
        );
        assert_eq!(
            DirectoryLock::acquire_with(
                &path,
                Duration::from_millis(25),
                Duration::from_secs(60),
                &clock
            )
            .err(),
            Some(LockError::Busy)
        );
        drop(guard);
        assert!(!path.exists());
    }

    #[test]
    fn takeover_rechecks_timestamp_and_never_removes_unknown_owner_record() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("lock");
        fs::create_dir(&path).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        touch(&path, old).unwrap();
        let observed = stamp(&path).unwrap();
        touch(&path, SystemTime::now()).unwrap();
        assert!(!takeover(&path, observed, Duration::from_secs(60), SystemTime::now()).unwrap());
        touch(&path, old).unwrap();
        fs::write(suffix(&path, ".owner"), b"unverified-owner").unwrap();
        assert!(
            !takeover(
                &path,
                stamp(&path).unwrap(),
                Duration::from_secs(60),
                SystemTime::now()
            )
            .unwrap()
        );
        assert!(path.exists());
    }

    #[test]
    fn replaced_directory_is_never_touched_or_released_by_old_holder() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("lock");
        let clock = FakeClock(AtomicU64::new(200_000));
        let guard = DirectoryLock::acquire_with(
            &path,
            Duration::from_secs(1),
            Duration::from_secs(60),
            &clock,
        )
        .unwrap();
        fs::remove_dir(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let current = stamp(&path).unwrap();
        assert!(!guard.healthy());
        assert_eq!(guard.pulse(clock.now()).err(), Some(LockError::Compromised));
        drop(guard);
        assert!(path.is_dir());
        assert!(stamp(&path).unwrap() == current);
    }

    #[test]
    fn ordered_acquisition_releases_primary_when_legacy_is_busy() {
        let t = tempfile::tempdir().unwrap();
        let p = super::super::paths::ClaudePaths::resolve(t.path(), None, None).unwrap();
        fs::create_dir_all(&p.config_home).unwrap();
        fs::create_dir(suffix(&p.config_home, ".lock")).unwrap();
        assert!(ClaudeFileLocks::acquire(&p, Duration::from_millis(40)).is_err());
        assert!(!p.config_home.join(".oauth_refresh.lock").exists());
    }
}
