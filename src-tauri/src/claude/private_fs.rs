use std::{fs, io, path::Path};

pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
    super::paths::reject_links(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::{
            Foundation::LocalFree,
            Security::{
                Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
                DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
                SECURITY_ATTRIBUTES, SetFileSecurityW,
            },
            Storage::FileSystem::CreateDirectoryW,
        };
        let sddl: Vec<u16> = "D:P(A;OICI;FA;;;OW)\0".encode_utf16().collect();
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut descriptor = std::ptr::null_mut();
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let attrs = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let created = CreateDirectoryW(wide.as_ptr(), &attrs);
            let result = if created == 0 && !path.is_dir() {
                Err(io::Error::last_os_error())
            } else if SetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor,
            ) == 0
            {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            };
            LocalFree(descriptor);
            result
        }
    }
    #[cfg(not(windows))]
    {
        fs::create_dir_all(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn windows_directory_and_child_have_only_owner_rights() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("private");
        private_dir(&dir).unwrap();
        fs::write(dir.join("fixture"), b"non-secret").unwrap();
        let output = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference='Stop'; $d=Get-Acl -LiteralPath $env:BRIMORIA_ACL_FIXTURE; $f=Get-Acl -LiteralPath (Join-Path $env:BRIMORIA_ACL_FIXTURE 'fixture'); $d.Access + $f.Access | ForEach-Object { '{0} {1} {2}' -f $_.IdentityReference, $_.FileSystemRights, $_.IsInherited }; 'protected=' + $d.AreAccessRulesProtected; if (!$d.AreAccessRulesProtected -or $d.Access.Count -ne 1 -or $f.Access.Count -ne 1 -or $d.Access[0].IdentityReference.Translate([System.Security.Principal.SecurityIdentifier]).Value -ne 'S-1-3-4') { exit 1 }"])
            .env("BRIMORIA_ACL_FIXTURE", &dir).env_remove("PSModulePath").output().unwrap();
        assert!(output.status.success(), "private DACL validation failed: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
}
