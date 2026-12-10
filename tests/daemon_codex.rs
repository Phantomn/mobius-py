//! tests/test_daemon_codex.py 의 1:1 이식.
mod common;

use common::TestEnv;
use mobius::codex_config::CodexConfigIO;
use mobius::daemon::Daemon;
use mobius::models::CodexCredentialsSnapshot;
use serde_json::json;
use std::time::Duration;

fn usage(percent: i64, reset: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"plan_type": "pro", "rate_limit": {
        "primary_window": {"used_percent": percent, "reset_at": reset, "window_minutes": 10080},
    }}))
    .unwrap()
}

#[test]
fn daemon_switches_codex_account_when_active_window_exhausted() {
    let env = TestEnv::new();
    let mut store = mobius::store::AccountStore::new(env.env.clone()).unwrap();
    let a = store
        .upsert_codex_profile(
            "a",
            &CodexCredentialsSnapshot {
                auth_blob: br#"{"tokens":{"access_token":"at-a","account_id":"acct-a"}}"#.to_vec(),
                account_id: "acct-a".into(),
                plan_type: "pro".into(),
            },
        )
        .unwrap();
    let b = store
        .upsert_codex_profile(
            "b",
            &CodexCredentialsSnapshot {
                auth_blob: br#"{"tokens":{"access_token":"at-b","account_id":"acct-b"}}"#.to_vec(),
                account_id: "acct-b".into(),
                plan_type: "pro".into(),
            },
        )
        .unwrap();
    store.set_active(Some(&a.id)).unwrap();
    CodexConfigIO::new(env.home.clone())
        .write_auth(&store.codex_secret(&a.id).unwrap().unwrap().auth_blob)
        .unwrap();
    let mut daemon = Daemon::new(env.env.clone()).unwrap();
    daemon.switcher.io.gap = Duration::ZERO;
    daemon.notifier = Box::new(|_, _| {}); // 기본 notify-send 를 부르지 않는다
    daemon.codex_usage_transport = Some(Box::new(|_token, account| {
        Ok((
            200,
            usage(
                if account == "acct-a" { 100 } else { 10 },
                "2099-01-01T00:00:00Z",
            ),
        ))
    }));

    daemon.tick(1_700_000_000.0).unwrap();

    assert_eq!(
        daemon.store.file.active_account_id.as_deref(),
        Some(b.id.as_str())
    );
    assert_eq!(
        CodexConfigIO::new(env.home.clone())
            .read_auth()
            .unwrap()
            .account_id,
        "acct-b"
    );
    assert!(daemon.store.file.accounts[0].codex_rate_limit.is_some());
    assert_eq!(
        daemon.store.file.auto_switched_source.as_deref(),
        Some("codex")
    );
}
