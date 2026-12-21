//! 자격증명 blob(JSON) 파싱/재구성 (TokenRefresher.swift 의 CredentialBlob 포팅).
//!
//! blob 은 ~/.claude/.credentials.json 의 바이트다. 토큰은 claudeAiOauth 서브객체에 있으며(실측),
//! 평면 형태도 허용한다(관용성). expiresAt/refreshTokenExpiresAt 는 13자리 epoch ms.

use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct RefreshedTokens {
    pub access_token: String,
    /// 회전된 새 refresh 토큰 — 반드시 저장해야 한다.
    pub refresh_token: String,
    pub expires_at_ms: i64,
    pub refresh_token_expires_at_ms: Option<i64>,
    pub scopes: Option<Vec<String>>,
}

fn loads(blob: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(blob) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    }
}

fn token_dict(obj: &Map<String, Value>) -> &Map<String, Value> {
    obj.get("claudeAiOauth")
        .and_then(Value::as_object)
        .unwrap_or(obj)
}

fn ms_to_seconds(raw: Option<&Value>) -> Option<f64> {
    let n = raw?.as_f64()?; // Value::as_f64 은 숫자만 받는다(bool 제외)
    Some(if n > 1e12 { n / 1000.0 } else { n })
}

pub fn access_token(blob: &[u8]) -> Option<String> {
    let obj = loads(blob)?;
    token_dict(&obj)
        .get("accessToken")?
        .as_str()
        .map(String::from)
}

/// 빈 문자열은 손상/미완성 스냅샷 → None 으로 취급(재로그인 유도, 실패기록 14).
pub fn refresh_token(blob: &[u8]) -> Option<String> {
    let obj = loads(blob)?;
    token_dict(&obj)
        .get("refreshToken")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
}

pub fn scopes(blob: &[u8]) -> Vec<String> {
    let Some(obj) = loads(blob) else {
        return Vec::new();
    };
    match token_dict(&obj).get("scopes") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|s| {
                s.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| s.to_string())
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// access token 만료 시각(epoch 초). ms/s 양쪽 허용.
pub fn expires_at(blob: &[u8]) -> Option<f64> {
    let obj = loads(blob)?;
    ms_to_seconds(token_dict(&obj).get("expiresAt"))
}

/// 토큰이 속한 계정의 UUID. 계정이 엇갈린 사본을 걸러낼 때 쓴다.
pub fn account_uuid(blob: &[u8]) -> Option<String> {
    let obj = loads(blob)?;
    token_dict(&obj)
        .get("accountUuid")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
}

pub fn refresh_token_expires_at(blob: &[u8]) -> Option<f64> {
    let obj = loads(blob)?;
    ms_to_seconds(token_dict(&obj).get("refreshTokenExpiresAt"))
}

/// 네트워크 0 로컬 선검사: refresh 토큰이 **확실히** 만료됐는가.
/// 값이 없거나 미래면 false(죽었다고 단정하지 않음 — 오탐 방지).
pub fn is_refresh_token_expired(blob: &[u8], now: f64) -> bool {
    refresh_token_expires_at(blob).is_some_and(|exp| exp < now)
}

/// needsReauth 딱지를 내려도 되는가 — refresh 토큰이 **다른 값으로 교체**됐는가.
///
/// 딱지의 의미는 정확히 하나다: **저장된 *그* refresh 토큰이 폐기됐다.** 그러므로 그 토큰이 다른
/// 값으로 바뀌면 판정의 전제가 사라진다. 교체 경로는 성공한 refresh 또는 새 로그인뿐이고 둘 다
/// 살아있다는 증거다.
///
/// ★ **"저장 바이트가 바뀌면 해제"로 넓히지 말 것** — 활성 계정 스냅샷은 5분마다 무조건 되저장되고,
///   Claude 인증과 무관한 필드(mcpOAuth 등)만 바뀌어도 blob 은 달라진다(upstream 이슈 #14 리뷰).
///
/// 파싱 불가, 토큰 없음(빈 문자열 포함)이면 false — 모르면 딱지를 유지한다.
pub fn refresh_token_rotated(previous: Option<&[u8]>, next: &[u8]) -> bool {
    let Some(prev) = previous else { return false };
    match (refresh_token(prev), refresh_token(next)) {
        (Some(old), Some(new)) => old != new,
        _ => false,
    }
}

/// 갱신된 토큰을 blob 에 반영해 새 blob 바이트를 만든다(다른 필드 보존).
pub fn rebuild(blob: &[u8], tokens: &RefreshedTokens) -> Option<Vec<u8>> {
    let mut obj = loads(blob)?;
    {
        let nested = matches!(obj.get("claudeAiOauth"), Some(Value::Object(_)));
        let target = if nested {
            obj.get_mut("claudeAiOauth")
                .and_then(Value::as_object_mut)?
        } else {
            &mut obj
        };
        target.insert(
            "accessToken".into(),
            Value::String(tokens.access_token.clone()),
        );
        target.insert(
            "refreshToken".into(),
            Value::String(tokens.refresh_token.clone()),
        );
        target.insert("expiresAt".into(), Value::from(tokens.expires_at_ms));
        if let Some(ms) = tokens.refresh_token_expires_at_ms {
            target.insert("refreshTokenExpiresAt".into(), Value::from(ms));
        }
        if let Some(sc) = tokens.scopes.as_ref().filter(|s| !s.is_empty()) {
            target.insert("scopes".into(), Value::from(sc.clone()));
        }
    }
    serde_json::to_vec(&Value::Object(obj)).ok()
}
