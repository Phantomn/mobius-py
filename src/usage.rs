//! Claude OAuth usage 엔드포인트 조회 — UsageFetcher.swift 포팅.
//!
//! 게이지 표시용. 저빈도로만 호출한다 — 상시 폴링 없음(계정 리스크 최소화).
//! 401/403 은 계정별 토큰으로 조회하므로 오귀인 불가.

use crate::credentials;
use crate::error::{Error, Result};
use crate::http::{self, Response};
use crate::models::{ScopedUsageLimit, UsageSnapshot};
use crate::timeutil::iso_to_epoch;
use serde_json::Value;
use std::time::Duration;

pub const ENDPOINT: &str = "https://api.anthropic.com/api/oauth/usage";

/// 전송 계층 — 토큰을 받아 (상태 코드, 본문). 시험이 네트워크 없이 주입한다.
pub type Transport = dyn Fn(&str) -> Result<Response>;
/// 스레드 사이로 넘길 수 있는 transport — CLI 가 계정별로 동시에 조회할 때 쓴다.
pub type SyncTransport = dyn Fn(&str) -> Result<Response> + Send + Sync;
/// 빌려 쓰는 transport(호출 한 번 동안만 산다) — fetch 인자용.
pub type TransportRef<'a> = Option<&'a dyn Fn(&str) -> Result<Response>>;

fn pct(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64) // 숫자만(bool 제외)
}

fn epoch(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_str).and_then(iso_to_epoch)
}

pub fn parse(data: &[u8], now: f64) -> Option<UsageSnapshot> {
    let obj: Value = serde_json::from_slice(data).ok()?;
    let obj = obj.as_object()?;

    let block = |key: &str| -> (Option<f64>, Option<f64>) {
        match obj.get(key).and_then(Value::as_object) {
            Some(b) => (pct(b.get("utilization")), epoch(b.get("resets_at"))),
            None => (None, None),
        }
    };
    let (five_pct, five_reset) = block("five_hour");
    let (week_pct, week_reset) = block("seven_day");

    let mut scoped = Vec::new();
    if let Some(Value::Array(limits)) = obj.get("limits") {
        for limit in limits {
            if limit.get("kind").and_then(Value::as_str) != Some("weekly_scoped") {
                continue;
            }
            let name = limit
                .get("scope")
                .and_then(|s| s.get("model"))
                .and_then(|m| m.get("display_name"))
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty());
            let Some(name) = name else { continue };
            scoped.push(ScopedUsageLimit {
                label: name.to_string(),
                percent: pct(limit.get("percent")).unwrap_or(0.0),
                resets_at: epoch(limit.get("resets_at")),
            });
        }
    }

    // 응답의 `spend` 블록은 **일부러 읽지 않는다** — 지출 한도 소진은 "계정을 못 쓴다"가 아니다
    // (플랜 창이 여유면 세션은 정상 동작한다). P3 로그 hit 도 창으로 교차 확인한다.
    if five_pct.is_none() && week_pct.is_none() && scoped.is_empty() {
        return None;
    }
    Some(UsageSnapshot {
        five_hour_percent: five_pct,
        five_hour_resets_at: five_reset,
        seven_day_percent: week_pct,
        seven_day_resets_at: week_reset,
        fetched_at: now,
        scoped_limits: scoped,
    })
}

pub fn default_transport(token: &str) -> Result<Response> {
    let auth = format!("Bearer {token}");
    http::get(
        ENDPOINT,
        &[
            ("Authorization", &auth),
            ("anthropic-beta", "oauth-2025-04-20"),
        ],
        Duration::from_secs(10),
    )
}

/// 200 이 아니거나 해석 실패면 Ok(None). 401/403 은 Err(Unauthorized), 전송 실패는 Err(Network).
pub fn fetch(
    credentials_blob: &[u8],
    now: f64,
    transport: TransportRef<'_>,
) -> Result<Option<UsageSnapshot>> {
    let Some(token) = credentials::access_token(credentials_blob).filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    let (status, data) = match transport {
        Some(t) => t(&token)?,
        None => default_transport(&token)?,
    };
    if status == 401 || status == 403 {
        return Err(Error::Unauthorized);
    }
    if status != 200 {
        return Ok(None);
    }
    Ok(parse(&data, now))
}
