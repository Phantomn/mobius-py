//! 자동 전환 순수 상태머신 — AutoSwitchEngine.swift 포팅.
//!
//! 부작용 없음 — 호출자(daemon)가 Decision 을 실행하고 note_switched() 로 알려준다.

use crate::models::{AccountsFile, RateLimitInfo};
use crate::ratelimit_parser::RateLimitHit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchReason {
    /// 활성 계정 한도 소진.
    ActiveExhausted,
    /// primary 리셋 도래 → 복귀.
    PrimaryRecovered,
    /// 임계값 선제 경고 — **소진 아님**.
    ThresholdAdvisory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionKind {
    None,
    SwitchTo,
    /// 전환할 곳 없음 → 알림만.
    AllExhausted,
    /// 자동 전환 꺼짐 — 알림만.
    NotifyExhaustedOnly,
    /// 임계값 경고, 자동 전환 꺼짐 — 알림만.
    NotifyAdvisoryOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateProbeAction {
    /// 저장 토큰 유효(또는 만료 정보 없음) → 그냥 조회.
    UseStoredToken,
    /// 만료 + 쿨다운 중 → 판정 없이 스킵.
    SkipCooldown,
    /// 만료 + 쿨다운 경과 → 네트워크 refresh 로 승격.
    Escalate,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub kind: DecisionKind,
    pub target_id: Option<String>,
    pub reason: Option<SwitchReason>,
}

impl Decision {
    pub fn none() -> Self {
        Self {
            kind: DecisionKind::None,
            target_id: None,
            reason: None,
        }
    }

    fn of(kind: DecisionKind, target_id: Option<String>) -> Self {
        Self {
            kind,
            target_id,
            reason: None,
        }
    }

    fn switch_to(target: String, reason: SwitchReason) -> Self {
        Self {
            kind: DecisionKind::SwitchTo,
            target_id: Some(target),
            reason: Some(reason),
        }
    }
}

pub struct AutoSwitchEngine {
    /// 전환 직후 재전환 금지.
    pub cooldown: f64,
    /// 리셋 시각 + margin 후에만 복귀.
    pub margin: f64,
    /// 갈 곳이 없다고 판정한 뒤 이 간격 안에는 후보를 다시 걷지 않는다.
    pub candidate_probe_backoff: f64,
    last_switch_at: f64,
}

impl Default for AutoSwitchEngine {
    fn default() -> Self {
        Self {
            cooldown: 120.0,
            margin: 60.0,
            candidate_probe_backoff: 15.0 * 60.0,
            last_switch_at: f64::NEG_INFINITY,
        }
    }
}

impl AutoSwitchEngine {
    pub fn note_switched(&mut self, now: f64) {
        self.last_switch_at = now;
    }

    fn in_cooldown(&self, now: f64) -> bool {
        now < self.last_switch_at + self.cooldown
    }

    /// 후보: 순서(우선순위)대로, 한도 안 걸렸고 재인증 불필요한 계정.
    fn first_available(file: &AccountsFile, excluding: &str, now: f64) -> Option<String> {
        file.accounts
            .iter()
            .find(|a| {
                a.id != excluding
                    && a.has_claude_credentials
                    && !a.is_limited(now)
                    && !a.needs_reauth
            })
            .map(|a| a.id.clone())
    }

    pub fn on_rate_limit_hit(&self, file: &AccountsFile, hit: &RateLimitHit, now: f64) -> Decision {
        let Some(active) = file.active() else {
            return Decision::none();
        };
        if self.in_cooldown(now) {
            return Decision::none();
        }
        if !file.auto_switch_enabled {
            // 끄면 소진 알림만
            return Decision::of(DecisionKind::NotifyExhaustedOnly, Some(active.id.clone()));
        }
        // 모델 전용 한도 + 사용자 핀 → 머문다.
        if hit.model_scoped && active.user_pinned {
            return Decision::none();
        }
        let marked = Self::marked_file(file, &active.id, hit, now);
        match Self::first_available(&marked, &active.id, now) {
            None => Decision::of(DecisionKind::AllExhausted, None),
            Some(next) => Decision::switch_to(next, SwitchReason::ActiveExhausted),
        }
    }

    fn marked_file(
        file: &AccountsFile,
        active_id: &str,
        hit: &RateLimitHit,
        now: f64,
    ) -> AccountsFile {
        let mut f = file.clone();
        if let Some(a) = f.accounts.iter_mut().find(|a| a.id == active_id) {
            a.rate_limit = Some(RateLimitInfo::new(
                hit.effective_resets_at(now),
                now,
                hit.model_scoped,
                "claude",
            ));
        }
        f
    }

    // ---------- 임계값 선제 전환 (advisory) ----------

    /// 후보 탐색을 다시 돌려도 되는가 — 순수 판정. 갈 곳이 없다고 판정한 뒤 백오프 창 안에는 다시
    /// 걷지 않는다(5분마다 풀 전체를 재탐색하며 폴백들을 계속 건드리는 것을 막는다).
    pub fn should_probe_candidates(&self, last_no_candidate_at: Option<f64>, now: f64) -> bool {
        match last_no_candidate_at {
            None => true,
            Some(t) => now >= t + self.candidate_probe_backoff,
        }
    }

    /// 후보 1개를 어떻게 조회할지 — 순수 함수(네트워크, IO 없음).
    ///
    /// 건강한 폴백의 토큰을 함부로 회전시키지 않기 위한 게이트다: 저장 토큰이 아직 유효하면 그대로
    /// 조회하고, 만료됐을 때만 refresh 로 승격하되 계정당 쿨다운을 둔다.
    pub fn candidate_probe_action(
        expires_at: Option<f64>,
        now: f64,
        last_refresh_attempt_at: Option<f64>,
        cooldown: f64,
    ) -> CandidateProbeAction {
        if expires_at.is_none_or(|e| e > now) {
            return CandidateProbeAction::UseStoredToken;
        }
        if last_refresh_attempt_at.is_some_and(|t| now < t + cooldown) {
            return CandidateProbeAction::SkipCooldown;
        }
        CandidateProbeAction::Escalate
    }

    /// 임계값 선제 경고 판정. 후보 검증(네트워크)은 호출자가 미리 끝내고 결과만 넘긴다.
    ///
    /// `already_advised` 는 호출자가 "직전 advised resets_at == 이번 advisory 의 resets_at" 으로
    /// 계산해 넣는다(단순 존재 여부가 아니다 — 창이 바뀌면 다시 알려야 한다).
    pub fn check_advisory(
        &self,
        file: &AccountsFile,
        active_id: &str,
        verified_candidate: Option<&str>,
        already_advised: bool,
        now: f64,
    ) -> Decision {
        let Some(active) = file.active() else {
            return Decision::none();
        };
        let Some(advisory) = active.advisory.as_ref().filter(|_| active.id == active_id) else {
            return Decision::none();
        };

        // ★ 자동 전환이 꺼져 있으면 알림만 — **쿨다운 가드보다 먼저** 평가한다. 알림만 하는 결정은
        //   전환을 실행하지 않으므로 쿨다운 보호가 필요 없다. 쿨다운을 먼저 두면 무관한 전환의 쿨다운
        //   창이 이 알림을 영구히 삼켜버린다.
        if !file.auto_switch_enabled {
            return if already_advised {
                Decision::none()
            } else {
                Decision::of(DecisionKind::NotifyAdvisoryOnly, Some(active.id.clone()))
            };
        }

        // 여기부터는 실제로 전환을 실행할 수 있는 분기들뿐이다.
        if self.in_cooldown(now) {
            return Decision::none();
        }

        // 경고를 보고 나서 사용자가 **일부러 돌아온** 핀만 거부권을 갖는다. 경고 이전의 핀(또는 시각
        // 없는 구버전 핀)은 "경고를 보고 선택한 것"이 아니므로 거부권 없음.
        if active.user_pinned && active.pinned_at.is_some_and(|p| p > advisory.detected_at) {
            return Decision::none();
        }

        match verified_candidate {
            None => Decision::none(), // 검증된 후보가 없으면 조용히 머문다(알림도 전환도 없음)
            Some(c) => Decision::switch_to(c.to_string(), SwitchReason::ThresholdAdvisory),
        }
    }

    pub fn on_tick(&self, file: &AccountsFile, now: f64) -> Decision {
        if !file.auto_switch_enabled || self.in_cooldown(now) {
            return Decision::none();
        }
        let Some(active) = file.active() else {
            return Decision::none();
        };

        // (A) 자가복구: 활성이 소진/로그인만료인데 여전히 활성이면 여유 계정으로 전환
        if active.auto_switch_may_leave(now) {
            if let Some(next) = Self::first_available(file, &active.id, now) {
                return Decision::switch_to(next, SwitchReason::ActiveExhausted);
            }
        }

        // (B) primary 복귀 — 현재 fallback 활성이 "자동 전환"의 결과일 때만
        let Some(primary) = file.primary() else {
            return Decision::none();
        };
        if !file.auto_switched_from_primary || active.id == primary.id || primary.needs_reauth {
            return Decision::none();
        }
        // ★ 두 게이트 중 **있는 것 전부**를 지나야 복귀한다. rate_limit 만 검사하면 advisory 만 보고
        //   떠난 경우(rate_limit 없음) 가드가 통째로 스킵돼, 쿨다운이 풀리는 순간 primary 로 돌아갔다가
        //   아직 임계값 위인 primary 를 다시 떠나는 2분 주기 핑퐁이 창 리셋까지 계속된다.
        let gate = [
            primary.rate_limit.as_ref().map(|r| r.resets_at),
            primary.advisory.as_ref().map(|a| a.resets_at),
        ]
        .into_iter()
        .flatten()
        .map(|r| r + self.margin)
        .fold(None, |acc: Option<f64>, r| {
            Some(acc.map_or(r, |a| a.max(r)))
        });
        if gate.is_some_and(|g| now < g) {
            return Decision::none();
        }
        Decision::switch_to(primary.id.clone(), SwitchReason::PrimaryRecovered)
    }
}
