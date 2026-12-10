//! tests/test_models.py 1:1 포팅.
use mobius::models::{
    AccountProfile, AccountsFile, RateLimitInfo, ScopedUsageLimit, UsageSnapshot,
};
use serde_json::json;

fn usage(
    five: Option<f64>,
    five_r: Option<f64>,
    week: Option<f64>,
    week_r: Option<f64>,
    scoped: Vec<ScopedUsageLimit>,
) -> UsageSnapshot {
    UsageSnapshot {
        five_hour_percent: five,
        five_hour_resets_at: five_r,
        seven_day_percent: week,
        seven_day_resets_at: week_r,
        fetched_at: 0.0,
        scoped_limits: scoped,
    }
}

#[test]
fn usage_exhaustion_none_when_under_limit() {
    assert!(!usage(Some(9.0), None, Some(16.0), None, vec![]).exhausted_account_window());
    assert!(!usage(None, None, None, None, vec![]).exhausted_account_window());
}

#[test]
fn usage_scoped_limit_is_not_account_exhaustion() {
    let s = usage(
        Some(3.0),
        None,
        None,
        None,
        vec![ScopedUsageLimit {
            label: "Fable".into(),
            percent: 100.0,
            resets_at: Some(77.0),
        }],
    );
    assert!(!s.exhausted_account_window());
    assert_eq!(s.account_reset_after(0.0), None);
}

#[test]
fn usage_latest_reset_wins() {
    let s = usage(Some(100.0), Some(500.0), Some(100.0), Some(200.0), vec![]);
    assert_eq!(s.account_reset_after(0.0), Some(500.0));
}

#[test]
fn usage_ignores_past_reset() {
    let s = usage(None, None, Some(100.0), Some(200.0), vec![]);
    assert!(s.exhausted_account_window());
    assert_eq!(s.account_reset_after(300.0), None);
    assert_eq!(
        usage(None, None, Some(100.0), None, vec![]).account_reset_after(0.0),
        None
    );
}

#[test]
fn lenient_decode_missing_keys() {
    // 실패기록 13: 없는 키가 있어도 기본값으로 디코드돼야 한다.
    let p = AccountProfile::from_json(&json!({"id": "1", "nickname": "n", "emailAddress": "e@x"}))
        .unwrap();
    assert!(p.organization_name.is_empty() && p.tier_description.is_empty());
    assert!(!p.needs_reauth && p.rate_limit.is_none());
    assert!(!p.has_desktop_snapshot && !p.user_pinned);

    let f = AccountsFile::from_json(&json!({})).unwrap();
    assert!(f.accounts.is_empty() && f.auto_switch_enabled);
    assert!(!f.auto_switched_from_primary);
}

#[test]
fn ratelimit_lenient_model_scoped_default() {
    let rl = RateLimitInfo::from_json(&json!({"resetsAt": 100.0, "recordedAt": 50.0})).unwrap();
    assert!(!rl.model_scoped);
}

#[test]
fn roundtrip() {
    let mut p = AccountProfile::new("1".into(), "n", "e@x");
    p.rate_limit = Some(RateLimitInfo::new(200.0, 100.0, true, "claude"));
    p.user_pinned = true;
    let p2 = AccountProfile::from_json(&p.to_json()).unwrap();
    assert_eq!(p2, p);
}

#[test]
fn is_limited_and_may_leave() {
    let now = 1000.0;
    let mut p = AccountProfile::new("1".into(), "n", "e@x");
    p.rate_limit = Some(RateLimitInfo::new(now + 500.0, now, true, "claude"));
    p.user_pinned = true;
    assert!(p.is_limited(now));
    // 모델 전용 한도 + 핀 -> 밀어내지 않는다
    assert!(!p.auto_switch_may_leave(now));
    p.user_pinned = false;
    assert!(p.auto_switch_may_leave(now));
    // 리셋 지난 뒤엔 제한 아님
    assert!(!p.is_limited(now + 1000.0));
}

#[test]
fn primary_and_active() {
    let a = AccountProfile::new("1".into(), "a", "a@x");
    let b = AccountProfile::new("2".into(), "b", "b@x");
    let f = AccountsFile {
        accounts: vec![a, b],
        active_account_id: Some("2".into()),
        ..Default::default()
    };
    // Python 의 `is`: 목록 안의 같은 객체인가.
    assert!(std::ptr::eq(f.primary().unwrap(), &f.accounts[0]));
    assert!(std::ptr::eq(f.active().unwrap(), &f.accounts[1]));
}

#[test]
fn auto_switch_source_roundtrips() {
    let f = AccountsFile {
        auto_switched_from_primary: true,
        auto_switched_source: Some("codex".into()),
        ..Default::default()
    };
    let restored = AccountsFile::from_json(&f.to_json()).unwrap();
    assert!(restored.auto_switched_from_primary);
    assert_eq!(restored.auto_switched_source.as_deref(), Some("codex"));
}
