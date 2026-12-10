//! 폴백(비활성) 계정의 로그인 생사를 미리 판정 — FallbackAuthChecker.swift 포팅.
//!
//! 판정 신호는 refresh 결과다(모호한 usage 401 아님):
//!   - 로컬 선검사(네트워크 0): refreshTokenExpiresAt 지났으면 죽음 확정
//!   - refresh 성공 → 살아있음(+새 토큰 원자 저장)
//!   - invalid_grant → 죽음 확정 → 재로그인 필요
//!   - 네트워크/5xx → 일시적(죽음으로 단정 안 함)
//!
//! ★ 활성(라이브) 계정은 절대 refresh 하지 않는다 — 첫 가드로 차단(세션 파괴 방지).
//! ★ 원자성: refresh 성공 시 old refresh 토큰은 서버에서 이미 소비됨. 새 토큰 저장 실패 시
//!   needsReauth 로 마킹해 재로그인으로 복구.

use crate::credentials;
use crate::error::Result;
use crate::models::CredentialsSnapshot;
use crate::store::AccountStore;
use crate::token_refresher::{OAuthTokenRefresher, RefreshError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackCheckResult {
    /// 활성 계정 — 건드리지 않음.
    NotFallback,
    NoSecret,
    NoRefreshToken,
    /// refreshTokenExpiresAt 지남(네트워크 0).
    LocallyDead,
    /// refresh 성공 + 새 스냅샷 원자 저장.
    RefreshedAlive,
    /// invalid_grant → 재로그인 필요.
    Dead,
    /// 네트워크/5xx → 마킹 안 함(재시도).
    Transient,
    /// refresh 성공했으나 저장 실패 → 재로그인 필요로 마킹.
    StoreFailed,
}

#[derive(Default)]
pub struct FallbackAuthChecker {
    pub refresher: OAuthTokenRefresher,
}

impl FallbackAuthChecker {
    pub fn new(refresher: OAuthTokenRefresher) -> Self {
        Self { refresher }
    }

    pub fn check(
        &self,
        store: &mut AccountStore,
        account_id: &str,
        active_account_id: Option<&str>,
        now: f64,
        allow_network: bool,
    ) -> Result<FallbackCheckResult> {
        use FallbackCheckResult::*;
        if Some(account_id) == active_account_id {
            return Ok(NotFallback); // 활성 절대 제외
        }
        let Some(snap) = store.secret(account_id)? else {
            return Ok(NoSecret);
        };
        let blob = &snap.credentials_blob;
        let Some(rt) = credentials::refresh_token(blob) else {
            mark(store, account_id, true);
            return Ok(NoRefreshToken);
        };
        if credentials::is_refresh_token_expired(blob, now) {
            mark(store, account_id, true);
            return Ok(LocallyDead);
        }
        if !allow_network {
            return Ok(Transient); // 로컬 검사 통과 — 네트워크 생략
        }

        let scopes = credentials::scopes(blob);
        let tokens = match self.refresher.refresh(&rt, &scopes, now) {
            Ok(t) => t,
            Err(RefreshError::InvalidGrant) => {
                mark(store, account_id, true);
                return Ok(Dead);
            }
            Err(_) => return Ok(Transient), // 네트워크/5xx — 죽음으로 단정 안 함
        };

        // 여기 도달 = old refresh 토큰은 서버에서 소비됨. 새 토큰을 반드시 저장해야 한다.
        let Some(new_blob) = credentials::rebuild(blob, &tokens) else {
            mark(store, account_id, true);
            return Ok(StoreFailed);
        };
        let new_snap = CredentialsSnapshot {
            credentials_blob: new_blob,
            oauth_account: snap.oauth_account.clone(),
        };
        if store.set_secret(&new_snap, account_id).is_ok() {
            mark(store, account_id, false); // 살아있음 → 딱지 해제
            Ok(RefreshedAlive)
        } else {
            mark(store, account_id, true);
            Ok(StoreFailed)
        }
    }
}

fn mark(store: &mut AccountStore, account_id: &str, flag: bool) {
    let _ = store.set_needs_reauth(account_id, flag);
}
