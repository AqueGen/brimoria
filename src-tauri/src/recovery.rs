use crate::{domain::Service, store::{Store, write_atomic}, claude::{accounts::ClaudeAccounts, paths::reject_links}};
use serde::{Deserialize, Serialize};
use std::{fs, path::{Path, PathBuf}, sync::Arc};

const GROUPS: &[&str] = &["refresh", "unclaimed", "switch", "codex"];
const ERROR: &str = "Recovery data unavailable; retained for retry";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryEntry {
    pub id: String,
    pub service: Service,
    pub created_at: Option<i64>,
    pub reason: &'static str,
    pub readability: &'static str,
    pub identity: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct IndexEntry { id: uuid::Uuid, group: String, name: String }

fn index(store: &Store) -> Result<Vec<IndexEntry>, String> {
    let path = store.root.join("recovery/index.json");
    reject_links(&path).map_err(|_| ERROR)?;
    let mut index: Vec<IndexEntry> = match fs::read(&path) {
        Ok(b) if b.len() <= 1_048_576 => serde_json::from_slice(&b).map_err(|_| ERROR)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        _ => return Err(ERROR.into()),
    };
    for group in GROUPS {
        let root = store.root.join("recovery").join(group);
        reject_links(&root).map_err(|_| ERROR)?;
        let entries = match fs::read_dir(&root) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(ERROR.into()),
        };
        for entry in entries {
            let entry = entry.map_err(|_| ERROR)?;
            let name = entry.file_name().into_string().map_err(|_| ERROR)?;
            if !index.iter().any(|i| i.group == *group && i.name == name) {
                index.push(IndexEntry { id: uuid::Uuid::new_v4(), group: (*group).into(), name });
            }
        }
    }
    if !index.is_empty() {
        crate::claude::private_fs::private_dir(&store.root.join("recovery")).map_err(|_| ERROR)?;
        write_atomic(&path, &serde_json::to_vec(&index).map_err(|_| ERROR)?).map_err(|_| ERROR)?;
    }
    Ok(index)
}

fn path(store: &Store, entry: &IndexEntry) -> Result<PathBuf, String> {
    if !GROUPS.contains(&entry.group.as_str()) || entry.id.is_nil() || entry.name.is_empty()
        || Path::new(&entry.name).components().count() != 1
        || !matches!(Path::new(&entry.name).components().next(), Some(std::path::Component::Normal(_))) {
        return Err(ERROR.into());
    }
    Ok(store.root.join("recovery").join(&entry.group).join(&entry.name))
}

pub fn list(store: &Store) -> Result<Vec<RecoveryEntry>, String> {
    let mut out = vec![];
    for entry in index(store)? {
        let path = path(store, &entry)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(ERROR.into()),
        };
        use crate::claude::credentials::{read_object, CredentialError, CredentialDocument};
        let manifest = read_object(&path.join("manifest.json"));
        let readability = if reject_links(&path).is_err() {"unreadable"} else {match manifest.as_ref() {
            Err(CredentialError::Absent) => "unknown",
            Err(_) => "unreadable",
            Ok(m) if m["version"] == 1 && match entry.group.as_str() {
                "refresh" => m["account_id"].as_str().is_some_and(|s|uuid::Uuid::parse_str(s).is_ok()) && matches!(m["state"].as_str(),Some("pending"|"invalid_grant"|"invalid_client")) && CredentialDocument::read(&path.join("predecessor")).is_ok(),
                "switch" => matches!(m["phase"].as_str(),Some("Prepared"|"Credentials"|"Config"|"Published"|"Restoring"|"RolledBack")) && m["old_credentials"].is_boolean() && m["old_config"].is_boolean() && read_object(&path.join("new-config")).is_ok() && CredentialDocument::read(&path.join("new-credentials")).is_ok(),
                "codex" => m["service"] == "codex",
                _ => false,
            } => "readable",
            Ok(_) => "unreadable",
        }};
        out.push(RecoveryEntry {
            id: entry.id.to_string(), service: if entry.group == "codex" {Service::Codex} else {Service::Claude},
            created_at: metadata.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|t| t.as_secs() as i64),
            reason: match entry.group.as_str() {"refresh"=>"refresh", "switch"=>"switch", "codex"=>"backup", _=>"unclaimed"},
            readability,
            identity: None,
        });
    }
    out.sort_by(|a,b| a.id.cmp(&b.id));
    Ok(out)
}

pub(crate) async fn verified_list(accounts: &Arc<ClaudeAccounts>) -> Result<Vec<RecoveryEntry>, String> {
    use crate::claude::{credentials::{CredentialDocument, read_object}, refresh::Ownership};
    let mut entries=list(&accounts.store)?;
    let slots=accounts.store.claude_accounts().map_err(|_| ERROR)?;
    let _=tokio::time::timeout(std::time::Duration::from_secs(2),async {
        for entry in &mut entries {
            if entry.reason != "refresh" || entry.readability != "readable" {continue;}
            let Ok((_,dir))=resolve(&accounts.store,&entry.id) else {continue;};
            let Ok(manifest)=read_object(&dir.join("manifest.json")) else {continue;};
            for slot in &slots {
                let Ok(meta)=crate::account_metadata::load(&slot.dir) else {continue;};
                if manifest["account_id"].as_str()!=Some(meta.id.to_string().as_str()) {continue;}
                let (Ok(current),Ok(predecessor),Ok(successor))=(CredentialDocument::read(&slot.dir.join(".credentials.json")),CredentialDocument::read(&dir.join("predecessor")),CredentialDocument::read(&dir.join("successor"))) else {continue;};
                if !current.same_as(&predecessor) && !current.same_as(&successor) {continue;}
                if successor.reflected_secret(&serde_json::to_value(&meta).unwrap_or_default()) {continue;}
                if accounts.adoption_permits(&slot.dir,&current,&successor).await && accounts.successor_matches(&slot.dir,&successor).await {
                    entry.identity=meta.claude_identity.map(|id| format!("{} · {}",id.email.unwrap_or_else(||"Claude".into()),id.organization_uuid));
                }
            }
        }
    }).await;
    Ok(entries)
}

pub(crate) fn resolve(store: &Store, id: &str) -> Result<(String, PathBuf), String> {
    let id = uuid::Uuid::parse_str(id).map_err(|_| "Invalid recovery ID")?;
    let entry = index(store)?.into_iter().find(|e| e.id == id).ok_or("Recovery entry not found")?;
    let path = path(store, &entry)?;
    reject_links(&path).map_err(|_| ERROR)?;
    if !path.try_exists().map_err(|_| ERROR)? {return Err("Recovery entry not found".into());}
    Ok((entry.group, path))
}

fn check_tree(path: &Path) -> Result<(), String> {
    reject_links(path).map_err(|_| ERROR)?;
    if path.is_dir() {
        for child in fs::read_dir(path).map_err(|_| ERROR)? {
            check_tree(&child.map_err(|_| ERROR)?.path())?;
        }
    }
    Ok(())
}

pub(crate) fn discard(store: &Store, id: &str, confirmed: bool) -> Result<(), String> {
    if !confirmed {return Err("Confirm permanent discard of this backup before retrying".into());}
    let (group, path) = resolve(store, id)?;
    if group == "switch" {
        let manifest = crate::claude::credentials::read_object(&path.join("manifest.json")).map_err(|_| ERROR)?;
        if manifest["version"] != 1 || !matches!(manifest["phase"].as_str(),Some("Published"|"RolledBack")) {return Err("Restore the interrupted switch before discarding its rollback backup".into());}
    }
    check_tree(&path)?;
    if path.is_dir() {fs::remove_dir_all(path)} else {fs::remove_file(path)}.map_err(|_| ERROR.into())
}

pub(crate) fn discard_selected(store: &Store, id: &str, confirmed: bool) -> Result<(), String> {
    if !confirmed {return Err("Confirm permanent discard of this backup before retrying".into());}
    let (group, path) = resolve(store,id)?;
    if group == "refresh" {
        let manifest = crate::claude::credentials::read_object(&path.join("manifest.json")).map_err(|_| ERROR)?;
        let account_id = manifest["account_id"].as_str().and_then(|s|uuid::Uuid::parse_str(s).ok()).ok_or(ERROR)?;
        if manifest["version"] != 1 {return Err(ERROR.into());}
        for slot in store.claude_accounts().map_err(|_|ERROR)? {
            if crate::account_metadata::load(&slot.dir).map_err(|_|ERROR)?.id == account_id {
                crate::claude::credentials::CredentialDocument::read(&path.join("predecessor")).map_err(|_|ERROR)?;
                crate::store::copy_atomic(&path.join("predecessor"),&slot.dir.join(".refresh-refused")).map_err(|_|ERROR)?;
            }
        }
    }
    discard(store,id,true)
}

pub(crate) async fn recover(accounts: &Arc<ClaudeAccounts>, id: &str, account_id: &str) -> Result<(), String> {
    accounts.recover_backup(id.to_owned(), account_id.to_owned()).await.map_err(|e| e.to_string())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::claude::{accounts::tests::setup, credentials::CredentialDocument};
    use crate::store::write_atomic;
    use serde_json::json;
    use std::{fs, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    fn entry(store: &Store, group: &str) -> std::path::PathBuf {
        let dir = store.root.join("recovery").join(group).join(uuid::Uuid::new_v4().to_string());
        crate::claude::private_fs::private_dir(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn orphan_and_corrupt_entries_survive_restart_and_never_expose_tags() {
        let t = tempfile::tempdir().unwrap();
        let (a, _) = setup(t.path(), usize::MAX);
        let dir = entry(&a.store, "unclaimed");
        fs::write(dir.join("manifest.json"), b"SYNTHETIC_SECRET_SENTINEL").unwrap();
        fs::write(dir.parent().unwrap().join("SYNTHETIC_SECRET_TAG"), b"{}").unwrap();
        let entries = list(&a.store).unwrap();
        assert_eq!(entries.len(), 2);
        let payload = serde_json::to_string(&entries).unwrap();
        assert!(!payload.contains("SYNTHETIC_SECRET"));
        assert!(entries.iter().all(|e| e.identity.is_none() && uuid::Uuid::parse_str(&e.id).is_ok()));
        assert_eq!(entries, list(&Store::new(a.store.root.clone())).unwrap());
        assert!(discard(&a.store, "../unclaimed", true).is_err());
        assert!(discard(&a.store, &entries[0].id, false).is_err());
        discard(&a.store, &entries[0].id, true).unwrap();
        assert_eq!(self::list(&a.store).unwrap().len(), 1);
        assert!(discard(&a.store, &entries[0].id, true).is_err());
    }

    #[tokio::test]
    async fn recovery_checks_identity_generation_and_durable_adoption_before_retiring() {
        let t = tempfile::tempdir().unwrap();
        let (a, slot) = setup(t.path(), usize::MAX);
        let dir = entry(&a.store, "refresh");
        let original_value = crate::claude::credentials::read_object(&slot.dir.join(".credentials.json")).unwrap();
        let mut successor_value = original_value.clone();
        successor_value["claudeAiOauth"]["accessToken"] = "synthetic-next".into();
        successor_value["claudeAiOauth"]["refreshToken"] = "synthetic-next-grant".into();
        write_atomic(&dir.join("predecessor"), &serde_json::to_vec(&original_value).unwrap()).unwrap();
        write_atomic(&dir.join("successor"), &serde_json::to_vec(&successor_value).unwrap()).unwrap();
        let successor = CredentialDocument::read(&dir.join("successor")).unwrap();
        let id = crate::account_metadata::load(&slot.dir).unwrap().id;
        write_atomic(&dir.join("manifest.json"), &serde_json::to_vec(&json!({"version":1,"account_id":id,"state":"pending"})).unwrap()).unwrap();
        let recovery_id = list(&a.store).unwrap()[0].id.clone();
        assert!(verified_list(&a).await.unwrap()[0].identity.is_some());
        assert!(recover(&a, &recovery_id, "foreign").await.is_err());
        let mut foreign = successor_value.clone();
        foreign["fixtureOrg"] = "foreign-org".into();
        write_atomic(&dir.join("successor"), &serde_json::to_vec(&foreign).unwrap()).unwrap();
        assert!(verified_list(&a).await.unwrap()[0].identity.is_none());
        assert!(recover(&a, &recovery_id, &id.to_string()).await.is_err());
        write_atomic(&dir.join("successor"), &serde_json::to_vec(&successor_value).unwrap()).unwrap();
        let mut changed = original_value.clone();
        changed["claudeAiOauth"]["accessToken"] = "synthetic-newer".into();
        write_atomic(&slot.dir.join(".credentials.json"), &serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(recover(&a, &recovery_id, &id.to_string()).await.is_err());
        assert!(dir.exists());
        write_atomic(&slot.dir.join(".credentials.json"), &serde_json::to_vec(&original_value).unwrap()).unwrap();
        let credential_path = slot.dir.join(".credentials.json");
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&credential_path)
            .unwrap();
        assert!(recover(&a, &recovery_id, &id.to_string()).await.is_err());
        assert!(dir.exists());
        drop(held);
        recover(&a, &recovery_id, &id.to_string()).await.unwrap();
        assert!(!dir.exists());
        assert!(CredentialDocument::read(&slot.dir.join(".credentials.json")).unwrap().same_as(&successor));
    }

    #[test]
    fn unreadable_manifest_and_failed_discard_leave_evidence() {
        let t = tempfile::tempdir().unwrap();
        let store = Store::new(t.path().join("managed"));
        let dir = entry(&store, "codex");
        fs::create_dir(dir.join("manifest.json")).unwrap();
        let file = dir.join("backup");
        fs::write(&file, b"synthetic").unwrap();
        let entries = list(&store).unwrap();
        assert_eq!(entries[0].service, Service::Codex);
        assert_eq!(entries[0].readability, "unreadable");
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&file)
            .unwrap();
        assert_eq!(discard(&store, &entries[0].id, true).unwrap_err(), ERROR);
        assert_eq!(fs::read(&file).unwrap(), b"synthetic");
        drop(held);
        discard(&store, &entries[0].id, true).unwrap();
        assert!(!dir.exists());
    }
}
