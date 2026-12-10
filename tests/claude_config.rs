//! tests/test_claude_config.py 의 1:1 포팅.

mod common;
use common::{creds_blob, write_live, TestEnv};
use mobius::claude_config::ClaudeConfigIO;
use mobius::models::CredentialsSnapshot;
use serde_json::{json, Value};
use std::fs;
use std::time::Duration;

fn io_for(env: &TestEnv) -> ClaudeConfigIO {
    let mut io = ClaudeConfigIO::new(env.env.clone());
    io.gap = Duration::ZERO;
    io
}

#[test]
fn test_read_live_and_email() {
    let env = TestEnv::new();
    write_live(&env, "A", "a@example.com");
    let io = io_for(&env);
    let snap = io.read_live_snapshot().unwrap().expect("스냅샷");
    assert_eq!(snap.credentials_blob, creds_blob("A"));
    assert_eq!(snap.oauth_account.unwrap()["emailAddress"], "a@example.com");
    assert_eq!(
        io.live_identity().unwrap(),
        Some(("a@example.com".to_string(), String::new()))
    );
}

#[test]
fn test_read_live_none_when_logged_out() {
    let env = TestEnv::new();
    let io = io_for(&env);
    assert!(io.read_live_snapshot().unwrap().is_none());
}

#[test]
fn test_write_preserves_other_keys() {
    let env = TestEnv::new();
    write_live(&env, "A", "a@example.com");
    let io = io_for(&env);
    let _snap = io.read_live_snapshot().unwrap();
    // 다른 계정 blob 으로 스왑
    let new = CredentialsSnapshot {
        credentials_blob: creds_blob("B"),
        oauth_account: Some(json!({"emailAddress": "b@example.com"})),
    };
    io.write_live_snapshot(&new).unwrap();
    let creds: Value = serde_json::from_slice(&fs::read(env.credentials_file()).unwrap()).unwrap();
    assert_eq!(creds["claudeAiOauth"]["accessToken"], "at-B");
    let cj: Value = serde_json::from_slice(&fs::read(env.claude_json()).unwrap()).unwrap();
    assert_eq!(cj["oauthAccount"]["emailAddress"], "b@example.com");
    assert_eq!(cj["keep"], "me"); // 다른 키 보존
}

#[test]
fn test_stable_snapshot_ok_when_unchanged() {
    let env = TestEnv::new();
    write_live(&env, "A", "a@example.com");
    let io = io_for(&env);
    let (_snap, ident) = io
        .read_stable_live_snapshot()
        .unwrap()
        .expect("안정 스냅샷");
    assert_eq!(ident, ("a@example.com".to_string(), String::new()));
}

/// 실패기록 2, 9: 두 읽기가 다르면 None (토큰/이메일 순차 갱신 찰나).
///
/// Python 판은 read_live_snapshot 을 monkeypatch 해 두 번째 호출만 다른 값을 돌려준다. 같은 자리를
/// ClaudeConfigIO::read_stable_with(읽기 함수 주입)로 대체한다.
#[test]
fn test_stable_snapshot_none_on_race() {
    let env = TestEnv::new();
    write_live(&env, "A", "a@example.com");
    let io = io_for(&env);
    let mut calls = 0;
    let result = io
        .read_stable_with(|io| {
            calls += 1;
            if calls == 2 {
                Ok(Some(CredentialsSnapshot {
                    credentials_blob: creds_blob("DIFFERENT"),
                    oauth_account: None,
                }))
            } else {
                io.read_live_snapshot()
            }
        })
        .unwrap();
    assert_eq!(calls, 2);
    assert!(result.is_none());
}
