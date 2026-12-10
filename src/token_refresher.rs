//! OAuth refresh 토큰으로 새 access 토큰 발급 — TokenRefresher.swift 포팅.
//!
//! 폴백(비활성) 계정의 로그인 생사 판정 + 토큰 회전 저장에 쓴다. **활성 계정은 절대 refresh 하지
//! 않는다**(claude 가 관리 → 동시 로테이션 = 세션 파괴) — 호출측(FallbackAuthChecker)이 차단.
//!
//! 상수와 요청 형식은 claude 바이너리 실측값이다:
//!   POST https://platform.claude.com/v1/oauth/token, Content-Type: application/json
//!   { grant_type, refresh_token, client_id, scope }
//!   200 → { access_token, refresh_token(회전), expires_in, refresh_token_expires_in?, scope? }
//!
//! ★ User-Agent 필수(실측): claude 와 같은 UA 로 맞춰 서버가 형식을 받아들이게 한다.
//! 판정: 200 = 살아있음(+토큰 회전), invalid_grant = 폐기(재로그인), 그 외 4xx/5xx/네트워크 = transient.

use crate::credentials::RefreshedTokens;
use crate::error::Result;
use crate::http::{self, Response};
use serde_json::{json, Value};
use std::time::Duration;

pub const ENDPOINT: &str = "https://platform.claude.com/v1/oauth/token";
pub const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub const USER_AGENT: &str = "claude-cli/2.1.208 (external, cli)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshError {
    /// refresh 토큰 폐기/만료 → 진짜 재로그인 필요 (확정 신호).
    InvalidGrant,
    /// 네트워크, 5xx, 기타 4xx → 일시적. 죽음으로 단정 금지.
    Transient,
    /// 200 인데 응답 파싱 실패.
    Malformed,
}

pub type Transport = dyn Fn(&[u8]) -> Result<Response>;

fn to_int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        _ => None,
    }
}

pub fn build_body(refresh_token: &str, scopes: &[String]) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLIENT_ID,
        "scope": scopes.join(" "),
    }))
    .expect("직렬화 불가능한 값이 없다")
}

/// 응답 판정(순수 — 시험으로 회전, invalid_grant, 5xx 를 검증).
pub fn parse_response(
    status: u16,
    data: &[u8],
    now: f64,
) -> std::result::Result<RefreshedTokens, RefreshError> {
    if status == 200 {
        let obj: Value = serde_json::from_slice(data).map_err(|_| RefreshError::Malformed)?;
        let at = obj
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or(RefreshError::Malformed)?;
        let rt = obj
            .get("refresh_token")
            .and_then(Value::as_str)
            .ok_or(RefreshError::Malformed)?;
        let now_ms = (now * 1000.0) as i64;
        let expires_in = to_int(obj.get("expires_in"))
            .filter(|n| *n != 0)
            .unwrap_or(3600);
        let rte = to_int(obj.get("refresh_token_expires_in")).map(|n| now_ms + n * 1000);
        let scopes = obj
            .get("scope")
            .and_then(Value::as_str)
            .map(|s| s.split(' ').map(String::from).collect());
        return Ok(RefreshedTokens {
            access_token: at.to_string(),
            refresh_token: rt.to_string(),
            expires_at_ms: now_ms + expires_in * 1000,
            refresh_token_expires_at_ms: rte,
            scopes,
        });
    }
    // invalid_grant = refresh 토큰 폐기 → 확정 죽음. 그 외 오류는 오탐 방지 위해 transient.
    if (400..=499).contains(&status) {
        let err = serde_json::from_slice::<Value>(data)
            .ok()
            .and_then(|v| v.get("error").cloned());
        if err.as_ref().and_then(Value::as_str) == Some("invalid_grant") {
            return Err(RefreshError::InvalidGrant);
        }
    }
    Err(RefreshError::Transient)
}

pub fn default_transport(body: &[u8]) -> Result<Response> {
    http::post(
        ENDPOINT,
        &[
            ("Content-Type", "application/json"),
            ("User-Agent", USER_AGENT),
        ],
        body,
        Duration::from_secs(30),
    )
}

#[derive(Default)]
pub struct OAuthTokenRefresher {
    transport: Option<Box<Transport>>,
}

impl OAuthTokenRefresher {
    pub fn new() -> Self {
        Self { transport: None }
    }

    pub fn with_transport(transport: Box<Transport>) -> Self {
        Self {
            transport: Some(transport),
        }
    }

    pub fn refresh(
        &self,
        refresh_token: &str,
        scopes: &[String],
        now: f64,
    ) -> std::result::Result<RefreshedTokens, RefreshError> {
        let body = build_body(refresh_token, scopes);
        let sent = match &self.transport {
            Some(t) => t(&body),
            None => default_transport(&body),
        };
        // 네트워크 실패 = 일시적
        let (status, data) = sent.map_err(|_| RefreshError::Transient)?;
        parse_response(status, &data, now)
    }
}
