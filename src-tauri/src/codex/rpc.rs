use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;

use crate::domain::{AccountLimits, LimitWindow, ResetCredit};

#[derive(Debug, Clone, PartialEq)]
pub enum RpcError {
    Timeout,
    Closed,
    UnsupportedIdentity,
    MethodNotFound,
    InvalidRequest(String),
    Server(String),
    Io(String),
    Protocol(String),
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RpcError::Timeout => write!(f, "codex app-server did not answer in time"),
            RpcError::Closed => write!(f, "codex app-server closed"),
            RpcError::UnsupportedIdentity => write!(f, "codex account identity is unconfirmed"),
            RpcError::MethodNotFound => write!(f, "codex app-server method is unsupported"),
            RpcError::InvalidRequest(_) => write!(f, "codex app-server rejected the request"),
            RpcError::Server(m) => write!(f, "{m}"),
            RpcError::Io(m) => write!(f, "codex app-server I/O error: {m}"),
            RpcError::Protocol(m) => write!(f, "unexpected codex app-server reply: {m}"),
        }
    }
}

impl std::error::Error for RpcError {}

type Reply = Result<Value, RpcError>;

#[derive(Default)]
struct Pending {
    map: HashMap<u64, oneshot::Sender<Reply>>,
    closed: bool,
}

type BoxedWriter = Box<dyn AsyncWrite + Send + Unpin>;

pub struct RpcClient {
    writer: tokio::sync::Mutex<Option<BoxedWriter>>,
    pending: Arc<Mutex<Pending>>,
    next_id: AtomicU64,
    timeout: Duration,
}

impl RpcClient {
    pub fn new(reader: impl AsyncBufRead + Send + Unpin + 'static, writer: impl AsyncWrite + Send + Unpin + 'static) -> Self {
        Self::with_timeout(reader, writer, Duration::from_secs(30))
    }

    pub fn with_timeout(
        reader: impl AsyncBufRead + Send + Unpin + 'static,
        writer: impl AsyncWrite + Send + Unpin + 'static,
        timeout: Duration,
    ) -> Self {
        let pending = Arc::new(Mutex::new(Pending::default()));
        tokio::spawn(read_loop(reader, pending.clone()));
        Self {
            writer: tokio::sync::Mutex::new(Some(Box::new(writer))),
            pending,
            next_id: AtomicU64::new(1),
            timeout,
        }
    }

    async fn send(&self, msg: &Value) -> Result<(), RpcError> {
        let mut guard = self.writer.lock().await;
        let w = guard.as_mut().ok_or(RpcError::Closed)?;
        let line = format!("{msg}\n");
        let io_err = |e: io::Error| match e.kind() {
            io::ErrorKind::BrokenPipe => RpcError::Closed,
            _ => RpcError::Io(e.to_string()),
        };
        w.write_all(line.as_bytes()).await.map_err(io_err)?;
        w.flush().await.map_err(io_err)
    }

    pub async fn close(&self) {
        self.writer.lock().await.take();
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut p = self.pending.lock().unwrap();
            if p.closed {
                return Err(RpcError::Closed);
            }
            p.map.insert(id, tx);
        }
        let _guard = PendingGuard { pending: &self.pending, id };
        let call = async {
            self.send(&json!({"id": id, "method": method, "params": params})).await?;
            rx.await.unwrap_or(Err(RpcError::Closed))
        };
        tokio::time::timeout(self.timeout, call).await.unwrap_or(Err(RpcError::Timeout))
    }

    pub async fn initialize(&self) -> Result<(), RpcError> {
        self.request(
            "initialize",
            json!({
                "clientInfo": {"name": "brimoria", "title": "Brimoria", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"experimentalApi": false}
            }),
        )
        .await?;
        self.send(&json!({"method": "initialized", "params": {}})).await
    }

    pub async fn account(&self) -> Result<Option<(String, String)>, RpcError> {
        let res = self.request("account/read", json!({})).await?;
        let acc = &res["account"];
        if res.get("account") == Some(&Value::Null) && res["requiresOpenaiAuth"] == true {
            return Ok(None);
        }
        let email = acc["email"].as_str()
            .filter(|e| e.len() <= 254 && e.contains('@') && !e.chars().any(|c| c.is_control() || c.is_whitespace()));
        if let Some(email) = email && (acc.get("type").is_none() || acc["type"] == "chatgpt") {
            return Ok(Some((email.into(), acc["planType"].as_str().unwrap_or("?").into())));
        }
        if matches!(acc["type"].as_str(), Some("apiKey" | "amazonBedrock" | "gcp")) {
            return Err(RpcError::UnsupportedIdentity);
        }
        Err(RpcError::Protocol("account identity is unconfirmed".into()))
    }

    pub async fn limits(&self) -> Result<AccountLimits, RpcError> {
        let res = self.request("account/rateLimits/read", json!({})).await?;
        parse_limits(&res)
    }
}

struct PendingGuard<'a> {
    pending: &'a Mutex<Pending>,
    id: u64,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.pending.lock().unwrap().map.remove(&self.id);
    }
}

async fn read_loop(mut reader: impl AsyncBufRead + Unpin, pending: Arc<Mutex<Pending>>) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&line) else { continue };
        if msg.get("method").is_some() {
            continue;
        }
        let Some(id) = msg["id"].as_u64() else { continue };
        let Some(tx) = pending.lock().unwrap().map.remove(&id) else { continue };
        let reply = match msg.get("error") {
            Some(e) if e["code"].as_i64() == Some(-32601) => Err(RpcError::MethodNotFound),
            Some(e) if e["code"].as_i64() == Some(-32600) => Err(RpcError::InvalidRequest(e["message"].as_str().unwrap_or_default().into())),
            Some(e) => Err(RpcError::Server(e["message"].as_str().map_or_else(|| e.to_string(), str::to_string))),
            None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
        };
        let _ = tx.send(reply);
    }
    let mut p = pending.lock().unwrap();
    p.closed = true;
    p.map.clear();
}

fn time(v: &Value) -> Option<i64> {
    v.as_i64().filter(|t| (0..=253_402_300_799).contains(t))
}

fn window(kind: &str, w: &Value) -> Result<Option<LimitWindow>, RpcError> {
    if w.is_null() {
        return Ok(None);
    }
    let used_percent = w["usedPercent"]
        .as_f64()
        .filter(|p| p.is_finite() && *p >= 0.0)
        .ok_or_else(|| RpcError::Protocol(format!("{kind} window has no usedPercent")))?;
    if !w["resetsAt"].is_null() && time(&w["resetsAt"]).is_none() {
        return Err(RpcError::Protocol("invalid quota reset time".into()));
    }
    let kind = match w["windowDurationMins"].as_i64() {
        Some(300) => "5h",
        Some(10080) => "weekly",
        Some(_) => "other",
        None => kind,
    };
    Ok(Some(LimitWindow { kind: kind.into(), used_percent, resets_at: time(&w["resetsAt"]) }))
}

fn credit(c: &Value) -> Option<ResetCredit> {
    Some(ResetCredit {
        id: c["id"].as_str()?.into(),
        kind: c["resetType"].as_str().unwrap_or("").into(),
        granted_at: time(&c["grantedAt"]),
        expires_at: time(&c["expiresAt"]),
        status: c["status"].as_str().unwrap_or("").into(),
        source: crate::domain::CreditSource::Api,
    })
}

fn parse_limits(res: &Value) -> Result<AccountLimits, RpcError> {
    let by_id = &res["rateLimitsByLimitId"]["codex"];
    let snap = if by_id.is_null() { &res["rateLimits"] } else { by_id };
    if !snap.is_object() {
        return Err(RpcError::Protocol("no rate limit snapshot".into()));
    }
    let mut windows: Vec<_> = [window("5h", &snap["primary"])?, window("weekly", &snap["secondary"])?]
        .into_iter()
        .flatten()
        .collect();
    if let Some(buckets) = res["rateLimitsByLimitId"].as_object() {
        for (id, bucket) in buckets {
            if id == "codex" { continue; }
            let Some(model) = bucket["normalModelSlug"].as_str().and_then(crate::automation::settings::model_name) else { continue };
            for (kind, field) in [("5h", "primary"), ("weekly", "secondary")] {
                if let Some(mut window) = window(kind, &bucket[field])? {
                    window.kind = format!("{}:{model}", window.kind);
                    windows.push(window);
                }
            }
        }
    }
    let permission = match &res["ordinaryUsageAllowed"] {
        Value::Null => None,
        Value::Bool(allowed) => Some(*allowed),
        _ => return Err(RpcError::Protocol("invalid ordinary usage permission".into())),
    };
    let account_id = match &res["accountId"] {
        Value::Null => None,
        Value::String(id) if !id.is_empty() => Some(id.clone()),
        _ => return Err(RpcError::Protocol("invalid quota account association".into())),
    };
    let credits = res["rateLimitResetCredits"]["credits"]
        .as_array()
        .map_or_else(Vec::new, |a| a.iter().filter_map(credit).collect());
    Ok(AccountLimits {
        windows,
        usage_allowed: permission,
        credits,
        available_credit_count: res["rateLimitResetCredits"]["availableCount"].as_u64(),
        account_id,
    })
}

pub struct CodexProcess {
    child: Child,
    pub client: RpcClient,
}

fn on_path(name: &str, path: &OsStr, exts: &[String]) -> bool {
    std::env::split_paths(path).any(|dir| exts.iter().any(|e| dir.join(format!("{name}{e}")).is_file()))
}

pub const CODEX_NOT_FOUND: &str = "codex not found";

pub fn spawn_error_text(e: &io::Error) -> String {
    if e.kind() == io::ErrorKind::NotFound { CODEX_NOT_FOUND.into() } else { e.to_string() }
}

pub(crate) fn codex_on_path() -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        vec![String::new()]
    };
    on_path("codex", &path, &exts)
}

#[cfg(windows)]
pub(crate) fn kill_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .creation_flags(0x0800_0000)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(windows)]
static JOB: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
fn set_kill_on_close(job: windows_sys::Win32::Foundation::HANDLE, on: bool) -> io::Result<()> {
    use windows_sys::Win32::System::JobObjects::{
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    unsafe {
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        if on {
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        }
        let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        if SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const info).cast(), size) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(windows)]
pub fn kill_children_on_exit() -> io::Result<()> {
    use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        set_kill_on_close(job, true)?;
        if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
            return Err(io::Error::last_os_error());
        }
        JOB.store(job as usize, std::sync::atomic::Ordering::SeqCst);
    }
    Ok(())
}

#[cfg(windows)]
pub fn set_job_kill_on_close(on: bool) -> io::Result<()> {
    match JOB.load(std::sync::atomic::Ordering::SeqCst) {
        0 => Ok(()),
        h => set_kill_on_close(h as windows_sys::Win32::Foundation::HANDLE, on),
    }
}

#[cfg(not(windows))]
pub fn set_job_kill_on_close(_on: bool) -> io::Result<()> {
    Ok(())
}

impl Drop for CodexProcess {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        #[cfg(windows)]
        if let Some(pid) = self.child.id() {
            kill_tree(pid);
        }
        let _ = self.child.start_kill();
    }
}

impl CodexProcess {
    #[cfg(windows)]
    pub(crate) fn process_identity(&self) -> Option<(u32, u64)> {
        let pid = self.child.id()?;
        let started = super::session_contract::creation_time(self.child.raw_handle()?)?;
        Some((pid, started))
    }

    pub fn spawn(home: Option<&Path>) -> io::Result<CodexProcess> {
        if !codex_on_path() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "codex was not found on PATH"));
        }
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "codex", "app-server"]);
            c
        } else {
            let mut c = Command::new("codex");
            c.arg("app-server");
            c
        };
        if let Some(h) = home {
            cmd.env("CODEX_HOME", h);
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| io::Error::other("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| io::Error::other("no stdout"))?;
        Ok(CodexProcess { child, client: RpcClient::new(BufReader::new(stdout), stdin) })
    }

    pub async fn shutdown(mut self) {
        self.client.close().await;
        if tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await.is_ok() {
            return;
        }
        #[cfg(windows)]
        if let Some(pid) = self.child.id() {
            kill_tree(pid);
        }
        let _ = self.child.kill().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};

    type Server = (tokio::io::Lines<BufReader<ReadHalf<DuplexStream>>>, WriteHalf<DuplexStream>);

    fn pair(timeout: Duration) -> (RpcClient, Server) {
        let (c, s) = tokio::io::duplex(65536);
        let (cr, cw) = tokio::io::split(c);
        let (sr, sw) = tokio::io::split(s);
        (RpcClient::with_timeout(BufReader::new(cr), cw, timeout), (BufReader::new(sr).lines(), sw))
    }

    async fn reply(w: &mut WriteHalf<DuplexStream>, v: serde_json::Value) {
        w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }

    #[tokio::test]
    async fn parses_account_read() {
        let (client, (mut lines, mut w)) = pair(Duration::from_secs(5));
        tokio::spawn(async move {
            let req: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(req["method"], "account/read");
            reply(&mut w, json!({"id": req["id"], "result": {"account": {"email": "a@b.c", "planType": "team"}}})).await;
            let req: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            reply(&mut w, json!({"id": req["id"], "result": {"account": {"email": "a@b.c"}}})).await;
        });
        assert_eq!(client.account().await.unwrap(), Some(("a@b.c".into(), "team".into())));
        assert_eq!(client.account().await.unwrap(), Some(("a@b.c".into(), "?".into())));
    }

    #[tokio::test]
    async fn parses_limits_and_credits() {
        let (client, (mut lines, mut w)) = pair(Duration::from_secs(5));
        tokio::spawn(async move {
            let req: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(req["method"], "account/rateLimits/read");
            reply(&mut w, json!({"id": req["id"], "result": {
                "rateLimits": {"primary": {"usedPercent": 1}},
                "rateLimitsByLimitId": {"codex": {
                    "primary": {"usedPercent": 100, "resetsAt": 1795923840},
                    "secondary": {"usedPercent": 16}
                }},
                "ordinaryUsageAllowed": false,
                "rateLimitResetCredits": {"availableCount": 2, "credits": [
                    {"id": "c1", "resetType": "codexRateLimits", "grantedAt": 1, "expiresAt": 2, "status": "available"},
                    {"id": "c2", "resetType": "codexRateLimits", "grantedAt": 3, "expiresAt": null, "status": "available"}
                ]}
            }})).await;
        });
        let l = client.limits().await.unwrap();
        assert_eq!(l.windows.len(), 2);
        assert_eq!((l.windows[0].kind.as_str(), l.windows[0].used_percent, l.windows[0].resets_at), ("5h", 100.0, Some(1795923840)));
        assert_eq!((l.windows[1].kind.as_str(), l.windows[1].used_percent, l.windows[1].resets_at), ("weekly", 16.0, None));
        assert_eq!(l.usage_allowed, Some(false));
        assert_eq!(l.credits.len(), 2);
        assert_eq!(l.credits[0].kind, "codexRateLimits");
        assert_eq!(l.credits[1].expires_at, None);
    }

    #[tokio::test]
    async fn ignores_notifications_and_matches_ids() {
        let (client, (mut lines, mut w)) = pair(Duration::from_secs(5));
        tokio::spawn(async move {
            lines.next_line().await.unwrap().unwrap();
            lines.next_line().await.unwrap().unwrap();
            reply(&mut w, json!({"method": "x", "params": {}})).await;
            reply(&mut w, json!({"id": 2, "result": "two"})).await;
            reply(&mut w, json!({"id": 1, "result": "one"})).await;
        });
        let (a, b) = tokio::join!(client.request("a", json!({})), async {
            tokio::task::yield_now().await;
            client.request("b", json!({})).await
        });
        assert_eq!(a.unwrap(), json!("one"));
        assert_eq!(b.unwrap(), json!("two"));
    }

    #[tokio::test]
    async fn error_response_becomes_rpc_error() {
        let (client, (mut lines, mut w)) = pair(Duration::from_secs(5));
        tokio::spawn(async move {
            lines.next_line().await.unwrap().unwrap();
            reply(&mut w, json!({"id": 1, "error": {"message": "codex account authentication required"}})).await;
        });
        let e = client.request("account/read", json!({})).await.unwrap_err();
        assert_eq!(e, RpcError::Server("codex account authentication required".into()));
        assert_eq!(e.to_string(), "codex account authentication required");
    }

    #[tokio::test]
    async fn timeout_when_no_answer() {
        let (client, _server) = pair(Duration::from_secs(1));
        assert_eq!(client.request("x", json!({})).await.unwrap_err(), RpcError::Timeout);
    }

    #[tokio::test]
    async fn closed_when_server_goes_away() {
        let (client, server) = pair(Duration::from_secs(5));
        drop(server);
        assert_eq!(client.request("x", json!({})).await.unwrap_err(), RpcError::Closed);
        assert_eq!(client.request("y", json!({})).await.unwrap_err(), RpcError::Closed);
    }

    #[tokio::test]
    async fn initialize_sends_initialized_notification() {
        let (client, (mut lines, mut w)) = pair(Duration::from_secs(5));
        let srv = tokio::spawn(async move {
            let req: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(req["method"], "initialize");
            assert_eq!(req["params"]["clientInfo"]["name"], "brimoria");
            reply(&mut w, json!({"id": req["id"], "result": {}})).await;
            let note: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(note["method"], "initialized");
            assert!(note.get("id").is_none());
        });
        client.initialize().await.unwrap();
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn pending_map_empty_after_timeout() {
        let (client, _server) = pair(Duration::from_millis(100));
        assert_eq!(client.request("x", json!({})).await.unwrap_err(), RpcError::Timeout);
        assert!(client.pending.lock().unwrap().map.is_empty());
    }

    #[tokio::test]
    async fn cancelled_request_removes_pending_id() {
        let (client, _server) = pair(Duration::from_secs(5));
        let r = tokio::time::timeout(Duration::from_millis(100), client.request("x", json!({}))).await;
        assert!(r.is_err());
        assert!(client.pending.lock().unwrap().map.is_empty());
    }

    #[tokio::test]
    async fn bad_lines_are_skipped() {
        let (client, (mut lines, mut w)) = pair(Duration::from_secs(5));
        tokio::spawn(async move {
            lines.next_line().await.unwrap().unwrap();
            w.write_all(b"not json at all\n").await.unwrap();
            w.write_all(&[0xff, 0xfe, b'\n']).await.unwrap();
            reply(&mut w, json!({"id": "1", "result": "wrong"})).await;
            reply(&mut w, json!({"id": 1, "result": "right"})).await;
        });
        assert_eq!(client.request("x", json!({})).await.unwrap(), json!("right"));
    }

    #[tokio::test]
    async fn in_flight_request_gets_closed_on_reader_eof() {
        let (client, (mut lines, w)) = pair(Duration::from_secs(5));
        tokio::spawn(async move {
            lines.next_line().await.unwrap().unwrap();
            drop(w);
            drop(lines);
        });
        assert_eq!(client.request("x", json!({})).await.unwrap_err(), RpcError::Closed);
    }

    #[test]
    fn single_weekly_window_and_count_only_credit_preserve_unknown_permission() {
        for permission in [Value::Null, json!(true), json!(false)] {
            let limits = parse_limits(&json!({
                "accountId": "fixture-account",
                "ordinaryUsageAllowed": permission,
                "rateLimits": {"primary": {"usedPercent": 71, "windowDurationMins": 10080}, "secondary": null},
                "rateLimitResetCredits": {"availableCount": 2, "credits": null}
            })).unwrap();
            assert_eq!(limits.usage_allowed, permission.as_bool());
            assert_eq!(limits.account_id.as_deref(), Some("fixture-account"));
            assert_eq!(limits.windows.len(), 1);
            assert_eq!(limits.windows[0].kind, "weekly");
            assert_eq!(limits.available_credit_count, Some(2));
            assert!(limits.credits.is_empty());
        }
        assert_eq!(parse_limits(&json!({"rateLimits":{"primary":{"usedPercent":15}}})).unwrap().usage_allowed, None);
        for malformed in [json!(-1), json!("0"), Value::Null] {
            assert!(parse_limits(&json!({"rateLimits":{"primary":{"usedPercent":malformed}}})).is_err());
        }
    }

    #[tokio::test]
    async fn account_reply_distinguishes_signed_out_from_unsupported_and_malformed() {
        let (client, (mut lines, mut writer)) = pair(Duration::from_secs(5));
        let replies = [
            json!({"account":null,"requiresOpenaiAuth":true}),
            json!({"account":{"type":"apiKey"},"requiresOpenaiAuth":false}),
            json!({"requiresOpenaiAuth":true}),
        ];
        let server = tokio::spawn(async move {
            for result in replies {
                let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(request["method"], "account/read");
                reply(&mut writer, json!({"id":request["id"],"result":result})).await;
            }
        });
        assert_eq!(client.account().await.unwrap(), None);
        assert_eq!(client.account().await, Err(RpcError::UnsupportedIdentity));
        assert!(matches!(client.account().await, Err(RpcError::Protocol(_))));
        server.await.unwrap();
    }

    #[test]
    fn malformed_credit_is_dropped() {
        let l = parse_limits(&json!({
            "rateLimits": {"primary": {"usedPercent": 1}},
            "rateLimitResetCredits": {"credits": [{"resetType": "x"}, {"id": "ok"}]}
        }))
        .unwrap();
        assert_eq!(l.credits.len(), 1);
        assert_eq!(l.credits[0].id, "ok");
    }

    #[test]
    fn unrepresentable_times_are_rejected() {
        let far = json!(i64::MAX / 1000);
        assert!(parse_limits(&json!({"rateLimits":{"primary":{"usedPercent":1,"resetsAt":far}}})).is_err());
        let l = parse_limits(&json!({
            "rateLimits": {"primary": {"usedPercent": 1, "resetsAt": 1_800_000_000}},
            "rateLimitResetCredits": {"credits": [{"id": "far", "expiresAt": far, "grantedAt": -5}]}
        }))
        .unwrap();
        assert_eq!(l.windows[0].resets_at, Some(1_800_000_000));
        assert_eq!((l.credits[0].expires_at, l.credits[0].granted_at), (None, None));
    }

    #[test]
    fn path_resolver_finds_and_misses() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("codex.cmd"), "").unwrap();
        let path = std::env::join_paths([dir.path()]).unwrap();
        assert!(on_path("codex", &path, &[".exe".to_string(), ".cmd".to_string()]));
        assert!(!on_path("codex", &path, &[".exe".to_string()]));
        let empty = tempfile::tempdir().unwrap();
        assert!(!on_path("codex", &std::env::join_paths([empty.path()]).unwrap(), &[".cmd".to_string()]));
    }

    #[cfg(windows)]
    fn alive(pid: u32) -> bool {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        !String::from_utf8_lossy(&out.stdout).contains("No tasks")
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore]
    async fn live_drop_kills_process_tree() {
        let proc = CodexProcess::spawn(None).unwrap();
        proc.client.initialize().await.unwrap();
        let root = proc.child.id().unwrap();
        let script = format!(
            "$a=Get-CimInstance Win32_Process;$i=@({root});$k=0;while($k -lt $i.Count){{$i+=@($a|?{{$_.ParentProcessId -eq $i[$k]}}|%{{$_.ProcessId}});$k++}};$i -join ','"
        );
        let out = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &script]).output().unwrap();
        let pids: Vec<u32> = String::from_utf8_lossy(&out.stdout).trim().split(',').filter_map(|p| p.parse().ok()).collect();
        println!("tree size before drop: {}", pids.len());
        assert!(pids.len() >= 2);
        assert!(pids.iter().all(|p| alive(*p)));
        drop(proc);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(pids.iter().all(|p| !alive(*p)), "orphaned process left");
    }

    #[tokio::test]
    #[ignore]
    async fn live_account_read() {
        let proc = CodexProcess::spawn(None).unwrap();
        proc.client.initialize().await.unwrap();
        let acc = proc.client.account().await.unwrap();
        assert!(acc.is_some());
        proc.shutdown().await;
    }
}

#[cfg(all(test, windows))]
mod job_tests {
    use std::io::{BufRead, BufReader as StdBufReader};
    use std::process::{Command as StdCommand, Stdio};
    use std::time::{Duration, Instant};

    fn children_of(pid: u32) -> usize {
        let out = StdCommand::new("powershell")
            .args(["-NoProfile", "-Command", &format!("@(Get-CimInstance Win32_Process -Filter 'ParentProcessId={pid}').Count")])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
    }

    fn alive(pid: u32) -> bool {
        let out = StdCommand::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
    }

    #[test]
    #[ignore]
    fn job_helper() {
        if std::env::var_os("BRIMORIA_JOB_HELPER").is_none() {
            return;
        }
        super::kill_children_on_exit().unwrap();
        let c = StdCommand::new("cmd").args(["/C", "ping", "-n", "120", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap();
        println!("CHILD {}", c.id());
        std::thread::sleep(Duration::from_secs(120));
    }

    #[test]
    #[ignore]
    fn job_kills_child_tree_when_app_dies() {
        let mut h = StdCommand::new(std::env::current_exe().unwrap())
            .args(["--exact", "codex::rpc::job_tests::job_helper", "--ignored", "--nocapture"])
            .env("BRIMORIA_JOB_HELPER", "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = StdBufReader::new(h.stdout.take().unwrap());
        let pid: u32 = out.lines().map_while(Result::ok).find_map(|l| l.strip_prefix("CHILD ").map(|p| p.trim().parse().unwrap())).unwrap();
        let t = Instant::now();
        while children_of(pid) == 0 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let before = (alive(pid), children_of(pid));
        h.kill().unwrap();
        h.wait().unwrap();
        let t = Instant::now();
        while (alive(pid) || children_of(pid) > 0) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let after = (alive(pid), children_of(pid));
        println!("before kill: cmd alive={} ping children={}; after kill: cmd alive={} ping children={}", before.0, before.1, after.0, after.1);
        assert_eq!(before, (true, 1));
        assert_eq!(after, (false, 0));
    }
}
