//! 계정 종류 확장(setup-token, 호환 API) — docs/spec/specs/accounts/spec.md 의 수용 시험.
mod common;

use common::{creds_blob, write_live, TestEnv};
use mobius::cli::{self, Deps};
use mobius::daemon::Daemon;
use mobius::models::{AccountKind, AccountProfile, CredentialsSnapshot};
use mobius::store::{AccountStore, EnvAccountSpec};
use mobius::token_refresher::OAuthTokenRefresher;
use mobius::token_usage;
use serde_json::json;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::rc::Rc;
use std::time::Duration;

fn deps(env: &TestEnv, stdin: Option<&str>) -> Deps {
    Deps {
        env: Some(env.env.clone()),
        gap: Some(Duration::ZERO),
        stdin: stdin.map(String::from),
        ..Default::default()
    }
}

fn run(d: &Deps, args: &[&str]) -> (i32, String, String) {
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

fn snap(email: &str, tag: &str) -> CredentialsSnapshot {
    CredentialsSnapshot {
        credentials_blob: creds_blob(tag),
        oauth_account: Some(json!({"emailAddress": email, "organizationName": "Org"})),
    }
}

/// a(활성, 라이브 로그인) + b(비활성) oauth 계정.
fn two_oauth(env: &TestEnv) -> (AccountProfile, AccountProfile) {
    write_live(env, "A", "a@x");
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let a = store.upsert_profile("a", &snap("a@x", "A")).unwrap();
    let b = store.upsert_profile("b", &snap("b@x", "B")).unwrap();
    store.set_active(Some(&a.id)).unwrap();
    (a, b)
}

fn add_raon(env: &TestEnv, key: &str) {
    let d = deps(env, Some(&format!("{key}\n")));
    let (code, _, err) = run(
        &d,
        &[
            "add",
            "raon",
            "--api-base-url",
            "https://raon.example/",
            "--model",
            "raon-1-mini",
            "--context-tokens",
            "262144",
        ],
    );
    assert_eq!(code, 0, "err: {err}");
}

fn add_token(env: &TestEnv, token: &str) {
    let d = deps(env, Some(token));
    let (code, _, err) = run(&d, &["add", "tok", "--oauth-token"]);
    assert_eq!(code, 0, "err: {err}");
}

#[test]
fn legacy_profile_loads_as_oauth() {
    let v = json!({"id": "x", "nickname": "n", "emailAddress": "e@x", "organizationUUID": "o"});
    let p = AccountProfile::from_json(&v).unwrap();
    assert_eq!(p.kind, AccountKind::Oauth);
    let back = p.to_json();
    assert_eq!(back["kind"], "oauth");
    assert_eq!(back["emailAddress"], "e@x");
    assert_eq!(back["organizationUUID"], "o");
    assert_eq!(AccountProfile::from_json(&back).unwrap(), p);
}

#[test]
fn add_api_keeps_key_in_secrets_only() {
    let env = TestEnv::new();
    add_raon(&env, "KEY-123");
    let accounts = std::fs::read_to_string(env.env.accounts_file()).unwrap();
    assert!(!accounts.contains("KEY-123"), "accounts.json: {accounts}");
    assert!(accounts.contains("\"apiBaseURL\":\"https://raon.example\""));
    let store = AccountStore::new(env.env.clone()).unwrap();
    let p = store
        .file
        .accounts
        .iter()
        .find(|a| a.nickname == "raon")
        .unwrap()
        .clone();
    assert_eq!(p.kind, AccountKind::Api);
    assert_eq!(store.env_secret(&p.id).unwrap().as_deref(), Some("KEY-123"));
    let mode = std::fs::metadata(env.env.secret_file(&p.id))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn add_rejects_empty_secret() {
    let env = TestEnv::new();
    let d = deps(&env, Some("\n"));
    assert_eq!(run(&d, &["add", "tok", "--oauth-token"]).0, 1);
}

#[test]
fn env_api_exports_vars() {
    let env = TestEnv::new();
    add_raon(&env, "K'1");
    let (code, out, err) = run(&deps(&env, None), &["env", "raon"]);
    assert_eq!(code, 0, "err: {err}");
    assert!(
        out.contains("export ANTHROPIC_BASE_URL='https://raon.example'"),
        "{out}"
    );
    assert!(
        out.contains("export ANTHROPIC_AUTH_TOKEN='K'\\''1'"),
        "{out}"
    );
    assert!(
        out.contains("export ANTHROPIC_MODEL='raon-1-mini'"),
        "{out}"
    );
    assert!(
        out.contains("export CLAUDE_CODE_SUBAGENT_MODEL='raon-1-mini'"),
        "{out}"
    );
    assert!(
        out.contains("export CLAUDE_CODE_MAX_CONTEXT_TOKENS='262144'"),
        "{out}"
    );
    let unset = out.lines().find(|l| l.starts_with("unset ")).unwrap();
    assert!(unset.contains("CLAUDE_CODE_OAUTH_TOKEN") && unset.contains("ANTHROPIC_API_KEY"));
    assert!(!unset.contains("ANTHROPIC_BASE_URL"));
}

#[test]
fn env_token_exports_token() {
    let env = TestEnv::new();
    add_token(&env, "sk-ant-oat01-abc");
    let (code, out, _) = run(&deps(&env, None), &["env", "tok"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("export CLAUDE_CODE_OAUTH_TOKEN='sk-ant-oat01-abc'"),
        "{out}"
    );
    let unset = out.lines().find(|l| l.starts_with("unset ")).unwrap();
    assert!(unset.contains("ANTHROPIC_BASE_URL") && unset.contains("ANTHROPIC_AUTH_TOKEN"));
}

#[test]
fn env_inactive_oauth_fails() {
    let env = TestEnv::new();
    two_oauth(&env);
    let (code, _, err) = run(&deps(&env, None), &["env", "b"]);
    assert_eq!(code, 1);
    assert!(err.contains("mobius switch b"), "{err}");
    let (code, out, _) = run(&deps(&env, None), &["env"]);
    assert_eq!(code, 0);
    assert!(
        out.starts_with("unset ") && !out.contains("export"),
        "{out}"
    );
}

#[test]
fn switch_to_api_keeps_credentials_file() {
    let env = TestEnv::new();
    two_oauth(&env);
    add_raon(&env, "KEY");
    let before = std::fs::read(env.env.credentials_file()).unwrap();
    let (code, out, err) = run(&deps(&env, None), &["switch", "raon"]);
    assert_eq!(code, 0, "err: {err}");
    assert!(out.contains("cc 로 연 새 세션"), "{out}");
    assert_eq!(std::fs::read(env.env.credentials_file()).unwrap(), before);
    let store = AccountStore::new(env.env.clone()).unwrap();
    assert_eq!(store.file.active().unwrap().nickname, "raon");
    // 활성이 env 계정이어도 reconcile(list) 이 라이브 로그인 계정으로 되돌리지 않는다.
    let mut d = deps(&env, None);
    d.usage_transport = Some(Box::new(|_: &str| Ok((200, b"{}".to_vec()))));
    assert_eq!(run(&d, &["list"]).0, 0);
    let store = AccountStore::new(env.env.clone()).unwrap();
    assert_eq!(store.file.active().unwrap().nickname, "raon");
}

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn token_usage_parses_headers() {
    let h = headers(&[
        ("anthropic-ratelimit-unified-7d-utilization", "0.14"),
        ("anthropic-ratelimit-unified-7d-reset", "1798174800"),
    ]);
    let s = token_usage::parse_headers(&h, 1.0).unwrap();
    assert!((s.seven_day_percent.unwrap() - 14.0).abs() < 1e-9);
    assert_eq!(s.seven_day_resets_at, Some(1798174800.0));
    assert_eq!(s.five_hour_percent, None);
    assert!(token_usage::parse_headers(&headers(&[("x", "1")]), 1.0).is_none());
}

#[test]
fn token_usage_list_shows_percent() {
    let env = TestEnv::new();
    add_token(&env, "sk-ant-oat01-abc");
    let mut d = deps(&env, None);
    d.token_transport = Some(Box::new(|tok: &str| {
        assert_eq!(tok, "sk-ant-oat01-abc");
        Ok((
            200,
            headers(&[
                ("anthropic-ratelimit-unified-5h-utilization", "0.5"),
                ("anthropic-ratelimit-unified-7d-utilization", "0.14"),
            ]),
            Vec::new(),
        ))
    }));
    let (code, out, _) = run(&d, &["list"]);
    assert_eq!(code, 0);
    assert!(out.contains("tok  setup-token"), "{out}");
    assert!(out.contains("50%") && out.contains("14%"), "{out}");
}

#[test]
fn token_usage_list_shows_rejected_token() {
    let env = TestEnv::new();
    add_token(&env, "sk-ant-oat01-dead");
    let mut d = deps(&env, None);
    d.token_transport = Some(Box::new(|_: &str| Ok((401, Vec::new(), Vec::new()))));
    let (_, out, _) = run(&d, &["list"]);
    assert!(out.contains("토큰 거부"), "{out}");
}

#[test]
fn sweep_ignores_env_accounts() {
    let env = TestEnv::new();
    write_live(&env, "A", "a@x");
    let mut d = Daemon::new(env.env.clone()).unwrap();
    d.switcher.io.gap = Duration::ZERO;
    d.notifier = Box::new(|_, _| {});
    let live = d.switcher.io.read_live_snapshot().unwrap().unwrap();
    let a = d.store.upsert_profile("a", &live).unwrap();
    d.store.set_active(Some(&a.id)).unwrap();
    // env 계정에는 refresh 토큰이 없다 — 스윕이 이 계정들로 refresh 를 보내면 안 된다.
    for (name, kind) in [("raon", AccountKind::Api), ("tok", AccountKind::OauthToken)] {
        let spec = EnvAccountSpec {
            nickname: name.into(),
            kind,
            base_url: "https://raon.example".into(),
            model: "m".into(),
            context_tokens: None,
        };
        d.store.add_env_account(&spec, "secret").unwrap();
    }
    let calls = Rc::new(RefCell::new(0u32));
    let c = calls.clone();
    d.fallback_checker.refresher = OAuthTokenRefresher::with_transport(Box::new(move |_| {
        *c.borrow_mut() += 1;
        Ok((500, Vec::new()))
    }));
    d.tick(1_700_000_000.0).unwrap();
    assert_eq!(*calls.borrow(), 0);
}
