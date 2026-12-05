use super::{
    credentials::{ClaudeIdentity, CredentialDocument},
    usage::{self, Usage},
};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{error::Error, time::Duration};
use tokio::sync::Semaphore;

const MAX_BODY: usize = 1_048_576;
const TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Usage,
    Profile,
}
impl Operation {
    fn url(self) -> &'static str {
        match self {
            Self::Usage => "https://api.anthropic.com/api/oauth/usage",
            Self::Profile => "https://api.anthropic.com/api/oauth/profile",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Unauthorized,
    OrganizationPolicy,
    Forbidden,
    RateLimited,
    Server,
    Http,
    Tls,
    Timeout,
    Offline,
    Network,
    InvalidJson,
    InvalidResponse,
    TooLarge,
    Unavailable,
    AppServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Fresh,
    Stale,
    Unavailable,
    NeedsLogin,
    UnknownIdentity,
    Paused,
    RecoveryRequired,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestMetadata {
    pub operation: Operation,
    pub source: Source,
    pub timestamp: i64,
    pub outcome: Option<Failure>,
    pub status: Option<u16>,
    pub last_success: Option<i64>,
    pub retry_at: Option<i64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[serde(rename = "oauth_usage", alias = "o_auth_usage")]
    OAuthUsage,
    #[serde(rename = "oauth_profile", alias = "o_auth_profile")]
    OAuthProfile,
    CodexAppServer,
}

#[cfg(test)]
#[test]
fn request_sources_match_localized_keys_and_accept_stored_names() {
    let translations = include_str!("../../../src/i18n/plan2.ts");
    for (source, name, stored) in [
        (Source::OAuthUsage, "oauth_usage", "o_auth_usage"),
        (Source::OAuthProfile, "oauth_profile", "o_auth_profile"),
        (Source::CodexAppServer, "codex_app_server", "codex_app_server"),
    ] {
        let wire = serde_json::to_value(source).unwrap();
        assert_eq!(wire, name);
        assert_eq!(translations.matches(&format!("\"details.{name}\"")).count(), 3);
        assert_eq!(serde_json::from_value::<Source>(serde_json::json!(stored)).unwrap(), source);
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ReadResult<T: Serialize> {
    pub value: Option<T>,
    pub health: Health,
    pub request: RequestMetadata,
}

pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) retry_after: Option<String>,
    pub(crate) body: Vec<u8>,
}

pub(crate) trait Transport: Send + Sync {
    fn get<'a>(
        &'a self,
        operation: Operation,
        bearer: &'a str,
    ) -> BoxFuture<'a, Result<Reply, Failure>>;
}
impl<T:Transport> Transport for std::sync::Arc<T> {
    fn get<'a>(&'a self, operation:Operation,bearer:&'a str)->BoxFuture<'a,Result<Reply,Failure>> {(**self).get(operation,bearer)}
}

pub(crate) struct ReqwestTransport {
    pub(super) client: reqwest::Client,
}
impl ReqwestTransport {
    pub(crate) fn new() -> Result<Self, Failure> {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        let client = reqwest::Client::builder()
            .user_agent(concat!("Brimoria/", env!("CARGO_PKG_VERSION")))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .timeout(TIMEOUT)
            .connect_timeout(Duration::from_secs(4))
            .pool_max_idle_per_host(4)
            .build()
            .map_err(|_| Failure::Unavailable)?;
        Ok(Self { client })
    }

    fn request(&self, operation: Operation, bearer: &str) -> Result<reqwest::Request, Failure> {
        let mut request = self
            .client
            .get(operation.url())
            .bearer_auth(bearer)
            .header("accept", "application/json");
        if operation == Operation::Usage {
            request = request.header("anthropic-beta", "oauth-2025-04-20");
        }
        request.build().map_err(|_| Failure::InvalidResponse)
    }
}

fn transport_failure(error: &reqwest::Error) -> Failure {
    if error.is_timeout() {
        return Failure::Timeout;
    }
    let mut source = error.source();
    while let Some(e) = source {
        if e.is::<rustls::Error>() {
            return Failure::Tls;
        }
        source = e.source();
    }
    if error.is_connect() || error.is_dns() {
        Failure::Offline
    } else {
        Failure::Network
    }
}

impl Transport for ReqwestTransport {
    fn get<'a>(
        &'a self,
        operation: Operation,
        bearer: &'a str,
    ) -> BoxFuture<'a, Result<Reply, Failure>> {
        Box::pin(async move {
            let request = self.request(operation, bearer)?;
            let mut response = self
                .client
                .execute(request)
                .await
                .map_err(|e| transport_failure(&e))?;
            let status = response.status().as_u16();
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .filter(|s| s.len() <= 128)
                .map(str::to_owned);
            if status == 429 {
                return Ok(Reply { status, retry_after, body: Vec::new() });
            }
            if response
                .content_length()
                .is_some_and(|n| n > MAX_BODY as u64)
            {
                return Err(Failure::TooLarge);
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|e| transport_failure(&e))? {
                if body.len().saturating_add(chunk.len()) > MAX_BODY {
                    return Err(Failure::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(Reply {
                status,
                retry_after,
                body,
            })
        })
    }
}

pub(crate) struct ClaudeClient<T = ReqwestTransport> {
    transport: T,
    gate: Semaphore,
    timeout: Duration,
}

impl ClaudeClient<ReqwestTransport> {
    pub(crate) fn new() -> Result<Self, Failure> {
        Ok(Self::with_transport(ReqwestTransport::new()?))
    }
}

fn retry_at(raw: &str, now: i64) -> Option<i64> {
    if let Ok(n) = raw.trim().parse::<u64>() {
        return Some(now.saturating_add(n.min(86_400) as i64));
    }
    chrono::DateTime::parse_from_rfc2822(raw)
        .ok()
        .map(|d| d.timestamp().clamp(now, now.saturating_add(86_400)))
}

impl<T: Transport> ClaudeClient<T> {
    pub(crate) fn with_transport(transport: T) -> Self {
        Self {
            transport,
            gate: Semaphore::new(4),
            timeout: TIMEOUT,
        }
    }

    async fn read<R: Serialize>(
        &self,
        auth: &CredentialDocument,
        operation: Operation,
        now: i64,
        last_success: Option<i64>,
        current: &(dyn Fn() -> bool + Sync),
        parse: impl FnOnce(&Value) -> Result<R, Failure>,
    ) -> Option<ReadResult<R>> {
        let mut metadata = RequestMetadata {
            operation,
            source: match operation {
                Operation::Usage => Source::OAuthUsage,
                Operation::Profile => Source::OAuthProfile,
            },
            timestamp: now,
            outcome: None,
            status: None,
            last_success,
            retry_at: None,
        };
        let mut sent = true;
        let reply = tokio::time::timeout(self.timeout, async {
            let _permit = self
                .gate
                .acquire()
                .await
                .map_err(|_| Failure::Unavailable)?;
            if !current() {
                sent = false;
                return Err(Failure::Unavailable);
            }
            self.transport.get(operation, auth.bearer()).await
        })
        .await
        .unwrap_or(Err(Failure::Timeout));
        if !sent {
            return None;
        }
        let result = (|| {
            let reply = reply?;
            metadata.status = Some(reply.status);
            metadata.retry_at = reply.retry_after.as_deref().and_then(|s| retry_at(s, now));
            if reply.body.len() > MAX_BODY {
                return Err(Failure::TooLarge);
            }
            match reply.status {
                401 => return Err(Failure::Unauthorized),
                403 => {
                    let policy = serde_json::from_slice::<Value>(&reply.body)
                        .ok()
                        .is_some_and(|v| {
                            v.pointer("/error/details/error_code")
                                .and_then(Value::as_str)
                                == Some("oauth_not_allowed_for_organization")
                        });
                    return Err(if policy {
                        Failure::OrganizationPolicy
                    } else {
                        Failure::Forbidden
                    });
                }
                429 => return Err(Failure::RateLimited),
                500..=599 => return Err(Failure::Server),
                200..=299 => (),
                _ => return Err(Failure::Http),
            }
            let value: Value =
                serde_json::from_slice(&reply.body).map_err(|_| Failure::InvalidJson)?;
            if auth.reflected_secret(&value) {
                return Err(Failure::InvalidResponse);
            }
            parse(&value)
        })();
        Some(match result {
            Ok(value) => {
                metadata.last_success = Some(now);
                ReadResult {
                    value: Some(value),
                    health: Health::Fresh,
                    request: metadata,
                }
            }
            Err(failure) => {
                metadata.outcome = Some(failure);
                let health = if failure == Failure::Unauthorized {
                    Health::NeedsLogin
                } else if last_success.is_some() {
                    Health::Stale
                } else {
                    Health::Unavailable
                };
                ReadResult {
                    value: None,
                    health,
                    request: metadata,
                }
            }
        })
    }

    pub(crate) async fn usage(
        &self,
        auth: &CredentialDocument,
        now: i64,
        last_success: Option<i64>,
    ) -> ReadResult<Usage> {
        self.usage_if(auth, now, last_success, &|| true).await.expect("an unconditional read is sent")
    }

    pub(crate) async fn usage_if(
        &self,
        auth: &CredentialDocument,
        now: i64,
        last_success: Option<i64>,
        current: &(dyn Fn() -> bool + Sync),
    ) -> Option<ReadResult<Usage>> {
        self.read(auth, Operation::Usage, now, last_success, current, |v| {
            usage::parse(v).map_err(|_| Failure::InvalidResponse)
        })
        .await
    }

    pub(crate) async fn profile(
        &self,
        auth: &CredentialDocument,
        now: i64,
    ) -> ReadResult<ClaudeIdentity> {
        self.read(auth, Operation::Profile, now, None, &|| true, |v| {
            let uuid = |p: &str| {
                v.pointer(p)
                    .and_then(Value::as_str)
                    .and_then(|s| uuid::Uuid::parse_str(s).ok())
                    .filter(|id| !id.is_nil())
                    .map(|u| u.to_string())
                    .ok_or(Failure::InvalidResponse)
            };
            let email = v
                .pointer("/account/email")
                .and_then(Value::as_str)
                .filter(|s| {
                    s.len() <= 254
                        && s.contains('@')
                        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
                })
                .map(str::to_owned);
            Ok(ClaudeIdentity {
                account_uuid: uuid("/account/uuid")?,
                organization_uuid: uuid("/organization/uuid")?,
                email,
                subscription: None,
            })
        })
        .await
        .expect("an unconditional read is sent")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    struct Fake {
        replies: Mutex<std::collections::VecDeque<Result<Reply, Failure>>>,
        calls: AtomicUsize,
    }
    impl Transport for Fake {
        fn get<'a>(
            &'a self,
            operation: Operation,
            bearer: &'a str,
        ) -> BoxFuture<'a, Result<Reply, Failure>> {
            assert!(matches!(operation, Operation::Usage | Operation::Profile));
            assert!(!bearer.is_empty());
            self.calls.fetch_add(1, Ordering::SeqCst);
            let r = self.replies.lock().unwrap().pop_front().unwrap();
            Box::pin(async move { r })
        }
    }
    fn fake(replies: Vec<Result<Reply, Failure>>) -> Fake {
        Fake {
            replies: Mutex::new(replies.into()),
            calls: AtomicUsize::new(0),
        }
    }
    fn reply(status: u16, body: serde_json::Value) -> Result<Reply, Failure> {
        Ok(Reply {
            status,
            retry_after: None,
            body: body.to_string().into_bytes(),
        })
    }
    fn credential(dir: &std::path::Path) -> CredentialDocument {
        let p = dir.join("fixture");
        std::fs::write(&p, r#"{"claudeAiOauth":{"accessToken":"synthetic-secret-sentinel","refreshToken":"synthetic-refresh-sentinel"}}"#).unwrap();
        CredentialDocument::read(&p).unwrap()
    }

    #[tokio::test]
    async fn failures_are_distinct_allowlisted_and_retain_last_success() {
        let t = tempfile::tempdir().unwrap();
        let auth = credential(t.path());
        let cases = [
            (
                reply(401, json!({"error":"synthetic-secret-sentinel"})),
                Failure::Unauthorized,
            ),
            (
                reply(
                    403,
                    json!({"error":{"details":{"error_code":"oauth_not_allowed_for_organization"},"message":"synthetic-secret-sentinel"}}),
                ),
                Failure::OrganizationPolicy,
            ),
            (reply(403, json!({})), Failure::Forbidden),
            (
                Ok(Reply {
                    status: 429,
                    retry_after: Some("120".into()),
                    body: b"synthetic-secret-sentinel".to_vec(),
                }),
                Failure::RateLimited,
            ),
            (reply(503, json!({})), Failure::Server),
            (Err(Failure::Tls), Failure::Tls),
            (Err(Failure::Offline), Failure::Offline),
            (Err(Failure::Network), Failure::Network),
            (Err(Failure::Timeout), Failure::Timeout),
            (
                Ok(Reply {
                    status: 200,
                    retry_after: None,
                    body: b"synthetic-secret-sentinel invalid".to_vec(),
                }),
                Failure::InvalidJson,
            ),
            (reply(200, json!({})), Failure::InvalidResponse),
            (
                reply(418, json!({"error":"synthetic-secret-sentinel"})),
                Failure::Http,
            ),
        ];
        for (r, expected) in cases {
            let client = ClaudeClient::with_transport(fake(vec![r]));
            let result = client.usage(&auth, 1000, Some(900)).await;
            assert_eq!(result.request.outcome, Some(expected));
            assert_eq!(result.request.last_success, Some(900));
            assert!(result.value.is_none());
            let output = serde_json::to_string(&result).unwrap();
            assert!(!output.contains("synthetic-secret-sentinel"));
            assert!(!format!("{result:?}").contains("synthetic-secret-sentinel"));
            if expected == Failure::RateLimited {
                assert_eq!(result.request.retry_at, Some(1120));
            }
        }
    }

    #[tokio::test]
    async fn successful_usage_and_profile_ignore_unknown_fields_and_reject_reflected_grants() {
        let t = tempfile::tempdir().unwrap();
        let auth = credential(t.path());
        let valid = json!({"five_hour":{"utilization":25},"seven_day":{"utilization":50},"unknown":"arbitrary-untrusted-sentinel"});
        let profile = json!({"account":{"uuid":"f05b938a-8c4d-40f3-91c9-9eed92c20e46","email":"a@example.test","extra":"arbitrary-untrusted-sentinel"},"organization":{"uuid":"160e4bf8-c672-402b-ab60-f4a1ad1471dd"}});
        let c = ClaudeClient::with_transport(fake(vec![
            reply(200, valid),
            reply(200, profile),
            reply(200, json!({"account":{"uuid":"synthetic-secret-sentinel"}})),
            reply(
                200,
                json!({"limits":[{"kind":"synthetic-refresh-sentinel","percent":0}]}),
            ),
        ]));
        let usage = c.usage(&auth, 1000, None).await;
        assert_eq!(usage.request.last_success, Some(1000));
        assert_eq!(usage.health, Health::Fresh);
        assert!(
            !serde_json::to_string(&usage)
                .unwrap()
                .contains("arbitrary-untrusted-sentinel")
        );
        let identity = c.profile(&auth, 1000).await;
        assert!(identity.value.is_some());
        assert!(
            !serde_json::to_string(&identity)
                .unwrap()
                .contains("arbitrary-untrusted-sentinel")
        );
        assert!(c.profile(&auth, 1000).await.value.is_none());
        let reflected = c.usage(&auth, 1000, None).await;
        assert_eq!(reflected.request.outcome, Some(Failure::InvalidResponse));
        assert!(
            !serde_json::to_string(&reflected)
                .unwrap()
                .contains("synthetic-refresh-sentinel")
        );
    }

    #[test]
    fn retry_after_seconds_and_http_date_are_bounded_and_invalid_data_is_ignored() {
        assert_eq!(retry_at("120", 1000), Some(1120));
        assert_eq!(
            retry_at("Wed, 02 Dec 2026 12:00:00 GMT", 1796212740),
            Some(1796212800)
        );
        assert_eq!(retry_at("synthetic-secret-sentinel", 1000), None);
        assert_eq!(retry_at("-1", 1000), None);
    }

    #[test]
    fn real_client_builds_only_checked_get_requests_with_own_identity() {
        let client = ClaudeClient::new().unwrap();
        for operation in [Operation::Usage, Operation::Profile] {
            let req = client
                .transport
                .request(operation, "synthetic-secret-sentinel")
                .unwrap();
            assert_eq!(req.method(), reqwest::Method::GET);
            assert_eq!(req.url().as_str(), operation.url());
            assert!(req.url().query().is_none());
            assert!(req.headers()[reqwest::header::AUTHORIZATION].is_sensitive());
            let ua = req.headers().get(reqwest::header::USER_AGENT);
            assert!(ua.is_none() || ua.unwrap().to_str().unwrap().starts_with("Brimoria/"));
            assert!(req.body().is_none());
        }
    }

    #[tokio::test]
    async fn oversized_bodies_timeout_and_queue_cancellation_are_bounded() {
        let t = tempfile::tempdir().unwrap();
        let auth = credential(t.path());
        let client = ClaudeClient::with_transport(fake(vec![Ok(Reply {
            status: 200,
            retry_after: None,
            body: vec![b'x'; MAX_BODY + 1],
        })]));
        assert_eq!(
            client.usage(&auth, 1, None).await.request.outcome,
            Some(Failure::TooLarge)
        );
        struct Pending;
        impl Transport for Pending {
            fn get<'a>(
                &'a self,
                _: Operation,
                _: &'a str,
            ) -> BoxFuture<'a, Result<Reply, Failure>> {
                Box::pin(std::future::pending())
            }
        }
        let mut c = ClaudeClient::with_transport(Pending);
        c.timeout = Duration::from_millis(10);
        let replies = futures::future::join_all((0..9).map(|_| c.usage(&auth, 1, None))).await;
        assert!(
            replies
                .iter()
                .all(|r| r.request.outcome == Some(Failure::Timeout))
        );
        assert_eq!(c.gate.available_permits(), 4);
    }

    #[tokio::test]
    async fn reused_client_limits_parallel_transport_calls() {
        struct Parallel {
            current: AtomicUsize,
            peak: AtomicUsize,
            calls: AtomicUsize,
        }
        impl Transport for Parallel {
            fn get<'a>(
                &'a self,
                _: Operation,
                _: &'a str,
            ) -> BoxFuture<'a, Result<Reply, Failure>> {
                Box::pin(async move {
                    let n = self.current.fetch_add(1, Ordering::SeqCst) + 1;
                    self.peak.fetch_max(n, Ordering::SeqCst);
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    self.current.fetch_sub(1, Ordering::SeqCst);
                    reply(200, json!({"seven_day":{"utilization":50}}))
                })
            }
        }
        let t = tempfile::tempdir().unwrap();
        let auth = credential(t.path());
        let c = ClaudeClient::with_transport(Parallel {
            current: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
        });
        let r = futures::future::join_all((0..12).map(|_| c.usage(&auth, 1, None))).await;
        assert!(r.iter().all(|r| r.health == Health::Fresh));
        assert_eq!(c.transport.calls.load(Ordering::SeqCst), 12);
        assert_eq!(c.transport.peak.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn a_read_whose_credential_changed_while_waiting_for_a_permit_is_not_sent() {
        struct Counted(AtomicUsize);
        impl Transport for Counted {
            fn get<'a>(&'a self, _: Operation, _: &'a str) -> BoxFuture<'a, Result<Reply, Failure>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { reply(200, json!({"seven_day":{"utilization":50}})) })
            }
        }
        let t = tempfile::tempdir().unwrap();
        let auth = credential(t.path());
        let c = ClaudeClient::with_transport(Counted(AtomicUsize::new(0)));
        let held = c.gate.acquire_many(4).await.unwrap();
        let current = std::sync::atomic::AtomicBool::new(true);
        let check = || current.load(Ordering::SeqCst);
        let (result, ()) = tokio::join!(c.usage_if(&auth, 1, None, &check), async {
            tokio::task::yield_now().await;
            current.store(false, Ordering::SeqCst);
            drop(held);
        });
        assert!(result.is_none());
        assert_eq!(c.transport.0.load(Ordering::SeqCst), 0);
        assert_eq!(c.gate.available_permits(), 4);
    }
}
