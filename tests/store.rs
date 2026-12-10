//! tests/test_store.py 의 1:1 포팅.

mod common;
use common::{creds_blob, Blob, TestEnv};
use mobius::models::CredentialsSnapshot;
use mobius::store::AccountStore;
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn mode(p: &std::path::Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn snap_with(email: &str, tag: &str) -> CredentialsSnapshot {
    CredentialsSnapshot {
        credentials_blob: creds_blob(tag),
        oauth_account: Some(json!({
            "emailAddress": email,
            "organizationName": "Org",
            "organizationRateLimitTier": "default_claude_max_20x",
        })),
    }
}

fn snap() -> CredentialsSnapshot {
    snap_with("a@example.com", "A")
}

#[test]
fn test_upsert_and_perms() {
    let env = TestEnv::new();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let p = store.upsert_profile("alice", &snap()).unwrap();
    assert_eq!(p.tier_description, "Max 20x");
    // 0600 권한
    assert_eq!(mode(&env.accounts_file()), 0o600);
    assert_eq!(mode(&env.secret_file(&p.id)), 0o600);
    // 같은 이메일 재캡처 -> 중복 아님
    store.upsert_profile("alice2", &snap()).unwrap();
    assert_eq!(store.file.accounts.len(), 1);
    assert_eq!(store.file.accounts[0].nickname, "alice2");
}

#[test]
fn test_secret_roundtrip() {
    let env = TestEnv::new();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let p = store.upsert_profile("a", &snap()).unwrap();
    let got = store.secret(&p.id).unwrap().expect("secret 이 있어야 한다");
    assert_eq!(got.credentials_blob, creds_blob("A"));
    assert_eq!(got.oauth_account.unwrap()["emailAddress"], "a@example.com");
}

#[test]
fn test_corrupt_backup() {
    // 실패기록 13: 손상 파일은 백업 후 raise (빈 스토어가 덮어써도 복구 가능)
    let env = TestEnv::new();
    let f = env.accounts_file();
    fs::create_dir_all(f.parent().unwrap()).unwrap();
    fs::write(&f, "{ this is : not json").unwrap();
    assert!(AccountStore::new(env.env.clone()).is_err());
    assert!(f.parent().unwrap().join("accounts.corrupt.json").exists());
}

#[test]
fn test_missing_file_empty_store() {
    let env = TestEnv::new();
    let store = AccountStore::new(env.env.clone()).unwrap();
    assert!(store.file.accounts.is_empty());
}

#[test]
fn test_set_primary_resets_flag() {
    let env = TestEnv::new();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let _a = store.upsert_profile("a", &snap_with("a@x", "A")).unwrap();
    let b = store.upsert_profile("b", &snap_with("b@x", "B")).unwrap();
    store
        .set_auto_switched_from_primary(true, "claude")
        .unwrap();
    store.set_primary(&b.id).unwrap();
    assert_eq!(store.file.accounts[0].id, b.id);
    assert!(!store.file.auto_switched_from_primary);
}

/// 딱지는 특정 refresh 토큰에 대한 판정 - 토큰이 바뀌면 해제된다.
/// 해제가 없으면 데몬 선제 스윕과 체커 양쪽에서 제외돼 딱지가 영구 고착한다.
#[test]
fn test_rotating_secret_clears_needs_reauth() {
    let env = TestEnv::new();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let p = store.upsert_profile("a", &snap()).unwrap();
    store.set_needs_reauth(&p.id, true).unwrap();
    assert!(store.file.accounts[0].needs_reauth);

    // 같은 blob 재저장 = 토큰 안 바뀜 -> 딱지 유지
    store.set_secret(&snap(), &p.id).unwrap();
    assert!(store.file.accounts[0].needs_reauth);

    // 새 blob = 토큰 회전/재로그인 -> 딱지 해제
    store
        .set_secret(&snap_with("a@example.com", "B"), &p.id)
        .unwrap();
    assert!(!store.file.accounts[0].needs_reauth);
    // 디스크에도 반영
    assert!(!AccountStore::new(env.env.clone()).unwrap().file.accounts[0].needs_reauth);
}

/// refresh 토큰이 그대로면 다른 바이트가 바뀌어도 딱지를 유지한다(upstream 이슈 #14 리뷰 회귀).
#[test]
fn test_secret_rewrite_keeps_reauth_when_refresh_token_unchanged() {
    let env = TestEnv::new();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let same_rt = "rt-FIXED";
    let oauth = json!({"emailAddress": "a@example.com"});
    let p = store
        .upsert_profile(
            "a",
            &CredentialsSnapshot {
                credentials_blob: Blob::new("A").refresh_token(same_rt).build(),
                oauth_account: Some(oauth.clone()),
            },
        )
        .unwrap();
    store.set_needs_reauth(&p.id, true).unwrap();

    // 토큰은 동일, 나머지 바이트만 다른 스냅샷 재저장 (라이브싱크가 하는 일)
    store
        .set_secret(
            &CredentialsSnapshot {
                credentials_blob: Blob::new("B").refresh_token(same_rt).build(),
                oauth_account: Some(oauth),
            },
            &p.id,
        )
        .unwrap();

    assert!(store.file.accounts[0].needs_reauth);
    assert!(AccountStore::new(env.env.clone()).unwrap().file.accounts[0].needs_reauth);
}

#[test]
fn test_reload_reflects_external_change() {
    let env = TestEnv::new();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    store.upsert_profile("a", &snap()).unwrap();
    // 외부 프로세스가 파일을 바꿈
    let mut other = AccountStore::new(env.env.clone()).unwrap();
    other.upsert_profile("b", &snap_with("b@x", "B")).unwrap();
    store.reload();
    assert_eq!(store.file.accounts.len(), 2);
}
