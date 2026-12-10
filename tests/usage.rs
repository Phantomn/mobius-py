//! tests/test_usage.py 의 1:1 포팅.
mod common;

use mobius::error::{Error, Result};
use mobius::http::Response;
use mobius::usage;
use serde_json::json;
use std::cell::RefCell;

const NOW: f64 = 1_700_000_000.0;

fn bytes(v: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&v).unwrap()
}

#[test]
fn test_parse_five_and_seven() {
    let data = bytes(json!({
        "five_hour": {"utilization": 42, "resets_at": "2023-11-14T20:00:00Z"},
        "seven_day": {"utilization": 10.5, "resets_at": "2023-11-20T00:00:00Z"},
    }));
    let s = usage::parse(&data, NOW).unwrap();
    assert!(s.five_hour_percent == Some(42.0) && s.seven_day_percent == Some(10.5));
    assert!(s.five_hour_resets_at.is_some());
}

#[test]
fn test_parse_scoped_limits() {
    let data = bytes(json!({
        "five_hour": {"utilization": 1},
        "limits": [{"kind": "weekly_scoped", "percent": 88,
                    "scope": {"model": {"display_name": "Fable"}},
                    "resets_at": "2023-11-20T00:00:00Z"}],
    }));
    let s = usage::parse(&data, NOW).unwrap();
    assert!(s.scoped_limits.len() == 1 && s.scoped_limits[0].label == "Fable");
    assert_eq!(s.scoped_limits[0].percent, 88.0);
}

#[test]
fn test_parse_empty_returns_none() {
    assert!(usage::parse(b"{}", NOW).is_none());
}

#[test]
fn test_fetch_unauthorized() {
    common::TestEnv::new(); // 네트워크 차단 켬
    let blob = bytes(json!({"claudeAiOauth": {"accessToken": "t"}}));
    let t = |_tok: &str| -> Result<Response> { Ok((401, Vec::new())) };
    let r = usage::fetch(&blob, NOW, Some(&t));
    assert!(matches!(r, Err(Error::Unauthorized)), "got {r:?}");
}

#[test]
fn test_fetch_no_token_returns_none() {
    common::TestEnv::new();
    let t = |_tok: &str| -> Result<Response> { Ok((200, b"{}".to_vec())) };
    assert!(usage::fetch(b"{}", NOW, Some(&t)).unwrap().is_none());
}

/// fetch 는 주입된 transport 로만 나간다 — 기본 HTTP 경로를 타면 실패.
/// Python 판은 _default_transport 를 monkeypatch 해 AssertionError 를 던졌다.
/// 대응: TestEnv::new() 가 http::block_network() 를 켜므로 기본 경로(http::get)는 패닉한다.
/// 그러므로 주입 경로가 **실제로 호출됐고 토큰이 전달됐는지**를 단언한다.
#[test]
fn test_fetch_goes_through_injected_transport() {
    common::TestEnv::new();

    let seen: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let blob = bytes(json!({"claudeAiOauth": {"accessToken": "tok-abc"}}));
    let body = bytes(json!({"five_hour": {"utilization": 7}}));

    let t = |tok: &str| -> Result<Response> {
        seen.borrow_mut().push(tok.to_string());
        Ok((200, body.clone()))
    };
    let snap = usage::fetch(&blob, NOW, Some(&t)).unwrap();

    assert_eq!(*seen.borrow(), vec!["tok-abc".to_string()]); // 주입 경로가 실제로 호출됐고, 토큰이 전달됐다
    assert!(snap.is_some() && snap.unwrap().five_hour_percent == Some(7.0));
}
