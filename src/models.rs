//! 데이터 모델 (Models.swift 포팅).
//!
//! ★ 관대 디코드(실패기록 13): 저장 구조에 필드를 추가해도 구버전 파일이 깨지지 않도록,
//! from_json 은 없는 키를 기본값으로 채운다. 날짜는 epoch 초(f64)로 통일 저장한다.
//! serde derive 대신 손으로 쓴 이유: Python 판이 `float(x)`, `bool(x)` 처럼 느슨하게 읽어 온
//! 기존 accounts.json 을 같은 규칙으로 읽어야 하기 때문이다.

use crate::error::{Error, Result};
use serde_json::{json, Map, Value};

// ---------- 느슨한 읽기 보조 (Python 의 float()/bool()/str() 규칙) ----------

fn req<'a>(d: &'a Value, k: &str) -> Result<&'a Value> {
    d.get(k)
        .ok_or_else(|| Error::Other(format!("필수 키 없음: {k}")))
}

pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|x| x != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn py_float(v: &Value) -> Result<f64> {
    match v {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| Error::Other("숫자 변환 실패".into())),
        Value::String(s) => s
            .trim()
            .parse()
            .map_err(|_| Error::Other(format!("float 변환 실패: {s}"))),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        _ => Err(Error::Other("float 변환 실패".into())),
    }
}

fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

fn get_bool(d: &Value, k: &str, default: bool) -> bool {
    d.get(k).map(truthy).unwrap_or(default)
}

fn get_str(d: &Value, k: &str, default: &str) -> String {
    d.get(k).map(py_str).unwrap_or_else(|| default.to_string())
}

fn opt_str(d: &Value, k: &str) -> Option<String> {
    d.get(k).filter(|v| truthy(v)).map(py_str)
}

fn opt_obj<T>(d: &Value, k: &str, f: impl Fn(&Value) -> Result<T>) -> Result<Option<T>> {
    match d.get(k) {
        Some(v) if truthy(v) => Ok(Some(f(v)?)),
        _ => Ok(None),
    }
}

// ---------- 모델 ----------

#[derive(Clone, Debug, PartialEq)]
pub struct RateLimitInfo {
    pub resets_at: f64,
    pub recorded_at: f64,
    /// 모델 전용 한도(예: Fable 주간)인가 — 계정 자체(5시간/주간)는 여유가 있을 수 있다.
    pub model_scoped: bool,
    pub source: String,
}

impl RateLimitInfo {
    pub fn new(resets_at: f64, recorded_at: f64, model_scoped: bool, source: &str) -> Self {
        Self {
            resets_at,
            recorded_at,
            model_scoped,
            source: source.to_string(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "resetsAt": self.resets_at,
            "recordedAt": self.recorded_at,
            "modelScoped": self.model_scoped,
            "source": self.source,
        })
    }

    pub fn from_json(d: &Value) -> Result<Self> {
        Ok(Self {
            resets_at: py_float(req(d, "resetsAt")?)?,
            recorded_at: py_float(req(d, "recordedAt")?)?,
            model_scoped: get_bool(d, "modelScoped", false),
            source: get_str(d, "source", "claude"),
        })
    }
}

/// 임계값 선제 경고 — **소진이 아니다.** rate_limit 과 같은 레코드에 플래그를 얹지 않고
/// 별도 필드로 두는 이유: 같은 레코드에 얹으면 모든 소비자가 그 플래그를 각자 알아야 하는
/// 버그 클래스가 된다(표시와 알림이 "소진"이라고 거짓말하게 된다).
#[derive(Clone, Debug, PartialEq)]
pub struct AdvisoryRecord {
    pub utilization: f64,
    /// 경고가 걸린 창의 리셋 시각 — 지나면 자동 무효(시간 게이트).
    pub resets_at: f64,
    /// 처음 경고가 올라온 시각. 수동 핀의 거부권 판정에 쓴다.
    pub detected_at: f64,
}

impl AdvisoryRecord {
    /// 경계에서 사용률이 오르내릴 때 경고가 깜빡이는 것을 막는 히스테리시스 폭(포인트).
    pub const HYSTERESIS: f64 = 5.0;

    pub fn to_json(&self) -> Value {
        json!({"utilization": self.utilization, "resetsAt": self.resets_at,
               "detectedAt": self.detected_at})
    }

    pub fn from_json(d: &Value) -> Result<Self> {
        Ok(Self {
            utilization: py_float(req(d, "utilization")?)?,
            resets_at: py_float(req(d, "resetsAt")?)?,
            detected_at: py_float(req(d, "detectedAt")?)?,
        })
    }

    pub fn should_set(utilization: f64, threshold: f64) -> bool {
        utilization >= threshold
    }

    /// 임계값 - 5 이하. 둘 사이(밴드 내부)면 set 도 clear 도 false → 기존 상태 유지.
    pub fn should_clear(utilization: f64, threshold: f64) -> bool {
        utilization <= threshold - Self::HYSTERESIS
    }
}

/// 계정이 Claude Code 에 자격을 넘기는 방식.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AccountKind {
    /// claude /login 자격 파일(~/.claude/.credentials.json)을 바꿔 끼운다.
    #[default]
    Oauth,
    /// `claude setup-token` 장기 토큰 — CLAUDE_CODE_OAUTH_TOKEN 으로 넘긴다.
    OauthToken,
    /// Anthropic Messages 호환 API(Raon 등) — ANTHROPIC_BASE_URL + ANTHROPIC_AUTH_TOKEN 으로 넘긴다.
    Api,
}

impl AccountKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oauth => "oauth",
            Self::OauthToken => "oauthToken",
            Self::Api => "api",
        }
    }

    /// 모르는 값은 oauth 로 읽는다(관대 디코드).
    pub fn parse(s: &str) -> Self {
        match s {
            "oauthToken" => Self::OauthToken,
            "api" => Self::Api,
            _ => Self::Oauth,
        }
    }

    /// 자격 파일이 아니라 세션 환경변수로 넘기는 계정인가.
    pub fn is_env(self) -> bool {
        self != Self::Oauth
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountProfile {
    pub id: String,
    pub nickname: String,
    pub email_address: String,
    pub organization_name: String,
    /// 같은 이메일로 팀/개인 조직에 각각 로그인할 수 있다. Claude 계정 식별은 (이메일, 조직 UUID).
    pub organization_uuid: String,
    pub tier_description: String,
    pub needs_reauth: bool,
    pub rate_limit: Option<RateLimitInfo>,
    pub codex_rate_limit: Option<RateLimitInfo>,
    pub has_desktop_snapshot: bool,
    /// 사용자가 이 계정을 직접(수동) 골랐는가. true 면 모델 전용 한도(Fable 등)로는 밀어내지 않는다.
    pub user_pinned: bool,
    /// 핀을 세운 시각. advisory 전환의 거부권은 경고 `뒤에` 세운 핀에게만 준다.
    pub pinned_at: Option<f64>,
    pub advisory: Option<AdvisoryRecord>,
    pub codex_account_id: Option<String>,
    pub codex_plan_type: String,
    pub has_claude_credentials: bool,
    pub kind: AccountKind,
    /// api 계정의 base URL, 모델, 문맥 창(토큰). 비밀이 아니므로 accounts.json 에 둔다.
    pub api_base_url: String,
    pub api_model: String,
    pub api_context_tokens: Option<u64>,
}

impl AccountProfile {
    pub fn new(id: String, nickname: &str, email_address: &str) -> Self {
        Self {
            id,
            nickname: nickname.to_string(),
            email_address: email_address.to_string(),
            organization_name: String::new(),
            organization_uuid: String::new(),
            tier_description: String::new(),
            needs_reauth: false,
            rate_limit: None,
            codex_rate_limit: None,
            has_desktop_snapshot: false,
            user_pinned: false,
            pinned_at: None,
            advisory: None,
            codex_account_id: None,
            codex_plan_type: String::new(),
            has_claude_credentials: true,
            kind: AccountKind::Oauth,
            api_base_url: String::new(),
            api_model: String::new(),
            api_context_tokens: None,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "nickname": self.nickname,
            "emailAddress": self.email_address,
            "organizationName": self.organization_name,
            "organizationUUID": self.organization_uuid,
            "tierDescription": self.tier_description,
            "needsReauth": self.needs_reauth,
            "rateLimit": self.rate_limit.as_ref().map(|r| r.to_json()),
            "codexRateLimit": self.codex_rate_limit.as_ref().map(|r| r.to_json()),
            "hasDesktopSnapshot": self.has_desktop_snapshot,
            "userPinned": self.user_pinned,
            "pinnedAt": self.pinned_at,
            "advisory": self.advisory.as_ref().map(|a| a.to_json()),
            "codexAccountID": self.codex_account_id,
            "codexPlanType": self.codex_plan_type,
            "hasClaudeCredentials": self.has_claude_credentials,
            "kind": self.kind.as_str(),
            "apiBaseURL": self.api_base_url,
            "apiModel": self.api_model,
            "apiContextTokens": self.api_context_tokens,
        })
    }

    pub fn from_json(d: &Value) -> Result<Self> {
        Ok(Self {
            id: py_str(req(d, "id")?),
            nickname: py_str(req(d, "nickname")?),
            email_address: py_str(req(d, "emailAddress")?),
            organization_name: get_str(d, "organizationName", ""),
            organization_uuid: get_str(d, "organizationUUID", ""),
            tier_description: get_str(d, "tierDescription", ""),
            needs_reauth: get_bool(d, "needsReauth", false),
            rate_limit: opt_obj(d, "rateLimit", RateLimitInfo::from_json)?,
            codex_rate_limit: opt_obj(d, "codexRateLimit", RateLimitInfo::from_json)?,
            has_desktop_snapshot: get_bool(d, "hasDesktopSnapshot", false),
            user_pinned: get_bool(d, "userPinned", false),
            pinned_at: d.get("pinnedAt").and_then(|v| v.as_f64()),
            advisory: opt_obj(d, "advisory", AdvisoryRecord::from_json)?,
            codex_account_id: opt_str(d, "codexAccountID"),
            codex_plan_type: get_str(d, "codexPlanType", ""),
            has_claude_credentials: get_bool(d, "hasClaudeCredentials", true),
            kind: AccountKind::parse(&get_str(d, "kind", "oauth")),
            api_base_url: get_str(d, "apiBaseURL", ""),
            api_model: get_str(d, "apiModel", ""),
            api_context_tokens: d.get("apiContextTokens").and_then(Value::as_u64),
        })
    }

    /// 지금 한도에 걸려 있는가 (리셋 시각 전인가).
    pub fn is_limited(&self, now: f64) -> bool {
        self.rate_limit.as_ref().is_some_and(|r| now < r.resets_at)
    }

    /// 임계값 선제 경고가 지금 유효한가(경고가 걸린 창의 리셋 전인가).
    ///
    /// ★ `is_limited`, `auto_switch_may_leave`, CLI 표시에서 **절대 읽지 말 것.** 그 셋은
    ///   "이 계정을 지금 쓸 수 없다"는 정직한 신호라, 경고가 섞이는 순간 표시와 알림이 거짓말을 한다.
    ///   소비자는 엔진의 advisory 경로와 status 의 경고 한 줄뿐이다.
    pub fn has_active_advisory(&self, now: f64) -> bool {
        self.advisory.as_ref().is_some_and(|a| now < a.resets_at)
    }

    /// 자동 전환이 이 계정을 밀어내도 되는가. 모델 전용 한도 + 사용자 핀이면 밀어내지 않는다.
    pub fn auto_switch_may_leave(&self, now: f64) -> bool {
        if !(self.is_limited(now) || self.needs_reauth) {
            return false;
        }
        !matches!(&self.rate_limit, Some(rl) if rl.model_scoped && self.user_pinned)
    }
}

/// accounts.json 전체. accounts[0] = primary(고정), 1... = fallback 우선순위.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountsFile {
    pub accounts: Vec<AccountProfile>,
    pub active_account_id: Option<String>,
    pub auto_switch_enabled: bool,
    pub desktop_sync_enabled: bool,
    pub desktop_auto_switch_enabled: bool,
    /// 현재 fallback 활성이 "자동 전환"의 결과인가. on_tick 의 primary 자동 복귀는 이게 true 일 때만.
    pub auto_switched_from_primary: bool,
    pub auto_switched_source: Option<String>,
    /// 한도 차기 전 미리 전환 — 기본 꺼짐. 켜면 5분마다 활성 계정 사용량을 조회한다(네트워크).
    pub advisory_enabled: bool,
    pub advisory_threshold: f64, // 50~95
    /// remove 로 지운 계정이 아직 ~/.codex/auth.json 에 남아 있을 때 그 파일 내용의 sha256.
    pub dismissed_codex_auth_sha256: Option<String>,
}

impl Default for AccountsFile {
    fn default() -> Self {
        Self {
            accounts: Vec::new(),
            active_account_id: None,
            auto_switch_enabled: true,
            desktop_sync_enabled: true,
            desktop_auto_switch_enabled: false,
            auto_switched_from_primary: false,
            auto_switched_source: None,
            advisory_enabled: false,
            advisory_threshold: 90.0,
            dismissed_codex_auth_sha256: None,
        }
    }
}

impl AccountsFile {
    pub fn to_json(&self) -> Value {
        json!({
            "accounts": self.accounts.iter().map(|a| a.to_json()).collect::<Vec<_>>(),
            "activeAccountID": self.active_account_id,
            "autoSwitchEnabled": self.auto_switch_enabled,
            "desktopSyncEnabled": self.desktop_sync_enabled,
            "desktopAutoSwitchEnabled": self.desktop_auto_switch_enabled,
            "autoSwitchedFromPrimary": self.auto_switched_from_primary,
            "autoSwitchedSource": self.auto_switched_source,
            "advisoryEnabled": self.advisory_enabled,
            "advisoryThreshold": self.advisory_threshold,
            "dismissedCodexAuthSHA256": self.dismissed_codex_auth_sha256,
        })
    }

    pub fn from_json(d: &Value) -> Result<Self> {
        if !d.is_object() {
            return Err(Error::Other(
                "accounts.json 최상위가 객체가 아닙니다".into(),
            ));
        }
        let accounts = match d.get("accounts") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a
                .iter()
                .map(AccountProfile::from_json)
                .collect::<Result<_>>()?,
            Some(_) => return Err(Error::Other("accounts 가 배열이 아닙니다".into())),
        };
        Ok(Self {
            accounts,
            active_account_id: d
                .get("activeAccountID")
                .and_then(|v| v.as_str())
                .map(String::from),
            auto_switch_enabled: get_bool(d, "autoSwitchEnabled", true),
            desktop_sync_enabled: get_bool(d, "desktopSyncEnabled", true),
            desktop_auto_switch_enabled: get_bool(d, "desktopAutoSwitchEnabled", false),
            auto_switched_from_primary: get_bool(d, "autoSwitchedFromPrimary", false),
            auto_switched_source: opt_str(d, "autoSwitchedSource"),
            advisory_enabled: get_bool(d, "advisoryEnabled", false),
            advisory_threshold: match d.get("advisoryThreshold") {
                Some(v) => py_float(v)?,
                None => 90.0,
            },
            dismissed_codex_auth_sha256: d
                .get("dismissedCodexAuthSHA256")
                .and_then(|v| v.as_str())
                .map(String::from),
        })
    }

    pub fn primary(&self) -> Option<&AccountProfile> {
        self.accounts.first()
    }

    pub fn active(&self) -> Option<&AccountProfile> {
        let id = self.active_account_id.as_deref()?;
        self.accounts.iter().find(|a| a.id == id)
    }
}

/// Claude Code 자격증명의 원자적 스냅샷.
///
/// Linux 에서 credentials_blob 은 ~/.claude/.credentials.json 의 **통째 바이트**다
/// ({mcpOAuth, claudeAiOauth, designOauth}). oauth_account 는 ~/.claude.json 의
/// oauthAccount 서브트리(이메일/조직 메타).
#[derive(Clone, Debug, PartialEq)]
pub struct CredentialsSnapshot {
    pub credentials_blob: Vec<u8>,
    pub oauth_account: Option<Value>,
}

impl CredentialsSnapshot {
    pub fn to_map(&self) -> Result<Map<String, Value>> {
        // 통째 스왑: .credentials.json 텍스트를 그대로 보존해 byte-동일 복원 보장.
        let text = String::from_utf8(self.credentials_blob.clone())
            .map_err(|_| Error::Other("자격증명이 UTF-8 이 아닙니다".into()))?;
        let mut m = Map::new();
        m.insert("credentialsText".into(), Value::String(text));
        m.insert(
            "oauthAccount".into(),
            self.oauth_account.clone().unwrap_or(Value::Null),
        );
        Ok(m)
    }

    pub fn from_json(d: &Value) -> Result<Self> {
        let text = req(d, "credentialsText")?
            .as_str()
            .ok_or_else(|| Error::Other("credentialsText 가 문자열이 아닙니다".into()))?;
        Ok(Self {
            credentials_blob: text.as_bytes().to_vec(),
            oauth_account: d.get("oauthAccount").filter(|v| !v.is_null()).cloned(),
        })
    }
}

/// Codex CLI auth.json 의 byte-동일 스냅샷.
#[derive(Clone, Debug, PartialEq)]
pub struct CodexCredentialsSnapshot {
    pub auth_blob: Vec<u8>,
    pub account_id: String,
    pub plan_type: String,
}

/// 한 계정에 연결된 Claude/Codex 자격증명 묶음. 기존 파일의 credentialsText/oauthAccount 를
/// 그대로 지원해 무손실 호환한다.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccountSecrets {
    pub claude: Option<CredentialsSnapshot>,
    pub codex: Option<CodexCredentialsSnapshot>,
    /// oauthToken 계정의 setup-token.
    pub oauth_token: Option<String>,
    /// api 계정의 키.
    pub api_key: Option<String>,
}

impl AccountSecrets {
    pub fn to_json(&self) -> Result<Value> {
        let mut out = match &self.claude {
            Some(c) => c.to_map()?,
            None => Map::new(),
        };
        if let Some(x) = &self.codex {
            let text = String::from_utf8(x.auth_blob.clone())
                .map_err(|_| Error::Other("Codex auth 가 UTF-8 이 아닙니다".into()))?;
            out.insert("codexAuthText".into(), Value::String(text));
            out.insert("codexAccountID".into(), Value::String(x.account_id.clone()));
            out.insert("codexPlanType".into(), Value::String(x.plan_type.clone()));
        }
        if let Some(t) = &self.oauth_token {
            out.insert("oauthToken".into(), Value::String(t.clone()));
        }
        if let Some(k) = &self.api_key {
            out.insert("apiKey".into(), Value::String(k.clone()));
        }
        Ok(Value::Object(out))
    }

    pub fn from_json(d: &Value) -> Result<Self> {
        let claude = if d.get("credentialsText").is_some() {
            Some(CredentialsSnapshot::from_json(d)?)
        } else {
            None
        };
        let codex = match (
            d.get("codexAuthText").and_then(|v| v.as_str()),
            d.get("codexAccountID").and_then(|v| v.as_str()),
        ) {
            (Some(text), Some(id)) => Some(CodexCredentialsSnapshot {
                auth_blob: text.as_bytes().to_vec(),
                account_id: id.to_string(),
                plan_type: get_str(d, "codexPlanType", ""),
            }),
            _ => None,
        };
        Ok(Self {
            claude,
            codex,
            oauth_token: opt_str(d, "oauthToken").filter(|s| !s.is_empty()),
            api_key: opt_str(d, "apiKey").filter(|s| !s.is_empty()),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScopedUsageLimit {
    pub label: String,
    pub percent: f64,
    pub resets_at: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UsageSnapshot {
    pub five_hour_percent: Option<f64>,
    pub five_hour_resets_at: Option<f64>,
    pub seven_day_percent: Option<f64>,
    pub seven_day_resets_at: Option<f64>,
    pub fetched_at: f64,
    /// 파싱만 하고 판정에는 쓰지 않는다 — exhausted_account_window 주석 참조.
    pub scoped_limits: Vec<ScopedUsageLimit>,
}

impl UsageSnapshot {
    /// **계정 자체**(5시간, 7일)가 막혔는가 — 리셋 시각의 유효성과 무관.
    ///
    /// 세션 로그의 rate-limit 라인은 **어느 계정 것인지 적혀 있지 않아** 활성 계정에
    /// 오귀인된다. 이 스냅샷은 **계정별 토큰으로 조회**한 것이라 오귀인이 불가능하므로 로그 hit 의
    /// 진위를 여기서 판정한다.
    ///
    /// ★ **모델 전용 한도(scoped_limits)를 일부러 제외한다.** 그것까지 소진으로 기록하면
    ///   `is_limited` 가 "계정을 못 쓴다"와 "그 모델만 못 쓴다"를 구분하지 못해, 계정은
    ///   멀쩡한데 Fable 주간만 100% 인 폴백이 후보에서 **며칠간** 빠진다(오귀인 사고 #19 와 같은 실패).
    pub fn exhausted_account_window(&self) -> bool {
        self.five_hour_percent.unwrap_or(0.0) >= 100.0
            || self.seven_day_percent.unwrap_or(0.0) >= 100.0
    }

    /// 소진된 계정 창 중 **아직 안 지난** 리셋 시각의 최댓값. 없으면 None.
    ///
    /// ★ 최댓값이다(최솟값 아님): 5시간, 7일이 동시에 100% 면 **늦은 쪽**이 풀릴 때까지 막혀 있다.
    /// ★ 이미 지난 리셋은 버린다 — 창이 리셋됐는데 100% 로 읽힌 낡은 응답이다. 호출자는 이
    ///   None 을 "여유 있음"이 아니라 **판정 보류**로 다뤄야 한다.
    pub fn account_reset_after(&self, now: f64) -> Option<f64> {
        [
            (self.five_hour_percent, self.five_hour_resets_at),
            (self.seven_day_percent, self.seven_day_resets_at),
        ]
        .into_iter()
        .filter_map(|(pct, r)| match (pct, r) {
            (Some(p), Some(r)) if p >= 100.0 && r > now => Some(r),
            _ => None,
        })
        .fold(None, |acc: Option<f64>, r| {
            Some(acc.map_or(r, |a| a.max(r)))
        })
    }
}

/// oauthAccount 블록의 Claude 계정 식별 키 (이메일, 조직 UUID). 이메일이 없으면 None.
pub fn oauth_identity(block: Option<&Value>) -> Option<(String, String)> {
    let b = block.filter(|b| truthy(b))?;
    let email = b.get("emailAddress")?.as_str()?;
    let org = b
        .get("organizationUuid")
        .filter(|v| truthy(v))
        .map(py_str)
        .unwrap_or_default();
    Some((email.to_string(), org))
}

pub fn new_account_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
