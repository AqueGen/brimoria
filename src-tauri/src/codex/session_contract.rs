#[cfg(test)]
use crate::claude::sessions::SessionState;

#[cfg(test)]
enum ProcessEvidence {
    OwnedChild,
    ConflictingHome,
    SeparateHome,
    Unattributed,
}

#[cfg(test)]
fn preflight(census: Option<&[ProcessEvidence]>) -> SessionState {
    let Some(processes) = census else {
        return SessionState::Unknown;
    };
    if processes
        .iter()
        .any(|p| matches!(p, ProcessEvidence::ConflictingHome))
    {
        SessionState::Owned
    } else if processes
        .iter()
        .any(|p| matches!(p, ProcessEvidence::Unattributed))
    {
        SessionState::Unknown
    } else {
        SessionState::Clear
    }
}

#[cfg(windows)]
pub(crate) fn creation_time(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetProcessTimes};
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    (unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } != 0)
        .then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

#[cfg(windows)]
pub(crate) fn native_clear(owned: &[(u32, u64)]) -> bool {
    use std::collections::HashMap;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    };

    fn started(pid: u32) -> Option<u64> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let result = creation_time(handle);
        unsafe { CloseHandle(handle) };
        result
    }

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return false;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    let mut parents = HashMap::new();
    let mut candidates = Vec::new();
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        let name = String::from_utf16_lossy(&entry.szExeFile)
            .trim_end_matches('\0')
            .to_ascii_lowercase();
        let pid = entry.th32ProcessID;
        parents.insert(pid, entry.th32ParentProcessID);
        if name.contains("codex") || matches!(name.as_str(), "node.exe" | "bun.exe") {
            candidates.push(pid);
        }
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    let complete = unsafe { GetLastError() } == ERROR_NO_MORE_FILES;
    unsafe { CloseHandle(snapshot) };
    complete
        && candidates.into_iter().all(|mut pid| {
            let Some(mut child_time) = started(pid) else {
                return false;
            };
            for _ in 0..parents.len() {
                if owned.contains(&(pid, child_time)) {
                    return true;
                }
                let Some(&parent) = parents.get(&pid) else {
                    return false;
                };
                let Some(parent_time) = started(parent) else {
                    return false;
                };
                if parent_time >= child_time {
                    return false;
                }
                pid = parent;
                child_time = parent_time;
            }
            false
        })
}

#[cfg(not(windows))]
pub(crate) fn native_clear(_owned: &[(u32, u64)]) -> bool {
    false
}

#[test]
fn unattended_mutation_requires_a_new_clear_census_at_the_boundary() {
    use ProcessEvidence::*;
    assert_eq!(preflight(Some(&[])), SessionState::Clear);
    assert_eq!(
        preflight(Some(&[OwnedChild, SeparateHome])),
        SessionState::Clear
    );
    assert_eq!(
        preflight(Some(&[OwnedChild, ConflictingHome])),
        SessionState::Owned
    );
    assert_eq!(
        preflight(Some(&[OwnedChild, Unattributed])),
        SessionState::Unknown
    );
    assert_eq!(preflight(None), SessionState::Unknown);
}
