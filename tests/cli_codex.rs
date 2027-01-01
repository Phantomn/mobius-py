//! tests/test_cli_codex.py 의 1:1 포팅.
//! Python 판은 cli.codex_usage.fetch 를 CodexUsageSnapshot 으로 바꿔치기한다. Rust 에서는 fetch 가 아니라
//! transport(HTTP 응답)를 주입하므로, 같은 스냅샷이 나오는 wham/usage 응답 JSON 을 돌려준다.
mod common;

use common::{write_live, TestEnv};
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

#[test]
fn capture_saves_only_claude_when_both_logged_in() {
    let env = TestEnv::new();
    write_auth(&env);
    // Codex 로그인이 먼저 다른 계정으로 등록돼 있어도 새 Claude 계정이 활성이 된다.
    assert_eq!(main_with(&base_deps(&env), &["capture", "cx"]).0, 0);
    write_live(&env, "A", "a@example.com");

    let (code, out) = main_with(&base_deps(&env), &["capture", "team"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("캡처 완료: team <a@example.com> (Claude)"),
        "out: {out}"
    );
    let store = AccountStore::new(env.env.clone()).unwrap();
    let team = store
        .file
        .accounts
        .iter()
        .find(|a| a.nickname == "team")
        .unwrap();
    assert_eq!(team.codex_account_id, None);
    assert!(store.codex_secret(&team.id).unwrap().is_none());
    assert_eq!(
        store.file.active_account_id.as_deref(),
        Some(team.id.as_str())
    );
}

#[test]
fn capture_codex_flag_attaches_codex_and_keeps_active() {
    let env = TestEnv::new();
    write_live(&env, "A", "a@example.com");
    assert_eq!(main_with(&base_deps(&env), &["capture", "team"]).0, 0);
    assert_eq!(
        main_with(&base_deps(&env), &["capture", "team", "--codex"]).0,
        1
    );
    write_auth(&env);

    let (code, out) = main_with(&base_deps(&env), &["capture", "team", "--codex"]);
    assert_eq!(code, 0);
    assert!(out.contains("(Codex)"), "out: {out}");
    // 이미 team 에 있는 로그인을 다른 이름으로 붙이면 team 을 갱신했다고 알린다.
    let (_, out) = main_with(&base_deps(&env), &["capture", "other", "--codex"]);
    assert!(out.contains("이미 'team' 계정에 있어"), "out: {out}");
    let store = AccountStore::new(env.env.clone()).unwrap();
    assert_eq!(store.file.accounts.len(), 1);
    let team = &store.file.accounts[0];
    assert!(store.secret(&team.id).unwrap().is_some());
    assert!(store.codex_secret(&team.id).unwrap().is_some());
    assert_eq!(
        store.file.active_account_id.as_deref(),
        Some(team.id.as_str())
    );
}

#[test]
fn capture_codex_flag_moves_login_to_named_account() {
    let env = TestEnv::new();
    write_live(&env, "P", "p@example.com");
    assert_eq!(main_with(&base_deps(&env), &["capture", "personal"]).0, 0);
    write_auth(&env);
    let cap = |args: &[&str]| main_with(&base_deps(&env), args);
    assert_eq!(cap(&["capture", "personal", "--codex"]).0, 0);
    write_live(&env, "T", "t@example.com");
    assert_eq!(cap(&["capture", "team"]).0, 0);

    let (code, out) = cap(&["capture", "team", "--codex"]);
    assert_eq!(code, 0);
    assert!(out.contains("'personal' 에서 옮겨 왔습니다"), "out: {out}");
    let store = AccountStore::new(env.env.clone()).unwrap();
    let by = |n: &str| {
        store
            .file
            .accounts
            .iter()
            .find(|a| a.nickname == n)
            .unwrap()
    };
    assert!(store.codex_secret(&by("team").id).unwrap().is_some());
    assert!(store.secret(&by("team").id).unwrap().is_some());
    assert!(store.codex_secret(&by("personal").id).unwrap().is_none());
    assert!(store.secret(&by("personal").id).unwrap().is_some());
    assert_eq!(by("personal").codex_account_id, None);
}

#[test]
fn capture_codex_flag_absorbs_auto_registered_codex_account() {
    let env = TestEnv::new();
    write_auth(&env);
    // Codex 로그인만 있는 계정이 활성인 상태에서 시작한다.
    assert_eq!(main_with(&base_deps(&env), &["capture", "account-x"]).0, 0);
    write_live(&env, "T", "t@example.com");
    assert_eq!(main_with(&base_deps(&env), &["capture", "team"]).0, 0);
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let only = store.file.accounts[0].id.clone();
    store.set_active(Some(&only)).unwrap();
    drop(store);

    assert_eq!(
        main_with(&base_deps(&env), &["capture", "team", "--codex"]).0,
        0
    );
    let store = AccountStore::new(env.env.clone()).unwrap();
    assert_eq!(store.file.accounts.len(), 1);
    let team = &store.file.accounts[0];
    assert_eq!(team.nickname, "team");
    assert!(store.codex_secret(&team.id).unwrap().is_some());
    assert_eq!(
        store.file.active_account_id.as_deref(),
        Some(team.id.as_str())
    );
}
