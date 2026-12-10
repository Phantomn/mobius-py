//! tests/test_codex_usage.py 의 1:1 포팅.
mod common;

use mobius::codex_config::{CodexAuth, CodexConfigIO};
use mobius::codex_usage::{fetch, parse};
use mobius::error::{Error, Result};
use mobius::http::Response;
use serde_json::json;
use std::cell::RefCell;
use std::fs;

const NOW: f64 = 1_700_000_000.0;

fn body() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": {"used_percent": 42, "reset_at": "2026-01-01T00:00:00Z",
                                "limit_window_seconds": 18000},
            "secondary_window": {"used_percent": 8, "reset_at": 1700100000,
                                  "limit_window_seconds": 604800},
        },
    }))
    .unwrap()
}

fn auth() -> CodexAuth {
    CodexAuth {
        access_token: "secret".into(),
        account_id: "acct".into(),
        raw_blob: Vec::new(),
    }
}

#[test]
fn test_parse_codex_rate_limit_windows() {
    let snap = parse(&body(), NOW).unwrap();
    assert_eq!(snap.plan_type.as_deref(), Some("pro"));
    let got: Vec<(String, f64, Option<i64>)> = snap
        .windows
        .iter()
        .map(|w| (w.name.clone(), w.used_percent, w.window_minutes))
        .collect();
    assert_eq!(
        got,
        vec![
            ("primary".to_string(), 42.0, Some(300)),
            ("secondary".to_string(), 8.0, Some(10080))
        ]
    );
}

#[test]
fn test_parse_accepts_codex_window_minutes() {
    let data = serde_json::to_vec(&json!({"rate_limit": {"primary_window": {
        "used_percent": 3, "window_minutes": 300,
    }}}))
    .unwrap();
    let snap = parse(&data, NOW).unwrap();
    assert_eq!(snap.windows[0].window_minutes, Some(300));
}

#[test]
fn test_normalizes_windows_by_duration_not_primary_secondary_name() {
    let snap = parse(
        &serde_json::to_vec(&json!({"rate_limit": {"primary_window": {
            "used_percent": 45, "window_minutes": 10080, "reset_at": 1700100000,
        }}}))
        .unwrap(),
        NOW,
    )
    .unwrap();
    let usage = snap.as_usage_snapshot();
    assert_eq!(usage.five_hour_percent, None);
    assert_eq!(usage.seven_day_percent, Some(45.0));
    assert_eq!(usage.seven_day_resets_at, Some(1700100000.0));
}

#[test]
fn test_fetch_passes_token_and_account_id() {
    common::TestEnv::new();
    let seen: RefCell<Vec<(String, String)>> = RefCell::new(Vec::new());
    let t = |token: &str, account: &str| -> Result<Response> {
        seen.borrow_mut()
            .push((token.to_string(), account.to_string()));
        Ok((200, body()))
    };
    let snap = fetch(&auth(), NOW, Some(&t)).unwrap();
    assert!(snap.is_some());
    assert_eq!(
        *seen.borrow(),
        vec![("secret".to_string(), "acct".to_string())]
    );
}

#[test]
fn test_fetch_rejects_unauthorized() {
    common::TestEnv::new();
    let t = |_: &str, _: &str| -> Result<Response> { Ok((401, Vec::new())) };
    let r = fetch(&auth(), NOW, Some(&t));
    assert!(matches!(r, Err(Error::Unauthorized)), "got {r:?}");
}

#[test]
fn test_codex_config_reads_auth_without_storing_token() {
    let tmp = tempfile::tempdir().unwrap();
    let auth_file = tmp.path().join(".codex").join("auth.json");
    fs::create_dir(auth_file.parent().unwrap()).unwrap();
    fs::write(
        &auth_file,
        serde_json::to_vec(&json!({"tokens": {"access_token": "secret", "account_id": "acct"}}))
            .unwrap(),
    )
    .unwrap();
    let auth = CodexConfigIO::new(tmp.path()).read_auth().unwrap();
    assert_eq!(auth.access_token, "secret");
    assert_eq!(auth.account_id, "acct");
}

#[test]
fn test_codex_config_rejects_missing_account_id() {
    let tmp = tempfile::tempdir().unwrap();
    let auth_file = tmp.path().join(".codex").join("auth.json");
    fs::create_dir(auth_file.parent().unwrap()).unwrap();
    fs::write(
        &auth_file,
        serde_json::to_vec(&json!({"tokens": {"access_token": "secret"}})).unwrap(),
    )
    .unwrap();
    let r = CodexConfigIO::new(tmp.path()).read_auth();
    assert!(matches!(r, Err(Error::CodexAuth(_))), "got {r:?}");
}
