use crate::domain::Service;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub struct Store {
    pub root: PathBuf,
}

pub(crate) struct StoreLease { _file: fs::File }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAccount {
    pub key: String,
    pub dir: PathBuf,
    pub disabled: bool,
}

fn cred_file(s: Service) -> &'static str {
    match s {
        Service::Codex => "auth.json",
        Service::Claude => ".credentials.json",
    }
}

fn service_dir(s: Service) -> &'static str {
    match s {
        Service::Codex => "codex",
        Service::Claude => "claude",
    }
}

fn dir_name(key: &str) -> String {
    let clean: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "@._-".contains(c) { c } else { '_' })
        .collect();
    let hash = key
        .bytes()
        .fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3));
    format!("{clean}-{hash:016x}")
}

fn check_key(key: &str) -> io::Result<()> {
    if key.trim().is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty account key"));
    }
    Ok(())
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Store { root }
    }

    pub(crate) fn mutation(&self) -> io::Result<StoreLease> {
        crate::claude::private_fs::private_dir(&self.root)?;
        let path = self.root.join(".mutation.lock");
        crate::claude::paths::reject_links(&path)?;
        let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        let start = std::time::Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(StoreLease { _file: file }),
                Err(fs::TryLockError::WouldBlock) if start.elapsed() < std::time::Duration::from_millis(250) => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(fs::TryLockError::WouldBlock) => return Err(io::Error::new(io::ErrorKind::WouldBlock, "account store busy; retry")),
                Err(fs::TryLockError::Error(_)) => return Err(io::Error::other("account coordination unavailable")),
            }
        }
    }

    fn slot(&self, s: Service, key: &str) -> io::Result<PathBuf> {
        check_key(key)?;
        if let Some(a) = self.accounts_for(s)?.into_iter().find(|a| a.key == key.trim()) {
            return Ok(a.dir);
        }
        Ok(self.root.join(service_dir(s)).join(dir_name(key)))
    }

    pub fn codex_slot_for(&self, key: &str, home: &Path) -> Option<StoredAccount> {
        let accounts = self.list(Service::Codex);
        let id = login_id(home, key);
        if let Some(a) = accounts.iter().find(|a| a.key == key.trim())
            && same_login(key, id.as_ref(), &a.key, login_id(&a.dir, &a.key).as_ref())
        {
            return Some(a.clone());
        }
        let id = id?;
        accounts.into_iter().find(|a| login_id(&a.dir, &a.key).as_ref() == Some(&id))
    }

    #[cfg(test)]
    pub fn save_codex_login(&self, key: &str, home: &Path) -> io::Result<PathBuf> {
        let _lease = self.mutation()?;
        self.save_codex_login_inner(key, home, None)
    }

    pub(crate) fn save_codex_login_checked(&self, key: &str, home: &Path, generation: FileGeneration) -> io::Result<PathBuf> {
        self.save_codex_live_slot(key, home, generation, false)
    }

    pub(crate) fn save_codex_live_slot(&self, key: &str, home: &Path, generation: FileGeneration, new_only: bool) -> io::Result<PathBuf> {
        let _lease = self.mutation()?;
        if new_only && self.codex_slot_for(key, home).is_some() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "account already saved"));
        }
        self.save_codex_login_inner(key, home, Some(generation))
    }

    fn save_codex_login_inner(&self, key: &str, home: &Path, generation: Option<FileGeneration>) -> io::Result<PathBuf> {
        let auth = home.join(cred_file(Service::Codex));
        let keys: Vec<String> = self.list(Service::Codex).into_iter().map(|a| a.key).collect();
        match self.codex_slot_for(key, home) {
            Some(a) if a.key != key.trim() => {
                check_key(key)?;
                copy_atomic_checked(&auth, &a.dir.join(cred_file(Service::Codex)), generation, |_| Ok(()))?;
                if !keys.iter().any(|k| k == key.trim()) {
                    write_atomic(&a.dir.join("key.txt"), key.trim().as_bytes())?;
                }
                Ok(a.dir)
            }
            Some(_) => self.save_codex_inner(key, &auth, generation),
            None => {
                let free = (1..)
                    .map(|n| if n == 1 { key.trim().to_string() } else { format!("{} #{n}", key.trim()) })
                    .find(|k| !keys.contains(k))
                    .unwrap();
                self.save_codex_inner(&free, &auth, generation)
            }
        }
    }

    pub fn list(&self, s: Service) -> Vec<StoredAccount> {
        if s == Service::Claude { return self.claude_accounts().unwrap_or_default(); }
        if crate::claude::paths::reject_links(&self.root.join(service_dir(s))).is_err() { return vec![]; }
        let Ok(rd) = fs::read_dir(self.root.join(service_dir(s))) else {
            return vec![];
        };
        let mut out: Vec<StoredAccount> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|d| crate::claude::paths::reject_links(d).is_ok())
            .filter(|d| d.join(cred_file(s)).is_file())
            .map(|dir| {
                let key = fs::read_to_string(dir.join("key.txt"))
                    .map(|k| k.trim().to_string())
                    .ok()
                    .filter(|k| !k.is_empty())
                    .unwrap_or_else(|| dir.file_name().unwrap().to_string_lossy().into_owned());
                let disabled = dir.join("disabled").exists();
                StoredAccount { key, dir, disabled }
            })
            .collect();
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out
    }

    pub(crate) fn codex_order_inventory(&self) -> io::Result<Vec<StoredAccount>> {
        let root = self.root.join(service_dir(Service::Codex));
        crate::claude::paths::reject_links(&root)?;
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut accounts = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() { continue; }
            let dir = entry.path();
            crate::claude::paths::reject_links(&dir)?;
            let credentials = dir.join(cred_file(Service::Codex));
            crate::claude::paths::reject_links(&credentials)?;
            if !credentials.try_exists()? { continue; }
            let key = match fs::read_to_string(dir.join("key.txt")) {
                Ok(key) if !key.trim().is_empty() => key.trim().to_owned(),
                Ok(_) => entry.file_name().to_string_lossy().into_owned(),
                Err(error) if error.kind() == io::ErrorKind::NotFound => entry.file_name().to_string_lossy().into_owned(),
                Err(error) => return Err(error),
            };
            accounts.push(StoredAccount { key, disabled: dir.join("disabled").try_exists()?, dir });
        }
        Ok(accounts)
    }

    fn accounts_for(&self, s: Service) -> io::Result<Vec<StoredAccount>> {
        if s == Service::Claude { self.claude_accounts() } else { Ok(self.list(s)) }
    }

    pub fn claude_accounts(&self) -> io::Result<Vec<StoredAccount>> {
        use crate::claude::credentials::{CredentialDocument, read_object};
        let root = self.root.join("claude");
        crate::claude::paths::reject_links(&root)?;
        let entries = match fs::read_dir(&root) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(_) => return Err(io::Error::other("Claude account store unreadable")),
        };
        let mut out = Vec::new();
        for entry in entries {
            let dir = entry.map_err(|_| io::Error::other("Claude slot unreadable"))?.path();
            crate::claude::paths::reject_links(&dir)?;
            if !dir.join(".credentials.json").try_exists()? || !dir.join("metadata.json").try_exists()? { continue; }
            let meta = crate::account_metadata::load(&dir)?;
            let Some(ref identity) = meta.claude_identity else { continue };
            let auth = CredentialDocument::read(&dir.join(".credentials.json"))?;
            if auth.reflected_secret(&serde_json::to_value(&meta).map_err(|_| io::Error::other("Claude metadata unavailable"))?) {return Err(io::Error::other("Claude metadata rejected"));}
            let config = read_object(&dir.join("oauth-account.json"))?;
            if config["accountUuid"].as_str() != Some(identity.account_uuid.as_str()) || config["organizationUuid"].as_str() != Some(identity.organization_uuid.as_str()) {
                return Err(io::Error::new(io::ErrorKind::InvalidData,"Claude slot identity mismatch"));
            }
            let key = fs::read_to_string(dir.join("key.txt")).map_err(|_| io::Error::other("Claude slot key unreadable"))?;
            check_key(&key)?;
            out.push(StoredAccount { key:key.trim().to_owned(), disabled:dir.join("disabled").try_exists()?, dir });
        }
        out.sort_by(|a,b| a.key.cmp(&b.key));
        Ok(out)
    }

    pub fn save_codex(&self, key: &str, auth_json: &Path) -> io::Result<PathBuf> {
        let _lease = self.mutation()?;
        self.save_codex_inner(key, auth_json, None)
    }

    fn save_codex_inner(&self, key: &str, auth_json: &Path, generation: Option<FileGeneration>) -> io::Result<PathBuf> {
        let mut dir = self.slot(Service::Codex, key)?;
        let mut n = 2;
        while fs::read_to_string(dir.join("key.txt")).is_ok_and(|k| k.trim() != key.trim()) {
            dir = self.root.join(service_dir(Service::Codex)).join(dir_name(&format!("{} #{n}", key.trim())));
            n += 1;
        }
        crate::claude::private_fs::private_dir(&dir)?;
        write_atomic(&dir.join("key.txt"), key.trim().as_bytes())?;
        copy_atomic_checked(auth_json, &dir.join(cred_file(Service::Codex)), generation, |_| Ok(()))?;
        crate::account_metadata::load(&dir)?;
        Ok(dir)
    }

    pub fn metadata(&self, s: Service, key: &str) -> io::Result<crate::account_metadata::AccountMetadata> {
        let _lease = self.mutation()?;
        let a = self.accounts_for(s)?.into_iter().find(|a| a.key == key).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "account not saved"))?;
        crate::account_metadata::load(&a.dir)
    }

    pub fn aliases(&self, s: Service) -> io::Result<Vec<(uuid::Uuid, Option<String>)>> {
        self.accounts_for(s)?.iter().map(|a| self.metadata(s, &a.key).map(|m| (m.id, m.alias))).collect()
    }

    pub(crate) fn find_saved(&self, service: Service, id: uuid::Uuid) -> io::Result<Option<StoredAccount>> {
        let _lease = self.mutation()?;
        for account in self.accounts_for(service)? {
            if crate::account_metadata::load(&account.dir)?.id == id {
                return Ok(Some(account));
            }
        }
        Ok(None)
    }

    fn validate_alias(&self, s: Service, own: Option<&Path>, alias: Option<&str>) -> io::Result<Option<String>> {
        let Some(alias) = alias else { return Ok(None) };
        let alias = alias.trim();
        if alias.is_empty() || alias.len() > 128 || alias.chars().any(char::is_control) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "alias must contain 1 to 128 bytes of display text"));
        }
        for a in self.accounts_for(s)?.iter().filter(|a| Some(a.dir.as_path()) != own) {
            let meta = crate::account_metadata::load(&a.dir)?;
            let label_email = a.key.split_once(" (").map(|(email,_)| email);
            if a.key.to_lowercase() == alias.to_lowercase() || label_email.is_some_and(|v| v.to_lowercase() == alias.to_lowercase())
                || meta.claude_identity.as_ref().and_then(|i| i.email.as_ref()).is_some_and(|v| v.to_lowercase() == alias.to_lowercase())
                || meta.alias.as_ref().is_some_and(|v| v.to_lowercase() == alias.to_lowercase()) {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "ambiguous account alias"));
            }
        }
        Ok(Some(alias.to_owned()))
    }

    pub fn set_alias(&self, s: Service, key: &str, alias: Option<&str>) -> io::Result<()> {
        let _lease = self.mutation()?;
        let a = self.accounts_for(s)?.into_iter().find(|a| a.key == key).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "account not saved"))?;
        let mut meta = crate::account_metadata::load(&a.dir)?;
        meta.alias = self.validate_alias(s, Some(&a.dir), alias)?;
        crate::account_metadata::save(&a.dir, &meta)
    }

    pub fn save_codex_with_alias(&self, key: &str, home: &Path, alias: Option<&str>) -> io::Result<PathBuf> {
        self.enroll_codex(key, home, alias, false)
    }

    pub(crate) fn enroll_codex(&self, key: &str, home: &Path, alias: Option<&str>, new_only: bool) -> io::Result<PathBuf> {
        let _lease = self.mutation()?;
        let own = self.codex_slot_for(key, home);
        if new_only && own.is_some() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "account already saved"));
        }
        self.validate_alias(Service::Codex, own.as_ref().map(|a| a.dir.as_path()), alias)?;
        let dir = self.save_codex_login_inner(key, home, None)?;
        let mut meta = crate::account_metadata::load(&dir)?;
        if alias.is_some() { meta.alias = alias.map(|a| a.trim().to_owned()); }
        crate::account_metadata::save(&dir, &meta)?;
        Ok(dir)
    }

    pub fn save_claude(&self, paths: &crate::claude::paths::ClaudePaths, alias: Option<&str>) -> io::Result<StoredAccount> {
        self.capture_claude(paths, alias, None)
    }

    pub(crate) fn capture_claude(&self, paths: &crate::claude::paths::ClaudePaths, alias: Option<&str>, expected: Option<(&crate::claude::credentials::CredentialDocument, &crate::claude::credentials::ClaudeIdentity)>) -> io::Result<StoredAccount> {
        self.enroll_claude(paths, alias, expected, false)
    }

    pub(crate) fn enroll_claude(&self, paths: &crate::claude::paths::ClaudePaths, alias: Option<&str>, expected: Option<(&crate::claude::credentials::CredentialDocument, &crate::claude::credentials::ClaudeIdentity)>, new_only: bool) -> io::Result<StoredAccount> {
        crate::claude::credentials::supported_storage()?;
        let _lease = self.mutation()?;
        let file_locks = crate::claude::locks::ClaudeFileLocks::acquire(paths, std::time::Duration::from_millis(250)).map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "Claude profile busy; retry"))?;
        self.capture_claude_locked_mode(paths, alias, expected, &file_locks, new_only)
    }

    pub(crate) fn capture_claude_locked(
        &self,
        paths: &crate::claude::paths::ClaudePaths,
        alias: Option<&str>,
        expected: Option<(&crate::claude::credentials::CredentialDocument, &crate::claude::credentials::ClaudeIdentity)>,
        file_locks: &crate::claude::locks::ClaudeFileLocks,
    ) -> io::Result<StoredAccount> {
        self.capture_claude_locked_mode(paths, alias, expected, file_locks, false)
    }

    fn capture_claude_locked_mode(
        &self,
        paths: &crate::claude::paths::ClaudePaths,
        alias: Option<&str>,
        expected: Option<(&crate::claude::credentials::CredentialDocument, &crate::claude::credentials::ClaudeIdentity)>,
        file_locks: &crate::claude::locks::ClaudeFileLocks,
        new_only: bool,
    ) -> io::Result<StoredAccount> {
        use crate::claude::{credentials::{CredentialDocument, read_object}, private_fs::private_dir};
        let credential = CredentialDocument::read(&paths.credentials)?;
        let identity = credential.identity(&paths.global_config)?;
        let config = read_object(&paths.global_config)?;
        if expected.is_some_and(|(auth, id)| !credential.same_as(auth) || !identity.same_owner(id)) { return Err(io::Error::other("Claude capture changed; retry")); }
        let existing = self.claude_accounts()?.into_iter().find(|a| crate::account_metadata::load(&a.dir).is_ok_and(|m| m.claude_identity.is_some_and(|i| i.same_owner(&identity))));
        if new_only && existing.is_some() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "account already saved"));
        }
        let alias = self.validate_alias(Service::Claude, existing.as_ref().map(|a| a.dir.as_path()), alias)?;
        let id = uuid::Uuid::new_v4();
        let dir = existing.as_ref().map(|a| a.dir.clone()).unwrap_or_else(|| self.root.join("claude").join(id.to_string()));
        let key = existing.as_ref().map(|a| a.key.clone()).unwrap_or_else(|| id.to_string());
        private_dir(&dir)?;
        let staged = dir.join(format!(".{}.capture", uuid::Uuid::new_v4()));
        copy_atomic(&paths.credentials, &staged)?;
        if !file_locks.healthy() || !CredentialDocument::read(&staged)?.same_as(&credential) || read_object(&paths.global_config)? != config {
            let _ = fs::remove_file(staged);
            return Err(io::Error::other("Claude capture changed; retry"));
        }
        let mut meta = crate::account_metadata::load(&dir)?;
        meta.claude_identity = Some(expected.map(|(_,id)| id.clone()).unwrap_or(identity));
        if alias.is_some() { meta.alias = alias; }
        write_atomic(&dir.join("oauth-account.json"), &serde_json::to_vec(&config["oauthAccount"]).map_err(|_| io::Error::other("invalid account config"))?)?;
        crate::account_metadata::save(&dir, &meta)?;
        write_atomic(&dir.join("key.txt"), key.as_bytes())?;
        copy_atomic(&staged, &dir.join(".credentials.json"))?;
        fs::remove_file(staged)?;
        Ok(StoredAccount { key, disabled: dir.join("disabled").exists(), dir })
    }

    pub fn set_disabled(&self, s: Service, key: &str, on: bool) -> io::Result<()> {
        let _lease = self.mutation()?;
        let marker = self.slot(s, key)?.join("disabled");
        if on {
            fs::write(marker, b"")
        } else {
            ignore_missing(fs::remove_file(marker))
        }
    }

    pub fn remove(&self, s: Service, key: &str) -> io::Result<()> {
        let _lease = self.mutation()?;
        let dir = self.slot(s, key)?;
        crate::claude::paths::reject_links(&dir)?;
        ignore_missing(fs::remove_dir_all(dir))
    }

    pub(crate) fn commit_legacy(
        &self, service: Service, staged: &Path, key: &str, alias: Option<&str>, disabled: bool,
    ) -> io::Result<(bool, bool)> {
        let _lease = self.mutation()?;
        let mut metadata = crate::account_metadata::load(staged)?;
        let login = (service == Service::Codex).then(|| login_id(staged, key)).flatten();
        if service == Service::Codex && login.is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "missing staged identity"));
        }
        let accounts = match service {
            Service::Codex => self.codex_order_inventory()?,
            Service::Claude => self.claude_accounts()?,
        };
        for existing in &accounts {
            let old = crate::account_metadata::load(&existing.dir)?;
            let same = match service {
                Service::Codex => {
                    let existing_id = login_id(&existing.dir, &existing.key);
                    if existing_id.is_none() && existing.key.split_once(" (").map(|(email, _)| email)
                        .is_some_and(|email| login.as_ref().is_some_and(|id| email.eq_ignore_ascii_case(&id.email))) {
                        return Err(io::Error::other("existing login identity is unconfirmed"));
                    }
                    existing_id == login
                }
                Service::Claude => old.claude_identity.as_ref().zip(metadata.claude_identity.as_ref())
                    .is_some_and(|(old, new)| old.same_owner(new)),
            };
            if same {
                return Ok((false, alias.is_some_and(|alias| old.alias.as_deref() != Some(alias))
                    || disabled != existing.disabled));
            }
        }
        let (alias, conflict) = match self.validate_alias(service, None, alias) {
            Ok(alias) => (alias, false),
            Err(error) if matches!(error.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::InvalidInput) => (None, true),
            Err(error) => return Err(error),
        };
        metadata.alias = alias;
        let key = (1..).map(|n| if n == 1 { key.to_owned() } else { format!("{key} #{n}") })
            .find(|key| !accounts.iter().any(|account| account.key == *key)).unwrap();
        check_key(&key)?;
        crate::account_metadata::save(staged, &metadata)?;
        write_atomic(&staged.join("key.txt"), key.as_bytes())?;
        if disabled { write_atomic(&staged.join("disabled"), b"")?; }
        let parent = self.root.join(service_dir(service));
        crate::claude::paths::reject_links(&parent)?;
        fs::create_dir_all(&parent)?;
        let destination = parent.join(metadata.id.to_string());
        if destination.try_exists()? { return Err(io::Error::new(io::ErrorKind::AlreadyExists, "slot collision")); }
        fs::rename(staged, destination)?;
        Ok((true, conflict))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginId {
    pub email: String,
    pub account_id: String,
}

pub fn login_id(home: &Path, key: &str) -> Option<LoginId> {
    let auth: serde_json::Value = serde_json::from_slice(&fs::read(home.join(cred_file(Service::Codex))).ok()?).ok()?;
    let account_id = auth["tokens"]["account_id"].as_str().filter(|a| !a.is_empty())?.to_string();
    let email = key.split_once(" (").map_or(key, |(e, _)| e).trim().to_lowercase();
    (!email.is_empty()).then_some(LoginId { email, account_id })
}

pub fn workspace_id(home: &Path) -> Option<String> {
    let auth: serde_json::Value = serde_json::from_slice(&fs::read(home.join(cred_file(Service::Codex))).ok()?).ok()?;
    auth["tokens"]["account_id"].as_str().filter(|a| !a.is_empty()).map(str::to_string)
}

pub fn credential_email(home: &Path) -> Option<String> {
    let auth: serde_json::Value = serde_json::from_slice(&fs::read(home.join(cred_file(Service::Codex))).ok()?).ok()?;
    id_token_email(&auth)
}

pub fn credential_user_id(home: &Path) -> Option<String> {
    let auth: serde_json::Value = serde_json::from_slice(&fs::read(home.join(cred_file(Service::Codex))).ok()?).ok()?;
    let claims = id_token_claims(&auth)?;
    let auth = &claims["https://api.openai.com/auth"];
    auth["chatgpt_user_id"].as_str().or_else(|| auth["user_id"].as_str())
        .filter(|id| !id.is_empty()).map(str::to_string)
}

fn id_token_claims(auth: &serde_json::Value) -> Option<serde_json::Value> {
    token_claims(auth, "id_token")
}

fn token_claims(auth: &serde_json::Value, token: &str) -> Option<serde_json::Value> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let payload = auth["tokens"][token].as_str()?.split('.').nth(1)?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}

pub(crate) fn access_token_expiry(home: &Path) -> Option<i64> {
    let auth: serde_json::Value = serde_json::from_slice(&fs::read(home.join("auth.json")).ok()?).ok()?;
    token_claims(&auth, "access_token")?["exp"].as_i64()
}

fn id_token_email(auth: &serde_json::Value) -> Option<String> {
    let claims = id_token_claims(auth)?;
    claims["email"].as_str().or_else(|| claims["https://api.openai.com/profile"]["email"].as_str())
        .map(|email| email.trim().to_lowercase()).filter(|email| email.contains('@'))
}

pub fn same_login(a_key: &str, a_id: Option<&LoginId>, b_key: &str, b_id: Option<&LoginId>) -> bool {
    match (a_id, b_id) {
        (Some(a), Some(b)) => a == b,
        _ => a_key.trim() == b_key.trim(),
    }
}

fn ignore_missing(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

fn atomic_with<T>(to: &Path, fill: impl FnOnce(&mut fs::File) -> io::Result<()>, inspect: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    crate::claude::paths::reject_links(to)?;
    let tmp = to.with_file_name(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let r = (|| {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut dst = opts.open(&tmp)?;
        fill(&mut dst)?;
        dst.sync_all()?;
        drop(dst);
        let staged = inspect(&tmp)?;
        replace_with_retry(&tmp, to)?;
        Ok(staged)
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

fn replace_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    for attempt in 0..5 {
        match replace_file(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)) && attempt < 4 => {
                std::thread::sleep(std::time::Duration::from_millis(10 << attempt));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
        let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 { return Err(io::Error::last_os_error()); }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to)?;
        if let Some(parent) = to.parent() { fs::File::open(parent)?.sync_all()?; }
        Ok(())
    }
}

pub fn write_atomic(to: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_with(to, |f| f.write_all(bytes), |_| Ok(()))
}

pub fn copy_atomic(from: &Path, to: &Path) -> io::Result<()> {
    copy_atomic_checked(from, to, None, |_| Ok(()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileGeneration {
    identity: (u64, u64),
    modified: std::time::SystemTime,
    len: u64,
}

impl FileGeneration {
    pub(crate) fn len(self) -> u64 { self.len }
}

pub(crate) fn file_generation(path: &Path) -> io::Result<FileGeneration> {
    crate::claude::paths::reject_links(path)?;
    opened_generation(&fs::File::open(path)?)
}

pub(crate) fn opened_generation(file: &fs::File) -> io::Result<FileGeneration> {
    let metadata = file.metadata()?;
    #[cfg(windows)]
    let identity = {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        (u64::from(info.dwVolumeSerialNumber), (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow))
    };
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    };
    Ok(FileGeneration { identity, modified: metadata.modified()?, len: metadata.len() })
}

fn copy_atomic_checked<T>(from: &Path, to: &Path, expected: Option<FileGeneration>, inspect: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    crate::claude::paths::reject_links(from)?;
    let changed = || io::Error::other("Codex login changed during verification");
    atomic_with(to, |dst| {
        let mut source = fs::File::open(from)?;
        if let Some(expected) = expected && opened_generation(&source)? != expected {
            return Err(changed());
        }
        io::copy(&mut source, dst)?;
        Ok(())
    }, |staged| {
        if let Some(expected) = expected && file_generation(from)? != expected {
            return Err(changed());
        }
        inspect(staged)
    })
}

pub(crate) fn copy_atomic_tracked(from: &Path, to: &Path, expected: FileGeneration) -> io::Result<FileGeneration> {
    copy_atomic_checked(from, to, Some(expected), file_generation)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::account_key;

    fn src(dir: &Path, body: &str) -> PathBuf {
        let p = dir.join("live.json");
        fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn save_then_list_returns_key() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("accounts"));
        let live = src(t.path(), "{\"a\":1}");
        let key = account_key("a@b.c", "team");
        let dir = st.save_codex(&key, &live).unwrap();
        assert_eq!(fs::read(dir.join("auth.json")).unwrap(), b"{\"a\":1}");
        let l = st.list(Service::Codex);
        assert_eq!(l, vec![StoredAccount { key, dir, disabled: false }]);
        assert!(st.list(Service::Claude).is_empty());
    }

    #[test]
    fn same_email_two_plans_coexist() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("accounts"));
        let live = src(t.path(), "{}");
        st.save_codex(&account_key("a@b.c", "team"), &live).unwrap();
        st.save_codex(&account_key("a@b.c", "plus"), &live).unwrap();
        let keys: Vec<_> = st.list(Service::Codex).into_iter().map(|a| a.key).collect();
        assert_eq!(keys, vec!["a@b.c (plus)", "a@b.c (team)"]);
    }

    #[test]
    fn save_again_overwrites_auth() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("accounts"));
        let dir = st.save_codex("k", &src(t.path(), "one")).unwrap();
        st.save_codex("k", &src(t.path(), "two")).unwrap();
        assert_eq!(fs::read(dir.join("auth.json")).unwrap(), b"two");
        assert_eq!(st.list(Service::Codex).len(), 1);
    }

    #[test]
    fn disabled_marker_round_trip() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("accounts"));
        st.save_codex("k", &src(t.path(), "{}")).unwrap();
        st.set_disabled(Service::Codex, "k", true).unwrap();
        assert!(st.list(Service::Codex)[0].disabled);
        st.set_disabled(Service::Codex, "k", false).unwrap();
        st.set_disabled(Service::Codex, "k", false).unwrap();
        assert!(!st.list(Service::Codex)[0].disabled);
        st.remove(Service::Codex, "k").unwrap();
        st.remove(Service::Codex, "k").unwrap();
        assert!(st.list(Service::Codex).is_empty());
    }

    #[test]
    fn copy_atomic_leaves_no_tmp() {
        let t = tempfile::tempdir().unwrap();
        let from = src(t.path(), "x");
        let to = t.path().join("out.json");
        copy_atomic(&from, &to).unwrap();
        copy_atomic(&from, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"x");
        assert!(!t.path().join("out.json.tmp").exists());
        assert!(copy_atomic(&t.path().join("missing"), &to).is_err());
        assert!(!t.path().join("out.json.tmp").exists());
    }

    #[test]
    fn concurrent_atomic_writers_publish_complete_files_and_clean_unique_temps() {
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().join("published");
        std::thread::scope(|scope| {
            for n in 1..=8u8 {
                let dest = &dest;
                scope.spawn(move || write_atomic(dest, &vec![n; 8192]).unwrap());
            }
        });
        let bytes = fs::read(&dest).unwrap();
        assert_eq!(bytes.len(), 8192);
        assert!(bytes.iter().all(|b| *b == bytes[0]));
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1);
    }

    #[test]
    fn mutation_lease_is_bounded_and_released_on_drop() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("managed"));
        let lease = st.mutation().unwrap();
        let other = Store::new(st.root.clone());
        let start=std::time::Instant::now();
        assert!(matches!(other.mutation(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
        assert!(start.elapsed()<std::time::Duration::from_secs(1));
        drop(lease);
        assert!(other.mutation().is_ok());
    }

    #[test]
    fn parent_traversal_cannot_redirect_store_mutations() {
        let t = tempfile::tempdir().unwrap();
        let outside = t.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let st=Store::new(t.path().join("managed/../outside"));
        assert!(st.save_codex("fixture",&src(t.path(),"{}")).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(),0);
        let path=t.path().join("managed/../outside/file");
        assert!(write_atomic(&path,b"fixture").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn sharing_violation_retries_are_bounded_and_preserve_old_file_on_denial() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().join("published");
        fs::write(&dest, b"old").unwrap();
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(&dest).unwrap();
        let start = std::time::Instant::now();
        assert!(write_atomic(&dest, b"new").is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        drop(held);
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1);
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(&dest).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || { std::thread::sleep(std::time::Duration::from_millis(25)); drop(held); });
            write_atomic(&dest, b"new").unwrap();
        });
        assert_eq!(fs::read(&dest).unwrap(), b"new");
    }

    #[test]
    fn sanitise_collisions_coexist() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("accounts"));
        let live = src(t.path(), "{}");
        for k in ["a+1@x.com (plus)", "a_1@x.com (plus)", "A@x.com (Plus)", "a@x.com (plus)"] {
            st.save_codex(k, &live).unwrap();
        }
        assert_eq!(st.list(Service::Codex).len(), 4);
    }

    #[test]
    fn save_into_dir_of_another_key_takes_the_next_free_dir() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("accounts"));
        let dir = st.save_codex("k", &src(t.path(), "other")).unwrap();
        fs::write(dir.join("key.txt"), "other").unwrap();
        let k2 = st.save_codex("k", &src(t.path(), "mine")).unwrap();
        assert_ne!(k2, dir);
        assert_eq!(fs::read(dir.join("auth.json")).unwrap(), b"other");
        assert_eq!(fs::read(k2.join("auth.json")).unwrap(), b"mine");
        let keys: Vec<_> = st.list(Service::Codex).into_iter().map(|a| a.key).collect();
        assert_eq!(keys, ["k", "other"]);
    }

    #[test]
    fn save_login_never_overwrites_same_key_of_another_login() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("accounts"));
        let team = "a@x.com (team)";
        let ws1 = home(t.path(), "ws1", "ws-1", "one");
        let dir = st.save_codex(team, &ws1.join("auth.json")).unwrap();
        let ws2 = home(t.path(), "ws2", "ws-2", "two");
        assert!(st.codex_slot_for(team, &ws2).is_none());
        let d2 = st.save_codex_login(team, &ws2).unwrap();
        let ws3 = home(t.path(), "ws3", "ws-3", "three");
        let d3 = st.save_codex_login(team, &ws3).unwrap();
        let ws2b = home(t.path(), "ws2b", "ws-2", "two-newer");
        assert_eq!(st.save_codex_login(team, &ws2b).unwrap(), d2);
        let l = st.list(Service::Codex);
        assert_eq!(l.iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), [team, "a@x.com (team) #2", "a@x.com (team) #3"]);
        assert_eq!(fs::read(dir.join("auth.json")).unwrap(), fs::read(ws1.join("auth.json")).unwrap());
        assert_eq!(fs::read(d2.join("auth.json")).unwrap(), fs::read(ws2b.join("auth.json")).unwrap());
        assert_eq!(fs::read(d3.join("auth.json")).unwrap(), fs::read(ws3.join("auth.json")).unwrap());
        assert_eq!(st.codex_slot_for(team, &ws1).unwrap().dir, dir);
    }

    #[test]
    fn degenerate_keys_are_contained() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("accounts"));
        let live = src(t.path(), "{}");
        st.save_codex("k", &live).unwrap();
        for k in ["", " ", "..", "."] {
            let _ = st.remove(Service::Codex, k);
            assert!(st.root.join("codex").is_dir());
            assert_eq!(st.list(Service::Codex).len(), 1);
        }
        assert_eq!(st.remove(Service::Codex, "").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(st.save_codex(" ", &live).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(st.set_disabled(Service::Codex, "", true).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    fn home(dir: &Path, name: &str, account_id: &str, tag: &str) -> PathBuf {
        let h = dir.join(name);
        fs::create_dir_all(&h).unwrap();
        let body = serde_json::json!({ "auth_mode": "chatgpt", "tokens": { "account_id": account_id, "access_token": tag } });
        fs::write(h.join("auth.json"), body.to_string()).unwrap();
        h
    }

    #[test]
    fn login_id_reads_account_id_and_lowercase_email() {
        let t = tempfile::tempdir().unwrap();
        let h = home(t.path(), "h", "ws-1", "x");
        assert_eq!(login_id(&h, "A@X.com (pro)"), Some(LoginId { email: "a@x.com".into(), account_id: "ws-1".into() }));
        assert_eq!(login_id(&t.path().join("missing"), "a@x.com (pro)"), None);
        fs::write(h.join("auth.json"), r#"{"tokens":{}}"#).unwrap();
        assert_eq!(login_id(&h, "a@x.com (pro)"), None);
        fs::write(h.join("auth.json"), "not json").unwrap();
        assert_eq!(login_id(&h, "a@x.com (pro)"), None);
    }

    #[test]
    fn save_login_reuses_same_login_slot_under_new_key() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("accounts"));
        let old = home(t.path(), "old", "ws-1", "old");
        let dir = st.save_codex("a@x.com (?)", &old.join("auth.json")).unwrap();
        st.set_disabled(Service::Codex, "a@x.com (?)", true).unwrap();
        let other = home(t.path(), "other", "ws-2", "other");
        st.save_codex("a@x.com (team)", &other.join("auth.json")).unwrap();
        let live = home(t.path(), "live", "ws-1", "new");
        assert_eq!(st.save_codex_login("a@x.com (pro)", &live).unwrap(), dir);
        let l = st.list(Service::Codex);
        assert_eq!(l.iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), ["a@x.com (pro)", "a@x.com (team)"]);
        assert_eq!(fs::read(dir.join("auth.json")).unwrap(), fs::read(live.join("auth.json")).unwrap());
        assert!(l[0].disabled);
        st.set_disabled(Service::Codex, "a@x.com (pro)", false).unwrap();
        assert!(!st.list(Service::Codex)[0].disabled);
        st.remove(Service::Codex, "a@x.com (pro)").unwrap();
        assert!(!dir.exists());
        assert_eq!(st.list(Service::Codex).len(), 1);
    }

    #[test]
    fn list_skips_dir_without_auth() {
        let t = tempfile::tempdir().unwrap();
        let st = Store::new(t.path().join("accounts"));
        fs::create_dir_all(st.root.join("codex").join("empty")).unwrap();
        st.save_codex("k", &src(t.path(), "{}")).unwrap();
        assert_eq!(st.list(Service::Codex).len(), 1);
    }
}
