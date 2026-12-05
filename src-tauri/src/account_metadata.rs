use crate::claude::credentials::ClaudeIdentity;
use crate::store::write_atomic;
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountMetadata {
    pub id: Uuid,
    pub alias: Option<String>,
    pub claude_identity: Option<ClaudeIdentity>,
}

pub(crate) fn load(dir: &Path) -> io::Result<AccountMetadata> {
    let path = dir.join("metadata.json");
    crate::claude::paths::reject_links(&path)?;
    match fs::read(&path) {
        Ok(b) => {
            let metadata: AccountMetadata = serde_json::from_slice(&b).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid account metadata")
            })?;
            if metadata.id.is_nil()
                || metadata.alias.as_ref().is_some_and(|a| {
                    a.trim() != a
                        || a.is_empty()
                        || a.len() > 128
                        || a.chars().any(char::is_control)
                })
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid account metadata",
                ));
            }
            Ok(metadata)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let m = AccountMetadata {
                id: Uuid::new_v4(),
                alias: None,
                claude_identity: None,
            };
            save(dir, &m)?;
            Ok(m)
        }
        Err(_) => Err(io::Error::other("account metadata unreadable")),
    }
}

pub(crate) fn save(dir: &Path, metadata: &AccountMetadata) -> io::Result<()> {
    write_atomic(
        &dir.join("metadata.json"),
        &serde_json::to_vec(metadata).map_err(|_| io::Error::other("invalid metadata"))?,
    )
}

#[cfg(test)]
mod tests {
    use crate::{domain::Service, store::Store};
    use std::fs;

    #[test]
    fn p1_migration_is_persistent_without_moving_credentials() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("managed"));
        let live = t.path().join("fixture");
        fs::write(&live, b"{}").unwrap();
        let slot = st.save_codex("a (pro)", &live).unwrap();
        fs::remove_file(slot.join("metadata.json")).unwrap();
        st.set_disabled(Service::Codex, "a (pro)", true).unwrap();
        let id = st.metadata(Service::Codex, "a (pro)").unwrap().id;
        st.set_alias(Service::Codex, "a (pro)", Some(" Work "))
            .unwrap();
        let st = Store::new(st.root.clone());
        assert_eq!(st.metadata(Service::Codex, "a (pro)").unwrap().id, id);
        assert_eq!(
            st.aliases(Service::Codex).unwrap()[0].1.as_deref(),
            Some("Work")
        );
        assert!(st.list(Service::Codex)[0].disabled);
        assert_eq!(st.list(Service::Codex)[0].dir, slot);
        st.save_codex("b (pro)", &live).unwrap();
        assert!(
            st.set_alias(Service::Codex, "b (pro)", Some("work"))
                .is_err()
        );
        assert!(
            st.set_alias(Service::Codex, "b (pro)", Some("a (PRO)"))
                .is_err()
        );
        assert!(st.set_alias(Service::Codex, "b (pro)", Some(" ")).is_err());
        st.set_alias(Service::Codex, "a (pro)", None).unwrap();
        assert!(
            st.metadata(Service::Codex, "a (pro)")
                .unwrap()
                .alias
                .is_none()
        );
        assert!(st.set_alias(Service::Codex, "missing", None).is_err());
        fs::write(slot.join("metadata.json"), b"invalid").unwrap();
        assert!(st.metadata(Service::Codex, "a (pro)").is_err());
    }

    #[test]
    fn optional_alias_on_codex_save_survives_a_plan_change() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("live");
        fs::create_dir(&home).unwrap();
        fs::write(
            home.join("auth.json"),
            br#"{"tokens":{"account_id":"fixture-workspace"}}"#,
        )
        .unwrap();
        let st = Store::new(t.path().join("managed"));
        let slot = st
            .save_codex_with_alias("a@example.test (pro)", &home, Some(" Personal "))
            .unwrap();
        let id = st
            .metadata(Service::Codex, "a@example.test (pro)")
            .unwrap()
            .id;
        st.set_disabled(Service::Codex, "a@example.test (pro)", true)
            .unwrap();
        assert_eq!(
            st.save_codex_with_alias("a@example.test (max)", &home, None)
                .unwrap(),
            slot
        );
        let metadata = st.metadata(Service::Codex, "a@example.test (max)").unwrap();
        assert_eq!(metadata.id, id);
        assert_eq!(metadata.alias.as_deref(), Some("Personal"));
        assert!(st.list(Service::Codex)[0].disabled);
    }
}
