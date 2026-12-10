//! tests/test_unified_accounts.py 의 1:1 포팅.

mod common;
use common::TestEnv;
use mobius::codex_config::CodexConfigIO;
use mobius::models::{AccountProfile, CodexCredentialsSnapshot, CredentialsSnapshot};
use mobius::store::AccountStore;
use serde_json::json;

fn claude(tag: &str) -> CredentialsSnapshot {
    CredentialsSnapshot {
        credentials_blob: serde_json::to_vec(
            &json!({"claudeAiOauth": {"accessToken": format!("at-{tag}")}}),
        )
        .unwrap(),
        oauth_account: Some(json!({"emailAddress": format!("{}@example.com", tag.to_lowercase())})),
    }
}

fn codex(blob: &[u8], account_id: &str, plan: &str) -> CodexCredentialsSnapshot {
    CodexCredentialsSnapshot {
        auth_blob: blob.to_vec(),
        account_id: account_id.into(),
        plan_type: plan.into(),
    }
}

#[test]
fn test_legacy_claude_secret_can_gain_codex_secret() {
    let env = TestEnv::new();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let profile = store.upsert_profile("unified", &claude("A")).unwrap();
    let codex_blob = serde_json::to_vec(
        &json!({"tokens": {"access_token": "codex-at", "account_id": "acct-1"}}),
    )
    .unwrap();

    store
        .set_codex_secret(&codex(&codex_blob, "acct-1", "pro"), &profile.id)
        .unwrap();

    let saved = AccountStore::new(env.env.clone()).unwrap();
    assert_eq!(
        saved.secret(&profile.id).unwrap().unwrap().credentials_blob,
        claude("A").credentials_blob
    );
    let cx = saved
        .codex_secret(&profile.id)
        .unwrap()
        .expect("codex secret");
    assert_eq!(cx.auth_blob, codex_blob);
    assert_eq!(cx.account_id, "acct-1");
    assert_eq!(cx.plan_type, "pro");
}

#[test]
fn test_account_profile_roundtrips_hidden_codex_identity() {
    let mut profile = AccountProfile::new("id".into(), "name", "user@example.com");
    profile.codex_account_id = Some("acct-1".into());
    profile.codex_plan_type = "self_serve_business_prolite".into();
    let restored = AccountProfile::from_json(&profile.to_json()).unwrap();
    assert_eq!(restored.codex_account_id.as_deref(), Some("acct-1"));
    assert_eq!(restored.codex_plan_type, "self_serve_business_prolite");
}

#[test]
fn test_codex_auth_snapshot_can_be_written_atomically() {
    let env = TestEnv::new();
    let raw = serde_json::to_vec(&json!({"tokens": {"access_token": "at", "account_id": "acct"}}))
        .unwrap();
    let io = CodexConfigIO::new(env.home.clone());
    io.write_auth(&raw).unwrap();
    assert_eq!(io.read_auth().unwrap().raw_blob, raw);
}

#[test]
fn test_codex_capture_merges_into_existing_nickname() {
    let env = TestEnv::new();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let claude_p = store.upsert_profile("same-account", &claude("A")).unwrap();
    let cx = codex(b"{\"tokens\":{}}", "acct-merge", "pro");

    let merged = store.upsert_codex_profile("same-account", &cx).unwrap();

    assert_eq!(merged.id, claude_p.id);
    assert_eq!(store.file.accounts.len(), 1);
    assert_eq!(
        store.codex_secret(&merged.id).unwrap().unwrap().account_id,
        "acct-merge"
    );
}

#[test]
fn test_codex_only_account_is_not_a_claude_fallback() {
    let env = TestEnv::new();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let profile = store
        .upsert_codex_profile("codex-only", &codex(b"{\"tokens\":{}}", "acct-only", "pro"))
        .unwrap();
    assert!(!profile.has_claude_credentials);
}
