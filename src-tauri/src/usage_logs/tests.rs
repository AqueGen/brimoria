use std::{fs, io::Write, path::{Path, PathBuf}, time::{Duration, SystemTime}};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::poller::unix_now;

const MARKER: &str = "SECRET_BODY_MARKER_7431";

struct Fx {
    dir: TempDir,
    logs: UsageLogs,
}

impl Fx {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let roots = Roots {
            claude: Some(dir.path().join("claude").join("projects")),
            codex: Some(dir.path().join("codex").join("sessions")),
        };
        let logs = UsageLogs::manual(Index::default(), roots, Some(dir.path().join("index.json")));
        Fx { dir, logs }
    }

    fn claude(&self, rel: &str) -> PathBuf {
        let path = self.dir.path().join("claude").join("projects").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    }

    fn codex(&self, rel: &str) -> PathBuf {
        let path = self.dir.path().join("codex").join("sessions").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    }

    fn query(&self, service: Service, attribution: &Attribution) -> Value {
        self.query_with(service, attribution, None, None)
    }

    fn query_with(
        &self,
        service: Service,
        attribution: &Attribution,
        accounts: Option<Vec<String>>,
        project: Option<String>,
    ) -> Value {
        self.logs.scan_once();
        let usage = self.logs.shared().answer(
            attribution,
            &UsageQuery {
                range: Range::Week,
                accounts,
                project,
            },
            service,
        );
        serde_json::to_value(usage).unwrap()
    }
}

fn hour_start(hours_ago: i64) -> i64 {
    (unix_now() / 3600 - hours_ago) * 3600
}

fn iso(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0).unwrap().to_rfc3339()
}

fn claude_line(id: &str, request: &str, at: i64, cwd: &str, usage: [u64; 4]) -> String {
    json!({
        "type": "assistant",
        "timestamp": iso(at),
        "cwd": cwd,
        "sessionId": "s1",
        "requestId": request,
        "message": {
            "id": id,
            "model": "claude-test",
            "content": [{"type": "text", "text": MARKER}],
            "usage": {
                "input_tokens": usage[0],
                "cache_creation_input_tokens": usage[1],
                "cache_read_input_tokens": usage[2],
                "output_tokens": usage[3],
            },
        },
    })
    .to_string()
}

fn write(path: &Path, lines: &[String]) {
    let mut text = lines.join("\n");
    text.push('\n');
    fs::write(path, text).unwrap();
}

fn append(path: &Path, text: &str) {
    fs::OpenOptions::new().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

fn sole(account: &str) -> Attribution {
    Attribution {
        timeline: Timeline {
            first: Some(0),
            switches: vec![(0, None, Some(account.into()))],
            gaps: vec![],
        },
        slots: vec![],
    }
}

fn total(usage: &Value, account: &str) -> u64 {
    usage["totals"][account]["total"].as_u64().unwrap_or(0)
}

fn s(text: &str) -> Option<String> {
    Some(text.into())
}

#[test]
fn repeated_message_and_request_pair_is_counted_once() {
    let fx = Fx::new();
    let at = hour_start(2);
    let same = claude_line("m1", "r1", at, "/work/app", [10, 0, 0, 5]);
    write(
        &fx.claude("p/s1.jsonl"),
        &[same.clone(), same.clone(), same, claude_line("m2", "r2", at, "/work/app", [1, 0, 0, 1])],
    );
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 17);
}

#[test]
fn subagent_files_count_and_other_files_are_skipped() {
    let fx = Fx::new();
    let at = hour_start(2);
    write(&fx.claude("p/s1/subagents/agent-1.jsonl"), &[claude_line("m1", "r1", at, "/w/a", [4, 0, 0, 4])]);
    write(&fx.claude("p/notes.txt"), &[claude_line("m2", "r2", at, "/w/a", [100, 0, 0, 100])]);
    write(&fx.claude("p/s1.json"), &[claude_line("m3", "r3", at, "/w/a", [100, 0, 0, 100])]);
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 8);
}

#[test]
fn resume_reads_only_appended_lines() {
    let fx = Fx::new();
    let at = hour_start(2);
    let path = fx.claude("p/s1.jsonl");
    write(&path, &[claude_line("m1", "r1", at, "/w/a", [10, 0, 0, 0])]);
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 10);
    let added = format!("{}\n", claude_line("m2", "r2", at, "/w/a", [5, 0, 0, 0]));
    append(&path, &added);
    let usage = fx.query(Service::Claude, &sole("a"));
    assert_eq!(total(&usage, "a"), 15);
    assert_eq!(usage["progress"]["bytes"].as_u64().unwrap(), added.len() as u64);
}

#[test]
fn partial_last_line_waits_for_its_newline() {
    let fx = Fx::new();
    let at = hour_start(2);
    let path = fx.claude("p/s1.jsonl");
    let first = claude_line("m1", "r1", at, "/w/a", [10, 0, 0, 0]);
    let second = claude_line("m2", "r2", at, "/w/a", [5, 0, 0, 0]);
    let (head, tail) = second.split_at(second.len() / 2);
    fs::write(&path, format!("{first}\n{head}")).unwrap();
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 10);
    append(&path, &format!("{tail}\n"));
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 15);
}

#[test]
fn shrunk_file_is_read_again_without_double_counting() {
    let fx = Fx::new();
    let at = hour_start(2);
    let path = fx.claude("p/s1.jsonl");
    write(
        &path,
        &[
            claude_line("m1", "r1", at, "/w/a", [10, 0, 0, 0]),
            claude_line("m2", "r2", at, "/w/a", [10, 0, 0, 0]),
            claude_line("m3", "r3", at, "/w/a", [10, 0, 0, 0]),
        ],
    );
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 30);
    write(&path, &[claude_line("m1", "r1", at, "/w/a", [7, 0, 0, 0])]);
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 7);
}

#[test]
fn files_older_than_31_days_are_ignored() {
    let fx = Fx::new();
    let path = fx.claude("p/old.jsonl");
    write(&path, &[claude_line("m1", "r1", hour_start(2), "/w/a", [10, 0, 0, 0])]);
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(40 * 86_400))
        .unwrap();
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 0);
}

#[test]
fn claude_lines_follow_the_switch_timeline() {
    let fx = Fx::new();
    let base = hour_start(20);
    let hour = |n: i64| base + n * 3600;
    let path = fx.claude("p/s1.jsonl");
    write(
        &path,
        &[
            claude_line("m0", "r0", hour(0), "/w/a", [1, 0, 0, 0]),
            claude_line("m1", "r1", hour(1), "/w/a", [10, 0, 0, 0]),
            claude_line("m2", "r2", hour(3), "/w/a", [100, 0, 0, 0]),
            claude_line("m3", "r3", hour(5), "/w/a", [1000, 0, 0, 0]),
        ],
    );
    let attribution = Attribution {
        timeline: Timeline {
            first: Some(hour(1)),
            switches: vec![
                (hour(3), s("a"), s("b")),
                (hour(5), s("b"), s("a")),
            ],
            gaps: vec![],
        },
        slots: vec![],
    };
    let usage = fx.query(Service::Claude, &attribution);
    assert_eq!(total(&usage, "untracked"), 1);
    assert_eq!(total(&usage, "a"), 10 + 1000);
    assert_eq!(total(&usage, "b"), 100);
    let none = Attribution {
        timeline: Timeline::default(),
        slots: vec![],
    };
    assert_eq!(total(&fx.query(Service::Claude, &none), "untracked"), 1111);
    let gap_before_first = Attribution {
        timeline: Timeline { first: Some(hour(1)), switches: vec![], gaps: vec![(hour(0) - 60, hour(0) + 60)] },
        slots: vec![],
    };
    let usage = fx.query(Service::Claude, &gap_before_first);
    assert_eq!(total(&usage, "untracked"), 0);
    assert_eq!(total(&usage, "unknown"), 1111);
}

fn codex_session(fx: &Fx, name: &str, workspace: &str, at: i64) {
    codex_session_for(fx, name, workspace, "u1", at);
}

fn codex_session_for(fx: &Fx, name: &str, workspace: &str, user: &str, at: i64) {
    let meta = json!({"timestamp": iso(at), "type": "session_meta",
        "payload": {"cwd": "/w/codex", "creator_account_id": workspace, "creator_user_id": user, "text": MARKER}});
    let count = |last: Value, total: u64| json!({"timestamp": iso(at), "type": "event_msg",
        "payload": {"type": "token_count", "info": {"last_token_usage": last, "total_token_usage": {"total_tokens": total}}}});
    let usage = json!({"input_tokens": 100, "cached_input_tokens": 40, "cache_write_input_tokens": 0,
        "output_tokens": 30, "reasoning_output_tokens": 10, "total_tokens": 130});
    let empty = json!({"timestamp": iso(at), "type": "event_msg", "payload": {"type": "token_count", "info": null}});
    write(
        &fx.codex(&format!("2026/12/04/{name}.jsonl")),
        &[
            meta.to_string(),
            empty.to_string(),
            count(usage.clone(), 130).to_string(),
            count(usage, 130).to_string(),
        ],
    );
}

fn slots(items: &[(&str, &str)]) -> Vec<Slot> {
    items
        .iter()
        .map(|(id, workspace)| Slot {
            id: (*id).into(),
            workspace: s(workspace),
            user: s("u1"),
        })
        .collect()
}

#[test]
fn codex_sessions_match_one_slot_shared_workspace_or_other() {
    let fx = Fx::new();
    let at = hour_start(4);
    codex_session(&fx, "one", "ws-one", at);
    let single = Attribution {
        timeline: Timeline::default(),
        slots: slots(&[("s1", "ws-one"), ("s2", "ws-two")]),
    };
    let usage = fx.query(Service::Codex, &single);
    assert_eq!(total(&usage, "s1"), 60 + 20 + 10);
    assert_eq!(usage["totals"]["s1"]["cacheRead"], 40);
    assert_eq!(usage["totals"]["s1"]["reasoning"], 10);

    let shared = Attribution {
        timeline: Timeline {
            first: Some(0),
            switches: vec![(at - 3600, None, s("s2")), (at - 1800, s("s2"), s("s3"))],
            gaps: vec![],
        },
        slots: slots(&[("s1", "ws-one"), ("s2", "ws-one"), ("s3", "ws-other")]),
    };
    let usage = fx.query(Service::Codex, &shared);
    assert_eq!(total(&usage, "s2"), 90);

    let unknown = Attribution {
        timeline: Timeline::default(),
        slots: slots(&[("s1", "ws-one"), ("s2", "ws-one")]),
    };
    assert_eq!(total(&fx.query(Service::Codex, &unknown), "unknown"), 90);

    let other = Attribution {
        timeline: Timeline::default(),
        slots: slots(&[("s1", "ws-none")]),
    };
    assert_eq!(total(&fx.query(Service::Codex, &other), "other"), 90);
}

#[test]
fn worktree_counts_for_its_main_repository() {
    let fx = Fx::new();
    let main = fx.dir.path().join("main");
    let worktree_git = main.join(".git").join("worktrees").join("wt1");
    fs::create_dir_all(&worktree_git).unwrap();
    let wt = fx.dir.path().join("wt");
    fs::create_dir_all(wt.join("src")).unwrap();
    fs::write(wt.join(".git"), format!("gitdir: {}\n", worktree_git.display())).unwrap();
    let plain = fx.dir.path().join("plain");
    fs::create_dir_all(plain.join(".git")).unwrap();
    let at = hour_start(2);
    let cwd = |p: &Path| p.to_string_lossy().into_owned();
    write(
        &fx.claude("p/s1.jsonl"),
        &[
            claude_line("m1", "r1", at, &cwd(&wt.join("src")), [10, 0, 0, 0]),
            claude_line("m2", "r2", at, &cwd(&main), [5, 0, 0, 0]),
            claude_line("m3", "r3", at, &cwd(&plain), [1, 0, 0, 0]),
        ],
    );
    let usage = fx.query(Service::Claude, &sole("a"));
    let projects = usage["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[0]["path"], cwd(&main));
    assert_eq!(projects[0]["total"], 15);
    assert_eq!(projects[0]["label"], "main");
    assert_eq!(projects[1]["path"], cwd(&plain));
    let filtered = fx.query_with(Service::Claude, &sole("a"), None, Some(cwd(&main)));
    assert_eq!(total(&filtered, "a"), 15);
}

#[test]
fn index_file_holds_no_message_text() {
    let fx = Fx::new();
    let at = hour_start(2);
    write(&fx.claude("p/s1.jsonl"), &[claude_line("m1", "r1", at, "/w/a", [10, 0, 0, 0])]);
    codex_session(&fx, "x", "ws", at);
    fx.logs.scan_once();
    let saved = fs::read_to_string(fx.dir.path().join("index.json")).unwrap();
    assert!(saved.contains("claude-test"));
    assert!(!saved.contains(MARKER));
}

#[test]
fn missing_folder_is_reported() {
    let fx = Fx::new();
    let usage = fx.query(Service::Claude, &sole("a"));
    assert_eq!(usage["folderFound"], false);
    fs::create_dir_all(fx.claude("p/x.jsonl").parent().unwrap()).unwrap();
    assert_eq!(fx.query(Service::Claude, &sole("a"))["folderFound"], true);
}

#[test]
#[ignore]
fn throughput_on_200_mb_of_claude_logs() {
    let dir = std::env::current_dir().unwrap().join("..").join("node_modules/.cache/brimoria-tmp/usage-perf");
    let _ = fs::remove_dir_all(&dir);
    let projects = dir.join("claude").join("projects");
    fs::create_dir_all(projects.join("p")).unwrap();
    let at = hour_start(3);
    let filler = "x".repeat(24_000);
    let noise = json!({"type": "user", "timestamp": iso(at), "message": {"content": filler}}).to_string();
    let mut written = 0usize;
    let mut n = 0;
    while written < 200 << 20 {
        let mut file = std::io::BufWriter::new(fs::File::create(projects.join("p").join(format!("{n}.jsonl"))).unwrap());
        for k in 0..400 {
            let line = if k % 4 == 0 {
                claude_line(&format!("m{n}-{k}"), &format!("r{n}-{k}"), at, "/w/app", [10, 20, 30, 40])
            } else {
                noise.clone()
            };
            writeln!(file, "{line}").unwrap();
            written += line.len() + 1;
        }
        n += 1;
    }
    let logs = UsageLogs::manual(
        Index::default(),
        Roots { claude: Some(projects), codex: None },
        Some(dir.join("index.json")),
    );
    let started = std::time::Instant::now();
    logs.scan_once();
    let first = started.elapsed();
    let started = std::time::Instant::now();
    logs.scan_once();
    let again = started.elapsed();
    let mb = written as f64 / (1 << 20) as f64;
    println!("{mb:.0} MB in {first:?}: {:.0} MB/s; refresh {again:?}", mb / first.as_secs_f64());
    let _ = fs::remove_dir_all(&dir);
    assert!(again < Duration::from_millis(200));
    assert!(mb / first.as_secs_f64() >= 150.0);
}

fn touch(path: &Path, at: SystemTime) {
    fs::OpenOptions::new().write(true).open(path).unwrap().set_modified(at).unwrap();
}

#[test]
fn mid_hour_switch_splits_the_hour() {
    let fx = Fx::new();
    let base = hour_start(5);
    write(
        &fx.claude("p/s1.jsonl"),
        &[
            claude_line("m1", "r1", base + 600, "/w/a", [10, 0, 0, 0]),
            claude_line("m2", "r2", base + 2400, "/w/a", [5, 0, 0, 0]),
        ],
    );
    let attribution = Attribution {
        timeline: Timeline {
            first: Some(base - 60),
            switches: vec![(base - 60, None, s("a")), (base + 1800, s("a"), s("b"))],
            gaps: vec![],
        },
        slots: vec![],
    };
    let usage = fx.query(Service::Claude, &attribution);
    assert_eq!(total(&usage, "a"), 10);
    assert_eq!(total(&usage, "b"), 5);
}

#[test]
fn journal_interruption_after_a_switch_is_unknown() {
    let fx = Fx::new();
    let base = hour_start(10);
    write(
        &fx.claude("p/s1.jsonl"),
        &[
            claude_line("m1", "r1", base + 3600, "/w/a", [10, 0, 0, 0]),
            claude_line("m2", "r2", base + 3 * 3600, "/w/a", [5, 0, 0, 0]),
        ],
    );
    let attribution = Attribution {
        timeline: Timeline {
            first: Some(base),
            switches: vec![(base, None, s("a"))],
            gaps: vec![(base + 1800, base + 2 * 3600)],
        },
        slots: vec![],
    };
    let usage = fx.query(Service::Claude, &attribution);
    assert_eq!(total(&usage, "unknown"), 10);
    assert_eq!(total(&usage, "a"), 5);
}

#[test]
fn codex_users_sharing_a_workspace_are_kept_apart() {
    let fx = Fx::new();
    let at = hour_start(4);
    codex_session_for(&fx, "one", "ws", "user-1", at);
    codex_session_for(&fx, "two", "ws", "user-2", at);
    codex_session_for(&fx, "three", "ws", "user-3", at);
    let slot = |id: &str, user: &str| Slot { id: id.into(), workspace: s("ws"), user: s(user) };
    let attribution = Attribution {
        timeline: Timeline::default(),
        slots: vec![slot("s1", "user-1"), slot("s2", "user-2")],
    };
    let usage = fx.query(Service::Codex, &attribution);
    assert_eq!(total(&usage, "s1"), 90);
    assert_eq!(total(&usage, "s2"), 90);
    assert_eq!(total(&usage, "other"), 90);
}

#[test]
fn same_length_rewrite_is_read_again() {
    let fx = Fx::new();
    let at = hour_start(2);
    let path = fx.claude("p/s1.jsonl");
    write(&path, &[claude_line("m1", "r1", at, "/w/a", [10, 0, 0, 0])]);
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 10);
    write(&path, &[claude_line("m9", "r9", at, "/w/a", [70, 0, 0, 0])]);
    touch(&path, SystemTime::now() + Duration::from_secs(5));
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 70);
}

#[test]
fn truncate_and_regrow_past_the_offset_is_read_again() {
    let fx = Fx::new();
    let at = hour_start(2);
    let path = fx.claude("p/s1.jsonl");
    write(&path, &[claude_line("m1", "r1", at, "/w/a", [10, 0, 0, 0])]);
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 10);
    write(
        &path,
        &[
            claude_line("n1", "q1", at, "/w/a", [1, 0, 0, 0]),
            claude_line("n2", "q2", at, "/w/a", [2, 0, 0, 0]),
        ],
    );
    touch(&path, SystemTime::now() + Duration::from_secs(5));
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 3);
}

#[test]
fn old_session_appending_a_seen_response_is_not_counted_again() {
    let fx = Fx::new();
    let at = hour_start(2);
    let path = fx.claude("p/s1.jsonl");
    let line = claude_line("m1", "r1", at, "/w/a", [10, 0, 0, 0]);
    write(&path, std::slice::from_ref(&line));
    touch(&path, SystemTime::now() - Duration::from_secs(3 * 86_400));
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 10);
    append(&path, &format!("{line}\n"));
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 10);
}

#[test]
fn closed_logs_never_write_the_index_again() {
    let fx = Fx::new();
    write(&fx.claude("p/s1.jsonl"), &[claude_line("m1", "r1", hour_start(2), "/w/a", [1, 0, 0, 0])]);
    fx.logs.close();
    fx.logs.scan_once();
    assert!(!fx.dir.path().join("index.json").exists());
}

#[test]
fn codex_needs_both_ids_to_match() {
    let fx = Fx::new();
    let at = hour_start(4);
    codex_session_for(&fx, "one", "ws", "user-1", at);
    codex_session_for(&fx, "two", "ws", "", at);
    let attribution = Attribution {
        timeline: Timeline::default(),
        slots: vec![
            Slot { id: "known".into(), workspace: s("ws"), user: s("user-1") },
            Slot { id: "blank".into(), workspace: s("ws"), user: None },
        ],
    };
    let usage = fx.query(Service::Codex, &attribution);
    assert_eq!(total(&usage, "known"), 90);
    assert_eq!(total(&usage, "blank"), 0);
    assert_eq!(total(&usage, "other"), 90);
    let strict = Attribution {
        timeline: Timeline::default(),
        slots: vec![Slot { id: "blank".into(), workspace: s("ws"), user: None }],
    };
    let usage = fx.query(Service::Codex, &strict);
    assert_eq!(total(&usage, "blank"), 0);
    assert_eq!(total(&usage, "other"), 180);
}

#[test]
fn rewritten_first_row_with_same_tail_is_read_again() {
    let fx = Fx::new();
    let at = hour_start(2);
    let path = fx.claude("p/s1.jsonl");
    let last = claude_line("m2", "r2", at, "/w/a", [5, 0, 0, 0]);
    write(&path, &[claude_line("m1", "r1", at, "/w/a", [10, 0, 0, 0]), last.clone()]);
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 15);
    write(&path, &[claude_line("m1", "r1", at, "/w/a", [70, 0, 0, 0]), last, claude_line("m3", "r3", at, "/w/a", [1, 0, 0, 0])]);
    touch(&path, SystemTime::now() + Duration::from_secs(5));
    assert_eq!(total(&fx.query(Service::Claude, &sole("a")), "a"), 76);
}

#[test]
fn a_throttled_change_is_saved_by_a_later_idle_pass() {
    let fx = Fx::new();
    let at = hour_start(2);
    let path = fx.claude("p/s1.jsonl");
    write(&path, &[claude_line("m1", "r1", at, "/w/a", [10, 0, 0, 0])]);
    fx.logs.scan_once();
    let shared = fx.logs.shared();
    append(&path, &format!("{}\n", claude_line("m2", "r2", at, "/w/a", [5, 0, 0, 0])));
    let now = unix_now();
    scan::pass(&shared, now, &mut scan::Projects::default(), false);
    let saved = |fx: &Fx| fs::read_to_string(fx.dir.path().join("index.json")).unwrap();
    let before = saved(&fx);
    scan::pass(&shared, now + 301, &mut scan::Projects::default(), false);
    assert_ne!(saved(&fx), before);
}
