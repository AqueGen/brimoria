use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct ClaudePaths {
    pub config_home: PathBuf,
    pub credentials: PathBuf,
    pub global_config: PathBuf,
}

impl ClaudePaths {
    pub fn resolve(home: &Path, config: Option<&Path>, secure: Option<&Path>) -> io::Result<Self> {
        if !home.is_absolute()
            || [config, secure]
                .into_iter()
                .flatten()
                .any(|p| !p.as_os_str().is_empty() && !p.is_absolute())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "profile paths must be absolute",
            ));
        }
        let default = home.join(".claude");
        let config_home = normalized(
            config
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(&default),
        )?;
        let storage = match secure {
            None => &config_home,
            Some(p) if p.as_os_str().is_empty() => &default,
            Some(p) => p,
        };
        let global = if config.is_some_and(|p| !p.as_os_str().is_empty()) {
            config_home.clone()
        } else {
            home.to_owned()
        }
        .join(".claude.json");
        let legacy = config_home.join(".config.json");
        let global_config = match fs::symlink_metadata(&legacy) {
            Ok(m) if m.is_file() && (m.len() > 0 || !m.permissions().readonly()) => {
                match fs::symlink_metadata(&global) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => legacy,
                    Err(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "cannot resolve global config",
                        ));
                    }
                    Ok(_) if m.len() == 0 => global,
                    Ok(_) => legacy,
                }
            }
            Ok(m) if m.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "linked profile config is unsupported",
                ));
            }
            Ok(_) => global,
            Err(e) if e.kind() == io::ErrorKind::NotFound => global,
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "cannot resolve legacy config",
                ));
            }
        };
        Ok(Self {
            credentials: normalized(storage)?.join(".credentials.json"),
            config_home,
            global_config,
        })
    }
}

fn normalized(path: &Path) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        use std::{
            ffi::OsString,
            os::windows::ffi::{OsStrExt, OsStringExt},
        };
        use windows_sys::Win32::Globalization::{NormalizationC, NormalizeString};
        let source: Vec<u16> = path.as_os_str().encode_wide().collect();
        let size =
            i32::try_from(source.len()).map_err(|_| io::Error::other("profile path too long"))?;
        let mut estimate = unsafe {
            NormalizeString(
                NormalizationC,
                source.as_ptr(),
                size,
                std::ptr::null_mut(),
                0,
            )
        };
        for _ in 0..3 {
            if estimate <= 0 {
                break;
            }
            let mut buffer = vec![0; estimate as usize];
            let length = unsafe {
                NormalizeString(
                    NormalizationC,
                    source.as_ptr(),
                    size,
                    buffer.as_mut_ptr(),
                    estimate,
                )
            };
            if length > 0 {
                return Ok(PathBuf::from(OsString::from_wide(
                    &buffer[..length as usize],
                )));
            }
            if io::Error::last_os_error().raw_os_error() != Some(122) {
                break;
            }
            estimate = length.checked_neg().unwrap_or(0);
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "profile path cannot be normalized",
        ))
    }
    #[cfg(not(windows))]
    Ok(path.to_owned())
}

pub(crate) fn reject_links(path: &Path) -> io::Result<()> {
    for p in path.ancestors() {
        if p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "parent traversal refused",
            ));
        }
        match fs::symlink_metadata(p) {
            Ok(m) => {
                #[cfg(windows)]
                let linked = {
                    use std::os::windows::fs::MetadataExt;
                    m.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let linked = m.file_type().is_symlink();
                if linked {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "linked profile path refused",
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "cannot inspect profile path",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(windows)]
    #[test]
    fn secure_storage_uses_nfc() {
        let t = tempfile::tempdir().unwrap();
        let storage = t.path().join("e\u{301}");
        assert_eq!(
            ClaudePaths::resolve(t.path(), None, Some(&storage))
                .unwrap()
                .credentials,
            t.path().join("é/.credentials.json")
        );
    }

    #[test]
    fn profile_homes_are_independent_and_empty_secure_override_is_not_unset() {
        let t = tempfile::tempdir().unwrap();
        let h = t.path();
        let p = ClaudePaths::resolve(h, None, None).unwrap();
        assert_eq!(p.credentials, h.join(".claude/.credentials.json"));
        assert_eq!(p.global_config, h.join(".claude.json"));
        let c = h.join("profile");
        let s = h.join("secure");
        assert_eq!(
            ClaudePaths::resolve(h, Some(&c), None).unwrap().credentials,
            c.join(".credentials.json")
        );
        assert_eq!(
            ClaudePaths::resolve(h, Some(&c), Some(std::path::Path::new("")))
                .unwrap()
                .credentials,
            p.credentials
        );
        assert_eq!(
            ClaudePaths::resolve(h, Some(&c), Some(&s))
                .unwrap()
                .credentials,
            s.join(".credentials.json")
        );
        assert_eq!(
            ClaudePaths::resolve(h, Some(&c), None)
                .unwrap()
                .global_config,
            c.join(".claude.json")
        );
        assert!(ClaudePaths::resolve(h, Some(std::path::Path::new("relative")), None).is_err());
    }

    #[test]
    fn legacy_selection_matches_checked_windows_cases() {
        let t = tempfile::tempdir().unwrap();
        let c = t.path().join(".claude");
        fs::create_dir(&c).unwrap();
        let l = c.join(".config.json");
        let g = t.path().join(".claude.json");
        fs::write(&l, b"").unwrap();
        assert_eq!(
            ClaudePaths::resolve(t.path(), None, None)
                .unwrap()
                .global_config,
            l
        );
        let mut perm = fs::metadata(&l).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&l, perm.clone()).unwrap();
        assert_eq!(
            ClaudePaths::resolve(t.path(), None, None)
                .unwrap()
                .global_config,
            g
        );
        perm.set_readonly(false);
        fs::set_permissions(&l, perm).unwrap();
        fs::write(&g, b"{}").unwrap();
        assert_eq!(
            ClaudePaths::resolve(t.path(), None, None)
                .unwrap()
                .global_config,
            g
        );
        fs::write(&l, b"{}").unwrap();
        assert_eq!(
            ClaudePaths::resolve(t.path(), None, None)
                .unwrap()
                .global_config,
            l
        );
    }
}
