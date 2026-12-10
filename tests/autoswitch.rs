//! tests/test_autoswitch.py 의 1:1 포팅.
mod common;

use mobius::autoswitch::{AutoSwitchEngine, CandidateProbeAction, DecisionKind, SwitchReason};
use mobius::models::{AccountProfile, AccountsFile, AdvisoryRecord, RateLimitInfo};
use mobius::ratelimit_parser::{HitKind, RateLimitHit};

const NOW: f64 = 1000.0;

fn acct(id: &str) -> AccountProfile {
    AccountProfile::new(id.to_string(), id, &format!("{id}@x"))
}

fn make_file_with(
    active: &str,
    auto: bool,
    from_primary: bool,
    accounts: Vec<AccountProfile>,
) -> AccountsFile {
    AccountsFile {
        accounts,
        active_account_id: Some(active.to_string()),
        auto_switch_enabled: auto,
        auto_switched_from_primary: from_primary,
        ..AccountsFile::default()
    }
}

fn make_file() -> AccountsFile {
    make_file_with("a", true, false, vec![acct("a"), acct("b"), acct("c")])
}

fn make_file_accts(accounts: Vec<AccountProfile>) -> AccountsFile {
    make_file_with("a", true, false, accounts)
}

fn hit(resets_at: Option<f64>) -> RateLimitHit {
    RateLimitHit::new(resets_at)
}

fn rl(resets_at: f64, recorded_at: f64) -> RateLimitInfo {
    RateLimitInfo::new(resets_at, recorded_at, false, "claude")
}

#[test]
fn test_hit_switches_to_next_available() {
    let eng = AutoSwitchEngine::default();
    let d = eng.on_rate_limit_hit(&make_file(), &hit(Some(NOW + 3600.0)), NOW);
    assert!(d.kind == DecisionKind::SwitchTo && d.target_id.as_deref() == Some("b"));
    assert_eq!(d.reason, Some(SwitchReason::ActiveExhausted));
}

#[test]
fn test_cooldown_blocks_reswitch() {
    let mut eng = AutoSwitchEngine::default();
    eng.cooldown = 120.0;
    eng.note_switched(NOW);
    let d = eng.on_rate_limit_hit(&make_file(), &hit(Some(NOW + 3600.0)), NOW + 60.0);
    assert_eq!(d.kind, DecisionKind::None);
    let d2 = eng.on_rate_limit_hit(&make_file(), &hit(Some(NOW + 3600.0)), NOW + 200.0);
    assert_eq!(d2.kind, DecisionKind::SwitchTo);
}

#[test]
fn test_disabled_notifies_only() {
    let eng = AutoSwitchEngine::default();
    let f = make_file_with("a", false, false, vec![acct("a"), acct("b"), acct("c")]);
    let d = eng.on_rate_limit_hit(&f, &hit(Some(NOW + 10.0)), NOW);
    assert!(d.kind == DecisionKind::NotifyExhaustedOnly && d.target_id.as_deref() == Some("a"));
}

#[test]
fn test_all_exhausted_when_others_limited() {
    let mut b = acct("b");
    b.rate_limit = Some(rl(NOW + 5000.0, NOW));
    let mut c = acct("c");
    c.needs_reauth = true;
    let accts = vec![acct("a"), b, c];
    let eng = AutoSwitchEngine::default();
    let d = eng.on_rate_limit_hit(&make_file_accts(accts), &hit(Some(NOW + 10.0)), NOW);
    assert_eq!(d.kind, DecisionKind::AllExhausted);
}

#[test]
fn test_model_scoped_pinned_stays() {
    let mut a = acct("a");
    a.user_pinned = true;
    let eng = AutoSwitchEngine::default();
    let mut h = hit(None);
    h.model_scoped = true;
    let d = eng.on_rate_limit_hit(&make_file_accts(vec![a, acct("b")]), &h, NOW);
    assert_eq!(d.kind, DecisionKind::None);
}

/// 월간 지출 한도는 모델 전용 한도가 아니다 - 핀이어도 떠난다.
#[test]
fn test_monthly_spend_pinned_still_leaves() {
    let mut a = acct("a");
    a.user_pinned = true;
    let eng = AutoSwitchEngine::default();
    let mut h = hit(Some(NOW + 500.0));
    h.kind = HitKind::MonthlySpend;
    let d = eng.on_rate_limit_hit(&make_file_accts(vec![a, acct("b")]), &h, NOW);
    assert!(d.kind == DecisionKind::SwitchTo && d.target_id.as_deref() == Some("b"));
}

#[test]
fn test_ontick_primary_recovery() {
    let mut a = acct("a");
    a.rate_limit = Some(rl(NOW - 100.0, NOW - 200.0)); // primary 리셋 지남
    let f = make_file_with("b", true, true, vec![a, acct("b")]);
    let mut eng = AutoSwitchEngine::default();
    eng.margin = 60.0;
    let d = eng.on_tick(&f, NOW); // margin 지났으므로 복귀
    assert!(d.kind == DecisionKind::SwitchTo && d.target_id.as_deref() == Some("a"));
    assert_eq!(d.reason, Some(SwitchReason::PrimaryRecovered));
}

#[test]
fn test_ontick_no_recovery_when_manual() {
    let mut a = acct("a");
    a.rate_limit = Some(rl(NOW - 100.0, NOW - 200.0));
    let f = make_file_with("b", true, false, vec![a, acct("b")]); // 수동 전환 상태
    assert_eq!(
        AutoSwitchEngine::default().on_tick(&f, NOW).kind,
        DecisionKind::None
    );
}

// ---------- 임계값 선제 전환 (advisory) ----------

fn advisory(resets_at: f64, detected_at: f64, utilization: f64) -> AdvisoryRecord {
    AdvisoryRecord {
        utilization,
        resets_at,
        detected_at,
    }
}

fn default_advisory() -> AdvisoryRecord {
    advisory(NOW + 5000.0, NOW - 10.0, 92.0)
}

fn advised_file(user_pinned: bool, pinned_at: Option<f64>) -> AccountsFile {
    let mut a = acct("a");
    a.advisory = Some(default_advisory());
    a.user_pinned = user_pinned;
    a.pinned_at = pinned_at;
    make_file_accts(vec![a, acct("b")])
}

#[test]
fn test_advisory_switches_to_verified_candidate() {
    let d = AutoSwitchEngine::default().check_advisory(
        &advised_file(false, None),
        "a",
        Some("b"),
        false,
        NOW,
    );
    assert!(d.kind == DecisionKind::SwitchTo && d.target_id.as_deref() == Some("b"));
    assert_eq!(d.reason, Some(SwitchReason::ThresholdAdvisory));
}

/// 검증된 후보가 없으면 조용히 머문다 - 알림도 전환도 없음.
#[test]
fn test_advisory_stays_silent_without_candidate() {
    let d = AutoSwitchEngine::default().check_advisory(
        &advised_file(false, None),
        "a",
        None,
        false,
        NOW,
    );
    assert_eq!(d.kind, DecisionKind::None);
}

#[test]
fn test_advisory_notify_only_when_autoswitch_off() {
    let mut a = acct("a");
    a.advisory = Some(default_advisory());
    let f = make_file_with("a", false, false, vec![a, acct("b")]);
    let d = AutoSwitchEngine::default().check_advisory(&f, "a", None, false, NOW);
    assert!(d.kind == DecisionKind::NotifyAdvisoryOnly && d.target_id.as_deref() == Some("a"));
    // 같은 창을 이미 알렸으면 재알림 없음
    assert_eq!(
        AutoSwitchEngine::default()
            .check_advisory(&f, "a", None, true, NOW)
            .kind,
        DecisionKind::None
    );
}

/// 자동 전환 꺼짐 알림은 쿨다운보다 먼저 평가돼야 한다.
#[test]
fn test_advisory_notify_survives_cooldown() {
    let mut a = acct("a");
    a.advisory = Some(default_advisory());
    let mut eng = AutoSwitchEngine::default();
    eng.note_switched(NOW); // 쿨다운 진입
    let f = make_file_with("a", false, false, vec![a, acct("b")]);
    let d = eng.check_advisory(&f, "a", None, false, NOW);
    assert_eq!(d.kind, DecisionKind::NotifyAdvisoryOnly);
}

/// 경고를 보고 나서 돌아온 핀만 거부권을 갖는다.
#[test]
fn test_advisory_pin_after_warning_vetoes() {
    let f = advised_file(true, Some(NOW)); // detected_at=NOW-10 보다 나중
    assert_eq!(
        AutoSwitchEngine::default()
            .check_advisory(&f, "a", Some("b"), false, NOW)
            .kind,
        DecisionKind::None
    );
}

/// 경고 이전의 핀(또는 시각 없는 구버전 핀)은 거부권 없음.
#[test]
fn test_advisory_pin_before_warning_has_no_veto() {
    let f = advised_file(true, Some(NOW - 100.0));
    assert_eq!(
        AutoSwitchEngine::default()
            .check_advisory(&f, "a", Some("b"), false, NOW)
            .kind,
        DecisionKind::SwitchTo
    );
    let f2 = advised_file(true, None); // 구버전 파일
    assert_eq!(
        AutoSwitchEngine::default()
            .check_advisory(&f2, "a", Some("b"), false, NOW)
            .kind,
        DecisionKind::SwitchTo
    );
}

/// advisory 만 보고 떠난 경우(rate_limit 없음)에도 복귀 게이트가 걸려야 한다.
#[test]
fn test_ontick_recovery_blocked_by_advisory_alone() {
    let mut a = acct("a");
    a.advisory = Some(advisory(NOW + 5000.0, NOW - 10.0, 92.0)); // rate_limit 은 None
    let f = make_file_with("b", true, true, vec![a, acct("b")]);
    assert_eq!(
        AutoSwitchEngine::default().on_tick(&f, NOW).kind,
        DecisionKind::None
    );
}

/// 두 게이트 중 늦은 쪽을 지나야 복귀한다.
#[test]
fn test_ontick_recovery_uses_latest_gate() {
    let mut a = acct("a");
    a.rate_limit = Some(rl(NOW - 500.0, NOW - 600.0)); // 지남
    a.advisory = Some(advisory(NOW + 500.0, NOW - 10.0, 92.0)); // 아직
    let mut f = make_file_with("b", true, true, vec![a, acct("b")]);
    assert_eq!(
        AutoSwitchEngine::default().on_tick(&f, NOW).kind,
        DecisionKind::None
    );
    // 둘 다 지나면 복귀
    f.accounts[0].advisory = Some(advisory(NOW - 200.0, NOW - 10.0, 92.0));
    assert_eq!(
        AutoSwitchEngine::default().on_tick(&f, NOW).kind,
        DecisionKind::SwitchTo
    );
}

#[test]
fn test_probe_backoff() {
    let mut eng = AutoSwitchEngine::default();
    eng.candidate_probe_backoff = 900.0;
    assert!(eng.should_probe_candidates(None, NOW));
    assert!(!eng.should_probe_candidates(Some(NOW - 100.0), NOW));
    assert!(eng.should_probe_candidates(Some(NOW - 901.0), NOW));
}

#[test]
fn test_candidate_probe_action() {
    let act = AutoSwitchEngine::candidate_probe_action;
    // 만료 정보 없음/아직 유효 -> 저장 토큰으로 조회(refresh 0회)
    assert_eq!(
        act(None, NOW, None, 60.0),
        CandidateProbeAction::UseStoredToken
    );
    assert_eq!(
        act(Some(NOW + 10.0), NOW, None, 60.0),
        CandidateProbeAction::UseStoredToken
    );
    // 만료 + 쿨다운 안 -> 판정하지 않고 넘어감
    assert_eq!(
        act(Some(NOW - 10.0), NOW, Some(NOW - 30.0), 60.0),
        CandidateProbeAction::SkipCooldown
    );
    // 만료 + 쿨다운 경과 -> refresh 승격
    assert_eq!(
        act(Some(NOW - 10.0), NOW, Some(NOW - 100.0), 60.0),
        CandidateProbeAction::Escalate
    );
    assert_eq!(
        act(Some(NOW - 10.0), NOW, None, 60.0),
        CandidateProbeAction::Escalate
    );
}
