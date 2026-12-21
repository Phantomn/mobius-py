//! tests/test_daemon_integration.py 의 1:1 이식. 단언, 입력, 상수는 Python 판 그대로다.
//! 주입 지점: Daemon.usage_transport / fallback_checker.refresher / notifier, ClaudeConfigIO.gap.
mod common;

use common::{creds_blob, write_live, TestEnv};
use mobius::daemon::Daemon;
use mobius::error::Error;
use mobius::models::{AccountProfile, CredentialsSnapshot, RateLimitInfo};
use mobius::token_refresher::OAuthTokenRefresher;
use mobius::usage;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

const NOW: f64 = 1_700_000_000.0;
const RESET_EPOCH: f64 = 1700028000.0; // 2023-11-15T06:00:00Z

type UsageT = Option<Box<usage::Transport>>;

/// Python FakeRefresher 의 대응: 항상 같은 회전 토큰을 돌려주는 refresh 서버.
/// (access "rotated", refresh "rot2", 만료 now+3600s, refresh 만료 now+9_000_000s, scopes ["s"])
fn fake_refresher() -> OAuthTokenRefresher {
    OAuthTokenRefresher::with_transport(Box::new(|_body| {
        let v = json!({
            "access_token": "rotated", "refresh_token": "rot2",
            "expires_in": 3600, "refresh_token_expires_in": 9_000_000, "scope": "s",
        });
        Ok((200, serde_json::to_vec(&v).unwrap()))
    }))
}

fn rate_limit_line() -> String {
    let v = json!({"error": "rate_limit",
        "message": {"content": [{"text": "You've hit your usage limit. resets 8am (Asia/Seoul)"}]},
        "timestamp": "2023-11-14T12:00:00.000Z"});
    format!("{}\n", serde_json::to_string(&v).unwrap())
}

fn spend_line() -> String {
    let v = json!({"error": "rate_limit",
        "message": {"content": [{"text": "You've hit your monthly spend limit."}]},
        "timestamp": "2023-11-14T12:00:00.000Z"});
    format!("{}\n", serde_json::to_string(&v).unwrap())
}

fn usage_ok() -> Vec<u8> {
    serde_json::to_vec(
        &json!({"five_hour": {"utilization": 12.0, "resets_at": "2023-11-15T06:00:00Z"}}),
    )
    .unwrap()
}

// 실제 소진 — 로그 hit 를 확인해 주는 응답. resets_at 은 NOW(2023-11-14T22:13:20Z)보다 미래여야 한다.
fn usage_exhausted() -> Vec<u8> {
    serde_json::to_vec(
        &json!({"five_hour": {"utilization": 100.0, "resets_at": "2023-11-15T06:00:00Z"}}),
    )
    .unwrap()
}

fn usage_pct(pct: f64) -> Vec<u8> {
    serde_json::to_vec(
        &json!({"five_hour": {"utilization": pct, "resets_at": "2023-11-15T06:00:00Z"}}),
    )
    .unwrap()
}

/// 상태 200 과 고정 본문을 돌려주는 transport.
fn ok_t(body: Vec<u8>) -> UsageT {
    Some(Box::new(move |_| Ok((200, body.clone()))))
}

/// 호출된 토큰을 기록하는 transport(Python 의 calls.append(token) 대응).
fn counting_t(body: Vec<u8>) -> (UsageT, Rc<RefCell<Vec<String>>>) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let c = calls.clone();
    let t: UsageT = Some(Box::new(move |tok| {
        c.borrow_mut().push(tok.to_string());
        Ok((200, body.clone()))
    }));
    (t, calls)
}

/// Python _boom: 네트워크 장애.
fn boom() -> UsageT {
    Some(Box::new(|_| Err(Error::Network("network down".into()))))
}

fn new_daemon(env: &TestEnv) -> Daemon {
    let mut d = Daemon::new(env.env.clone()).unwrap();
    d.switcher.io.gap = Duration::ZERO;
    d.notifier = Box::new(|_, _| {}); // 기본 notify-send 를 부르지 않는다
    d
}

/// write_live + 데몬 + 라이브 스냅샷으로 등록한 활성 계정 a.
fn live_daemon(env: &TestEnv) -> (Daemon, AccountProfile) {
    write_live(env, "A", "a@example.com");
    let mut d = new_daemon(env);
    let snap = d.switcher.io.read_live_snapshot().unwrap().unwrap();
    let a = d.store.upsert_profile("a", &snap).unwrap();
    d.store.set_active(Some(&a.id)).unwrap();
    (d, a)
}

fn b_snapshot() -> CredentialsSnapshot {
    CredentialsSnapshot {
        credentials_blob: creds_blob("B"),
        oauth_account: Some(json!({"emailAddress": "b@example.com"})),
    }
}

fn make_log(env: &TestEnv) -> PathBuf {
    let proj = env.projects_dir().join("p");
    std::fs::create_dir_all(&proj).unwrap();
    let log = proj.join("s.jsonl");
    std::fs::write(&log, "").unwrap();
    log
}

#[test]
fn daemon_clears_needs_reauth_when_usage_succeeds() {
    // upstream AppState.swift:377-381 — usage 200 = 토큰 살아있음 -> 딱지 자가 해제.
    let env = TestEnv::new();
    let (mut daemon, a) = live_daemon(&env);
    daemon.usage_transport = ok_t(usage_ok());
    daemon.store.set_needs_reauth(&a.id, true).unwrap();

    daemon.tick(NOW).unwrap();

    daemon.store.reload();
    assert!(!daemon.store.file.accounts[0].needs_reauth);
}

#[test]
fn daemon_keeps_needs_reauth_when_usage_401() {
    // 401 이면 여전히 죽음 — 해제하지 않는다.
    let env = TestEnv::new();
    let (mut daemon, a) = live_daemon(&env);
    daemon.usage_transport = Some(Box::new(|_| Ok((401, Vec::new()))));
    daemon.store.set_needs_reauth(&a.id, true).unwrap();

    daemon.tick(NOW).unwrap();

    daemon.store.reload();
    assert!(daemon.store.file.accounts[0].needs_reauth);
}

#[test]
fn daemon_skips_usage_for_healthy_accounts() {
    // 딱지 없는 계정엔 usage 조회를 하지 않는다 — 평시 네트워크 0.
    let env = TestEnv::new();
    let (mut daemon, _a) = live_daemon(&env);
    let (t, calls) = counting_t(usage_ok());
    daemon.usage_transport = t;

    daemon.tick(NOW).unwrap();

    assert!(calls.borrow().is_empty());
}

#[test]
fn daemon_rejects_hit_when_usage_says_not_exhausted() {
    // 전환 뒤 도착한 옛 계정의 한도 에러가 새 활성 계정에 기록되면 안 된다.
    let env = TestEnv::new();
    let (mut daemon, _a) = live_daemon(&env);
    daemon.usage_transport = ok_t(usage_ok()); // 실제로는 12% — 소진 아님
    let log = make_log(&env);
    daemon.tick(NOW).unwrap(); // prime

    std::fs::write(&log, rate_limit_line()).unwrap(); // 옛 계정 것인 지연 hit 도착
    daemon.tick(NOW).unwrap();

    daemon.store.reload();
    assert!(daemon.store.file.accounts[0].rate_limit.is_none());
}

#[test]
fn daemon_uses_usage_reset_time_not_log() {
    // 리셋 시각은 로그 파싱값이 아니라 usage API 가 준 실제 값을 쓴다.
    let env = TestEnv::new();
    let (mut daemon, _a) = live_daemon(&env);
    daemon.usage_transport = ok_t(usage_exhausted());
    let log = make_log(&env);
    daemon.tick(NOW).unwrap();
    std::fs::write(&log, rate_limit_line()).unwrap();
    daemon.tick(NOW).unwrap();

    daemon.store.reload();
    let rl = daemon.store.file.accounts[0].rate_limit.as_ref();
    assert!(rl.is_some());
    // usage_exhausted 의 resets_at 을 쓴다 — 로그의 "8am (Asia/Seoul)" 이 아니다.
    assert_eq!(rl.unwrap().resets_at, RESET_EPOCH);
}

#[test]
fn daemon_skips_usage_when_already_limited() {
    // 이미 기록이 있으면 후속 hit 에 usage 를 다시 조회하지 않는다(버스트 비용 0).
    let env = TestEnv::new();
    let (mut daemon, a) = live_daemon(&env);
    let (t, calls) = counting_t(usage_exhausted());
    daemon.usage_transport = t;
    daemon
        .store
        .update(&a.id, |p| {
            p.rate_limit = Some(RateLimitInfo::new(NOW + 3600.0, NOW, false, "claude"))
        })
        .unwrap();
    let log = make_log(&env);
    daemon.tick(NOW).unwrap();
    std::fs::write(&log, rate_limit_line()).unwrap();
    daemon.tick(NOW).unwrap();

    assert!(calls.borrow().is_empty());
}

// ---------- 판정 보류(UNKNOWN) — 트리거를 버리지 않는다 ----------

/// A(활성 라이브) 하나 + 프라이밍 끝난 로그 파일.
fn hit_daemon(env: &TestEnv, transport: UsageT) -> (Daemon, AccountProfile, PathBuf) {
    let (mut d, a) = live_daemon(env);
    d.usage_transport = transport;
    let log = make_log(env);
    d.tick(NOW).unwrap(); // prime
    (d, a, log)
}

#[test]
fn daemon_retries_hit_after_usage_failure() {
    // 조회 실패로 판정 못 한 hit 를 버리지 않는다.
    let env = TestEnv::new();
    let (mut d, _a, log) = hit_daemon(&env, boom());

    std::fs::write(&log, rate_limit_line()).unwrap();
    d.tick(NOW + 1.0).unwrap(); // 조회 실패 -> 기록 없음, 트리거 보관
    d.store.reload();
    assert!(d.store.file.accounts[0].rate_limit.is_none());
    assert!(d.has_pending_hit());

    d.usage_transport = ok_t(usage_exhausted());
    d.tick(NOW + 30.0).unwrap(); // 로그에 새 줄이 없어도 재판정된다

    d.store.reload();
    let rl = d.store.file.accounts[0].rate_limit.as_ref();
    assert!(rl.is_some() && rl.unwrap().resets_at == RESET_EPOCH);
    assert!(!d.has_pending_hit());
}

#[test]
fn daemon_holds_hit_arriving_inside_fetch_gate() {
    // 조회 간격 하한 안에 도착한 hit 도 버리지 않는다.
    let env = TestEnv::new();
    let (mut d, _a, log) = hit_daemon(&env, ok_t(usage_ok())); // 12% — 소진 아님

    std::fs::write(&log, rate_limit_line()).unwrap();
    d.tick(NOW + 1.0).unwrap(); // 1차 hit: 반증 -> 버림, 보류 없음
    assert!(!d.has_pending_hit());

    std::fs::write(&log, rate_limit_line() + &rate_limit_line()).unwrap();
    d.tick(NOW + 5.0).unwrap(); // 간격 하한(15초) 안 — 판정 불가 -> 보류
    d.store.reload();
    assert!(d.store.file.accounts[0].rate_limit.is_none());
    assert!(d.has_pending_hit());

    d.usage_transport = ok_t(usage_exhausted()); // 그 사이 진짜로 100% 가 됐다
    d.tick(NOW + 20.0).unwrap();

    d.store.reload();
    assert!(d.store.file.accounts[0].rate_limit.is_some());
}

#[test]
fn daemon_drops_pending_hit_after_ttl() {
    // TTL 이 지나면 조용히 버린다 — 확인 못 한 채 기록하면 오귀인 날조다(#19 재현).
    let env = TestEnv::new();
    let (mut d, _a, log) = hit_daemon(&env, boom());

    std::fs::write(&log, rate_limit_line()).unwrap();
    d.tick(NOW + 1.0).unwrap();
    assert!(d.has_pending_hit());

    d.tick(NOW + 1.0 + 15.0 * 60.0).unwrap();

    d.store.reload();
    assert!(!d.has_pending_hit());
    assert!(d.store.file.accounts[0].rate_limit.is_none());
}

#[test]
fn daemon_drops_pending_hit_when_active_changes() {
    // 활성이 바뀌면 보류를 버린다 — 비활성 계정 판정은 토큰 회전을 부른다.
    let env = TestEnv::new();
    let (mut d, _a, log) = hit_daemon(&env, boom());
    let b = d.store.upsert_profile("b", &b_snapshot()).unwrap();

    std::fs::write(&log, rate_limit_line()).unwrap();
    d.tick(NOW + 1.0).unwrap();
    assert!(d.has_pending_hit());

    // 라이브까지 실제로 스왑 (set_active 만 하면 reconcile 이 되돌린다)
    d.switcher.switch_to(&mut d.store, &b.id).unwrap();
    d.tick(NOW + 30.0).unwrap();

    assert!(!d.has_pending_hit());
    d.store.reload();
    assert!(d.store.file.accounts.iter().all(|p| p.rate_limit.is_none()));
}

// ---------- 월간 지출 한도 — 창이 아니라 spend 블록으로 판정 ----------

#[test]
fn daemon_ignores_spend_hit_when_windows_are_free() {
    // 월간 지출 한도 hit 는 그 자체로 "계정을 못 쓴다"의 증거가 아니다.
    let env = TestEnv::new();
    let (mut d, _a, log) = hit_daemon(&env, ok_t(usage_ok())); // 창 12% — 여유

    std::fs::write(&log, spend_line()).unwrap();
    d.tick(NOW + 1.0).unwrap();

    d.store.reload();
    assert!(d.store.file.accounts[0].rate_limit.is_none());
    assert!(!d.has_pending_hit());
}

#[test]
fn daemon_records_spend_hit_when_windows_exhausted() {
    // 진짜 창 소진과 겹치면 이 메시지가 창 소진을 가린다 — 무시하지 않고 확인한다.
    let env = TestEnv::new();
    let (mut d, _a, log) = hit_daemon(&env, ok_t(usage_exhausted()));

    std::fs::write(&log, spend_line()).unwrap();
    d.tick(NOW + 1.0).unwrap();

    d.store.reload();
    let rl = d.store.file.accounts[0].rate_limit.as_ref();
    assert!(rl.is_some());
    let rl = rl.unwrap();
    assert_eq!(rl.resets_at, RESET_EPOCH); // 24h 폴백이 아니라 창의 실제 리셋 시각
    assert!(!rl.model_scoped); // 지출 한도는 모델 전용 한도가 아니다(핀 예외 없음)
}

#[test]
fn daemon_ignores_model_scoped_limit() {
    // 모델 전용 주간 한도(Fable)는 계정 소진으로 기록하지 않는다.
    let scoped = serde_json::to_vec(&json!({
        "five_hour": {"utilization": 9.0, "resets_at": "2023-11-15T06:00:00Z"},
        "limits": [{"kind": "weekly_scoped", "percent": 100.0,
                    "resets_at": "2023-11-20T06:00:00Z",
                    "scope": {"model": {"display_name": "Fable"}}}],
    }))
    .unwrap();
    let env = TestEnv::new();
    let (mut d, _a, log) = hit_daemon(&env, ok_t(scoped));

    std::fs::write(&log, rate_limit_line()).unwrap();
    d.tick(NOW + 1.0).unwrap();

    d.store.reload();
    assert!(d.store.file.accounts[0].rate_limit.is_none());
    // 보류가 아니라 반증이어야 한다. 이 줄이 없으면 "계정 소진에 포함"으로 되돌려도 초록으로 남는다.
    assert!(!d.has_pending_hit());
}

// ---------- 임계값 선제 전환 ----------

/// A(활성 라이브) + B(폴백), 미리 전환 켜짐. 5분 싱크가 즉시 돌게 세팅.
fn advisory_daemon(
    env: &TestEnv,
    threshold: f64,
    auto: bool,
) -> (Daemon, AccountProfile, AccountProfile) {
    let (mut d, a) = live_daemon(env);
    d.fallback_checker.refresher = fake_refresher();
    let b = d.store.upsert_profile("b", &b_snapshot()).unwrap();
    d.store.set_active(Some(&a.id)).unwrap();
    d.store
        .set_advisory_config(Some(true), Some(threshold))
        .unwrap();
    d.store.set_auto_switch(auto).unwrap();
    std::fs::create_dir_all(env.projects_dir().join("p")).unwrap();
    (d, a, b)
}

#[test]
fn advisory_set_and_preswitch() {
    // 임계값 도달 -> advisory 세팅 -> 여유 있는 폴백으로 미리 전환.
    let env = TestEnv::new();
    let (mut d, _a, b) = advisory_daemon(&env, 90.0, true);
    // 활성 A는 92%, 후보 B는 10% (같은 transport 로 순차 응답)
    let responses = Rc::new(RefCell::new(vec![usage_pct(92.0), usage_pct(10.0)]));
    let r = responses.clone();
    d.usage_transport = Some(Box::new(move |_| {
        let mut r = r.borrow_mut();
        let body = if r.is_empty() {
            usage_pct(10.0)
        } else {
            r.remove(0)
        };
        Ok((200, body))
    }));

    d.tick(NOW).unwrap();

    d.store.reload();
    assert_eq!(
        d.store.file.active_account_id.as_deref(),
        Some(b.id.as_str())
    );
    assert!(d.store.file.auto_switched_from_primary);
}

#[test]
fn advisory_never_leaks_into_is_limited() {
    // advisory 는 소진이 아니다 — is_limited/rate_limit 에 절대 새면 안 된다.
    let env = TestEnv::new();
    let (mut d, a, _b) = advisory_daemon(&env, 90.0, false); // 전환은 막고 advisory 만 세우게
    d.usage_transport = ok_t(usage_pct(92.0));

    d.tick(NOW).unwrap();

    d.store.reload();
    let p = d.store.file.accounts.iter().find(|x| x.id == a.id).unwrap();
    assert!(p.advisory.is_some() && p.advisory.as_ref().unwrap().utilization == 92.0);
    assert!(p.rate_limit.is_none()); // 소진 기록은 만들지 않는다
    assert!(!p.is_limited(NOW)); // 표시, 엔진의 "쓸 수 없다" 신호는 그대로
    assert!(p.has_active_advisory(NOW));
}

#[test]
fn advisory_hysteresis_band_keeps_state() {
    // 밴드 내부(임계값-5 < util < 임계값)에서는 기존 상태를 유지한다.
    let env = TestEnv::new();
    let (mut d, _a, _b) = advisory_daemon(&env, 90.0, false);
    d.usage_transport = ok_t(usage_pct(92.0));
    d.tick(NOW).unwrap();
    d.store.reload();
    assert!(d.store.file.accounts[0].advisory.is_some());

    // 87% — 밴드 내부(85 < 87 < 90). 해제되면 안 된다.
    d.last_active_sync = f64::NEG_INFINITY;
    d.usage_transport = ok_t(usage_pct(87.0));
    d.tick(NOW + 1.0).unwrap();
    d.store.reload();
    assert!(d.store.file.accounts[0].advisory.is_some());

    // 84% — 밴드 아래(90-5=85 이하) -> 해제
    d.last_active_sync = f64::NEG_INFINITY;
    d.usage_transport = ok_t(usage_pct(84.0));
    d.tick(NOW + 2.0).unwrap();
    d.store.reload();
    assert!(d.store.file.accounts[0].advisory.is_none());
}

#[test]
fn advisory_off_by_default_no_network() {
    // 기본 꺼짐 — usage 를 조회하지 않는다.
    let env = TestEnv::new();
    let (mut d, _a) = live_daemon(&env);
    let (t, calls) = counting_t(usage_pct(99.0));
    d.usage_transport = t;
    std::fs::create_dir_all(env.projects_dir().join("p")).unwrap();

    d.tick(NOW).unwrap();

    assert!(!d.store.file.advisory_enabled);
    assert!(calls.borrow().is_empty());
}

#[test]
fn daemon_clears_expired_rate_limit() {
    // 리셋 지난 rateLimit 레코드는 지워진다 — 남으면 지난 한도를 계속 참조한다.
    let env = TestEnv::new();
    let (mut daemon, a) = live_daemon(&env);
    daemon
        .store
        .update(&a.id, |p| {
            p.rate_limit = Some(RateLimitInfo::new(NOW - 1.0, NOW - 100.0, false, "claude"))
        })
        .unwrap();

    daemon.tick(NOW).unwrap();

    daemon.store.reload();
    assert!(daemon.store.file.accounts[0].rate_limit.is_none());
}

#[test]
fn daemon_keeps_active_rate_limit() {
    // 아직 리셋 전인 레코드는 유지된다.
    let env = TestEnv::new();
    let (mut daemon, a) = live_daemon(&env);
    daemon
        .store
        .update(&a.id, |p| {
            p.rate_limit = Some(RateLimitInfo::new(NOW + 3600.0, NOW, false, "claude"))
        })
        .unwrap();

    daemon.tick(NOW).unwrap();

    daemon.store.reload();
    assert!(daemon.store.file.accounts[0].rate_limit.is_some());
}

#[test]
fn daemon_auto_switches_on_rate_limit() {
    // A(활성 라이브) + B(폴백) 등록
    let env = TestEnv::new();
    write_live(&env, "A", "a@example.com");
    let mut daemon = new_daemon(&env);
    daemon.fallback_checker.refresher = fake_refresher(); // 네트워크 차단
                                                          // 로그 hit 는 트리거일 뿐 — usage 가 실제 소진을 확인해야 기록, 전환된다.
    daemon.usage_transport = ok_t(usage_exhausted());
    let snap = daemon.switcher.io.read_live_snapshot().unwrap().unwrap();
    let a = daemon.store.upsert_profile("a", &snap).unwrap();
    let b = daemon.store.upsert_profile("b", &b_snapshot()).unwrap();
    daemon.store.set_active(Some(&a.id)).unwrap();

    let log = make_log(&env);

    daemon.tick(NOW).unwrap(); // 1틱: watcher prime + reconcile
    assert_eq!(
        daemon.store.file.active_account_id.as_deref(),
        Some(a.id.as_str())
    );

    std::fs::write(&log, rate_limit_line()).unwrap(); // 활성(A) 한도 소진 이벤트 발생
    daemon.tick(NOW).unwrap(); // 2틱: hit 감지 -> B로 자동 전환

    daemon.store.reload();
    assert_eq!(
        daemon.store.file.active_account_id.as_deref(),
        Some(b.id.as_str())
    );
    assert!(daemon.store.file.auto_switched_from_primary);
    // 라이브 자격증명이 B(회전됨)로 스왑됐는지
    let live: Value =
        serde_json::from_slice(&std::fs::read(env.credentials_file()).unwrap()).unwrap();
    assert_eq!(live["claudeAiOauth"]["accessToken"], "rotated");
}

// ---------- 폴백 토큰 선제 회전 ----------

/// A(활성 라이브) + access 만료 시각만 바꾼 폴백 B. refresh 호출 수를 센다.
fn sweep_daemon(env: &TestEnv, b_access_exp_ms: i64) -> (Daemon, AccountProfile, Rc<RefCell<u32>>) {
    let (mut d, _a) = live_daemon(env);
    let calls = Rc::new(RefCell::new(0u32));
    let c = calls.clone();
    d.fallback_checker.refresher = OAuthTokenRefresher::with_transport(Box::new(move |_body| {
        *c.borrow_mut() += 1;
        let v = json!({
            "access_token": "rotated", "refresh_token": "rot2",
            "expires_in": 3600, "refresh_token_expires_in": 9_000_000, "scope": "s",
        });
        Ok((200, serde_json::to_vec(&v).unwrap()))
    }));
    let blob = common::Blob::new("B")
        .expires_ms(b_access_exp_ms)
        .rte_ms(((NOW + 30.0 * 86400.0) * 1000.0) as i64) // refresh 토큰은 30일 남음
        .build();
    let snap = CredentialsSnapshot {
        credentials_blob: blob,
        oauth_account: Some(json!({"emailAddress": "b@example.com"})),
    };
    let b = d.store.upsert_profile("b", &snap).unwrap();
    (d, b, calls)
}

#[test]
fn sweep_rotates_fallback_with_expired_access_token() {
    let env = TestEnv::new();
    let (mut d, b, calls) = sweep_daemon(&env, ((NOW - 3600.0) * 1000.0) as i64);
    d.tick(NOW).unwrap();
    assert_eq!(*calls.borrow(), 1);
    let blob = d.store.secret(&b.id).unwrap().unwrap().credentials_blob;
    assert_eq!(
        mobius::credentials::access_token(&blob).as_deref(),
        Some("rotated")
    );
}

#[test]
fn sweep_skips_fallback_with_fresh_access_token() {
    let env = TestEnv::new();
    let (mut d, _b, calls) = sweep_daemon(&env, ((NOW + 5.0 * 3600.0) * 1000.0) as i64);
    d.tick(NOW).unwrap();
    assert_eq!(*calls.borrow(), 0);
}
