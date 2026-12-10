//! tests/test_ratelimit_parser.py 의 1:1 이식.

use mobius::ratelimit_parser::{self as rp, HitKind};
use serde_json::{json, Value};

const NOW: f64 = 1_700_000_000.0; // 2023-11-14 대략

/// Python line(text, error="rate_limit", ts=None) — error 가 None 이면 키를 넣지 않는다.
fn line_with(text: &str, error: Option<&str>, ts: Option<&str>) -> String {
    let mut obj = json!({"message": {"content": [{"type": "text", "text": text}]}});
    if let Some(e) = error {
        obj["error"] = json!(e);
    }
    if let Some(t) = ts {
        obj["timestamp"] = json!(t);
    }
    obj.to_string()
}

fn line(text: &str) -> String {
    line_with(text, Some("rate_limit"), None)
}

#[test]
fn exclusion_not_your_usage_limit() {
    assert!(rp::parse(
        &line("this is not your usage limit, resets 8am (Asia/Seoul)"),
        NOW
    )
    .is_none());
}

#[test]
fn non_candidate_returns_none() {
    // error 필드 없고 429 아니면 후보 아님 (P4 제외)
    assert!(rp::parse(
        &line_with("hit your usage limit resets 8am (Asia/Seoul)", None, None),
        NOW
    )
    .is_none());
}

/// ★ 월간 지출 한도는 **모델 전용 한도가 아니다.** model_scoped=true 로 표시하면 엔진의 "모델 전용 +
/// 사용자 핀이면 머문다" 예외가 걸려 계정 전체가 막혔는데도 그 계정에 머문다.
#[test]
fn p3_monthly_spend_is_its_own_kind_not_model_scoped() {
    let hit = rp::parse(&line("You've hit your monthly spend limit."), NOW).expect("hit");
    assert!(hit.resets_at.is_none());
    assert_eq!(hit.kind, HitKind::MonthlySpend);
    assert!(!hit.model_scoped);
    assert_eq!(hit.effective_resets_at(NOW), NOW + 24.0 * 3600.0);
}

#[test]
fn window_hit_default_kind() {
    let hit = rp::parse(
        &line("You've hit your usage limit. resets 8am (Asia/Seoul)"),
        NOW,
    )
    .expect("hit");
    assert_eq!(hit.kind, HitKind::Window);
}

#[test]
fn p1_time_only_rolls_to_future() {
    let hit = rp::parse(
        &line_with(
            "resets 8am (Asia/Seoul)",
            Some("rate_limit"),
            Some("2023-11-14T12:00:00.000Z"),
        ),
        NOW,
    )
    .expect("hit");
    let resets_at = hit.resets_at.expect("resets_at");
    // 8am KST 는 12:00Z(=21:00 KST) 이후이므로 익일로 굴러 미래여야 한다
    let reference = "2023-11-14T12:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second() as f64;
    assert!(resets_at > reference, "{resets_at} <= {reference}");
}

#[test]
fn p2_date_and_time() {
    let hit = rp::parse(
        &line_with(
            "resets Jul 13 at 8am (Asia/Seoul)",
            Some("rate_limit"),
            Some("2023-06-01T00:00:00Z"),
        ),
        NOW,
    )
    .expect("hit");
    assert!(hit.resets_at.is_some());
}

#[test]
fn p4_legacy_epoch() {
    let future = (NOW + 3600.0) as i64;
    let obj = json!({"text": format!("usage limit reached|{future}")}); // 후보 아님이지만 P4는 예외 인정
    let hit = rp::parse(&obj.to_string(), NOW).expect("hit");
    assert!((hit.resets_at.unwrap() - future as f64).abs() < 1.0);
}

#[test]
fn p4_epoch_ms() {
    let future_ms = ((NOW + 3600.0) * 1000.0) as i64;
    let hit = rp::parse(
        &json!({"text": format!("usage limit reached|{future_ms}")}).to_string(),
        NOW,
    )
    .expect("hit");
    assert!((hit.resets_at.unwrap() - (NOW + 3600.0)).abs() < 1.0);
}

#[test]
fn candidate_via_api_error_status() {
    let obj: Value = json!({"isApiErrorMessage": true, "apiErrorStatus": 429,
                            "message": {"content": [{"text": "resets 9pm (America/New_York)"}]}});
    assert!(rp::parse(&obj.to_string(), NOW).is_some());
}

#[test]
fn garbage_line() {
    assert!(rp::parse("not json", NOW).is_none());
    assert!(rp::parse(&line(""), NOW).is_none());
}

// 이하는 Python 판에 없던 선검사(may_matter)의 시험이다 — 선검사가 scan_line 의 결과를 바꾸면 안 된다.

#[test]
fn may_matter_never_filters_a_line_scan_line_would_use() {
    use mobius::ratelimit_parser::{may_matter, scan_line};
    let reference = 1_700_000_000.0;
    let epoch = 1_700_003_600;
    let lines = [
        format!(r#"{{"text":"usage limit reached|{epoch}"}}"#),
        format!(r#"{{"text":"Usage Limit Reached|{epoch}"}}"#), // 대소문자 변형도 P4 로 인정된다
        r#"{"error":"rate_limit","message":{"content":[{"text":"resets 9am (Asia/Seoul)"}]}}"#.to_string(),
        r#"{"isApiErrorMessage":true,"apiErrorStatus":429,"text":"hit your weekly limit, resets soon"}"#.to_string(),
        r#"{"type":"user","promptId":"p1","timestamp":"2026-12-10T05:00:00Z"}"#.to_string(),
        r#"{"type":"user","promptSource":"x","timestamp":"2026-12-10T05:00:00Z"}"#.to_string(),
    ];
    for l in &lines {
        let (hit, turn) = scan_line(l, reference);
        if hit.is_some() || turn.is_some() {
            assert!(may_matter(l), "선검사가 쓸모 있는 줄을 걸러냈다: {l}");
        }
    }
    // 무관한 줄은 걸러진다(비용을 아끼는 것이 목적)
    assert!(!may_matter(
        r#"{"type":"assistant","text":"a | b | usage limit | reached"}"#
    ));
}
