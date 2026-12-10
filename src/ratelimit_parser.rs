//! 세션 로그(JSONL) 한 줄에서 rate-limit 이벤트를 찾는다 — RateLimitParser.swift 포팅.
//!
//! 1. 라인을 JSON 으로 디코드 (실패 시 스킵).
//! 2. error=="rate_limit" (또는 isApiErrorMessage && apiErrorStatus==429) 인 라인만 후보.
//!    레거시 pipe-epoch(P4)만 예외적으로 구조화 필드 없이 인정.
//! 3. message.content[].text 를 이어붙여 패턴 P1~P5 로 분류.
//!    ★ "not your usage limit" 포함 시 반드시 제외 — 서버측 제한은 계정 한도가 아니다(최우선).
//! 4. 리셋 시각은 괄호 안 IANA TZ 기준으로 해석하고, 라인 timestamp 와 비교해 과거면 익일/익년으로 굴린다.

use crate::timeutil::{from_f64, iso_to_epoch, ts_to_f64};
use jiff::{civil::DateTime, tz::TimeZone};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

fn re(p: &str) -> Regex {
    Regex::new(&format!("(?i){p}")).expect("정규식 상수")
}

// P1/P5 시각형: "resets 7:30pm (Asia/Seoul)"
static TIME_ONLY: LazyLock<Regex> =
    LazyLock::new(|| re(r"resets?\s+(?:at\s+)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)\s*\(([^)]+)\)"));
// P2 날짜형: "resets Jul 13 at 8am (Asia/Seoul)"
static DATE_AND_TIME: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"resets?\s+(?:at\s+)?([A-Za-z]{3})\s+(\d{1,2})\s+at\s+(\d{1,2})(?::(\d{2}))?\s*(am|pm)\s*\(([^)]+)\)",
    )
});
// P3 월간 지출 한도 — 리셋 시각 없음
static MONTHLY_SPEND: LazyLock<Regex> = LazyLock::new(|| re(r"hit your monthly spend limit"));
// P4 레거시 "usage limit reached|<epoch>"
static PIPE_EPOCH: LazyLock<Regex> = LazyLock::new(|| re(r"usage limit reached\|(\d{10,13})"));
// P5 미래 문구 변형 대비
static LENIENT: LazyLock<Regex> =
    LazyLock::new(|| re(r"hit your (?:usage|session|weekly)\s+limit\b.*\bresets?\b"));
static NOT_ACCOUNT: LazyLock<Regex> = LazyLock::new(|| re(r"not your usage limit"));

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// 이 hit 를 usage 스냅샷의 **어느 필드로 검증하는가.** 월간 지출 한도는 모델 전용 한도가 아니라는
/// 표식이기도 하다(판정 분기가 아니다 — daemon::verify_verdict 참조).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitKind {
    /// 5시간/7일 창.
    Window,
    /// 월간 지출 한도.
    MonthlySpend,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RateLimitHit {
    /// epoch 초. 없으면(월간 지출 등) None.
    pub resets_at: Option<f64>,
    /// ★ 모델 전용 한도(예: Fable 주간)인가. **월간 지출 한도는 여기 해당하지 않는다.**
    pub model_scoped: bool,
    pub kind: HitKind,
    /// --- 귀속 구간 (이슈 #19). 워처가 채운다. None 이면 복원 실패 → usage 검증 ---
    /// 이 요청이 자격증명에 묶였을 수 있는 **가장 이른** 시각(턴 시작).
    pub bound_at: Option<f64>,
    /// 이 라인이 기록된 시각 = 구간의 끝. hit 자체 타임스탬프는 **요청 시각이 아니라** 429 재시도가
    /// 끝난 시각이다(실측 2분 6초). 그래서 점이 아니라 구간으로 판정한다.
    pub observed_at: Option<f64>,
}

impl RateLimitHit {
    pub fn new(resets_at: Option<f64>) -> Self {
        Self {
            resets_at,
            model_scoped: false,
            kind: HitKind::Window,
            bound_at: None,
            observed_at: None,
        }
    }

    /// 리셋 시각 없는 이벤트의 보수적 폴백: now + 24시간.
    pub fn effective_resets_at(&self, now: f64) -> f64 {
        self.resets_at.unwrap_or(now + 24.0 * 3600.0)
    }
}

fn event_text(obj: &Value) -> String {
    if let Some(Value::Array(content)) = obj.get("message").and_then(|m| m.get("content")) {
        let joined = content
            .iter()
            .filter_map(|c| c.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            return joined;
        }
    }
    obj.get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn timestamp(obj: &Value) -> Option<f64> {
    iso_to_epoch(obj.get("timestamp")?.as_str()?)
}

fn is_candidate(obj: &Value) -> bool {
    obj.get("error").and_then(Value::as_str) == Some("rate_limit")
        || (obj.get("isApiErrorMessage") == Some(&Value::Bool(true))
            && obj.get("apiErrorStatus").and_then(Value::as_i64) == Some(429))
}

/// 벽시계 `hour24:minute` (초=0)를 `tz` 의 epoch 로. 모호/공백 시각은 compatible 규칙(Python zoneinfo fold=0 과 동일).
fn zoned_epoch(dt: DateTime, tz: &TimeZone) -> Option<f64> {
    Some(ts_to_f64(dt.to_zoned(tz.clone()).ok()?.timestamp()))
}

#[allow(clippy::too_many_arguments)]
fn resolve(
    month_abbr: Option<&str>,
    day: Option<&str>,
    hour: &str,
    minute: Option<&str>,
    meridiem: &str,
    tz_name: &str,
    reference: f64,
) -> Option<f64> {
    let hour12: i8 = hour.parse().ok()?;
    if !(1..=12).contains(&hour12) {
        return None;
    }
    let tz = TimeZone::get(tz_name).ok()?;
    let hour24 = (hour12 % 12)
        + if meridiem.eq_ignore_ascii_case("pm") {
            12
        } else {
            0
        };
    let minute_n: i8 = match minute {
        Some(m) => m.parse().ok()?,
        None => 0,
    };
    // shortcut: 기준 시각이 DST 겹침 시간대의 두 번째 발생일 때(fold=1) Python 은 그 fold 를 이어받지만
    // 여기서는 항상 첫 발생으로 푼다 — 해당 시각 1시간짜리 모호성이라 무시, 걸리면 fold 를 따로 추적.
    let ref_dt = from_f64(reference)?.to_zoned(tz.clone());

    if let (Some(mon), Some(d)) = (month_abbr, day) {
        let month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(mon))? as i8 + 1;
        let day_n: i8 = d.parse().ok()?;
        let year = ref_dt.year();
        let cand = zoned_epoch(
            DateTime::new(year, month, day_n, hour24, minute_n, 0, 0).ok()?,
            &tz,
        )?;
        if cand < reference {
            // 이미 지난 날짜 → 익년 (2/29 는 28 로)
            let next = DateTime::new(year + 1, month, day_n, hour24, minute_n, 0, 0)
                .or_else(|_| DateTime::new(year + 1, month, 28, hour24, minute_n, 0, 0))
                .ok()?;
            return zoned_epoch(next, &tz);
        }
        return Some(cand);
    }

    let date = ref_dt.date();
    let cand = zoned_epoch(date.at(hour24, minute_n, 0, 0), &tz)?;
    if cand <= reference {
        // 이미 지난 시각 → 익일 (벽시계 보존)
        return zoned_epoch(date.tomorrow().ok()?.at(hour24, minute_n, 0, 0), &tz);
    }
    Some(cand)
}

fn legacy_epoch_hit(text: &str, reference: f64) -> Option<RateLimitHit> {
    let raw = PIPE_EPOCH.captures(text)?.get(1)?.as_str();
    let mut epoch: f64 = raw.parse().ok()?;
    if raw.len() == 13 {
        epoch /= 1000.0;
    }
    (reference - 86_400.0 < epoch && epoch < reference + 7.0 * 86_400.0)
        .then(|| RateLimitHit::new(Some(epoch)))
}

/// 이 라인이 **턴의 시작**(사용자 입력)이면 그 시각, 아니면 None.
///
/// ★ 왜 필요한가 (이슈 #19 의 근본): 한도 에러 라인에는 계정이 적혀 있지 않고, 그 라인의 **자체
///   타임스탬프는 요청 시각이 아니다** — 429 재시도가 끝난 뒤에 찍힌다(실측 2026-08-15: 재시도 창 2분
///   6초, 쿨다운 120초보다 길다). 자격증명은 턴 시작에 묶이므로, 이 시각이 곧 "누구의 요청이었나" 의
///   좌표다. 워처가 파일별로 이 값을 이어 들고 hit 에 붙인다.
///
/// 판별: type=="user" 이면서 tool_result 가 아니고(도구 결과 주입이 아님) prompt 메타가 붙은 라인.
pub fn turn_start_at(obj: &Value) -> Option<f64> {
    if obj.get("type").and_then(Value::as_str) != Some("user") {
        return None;
    }
    if obj.get("toolUseResult").is_some_and(|v| !v.is_null()) {
        return None;
    }
    let has_prompt = ["promptSource", "promptId"]
        .iter()
        .any(|k| obj.get(k).is_some_and(crate::models::truthy));
    if !has_prompt {
        return None;
    }
    timestamp(obj)
}

/// 한 줄을 **1회만** 디코드해 (hit, 턴 시작 시각) 을 함께 돌려준다.
pub fn scan_line(line: &str, now: f64) -> (Option<RateLimitHit>, Option<f64>) {
    let Ok(obj) = serde_json::from_str::<Value>(line) else {
        return (None, None);
    };
    if !obj.is_object() {
        return (None, None);
    }
    let mut hit = parse_obj(&obj, now);
    if let Some(h) = hit.as_mut() {
        h.observed_at = timestamp(&obj);
    }
    (hit, turn_start_at(&obj))
}

pub fn parse(line: &str, now: f64) -> Option<RateLimitHit> {
    let obj: Value = serde_json::from_str(line).ok()?;
    obj.is_object().then(|| parse_obj(&obj, now)).flatten()
}

fn parse_obj(obj: &Value, now: f64) -> Option<RateLimitHit> {
    let text = event_text(obj);
    if text.is_empty() {
        return None;
    }
    // 제외 규칙 — 서버측 rate limit 은 계정 한도가 아니다 (최우선)
    if NOT_ACCOUNT.is_match(&text) {
        return None;
    }
    let reference = timestamp(obj).unwrap_or(now);

    if !is_candidate(obj) {
        return legacy_epoch_hit(&text, reference); // 구조화 필드 없으면 P4 만 인정
    }
    if MONTHLY_SPEND.is_match(&text) {
        // P3 월간 지출 — 리셋 시각 없음
        let mut h = RateLimitHit::new(None);
        h.kind = HitKind::MonthlySpend;
        return Some(h);
    }
    if let Some(m) = DATE_AND_TIME.captures(&text) {
        // P2 날짜+시각(주간)
        let g = |i| m.get(i).map(|x| x.as_str());
        if let Some(d) = resolve(g(1), g(2), g(3)?, g(4), g(5)?, g(6)?, reference) {
            return Some(RateLimitHit::new(Some(d)));
        }
    }
    if let Some(m) = TIME_ONLY.captures(&text) {
        // P1 시각만(세션)
        let g = |i| m.get(i).map(|x| x.as_str());
        if let Some(d) = resolve(None, None, g(1)?, g(2), g(3)?, g(4)?, reference) {
            return Some(RateLimitHit::new(Some(d)));
        }
    }
    if let Some(h) = legacy_epoch_hit(&text, reference) {
        return Some(h); // P4
    }
    if LENIENT.is_match(&text) {
        return Some(RateLimitHit::new(None)); // P5 시각 못 읽는 미래 변형 → 시각 없이 알림
    }
    None
}

/// 라인 전체를 JSON 으로 해석하기 전의 싼 선검사. scan_line 의 어떤 결과(hit, 턴 시작)도 아래 다섯
/// 표지 중 하나가 라인에 없으면 나올 수 없다 — 도구 결과처럼 수 MB 짜리 무관한 라인의 파싱을 건너뛴다.
pub fn may_matter(line: &str) -> bool {
    line.contains("rate_limit")
        || line.contains("isApiErrorMessage")
        || line.contains("promptSource")
        || line.contains("promptId")
        || has_legacy_pipe_marker(line)
}

/// 레거시 P4 표지 "usage limit reached|" (대소문자 무시). '|' 위치만 훑고 그 앞 19바이트를 비교한다 —
/// 라인 전체에 창을 밀며 비교하면 수백 MB 로그에서 CPU 가 수십 배 든다(실측).
fn has_legacy_pipe_marker(line: &str) -> bool {
    const PHRASE: &[u8] = b"usage limit reached";
    let b = line.as_bytes();
    line.match_indices('|')
        .any(|(i, _)| i >= PHRASE.len() && b[i - PHRASE.len()..i].eq_ignore_ascii_case(PHRASE))
}
