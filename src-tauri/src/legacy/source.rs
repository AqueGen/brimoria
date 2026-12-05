use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    read::DecoderReader,
};
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json};
#[cfg(windows)]
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use uuid::Uuid;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, GetFileInformationByHandle, GetFinalPathNameByHandleW,
};

use super::{Counts, Rejected, Source};
use crate::{
    account_metadata::{self, AccountMetadata},
    claude::{
        accounts::ClaudeAccounts,
        credentials::{CredentialDocument, text},
        paths::{ClaudePaths, reject_links},
        private_fs::private_dir,
    },
    domain::{Service, account_key},
    store::{FileGeneration, LoginId, Store, copy_atomic_tracked, opened_generation, write_atomic},
};

const MAX_DOCUMENT: u64 = 1_048_576;
const MAX_ENCODED: u64 = MAX_DOCUMENT.div_ceil(3) * 4;
const MAX_ENTRIES: usize = 256;

struct Checked {
    path: PathBuf,
    stamp: FileGeneration,
    limit: u64,
}

#[cfg(windows)]
fn open_path(path: &Path) -> Result<File, Rejected> {
    reject_links(path).map_err(|_| Rejected::Unsafe)?;
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                Rejected::Unsupported
            } else {
                Rejected::Unsafe
            }
        })?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
        || info.nNumberOfLinks != 1
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !file.metadata().is_ok_and(|meta| meta.is_file())
    {
        return Err(Rejected::Unsafe);
    }
    reject_links(path).map_err(|_| Rejected::Unsafe)?;
    let expected = fs::canonicalize(path).map_err(|_| Rejected::Unsafe)?;
    let size =
        unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), std::ptr::null_mut(), 0, 0) };
    if size == 0 || size > 32_768 {
        return Err(Rejected::Unsafe);
    }
    let mut buffer = vec![0u16; size as usize];
    let used =
        unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), buffer.as_mut_ptr(), size, 0) };
    if used == 0
        || used >= size
        || !String::from_utf16_lossy(&buffer[..used as usize])
            .eq_ignore_ascii_case(&expected.to_string_lossy())
    {
        return Err(Rejected::Unsafe);
    }
    Ok(file)
}

#[cfg(not(windows))]
fn open_path(path: &Path) -> Result<File, Rejected> {
    reject_links(path).map_err(|_| Rejected::Unsafe)?;
    let metadata = fs::symlink_metadata(path).map_err(|_| Rejected::Unsupported)?;
    if !metadata.is_file() {
        return Err(Rejected::Unsafe);
    }
    File::open(path).map_err(|_| Rejected::Unsafe)
}

impl Checked {
    fn new(path: PathBuf, limit: u64) -> Result<Self, Rejected> {
        let file = open_path(&path)?;
        let stamp = opened_generation(&file).map_err(|_| Rejected::Unsafe)?;
        if stamp.len() == 0 || stamp.len() > limit {
            return Err(Rejected::Unsupported);
        }
        Ok(Self { path, stamp, limit })
    }

    fn open(&self) -> Result<File, Rejected> {
        let file = open_path(&self.path).map_err(|_| Rejected::Changed)?;
        if opened_generation(&file).ok() != Some(self.stamp) {
            return Err(Rejected::Changed);
        }
        Ok(file)
    }

    fn bytes(&self) -> Result<Vec<u8>, Rejected> {
        let mut data = Vec::new();
        self.open()?
            .take(self.limit + 1)
            .read_to_end(&mut data)
            .map_err(|_| Rejected::Changed)?;
        if data.len() as u64 > self.limit {
            return Err(Rejected::Changed);
        }
        Ok(data)
    }

    fn json(&self) -> Result<Value, Rejected> {
        parse(&self.bytes()?)
    }
}

fn parse(bytes: &[u8]) -> Result<Value, Rejected> {
    serde_json::from_slice::<Unique>(bytes)
        .ok()
        .map(|value| value.0)
        .filter(Value::is_object)
        .ok_or(Rejected::Unsupported)
}

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Json;
        impl<'de> Visitor<'de> for Json {
            type Value = Unique;

            fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                out.write_str("JSON with unique keys")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Unique, A::Error> {
                let mut out = Vec::new();
                while let Some(Unique(value)) = items.next_element()? {
                    out.push(value);
                }
                Ok(Unique(Value::Array(out)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Unique, A::Error> {
                let mut out = serde_json::Map::new();
                while let Some((key, Unique(value))) = entries.next_entry::<String, Unique>()? {
                    if out.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate JSON field"));
                    }
                }
                Ok(Unique(Value::Object(out)))
            }
        }
        deserializer.deserialize_any(Json)
    }
}

fn directory(path: &Path) -> Result<bool, Rejected> {
    reject_links(path).map_err(|_| Rejected::Unsafe)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(Rejected::Unsafe),
    }
}

fn names(path: &Path) -> Result<Vec<PathBuf>, Rejected> {
    if !directory(path)? {
        return Ok(Vec::new());
    }
    fs::read_dir(path)
        .map_err(|_| Rejected::Unsafe)?
        .take(MAX_ENTRIES + 1)
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|_| Rejected::Unsafe)
        })
        .collect::<Result<Vec<_>, _>>()
        .and_then(|paths| {
            if paths.len() > MAX_ENTRIES {
                Err(Rejected::Unsafe)
            } else {
                Ok(paths)
            }
        })
}

fn leaf(path: &Path) -> &str {
    path.file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
}

fn valid_email(value: &str) -> bool {
    value.len() <= 254
        && value.split_once('@').is_some_and(|(left, right)| {
            !left.is_empty() && !right.is_empty() && !right.contains('@')
        })
        && !value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "/\\:*?\"<>|".contains(c))
}

fn plan(value: &str) -> bool {
    matches!(
        value,
        "go" | "plus"
            | "pro"
            | "prolite"
            | "promax"
            | "team"
            | "business"
            | "enterprise"
            | "edu"
            | "self_serve_business_prolite"
            | "self_serve_business_usage_based"
    )
}

fn number(value: &str) -> Option<u32> {
    value
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == value)
}

fn declared(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
}

fn custody(root: &Path, number: u32, source: Source) -> Result<(), Rejected> {
    let prefix = format!("{number}-");
    for path in names(&root.join("sessions"))? {
        let name = leaf(&path);
        if name.is_empty() || name.trim_start_matches('.').starts_with(&prefix) {
            return Err(Rejected::Custody);
        }
    }
    if source == Source::ClaudeBackup {
        for path in names(&root.join("credentials"))? {
            let name = leaf(&path);
            if name.starts_with(".unclaimed-") && name.ends_with(".enc") {
                return Err(Rejected::Custody);
            }
            if name == ".unclaimed-manifest.json" {
                let manifest = Checked::new(path, MAX_DOCUMENT)?.json()?;
                if manifest["entries"]
                    .as_object()
                    .is_none_or(|rows| !rows.is_empty())
                {
                    return Err(Rejected::Custody);
                }
            }
        }
    }
    Ok(())
}

enum Layout {
    Claude {
        config: Checked,
        account: Uuid,
        organization: Uuid,
        email: String,
    },
    Codex {
        email: String,
        workspace: Option<String>,
        key_file: Option<Checked>,
    },
}

pub(super) struct Candidate {
    source: Source,
    root: PathBuf,
    roster: Option<(PathBuf, FileGeneration)>,
    number: Option<u32>,
    active: bool,
    credential: Checked,
    alias: Option<String>,
    alias_conflict: bool,
    disabled: bool,
    layout: Layout,
}

fn uuid(value: &Value) -> Option<Uuid> {
    Uuid::parse_str(value.as_str()?)
        .ok()
        .filter(|id| !id.is_nil())
}

fn parse_row(
    root: &Path,
    source: Source,
    roster: &Checked,
    n: u32,
    active: bool,
    row: &Value,
) -> Result<Candidate, Rejected> {
    if !row.is_object() {
        return Err(Rejected::Unsupported);
    }
    let email = row["email"]
        .as_str()
        .filter(|value| valid_email(value))
        .ok_or(Rejected::Unsupported)?
        .to_owned();
    let (credential, layout) = match source {
        Source::ClaudeBackup => {
            if !row["kind"].is_null() && row["kind"] != "oauth" {
                return Err(Rejected::Unsupported);
            }
            let account = uuid(&row["uuid"]).ok_or(Rejected::Unsupported)?;
            let organization = uuid(&row["organizationUuid"]).ok_or(Rejected::Unsupported)?;
            custody(root, n, source)?;
            let config = Checked::new(
                root.join("configs")
                    .join(format!(".claude-config-{n}-{email}.json")),
                MAX_DOCUMENT,
            )?;
            let raw = config.json()?;
            if !config_matches(&raw, account, organization, &email) {
                return Err(Rejected::Verification);
            }
            let credential = Checked::new(
                root.join("credentials")
                    .join(format!(".creds-{n}-{email}.enc")),
                MAX_ENCODED,
            )?;
            (
                credential,
                Layout::Claude {
                    config,
                    account,
                    organization,
                    email,
                },
            )
        }
        Source::CodexBackup => {
            if !row["authMode"].is_null()
                && !matches!(row["authMode"].as_str(), Some("chatgpt" | "unknown"))
            {
                return Err(Rejected::Unsupported);
            }
            custody(root, n, source)?;
            let workspace = text(&row["accountId"]).ok_or(Rejected::Unsupported)?;
            let credential = Checked::new(
                root.join("credentials").join(format!("account-{n}.json")),
                MAX_DOCUMENT,
            )?;
            (
                credential,
                Layout::Codex {
                    email,
                    workspace: Some(workspace),
                    key_file: None,
                },
            )
        }
        Source::Cxswap => unreachable!(),
    };
    let alias = text(&row["alias"]);
    let alias_conflict = !row["alias"].is_null() && alias.is_none();
    let disabled = match row["disabled"] {
        Value::Null => false,
        Value::Bool(disabled) => disabled,
        _ => return Err(Rejected::Unsupported),
    };
    Ok(Candidate {
        source,
        root: root.to_owned(),
        roster: Some((roster.path.clone(), roster.stamp)),
        number: Some(n),
        active,
        credential,
        alias,
        alias_conflict,
        disabled,
        layout,
    })
}

fn config_matches(config: &Value, account: Uuid, organization: Uuid, email: &str) -> bool {
    let oauth = &config["oauthAccount"];
    uuid(&oauth["accountUuid"]) == Some(account)
        && uuid(&oauth["organizationUuid"]) == Some(organization)
        && oauth["emailAddress"]
            .as_str()
            .is_some_and(|value| value.eq_ignore_ascii_case(email))
}

fn roster(
    root: &Path,
    source: Source,
) -> Result<Option<Vec<Result<Candidate, Rejected>>>, Rejected> {
    if !directory(root)? {
        return Ok(None);
    }
    let path = root.join("sequence.json");
    reject_links(&path).map_err(|_| Rejected::Unsafe)?;
    if !path.try_exists().map_err(|_| Rejected::Unsafe)? {
        return Ok(None);
    }
    let roster = Checked::new(path, MAX_DOCUMENT)?;
    let raw = roster.json()?;
    let rows = raw["accounts"]
        .as_object()
        .filter(|rows| rows.len() <= MAX_ENTRIES)
        .ok_or(Rejected::Unsupported)?;
    let numbers = rows
        .keys()
        .map(|key| number(key).ok_or(Rejected::Unsupported))
        .collect::<Result<BTreeSet<_>, _>>()?;
    let active = raw
        .get("activeAccountNumber")
        .filter(|value| !value.is_null())
        .map(|value| {
            declared(value)
                .filter(|active| numbers.contains(active))
                .ok_or(Rejected::Custody)
        })
        .transpose()?;
    let sequence = match raw.get("sequence") {
        None if source == Source::CodexBackup => numbers.iter().copied().collect(),
        Some(values) => values
            .as_array()
            .filter(|values| values.len() <= MAX_ENTRIES)
            .ok_or(Rejected::Unsupported)?
            .iter()
            .map(|value| declared(value).ok_or(Rejected::Unsupported))
            .collect::<Result<Vec<_>, _>>()?,
        None => return Err(Rejected::Unsupported),
    };
    if sequence.len() != numbers.len()
        || sequence.iter().copied().collect::<BTreeSet<_>>() != numbers
    {
        return Err(Rejected::Custody);
    }
    Ok(Some(
        sequence
            .into_iter()
            .map(|n| {
                parse_row(
                    root,
                    source,
                    &roster,
                    n,
                    active == Some(n),
                    &rows[&n.to_string()],
                )
            })
            .collect(),
    ))
}

fn cxswap(root: &Path) -> Result<Option<Vec<Result<Candidate, Rejected>>>, Rejected> {
    let accounts = root.join("accounts");
    if !directory(&accounts)? {
        return Ok(None);
    }
    let mut paths = names(&accounts)?;
    paths.sort();
    Ok(Some(
        paths
            .into_iter()
            .map(|path| {
                if !directory(&path)? {
                    return Err(Rejected::Unsupported);
                }
                let key_file = Checked::new(path.join("key.txt"), 512)?;
                let raw =
                    String::from_utf8(key_file.bytes()?).map_err(|_| Rejected::Unsupported)?;
                let key = raw.trim();
                let email = key.split_once(" (").map_or(key, |(email, _)| email);
                if !valid_email(email) {
                    return Err(Rejected::Unsupported);
                }
                Ok(Candidate {
                    source: Source::Cxswap,
                    root: root.to_owned(),
                    roster: None,
                    number: None,
                    active: false,
                    credential: Checked::new(path.join("auth.json"), MAX_DOCUMENT)?,
                    alias: None,
                    alias_conflict: false,
                    disabled: false,
                    layout: Layout::Codex {
                        email: email.to_owned(),
                        workspace: None,
                        key_file: Some(key_file),
                    },
                })
            })
            .collect(),
    ))
}

pub(super) fn discover(home: &Path, source: Source) -> (Vec<Candidate>, Counts, bool) {
    let backup = home.join(".claude-swap-backup");
    let entries = match source {
        Source::ClaudeBackup => roster(&backup, source),
        Source::CodexBackup => roster(&backup.join("codex"), source),
        Source::Cxswap => cxswap(&home.join(".codex-swap")),
    };
    let mut counts = Counts::default();
    let mut candidates = Vec::new();
    let present = match entries {
        Ok(None) => false,
        Err(reason) => {
            counts.reject(reason);
            true
        }
        Ok(Some(entries)) => {
            for entry in entries {
                match entry {
                    Ok(candidate) => {
                        let eligible = match &candidate.layout {
                            Layout::Codex {
                                email, workspace, ..
                            } => candidate
                                .verified_codex(email, workspace.as_deref())
                                .map(|_| ()),
                            Layout::Claude { .. } => Ok(()),
                        };
                        match eligible {
                            Ok(()) => candidates.push(candidate),
                            Err(reason) => counts.reject(reason),
                        }
                    }
                    Err(reason) => counts.reject(reason),
                }
            }
            true
        }
    };
    counts.eligible = candidates.len();
    (candidates, counts, present)
}

fn bounded_secret(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| {
        !text.is_empty() && text.len() <= 65_536 && !text.chars().any(char::is_control)
    })
}

fn codex_identity(raw: &Value) -> Result<(LoginId, String), Rejected> {
    if !raw["auth_mode"].is_null() && raw["auth_mode"] != "chatgpt"
        || [
            "OPENAI_API_KEY",
            "personal_access_token",
            "agent_identity",
            "bedrock_api_key",
            "bedrock_access_keys",
        ]
        .iter()
        .any(|field| !raw[*field].is_null())
    {
        return Err(Rejected::Unsupported);
    }
    let credentials = &raw["tokens"];
    let secrets = ["id_token", "access_token", "refresh_token"]
        .map(|name| bounded_secret(&credentials[name]));
    let [Some(id), Some(_), Some(_)] = secrets else {
        return Err(Rejected::Unsupported);
    };
    let pieces: Vec<_> = id.split('.').collect();
    if pieces.len() != 3
        || pieces.iter().any(|piece| {
            piece.is_empty()
                || !piece
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
    {
        return Err(Rejected::Verification);
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(pieces[1])
        .map_err(|_| Rejected::Verification)?;
    let claims = parse(&decoded).map_err(|_| Rejected::Verification)?;
    let auth = &claims["https://api.openai.com/auth"];
    let workspace = text(&auth["chatgpt_account_id"]).ok_or(Rejected::Verification)?;
    if credentials["account_id"].as_str() != Some(&workspace) {
        return Err(Rejected::Verification);
    }
    let email = claims["email"]
        .as_str()
        .or_else(|| claims["https://api.openai.com/profile"]["email"].as_str())
        .filter(|value| valid_email(value))
        .ok_or(Rejected::Verification)?
        .to_lowercase();
    if claims["https://api.openai.com/profile"]["email"]
        .as_str()
        .is_some_and(|other| !other.eq_ignore_ascii_case(&email))
        || secrets
            .into_iter()
            .flatten()
            .any(|secret| email.contains(secret) || workspace.contains(secret))
    {
        return Err(Rejected::Verification);
    }
    let plan = auth["chatgpt_plan_type"]
        .as_str()
        .filter(|value| plan(value))
        .ok_or(Rejected::Unsupported)?;
    Ok((
        LoginId {
            email,
            account_id: workspace,
        },
        plan.to_owned(),
    ))
}

struct Staging(PathBuf);

fn staging_root(store: &Store) -> PathBuf {
    store.root.join(".legacy-staging")
}

pub(super) fn clean_staging(store: &Store) -> Result<(), Rejected> {
    let root = staging_root(store);
    if !directory(&root)? {
        return Ok(());
    }
    for entry in names(&root)? {
        if Uuid::parse_str(leaf(&entry)).is_ok() && directory(&entry)? {
            fs::remove_dir_all(entry).map_err(|_| Rejected::Storage)?;
        }
    }
    Ok(())
}

impl Staging {
    fn new(store: &Store) -> Result<Self, Rejected> {
        let root = staging_root(store);
        private_dir(&root).map_err(|_| Rejected::Storage)?;
        let stage = root.join(Uuid::new_v4().to_string());
        private_dir(&stage).map_err(|_| Rejected::Storage)?;
        Ok(Self(stage))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn live_file(path: &Path) -> Result<Option<Checked>, Rejected> {
    reject_links(path).map_err(|_| Rejected::Custody)?;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Checked::new(path.to_owned(), MAX_DOCUMENT)
            .map(Some)
            .map_err(|_| Rejected::Custody),
    }
}

impl Candidate {
    fn verified_codex(
        &self,
        email: &str,
        workspace: Option<&str>,
    ) -> Result<(Value, LoginId, String), Rejected> {
        let raw = self.credential.json()?;
        let (identity, plan) = codex_identity(&raw)?;
        if !identity.email.eq_ignore_ascii_case(email)
            || workspace.is_some_and(|workspace| workspace != identity.account_id)
        {
            return Err(Rejected::Verification);
        }
        Ok((raw, identity, plan))
    }

    pub(super) async fn admit(
        &self,
        store: &Store,
        codex_home: &Path,
        claude: Option<&ClaudeAccounts>,
        cancelled: &(impl Fn() -> bool + Sync),
    ) -> Result<(bool, bool), Rejected> {
        let _roster = self
            .roster
            .as_ref()
            .map(|(path, stamp)| {
                Checked {
                    path: path.clone(),
                    stamp: *stamp,
                    limit: MAX_DOCUMENT,
                }
                .open()
            })
            .transpose()?;
        let _credential = self.credential.open()?;
        if let Some(number) = self.number {
            custody(&self.root, number, self.source)?;
        }
        let stage = Staging::new(store)?;
        let id = Uuid::parse_str(leaf(&stage.0)).map_err(|_| Rejected::Storage)?;
        let mut alias = self.alias.as_deref();
        let mut conflict = self.alias_conflict;
        match &self.layout {
            Layout::Codex {
                email,
                workspace,
                key_file,
            } => {
                let _key = key_file.as_ref().map(Checked::open).transpose()?;
                let (raw, identity, plan) = self.verified_codex(email, workspace.as_deref())?;
                let live = live_file(&codex_home.join("auth.json"))?;
                let absent = live.is_none();
                let live_guard = live.as_ref().map(Checked::open).transpose()?;
                let live = live
                    .map(|file| file.json().map_err(|_| Rejected::Custody))
                    .transpose()?;
                let equivalent = live.as_ref().is_some_and(|live| live == &raw);
                if self.active && !equivalent
                    || live.as_ref().is_some_and(|live| {
                        !equivalent
                            && (live["tokens"]["account_id"].as_str() == Some(&identity.account_id)
                                && codex_identity(live)
                                    .map_or(true, |(owner, _)| owner == identity)
                                || live["tokens"]["refresh_token"]
                                    == raw["tokens"]["refresh_token"])
                    })
                {
                    return Err(Rejected::Custody);
                }
                if alias.is_some_and(|alias| {
                    ["id_token", "access_token", "refresh_token"]
                        .iter()
                        .filter_map(|key| bounded_secret(&raw["tokens"][*key]))
                        .any(|secret| alias.contains(secret))
                }) {
                    alias = None;
                    conflict = true;
                }
                copy_atomic_tracked(
                    &self.credential.path,
                    &stage.0.join("auth.json"),
                    self.credential.stamp,
                )
                .map_err(|_| Rejected::Changed)?;
                let key = account_key(&identity.email, &plan);
                account_metadata::save(
                    &stage.0,
                    &AccountMetadata {
                        id,
                        alias: None,
                        claude_identity: None,
                    },
                )
                .map_err(|_| Rejected::Storage)?;
                if let Some(number) = self.number {
                    custody(&self.root, number, self.source)?;
                }
                if absent && live_file(&codex_home.join("auth.json"))?.is_some() {
                    return Err(Rejected::Changed);
                }
                if cancelled() {
                    return Err(Rejected::Storage);
                }
                let (added, collision) = store
                    .commit_legacy(Service::Codex, &stage.0, &key, alias, self.disabled)
                    .map_err(|_| Rejected::Storage)?;
                drop(live_guard);
                Ok((added, collision || conflict))
            }
            Layout::Claude {
                config,
                account,
                organization,
                email,
            } => {
                let claude = claude.ok_or(Rejected::Unsupported)?;
                let _config = config.open()?;
                let raw = config.json()?;
                if !config_matches(&raw, *account, *organization, email) {
                    return Err(Rejected::Changed);
                }
                let paths = ClaudePaths {
                    config_home: stage.0.clone(),
                    credentials: stage.0.join(".credentials.json"),
                    global_config: stage.0.join(".claude.json"),
                };
                let mut dest = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&paths.credentials)
                    .map_err(|_| Rejected::Storage)?;
                let mut reader =
                    DecoderReader::new(self.credential.open()?, &STANDARD).take(MAX_DOCUMENT + 1);
                let copied = io::copy(&mut reader, &mut dest).map_err(|_| Rejected::Unsupported)?;
                if copied > MAX_DOCUMENT {
                    return Err(Rejected::Unsupported);
                }
                dest.sync_all().map_err(|_| Rejected::Storage)?;
                drop(dest);
                Checked::new(paths.credentials.clone(), MAX_DOCUMENT)?.json()?;
                let oauth = raw["oauthAccount"]
                    .as_object()
                    .ok_or(Rejected::Verification)?;
                let safe_fields: serde_json::Map<_, _> = oauth
                    .iter()
                    .filter(|(key, _)| {
                        matches!(
                            key.as_str(),
                            "accountUuid"
                                | "organizationUuid"
                                | "emailAddress"
                                | "displayName"
                                | "organizationName"
                                | "organizationRole"
                                | "workspaceRole"
                                | "billingType"
                                | "hasExtraUsageEnabled"
                                | "hasClaudeMax"
                        )
                    })
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                let safe_config = json!({ "oauthAccount": safe_fields });
                write_atomic(
                    &paths.global_config,
                    &serde_json::to_vec(&safe_config).unwrap(),
                )
                .map_err(|_| Rejected::Storage)?;
                let auth = CredentialDocument::read(&paths.credentials)
                    .map_err(|_| Rejected::Unsupported)?;
                let identity = auth
                    .identity(&paths.global_config)
                    .map_err(|_| Rejected::Verification)?;
                if auth.refresh_grant().is_none()
                    || !matches!(
                        identity.subscription.as_deref(),
                        Some("pro" | "max" | "team" | "enterprise")
                    )
                {
                    return Err(Rejected::Unsupported);
                }
                if auth.reflected_secret(&safe_config) {
                    return Err(Rejected::Verification);
                }
                if alias.is_some_and(|alias| auth.reflected_secret(&json!(alias))) {
                    alias = None;
                    conflict = true;
                }
                let live = live_file(&claude.live.credentials)?;
                let absent = live.is_none();
                let live_guard = live.as_ref().map(Checked::open).transpose()?;
                let live_config = live_file(&claude.live.global_config)?;
                let config_guard = live_config.as_ref().map(Checked::open).transpose()?;
                let live_auth = live
                    .map(|_| {
                        CredentialDocument::read(&claude.live.credentials)
                            .map_err(|_| Rejected::Custody)
                    })
                    .transpose()?;
                let live_owner = live_auth
                    .as_ref()
                    .and_then(|live| live.identity(&claude.live.global_config).ok());
                let same_owner = live_owner
                    .as_ref()
                    .is_some_and(|owner| owner.same_owner(&identity));
                let equivalent =
                    same_owner && live_auth.as_ref().is_some_and(|live| live.same_as(&auth));
                if self.active && !equivalent
                    || !equivalent
                        && (same_owner
                            || live_auth
                                .as_ref()
                                .is_some_and(|live| live.same_lineage(&auth)))
                {
                    return Err(Rejected::Custody);
                }
                let remote = claude
                    .probe
                    .identity(&auth)
                    .await
                    .map_err(|_| Rejected::Verification)?;
                if !remote.same_owner(&identity)
                    || remote.email.as_ref().is_some_and(|email| {
                        !identity
                            .email
                            .as_ref()
                            .is_some_and(|expected| email.eq_ignore_ascii_case(expected))
                    })
                    || auth.reflected_secret(
                        &serde_json::to_value(&remote).map_err(|_| Rejected::Verification)?,
                    )
                {
                    return Err(Rejected::Verification);
                }
                fs::remove_file(&paths.global_config).map_err(|_| Rejected::Storage)?;
                let oauth = serde_json::to_vec(&safe_config["oauthAccount"])
                    .map_err(|_| Rejected::Verification)?;
                write_atomic(&stage.0.join("oauth-account.json"), &oauth)
                    .map_err(|_| Rejected::Storage)?;
                account_metadata::save(
                    &stage.0,
                    &AccountMetadata {
                        id,
                        alias: None,
                        claude_identity: Some(identity),
                    },
                )
                .map_err(|_| Rejected::Storage)?;
                if let Some(number) = self.number {
                    custody(&self.root, number, self.source)?;
                }
                if absent && live_file(&claude.live.credentials)?.is_some() {
                    return Err(Rejected::Changed);
                }
                if cancelled() {
                    return Err(Rejected::Storage);
                }
                let (added, collision) = store
                    .commit_legacy(
                        Service::Claude,
                        &stage.0,
                        &id.to_string(),
                        alias,
                        self.disabled,
                    )
                    .map_err(|_| Rejected::Storage)?;
                drop((live_guard, config_guard));
                Ok((added, collision || conflict))
            }
        }
    }
}
