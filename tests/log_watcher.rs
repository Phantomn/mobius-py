//! tests/test_log_watcher.py 의 1:1 이식.

mod common;

use common::TestEnv;
use mobius::log_watcher::SessionLogWatcher;
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::Write;

const NOW: f64 = 1_700_000_000.0;

fn rl_line(text: &str) -> String {
    json!({"error": "rate_limit", "message": {"content": [{"text": text}]}}).to_string() + "\n"
}

fn append(path: &std::path::Path, s: &str) {
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(s.as_bytes())
        .unwrap();
}

#[test]
fn prime_skips_existing_then_reads_new() {
    let env = TestEnv::new();
    let proj = env.projects_dir().join("p1");
    fs::create_dir_all(&proj).unwrap();
    let log = proj.join("session.jsonl");
    fs::write(&log, rl_line("resets 7am (Asia/Seoul)")).unwrap(); // 기존 내용 (과거)

    let mut w = SessionLogWatcher::new(env.env.clone());
    // 첫 스캔: prime — 기존 이벤트를 파싱하지 않는다
    assert!(w.scan(NOW).is_empty());

    // 새 이벤트 추가
    append(&log, &rl_line("resets 9am (Asia/Seoul)"));
    let hits = w.scan(NOW);
    assert_eq!(hits.len(), 1);
}

#[test]
fn partial_line_waits() {
    let env = TestEnv::new();
    let proj = env.projects_dir().join("p2");
    fs::create_dir_all(&proj).unwrap();
    let log = proj.join("s.jsonl");
    fs::write(&log, "").unwrap();
    let mut w = SessionLogWatcher::new(env.env.clone());
    w.scan(NOW); // prime

    // 개행 없는 부분 라인 → 다음 스캔까지 대기
    append(
        &log,
        r#"{"error":"rate_limit","message":{"content":[{"text":"resets 8am (Asia/Seoul)""#,
    );
    assert!(w.scan(NOW).is_empty());
    // 라인 완성
    append(&log, "}]}}\n");
    assert_eq!(w.scan(NOW).len(), 1);
}

#[test]
fn no_projects_dir() {
    let env = TestEnv::new();
    let mut w = SessionLogWatcher::new(env.env.clone());
    assert!(w.scan(NOW).is_empty());
}

// 이하는 Python 판에 없던 동작(메모리 상한)의 시험이다.

#[test]
fn oversize_line_is_skipped_but_following_hit_is_read() {
    let env = TestEnv::new();
    let proj = env.projects_dir().join("p3");
    fs::create_dir_all(&proj).unwrap();
    let log = proj.join("s.jsonl");
    fs::write(&log, "").unwrap();
    let mut w = SessionLogWatcher::new(env.env.clone());
    w.scan(NOW); // prime

    // 17MB 짜리 줄(상한 16MB 초과) + 정상 한도 줄. 앞 줄은 건너뛰고 뒷 줄은 읽어야 한다.
    let huge = format!(
        "{{\"error\":\"rate_limit\",\"pad\":\"{}\"}}\n",
        "x".repeat(17 * 1024 * 1024)
    );
    append(&log, &huge);
    append(&log, &rl_line("resets 9am (Asia/Seoul)"));
    assert_eq!(w.scan(NOW).len(), 1);
    // 오프셋이 끝까지 전진했으므로 같은 줄을 다시 읽지 않는다
    assert!(w.scan(NOW).is_empty());
}

#[test]
fn invalid_utf8_line_skips_only_that_line() {
    let env = TestEnv::new();
    let proj = env.projects_dir().join("p4");
    fs::create_dir_all(&proj).unwrap();
    let log = proj.join("s.jsonl");
    fs::write(&log, "").unwrap();
    let mut w = SessionLogWatcher::new(env.env.clone());
    w.scan(NOW); // prime

    let mut f = OpenOptions::new().append(true).open(&log).unwrap();
    f.write_all(b"\xff\xfe not utf8\n").unwrap();
    f.write_all(rl_line("resets 9am (Asia/Seoul)").as_bytes())
        .unwrap();
    drop(f);
    assert_eq!(
        w.scan(NOW).len(),
        1,
        "깨진 줄 하나가 뒤의 정상 줄까지 버리게 하지 않는다"
    );
}
