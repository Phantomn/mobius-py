//! 프로필 영속(accounts.json) + 비밀 스냅샷(0600 파일) — AccountStore.swift 포팅.
//!
//! ★ 관대 디코드 + 손상 백업(실패기록 13): accounts.json 디코드 실패 시 원본을
//! accounts.corrupt.json 으로 백업한 뒤 오류를 올린다(빈 스토어가 덮어써도 복구 가능).

use crate::credentials;
use crate::env::MobiusEnvironment;
use crate::error::{Error, Result};
use crate::fsutil::write_atomic;
use crate::models::{
    new_account_id, oauth_identity, AccountKind, AccountProfile, AccountSecrets, AccountsFile,
    AdvisoryRecord, CodexCredentialsSnapshot, CredentialsSnapshot,
};
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;

/// add_env_account 의 입력. 비밀은 따로 받는다.
#[derive(Clone, Debug, Default)]
pub struct EnvAccountSpec {
    pub nickname: String,
    pub kind: AccountKind,
    pub base_url: String,
    pub model: String,
    pub context_tokens: Option<u64>,
}

/// 요금제 키 중 개인 Ultra 계정에는 planDisplayName, 같은 이메일의 팀 계정에는 seatTier 만 있었다
/// (2026-11-27 실측).
pub fn tier_description(block: &Value) -> String {
    let tier = [
        "organizationRateLimitTier",
        "organizationType",
        "planDisplayName",
        "seatTier",
    ]
    .iter()
    .filter_map(|k| block.get(k))
    .find(|v| crate::models::truthy(v))
    .map(|v| {
        v.as_str()
            .map(String::from)
            .unwrap_or_else(|| v.to_string())
    })
    .unwrap_or_default();
    let s = tier
        .replace("default_", "")
        .replace("claude_", "")
        .replace('_', " ");
    // Swift .capitalized 동등: 각 단어 첫 글자만 대문자, 나머지 소문자.
    s.split(' ')
        .map(|w| {
            let mut cs = w.chars();
            match cs.next() {
                Some(c) => c.to_uppercase().collect::<String>() + &cs.as_str().to_lowercase(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub struct AccountStore {
    pub env: MobiusEnvironment,
    pub file: AccountsFile,
}

impl AccountStore {
    pub fn new(env: MobiusEnvironment) -> Result<Self> {
        let mut store = Self {
            env,
            file: AccountsFile::default(),
        };
        let data = match fs::read(store.env.accounts_file()) {
            Ok(d) => d,
            Err(_) => return Ok(store),
        };
        match serde_json::from_slice::<Value>(&data)
            .map_err(Error::from)
            .and_then(|v| AccountsFile::from_json(&v))
        {
            Ok(f) => store.file = f,
            Err(e) => {
                let backup = store.env.app_data_dir().join("accounts.corrupt.json");
                let _ = write_atomic(&data, &backup, 0o600);
                return Err(e);
            }
        }
        store.backfill_from_secret();
        Ok(store)
    }

    pub fn save(&self) -> Result<()> {
        let data = serde_json::to_vec(&self.file.to_json())?;
        write_atomic(&data, &self.env.accounts_file(), 0o600)?;
        Ok(())
    }

    /// 디스크에서 accounts.json 을 다시 읽는다(외부 CLI 프로세스 변경 반영).
    /// 읽기/디코드 실패 시 현재 메모리 상태를 유지한다(손상 파일이 덮어쓰지 않도록).
    pub fn reload(&mut self) {
        let Ok(data) = fs::read(self.env.accounts_file()) else {
            return;
        };
        let Ok(v) = serde_json::from_slice::<Value>(&data) else {
            return;
        };
        let Ok(f) = AccountsFile::from_json(&v) else {
            return;
        };
        self.file = f;
        self.backfill_from_secret();
    }

    /// 조직 UUID 나 요금제 없이 저장된 프로필을 자격 사본의 oauthAccount 로 채운다. 채우지 않으면
    /// find_claude_profile 의 구버전 와일드카드가 같은 이메일의 다른 조직 로그인까지 흡수한다.
    fn backfill_from_secret(&mut self) {
        let mut changed = false;
        let ids: Vec<String> = self.file.accounts.iter().map(|a| a.id.clone()).collect();
        for id in ids {
            let (skip, has_org, has_tier) = {
                let a = self.file.accounts.iter().find(|a| a.id == id).unwrap();
                (
                    (!a.organization_uuid.is_empty() && !a.tier_description.is_empty())
                        || !a.has_claude_credentials,
                    !a.organization_uuid.is_empty(),
                    !a.tier_description.is_empty(),
                )
            };
            if skip {
                continue;
            }
            // 사본 손상: 채우기만 건너뛴다(로드를 막지 않는다).
            let Ok(Some(snap)) = self.secret(&id) else {
                continue;
            };
            let block = snap.oauth_account.as_ref();
            let ident = oauth_identity(block);
            let tier = block.map(tier_description).unwrap_or_default();
            let a = self.file.accounts.iter_mut().find(|a| a.id == id).unwrap();
            if let Some((_, org)) = ident {
                if !org.is_empty() && !has_org {
                    a.organization_uuid = org;
                    changed = true;
                }
            }
            if !tier.is_empty() && !has_tier {
                a.tier_description = tier;
                changed = true;
            }
        }
        if changed {
            let _ = self.save();
        }
    }

    /// (이메일, 조직 UUID) 가 같은 프로필. 조직 UUID 미기록 프로필은 이메일로만 맞춘다.
    pub fn find_claude_profile(&self, ident: &(String, String)) -> Option<&AccountProfile> {
        let (email, org) = ident;
        let same: Vec<&AccountProfile> = self
            .file
            .accounts
            .iter()
            .filter(|a| &a.email_address == email)
            .collect();
        same.iter()
            .find(|a| &a.organization_uuid == org)
            .or_else(|| same.iter().find(|a| a.organization_uuid.is_empty()))
            .copied()
    }

    // ---------- 프로필 ----------

    pub fn upsert_profile(
        &mut self,
        nickname: &str,
        snapshot: &CredentialsSnapshot,
    ) -> Result<AccountProfile> {
        let block = snapshot.oauth_account.as_ref();
        let ident = oauth_identity(block).ok_or(Error::SnapshotMissingEmail)?;
        let block = block.ok_or(Error::SnapshotMissingEmail)?;
        let (email, org_uuid) = ident.clone();
        let org = block
            .get("organizationName")
            .filter(|v| crate::models::truthy(v))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let tier = tier_description(block);

        let existing_id = self.find_claude_profile(&ident).map(|p| p.id.clone());
        let id = match existing_id {
            Some(id) => {
                let p = self.find_mut(&id)?;
                p.nickname = nickname.to_string();
                p.organization_name = org;
                p.organization_uuid = org_uuid;
                p.tier_description = tier;
                p.needs_reauth = false;
                id
            }
            None => {
                let mut p = AccountProfile::new(new_account_id(), nickname, &email);
                p.organization_name = org;
                p.organization_uuid = org_uuid;
                p.tier_description = tier;
                let id = p.id.clone();
                self.file.accounts.push(p);
                if self.file.active_account_id.is_none() {
                    self.file.active_account_id = Some(id.clone());
                }
                id
            }
        };
        self.set_secret(snapshot, &id)?;
        self.save()?;
        Ok(self.find(&id)?.clone())
    }

    /// Codex 자격을 기존 닉네임 계정에 병합하거나 통합 계정을 만든다.
    pub fn upsert_codex_profile(
        &mut self,
        nickname: &str,
        snapshot: &CodexCredentialsSnapshot,
    ) -> Result<AccountProfile> {
        let existing = self
            .file
            .accounts
            .iter()
            .find(|a| {
                a.codex_account_id.as_deref() == Some(&snapshot.account_id)
                    || (a.nickname == nickname && a.codex_account_id.is_none())
            })
            .map(|a| a.id.clone());
        let id = match existing {
            Some(id) => id,
            None => {
                let mut p = AccountProfile::new(new_account_id(), nickname, &snapshot.account_id);
                p.tier_description = snapshot.plan_type.clone();
                p.codex_account_id = Some(snapshot.account_id.clone());
                p.codex_plan_type = snapshot.plan_type.clone();
                p.has_claude_credentials = false;
                let id = p.id.clone();
                self.file.accounts.push(p);
                if self.file.active_account_id.is_none() {
                    self.file.active_account_id = Some(id.clone());
                }
                id
            }
        };
        {
            let p = self.find_mut(&id)?;
            p.codex_account_id = Some(snapshot.account_id.clone());
            if !snapshot.plan_type.is_empty() {
                p.codex_plan_type = snapshot.plan_type.clone();
                if p.tier_description.is_empty() {
                    p.tier_description = snapshot.plan_type.clone();
                }
            }
        }
        self.set_codex_secret(snapshot, &id)?;
        self.save()?;
        Ok(self.find(&id)?.clone())
    }

    /// Codex 로그인을 지정한 계정으로 옮긴다. 같은 Codex 계정을 가진 다른 프로필에서는 떼고, 그 로그인만
    /// 있던 프로필(자동 등록분)은 지운다 — 한 로그인을 두 프로필이 가지면 전환할 때 어느 쪽이 맞는지 모른다.
    /// 반환: (바뀐 프로필, 이 로그인을 내준 프로필 이름들).
    pub fn attach_codex(
        &mut self,
        account_id: &str,
        snapshot: &CodexCredentialsSnapshot,
    ) -> Result<(AccountProfile, Vec<String>)> {
        if self.find(account_id)?.kind.is_env() {
            return Err(Error::Other(
                "토큰이나 API 계정에는 Codex 로그인을 붙일 수 없습니다".into(),
            ));
        }
        // 대상에 먼저 쓴다 — 중간에 실패해도 로그인 사본이 사라지지 않는다.
        self.set_codex_secret(snapshot, account_id)?;
        self.update(account_id, |p| {
            p.codex_account_id = Some(snapshot.account_id.clone());
            p.codex_plan_type = snapshot.plan_type.clone();
            p.codex_rate_limit = None;
        })?;
        let others: Vec<(String, String)> = self
            .file
            .accounts
            .iter()
            .filter(|a| {
                a.id != account_id && a.codex_account_id.as_deref() == Some(&snapshot.account_id)
            })
            .map(|a| (a.id.clone(), a.nickname.clone()))
            .collect();
        let mut released = Vec::new();
        for (id, nickname) in others {
            let mut stored = self.secrets(&id)?.unwrap_or_default();
            if stored.claude.is_none() {
                let was_active = self.file.active_account_id.as_deref() == Some(id.as_str());
                self.remove(&id)?;
                if was_active {
                    self.set_active(Some(account_id))?;
                }
            } else {
                stored.codex = None;
                self.write_secrets(&id, &stored)?;
                self.update(&id, |p| {
                    p.codex_account_id = None;
                    p.codex_plan_type = String::new();
                    p.codex_rate_limit = None;
                })?;
            }
            released.push(nickname);
        }
        Ok((self.find(account_id)?.clone(), released))
    }

    /// oauthToken, api 계정을 등록한다. 같은 닉네임의 같은 종류 계정이 있으면 갱신한다.
    /// 비밀(토큰, 키)은 secrets 파일에만 쓴다.
    pub fn add_env_account(
        &mut self,
        spec: &EnvAccountSpec,
        secret: &str,
    ) -> Result<AccountProfile> {
        if !spec.kind.is_env() {
            return Err(Error::Other("oauth 계정은 capture 로 등록합니다".into()));
        }
        let existing = self
            .file
            .accounts
            .iter()
            .find(|a| a.nickname == spec.nickname)
            .map(|a| (a.id.clone(), a.kind));
        let id = match existing {
            Some((_, kind)) if kind != spec.kind => {
                return Err(Error::Other(format!(
                    "'{}' 은(는) 이미 {} 계정입니다 — 다른 이름을 쓰거나 먼저 remove 하세요",
                    spec.nickname,
                    kind.as_str()
                )))
            }
            Some((id, _)) => id,
            None => {
                let p = AccountProfile::new(new_account_id(), &spec.nickname, "");
                let id = p.id.clone();
                self.file.accounts.push(p);
                id
            }
        };
        {
            let p = self.find_mut(&id)?;
            p.kind = spec.kind;
            p.has_claude_credentials = true; // Claude Code 가 쓸 수 있는 계정 — 자동 전환 후보
            p.needs_reauth = false;
            p.api_base_url = spec.base_url.clone();
            p.api_model = spec.model.clone();
            p.api_context_tokens = spec.context_tokens;
            p.tier_description = match spec.kind {
                AccountKind::OauthToken => "setup-token".into(),
                _ => format!("API {}", spec.model),
            };
        }
        self.ensure_secrets_dir()?;
        let mut stored = self.secrets(&id)?.unwrap_or_default();
        match spec.kind {
            AccountKind::OauthToken => stored.oauth_token = Some(secret.to_string()),
            _ => stored.api_key = Some(secret.to_string()),
        }
        self.write_secrets(&id, &stored)?;
        self.save()?;
        Ok(self.find(&id)?.clone())
    }

    /// oauthToken 계정의 토큰 또는 api 계정의 키.
    pub fn env_secret(&self, account_id: &str) -> Result<Option<String>> {
        Ok(self
            .secrets(account_id)?
            .and_then(|s| s.oauth_token.or(s.api_key)))
    }

    // ---------- 비밀 스냅샷 (0600 파일) ----------

    pub fn secret(&self, account_id: &str) -> Result<Option<CredentialsSnapshot>> {
        Ok(self.secrets(account_id)?.and_then(|s| s.claude))
    }

    /// 파일이 없으면 None. 있는데 못 읽을 JSON 이면 오류.
    pub fn secrets(&self, account_id: &str) -> Result<Option<AccountSecrets>> {
        let Ok(data) = fs::read(self.env.secret_file(account_id)) else {
            return Ok(None);
        };
        let v: Value = serde_json::from_slice(&data)?;
        Ok(Some(AccountSecrets::from_json(&v)?))
    }

    pub fn codex_secret(&self, account_id: &str) -> Result<Option<CodexCredentialsSnapshot>> {
        Ok(self.secrets(account_id)?.and_then(|s| s.codex))
    }

    fn ensure_secrets_dir(&self) -> Result<()> {
        let dir = self.env.secrets_dir();
        fs::create_dir_all(&dir)?;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        Ok(())
    }

    fn write_secrets(&self, account_id: &str, stored: &AccountSecrets) -> Result<()> {
        let data = serde_json::to_vec(&stored.to_json()?)?;
        write_atomic(&data, &self.env.secret_file(account_id), 0o600)?;
        Ok(())
    }

    pub fn set_secret(&mut self, snapshot: &CredentialsSnapshot, account_id: &str) -> Result<()> {
        // needsReauth 는 "저장된 refresh 토큰이 폐기됨"이라는 **그 토큰에 대한** 판정이다. 토큰이 다른
        // 값으로 교체되면 판정의 전제가 사라지므로 딱지를 내린다. 이 해제가 없으면 재로그인/토큰 회전
        // 뒤에도 딱지가 남고, 딱지 붙은 계정은 선제 스윕과 체커 양쪽에서 제외되어 다시는 검사되지
        // 않는다 = 일방향 래치.
        // ★ 순서: 값싼 플래그 검사를 먼저 하고, 이전 스냅샷 읽기는 딱지가 붙어 있을 때만 한다.
        let flagged = self
            .file
            .accounts
            .iter()
            .find(|a| a.id == account_id)
            .is_some_and(|a| a.needs_reauth);
        let prev = if flagged {
            self.secret(account_id)?
        } else {
            None
        };

        self.ensure_secrets_dir()?;
        let mut stored = self.secrets(account_id)?.unwrap_or_default();
        stored.claude = Some(snapshot.clone());
        self.write_secrets(account_id, &stored)?;

        if flagged
            && credentials::refresh_token_rotated(
                prev.as_ref().map(|p| p.credentials_blob.as_slice()),
                &snapshot.credentials_blob,
            )
        {
            self.set_needs_reauth(account_id, false)?;
        }
        Ok(())
    }

    pub fn set_codex_secret(
        &mut self,
        snapshot: &CodexCredentialsSnapshot,
        account_id: &str,
    ) -> Result<()> {
        self.ensure_secrets_dir()?;
        let mut stored = self.secrets(account_id)?.unwrap_or_default();
        stored.codex = Some(snapshot.clone());
        self.write_secrets(account_id, &stored)
    }

    // ---------- 상태 변경 ----------

    pub fn set_active(&mut self, account_id: Option<&str>) -> Result<()> {
        self.file.active_account_id = account_id.map(String::from);
        self.save()
    }

    pub fn set_auto_switch(&mut self, enabled: bool) -> Result<()> {
        self.file.auto_switch_enabled = enabled;
        self.save()
    }

    pub fn set_advisory_config(
        &mut self,
        enabled: Option<bool>,
        threshold: Option<f64>,
    ) -> Result<()> {
        if let Some(e) = enabled {
            self.file.advisory_enabled = e;
        }
        if let Some(t) = threshold {
            self.file.advisory_threshold = t;
        }
        self.save()
    }

    pub fn set_auto_switched_from_primary(&mut self, flagged: bool, source: &str) -> Result<()> {
        self.file.auto_switched_from_primary = flagged;
        self.file.auto_switched_source = flagged.then(|| source.to_string());
        self.save()
    }

    pub fn set_needs_reauth(&mut self, account_id: &str, flag: bool) -> Result<()> {
        let p = self.find_mut(account_id)?;
        if p.needs_reauth == flag {
            return Ok(());
        }
        p.needs_reauth = flag;
        self.save()
    }

    /// 임계값 선제 경고 세팅/해제. **변화 없으면 저장하지 않는다.**
    /// ★ 동등성 스킵은 미세 최적화가 아니라 필수다: 5분 폴링마다 호출되므로 무조건 쓰면
    ///   accounts.json 이 데몬이 도는 내내 다시 쓰인다.
    pub fn set_advisory(&mut self, account_id: &str, record: Option<AdvisoryRecord>) -> Result<()> {
        let p = self.find_mut(account_id)?;
        if p.advisory == record {
            return Ok(());
        }
        p.advisory = record;
        self.save()
    }

    /// 지정 계정에만 핀을 세운다(나머지 해제). 변화 있을 때만 저장.
    ///
    /// ★ pinned_at 은 **매 호출 갱신한다 — 이미 핀된 계정을 다시 핀해도 마찬가지.** advisory 전환은
    ///   pinned_at 이 advisory.detected_at 보다 **나중일 때만** 거부되므로, 갱신을 빠뜨리면 옛 핀이
    ///   새 경고까지 영구히 거부해 선제 전환이 죽는다.
    pub fn set_user_pinned(&mut self, account_id: &str, now: f64) -> Result<()> {
        let mut changed = false;
        for a in &mut self.file.accounts {
            let want = a.id == account_id;
            let want_at = want.then_some(now);
            if a.user_pinned != want {
                a.user_pinned = want;
                changed = true;
            }
            if a.pinned_at.is_some() != want || (want && a.pinned_at != want_at) {
                a.pinned_at = want_at;
                changed = true;
            }
        }
        if changed {
            self.save()?;
        }
        Ok(())
    }

    pub fn set_primary(&mut self, account_id: &str) -> Result<()> {
        let idx = self.index(account_id)?;
        if idx == 0 {
            return Ok(());
        }
        let item = self.file.accounts.remove(idx);
        self.file.accounts.insert(0, item);
        self.file.auto_switched_from_primary = false;
        self.save()
    }

    pub fn move_fallback(&mut self, from: i64, to: i64) -> Result<()> {
        let n = self.file.accounts.len() as i64;
        if !(from >= 1 && to >= 1 && from < n && to < n) {
            return Err(Error::CannotMovePrimary);
        }
        let item = self.file.accounts.remove(from as usize);
        self.file.accounts.insert(to as usize, item);
        self.save()
    }

    pub fn remove(&mut self, account_id: &str) -> Result<()> {
        if !self.file.accounts.iter().any(|a| a.id == account_id) {
            return Err(Error::UnknownAccount);
        }
        self.file.accounts.retain(|a| a.id != account_id);
        if self.file.active_account_id.as_deref() == Some(account_id) {
            self.file.active_account_id = self.file.accounts.first().map(|a| a.id.clone());
        }
        let _ = fs::remove_file(self.env.secret_file(account_id));
        self.save()
    }

    pub fn update(
        &mut self,
        account_id: &str,
        mutate: impl FnOnce(&mut AccountProfile),
    ) -> Result<()> {
        mutate(self.find_mut(account_id)?);
        self.save()
    }

    // ---------- 내부 ----------

    pub fn find(&self, account_id: &str) -> Result<&AccountProfile> {
        self.file
            .accounts
            .iter()
            .find(|a| a.id == account_id)
            .ok_or(Error::UnknownAccount)
    }

    fn find_mut(&mut self, account_id: &str) -> Result<&mut AccountProfile> {
        self.file
            .accounts
            .iter_mut()
            .find(|a| a.id == account_id)
            .ok_or(Error::UnknownAccount)
    }

    fn index(&self, account_id: &str) -> Result<usize> {
        self.file
            .accounts
            .iter()
            .position(|a| a.id == account_id)
            .ok_or(Error::UnknownAccount)
    }
}
