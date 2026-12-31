//! 계정 전환 엔진 — Switcher.swift 포팅.
//!
//! 순서: 라이브 되저장 → 대상 기록 → 실패 시 롤백. reconcile/adopt 는 (이메일, 조직 UUID)(승인창 없음)로
//! 먼저 판별하고 실제 변화가 있을 때만 자격증명을 만진다.
//!
//! Python 판과 달리 store 를 필드로 쥐지 않고 호출마다 `&mut AccountStore` 로 받는다 — 데몬, 체커,
//! 스위처가 같은 가변 객체를 공유하는 구조를 Rc<RefCell> 없이 옮기기 위해서다.

use crate::claude_config::ClaudeConfigIO;
use crate::codex_config::CodexConfigIO;
use crate::error::{Error, Result};
use crate::models::AccountProfile;
use crate::store::AccountStore;
use sha2::{Digest, Sha256};

pub struct Switcher {
    pub io: ClaudeConfigIO,
    pub codex_io: CodexConfigIO,
}

fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

impl Switcher {
    pub fn new(io: ClaudeConfigIO) -> Self {
        let codex_io = CodexConfigIO::new(io.env.home.clone());
        Self { io, codex_io }
    }

    /// 현재 라이브 상태를, (이메일, 조직)이 일치하는 프로필에 되저장한다. 반환: 프로필 id.
    pub fn resave_live_into_matching_profile(
        &self,
        store: &mut AccountStore,
    ) -> Result<Option<String>> {
        let Some(live) = self.io.read_live_snapshot()? else {
            return Ok(None);
        };
        let Some(ident) = self.io.live_identity()? else {
            return Ok(None);
        };
        let Some(id) = store.find_claude_profile(&ident).map(|p| p.id.clone()) else {
            return Ok(None);
        };
        store.set_secret(&live, &id)?;
        Ok(Some(id))
    }

    /// 현재 Codex 로그인을 같은 Codex 계정을 가진 프로필에 되저장한다. Codex CLI 가 토큰을 갱신하면
    /// 저장본의 refresh 토큰은 폐기되므로, 되저장 없이 저장본을 쓰면 Codex 로그인이 풀린다.
    fn resave_live_codex(&self, store: &mut AccountStore) -> Result<()> {
        let Ok(live) = self.codex_io.read_snapshot() else {
            return Ok(());
        };
        let ids: Vec<String> = store
            .file
            .accounts
            .iter()
            .filter(|a| a.codex_account_id.as_deref() == Some(&live.account_id))
            .map(|a| a.id.clone())
            .collect();
        for id in ids {
            store.set_codex_secret(&live, &id)?;
        }
        Ok(())
    }

    /// 활성 계정 스냅샷을 라이브(갱신된 토큰)와 동기화한다. 안정 읽기로 레이스 회피.
    ///
    /// 반환: **이번 호출에서 실제로 새 스냅샷을 썼는지.** 호출자는 이 값으로 "활성 계정의 저장 secret 이
    /// 이번 사이클 기준으로 신선하다"를 알고, 그 덕에 라이브를 한 번 더 읽지 않는다(임계값 폴이 이
    /// 계약에 얹힌다). 쓰기가 실패했는데 true 를 돌려주면 호출자가 낡은 스냅샷을 신선하다고 믿고
    /// 조용히 틀린다.
    pub fn refresh_active_snapshot_if_stable(&self, store: &mut AccountStore) -> Result<bool> {
        let Some(ident) = self.io.live_identity()? else {
            return Ok(false);
        };
        let Some(id) = store.find_claude_profile(&ident).map(|p| p.id.clone()) else {
            return Ok(false);
        };
        if store.file.active_account_id.as_deref() != Some(&id) {
            return Ok(false);
        }
        let Some((live, stable_ident)) = self.io.read_stable_live_snapshot()? else {
            return Ok(false);
        };
        if stable_ident != ident {
            return Ok(false);
        }
        // 디스크 실패 등 — 신선하다고 보고하면 안 된다(위 계약 참조).
        Ok(store.set_secret(&live, &id).is_ok())
    }

    pub fn switch_to(&self, store: &mut AccountStore, account_id: &str) -> Result<()> {
        if !store.file.accounts.iter().any(|a| a.id == account_id) {
            return Err(Error::UnknownAccount);
        }
        if store.find(account_id)?.kind.is_env() {
            // setup-token, api 계정은 세션 환경(mobius env)으로 넘긴다 — 자격 파일과 Codex 인증은
            // 그대로 둔다. 떠나는 oauth 계정의 최신 토큰만 되저장한다.
            self.resave_live_into_matching_profile(store)?;
            return store.set_active(Some(account_id));
        }
        // 대상이 지금 쓰는 Codex 계정을 가졌을 수 있으므로 저장본을 읽기 전에 되저장한다.
        self.resave_live_codex(store)?;
        let claude_target = store.secret(account_id)?;
        let codex_target = store.codex_secret(account_id)?;
        if claude_target.is_none() && codex_target.is_none() {
            return Err(Error::NoStoredSecret);
        }

        // 1. 라이브 최신 토큰 되저장 (CLI 가 refresh 했을 수 있으므로)
        let before_claude = self.io.read_live_snapshot()?;
        let before_codex = self.codex_io.read_auth().ok();
        self.resave_live_into_matching_profile(store)?;

        // 2. 대상 기록, 실패 시 롤백
        let written = (|| -> Result<()> {
            if let Some(c) = &claude_target {
                self.io.write_live_snapshot(c)?;
            }
            if let Some(x) = &codex_target {
                self.codex_io.write_auth(&x.auth_blob)?;
            }
            Ok(())
        })();
        if let Err(e) = written {
            if let Some(b) = &before_claude {
                let _ = self.io.write_live_snapshot(b);
            }
            if let Some(b) = &before_codex {
                let _ = self.codex_io.write_auth(&b.raw_blob);
            }
            return Err(e);
        }
        store.set_active(Some(account_id))
    }

    /// 현재 claude 로그인 계정이 미등록이면 자동 흡수(부트스트랩).
    pub fn adopt_live_account_if_unregistered(
        &self,
        store: &mut AccountStore,
    ) -> Result<Option<AccountProfile>> {
        let Some(ident) = self.io.live_identity()? else {
            return Ok(None);
        };
        if store.find_claude_profile(&ident).is_some() {
            return Ok(None);
        }
        let Some((live, stable_ident)) = self.io.read_stable_live_snapshot()? else {
            return Ok(None);
        };
        if stable_ident != ident {
            return Ok(None);
        }
        let mut nickname = ident
            .0
            .split('@')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("account")
            .to_string();
        // 같은 이메일의 다른 조직(팀/개인)이 이미 이 이름을 쓰면 switch 가 하나만 찾는다.
        if store.file.accounts.iter().any(|a| a.nickname == nickname) {
            let org: String = ident.1.chars().take(8).collect();
            nickname = format!("{nickname}-{}", if org.is_empty() { "noorg" } else { &org });
        }
        let profile = store.upsert_profile(&nickname, &live)?;
        store.set_active(Some(&profile.id))?;
        Ok(Some(profile))
    }

    /// 현재 Codex 인증을 계정 풀에 자동 채택한다.
    pub fn adopt_codex_account_if_unregistered(
        &self,
        store: &mut AccountStore,
    ) -> Result<Option<AccountProfile>> {
        let Ok(live) = self.codex_io.read_snapshot() else {
            return Ok(None);
        };
        if store.file.dismissed_codex_auth_sha256.as_deref()
            == Some(sha256_hex(&live.auth_blob).as_str())
        {
            return Ok(None);
        }
        let existing = store
            .file
            .accounts
            .iter()
            .find(|a| a.codex_account_id.as_deref() == Some(&live.account_id))
            .map(|a| a.id.clone());
        if let Some(id) = existing {
            if store.codex_secret(&id)?.is_none() {
                store.set_codex_secret(&live, &id)?;
            }
            return Ok(None);
        }
        let tail: String = {
            let cs: Vec<char> = live.account_id.chars().collect();
            cs[cs.len().saturating_sub(8)..].iter().collect()
        };
        let profile = store.upsert_codex_profile(&format!("account-{tail}"), &live)?;
        if store.file.active_account_id.is_none() {
            store.set_active(Some(&profile.id))?;
        }
        Ok(Some(profile))
    }

    /// 지울 계정이 라이브 Codex 인증이면 그 내용을 재채택 대상에서 뺀다.
    pub fn dismiss_live_codex(
        &self,
        store: &mut AccountStore,
        codex_account_id: Option<&str>,
    ) -> Result<()> {
        let Some(want) = codex_account_id else {
            return Ok(());
        };
        let Ok(live) = self.codex_io.read_snapshot() else {
            return Ok(());
        };
        if live.account_id == want {
            store.file.dismissed_codex_auth_sha256 = Some(sha256_hex(&live.auth_blob));
            store.save()?;
        }
        Ok(())
    }

    /// 외부 재로그인 감지 시 상태 대사: 라이브 (이메일, 조직)이 아는 프로필이면 활성 표시 + 토큰 흡수.
    pub fn reconcile(&self, store: &mut AccountStore) -> Result<()> {
        // Codex-only 계정이 활성인 동안 Claude 의 이전 라이브 자격을 보고 active 를 되돌리면 통합 계정
        // 풀의 switch 결과가 매 list/status 호출마다 사라진다.
        if let Some(active_id) = store.file.active().map(|a| a.id.clone()) {
            if store.secret(&active_id)?.is_none() {
                return Ok(());
            }
        }
        let Some(ident) = self.io.live_identity()? else {
            return Ok(());
        };
        let Some(profile) = store.find_claude_profile(&ident).cloned() else {
            return Ok(());
        };
        let active_unchanged = store.file.active_account_id.as_deref() == Some(&profile.id);
        let already_has_secret = store.secret(&profile.id)?.is_some();
        if active_unchanged && already_has_secret && !profile.needs_reauth {
            return Ok(()); // 정상 상태 — 자격증명 접근 없음
        }
        // needs_reauth 인데 라이브가 이 계정이면 = claude 가 이 자격증명으로 동작 중 = 딱지의 전제
        // (refresh 토큰 폐기)가 거짓. 아래 set_secret 이 해제한다.

        let Some((live, stable_ident)) = self.io.read_stable_live_snapshot()? else {
            return Ok(());
        };
        if stable_ident != ident {
            return Ok(());
        }
        store.set_secret(&live, &profile.id)?;
        if !active_unchanged {
            store.set_active(Some(&profile.id))?;
            // 외부 로그인으로 활성이 바뀐 것 — 자동 복귀를 막는다.
            store.set_auto_switched_from_primary(false, "claude")?;
        }
        Ok(())
    }
}
