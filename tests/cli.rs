//! tests/test_cli.py 의 1:1 포팅. cli.main(argv) 는 cli::run_with(argv, deps, out, err) 로 옮겼다.
//! Python 판의 monkeypatch 는 cli::Deps 주입 지점(env, usage_transport, gap)으로 대체한다.
mod common;

use common::{creds_blob, write_live, Blob, TestEnv};
use mobius::cli::{self, Deps};
use mobius::error::Error;
use mobius::models::{AccountProfile, CredentialsSnapshot};
use mobius::store::AccountStore;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// tests.test_store._snap
fn snap(email: &str, tag: &str) -> CredentialsSnapshot {
    CredentialsSnapshot {
        credentials_blob: creds_blob(tag),
        oauth_account: Some(json!({
            "emailAddress": email,
            "organizationName": "Org",
            "organizationRateLimitTier": "default_claude_max_20x",
        })),
    }
}

fn deps(env: &TestEnv) -> Deps {
    Deps {
        env: Some(env.env.clone()),
        gap: Some(Duration::ZERO),
        ..Default::default()
    }
}

/// cli.main(args) — (종료 코드, stdout, stderr)
fn main_with(d: &Deps, args: &[&str]) -> (i32, String, String) {
    let argv: Vec<String> = std::iter::once("mobius")
        .chain(args.iter().copied())
        .map(String::from)
        .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = cli::run_with(&argv, d, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn main(env: &TestEnv, args: &[&str]) -> i32 {
    main_with(&deps(env), args).0
}

fn two_accounts(env: &TestEnv) -> (AccountProfile, AccountProfile) {
    write_live(env, "A", "a@x"); // a 가 claude 에 로그인된 라이브 계정
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let a = store.upsert_profile("a", &snap("a@x", "A")).unwrap();
    let b = store.upsert_profile("b", &snap("b@x", "B")).unwrap();
    store.set_active(Some(&a.id)).unwrap();
    (a, b)
}

fn ids(env: &TestEnv) -> Vec<String> {
    AccountStore::new(env.env.clone())
        .unwrap()
        .file
        .accounts
        .iter()
        .map(|p| p.id.clone())
        .collect()
}

#[test]
fn remove_inactive_account() {
    let env = TestEnv::new();
    let (a, b) = two_accounts(&env);
    assert_eq!(main(&env, &["remove", "b"]), 0);
    assert_eq!(ids(&env), vec![a.id]);
    assert!(!env.secret_file(&b.id).exists());
}

#[test]
fn remove_refuses_active_account() {
    let env = TestEnv::new();
    let (a, _) = two_accounts(&env);
    assert_eq!(main(&env, &["remove", "a"]), 1);
    assert_eq!(ids(&env).len(), 2);
    assert!(env.secret_file(&a.id).exists());
}

#[test]
fn remove_unknown_name() {
    let env = TestEnv::new();
    two_accounts(&env);
    assert_eq!(main(&env, &["remove", "nope"]), 1);
}

#[test]
fn move_fallback() {
    let env = TestEnv::new();
    let (a, b) = two_accounts(&env);
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let c = store.upsert_profile("c", &snap("c@x", "C")).unwrap();
    let d = store.upsert_profile("d", &snap("d@x", "D")).unwrap();
    assert_eq!(main(&env, &["move", "3", "1"]), 0);
    assert_eq!(ids(&env), vec![a.id, d.id, b.id, c.id]);
    assert_eq!(main(&env, &["move", "0", "1"]), 1); // primary 는 못 옮긴다
    assert_eq!(main(&env, &["move", "1", "9"]), 1);
}

#[test]
fn list_queries_usage_with_rotated_live_token() {
    // claude 가 활성 계정 토큰을 교체한 직후(데몬 싱크 전) — 저장 사본(at-A)은 낡았다.
    let env = TestEnv::new();
    let (a, _) = two_accounts(&env);
    write_live(&env, "A2", "a@x");
    // Python 판은 usage.fetch 를 가로채 blob 을 본다. Rust 에서는 transport 가 받은 토큰을 본다.
    // list 는 계정마다 스레드로 조회하므로 순서는 보지 않는다.
    let (d, seen) = seen_deps(&env);
    assert_eq!(main_with(&d, &["list"]).0, 0);
    let seen = seen.lock().unwrap().clone();
    assert!(seen.contains(&"at-A2".to_string()), "seen: {seen:?}");
    assert!(!seen.contains(&"at-A".to_string()), "seen: {seen:?}");
    // 표시만 한다 — 되저장은 데몬 싱크와 switch 의 몫이다(안정 읽기 없이 저장하지 않는다).
    let stored = AccountStore::new(env.env.clone())
        .unwrap()
        .secret(&a.id)
        .unwrap()
        .unwrap()
        .credentials_blob;
    assert!(!String::from_utf8(stored).unwrap().contains("at-A2"));
}

/// 받은 토큰을 기록하는 usage transport.
fn seen_deps(env: &TestEnv) -> (Deps, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let s = seen.clone();
    let mut d = deps(env);
    d.usage_transport = Some(Box::new(move |tok: &str| {
        s.lock().unwrap().push(tok.to_string());
        Ok((200, b"{}".to_vec()))
    }));
    (d, seen)
}

/// accountUuid 를 넣은 자격증명 blob.
fn blob_with_uuid(token: &str, uuid: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"claudeAiOauth": {
        "accessToken": token, "refreshToken": format!("rt-{token}"),
        "expiresAt": 1_900_000_000_000i64, "accountUuid": uuid,
    }}))
    .unwrap()
}

#[test]
fn list_ignores_live_token_of_another_account() {
    // 로그인 도중 — 이메일은 아직 a 인데 토큰은 다른 계정 것이다. 저장 사본으로 조회한다.
    let env = TestEnv::new();
    let (a, _) = two_accounts(&env);
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let mut s = store.secret(&a.id).unwrap().unwrap();
    s.credentials_blob = blob_with_uuid("at-A", "uuid-a");
    store.set_secret(&s, &a.id).unwrap();
    std::fs::write(env.env.credentials_file(), blob_with_uuid("at-X", "uuid-x")).unwrap();

    let (d, seen) = seen_deps(&env);
    assert_eq!(main_with(&d, &["list"]).0, 0);
    let seen = seen.lock().unwrap().clone();
    assert!(seen.contains(&"at-A".to_string()), "seen: {seen:?}");
    assert!(!seen.contains(&"at-X".to_string()), "seen: {seen:?}");
}

#[test]
fn usage_failure_reasons() {
    let now = 1_800_000_000.0;
    let valid = Blob::new("A").build();
    let expired = Blob::new("A").expires_ms(1_700_000_000_000).build();
    let timed_out = Error::Network("timed out".into());
    assert_eq!(
        cli::usage_failure(&valid, &[], Some(&timed_out), now),
        "네트워크 오류 — timed out"
    );
    assert_eq!(
        cli::usage_failure(b"{}", &[], None, now),
        "저장된 토큰 없음"
    );
    assert_eq!(
        cli::usage_failure(&expired, &[429], None, now),
        "저장된 토큰 만료"
    );
    assert!(
        cli::usage_failure(&valid, &[401], Some(&Error::Unauthorized), now)
            .starts_with("토큰 거부")
    );
    assert_eq!(
        cli::usage_failure(&valid, &[429], None, now),
        "요청 제한(429)"
    );
    assert_eq!(
        cli::usage_failure(&valid, &[200], None, now),
        "응답 해석 실패"
    );
    assert_eq!(cli::usage_failure(&valid, &[500], None, now), "HTTP 500");
}

#[test]
fn list_shows_usage_failure_reason() {
    let env = TestEnv::new();
    two_accounts(&env);
    let mut d = deps(&env);
    d.usage_transport = Some(Box::new(|_tok: &str| Ok((429, Vec::new()))));

    let (code, out, _err) = main_with(&d, &["list"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("[사용량 조회 실패: 요청 제한(429)]"),
        "out: {out}"
    );
}
