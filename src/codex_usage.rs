//! Codex ChatGPT 계정 사용량 조회.
//!
//! Codex CLI 가 사용하는 ChatGPT backend 경로를 읽는다. 응답 형식은 Codex 의
//! rate_limit.primary_window/secondary_window 구조에 맞추되, 알 수 없는 필드는 무시한다.

use crate::codex_config::CodexAuth;
use crate::error::{Error, Result};
use crate::http::{self, Response};
use crate::models::UsageSnapshot;
use crate::timeutil::iso_to_epoch;
use serde_json::Value;
use std::time::Duration;

pub const ENDPOINT: &str = "https://chatgpt.com/backend-api/wham/usage";

/// 전송 계층 — (access token, account id) 를 받아 (상태 코드, 본문).
pub type Transport = dyn Fn(&str, &str) -> Result<Response>;
/// 스레드 사이로 넘길 수 있는 transport — CLI 가 계정별로 동시에 조회할 때 쓴다.
pub type SyncTransport = dyn Fn(&str, &str) -> Result<Response> + Send + Sync;
/// 빌려 쓰는 transport(호출 한 번 동안만 산다) — fetch 인자용.
pub type TransportRef<'a> = Option<&'a dyn Fn(&str, &str) -> Result<Response>>;

#[derive(Clone, Debug, PartialEq)]
pub struct UsageWindow {
    pub name: String,
    pub used_percent: f64,
    pub resets_at: Option<f64>,
    pub window_minutes: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CodexUsageSnapshot {
    pub plan_type: Option<String>,
    pub windows: Vec<UsageWindow>,
    pub fetched_at: f64,
}

impl CodexUsageSnapshot {
    pub fn account_reset_after(&self, now: f64) -> Option<f64> {
        self.windows
            .iter()
            .filter_map(|w| match w.resets_at {
                Some(r) if w.used_percent >= 100.0 && r > now => Some(r),
                _ => None,
            })
            .fold(None, |acc: Option<f64>, r| {
                Some(acc.map_or(r, |a| a.max(r)))
            })
    }

    /// Codex 창을 CLI 공통 5시간/7일 사용량 모델로 정규화한다.
    pub fn as_usage_snapshot(&self) -> UsageSnapshot {
        let (mut five, mut seven) = ((None, None), (None, None));
        for w in &self.windows {
            match w.window_minutes {
                Some(300) => five = (Some(w.used_percent), w.resets_at),
                Some(m) if m == 7 * 24 * 60 => seven = (Some(w.used_percent), w.resets_at),
                _ => {}
            }
        }
        UsageSnapshot {
            five_hour_percent: five.0,
            five_hour_resets_at: five.1,
            seven_day_percent: seven.0,
            seven_day_resets_at: seven.1,
            fetched_at: self.fetched_at,
            scoped_limits: Vec::new(),
        }
    }
}

fn as_int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    }
}

fn window(name: &str, value: Option<&Value>) -> Option<UsageWindow> {
    let v = value?.as_object()?;
    let used = v.get("used_percent")?.as_f64()?;
    let resets_at = match v.get("reset_at") {
        Some(Value::String(s)) => iso_to_epoch(s),
        Some(n @ Value::Number(_)) => n.as_f64(),
        _ => None,
    };
    let minutes = as_int(v.get("window_minutes"))
        .or_else(|| as_int(v.get("limit_window_seconds")).map(|s| s.div_euclid(60)));
    Some(UsageWindow {
        name: name.to_string(),
        used_percent: used,
        resets_at,
        window_minutes: minutes,
    })
}

pub fn parse(data: &[u8], now: f64) -> Option<CodexUsageSnapshot> {
    let obj: Value = serde_json::from_slice(data).ok()?;
    let limits = obj.get("rate_limit")?.as_object()?;
    let windows: Vec<UsageWindow> = [
        ("primary", "primary_window"),
        ("secondary", "secondary_window"),
    ]
    .iter()
    .filter_map(|(name, key)| window(name, limits.get(*key)))
    .collect();
    if windows.is_empty() {
        return None;
    }
    let plan = obj
        .get("plan_type")
        .and_then(Value::as_str)
        .map(String::from);
    Some(CodexUsageSnapshot {
        plan_type: plan,
        windows,
        fetched_at: now,
    })
}

pub fn default_transport(token: &str, account_id: &str) -> Result<Response> {
    let auth = format!("Bearer {token}");
    http::get(
        ENDPOINT,
        &[("Authorization", &auth), ("ChatGPT-Account-Id", account_id)],
        Duration::from_secs(10),
    )
}

pub fn fetch(
    auth: &CodexAuth,
    now: f64,
    transport: TransportRef<'_>,
) -> Result<Option<CodexUsageSnapshot>> {
    let (status, data) = match transport {
        Some(t) => t(&auth.access_token, &auth.account_id)?,
        None => default_transport(&auth.access_token, &auth.account_id)?,
    };
    if status == 401 || status == 403 {
        return Err(Error::Unauthorized);
    }
    if status != 200 {
        return Ok(None);
    }
    Ok(parse(&data, now))
}
