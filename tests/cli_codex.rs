//! tests/test_cli_codex.py 의 1:1 포팅.
//! Python 판은 cli.codex_usage.fetch 를 CodexUsageSnapshot 으로 바꿔치기한다. Rust 에서는 fetch 가 아니라
//! transport(HTTP 응답)를 주입하므로, 같은 스냅샷이 나오는 wham/usage 응답 JSON 을 돌려준다.
mod common;

use common::TestEnv;
use mobius::cli::{self, Deps};
use mobius::store::AccountStore;
use serde_json::json;
use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn write_auth(env: &TestEnv) {
    let auth_file = env.home.join(".codex").join("auth.json");
    fs::create_dir(auth_file.parent().unwrap()).unwrap();
    fs::write(
        &auth_file,
        json!({"tokens": {"access_token": "at", "account_id": "account-12345678"}}).to_string(),
    )
    .unwrap();
}

fn main_with(d: &Deps, args: &[&str]) -> (i32, String) {
    let argv: Vec<String> = std::iter::once("mobius")
        .chain(args.iter().copied())
        .map(String::from)
        .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = cli::run_with(&argv, d, &mut out, &mut err);
    (code, String::from_utf8(out).unwrap())
}

fn base_deps(env: &TestEnv) -> Deps {
    Deps {
        env: Some(env.env.clone()),
        gap: Some(Duration::ZERO),
        ..Default::default()
    }
}

/// CodexUsageSnapshot(plan, (UsageWindow(name, pct, now + 3600, minutes),), now) 에 해당하는 응답.
fn codex_response_deps(
    env: &TestEnv,
    plan: &'static str,
    window_key: &'static str,
    pct: u32,
    minutes: u32,
) -> Deps {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let body = json!({
        "plan_type": plan,
        "rate_limit": { window_key: {"used_percent": pct, "reset_at": now + 3600, "window_minutes": minutes} },
    })
    .to_string()
    .into_bytes();
    let mut d = base_deps(env);
    d.codex_transport = Some(Box::new(move |_tok: &str, _acct: &str| {
        Ok((200, body.clone()))
    }));
    d
}

#[test]
fn list_includes_codex_usage() {
    let env = TestEnv::new();
    write_auth(&env);
    assert_eq!(
        main_with(&base_deps(&env), &["capture", "codex-account"]).0,
        0
    );
    let d = codex_response_deps(&env, "pro", "primary_window", 42, 300);

    let (code, out) = main_with(&d, &["list"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("primary   codex-account  <account-12345678>"),
        "out: {out}"
    );
    assert!(out.contains("Codex  5시간      42%  리셋"), "out: {out}");
    assert!(out.contains("Codex  7일         -  리셋 -"), "out: {out}");
}

#[test]
fn status_includes_codex_usage() {
    let env = TestEnv::new();
    write_auth(&env);
    assert_eq!(
        main_with(&base_deps(&env), &["capture", "codex-account"]).0,
        0
    );
    let d = codex_response_deps(&env, "plus", "secondary_window", 8, 10080);

    let (code, out) = main_with(&d, &["status"]);
    assert_eq!(code, 0);
    assert!(out.contains("Codex  5시간        -  리셋 -"), "out: {out}");
    assert!(out.contains("Codex  7일        8%  리셋"), "out: {out}");
}

#[test]
fn capture_registers_codex_in_shared_account_pool() {
    let env = TestEnv::new();
    write_auth(&env);

    let (code, out) = main_with(&base_deps(&env), &["capture", "codex-account"]);
    assert_eq!(code, 0);
    let store = AccountStore::new(env.env.clone()).unwrap();
    let profile = &store.file.accounts[0];
    assert_eq!(profile.nickname, "codex-account");
    assert_eq!(
        store.codex_secret(&profile.id).unwrap().unwrap().account_id,
        "account-12345678"
    );
    assert!(out.contains("캡처 완료"), "out: {out}");
}
