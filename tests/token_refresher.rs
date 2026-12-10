//! tests/test_token_refresher.py 의 1:1 포팅.
mod common;

use mobius::error::{Error, Result};
use mobius::http::Response;
use mobius::token_refresher::{self as tr, OAuthTokenRefresher, RefreshError};
use serde_json::{json, Value};

const NOW: f64 = 1_700_000_000.0;

fn bytes(v: Value) -> Vec<u8> {
    serde_json::to_vec(&v).unwrap()
}

#[test]
fn test_build_body() {
    let scopes = vec!["s1".to_string(), "s2".to_string()];
    let body: Value = serde_json::from_slice(&tr::build_body("myrt", &scopes)).unwrap();
    assert_eq!(body["grant_type"], "refresh_token");
    assert_eq!(body["refresh_token"], "myrt");
    assert_eq!(body["client_id"], tr::CLIENT_ID);
    assert_eq!(body["scope"], "s1 s2");
}

#[test]
fn test_parse_200_rotation() {
    let data = bytes(
        json!({"access_token": "AT", "refresh_token": "RT2", "expires_in": 3600,
                            "refresh_token_expires_in": 100, "scope": "a b"}),
    );
    let t = tr::parse_response(200, &data, NOW).unwrap();
    assert!(t.access_token == "AT" && t.refresh_token == "RT2");
    assert_eq!(t.expires_at_ms, (NOW * 1000.0) as i64 + 3600 * 1000);
    assert_eq!(
        t.refresh_token_expires_at_ms,
        Some((NOW * 1000.0) as i64 + 100 * 1000)
    );
    assert_eq!(t.scopes, Some(vec!["a".to_string(), "b".to_string()]));
}

#[test]
fn test_parse_invalid_grant() {
    let r = tr::parse_response(400, &bytes(json!({"error": "invalid_grant"})), NOW);
    assert_eq!(r.unwrap_err(), RefreshError::InvalidGrant);
}

#[test]
fn test_parse_other_4xx_is_transient() {
    // invalid_request(형식 거부)는 폐기가 아니라 transient — 실패기록 14
    let r = tr::parse_response(400, &bytes(json!({"error": "invalid_request"})), NOW);
    assert_eq!(r.unwrap_err(), RefreshError::Transient);
}

#[test]
fn test_parse_5xx_transient() {
    assert_eq!(
        tr::parse_response(503, b"", NOW).unwrap_err(),
        RefreshError::Transient
    );
}

#[test]
fn test_parse_malformed_200() {
    assert_eq!(
        tr::parse_response(200, b"{}", NOW).unwrap_err(),
        RefreshError::Malformed
    );
}

#[test]
fn test_refresh_with_injected_transport() {
    common::TestEnv::new();
    let data = bytes(json!({"access_token": "X", "refresh_token": "Y", "expires_in": 60}));
    let r =
        OAuthTokenRefresher::with_transport(Box::new(move |_body: &[u8]| -> Result<Response> {
            Ok((200, data.clone()))
        }));
    let t = r.refresh("rt", &["s".to_string()], NOW).unwrap();
    assert_eq!(t.access_token, "X");
}

#[test]
fn test_refresh_network_error_is_transient() {
    common::TestEnv::new();
    let boom = |_body: &[u8]| -> Result<Response> {
        Err(Error::Io(std::io::Error::other("network down")))
    };
    let r = OAuthTokenRefresher::with_transport(Box::new(boom));
    assert_eq!(
        r.refresh("rt", &["s".to_string()], NOW).unwrap_err(),
        RefreshError::Transient
    );
}
