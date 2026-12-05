use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::UNIX_EPOCH,
};

use memchr::{memchr, memmem};
use serde::Deserialize;

use super::{Bucket, FileState, KEEP_DAYS, Shared, Tokens, save};
use crate::domain::Service;

const CHUNK: usize = 1 << 20;
const MAX_LINE: usize = 32 << 20;
const SAVE_EVERY: usize = 500;
const SAVE_AFTER: u64 = 300;
const CHECK_BYTES: u64 = 64;
const HEAD_BYTES: u64 = 4096;

#[derive(Clone, Default)]
pub(crate) struct Roots {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
}

#[derive(Default)]
pub(crate) struct Projects(HashMap<String, String>);

impl Projects {
    fn of(&mut self, cwd: &str) -> String {
        self.0
            .entry(cwd.to_owned())
            .or_insert_with(|| resolve(cwd))
            .clone()
    }
}

fn normal(path: &str) -> String {
    if cfg!(windows) {
        path.replace('/', "\\")
    } else {
        path.to_owned()
    }
}

fn resolve(cwd: &str) -> String {
    let mut dir = Path::new(cwd);
    loop {
        let git = dir.join(".git");
        match fs::symlink_metadata(&git) {
            Ok(meta) if meta.is_file() => {
                return main_repo(&git, dir).map_or_else(|| normal(cwd), |root| normal(&root));
            }
            Ok(_) => break,
            Err(_) => {}
        }
        match dir.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => dir = parent,
            _ => break,
        }
    }
    normal(cwd)
}

fn main_repo(git: &Path, dir: &Path) -> Option<String> {
    let text = fs::read_to_string(git).ok()?;
    let target = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?.trim();
    let target = Path::new(target);
    let target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        dir.join(target)
    };
    let worktrees = target.parent()?;
    if worktrees.file_name()? != "worktrees" {
        return None;
    }
    let dot_git = worktrees.parent()?;
    if dot_git.file_name()? != ".git" {
        return None;
    }
    Some(dot_git.parent()?.to_string_lossy().into_owned())
}

struct Found {
    path: PathBuf,
    service: Service,
    size: u64,
    mtime: i64,
}

fn discover(roots: &Roots, cutoff: i64) -> Vec<Found> {
    let mut out = Vec::new();
    for (root, service) in [(&roots.claude, Service::Claude), (&roots.codex, Service::Codex)] {
        let Some(root) = root else { continue };
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else { continue };
                let path = entry.path();
                if kind.is_dir() {
                    stack.push(path);
                } else if kind.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
                    let Ok(meta) = entry.metadata() else { continue };
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_millis() as i64);
                    if mtime / 1000 >= cutoff {
                        out.push(Found {
                            path,
                            service,
                            size: meta.len(),
                            mtime,
                        });
                    }
                }
            }
        }
    }
    out
}

pub(crate) fn pass(shared: &Shared, now: i64, projects: &mut Projects, force_save: bool) {
    let cutoff = now - KEEP_DAYS * 86_400;
    let found = discover(&shared.roots, cutoff);
    let todo: Vec<&Found> = {
        let mut index = shared.index.lock().unwrap();
        let live: std::collections::HashSet<String> = found
            .iter()
            .map(|f| f.path.to_string_lossy().into_owned())
            .collect();
        let before = index.files.len();
        index.files.retain(|path, _| live.contains(path));
        if index.files.len() != before {
            shared.dirty.store(true, Ordering::SeqCst);
        }
        found
            .iter()
            .filter(|f| {
                index
                    .files
                    .get(f.path.to_string_lossy().as_ref())
                    .is_none_or(|s| s.size != f.size || s.mtime != f.mtime)
            })
            .collect()
    };
    if todo.is_empty() {
        if shared.dirty.load(Ordering::SeqCst) && (force_save || due(shared, now)) {
            save(shared);
        }
        let mut progress = shared.progress.lock().unwrap();
        progress.running = false;
        progress.indexed = true;
        return;
    }
    shared.bytes.store(0, Ordering::Relaxed);
    shared.done.store(0, Ordering::Relaxed);
    {
        let mut progress = shared.progress.lock().unwrap();
        progress.running = true;
        progress.total = todo.len();
        progress.done = 0;
        progress.bytes = 0;
    }
    for (n, file) in todo.iter().enumerate() {
        if shared.stopped.load(Ordering::SeqCst) {
            break;
        }
        let key = file.path.to_string_lossy().into_owned();
        let old = shared.index.lock().unwrap().files.get(&key).cloned();
        if let Ok((state, read)) = process(file, old, projects, now, &shared.stopped) {
            shared.index.lock().unwrap().files.insert(key, state);
            shared.dirty.store(true, Ordering::SeqCst);
            shared.bytes.fetch_add(read, Ordering::Relaxed);
        }
        shared.done.fetch_add(1, Ordering::Relaxed);
        let mut progress = shared.progress.lock().unwrap();
        progress.done = shared.done.load(Ordering::Relaxed);
        progress.bytes = shared.bytes.load(Ordering::Relaxed);
        drop(progress);
        if (n + 1) % SAVE_EVERY == 0 {
            save(shared);
        }
    }
    if shared.stopped.load(Ordering::SeqCst) {
        return;
    }
    if force_save || todo.len() >= SAVE_EVERY || due(shared, now) {
        save(shared);
    }
    let mut progress = shared.progress.lock().unwrap();
    progress.running = false;
    progress.indexed = true;
}

fn due(shared: &Shared, now: i64) -> bool {
    (now.max(0) as u64).saturating_sub(shared.saved_at.load(Ordering::Relaxed)) >= SAVE_AFTER
}

fn process(
    file: &Found,
    old: Option<FileState>,
    projects: &mut Projects,
    now: i64,
    stop: &AtomicBool,
) -> io::Result<(FileState, u64)> {
    let mut handle = fs::File::open(&file.path)?;
    let mut state = match old {
        Some(s)
            if file.size > s.size
                && file.mtime >= s.mtime
                && checkpoint(&mut handle, s.offset)? == s.check
                && head(&mut handle, s.offset)? == s.head =>
        {
            s
        }
        _ => FileState::fresh(file.service),
    };
    handle.seek(SeekFrom::Start(state.offset))?;
    let start = state.offset;
    let end = read_lines(&mut handle, start, stop, |line| match file.service {
        Service::Claude => claude_line(&mut state, line, projects),
        Service::Codex => codex_line(&mut state, line, projects),
    })?;
    state.offset = end;
    state.check = checkpoint(&mut handle, end)?;
    state.head = head(&mut handle, end)?;
    state.size = file.size;
    state.mtime = file.mtime;
    let first = now / 60 - KEEP_DAYS * 24 * 60;
    state.buckets.retain(|b, _| b.minute >= first);
    Ok((state, end - start))
}

fn checkpoint(file: &mut fs::File, offset: u64) -> io::Result<u64> {
    hash_range(file, offset.saturating_sub(CHECK_BYTES), offset)
}

fn head(file: &mut fs::File, offset: u64) -> io::Result<u64> {
    hash_range(file, 0, offset.min(HEAD_BYTES))
}

fn hash_range(file: &mut fs::File, from: u64, to: u64) -> io::Result<u64> {
    let mut bytes = vec![0u8; (to - from) as usize];
    file.seek(SeekFrom::Start(from))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)))
}

fn read_lines(
    file: &mut fs::File,
    start: u64,
    stop: &AtomicBool,
    mut each: impl FnMut(&[u8]),
) -> io::Result<u64> {
    let mut buf = vec![0u8; CHUNK];
    let mut carry: Vec<u8> = Vec::new();
    let mut skipping = false;
    let mut consumed = start;
    let mut base = start;
    loop {
        if stop.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(consumed);
        }
        let mut from = 0;
        while let Some(i) = memchr(b'\n', &buf[from..n]) {
            let stop = from + i;
            if skipping {
                skipping = false;
            } else if carry.is_empty() {
                each(&buf[from..stop]);
            } else {
                if carry.len() + (stop - from) <= MAX_LINE {
                    carry.extend_from_slice(&buf[from..stop]);
                    each(&carry);
                }
                carry.clear();
            }
            consumed = base + stop as u64 + 1;
            from = stop + 1;
        }
        if !skipping {
            if carry.len() + (n - from) > MAX_LINE {
                skipping = true;
                carry.clear();
            } else {
                carry.extend_from_slice(&buf[from..n]);
            }
        }
        base += n as u64;
    }
}

fn fnv(parts: &[&str]) -> u64 {
    parts
        .iter()
        .flat_map(|p| p.bytes().chain([b'|']))
        .fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
}

fn minute_of(timestamp: Option<&str>) -> Option<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(timestamp?).ok()?;
    Some(at.timestamp().div_euclid(60))
}

static USAGE: LazyLock<memmem::Finder<'static>> =
    LazyLock::new(|| memmem::Finder::new(b"\"usage\""));
static COUNT: LazyLock<memmem::Finder<'static>> =
    LazyLock::new(|| memmem::Finder::new(b"\"token_count\""));
static META: LazyLock<memmem::Finder<'static>> =
    LazyLock::new(|| memmem::Finder::new(b"\"session_meta\""));
static TURN: LazyLock<memmem::Finder<'static>> =
    LazyLock::new(|| memmem::Finder::new(b"\"turn_context\""));

#[derive(Deserialize)]
struct ClaudeLine {
    timestamp: Option<String>,
    cwd: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    id: Option<String>,
    model: Option<String>,
    usage: Option<ClaudeUsage>,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

fn claude_line(state: &mut FileState, line: &[u8], projects: &mut Projects) {
    if USAGE.find(line).is_none() {
        return;
    }
    let Ok(parsed) = serde_json::from_slice::<ClaudeLine>(line) else { return };
    let Some(message) = parsed.message else { return };
    let Some(usage) = message.usage else { return };
    if let Some(cwd) = parsed.cwd.filter(|c| !c.is_empty()) {
        state.cwd = cwd;
    }
    if let Some(id) = &message.id {
        let request = parsed.request_id.as_deref().unwrap_or("");
        if !state.ids.insert(fnv(&[id, request])) {
            return;
        }
    }
    let Some(minute) = minute_of(parsed.timestamp.as_deref()) else { return };
    let tokens = Tokens {
        input: usage.input_tokens.unwrap_or(0),
        cache_write: usage.cache_creation_input_tokens.unwrap_or(0),
        cache_read: usage.cache_read_input_tokens.unwrap_or(0),
        output: usage.output_tokens.unwrap_or(0),
        reasoning: 0,
    };
    let project = projects.of(&state.cwd);
    state
        .buckets
        .entry(Bucket {
            minute,
            account: String::new(),
            project,
            model: message.model.unwrap_or_default(),
        })
        .or_default()
        .add(&tokens);
}

#[derive(Deserialize)]
struct CodexLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    payload: Option<CodexPayload>,
}

#[derive(Deserialize)]
struct CodexPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    creator_account_id: Option<String>,
    creator_user_id: Option<String>,
    info: Option<CodexInfo>,
}

#[derive(Deserialize)]
struct CodexInfo {
    last_token_usage: Option<CodexUsage>,
    total_token_usage: Option<CodexUsage>,
}

#[derive(Deserialize)]
struct CodexUsage {
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    cache_write_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    reasoning_output_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

fn codex_line(state: &mut FileState, line: &[u8], projects: &mut Projects) {
    let counting = COUNT.find(line).is_some();
    if !counting && META.find(line).is_none() && TURN.find(line).is_none() {
        return;
    }
    let Ok(parsed) = serde_json::from_slice::<CodexLine>(line) else { return };
    let Some(payload) = parsed.payload else { return };
    let kind = match parsed.kind.as_deref() {
        Some("event_msg") => payload.kind.as_deref(),
        other => other,
    };
    match kind {
        Some("session_meta") => {
            if let Some(cwd) = payload.cwd {
                state.cwd = cwd;
            }
            state.account = payload.creator_account_id.unwrap_or_default();
            state.user = payload.creator_user_id.unwrap_or_default();
        }
        Some("turn_context") => {
            if let Some(model) = payload.model {
                state.model = model;
            }
            if let Some(cwd) = payload.cwd {
                state.cwd = cwd;
            }
        }
        Some("token_count") => {
            let Some(info) = payload.info else { return };
            let Some(last) = info.last_token_usage else { return };
            if let Some(total) = info.total_token_usage.and_then(|t| t.total_tokens) {
                if total > 0 && total == state.last_total {
                    return;
                }
                state.last_total = total;
            }
            let Some(minute) = minute_of(parsed.timestamp.as_deref()) else { return };
            let cached = last.cached_input_tokens.unwrap_or(0);
            let reasoning = last.reasoning_output_tokens.unwrap_or(0);
            let tokens = Tokens {
                input: last.input_tokens.unwrap_or(0).saturating_sub(cached),
                cache_write: last.cache_write_input_tokens.unwrap_or(0),
                cache_read: cached,
                output: last.output_tokens.unwrap_or(0).saturating_sub(reasoning),
                reasoning,
            };
            let project = projects.of(&state.cwd);
            state
                .buckets
                .entry(Bucket {
                    minute,
                    account: format!("{}|{}", state.account, state.user),
                    project,
                    model: state.model.clone(),
                })
                .or_default()
                .add(&tokens);
        }
        _ => {}
    }
}
