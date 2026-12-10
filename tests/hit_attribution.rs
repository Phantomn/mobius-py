//! 이슈 #19 회귀 — hit 의 **귀속 구간**으로 주인을 가른다 (tests/test_hit_attribution.py 1:1 포팅).
//!
//! 2026-08-15 사고 로그 6줄을 그대로 재현한다. 결정적인 한 줄:
//!
//!     03:32:51.538Z  세션 D  USER-PROMPT      <- 요청이 자격증명에 묶인 하한
//!     03:33:37.091Z  세션 C  weekly limit     -> primary 에 기록 (여기서 전환 발생)
//!     03:33:54.486Z  세션 D  weekly limit     -> 폴백에 오기록
//!
//! 판정 규칙: 요청이 살아 있던 구간 [묶인 하한, 로그 기록 시각] 안에서 전환이 일어날 수 있었다면
//! 주인은 원리적으로 불확정 -> 기록하지 않고 usage 검증으로 넘긴다. 구간 안에 전환이 없었다면
//! 답은 하나뿐이므로 네트워크 0으로 기록한다.

mod common;

use common::{creds_blob, write_live, TestEnv};
use mobius::daemon::Daemon;
use mobius::error::Error;
use mobius::models::{AccountProfile, CredentialsSnapshot};
use mobius::timeutil::iso_to_epoch;
use mobius::token_refresher::OAuthTokenRefresher;
use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

fn epoch(iso: &str) -> f64 {
    iso_to_epoch(iso).expect("ISO 시각")
}

// 사고 당일 실측 타임스탬프
const PROMPT_D: &str = "2026-08-15T03:32:51.538Z";
const HIT_D: &str = "2026-08-15T03:33:54.486Z";
fn prime() -> f64 {
    epoch("2026-08-15T03:30:00.000Z")
}
/// C 의 hit 로 전환이 일어난 지점
fn switch_at() -> f64 {
    epoch("2026-08-15T03:33:40.000Z")
}

fn prompt_line(ts: &str) -> String {
    json!({
        "type": "user", "promptSource": "typed", "promptId": "p1",
        "message": {"role": "user", "content": [{"type": "text", "text": "계속"}]},
        "timestamp": ts,
    })
    .to_string()
        + "\n"
}

fn hit_line(ts: &str, text: &str) -> String {
    json!({
        "type": "assistant", "error": "rate_limit", "isApiErrorMessage": true,
        "apiErrorStatus": 429,
        "message": {"content": [{"type": "text", "text": text}]},
        "timestamp": ts,
    })
    .to_string()
        + "\n"
}

const WEEKLY: &str = "You've hit your weekly limit · resets 9pm (Asia/Seoul)";

fn append(path: &PathBuf, s: &str) {
    let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
    f.write_all(s.as_bytes()).unwrap();
}

/// test_daemon_integration.FakeRefresher 의 대응 — refresh 는 항상 성공한다.
fn fake_refresher() -> OAuthTokenRefresher {
    OAuthTokenRefresher::with_transport(Box::new(|_body| {
        let body = json!({
            "access_token": "rotated", "refresh_token": "rot2",
            "expires_in": 3600, "refresh_token_expires_in": 9_000_000, "scope": "s",
        });
        Ok((200, serde_json::to_vec(&body).unwrap()))
    }))
}

struct Fx {
    d: Daemon,
    primary: AccountProfile,
    fallback: AccountProfile,
    log: PathBuf,
}

impl Fx {
    fn rate_limited(&mut self, id: &str) -> bool {
        self.d.store.reload();
        self.d
            .store
            .file
            .accounts
            .iter()
            .find(|p| p.id == id)
            .unwrap()
            .rate_limit
            .is_some()
    }
    fn any_rate_limited(&mut self) -> bool {
        self.d.store.reload();
        self.d
            .store
            .file
            .accounts
            .iter()
            .any(|p| p.rate_limit.is_some())
    }
}

/// primary(A, 라이브 활성) + fallback(B), 프라이밍 끝난 로그 파일.
fn two_accounts(env: &TestEnv, log_name: &str) -> Fx {
    write_live(env, "A", "primary@example.com");
    let mut d = Daemon::new(env.env.clone()).unwrap();
    d.switcher.io.gap = Duration::ZERO;
    // usage 를 타면 즉시 드러난다 (귀속 경로는 네트워크 0)
    d.usage_transport = Some(Box::new(|_token| {
        Err(Error::Network("network down".into()))
    }));
    // 전환 직전 검증은 이 테스트의 관심사가 아니다
    d.fallback_checker.refresher = fake_refresher();
    d.notifier = Box::new(|_, _| {});
    let live = d.switcher.io.read_live_snapshot().unwrap().unwrap();
    let primary = d.store.upsert_profile("primary", &live).unwrap();
    let fallback = d
        .store
        .upsert_profile(
            "fallback",
            &CredentialsSnapshot {
                credentials_blob: creds_blob("B"),
                oauth_account: Some(json!({"emailAddress": "fb@example.com"})),
            },
        )
        .unwrap();
    d.store.set_active(Some(&primary.id)).unwrap();
    let proj = env.projects_dir().join("p");
    fs::create_dir_all(&proj).unwrap();
    let log = proj.join(log_name);
    fs::write(&log, "").unwrap();
    d.tick(prime()).unwrap(); // prime + 타임라인 첫 항목
    Fx {
        d,
        primary,
        fallback,
        log,
    }
}

/// 서브에이전트 로그 자리 — 부모 로그 옆 parent/subagents/agent-x.jsonl.
fn subagent_log(parent_log: &std::path::Path) -> PathBuf {
    let sub_dir = parent_log
        .parent()
        .unwrap()
        .join("parent")
        .join("subagents");
    fs::create_dir_all(&sub_dir).unwrap();
    sub_dir.join("agent-x.jsonl")
}

/// #19 본체 — 전환 뒤 도착했지만 전환 전에 시작된 요청은 새 계정에 기록되지 않는다.
#[test]
fn hit_spanning_a_switch_is_never_charged_to_the_new_account() {
    let env = TestEnv::new();
    let mut x = two_accounts(&env, "session-d.jsonl");

    fs::write(&x.log, prompt_line(PROMPT_D)).unwrap();
    x.d.tick(epoch(PROMPT_D) + 1.0).unwrap(); // 워처가 턴 시작을 본다

    let fb = x.fallback.id.clone();
    x.d.switcher.switch_to(&mut x.d.store, &fb).unwrap(); // 라이브까지 스왑
    x.d.tick(switch_at()).unwrap();

    append(&x.log, &hit_line(HIT_D, WEEKLY));
    x.d.tick(epoch(HIT_D) + 1.0).unwrap();

    assert!(
        !x.rate_limited(&fb),
        "멀쩡한 폴백이 소진으로 박히면 안 된다(#19)"
    );
    let pid = x.primary.id.clone();
    assert!(
        !x.rate_limited(&pid),
        "구간이 전환을 품었으면 기록하지 않는다"
    );
    assert!(
        x.d.has_pending_hit(),
        "불확정 hit 은 버리지 않고 usage 검증으로 넘긴다"
    );
}

/// 구간 안에 전환이 없으면 답은 하나 — 조회 없이 기록한다(평시 네트워크 0 유지).
#[test]
fn hit_without_a_switch_in_its_window_is_recorded_with_no_network() {
    let env = TestEnv::new();
    let mut x = two_accounts(&env, "session-d.jsonl");

    fs::write(&x.log, prompt_line("2026-08-15T03:31:00.000Z")).unwrap();
    x.d.tick(epoch("2026-08-15T03:31:01.000Z")).unwrap();
    append(&x.log, &hit_line("2026-08-15T03:33:06.000Z", WEEKLY)); // 실측 재시도 창 2분 6초
    x.d.tick(epoch("2026-08-15T03:33:07.000Z")).unwrap();

    let pid = x.primary.id.clone();
    assert!(x.rate_limited(&pid));
    assert!(!x.d.has_pending_hit(), "조회 없이 끝나야 한다");
}

/// 서브에이전트는 부모와 같은 프로세스 — 자기 파일의 프롬프트를 좌표로 쓰면 안 된다.
///
/// 실측(2026-08-22): 부모 턴 시작과 서브에이전트 프롬프트의 격차 p50 21분, 61건 중 57건이 재시도
/// 창을 넘는다. 자기 파일 기준이면 좌표가 전환 뒤로 밀려 #19 와 같은 방향으로 오귀인된다.
#[test]
fn subagent_hit_uses_the_parent_turn_as_its_binding_bound() {
    let env = TestEnv::new();
    let mut x = two_accounts(&env, "parent.jsonl");
    let sub_log = subagent_log(&x.log);
    fs::write(&sub_log, "").unwrap();

    // 부모 턴은 전환 전에 시작됐다. 서브에이전트는 전환 뒤에 스폰됐다.
    fs::write(&x.log, prompt_line("2026-08-15T03:31:00.000Z")).unwrap();
    x.d.tick(epoch("2026-08-15T03:31:01.000Z")).unwrap();

    let fb = x.fallback.id.clone();
    x.d.switcher.switch_to(&mut x.d.store, &fb).unwrap();
    x.d.tick(switch_at()).unwrap();

    fs::write(&sub_log, prompt_line("2026-08-15T03:33:45.000Z")).unwrap();
    x.d.tick(epoch("2026-08-15T03:33:46.000Z")).unwrap();
    append(&sub_log, &hit_line("2026-08-15T03:33:50.000Z", WEEKLY));
    x.d.tick(epoch("2026-08-15T03:33:51.000Z")).unwrap();

    assert!(
        !x.rate_limited(&fb),
        "부모 턴이 전환 전에 시작됐으므로 새 계정에 기록하면 안 된다"
    );
    assert!(x.d.has_pending_hit());
}

/// 부모 좌표를 쓴다는 것까지 검사한다 - "모르겠다"로 넘겨도 통과하면 안 된다.
///
/// 이 검사가 없으면 부모 조회를 없애도 초록이다(위 시험은 결과가 '기록 안 함'이라 포기와
/// 구분되지 않는다).
#[test]
fn subagent_hit_is_recorded_when_the_parent_turn_also_clears_the_switch() {
    let env = TestEnv::new();
    let mut x = two_accounts(&env, "parent.jsonl");
    let sub_log = subagent_log(&x.log);

    fs::write(&x.log, prompt_line("2026-08-15T03:31:00.000Z")).unwrap(); // 전환 없음
    x.d.tick(epoch("2026-08-15T03:31:01.000Z")).unwrap();
    fs::write(&sub_log, prompt_line("2026-08-15T03:31:20.000Z")).unwrap();
    x.d.tick(epoch("2026-08-15T03:31:21.000Z")).unwrap();
    append(&sub_log, &hit_line("2026-08-15T03:33:26.000Z", WEEKLY));
    x.d.tick(epoch("2026-08-15T03:33:27.000Z")).unwrap();

    let pid = x.primary.id.clone();
    assert!(
        x.rate_limited(&pid),
        "부모 좌표가 유효하면 조회 없이 기록된다"
    );
    assert!(!x.d.has_pending_hit());
}

/// P5(시각 못 읽는 변형) - 귀속이 확실해도 24시간을 날조하지 않는다.
#[test]
fn hit_without_a_reset_time_is_not_given_a_fabricated_24h_block() {
    let env = TestEnv::new();
    let mut x = two_accounts(&env, "session-d.jsonl");

    fs::write(&x.log, prompt_line("2026-08-15T03:31:00.000Z")).unwrap();
    x.d.tick(epoch("2026-08-15T03:31:01.000Z")).unwrap();
    append(
        &x.log,
        &hit_line(
            "2026-08-15T03:31:30.000Z",
            "You've hit your weekly limit, it resets soon",
        ),
    );
    x.d.tick(epoch("2026-08-15T03:31:31.000Z")).unwrap();

    assert!(!x.any_rate_limited());
    assert!(
        x.d.has_pending_hit(),
        "실제 리셋 시각은 API 만 안다 - 검증으로 넘긴다"
    );
}

/// 귀속 좌표를 못 얻으면(프라이밍으로 건너뛴 턴) 추측하지 않고 기존 검증 경로로 넘긴다.
#[test]
fn unrecoverable_binding_time_falls_back_to_usage_verification() {
    let env = TestEnv::new();
    let mut x = two_accounts(&env, "session-d.jsonl");

    fs::write(&x.log, hit_line(HIT_D, WEEKLY)).unwrap(); // 선행 턴 시작 라인 없음
    x.d.tick(epoch(HIT_D) + 1.0).unwrap();

    assert!(!x.any_rate_limited());
    assert!(x.d.has_pending_hit());
}
