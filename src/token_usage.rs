//! setup-token(oauthToken 계정)의 사용률 — 1토큰 /v1/messages 응답 헤더로 읽는다.
//!
//! setup-token 은 `user:inference` 범위뿐이라 /api/oauth/usage 가 403(`user:profile` 필요)이다
//! (2026-12-22 실측). 대신 모든 /v1/messages 응답이 `anthropic-ratelimit-unified-{5h,7d}-utilization`
//! (0~1 비율)과 `-reset`(epoch 초)을 준다. Claude Code 도 이 헤더로 한도를 표시한다
//! (code.claude.com/docs/en/llm-gateway-protocol#response-headers).
//!
//! 요청은 가장 싼 모델에 max_tokens 1 — 구독 한도를 아주 조금 쓴다.

use crate::error::{Error, Result};
use crate::http::{self, FullResponse};
use crate::models::UsageSnapshot;
use std::time::Duration;

pub const ENDPOINT: &str = "https://api.anthropic.com/v1/messages";
pub const PROBE_MODEL: &str = "claude-haiku-4-5";

/// 토큰을 받아 (상태, 헤더, 본문). 시험이 네트워크 없이 주입한다.
pub type Transport = dyn Fn(&str) -> Result<FullResponse>;
/// 스레드 사이로 넘길 수 있는 transport — CLI 가 계정별로 동시에 조회할 때 쓴다.
pub type SyncTransport = dyn Fn(&str) -> Result<FullResponse> + Send + Sync;
pub type TransportRef<'a> = Option<&'a dyn Fn(&str) -> Result<FullResponse>>;

pub fn default_transport(token: &str) -> Result<FullResponse> {
    let auth = format!("Bearer {token}");
    let body = serde_json::to_vec(&serde_json::json!({
        "model": PROBE_MODEL,
        "max_tokens": 1,
        "messages": [{"role": "user", "content": "."}],
    }))?;
    http::post_with_headers(
        ENDPOINT,
        &[
            ("Authorization", &auth),
            ("anthropic-version", "2023-06-01"),
            ("anthropic-beta", "oauth-2025-04-20"),
            ("content-type", "application/json"),
        ],
        &body,
        Duration::from_secs(15),
    )
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn num(headers: &[(String, String)], name: &str) -> Option<f64> {
    header(headers, name)?.trim().parse().ok()
}

/// 헤더에서 5시간, 7일 창을 읽는다. 둘 다 없으면 None.
pub fn parse_headers(headers: &[(String, String)], now: f64) -> Option<UsageSnapshot> {
    let pct = |w: &str| {
        num(
            headers,
            &format!("anthropic-ratelimit-unified-{w}-utilization"),
        )
        .map(|u| u * 100.0)
    };
    let reset = |w: &str| num(headers, &format!("anthropic-ratelimit-unified-{w}-reset"));
    let (five, week) = (pct("5h"), pct("7d"));
    if five.is_none() && week.is_none() {
        return None;
    }
    Some(UsageSnapshot {
        five_hour_percent: five,
        five_hour_resets_at: reset("5h"),
        seven_day_percent: week,
        seven_day_resets_at: reset("7d"),
        fetched_at: now,
        scoped_limits: Vec::new(),
    })
}

/// 401/403 은 Err(Unauthorized). 429 도 헤더가 있으면 읽는다(한도 소진 응답이 가장 중요한 신호다).
pub fn fetch(token: &str, now: f64, transport: TransportRef<'_>) -> Result<Option<UsageSnapshot>> {
    if token.is_empty() {
        return Ok(None);
    }
    let (status, headers, _) = match transport {
        Some(t) => t(token)?,
        None => default_transport(token)?,
    };
    if status == 401 || status == 403 {
        return Err(Error::Unauthorized);
    }
    Ok(parse_headers(&headers, now))
}
