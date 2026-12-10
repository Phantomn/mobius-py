//! 시각 보조 — 모든 시각은 Python 판과 같이 epoch 초(f64)로 다룬다.

use jiff::{civil::DateTime, tz::TimeZone, Timestamp};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn ts_to_f64(ts: Timestamp) -> f64 {
    ts.as_nanosecond() as f64 / 1e9
}

pub fn from_f64(epoch: f64) -> Option<Timestamp> {
    Timestamp::from_nanosecond((epoch * 1e9) as i128).ok()
}

/// ISO-8601 문자열 → epoch 초. 오프셋이 없으면 Python `fromisoformat().timestamp()` 처럼 로컬 시각으로 본다.
pub fn iso_to_epoch(s: &str) -> Option<f64> {
    if let Ok(ts) = s.parse::<Timestamp>() {
        return Some(ts_to_f64(ts));
    }
    let dt: DateTime = s.parse().ok()?;
    Some(ts_to_f64(dt.to_zoned(TimeZone::system()).ok()?.timestamp()))
}

/// 로컬 시간대 strftime (Python `time.strftime(fmt, time.localtime(epoch))`).
pub fn local_fmt(epoch: f64, fmt: &str) -> String {
    match from_f64(epoch) {
        Some(ts) => ts.to_zoned(TimeZone::system()).strftime(fmt).to_string(),
        None => String::new(),
    }
}
