//! tests/test_credentials.py 1:1 포팅.
use mobius::credentials::{self, RefreshedTokens};
use serde_json::{json, Value};

/// Python blob(**oauth): 기본 필드에 덮어쓴 claudeAiOauth + mcpOAuth.
fn blob(over: &[(&str, Value)]) -> Vec<u8> {
    let mut base = json!({"accessToken": "at", "refreshToken": "rt", "expiresAt": 1900000000000i64,
                          "refreshTokenExpiresAt": 1900001000000i64, "scopes": ["s1", "s2"]});
    for (k, v) in over {
        base[*k] = v.clone();
    }
    serde_json::to_vec(&json!({"mcpOAuth": {"k": 1}, "claudeAiOauth": base})).unwrap()
}

#[test]
fn parse_wrapped_and_flat() {
    assert_eq!(credentials::access_token(&blob(&[])).as_deref(), Some("at"));
    let flat = serde_json::to_vec(&json!({"accessToken": "flat", "refreshToken": "r"})).unwrap();
    assert_eq!(credentials::access_token(&flat).as_deref(), Some("flat"));
}

#[test]
fn empty_refresh_token_is_none() {
    // 실패기록 14: 빈 refreshToken 은 손상 -> None
    assert_eq!(
        credentials::refresh_token(&blob(&[("refreshToken", json!(""))])),
        None
    );
    assert_eq!(
        credentials::refresh_token(&blob(&[])).as_deref(),
        Some("rt")
    );
}

#[test]
fn expires_at_ms_and_seconds() {
    assert_eq!(
        credentials::expires_at(&blob(&[("expiresAt", json!(1900000000000i64))])),
        Some(1900000000.0)
    );
    assert_eq!(
        credentials::expires_at(&blob(&[("expiresAt", json!(1900000000i64))])),
        Some(1900000000.0)
    );
}

#[test]
fn is_refresh_token_expired() {
    // 실측: refreshTokenExpiresAt 은 13자리 epoch ms (>1e12) -> 초로 환산
    let exp_sec: i64 = 1_900_000_000;
    let b = blob(&[("refreshTokenExpiresAt", json!(exp_sec * 1000))]);
    assert!(credentials::is_refresh_token_expired(
        &b,
        (exp_sec + 100) as f64
    ));
    assert!(!credentials::is_refresh_token_expired(
        &b,
        (exp_sec - 100) as f64
    ));
    // 값 없으면 죽었다고 단정 안 함
    let nb = serde_json::to_vec(&json!({"claudeAiOauth": {"accessToken": "a"}})).unwrap();
    assert!(!credentials::is_refresh_token_expired(&nb, 1e12));
}

#[test]
fn refresh_token_rotated() {
    // 딱지 해제 근거는 refresh 토큰 값의 교체뿐 — 그 외에는 보수적으로 유지.
    let a = blob(&[("refreshToken", json!("R0"))]);
    let b = blob(&[("refreshToken", json!("R1"))]);

    assert!(credentials::refresh_token_rotated(Some(&a), &b)); // 회전 = 살아있다는 증거

    // 같은 토큰인데 다른 필드만 바뀜 -> 유지.
    let same_rt = blob(&[
        ("refreshToken", json!("R0")),
        ("accessToken", json!("다름")),
    ]);
    assert!(!credentials::refresh_token_rotated(Some(&a), &same_rt));
    assert!(!credentials::refresh_token_rotated(Some(&a), &a));

    // 모르면 유지 — 이전 스냅샷 없음/파싱 불가/토큰 없음(빈 문자열 포함)
    assert!(!credentials::refresh_token_rotated(None, &b));
    assert!(!credentials::refresh_token_rotated(Some(b"not json"), &b));
    assert!(!credentials::refresh_token_rotated(Some(&a), b"not json"));
    assert!(!credentials::refresh_token_rotated(
        Some(&a),
        &blob(&[("refreshToken", json!(""))])
    ));
    assert!(!credentials::refresh_token_rotated(
        Some(&blob(&[("refreshToken", json!(""))])),
        &b
    ));
}

#[test]
fn rebuild_preserves_other_fields() {
    let b = blob(&[]);
    let t = RefreshedTokens {
        access_token: "NEW".into(),
        refresh_token: "NEWRT".into(),
        expires_at_ms: 123,
        refresh_token_expires_at_ms: Some(456),
        scopes: Some(vec!["z".into()]),
    };
    let out: Value = serde_json::from_slice(&credentials::rebuild(&b, &t).unwrap()).unwrap();
    assert_eq!(out["mcpOAuth"], json!({"k": 1})); // 다른 필드 보존
    assert_eq!(out["claudeAiOauth"]["accessToken"], json!("NEW"));
    assert_eq!(out["claudeAiOauth"]["refreshToken"], json!("NEWRT"));
    assert_eq!(out["claudeAiOauth"]["expiresAt"], json!(123));
    assert_eq!(out["claudeAiOauth"]["refreshTokenExpiresAt"], json!(456));
    assert_eq!(out["claudeAiOauth"]["scopes"], json!(["z"]));
}
