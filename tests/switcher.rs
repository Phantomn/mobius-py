//! tests/test_switcher.py 의 1:1 포팅.
//! Python 판은 store 를 Switcher 가 쥐지만 Rust 판은 호출마다 &mut AccountStore 로 받는다.
mod common;

use common::{creds_blob, write_live, TestEnv};
use mobius::claude_config::ClaudeConfigIO;
use mobius::codex_config::CodexConfigIO;
use mobius::error::Error;
use mobius::models::{CodexCredentialsSnapshot, CredentialsSnapshot};
use mobius::store::AccountStore;
use mobius::switcher::Switcher;
use serde_json::{json, Value};
use std::fs;
use std::time::{Duration, Instant};

fn io_for(env: &TestEnv) -> ClaudeConfigIO {
    let mut io = ClaudeConfigIO::new(env.env.clone());
    io.gap = Duration::ZERO;
    io
}

fn live_creds(env: &TestEnv) -> Value {
    serde_json::from_slice(&fs::read(env.credentials_file()).unwrap()).unwrap()
}

fn codex_snap(access: &str, account_id: &str) -> CodexCredentialsSnapshot {
    CodexCredentialsSnapshot {
        auth_blob: format!(
            r#"{{"tokens":{{"access_token":"{access}","account_id":"{account_id}"}}}}"#
        )
        .into_bytes(),
        account_id: account_id.into(),
        plan_type: "pro".into(),
    }
}

/// A(활성 라이브) + B(폴백) 등록. 반환: (store, sw, id_a, id_b).
fn setup_two(env: &TestEnv) -> (AccountStore, Switcher, String, String) {
    write_live(env, "A", "a@example.com");
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let sw = Switcher::new(io_for(env));
    let a = store
        .upsert_profile("a", &sw.io.read_live_snapshot().unwrap().unwrap())
        .unwrap();
    // B 스냅샷 직접 등록
    let b_snap = CredentialsSnapshot {
        credentials_blob: creds_blob("B"),
        oauth_account: Some(json!({"emailAddress": "b@example.com"})),
    };
    let b = store.upsert_profile("b", &b_snap).unwrap();
    store.set_active(Some(&a.id)).unwrap();
    (store, sw, a.id, b.id)
}

#[test]
fn switch_swaps_live() {
    let env = TestEnv::new();
    let (mut store, sw, _id_a, id_b) = setup_two(&env);
    sw.switch_to(&mut store, &id_b).unwrap();
    let live = live_creds(&env);
    assert_eq!(live["claudeAiOauth"]["accessToken"], "at-B");
    assert_eq!(live["mcpOAuth"], json!({"x": "B"})); // 통째 스왑
    assert_eq!(store.file.active_account_id.as_deref(), Some(id_b.as_str()));
}

/// Python 판은 write_live_snapshot 을 monkeypatch 해 "첫 호출 실패, 롤백 호출 성공"을 만든다.
/// Rust 에는 그 주입 지점이 없어 진짜 쓰기 실패로 같은 순서를 만든다: ~/.claude.json 을 디렉터리로 바꾸면
/// 대상 기록은 자격증명 파일을 쓴 뒤 oauthAccount 패치에서 실패하고(Io 오류), 롤백은 자격증명 파일을
/// 되돌린다. 롤백이 없으면 라이브는 at-B 로 남는다.
#[test]
fn switch_rollback_on_write_failure() {
    let env = TestEnv::new();
    let (mut store, sw, _id_a, id_b) = setup_two(&env);
    fs::remove_file(env.claude_json()).unwrap();
    fs::create_dir(env.claude_json()).unwrap();

    let err = sw.switch_to(&mut store, &id_b).unwrap_err();
    assert!(matches!(err, Error::Io(_)), "got {err:?}");
    // 롤백으로 라이브는 A 유지
    assert_eq!(live_creds(&env)["claudeAiOauth"]["accessToken"], "at-A");
}

/// Python 판은 read_stable_live_snapshot 호출 여부를 monkeypatch 로 센다. Rust 에서는 안정 읽기가 두 읽기
/// 사이에 gap 만큼 잠들므로, gap 을 크게 두고 reconcile 이 gap 보다 빨리 끝나는지로 "호출 안 함"을 본다.
#[test]
fn reconcile_noop_when_unchanged() {
    let env = TestEnv::new();
    let (mut store, mut sw, _id_a, _id_b) = setup_two(&env);
    // 활성=A, 라이브=A, 시크릿 존재 → read_stable 호출조차 안 해야 함
    let gap = Duration::from_secs(2);
    sw.io.gap = gap;
    let t = Instant::now();
    sw.reconcile(&mut store).unwrap();
    assert!(
        t.elapsed() < gap,
        "read_stable_live_snapshot 이 호출됐다: {:?}",
        t.elapsed()
    );
}

#[test]
fn reconcile_adopts_external_login() {
    let env = TestEnv::new();
    let (mut store, sw, _id_a, id_b) = setup_two(&env);
    // 외부에서 B로 로그인 (라이브를 B로)
    write_live(&env, "B", "b@example.com");
    sw.reconcile(&mut store).unwrap();
    assert_eq!(store.file.active_account_id.as_deref(), Some(id_b.as_str()));
    assert!(!store.file.auto_switched_from_primary);
}

/// 라이브가 그 계정이면 claude 가 그 자격증명으로 동작 중 = 딱지 전제가 거짓.
#[test]
fn reconcile_clears_needs_reauth_on_live_account() {
    let env = TestEnv::new();
    let (mut store, sw, id_a, _id_b) = setup_two(&env);
    store.set_needs_reauth(&id_a, true).unwrap();
    // 라이브를 A 의 새 토큰으로 갱신(외부 재로그인)
    write_live(&env, "A2", "a@example.com");
    sw.reconcile(&mut store).unwrap();
    assert!(
        !store
            .file
            .accounts
            .iter()
            .find(|a| a.id == id_a)
            .unwrap()
            .needs_reauth
    );
}

#[test]
fn adopt_unregistered() {
    let env = TestEnv::new();
    write_live(&env, "A", "solo@example.com");
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let sw = Switcher::new(io_for(&env));
    let p = sw.adopt_live_account_if_unregistered(&mut store).unwrap();
    let p = p.expect("미등록 라이브 계정을 흡수해야 한다");
    assert_eq!(p.nickname, "solo");
    assert_eq!(store.file.active_account_id.as_deref(), Some(p.id.as_str()));
}

#[test]
fn switch_changes_codex_auth_for_unified_account() {
    let env = TestEnv::new();
    write_live(&env, "A", "a@example.com");
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let io = io_for(&env);
    let codex_io = CodexConfigIO::new(env.home.clone());
    let _a = store
        .upsert_profile("claude", &io.read_live_snapshot().unwrap().unwrap())
        .unwrap();
    let b = store
        .upsert_codex_profile("codex", &codex_snap("at-b", "acct-b"))
        .unwrap();
    codex_io
        .write_auth(br#"{"tokens":{"access_token":"at-a","account_id":"acct-a"}}"#)
        .unwrap();
    let sw = Switcher::new(io);

    sw.switch_to(&mut store, &b.id).unwrap();

    assert_eq!(codex_io.read_auth().unwrap().account_id, "acct-b");
    assert_eq!(store.file.active_account_id.as_deref(), Some(b.id.as_str()));
    assert_eq!(live_creds(&env)["claudeAiOauth"]["accessToken"], "at-A");
}

#[test]
fn switch_keeps_refreshed_codex_login() {
    let env = TestEnv::new();
    let (mut store, sw, id_a, id_b) = setup_two(&env);
    let codex_io = CodexConfigIO::new(env.home.clone());
    store
        .upsert_codex_profile("b", &codex_snap("at-old", "acct"))
        .unwrap();
    // 등록한 뒤 Codex CLI 가 토큰을 갱신했다.
    let fresh = codex_snap("at-new", "acct").auth_blob;
    codex_io.write_auth(&fresh).unwrap();

    sw.switch_to(&mut store, &id_b).unwrap();
    assert_eq!(codex_io.read_auth().unwrap().raw_blob, fresh);
    assert_eq!(store.codex_secret(&id_b).unwrap().unwrap().auth_blob, fresh);
    sw.switch_to(&mut store, &id_a).unwrap();
    assert_eq!(codex_io.read_auth().unwrap().raw_blob, fresh);
}

#[test]
fn reconcile_does_not_undo_codex_only_active_account() {
    let env = TestEnv::new();
    write_live(&env, "A", "a@example.com");
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let io = io_for(&env);
    let codex_io = CodexConfigIO::new(env.home.clone());
    store
        .upsert_profile("claude", &io.read_live_snapshot().unwrap().unwrap())
        .unwrap();
    let codex = store
        .upsert_codex_profile("codex", &codex_snap("at-b", "acct-b"))
        .unwrap();
    codex_io
        .write_auth(br#"{"tokens":{"access_token":"at-a","account_id":"acct-a"}}"#)
        .unwrap();
    let sw = Switcher::new(io);
    sw.switch_to(&mut store, &codex.id).unwrap();

    sw.reconcile(&mut store).unwrap();

    assert_eq!(
        store.file.active_account_id.as_deref(),
        Some(codex.id.as_str())
    );
}

#[test]
fn adopt_unregistered_codex_account() {
    let env = TestEnv::new();
    CodexConfigIO::new(env.home.clone())
        .write_auth(br#"{"tokens":{"access_token":"at","account_id":"acct-new"}}"#)
        .unwrap();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let sw = Switcher::new(io_for(&env));

    let profile = sw.adopt_codex_account_if_unregistered(&mut store).unwrap();

    let profile = profile.expect("미등록 Codex 계정을 흡수해야 한다");
    assert_eq!(profile.nickname, "account-acct-new");
    assert_eq!(
        store.codex_secret(&profile.id).unwrap().unwrap().account_id,
        "acct-new"
    );
}

#[test]
fn removed_live_codex_account_not_readopted_until_relogin() {
    let env = TestEnv::new();
    let codex_io = CodexConfigIO::new(env.home.clone());
    codex_io
        .write_auth(br#"{"tokens":{"access_token":"at","account_id":"acct-old"}}"#)
        .unwrap();
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let sw = Switcher::new(io_for(&env));
    let profile = sw
        .adopt_codex_account_if_unregistered(&mut store)
        .unwrap()
        .unwrap();

    sw.dismiss_live_codex(&mut store, profile.codex_account_id.as_deref())
        .unwrap();
    store.remove(&profile.id).unwrap();
    store.reload();

    assert!(sw
        .adopt_codex_account_if_unregistered(&mut store)
        .unwrap()
        .is_none());
    assert!(store.file.accounts.is_empty());

    codex_io
        .write_auth(br#"{"tokens":{"access_token":"at2","account_id":"acct-old"}}"#)
        .unwrap();
    assert!(sw
        .adopt_codex_account_if_unregistered(&mut store)
        .unwrap()
        .is_some());
}
