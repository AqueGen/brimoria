use super::credentials::{CredentialDocument, CredentialError, read_object};
use crate::store::write_atomic;
use std::{io, path::Path};

const FILE: &str = "grant-binding.json";

fn fingerprint(auth: &CredentialDocument) -> Option<String> {
    let digest = ring::digest::digest(&ring::digest::SHA256, auth.refresh_grant()?.as_bytes());
    Some(digest.as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub(crate) fn record(slot: &Path, auth: &CredentialDocument, private_since_ms: Option<i64>) -> io::Result<()> {
    let fingerprint = fingerprint(auth).ok_or_else(|| io::Error::other("no refresh grant"))?;
    let body = serde_json::json!({ "fingerprint": fingerprint, "privateSinceMs": private_since_ms });
    write_atomic(&slot.join(FILE), body.to_string().as_bytes())
}

fn matching(slot: &Path, auth: &CredentialDocument) -> io::Result<Option<serde_json::Value>> {
    let value = match read_object(&slot.join(FILE)) {
        Ok(value) => value,
        Err(CredentialError::Absent) => return Ok(None),
        Err(_) => return Err(io::Error::other("grant binding unreadable")),
    };
    let same = fingerprint(auth).is_some_and(|f| value["fingerprint"].as_str() == Some(f.as_str()));
    Ok(same.then_some(value))
}

pub(crate) fn bound(slot: &Path, auth: &CredentialDocument) -> bool {
    matching(slot, auth).ok().flatten().is_some()
}

pub(crate) fn private_since(slot: &Path, auth: &CredentialDocument) -> Option<i64> {
    matching(slot, auth).ok().flatten()?["privateSinceMs"].as_i64()
}

pub(crate) fn record_if_absent(slot: &Path, auth: &CredentialDocument) -> io::Result<()> {
    let fingerprint = fingerprint(auth).ok_or_else(|| io::Error::other("no refresh grant"))?;
    let staged = slot.join(format!(".{}.binding", uuid::Uuid::new_v4()));
    write_atomic(&staged, serde_json::json!({ "fingerprint": fingerprint, "privateSinceMs": null }).to_string().as_bytes())?;
    let linked = std::fs::hard_link(&staged, slot.join(FILE));
    let _ = std::fs::remove_file(&staged);
    match linked {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

pub(crate) fn invalidate(slot: &Path, auth: &CredentialDocument) -> io::Result<()> {
    match matching(slot, auth)? {
        Some(value) if !value["privateSinceMs"].is_null() => record(slot, auth, None),
        _ => Ok(()),
    }
}

pub(crate) fn advance(slot: &Path, predecessor: &CredentialDocument, successor: &CredentialDocument) -> io::Result<()> {
    if bound(slot, successor) {
        return Ok(());
    }
    record(slot, successor, Some(private_since(slot, predecessor).unwrap_or_else(now_ms)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn grant(token: &str) -> CredentialDocument {
        CredentialDocument { value: json!({"claudeAiOauth": {"refreshToken": token}}) }
    }

    #[test]
    fn a_binding_holds_only_for_the_grant_it_was_recorded_for() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(private_since(t.path(), &grant("a")), None);
        record(t.path(), &grant("a"), Some(1234)).unwrap();
        assert_eq!(private_since(t.path(), &grant("a")), Some(1234));
        assert_eq!(private_since(t.path(), &grant("b")), None);
        assert!(!std::fs::read_to_string(t.path().join(FILE)).unwrap().contains("\"a\""));
        assert!(record(t.path(), &CredentialDocument { value: json!({}) }, Some(1)).is_err());
    }

    #[test]
    fn invalidation_keeps_the_identity_proof_and_advance_carries_the_boundary() {
        let t = tempfile::tempdir().unwrap();
        record(t.path(), &grant("a"), Some(1234)).unwrap();
        advance(t.path(), &grant("a"), &grant("b")).unwrap();
        assert_eq!(private_since(t.path(), &grant("b")), Some(1234));
        advance(t.path(), &grant("a"), &grant("b")).unwrap();
        assert_eq!(private_since(t.path(), &grant("b")), Some(1234));
        invalidate(t.path(), &grant("b")).unwrap();
        assert!(bound(t.path(), &grant("b")));
        assert_eq!(private_since(t.path(), &grant("b")), None);
        advance(t.path(), &grant("b"), &grant("c")).unwrap();
        assert!(private_since(t.path(), &grant("c")).is_some_and(|ms| ms > 1234));
        std::fs::write(t.path().join(FILE), b"bad").unwrap();
        assert!(invalidate(t.path(), &grant("c")).is_err(), "an unreadable binding stops activation");
        assert!(!bound(t.path(), &grant("c")));
    }

    #[test]
    fn a_late_repair_never_replaces_a_newer_binding() {
        let t = tempfile::tempdir().unwrap();
        record(t.path(), &grant("b"), Some(1234)).unwrap();
        record_if_absent(t.path(), &grant("a")).unwrap();
        assert_eq!(private_since(t.path(), &grant("b")), Some(1234));
        assert!(!bound(t.path(), &grant("a")));
        std::fs::remove_file(t.path().join(FILE)).unwrap();
        record_if_absent(t.path(), &grant("a")).unwrap();
        assert!(bound(t.path(), &grant("a")));
        assert_eq!(private_since(t.path(), &grant("a")), None);
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1);
    }
}
