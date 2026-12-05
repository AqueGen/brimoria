use super::{
    accounts::{AccountError, ClaudeAccounts},
    credentials::CredentialDocument,
    paths::{ClaudePaths, reject_links},
    refresh::OperationLease,
};
use reqwest::Url;
use std::{path::Path, process::Stdio, sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}}};
use tokio::{io::AsyncWriteExt, process::{ChildStdin, Command}, sync::{Mutex, Notify}};

pub(crate) const TIMEOUT: &str = "login.claudeTimeout";

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum Prompt {
    Browser { url: String },
    Code,
    Rejected,
}

pub(crate) struct Interaction {
    pub url: OnceLock<Url>,
    prompted: Notify,
    awaiting_code: AtomicBool,
    stdin: Mutex<Option<ChildStdin>>,
}

impl Interaction {
    pub fn new(stdin: Option<ChildStdin>) -> Self {
        Self { url: OnceLock::new(), prompted: Notify::new(), awaiting_code: AtomicBool::new(false), stdin: Mutex::new(stdin) }
    }

    pub fn observe(&self, line: &str) -> Option<Prompt> {
        let line = line.trim();
        if matches!(line,
            "Paste code here if prompted >" | "Paste code here >"
            | "Please paste the authentication code from your browser here >"
            | "Paste the authorization code:" | "Enter authorization code:")
        {
            if self.awaiting_code.swap(true, Ordering::AcqRel) {
                return None;
            }
            return Some(Prompt::Code);
        }
        let lower = line.to_ascii_lowercase();
        if self.awaiting_code.load(Ordering::Acquire) && !lower.contains("http")
            && ["invalid code", "invalid authorization code", "invalid authentication code", "failed to parse"].iter().any(|text| lower.contains(text))
        {
            return Some(Prompt::Rejected);
        }
        let url = authorization_url(line)?;
        self.url.set(url.clone()).ok()?;
        self.prompted.notify_one();
        Some(Prompt::Browser { url: url.into() })
    }

    pub async fn wait_for_prompt(&self, timeout: std::time::Duration) -> Result<(), &'static str> {
        tokio::time::timeout(timeout, self.prompted.notified()).await.map_err(|_| TIMEOUT)
    }

    pub async fn submit(&self, code: &str) -> Result<(), &'static str> {
        let code = code.trim();
        if code.is_empty() || code.len() > 2048 || code.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return Err("login.invalidClaudeCode");
        }
        let mut stdin = self.stdin.lock().await;
        let stdin = stdin.as_mut().ok_or("login.claudeInputUnavailable")?;
        if !self.awaiting_code.load(Ordering::Acquire) {
            return Err("login.claudeInputUnavailable");
        }
        stdin.write_all(format!("{code}\n").as_bytes()).await.map_err(|_| "login.claudeInputUnavailable")
    }
}

fn authorization_url(line: &str) -> Option<Url> {
    let raw = line.strip_prefix("If the browser didn't open, visit: ").unwrap_or(line);
    if !raw.starts_with("https://") || raw.chars().any(char::is_whitespace) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() || url.fragment().is_some()
        || !matches!((url.host_str()?, url.path()),
            ("claude.ai", "/oauth/authorize") | ("claude.com", "/cai/oauth/authorize"))
    {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    for (key, value) in url.query_pairs() {
        let valid = !value.starts_with("sk-ant-") && match key.as_ref() {
            "code" => value == "true",
            "response_type" => value == "code",
            "code_challenge_method" => value == "S256",
            "client_id" | "orgUUID" => uuid::Uuid::parse_str(&value).is_ok(),
            "state" | "code_challenge" => (32..=128).contains(&value.len())
                && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
            "scope" => !value.is_empty() && value.split(' ').all(|scope| {
                let mut parts = scope.split(':');
                parts.clone().count() >= 2
                    && parts.all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'))
            }),
            "login_method" => (1..=32).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'_'),
            "login_hint" => value.len() <= 254 && value.split_once('@').is_some_and(|(user, domain)| !user.is_empty() && domain.contains('.'))
                && value.bytes().all(|byte| byte.is_ascii_graphic()),
            "redirect_uri" => matches!(value.as_ref(),
                "https://console.anthropic.com/oauth/code/callback"
                | "https://platform.claude.com/oauth/code/callback")
                || Url::parse(&value).is_ok_and(|redirect| {
                    redirect.scheme() == "http" && matches!(redirect.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
                        && redirect.port().is_some() && redirect.path() == "/callback"
                        && redirect.username().is_empty() && redirect.password().is_none()
                        && redirect.query().is_none() && redirect.fragment().is_none()
                }),
            _ => false,
        };
        if !valid || !seen.insert(key) {
            return None;
        }
    }
    (!seen.is_empty()).then_some(url)
}

#[cfg(test)]
mod link_tests {
    use super::*;
    const STATE: &str = "aB3_xY-Zq9Lm2Nn7Pp4Qr8Ss1Tt6Uu0Vv5Ww3Xx2Yy1Zz";
    const CLIENT: &str = "11111111-2222-3333-4444-555555555555";
    const CALLBACK: &str = "https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback";
    const PROMPT: &str = "Paste code here if prompted >";

    #[test]
    fn compact_manual_link_without_response_type_or_redirect_uri_is_accepted() {
        let line = format!("If the browser didn't open, visit: https://claude.ai/oauth/authorize?code=true&client_id={CLIENT}&state={STATE}&code_challenge={STATE}&code_challenge_method=S256");
        assert!(authorization_url(&line).is_some());
    }

    #[test]
    fn full_link_with_multi_colon_scope_is_accepted() {
        let line = format!("https://claude.com/cai/oauth/authorize?code=true&client_id={CLIENT}&response_type=code&redirect_uri={CALLBACK}&scope=org%3Acreate_api_key+user%3Aprofile+user%3Ainference+user%3Asessions%3Aclaude_code+user%3Amcp_servers+user%3Afile_upload+user%3Aplugins+user%3Aprivacy_consents%3Awrite+org%3Adesktop_config&code_challenge={STATE}&code_challenge_method=S256&state={STATE}");
        assert!(authorization_url(&line).is_some());
        let localhost = format!("https://claude.ai/oauth/authorize?code=true&client_id={CLIENT}&response_type=code&redirect_uri=http%3A%2F%2Flocalhost%3A54545%2Fcallback&scope=user%3Ainference&code_challenge={STATE}&code_challenge_method=S256&state={STATE}&orgUUID={CLIENT}&login_hint=fixture%40example.test&login_method=claudeai");
        assert!(authorization_url(&localhost).is_some());
    }

    #[test]
    fn console_authorize_endpoint_is_rejected_but_console_redirect_uri_is_allowed() {
        assert!(authorization_url(&format!("https://console.anthropic.com/oauth/authorize?code=true&client_id={CLIENT}")).is_none());
        assert!(authorization_url(&format!("https://claude.ai/oauth/authorize?redirect_uri=https%3A%2F%2Fconsole.anthropic.com%2Foauth%2Fcode%2Fcallback&client_id={CLIENT}")).is_some());
    }

    #[test]
    fn secret_like_query_values_and_structural_violations_are_rejected() {
        for line in [
            "https://claude.ai/oauth/authorize?foo=sk-ant-oat01-synthetic".to_string(),
            "https://claude.ai/oauth/authorize?foo=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJzeW50aGV0aWMifQ.c2lnbmF0dXJlc3ludGhldGlj".to_string(),
            format!("https://claude.ai/oauth/authorize?state=sk-ant-{STATE}"),
            "https://claude.ai/oauth/authorize?access_token=x".to_string(),
            "https://claude.ai/oauth/authorize?code=synthetic-private-output".to_string(),
            "https://claude.ai/oauth/authorize".to_string(),
            "https://user@claude.ai/oauth/authorize?code=true".to_string(),
            "https://claude.ai:444/oauth/authorize?code=true".to_string(),
            "https://claude.ai/oauth/authorize?code=true#frag".to_string(),
            "http://claude.ai/oauth/authorize?code=true".to_string(),
            "https://claude.ai/oauth/authorize?code=true&code=true".to_string(),
            format!("https://claude.ai/oauth/authorize?code=true&client_id={CLIENT}&client_secret=short-synthetic"),
            format!("https://claude.ai/oauth/authorize?code=true&client_id={CLIENT}&state=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.c2lnbmF0dXJl"),
            format!("https://claude.ai/oauth/authorize?code=true&client_id={CLIENT}&scope=user"),
        ] {
            assert!(authorization_url(&line).is_none(), "{line}");
        }
    }

    #[tokio::test]
    async fn code_prompt_before_url_does_not_satisfy_the_startup_wait() {
        let interaction = Interaction::new(None);
        assert_eq!(interaction.observe(PROMPT), Some(Prompt::Code));
        assert_eq!(interaction.wait_for_prompt(std::time::Duration::from_millis(20)).await, Err(TIMEOUT));
        assert!(matches!(
            interaction.observe(&format!("https://claude.ai/oauth/authorize?code=true&client_id={CLIENT}")),
            Some(Prompt::Browser { .. })
        ));
        interaction.wait_for_prompt(std::time::Duration::from_millis(20)).await.unwrap();
    }

    #[test]
    fn rejection_line_maps_to_rejected_only_after_the_code_prompt() {
        let interaction = Interaction::new(None);
        assert_eq!(interaction.observe("Invalid code"), None);
        interaction.observe(PROMPT);
        assert_eq!(interaction.observe("Invalid code. Please make sure the full code was copied"), Some(Prompt::Rejected));
    }
}

pub(crate) fn command(executable: &Path, dir: &Path) -> Result<Command, AccountError> {
    if !dir.is_absolute() || reject_links(dir).is_err() {
        return Err(AccountError::Store);
    }
    let mut command = Command::new(executable);
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "COMSPEC", "PATHEXT"] {
        if let Some(v) = std::env::var_os(name) {
            command.env(name, v);
        }
    }
    for (name, path) in [
        ("HOME", dir.to_path_buf()),
        ("USERPROFILE", dir.to_path_buf()),
        ("APPDATA", dir.join("appdata")),
        ("LOCALAPPDATA", dir.join("local")),
        ("TEMP", dir.join("tmp")),
        ("TMP", dir.join("tmp")),
        ("CLAUDE_CONFIG_DIR", dir.join("config")),
        ("CLAUDE_SECURESTORAGE_CONFIG_DIR", dir.join("secure")),
    ] {
        command.env(name, path);
    }
    command
        .env("DISABLE_TELEMETRY", "1")
        .env("DISABLE_ERROR_REPORTING", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_FULL_SIGN_IN_LINK", "1");
    command
        .args(["auth", "login", "--claudeai"])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    Ok(command)
}

pub(crate) fn prepare(dir: &Path) -> Result<ClaudePaths, AccountError> {
    reject_links(dir).map_err(|_| AccountError::Store)?;
    for path in [
        dir.to_path_buf(),
        dir.join("config"),
        dir.join("secure"),
        dir.join("tmp"),
        dir.join("appdata"),
        dir.join("local"),
    ] {
        super::private_fs::private_dir(&path).map_err(|_| AccountError::Store)?;
    }
    ClaudePaths::resolve(dir, Some(&dir.join("config")), Some(&dir.join("secure")))
        .map_err(|_| AccountError::Store)
}

#[cfg(all(test, windows))]
pub(crate) async fn verify_and_save(
    accounts: &Arc<ClaudeAccounts>,
    paths: &ClaudePaths,
    alias: Option<&str>,
) -> Result<String, AccountError> {
    let verification = verify(accounts, paths).await?;
    enroll(accounts, paths, alias, false, verification).await
}

pub(crate) async fn verify(
    accounts: &Arc<ClaudeAccounts>,
    paths: &ClaudePaths,
) -> Result<(CredentialDocument, super::credentials::ClaudeIdentity), AccountError> {
    let auth =
        CredentialDocument::read(&paths.credentials).map_err(|_| AccountError::UnknownIdentity)?;
    let local = auth
        .identity(&paths.global_config)
        .map_err(|_| AccountError::UnknownIdentity)?;
    let remote = accounts.probe.identity(&auth).await?;
    if !local.same_owner(&remote) {
        return Err(AccountError::UnknownIdentity);
    }
    Ok((auth, local))
}

pub(crate) async fn enroll(
    accounts: &Arc<ClaudeAccounts>,
    paths: &ClaudePaths,
    alias: Option<&str>,
    new_only: bool,
    (auth, local): (CredentialDocument, super::credentials::ClaudeIdentity),
) -> Result<String, AccountError> {
    let _gate = accounts.coordinator.gate.lock().await;
    if accounts
        .coordinator
        .closed
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        return Err(AccountError::Busy);
    }
    let _lease = OperationLease::acquire(&accounts.store).map_err(|_| AccountError::Busy)?;
    let _revision = super::refresh::RevisionGuard::new(&accounts.coordinator);
    accounts
        .store
        .enroll_claude(paths, alias, Some((&auth, &local)), new_only)
        .map(|a| {
            let _ = super::grant_binding::record(&a.dir, &auth, Some(super::grant_binding::now_ms()));
            a.key
        })
        .map_err(|error| if error.kind() == std::io::ErrorKind::AlreadyExists { AccountError::AlreadySaved } else { AccountError::Store })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::claude::{
        accounts::tests::{profile, setup},
        credentials::read_object,
    };
    #[tokio::test]
    async fn duplicate_identity_reuses_slot_foreign_org_gets_own_slot_and_live_is_unchanged() {
        let t = tempfile::tempdir().unwrap();
        let (accounts, target) = setup(t.path(), 0);
        let before = std::fs::read(&accounts.live.credentials).unwrap();
        let paths = profile(&t.path().join("isolated"), "org-b");
        assert_eq!(
            verify_and_save(&accounts, &paths, Some("Work"))
                .await
                .unwrap(),
            target.key
        );
        let other = profile(&t.path().join("other"), "org-c");
        assert_ne!(
            verify_and_save(&accounts, &other, None).await.unwrap(),
            target.key
        );
        assert_eq!(accounts.store.claude_accounts().unwrap().len(), 2);
        assert!(std::fs::read(&accounts.live.credentials).unwrap() == before);
        assert!(read_object(&paths.credentials).is_ok());
    }
    #[test]
    fn command_inherits_only_os_environment_and_all_homes_are_isolated() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("enroll");
        prepare(&dir).unwrap();
        let c = command(Path::new("fixture-claude.exe"), &dir).unwrap();
        let c = c.as_std();
        let env: std::collections::HashMap<_, _> = c
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().to_string(), v.map(|v| v.to_os_string())))
            .collect();
        for name in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_SECURESTORAGE_CONFIG_DIR",
        ] {
            assert!(Path::new(env[name].as_ref().unwrap()).starts_with(&dir));
        }
        assert!(!env.contains_key("ANTHROPIC_API_KEY"));
        assert!(!env.contains_key("CLAUDE_CODE_OAUTH_TOKEN"));
        assert_eq!(env["CLAUDE_CODE_FULL_SIGN_IN_LINK"].as_deref(), Some(std::ffi::OsStr::new("1")));
        assert_eq!(
            c.get_args()
                .map(|s| s.to_string_lossy().to_string())
                .collect::<Vec<_>>(),
            vec!["auth", "login", "--claudeai"]
        );
        assert!(c.get_current_dir() == Some(dir.as_path()));
    }
}
