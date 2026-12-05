use super::paths::reject_links;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialError {
    Absent,
    Corrupt,
    Unreadable,
    UnknownIdentity,
    Unsupported,
}

impl From<CredentialError> for io::Error {
    fn from(e: CredentialError) -> Self {
        io::Error::other(format!("Claude credential state: {e:?}"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClaudeIdentity {
    pub account_uuid: String,
    pub organization_uuid: String,
    pub email: Option<String>,
    pub subscription: Option<String>,
}

impl ClaudeIdentity {
    pub fn same_owner(&self, other: &Self) -> bool {
        self.account_uuid == other.account_uuid && self.organization_uuid == other.organization_uuid
    }
}

pub(crate) struct CredentialDocument {
    pub(super) value: Value,
}

pub(crate) fn read_object(path: &Path) -> Result<Value, CredentialError> {
    reject_links(path).map_err(|_| CredentialError::Unreadable)?;
    let f = fs::File::open(path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            CredentialError::Absent
        } else {
            CredentialError::Unreadable
        }
    })?;
    let mut bytes = Vec::new();
    f.take(1_048_577)
        .read_to_end(&mut bytes)
        .map_err(|_| CredentialError::Unreadable)?;
    if bytes.len() > 1_048_576 {
        return Err(CredentialError::Corrupt);
    }
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| CredentialError::Corrupt)?;
    if !v.is_object() {
        return Err(CredentialError::Corrupt);
    }
    Ok(v)
}

pub(crate) fn text(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
        .map(str::to_owned)
}

impl CredentialDocument {
    pub(crate) fn read(path: &Path) -> Result<Self, CredentialError> {
        let value = read_object(path)?;
        if !value["claudeAiOauth"]["accessToken"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 65_536 && !s.chars().any(char::is_control))
        {
            return Err(CredentialError::Corrupt);
        }
        Ok(Self { value })
    }

    pub(crate) fn identity(&self, config: &Path) -> Result<ClaudeIdentity, CredentialError> {
        let v = read_object(config)?;
        let a = &v["oauthAccount"];
        let identity = ClaudeIdentity {
            account_uuid: text(&a["accountUuid"]).ok_or(CredentialError::UnknownIdentity)?,
            organization_uuid: text(&a["organizationUuid"])
                .ok_or(CredentialError::UnknownIdentity)?,
            email: text(&a["emailAddress"]),
            subscription: text(&self.value["claudeAiOauth"]["subscriptionType"]),
        };
        if self.reflected_secret(&serde_json::to_value(&identity).map_err(|_| CredentialError::UnknownIdentity)?) {return Err(CredentialError::UnknownIdentity);}
        Ok(identity)
    }

    pub(crate) fn bearer(&self) -> &str {
        self.value["claudeAiOauth"]["accessToken"].as_str().unwrap()
    }
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        self.value == other.value
    }

    pub(crate) fn same_lineage(&self, other: &Self) -> bool {
        self.bearer() == other.bearer() || self.refresh_grant().zip(other.refresh_grant()).is_some_and(|(a,b)| a == b)
    }

    pub(crate) fn refresh_grant(&self) -> Option<&str> {
        self.value["claudeAiOauth"]["refreshToken"].as_str().filter(|s| !s.is_empty() && s.len() <= 65_536 && !s.chars().any(char::is_control))
    }

    pub(crate) fn expires_soon(&self, now: i64) -> bool {
        self.value["claudeAiOauth"]["expiresAt"].as_i64().is_none_or(|ms| ms <= now.saturating_add(300).saturating_mul(1000))
    }

    pub(crate) fn expired(&self, now: i64) -> bool {
        self.value["claudeAiOauth"]["expiresAt"].as_i64().is_some_and(|ms| ms <= now.saturating_mul(1000))
    }

    pub(crate) fn successor(&self, reply: &Value, now: i64) -> Option<Self> {
        fn valid(v: &Value) -> Option<&str> { v.as_str().filter(|s| !s.is_empty() && s.len() <= 65_536 && !s.chars().any(char::is_control)) }
        let access = valid(&reply["access_token"])?;
        let seconds = reply["expires_in"].as_i64().filter(|s| *s > 0 && *s <= 31_536_000)?;
        let mut value = self.value.clone();
        value["claudeAiOauth"]["accessToken"] = access.into();
        value["claudeAiOauth"]["expiresAt"] = now.checked_add(seconds)?.checked_mul(1000)?.into();
        if !reply["refresh_token"].is_null() { value["claudeAiOauth"]["refreshToken"] = valid(&reply["refresh_token"] )?.into(); }
        if let Some(scope) = reply["scope"].as_str() {
            if scope.len() > 4096 || scope.chars().any(char::is_control) { return None; }
            value["claudeAiOauth"]["scopes"] = serde_json::json!(scope.split_whitespace().collect::<Vec<_>>());
        }
        Some(Self { value })
    }

    pub(crate) fn reflected_secret(&self, response: &Value) -> bool {
        fn contains(v: &Value, secret: &str) -> bool {
            match v {
                Value::String(s) => s.contains(secret),
                Value::Array(a) => a.iter().any(|v| contains(v, secret)),
                Value::Object(o) => o
                    .iter()
                    .any(|(k, v)| k.contains(secret) || contains(v, secret)),
                _ => false,
            }
        }
        ["accessToken", "refreshToken"]
            .iter()
            .filter_map(|k| self.value["claudeAiOauth"][k].as_str())
            .filter(|s| !s.is_empty())
            .any(|s| contains(response, s))
    }
}

pub fn supported_storage() -> Result<(), CredentialError> {
    if cfg!(windows) {
        Ok(())
    } else {
        Err(CredentialError::Unsupported)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn reflected_credentials_in_local_identity_labels_are_rejected() {
        let t = tempfile::tempdir().unwrap();
        let p = fixture(t.path(), "org", "pro");
        let mut auth = CredentialDocument::read(&p.credentials).unwrap();
        auth.value["claudeAiOauth"]["subscriptionType"] = auth.bearer().into();
        assert!(auth.identity(&p.global_config).is_err());
        let auth = CredentialDocument::read(&p.credentials).unwrap();
        let mut config = read_object(&p.global_config).unwrap();
        config["oauthAccount"]["emailAddress"] = format!("{}@example.test",auth.refresh_grant().unwrap()).into();
        fs::write(&p.global_config, serde_json::to_vec(&config).unwrap()).unwrap();
        assert!(auth.identity(&p.global_config).is_err());
        let store=crate::store::Store::new(t.path().join("managed"));
        assert!(store.save_claude(&p,None).is_err());
    }
    use super::*;
    use crate::claude::paths::ClaudePaths;
    use crate::{domain::Service, store::Store};
    use serde_json::json;
    use std::fs;

    pub(crate) fn fixture(home: &Path, org: &str, label: &str) -> ClaudePaths {
        fs::create_dir_all(home.join(".claude")).unwrap();
        let paths = ClaudePaths::resolve(home, None, None).unwrap();
        fs::write(&paths.credentials, json!({"claudeAiOauth":{"accessToken":"synthetic-private-value","refreshToken":"fixture-refresh","subscriptionType":label},"unknown":{"keep":true}}).to_string()).unwrap();
        fs::write(&paths.global_config, json!({"oauthAccount":{"accountUuid":"account-1","organizationUuid":org,"emailAddress":"same@example.test"},"projects":{"keep":true}}).to_string()).unwrap();
        paths
    }

    #[cfg(windows)]
    #[test]
    fn capture_identity_plan_changes_and_aliases_preserve_slot_and_flags() {
        let t = tempfile::tempdir().unwrap();
        let paths = fixture(&t.path().join("live"), "org-a", "pro");
        let st = Store::new(t.path().join("managed"));
        let a = st.save_claude(&paths, Some(" First ")).unwrap();
        st.set_disabled(Service::Claude, &a.key, true).unwrap();
        let original = fs::read(&paths.credentials).unwrap();
        fixture(&t.path().join("live"), "org-a", "max");
        let b = st.save_claude(&paths, None).unwrap();
        assert_eq!(a.dir, b.dir);
        assert!(b.disabled);
        let meta = st.metadata(Service::Claude, &b.key).unwrap();
        assert_eq!(meta.alias.as_deref(), Some("First"));
        assert_eq!(
            meta.claude_identity.unwrap().subscription.as_deref(),
            Some("max")
        );
        let id = meta.id;
        st.set_alias(Service::Claude, &b.key, Some("../../display"))
            .unwrap();
        let restarted = Store::new(st.root.clone());
        assert_eq!(restarted.metadata(Service::Claude, &b.key).unwrap().id, id);
        fixture(&t.path().join("other"), "org-b", "max");
        let other = ClaudePaths::resolve(&t.path().join("other"), None, None).unwrap();
        assert!(st.save_claude(&other, Some("../../DISPLAY")).is_err());
        let c = st.save_claude(&other, None).unwrap();
        assert_ne!(a.dir, c.dir);
        st.remove(Service::Claude, &a.key).unwrap();
        assert!(paths.credentials.exists());
        assert!(paths.global_config.exists());
        assert!(!original.is_empty());
        assert_eq!(st.list(Service::Claude).len(), 1);
    }

    #[test]
    fn incomplete_and_unknown_identity_never_form_saved_accounts() {
        let t = tempfile::tempdir().unwrap();
        let p = fixture(&t.path().join("live"), "org-a", "pro");
        let st = Store::new(t.path().join("managed"));
        fs::write(
            &p.global_config,
            r#"{"oauthAccount":{"emailAddress":"same@example.test"}}"#,
        )
        .unwrap();
        assert!(st.save_claude(&p, None).is_err());
        fs::write(&p.credentials, b"not-json synthetic-private-value").unwrap();
        assert_eq!(
            CredentialDocument::read(&p.credentials).err(),
            Some(CredentialError::Corrupt)
        );
        fs::remove_file(&p.credentials).unwrap();
        assert_eq!(
            CredentialDocument::read(&p.credentials).err(),
            Some(CredentialError::Absent)
        );
        fs::create_dir(&p.credentials).unwrap();
        assert_eq!(
            CredentialDocument::read(&p.credentials).err(),
            Some(CredentialError::Unreadable)
        );
        assert!(st.list(Service::Claude).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn capture_preserves_source_and_unknown_credential_fields() {
        let t = tempfile::tempdir().unwrap();
        let p = fixture(&t.path().join("live"), "org-a", "pro");
        let before = fs::read(&p.credentials).unwrap();
        let config = fs::read(&p.global_config).unwrap();
        let a = Store::new(t.path().join("managed"))
            .save_claude(&p, None)
            .unwrap();
        assert!(fs::read(a.dir.join(".credentials.json")).unwrap() == before);
        assert!(fs::read(&p.credentials).unwrap() == before);
        assert!(fs::read(&p.global_config).unwrap() == config);
    }

    #[cfg(windows)]
    #[test]
    fn corrupt_saved_metadata_is_an_error_and_never_creates_a_replacement_identity() {
        let t = tempfile::tempdir().unwrap();
        let p = fixture(&t.path().join("live"), "org-a", "pro");
        let st = Store::new(t.path().join("managed"));
        let saved = st.save_claude(&p, None).unwrap();
        fs::write(saved.dir.join("metadata.json"), b"corrupt").unwrap();
        assert!(st.claude_accounts().is_err());
        assert!(st.save_claude(&p, None).is_err());
        assert_eq!(fs::read_dir(st.root.join("claude")).unwrap().count(), 1);
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_storage_is_explicitly_unsupported() {
        assert_eq!(supported_storage(), Err(CredentialError::Unsupported));
    }
}
