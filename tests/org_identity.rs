//! tests/test_org_identity.py 1:1 포팅 — 같은 이메일의 팀/개인 조직을 별도 계정으로 구분한다.
mod common;
use common::{Live, TestEnv};
use mobius::claude_config::ClaudeConfigIO;
use mobius::models::AccountProfile;
use mobius::store::AccountStore;
use mobius::switcher::Switcher;
use serde_json::Value;
use std::fs;
use std::time::Duration;

fn io_for(env: &TestEnv) -> ClaudeConfigIO {
    let mut io = ClaudeConfigIO::new(env.env.clone());
    io.gap = Duration::ZERO;
    io
}

/// Python _capture: write_live 후 라이브 스냅샷을 upsert.
fn capture(
    env: &TestEnv,
    store: &mut AccountStore,
    io: &ClaudeConfigIO,
    name: &str,
    live: Live,
) -> AccountProfile {
    live.write(env);
    store
        .upsert_profile(name, &io.read_live_snapshot().unwrap().unwrap())
        .unwrap()
}

#[test]
fn same_email_different_org_are_two_profiles() {
    let env = TestEnv::new();
    let io = io_for(&env);
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let team = capture(
        &env,
        &mut store,
        &io,
        "team",
        Live::new("T", "me@x.com").org("Team").org_uuid("org-team"),
    );
    let personal = capture(
        &env,
        &mut store,
        &io,
        "personal",
        Live::new("P", "me@x.com")
            .org("Mine")
            .org_uuid("org-personal"),
    );
    assert_ne!(team.id, personal.id);
    let nicks: Vec<&str> = store
        .file
        .accounts
        .iter()
        .map(|a| a.nickname.as_str())
        .collect();
    assert_eq!(nicks, ["team", "personal"]);
    assert_ne!(
        store.secret(&team.id).unwrap().unwrap().credentials_blob,
        store
            .secret(&personal.id)
            .unwrap()
            .unwrap()
            .credentials_blob
    );
    // 같은 조직으로 다시 캡처하면 갱신(새 프로필 아님)
    let again = capture(
        &env,
        &mut store,
        &io,
        "team2",
        Live::new("T2", "me@x.com").org("Team").org_uuid("org-team"),
    );
    assert!(again.id == team.id && store.file.accounts.len() == 2);
}

#[test]
fn reconcile_picks_matching_org() {
    let env = TestEnv::new();
    let io = io_for(&env);
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let sw = Switcher::new(io.clone());
    let team = capture(
        &env,
        &mut store,
        &io,
        "team",
        Live::new("T", "me@x.com").org_uuid("org-team"),
    );
    let personal = capture(
        &env,
        &mut store,
        &io,
        "personal",
        Live::new("P", "me@x.com").org_uuid("org-personal"),
    );
    store.set_active(Some(&personal.id)).unwrap();
    Live::new("T3", "me@x.com").org_uuid("org-team").write(&env); // 외부에서 팀으로 재로그인
    sw.reconcile(&mut store).unwrap();
    assert_eq!(
        store.file.active_account_id.as_deref(),
        Some(team.id.as_str())
    );
    assert!(contains(
        &store.secret(&team.id).unwrap().unwrap().credentials_blob,
        b"at-T3"
    ));
    assert!(contains(
        &store
            .secret(&personal.id)
            .unwrap()
            .unwrap()
            .credentials_blob,
        b"at-P"
    ));
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn adopt_second_org_gets_distinct_nickname() {
    let env = TestEnv::new();
    let io = io_for(&env);
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let sw = Switcher::new(io);
    Live::new("T", "me@x.com")
        .org_uuid("orgteam1234")
        .write(&env);
    let first = sw.adopt_live_account_if_unregistered(&mut store).unwrap();
    Live::new("P", "me@x.com")
        .org_uuid("orgpers5678")
        .write(&env);
    let second = sw.adopt_live_account_if_unregistered(&mut store).unwrap();
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_ne!(first.id, second.id);
    assert!(first.nickname == "me" && second.nickname == "me-orgpers5");
}

#[test]
fn legacy_profile_backfilled_from_secret() {
    let env = TestEnv::new();
    let io = io_for(&env);
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let old = capture(
        &env,
        &mut store,
        &io,
        "personal",
        Live::new("P", "me@x.com").org_uuid("org-personal"),
    );
    // 구버전 accounts.json: organizationUUID 키 없음
    let mut data: Value = serde_json::from_slice(&fs::read(env.accounts_file()).unwrap()).unwrap();
    for a in data["accounts"].as_array_mut().unwrap() {
        a.as_object_mut()
            .unwrap()
            .shift_remove("organizationUUID")
            .expect("키가 있었어야 한다");
    }
    fs::write(env.accounts_file(), serde_json::to_vec(&data).unwrap()).unwrap();

    let mut store = AccountStore::new(env.env.clone()).unwrap();
    assert_eq!(store.file.accounts[0].organization_uuid, "org-personal");
    let team = capture(
        &env,
        &mut store,
        &io,
        "team",
        Live::new("T", "me@x.com").org_uuid("org-team"),
    );
    assert!(team.id != old.id && store.file.accounts.len() == 2);
}

#[test]
fn tier_falls_back_to_plan_and_seat() {
    let env = TestEnv::new();
    let io = io_for(&env);
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    Live::new("P", "me@x.com")
        .org_uuid("org-p")
        .tier("planDisplayName", "Ultra")
        .write(&env);
    assert_eq!(
        store
            .upsert_profile("personal", &io.read_live_snapshot().unwrap().unwrap())
            .unwrap()
            .tier_description,
        "Ultra"
    );
    Live::new("T", "me@x.com")
        .org_uuid("org-t")
        .tier("seatTier", "team_tier_1")
        .write(&env);
    assert_eq!(
        store
            .upsert_profile("team", &io.read_live_snapshot().unwrap().unwrap())
            .unwrap()
            .tier_description,
        "Team Tier 1"
    );
}

#[test]
fn blank_tier_backfilled_from_secret() {
    let env = TestEnv::new();
    let io = io_for(&env);
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    capture(
        &env,
        &mut store,
        &io,
        "personal",
        Live::new("P", "me@x.com")
            .org_uuid("org-p")
            .tier("planDisplayName", "Ultra"),
    );
    let mut data: Value = serde_json::from_slice(&fs::read(env.accounts_file()).unwrap()).unwrap();
    data["accounts"][0]["tierDescription"] = Value::String(String::new()); // 수정 전 코드가 저장한 빈 요금제
    fs::write(env.accounts_file(), serde_json::to_vec(&data).unwrap()).unwrap();
    assert_eq!(
        AccountStore::new(env.env.clone()).unwrap().file.accounts[0].tier_description,
        "Ultra"
    );
}
