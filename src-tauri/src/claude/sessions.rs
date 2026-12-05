use super::{credentials::read_object, paths::reject_links};
use std::{fs, path::Path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionState {
    Clear,
    Owned,
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessState {
    Gone,
    Alive,
    Unknown,
}
pub(crate) trait ProcessProbe {
    fn inspect(&self, pid: u32, start: Option<&str>) -> ProcessState;
}
pub(crate) trait Sessions: Send + Sync {
    fn state(&self, homes: &[&Path]) -> SessionState;
    fn state_before(&self, strict: &[&Path], homes: &[&Path], _before_ms: i64) -> SessionState {
        let all: Vec<&Path> = strict.iter().chain(homes).copied().collect();
        self.state(&all)
    }
}
pub(crate) struct NativeSessions;

#[cfg(test)]
pub(crate) fn scan(home: &Path, probe: &impl ProcessProbe) -> SessionState {
    scan_before(home, probe, None)
}

fn scan_before(home: &Path, probe: &impl ProcessProbe, before_ms: Option<i64>) -> SessionState {
    let dir = home.join("sessions");
    if reject_links(&dir).is_err() {
        return SessionState::Unknown;
    }
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return SessionState::Clear,
        Err(_) => return SessionState::Unknown,
    };
    let mut result = SessionState::Clear;
    for e in entries {
        let Ok(e) = e else {
            return SessionState::Unknown;
        };
        if !e
            .path()
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        let Ok(v) = read_object(&e.path()) else {
            return SessionState::Unknown;
        };
        if before_ms.is_some_and(|before| v["startedAt"].as_i64().is_some_and(|started| started >= before)) {
            continue;
        }
        let Some(pid) = v["pid"]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .filter(|p| *p > 1)
        else {
            return SessionState::Unknown;
        };
        match probe.inspect(pid, v["procStartFt"].as_str()) {
            ProcessState::Gone => (),
            ProcessState::Alive => result = SessionState::Owned,
            ProcessState::Unknown => return SessionState::Unknown,
        }
    }
    result
}

struct NativeProcess;
impl ProcessProbe for NativeProcess {
    fn inspect(&self, pid: u32, _: Option<&str>) -> ProcessState {
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError},
                System::Threading::{
                    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                },
            };
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if handle.is_null() {
                return if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
                    ProcessState::Gone
                } else {
                    ProcessState::Unknown
                };
            }
            let mut code = 0;
            let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
            unsafe {
                CloseHandle(handle);
            }
            if ok == 0 {
                ProcessState::Unknown
            } else if code == 259 {
                ProcessState::Alive
            } else {
                ProcessState::Gone
            }
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            ProcessState::Unknown
        }
    }
}

impl Sessions for NativeSessions {
    fn state(&self, homes: &[&Path]) -> SessionState {
        native_state(homes, &[], None)
    }
    fn state_before(&self, strict: &[&Path], homes: &[&Path], before_ms: i64) -> SessionState {
        native_state(strict, homes, Some(before_ms))
    }
}

fn native_state(strict: &[&Path], homes: &[&Path], before_ms: Option<i64>) -> SessionState {
    let scans = strict.iter().map(|h| (h, None)).chain(homes.iter().map(|h| (h, before_ms)));
    for (home, before) in scans {
        let s = scan_before(home, &NativeProcess, before);
        if s != SessionState::Clear {
            return s;
        }
    }
    process_census(before_ms)
}

#[cfg(windows)]
fn started_ms(pid: u32) -> Option<i64> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME},
        System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    let ok = unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
    unsafe {
        CloseHandle(handle);
    }
    let ticks = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
    (ok != 0).then(|| (ticks as i64 - 116_444_736_000_000_000) / 10_000)
}

fn process_census(before_ms: Option<i64>) -> SessionState {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE},
            System::Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
        };
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return SessionState::Unknown;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
        let mut result = SessionState::Clear;
        while ok != 0 {
            let name = String::from_utf16_lossy(
                &entry.szExeFile[..entry
                    .szExeFile
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(entry.szExeFile.len())],
            );
            if ["claude.exe", "node.exe", "bun.exe"]
                .iter()
                .any(|n| name.eq_ignore_ascii_case(n))
                && !before_ms.is_some_and(|before| started_ms(entry.th32ProcessID).is_some_and(|started| started >= before))
            {
                result = SessionState::Unknown;
                break;
            }
            ok = unsafe { Process32NextW(snapshot, &mut entry) };
        }
        if ok == 0 && unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
            result = SessionState::Unknown;
        }
        unsafe {
            CloseHandle(snapshot);
        }
        result
    }
    #[cfg(not(windows))]
    {
        let _ = before_ms;
        SessionState::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Probe(ProcessState);
    impl ProcessProbe for Probe {
        fn inspect(&self, _: u32, _: Option<&str>) -> ProcessState {
            self.0
        }
    }
    #[test]
    fn missing_corrupt_owned_unknown_and_dead_records_are_distinct() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(
            scan(t.path(), &Probe(ProcessState::Unknown)),
            SessionState::Clear
        );
        fs::create_dir(t.path().join("sessions")).unwrap();
        let record = t.path().join("sessions/1.json");
        fs::write(&record, b"bad").unwrap();
        assert_eq!(
            scan(t.path(), &Probe(ProcessState::Gone)),
            SessionState::Unknown
        );
        fs::write(&record, br#"{"pid":1234,"procStartFt":"fixture"}"#).unwrap();
        for (p, s) in [
            (ProcessState::Gone, SessionState::Clear),
            (ProcessState::Alive, SessionState::Owned),
            (ProcessState::Unknown, SessionState::Unknown),
        ] {
            assert_eq!(scan(t.path(), &Probe(p)), s);
        }
    }
    #[cfg(windows)]
    #[test]
    fn stale_record_for_a_live_pid_is_conservatively_refused() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("sessions")).unwrap();
        fs::write(
            t.path().join("sessions/stale.json"),
            serde_json::json!({"pid":std::process::id(),"procStartFt":"0"}).to_string(),
        )
        .unwrap();
        assert_eq!(scan(t.path(), &NativeProcess), SessionState::Owned);
    }
    #[test]
    fn sessions_started_after_the_saved_copy_do_not_block_its_refresh() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("sessions")).unwrap();
        let alive = Probe(ProcessState::Alive);
        fs::write(t.path().join("sessions/1.json"), br#"{"pid":1234,"startedAt":2000}"#).unwrap();
        assert_eq!(scan_before(t.path(), &alive, Some(1000)), SessionState::Clear);
        assert_eq!(scan_before(t.path(), &alive, Some(3000)), SessionState::Owned);
        assert_eq!(scan_before(t.path(), &alive, None), SessionState::Owned);
        fs::write(t.path().join("sessions/2.json"), br#"{"pid":4321}"#).unwrap();
        assert_eq!(scan_before(t.path(), &alive, Some(1000)), SessionState::Owned);
    }
    #[cfg(windows)]
    #[test]
    fn the_current_process_start_is_readable_and_in_the_past() {
        let started = started_ms(std::process::id()).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        assert!(started <= now && started > now - 86_400_000);
    }
}
