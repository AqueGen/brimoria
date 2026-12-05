use crate::{domain::{ResetCredit, CreditSource}, store::{Store, write_atomic}};
use serde::{Deserialize, Serialize};
use std::{fs, path::{Path, PathBuf}, io::Read};
use uuid::Uuid;

const ERROR: &str = "Manual credit records unavailable; retry without changing the account";

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreditInput {
    pub id: Option<Uuid>,
    pub kind: String,
    pub granted_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub status: String,
}

fn validate(input: &CreditInput) -> Result<(), String> {
    if input.kind.trim().is_empty() || input.kind.trim() != input.kind || input.kind.len() > 128 || input.kind.chars().any(char::is_control)
        || !matches!(input.status.as_str(), "available" | "redeemed" | "expired")
        || [input.granted_at, input.expires_at].into_iter().flatten().any(|t| !(0..=253_402_300_799).contains(&t))
        || input.granted_at.zip(input.expires_at).is_some_and(|(g,e)|g > e) {
        return Err("Invalid manual credit kind, status or dates".into());
    }
    Ok(())
}

fn path(store: &Store, account_id: Uuid) -> Result<PathBuf, String> {
    for account in store.claude_accounts().map_err(|_| ERROR)? {
        if crate::account_metadata::load(&account.dir).map_err(|_| ERROR)?.id == account_id {
            return Ok(account.dir.join("manual-credits.json"));
        }
    }
    Err("Claude account not saved".into())
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Confirmation {
    pub id: Uuid,
    pub at: i64,
}

#[derive(Serialize, Deserialize)]
struct SavedCredit {
    #[serde(flatten)]
    credit: ResetCredit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirmation: Option<Confirmation>,
}

fn read(path: &Path) -> Result<Vec<SavedCredit>, String> {
    super::paths::reject_links(path).map_err(|_| ERROR)?;
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(_) => return Err(ERROR.into()),
    };
    let mut bytes = vec![];
    file.take(1_048_577).read_to_end(&mut bytes).map_err(|_| ERROR)?;
    if bytes.len() > 1_048_576 {return Err(ERROR.into());}
    let records: Vec<SavedCredit> = serde_json::from_slice(&bytes).map_err(|_| ERROR)?;
    let mut ids = std::collections::HashSet::new();
    for record in &records {
        let c = &record.credit;
        let id = Uuid::parse_str(&c.id).map_err(|_| ERROR)?;
        if id.is_nil() || !ids.insert(id) || c.source != CreditSource::Manual {return Err(ERROR.into());}
        validate(&CreditInput{id:Some(id),kind:c.kind.clone(),granted_at:c.granted_at,expires_at:c.expires_at,status:c.status.clone()}).map_err(|_| ERROR)?;
    }
    Ok(records)
}

pub(crate) fn list(store: &Store, account_id: Uuid, now: i64) -> Result<Vec<ResetCredit>, String> {
    let mut records: Vec<_> = read(&path(store, account_id)?)?.into_iter().map(|record| record.credit).collect();
    for c in &mut records {
        if c.status == "available" && c.expires_at.is_some_and(|e|e <= now) {c.status = "expired".into();}
    }
    Ok(records)
}

#[cfg(all(test, windows))]
pub(crate) fn put(store: &Store, account_id: Uuid, input: CreditInput) -> Result<ResetCredit, String> {
    put_with_confirmation(store, account_id, input, crate::claude::now()).map(|(record, _)| record)
}

pub(crate) fn put_with_confirmation(store: &Store, account_id: Uuid, input: CreditInput, now: i64) -> Result<(ResetCredit, Option<Confirmation>), String> {
    validate(&input)?;
    let _lease = store.mutation().map_err(|_| ERROR)?;
    let path = path(store, account_id)?;
    let mut records = read(&path)?;
    let id = input.id.unwrap_or_else(Uuid::new_v4).to_string();
    let record = ResetCredit{id:id.clone(),kind:input.kind,granted_at:input.granted_at,expires_at:input.expires_at,status:input.status,source:CreditSource::Manual};
    let existing = if input.id.is_some() {
        Some(records.iter().position(|c| c.credit.id == id).ok_or("Manual credit not found")?)
    } else { None };
    let old = existing.map(|index| &records[index]);
    let confirmation = if record.status == "redeemed" && old.is_none_or(|entry| entry.credit.status != "redeemed" && entry.confirmation.is_none()) {
        Some(Confirmation { id: Uuid::new_v4(), at: now })
    } else { None };
    let stored = SavedCredit { credit: record.clone(), confirmation: confirmation.or_else(|| old.and_then(|entry| entry.confirmation)) };
    if let Some(index) = existing {
        records[index] = stored;
    } else {
        if records.len() >= 1000 {return Err("Too many manual credit records".into());}
        records.push(stored);
    }
    write_atomic(&path, &serde_json::to_vec(&records).map_err(|_| ERROR)?).map_err(|_| ERROR)?;
    Ok((record, confirmation))
}

#[cfg(windows)]
pub(crate) fn confirmations(slot: &Path) -> impl Iterator<Item = Confirmation> {
    read(&slot.join("manual-credits.json")).unwrap_or_default().into_iter().filter_map(|record| record.confirmation)
}

pub(crate) fn delete(store: &Store, account_id: Uuid, id: Uuid) -> Result<(), String> {
    let _lease = store.mutation().map_err(|_| ERROR)?;
    let path = path(store, account_id)?;
    let mut records = read(&path)?;
    let before = records.len(); records.retain(|c| c.credit.id != id.to_string());
    if records.len() == before {return Err("Manual credit not found".into());}
    write_atomic(&path, &serde_json::to_vec(&records).map_err(|_| ERROR)?).map_err(|_| ERROR.into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::domain::Service;
    use crate::claude::accounts::tests::setup;

    fn input() -> CreditInput {
        CreditInput {id:None,kind:"future-kind".into(),granted_at:Some(100),expires_at:None,status:"available".into()}
    }
    #[test]
    fn manual_lifecycle_persists_and_aliases_do_not_change_ownership() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, slot) = setup(t.path(), usize::MAX);
        let id = accounts.store.metadata(Service::Claude,&slot.key).unwrap().id;
        let first = put(&accounts.store,id,input()).unwrap();
        assert_eq!(first.source, crate::domain::CreditSource::Manual);
        assert!(first.expires_at.is_none());
        accounts.store.set_alias(Service::Claude,&slot.key,Some("Research")).unwrap();
        let store = Store::new(accounts.store.root.clone());
        assert_eq!(list(&store,id,150).unwrap(),vec![first.clone()]);
        let updated = put(&store,id,CreditInput{id:Some(uuid::Uuid::parse_str(&first.id).unwrap()),expires_at:Some(200),..input()}).unwrap();
        assert_eq!(updated.id,first.id);
        assert_eq!(list(&store,id,201).unwrap()[0].status,"expired");
        delete(&store,id,uuid::Uuid::parse_str(&first.id).unwrap()).unwrap();
        assert!(list(&store,id,201).unwrap().is_empty());
        put(&store,id,input()).unwrap();
        store.remove(Service::Claude,&slot.key).unwrap();
        assert!(list(&store,id,201).is_err());
        assert!(!slot.dir.exists());
    }
    #[test]
    fn marking_manual_credit_redeemed_keeps_a_distinct_replayable_confirmation() {
        let temp = tempfile::tempdir().unwrap();
        let (accounts, slot) = setup(temp.path(), usize::MAX);
        let id = accounts.store.metadata(Service::Claude, &slot.key).unwrap().id;
        let (credit, first) = put_with_confirmation(&accounts.store, id, CreditInput { status: "redeemed".into(), ..input() }, 300).unwrap();
        let first = first.unwrap();
        let credit_id = Uuid::parse_str(&credit.id).unwrap();
        assert_ne!(first.id, credit_id);
        let (_, duplicate) = put_with_confirmation(&accounts.store, id, CreditInput { id: Some(credit_id), status: "redeemed".into(), ..input() }, 305).unwrap();
        assert!(duplicate.is_none());
        let reopened: Vec<_> = confirmations(&slot.dir).collect();
        assert_eq!(reopened.len(), 1);
        assert_eq!((reopened[0].id, reopened[0].at), (first.id, 300));
    }

    #[test]
    fn rejects_invalid_dates_kinds_status_and_foreign_ids_without_writing() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, slot) = setup(t.path(),usize::MAX);
        let id = accounts.store.metadata(Service::Claude,&slot.key).unwrap().id;
        for bad in [CreditInput{kind:" ".into(),..input()},CreditInput{status:"invented".into(),..input()},CreditInput{granted_at:Some(-1),..input()},CreditInput{expires_at:Some(50),..input()},CreditInput{expires_at:Some(i64::MAX),..input()},CreditInput{id:Some(uuid::Uuid::new_v4()),..input()}] {
            assert!(put(&accounts.store,id,bad).is_err());
        }
        assert!(list(&accounts.store,id,100).unwrap().is_empty());
        assert!(put(&accounts.store,uuid::Uuid::new_v4(),input()).is_err());
        assert!(!slot.dir.join("manual-credits.json").exists());
    }
}
