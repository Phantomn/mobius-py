//! 자동 전환 데몬 — AppState.tick/apply/preflight/proactiveRefresh 포팅.
//!
//! macOS 앱의 3초 타이머 루프를 foreground 프로세스로 옮긴 것. 게이트별 상수는 실측값.
//! 매 틱: (외부 CLI 변경 반영 위해) store 리로드 → reconcile/adopt(15s) → 활성 스냅샷 동기화(5m)
//! → 만료임박 폴백 선제 refresh(1h) → 세션 로그 스캔 → 엔진 결정 실행.

use crate::autoswitch::{
    AutoSwitchEngine, CandidateProbeAction, Decision, DecisionKind, SwitchReason,
};
use crate::claude_config::ClaudeConfigIO;
use crate::codex_config::CodexConfigIO;
use crate::env::MobiusEnvironment;
use crate::error::Result;
use crate::fallback_check::{FallbackAuthChecker, FallbackCheckResult};
use crate::log_watcher::SessionLogWatcher;
use crate::models::{AccountKind, AdvisoryRecord, RateLimitInfo, UsageSnapshot};
use crate::notify::notify;
use crate::ratelimit_parser::{HitKind, RateLimitHit};
use crate::store::AccountStore;
use crate::switcher::Switcher;
use crate::{codex_usage, credentials, timeutil, token_usage, usage};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// 알림 출구 (제목, 본문).
pub type Notifier = Box<dyn Fn(&str, &str)>;

pub const TICK_INTERVAL: f64 = 3.0;
pub const RECONCILE_INTERVAL: f64 = 15.0;
pub const ACTIVE_SNAPSHOT_SYNC_INTERVAL: f64 = 5.0 * 60.0;
pub const PROACTIVE_SWEEP_INTERVAL: f64 = 3600.0;
pub const PROACTIVE_RENEW_WINDOW: f64 = 3.0 * 24.0 * 3600.0;
pub const PROACTIVE_PER_ACCOUNT_GATE: f64 = 6.0 * 3600.0;
/// needsReauth 딱지가 붙은 계정의 회복(사용자가 `claude /login` 으로 직접 복구)을 확인하는 주기.
/// upstream 은 팝오버 열 때마다 돌지만, 데몬엔 UI 이벤트가 없으므로 시간 게이트로 대신한다.
/// 딱지 붙은 계정만 대상이라 평시 네트워크는 0이다.
pub const REAUTH_RECHECK_INTERVAL: f64 = 30.0 * 60.0;
pub const CODEX_USAGE_POLL_INTERVAL: f64 = 5.0 * 60.0;
/// 로그 hit 검증용 usage 조회의 최소 간격(계정당). 한 번도 본 적 없는 큰 세션 파일이 과거 hit 를
/// 무더기로 쏟아낼 때 조회가 hit 수만큼 늘어나는 것을 막는다.
/// ★ 이 창 안에 도착한 hit 는 **버리지 않는다** — 판정 보류(Unknown)로 두고 다시 시도한다.
pub const USAGE_VERIFY_MIN_INTERVAL: f64 = 15.0;
/// 판정 못 한 트리거를 보관하는 한도. 지나면 조용히 버린다 — 그 이상 붙들어 봐야 "확인 못 했는데
/// 기록" = 오귀인 날조라, #19 를 우리 손으로 재현하는 셈이다.
pub const PENDING_HIT_TTL: f64 = 15.0 * 60.0;
/// 후보 탐색에서 만료된 폴백 토큰을 refresh 로 승격할 때의 계정당 재시도 쿨다운.
pub const PROBE_REFRESH_COOLDOWN: f64 = 30.0 * 60.0;
/// 활성 계정 타임라인 보관 길이. 실측 최장 턴이 56분이므로 전환이 잦아도 그 지평을 덮는다.
pub const ACTIVE_TIMELINE_MAX: usize = 64;

/// 로그 hit 판정 — **3-값이다.**
///
/// ★ 왜 Option 이 아닌가: 판정을 있음/없음 이진으로 접었더니 실제 도메인의 네 결과 ①확인됨 ②확인 결과
///   아님 ③아직 모름 ④이 증거로는 판정 불가 중 ③④가 전부 ②로 흡수됐다. 증거 스트림이 **일회성**이라
///   (워처 오프셋은 전진하고, 사용자는 한도 에러를 보면 타이핑을 멈춘다) ②는 파괴적이다 — 조회가 한 번
///   실패한 것만으로 진짜 소진이 영영 기록되지 않는다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// 이 계정이 실제로 소진 — 기록한다.
    Confirmed,
    /// 이 계정은 여유 — 그 hit 는 다른 계정 것이다. 버린다.
    Refuted,
    /// 판정 못 함 — 트리거를 보관해 다시 시도한다.
    Unknown,
}

/// 사용량 스냅샷으로 hit 를 판정하고, 확정이면 기록할 한도를 만든다.
fn confirmed_limit(
    snap: &UsageSnapshot,
    hit: &RateLimitHit,
    now: f64,
) -> (Verdict, Option<RateLimitInfo>) {
    let (verdict, reset) = verify_verdict(snap, hit, now);
    if verdict != Verdict::Confirmed {
        return (verdict, None);
    }
    // API 가 시각을 안 줬을 때만 로그/24h 폴백에 기댄다
    let reset = reset.unwrap_or_else(|| hit.effective_resets_at(now));
    (
        verdict,
        Some(RateLimitInfo::new(reset, now, hit.model_scoped, "claude")),
    )
}

/// usage 스냅샷으로 hit 를 판정한다 — 순수 함수(네트워크, IO 없음).
/// 돌려주는 리셋 시각은 Confirmed 일 때만 의미가 있고, None 이면 호출자가 hit 의 폴백(24시간)을 쓴다.
pub fn verify_verdict(
    snap: &UsageSnapshot,
    _hit: &RateLimitHit,
    now: f64,
) -> (Verdict, Option<f64>) {
    // ★ 월간 지출 한도(P3)도 **계정 창으로 교차 확인한다** — 지출 한도 블록으로 판정하지 않는다.
    //   upstream 실측(2026-07-13): 이 메시지는 표시 우선순위(override)라 플랜 창이 여유인 상태에서도
    //   뜨고 세션은 정상 동작한다. P3 자체는 "계정을 못 쓴다"의 증거가 아니다 — 그대로 기록하면 24h
    //   동안 멀쩡한 계정이 막힌다. 반대로 진짜 창 소진과 겹치면 이 메시지가 창 소진을 가리므로 창을 확인한다.
    if !snap.exhausted_account_window() {
        return (Verdict::Refuted, None);
    }
    match snap.account_reset_after(now) {
        // 소진인데 아직 안 지난 리셋 시각이 없다 = 응답이 낡았다. "여유"와 구분해 보류한다.
        None => (Verdict::Unknown, None),
        Some(reset) => (Verdict::Confirmed, Some(reset)),
    }
}

fn is_dead(r: FallbackCheckResult) -> bool {
    use FallbackCheckResult::*;
    matches!(r, Dead | LocallyDead | NoRefreshToken | StoreFailed)
}

pub struct Daemon {
    pub env: MobiusEnvironment,
    pub store: AccountStore,
    pub switcher: Switcher,
    pub engine: AutoSwitchEngine,
    pub watcher: SessionLogWatcher,
    pub fallback_checker: FallbackAuthChecker,
    /// usage 조회 transport — 시험이 네트워크 없이 주입한다(None = 실제 HTTP).
    pub usage_transport: Option<Box<usage::Transport>>,
    pub codex_usage_transport: Option<Box<codex_usage::Transport>>,
    /// setup-token 사용률 조회 transport — 시험이 주입한다(None = 실제 HTTP).
    pub token_usage_transport: Option<Box<token_usage::Transport>>,
    /// 알림 출구 — 시험이 가로챈다.
    pub notifier: Notifier,
    last_reconcile: f64,
    /// 시험이 5분 싱크를 강제로 다시 돌릴 때 -inf 로 되돌린다.
    pub last_active_sync: f64,
    last_proactive_sweep: f64,
    last_proactive_refresh: HashMap<String, f64>,
    last_reauth_recheck: HashMap<String, f64>,
    last_codex_usage_poll: f64,
    last_usage_verify: HashMap<String, f64>,
    last_usage_refresh_attempt: HashMap<String, f64>,
    last_advised_resets_at: HashMap<String, f64>,
    last_no_candidate_at: Option<f64>,
    /// 판정 못 한 트리거 (account_id, hit, 최초 도착 시각). 슬롯 하나면 충분하다 — 같은 계정의 여러
    /// hit 는 구분 불가능한 같은 증거("뭔가 한도라고 했다")다.
    pending_hit: Option<(String, RateLimitHit, f64)>,
    /// 활성 계정 타임라인 (가능한 최이른, 관찰 시각, 계정 id) — hit 의 귀속 시각을 계정으로 되돌린다.
    active_timeline: Vec<(f64, f64, Option<String>)>,
    last_tick_at: Option<f64>,
    stop: Arc<AtomicBool>,
}

impl Daemon {
    pub fn new(env: MobiusEnvironment) -> Result<Self> {
        let store = AccountStore::new(env.clone())?;
        Ok(Self {
            switcher: Switcher::new(ClaudeConfigIO::new(env.clone())),
            watcher: SessionLogWatcher::new(env.clone()),
            env,
            store,
            engine: AutoSwitchEngine::default(),
            fallback_checker: FallbackAuthChecker::default(),
            usage_transport: None,
            codex_usage_transport: None,
            token_usage_transport: None,
            notifier: Box::new(notify),
            last_reconcile: f64::NEG_INFINITY,
            last_active_sync: f64::NEG_INFINITY,
            last_proactive_sweep: f64::NEG_INFINITY,
            last_proactive_refresh: HashMap::new(),
            last_reauth_recheck: HashMap::new(),
            last_codex_usage_poll: f64::NEG_INFINITY,
            last_usage_verify: HashMap::new(),
            last_usage_refresh_attempt: HashMap::new(),
            last_advised_resets_at: HashMap::new(),
            last_no_candidate_at: None,
            pending_hit: None,
            active_timeline: Vec::new(),
            last_tick_at: None,
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    /// 시험용 — 판정 못 해 보관 중인 hit 가 있는가(Python 판 `_pending_hit is not None`).
    pub fn has_pending_hit(&self) -> bool {
        self.pending_hit.is_some()
    }

    fn notify(&self, title: &str, body: &str) {
        (self.notifier)(title, body)
    }

    // ---------- 루프 ----------

    pub fn run(&mut self) {
        for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            let _ = signal_hook::flag::register(sig, self.stop.clone());
        }
        self.notify("자동 전환 데몬 시작", "세션 로그를 감시합니다.");
        while !self.stop.load(Ordering::Relaxed) {
            // 한 틱 실패(오류, 패닉)가 데몬을 죽이지 않도록
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.tick(timeutil::now())
            })) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => println!("[mobius] tick 오류: {e}"),
                Err(_) => println!("[mobius] tick 패닉"),
            }
            // 짧은 슬립을 여러 번 나눠 종료 신호에 빠르게 반응
            let mut slept = 0.0;
            while slept < TICK_INTERVAL && !self.stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                slept += 0.5;
            }
        }
        println!("[mobius] 데몬 종료");
    }

    fn reconcile_all(&mut self) -> Result<()> {
        self.switcher
            .adopt_live_account_if_unregistered(&mut self.store)?;
        self.switcher
            .adopt_codex_account_if_unregistered(&mut self.store)?;
        self.switcher.reconcile(&mut self.store)
    }

    pub fn tick(&mut self, now: f64) -> Result<()> {
        self.store.reload(); // 외부 CLI(switch/auto)의 변경을 반영

        if now - self.last_reconcile >= RECONCILE_INTERVAL {
            self.last_reconcile = now;
            let _ = self.reconcile_all();
        }

        if now - self.last_active_sync >= ACTIVE_SNAPSHOT_SYNC_INTERVAL {
            self.last_active_sync = now;
            let synced = self
                .switcher
                .refresh_active_snapshot_if_stable(&mut self.store)
                .unwrap_or(false);
            // 임계값 폴은 **싱크 성사 뒤에만** — 저장 secret 이 방금 갱신됐으므로 라이브를 한 번 더
            // 읽지 않는다(같은 5분 블록이 라이브 자격증명 1회를 나눠 쓴다).
            if synced && self.store.file.advisory_enabled {
                if let Err(e) = self.poll_threshold(now) {
                    println!("[mobius] 임계값 폴 오류: {e}");
                }
            }
        }

        // 전환(자기, 외부 무관)을 타임라인에 남긴다 — 스캔보다 **먼저**. 이번 틱에 읽을 hit 의 귀속
        // 좌표가 이 시각 이전이어야 하므로, 늦게 기록하면 방금 전환을 못 본 채 판정한다.
        self.note_active(now, false);

        self.clear_expired_rate_limits(now);
        if now - self.last_codex_usage_poll >= CODEX_USAGE_POLL_INTERVAL {
            self.last_codex_usage_poll = now;
            if let Err(e) = self.poll_codex_usage(now) {
                println!("[mobius] Codex 사용량 폴 오류: {e}");
            }
        }
        self.recheck_flagged_accounts(now);

        if now - self.last_proactive_sweep >= PROACTIVE_SWEEP_INTERVAL {
            self.last_proactive_sweep = now;
            self.proactive_refresh_expiring_fallbacks(now)?;
        }

        // 세션 로그의 hit 는 **증거가 아니라 트리거**다 — 라인에 계정이 적혀 있지 않으므로 활성 계정에
        // 귀속시키면 오귀인이 난다(verify_hit 참조). 판정은 usage API 가 한다.
        let active_id = self.store.file.active_account_id.clone();
        // ★ 스캔 **앞**에서 재시도한다 — 여기서 소진이 확정되면 기록이 남아, 같은 틱의 새 hit 들은
        //   is_limited 게이트에 걸려 조회 없이 끝난다.
        self.retry_pending_hit(active_id.as_deref(), now)?;
        for hit in self.watcher.scan(now) {
            // ★ 먼저 **귀속 시각으로 주인을 찾는다** (이슈 #19 근본 수정). 성공하면 네트워크 0.
            //   월간 지출 hit(P3)은 제외 — 주인은 알아도 "그게 창 소진인가" 는 여전히 교차 확인이
            //   필요하다. 리셋 시각 없는 변형(P5)은 귀속돼도 기록하지 않는다 — 24시간 폴백을 박으면
            //   실제로 2시간 뒤 풀릴 계정을 하루 막는다. 그 시각은 API 만 안다.
            let owner = if hit.resets_at.is_some() {
                self.owner_for(&hit, now)
            } else {
                None
            };
            if let (Some(owner), HitKind::Window) = (owner, hit.kind) {
                self.record_attributed(&owner, &hit, now);
                continue;
            }
            let Some(active) = active_id.as_deref() else {
                continue;
            };
            let (verdict, info) = self.verify_hit(active, &hit, now)?;
            match (verdict, info) {
                (Verdict::Unknown, _) => {
                    // 트리거를 보관한다. 버리면 안 되는 이유는 Verdict 주석 참조.
                    if self.pending_hit.as_ref().is_none_or(|p| p.0 != active) {
                        self.pending_hit = Some((active.to_string(), hit, now));
                    }
                }
                (verdict, info) => {
                    // Confirmed/Refuted 는 방금 뜬 스냅샷(또는 이미 있는 기록)에서 나온 판정이라
                    // 보관 중인 옛 트리거보다 새롭다 — 보류를 정리한다.
                    self.pending_hit = None;
                    if let (Verdict::Confirmed, Some(info)) = (verdict, info) {
                        self.record_and_apply(active, info, &hit, now);
                    }
                }
            }
        }
        let decision = self.engine.on_tick(&self.store.file, now);
        self.apply(decision, now)?;
        self.last_tick_at = Some(now);
        Ok(())
    }

    // ---------- 결정 실행 ----------

    fn nick(&self, account_id: Option<&str>) -> String {
        account_id
            .and_then(|id| self.store.file.accounts.iter().find(|a| a.id == id))
            .map_or_else(|| "?".to_string(), |p| p.nickname.clone())
    }

    fn apply(&mut self, decision: Decision, now: f64) -> Result<()> {
        match decision.kind {
            DecisionKind::None => return Ok(()),
            DecisionKind::AllExhausted => {
                self.notify(
                    "모든 계정 한도 소진",
                    "전환 가능한 계정이 없습니다. 리셋을 기다려주세요.",
                );
                return Ok(());
            }
            DecisionKind::NotifyExhaustedOnly => {
                let name = self.nick(decision.target_id.as_deref());
                self.notify(
                    "한도 소진 — 자동 전환이 꺼져 있습니다",
                    &format!("{name} 계정이 한도에 도달했습니다. 수동으로 전환하세요."),
                );
                return Ok(());
            }
            DecisionKind::NotifyAdvisoryOnly => {
                // ★ 소진이 **아니다** — 문구에 소진 표현을 쓰면 거짓말이 된다.
                let name = self.nick(decision.target_id.as_deref());
                self.notify(
                    &format!("⚠️ {name} 계정 한도가 가까워요"),
                    "설정한 임계값에 도달했어요. 자동 전환이 꺼져 있으니 필요하면 직접 전환하세요.",
                );
                return Ok(());
            }
            DecisionKind::SwitchTo => {}
        }
        let Some(target_id) = decision.target_id else {
            return Ok(());
        };
        let reason = decision.reason;
        // 자동 폴백으로 넘어가기 직전 실제 refresh 로 대상 생사 확인 → 죽었으면 취소
        if matches!(
            reason,
            Some(SwitchReason::ActiveExhausted | SwitchReason::ThresholdAdvisory)
        ) && !self.preflight_fallback(&target_id, now)?
        {
            return Ok(());
        }
        let from_id = self.store.file.active_account_id.clone();
        if let Err(e) = self.switcher.switch_to(&mut self.store, &target_id) {
            println!("[mobius] 자동 전환 실패: {e}");
            return Ok(());
        }
        self.engine.note_switched(now);
        // 자기 전환은 **시각을 정확히 안다** — 다음 틱의 관찰(불확실 구간)을 기다리지 않는다.
        self.note_active(now, true);
        let from_exhausted = matches!(
            reason,
            Some(SwitchReason::ActiveExhausted | SwitchReason::ThresholdAdvisory)
        );
        let _ = self
            .store
            .set_auto_switched_from_primary(from_exhausted, "claude");
        let name = self.nick(Some(&target_id));
        match reason {
            Some(SwitchReason::PrimaryRecovered) => self.notify(
                &format!("✅ {name} 계정으로 복귀"),
                "한도가 초기화돼 주 계정으로 돌아왔어요.",
            ),
            Some(SwitchReason::ThresholdAdvisory) => {
                // ★ 소진이 아니라 **선제** 전환 — 문구를 구분한다.
                let from = self.nick(from_id.as_deref());
                self.notify(
                    &format!("🔄 {name} 계정으로 미리 전환"),
                    &format!("{from} 한도가 가까워져 미리 옮겼어요. 새 claude 세션부터 적용돼요."),
                )
            }
            _ => {
                let from = self.nick(from_id.as_deref());
                self.notify(
                    &format!("🔄 {name} 계정으로 전환"),
                    &format!("{from} 한도 소진 → {name}. 새 claude 세션부터 적용돼요."),
                )
            }
        }
        Ok(())
    }

    // ---------- Codex ----------

    /// 현재 통합 계정의 Codex 한도를 조회하고 Codex fallback 을 적용한다.
    fn poll_codex_usage(&mut self, now: f64) -> Result<()> {
        let Some(active) = self.store.file.active().cloned() else {
            return Ok(());
        };
        let Some(stored) = self.store.codex_secret(&active.id)? else {
            return Ok(());
        };
        let snap = match CodexConfigIO::parse_auth(&stored.auth_blob)
            .and_then(|auth| codex_usage::fetch(&auth, now, self.codex_usage_transport.as_deref()))
        {
            Ok(Some(s)) => s,
            _ => return Ok(()), // 인증 형식 오류, 토큰 거부, 네트워크, 해석 실패 — 판단 근거 없음
        };
        let Some(reset) = snap.account_reset_after(now) else {
            if active.codex_rate_limit.is_some() {
                self.store
                    .update(&active.id, |p| p.codex_rate_limit = None)?;
            }
            return self.restore_codex_primary(&active.id, now);
        };
        self.store.update(&active.id, |p| {
            p.codex_rate_limit = Some(RateLimitInfo::new(reset, now, false, "codex"))
        })?;
        if !self.store.file.auto_switch_enabled {
            return Ok(());
        }
        if let Some(target) = self.probe_codex_candidate(&active.id, now)? {
            self.switch_codex_account(&target, now);
        }
        Ok(())
    }

    fn probe_codex_candidate(&self, active_id: &str, now: f64) -> Result<Option<String>> {
        for p in &self.store.file.accounts {
            if p.id == active_id || p.codex_rate_limit.is_some() {
                continue;
            }
            let Some(stored) = self.store.codex_secret(&p.id)? else {
                continue;
            };
            let snap = CodexConfigIO::parse_auth(&stored.auth_blob).and_then(|auth| {
                codex_usage::fetch(&auth, now, self.codex_usage_transport.as_deref())
            });
            if let Ok(Some(s)) = snap {
                if s.account_reset_after(now).is_none() {
                    return Ok(Some(p.id.clone()));
                }
            }
        }
        Ok(None)
    }

    fn switch_codex_account(&mut self, target_id: &str, now: f64) {
        let from_id = self.store.file.active_account_id.clone();
        if let Err(e) = self.switcher.switch_to(&mut self.store, target_id) {
            println!("[mobius] Codex 자동 전환 실패: {e}");
            return;
        }
        self.engine.note_switched(now);
        self.note_active(now, true);
        let _ = self.store.set_auto_switched_from_primary(true, "codex");
        let (to, from) = (self.nick(Some(target_id)), self.nick(from_id.as_deref()));
        self.notify(
            &format!("🔄 {to} 계정으로 전환"),
            &format!("{from} Codex 한도 소진 → {to}"),
        );
    }

    fn restore_codex_primary(&mut self, active_id: &str, now: f64) -> Result<()> {
        if !self.store.file.auto_switched_from_primary
            || self.store.file.auto_switched_source.as_deref() != Some("codex")
        {
            return Ok(());
        }
        let Some(primary) = self.store.file.primary().cloned() else {
            return Ok(());
        };
        if primary.id == active_id || self.store.codex_secret(&primary.id)?.is_none() {
            return Ok(());
        }
        if primary.codex_rate_limit.is_some() {
            return Ok(());
        }
        if self
            .switcher
            .switch_to(&mut self.store, &primary.id)
            .is_err()
        {
            return Ok(());
        }
        self.engine.note_switched(now);
        self.note_active(now, true);
        self.store.set_auto_switched_from_primary(false, "claude")?;
        self.notify(
            &format!("✅ {} 계정으로 복귀", primary.nickname),
            "Codex 한도가 초기화돼 주 계정으로 돌아왔어요.",
        );
        Ok(())
    }

    // ---------- 임계값 선제 전환 ----------

    /// 활성 계정 사용률을 보고 advisory 를 set/clear 한 뒤, 유효하면 후보 탐색 → 판정 → 적용.
    ///
    /// **5분 싱크 성사 뒤에만** 호출된다 — 활성 secret 이 방금 갱신됐으므로 저장 스냅샷으로 조회한다
    /// (라이브 2차 읽기 없음).
    fn poll_threshold(&mut self, now: f64) -> Result<()> {
        let Some(active) = self.store.file.active().cloned() else {
            return Ok(());
        };
        if active.needs_reauth {
            return Ok(());
        }
        let Some(snap) = self.store.secret(&active.id)? else {
            return Ok(());
        };
        let usage_snap =
            match usage::fetch(&snap.credentials_blob, now, self.usage_transport.as_deref()) {
                Ok(Some(s)) => s,
                _ => return Ok(()),
            };

        let threshold = self.store.file.advisory_threshold;
        let util = usage_snap.five_hour_percent.unwrap_or(0.0);

        // 히스테리시스 set/clear. set: 임계값 이상 + 리셋 시각 존재 → detected_at 보존해 세운다.
        // clear: 밴드 아래(임계값-5 이하) + 기존 advisory 존재 → 해제하되 백오프, last-advised 맵은
        //        **건드리지 않는다**(새 창은 resets_at 이 달라 자연히 재알림된다).
        // 그 사이(밴드 내부)면 그대로 둔다.
        match usage_snap.five_hour_resets_at {
            Some(resets_at) if AdvisoryRecord::should_set(util, threshold) => {
                let detected_at = active.advisory.as_ref().map_or(now, |a| a.detected_at);
                self.store.set_advisory(
                    &active.id,
                    Some(AdvisoryRecord {
                        utilization: util,
                        resets_at,
                        detected_at,
                    }),
                )?;
            }
            _ if AdvisoryRecord::should_clear(util, threshold) && active.advisory.is_some() => {
                self.store.set_advisory(&active.id, None)?;
            }
            _ => {}
        }

        let advisory = match self.store.file.active() {
            Some(a) if a.id == active.id => match &a.advisory {
                Some(ad) => ad.clone(),
                None => return Ok(()),
            },
            _ => return Ok(()),
        };

        // 후보 탐색은 "전환 가능"할 때만 — 자동 전환이 켜져 있고 백오프 창을 지났을 때. 꺼져 있으면
        // 후보는 알림 경로에서 쓰이지 않으므로 탐색(네트워크)도 생략한다.
        let mut verified_candidate = None;
        if self.store.file.auto_switch_enabled
            && self
                .engine
                .should_probe_candidates(self.last_no_candidate_at, now)
        {
            verified_candidate = self.probe_candidate(threshold, now)?;
            // 후보 있으면 백오프 리셋, 없으면 지금부터 백오프 시작.
            // ★ 여기서만 리셋한다 — advisory clear 에서는 절대 리셋하지 않는다(오실레이션 방어).
            self.last_no_candidate_at = if verified_candidate.is_some() {
                None
            } else {
                Some(now)
            };
        }

        // ★★★ 로드-베어링 순서 — 절대 재배열 금지.
        // "맵을 먼저 쓰고 플래그를 계산"하면 비교가 항상 같아져 already_advised 가 영원히 true 가 되고,
        // 토글-off 알림(NotifyAdvisoryOnly)이 영구히 삼켜진다(엔진 시험은 플래그를 파라미터로
        // 주입받아 초록으로 남는다 — 포착, 비교, 호출, 쓰기 순서로만 잡힌다).
        //   1) 직전 last-advised resets_at 을 **맵 쓰기 전에** 지역 변수로 포착
        let prior_advised = self.last_advised_resets_at.get(&active.id).copied();
        //   2) 포착한 지역 값과 이번 advisory 를 비교
        let already_advised = prior_advised == Some(advisory.resets_at);
        //   3) 엔진 판정 → 적용
        let decision = self.engine.check_advisory(
            &self.store.file,
            &active.id,
            verified_candidate.as_deref(),
            already_advised,
            now,
        );
        self.apply(decision, now)?;
        //   4) **그런 다음에야** 이번 폴의 resets_at 을 맵에 쓴다(토글 상태 무관)
        self.last_advised_resets_at
            .insert(active.id, advisory.resets_at);
        Ok(())
    }

    /// advisory 가 걸린 활성 계정의 폴백 후보를 우선순위대로 검증. 임계값 미만인 첫 후보.
    ///
    /// ★ 네트워크 refresh 는 `Escalate`(만료 + 쿨다운 경과)에서만 — 멀쩡한 폴백의 토큰을 회전시켜
    ///   벽돌로 만들지 않기 위한 가드다. 이 메서드는 checker 가 스스로 하는 것 이상으로 needs_reauth 를
    ///   마킹하지 않는다(알림도 없음).
    fn probe_candidate(&mut self, threshold: f64, now: f64) -> Result<Option<String>> {
        let active = self.store.file.active_account_id.clone();
        let ids: Vec<String> = self
            .store
            .file
            .accounts
            .iter()
            .map(|p| p.id.clone())
            .collect();
        for id in ids {
            let skip = self
                .store
                .file
                .accounts
                .iter()
                .find(|p| p.id == id)
                .is_none_or(|p| {
                    Some(&p.id) == active.as_ref() || p.is_limited(now) || p.needs_reauth
                });
            if skip {
                continue;
            }
            let Some(snap) = self.store.secret(&id)? else {
                continue;
            };
            let mut blob = snap.credentials_blob;
            match AutoSwitchEngine::candidate_probe_action(
                credentials::expires_at(&blob),
                now,
                self.last_usage_refresh_attempt.get(&id).copied(),
                PROBE_REFRESH_COOLDOWN,
            ) {
                CandidateProbeAction::SkipCooldown => continue, // 만료 + 쿨다운 중 — 죽었다고 단정하지 않고 넘어간다
                CandidateProbeAction::Escalate => {
                    self.last_usage_refresh_attempt.insert(id.clone(), now);
                    let r = self.fallback_checker.check(
                        &mut self.store,
                        &id,
                        active.as_deref(),
                        now,
                        true,
                    )?;
                    if r != FallbackCheckResult::RefreshedAlive {
                        continue; // checker 가 이미 마킹 — 추가 알림 없이 스킵
                    }
                    self.last_usage_refresh_attempt.remove(&id);
                    let Some(fresh) = self.store.secret(&id)? else {
                        continue;
                    };
                    blob = fresh.credentials_blob; // 회전된 신선한 토큰으로 조회
                }
                CandidateProbeAction::UseStoredToken => {}
            }
            let Ok(Some(s)) = usage::fetch(&blob, now, self.usage_transport.as_deref()) else {
                continue;
            };
            if s.five_hour_percent.unwrap_or(0.0) < threshold {
                return Ok(Some(id)); // 임계값 미만 = 검증된 후보
            }
        }
        Ok(None)
    }

    // ---------- 귀속 (이슈 #19 근본 수정) ----------

    /// 활성 계정이 바뀌었으면 타임라인에 남긴다 — `(가능한 최이른, 관찰, 계정)`.
    ///
    /// ★ 두 시각을 따로 드는 이유: **자기 전환만 시각을 안다.** 외부 전환(사용자의 `claude /login`,
    ///   다른 도구)은 reconcile 이 늦게 관찰하므로 실제 시각은 (직전 틱, 지금] 어딘가다. 하나로 접으면
    ///   그 폭이 "확실히 안 바뀌었다"로 둔갑해, 이 수정이 없애려는 추측이 다시 들어온다.
    fn note_active(&mut self, now: f64, exact: bool) {
        let active = self.store.file.active_account_id.clone();
        if self.active_timeline.last().is_some_and(|e| e.2 == active) {
            return;
        }
        let earliest = if exact {
            now
        } else {
            self.last_tick_at.unwrap_or(f64::NEG_INFINITY)
        };
        self.active_timeline.push((earliest, now, active));
        let excess = self
            .active_timeline
            .len()
            .saturating_sub(ACTIVE_TIMELINE_MAX);
        self.active_timeline.drain(..excess);
    }

    /// 이 hit 의 주인. **구간 내내 활성이 그대로였을 때만** 답한다.
    ///
    /// ★ 왜 점이 아니라 구간인가: hit 의 타임스탬프는 요청 시각이 아니라 429 **재시도가 끝난** 시각이다
    ///   (실측 2026-08-15: 2분 6초 — 엔진 쿨다운 120초보다 길어서 시간 창으로는 못 막는다). 요청이 살아
    ///   있던 구간 `[자격증명이 묶였을 수 있는 최이른 시각, 로그에 찍힌 시각]` 안에서 전환이 일어날 수
    ///   있었다면 이 hit 의 주인은 **원리적으로 불확정**이다.
    ///
    /// ★ 이 판정은 "자격증명이 턴 시작에 묶인다" 같은 **가정을 쓰지 않는다.** 구간 안에 전환이 없었다면
    ///   어떤 결합 규칙이든 답은 하나다. 있었다면 답하지 않는다 — 그때만 usage 검증으로 넘긴다.
    fn owner_for(&self, hit: &RateLimitHit, now: f64) -> Option<String> {
        let bind = hit.bound_at?;
        let end = hit.observed_at.unwrap_or(now).max(bind);
        let timeline = &self.active_timeline;
        // bind 시점에 **이미 확정돼 있던** 상태(관찰까지 끝난 항목)를 찾는다.
        let mut idx = None;
        for (i, (_earliest, observed, _)) in timeline.iter().enumerate() {
            if *observed <= bind {
                idx = Some(i);
            } else {
                break;
            }
        }
        let idx = idx?; // 데몬 시작 전 — 모른다
        if timeline.get(idx + 1).is_some_and(|next| next.0 <= end) {
            return None; // 구간 안에서 바뀌었을 수 있다
        }
        timeline[idx].2.clone()
    }

    /// 귀속이 확정된 창 소진을 기록한다 — usage 조회 없이.
    ///
    /// 엔진 결정은 **그 계정이 아직 활성일 때만** 돌린다. on_rate_limit_hit 은 hit 을 인자 계정이 아니라
    /// 현재 활성 계정에 얹어 판단하므로, 이미 떠난 계정의 hit 로 부르면 엉뚱한 계정을 소진으로 보고
    /// 결정한다. 기록만 남기면 on_tick 의 자가복구가 이어 받는다.
    fn record_attributed(&mut self, account_id: &str, hit: &RateLimitHit, now: f64) {
        let Some(profile) = self.store.file.accounts.iter().find(|a| a.id == account_id) else {
            return;
        };
        if profile.is_limited(now) {
            return; // 같은 소진의 후속 hit — 알림 폭풍 차단
        }
        let info = RateLimitInfo::new(
            hit.effective_resets_at(now),
            now,
            hit.model_scoped,
            "claude",
        );
        if self.store.file.active_account_id.as_deref() == Some(account_id) {
            self.record_and_apply(account_id, info, hit, now);
            return;
        }
        let _ = self.store.update(account_id, |p| p.rate_limit = Some(info));
    }

    /// 확정된 소진을 기록하고 엔진 결정을 실행한다(인라인 경로와 보류 재시도 경로 공용).
    fn record_and_apply(
        &mut self,
        account_id: &str,
        info: RateLimitInfo,
        hit: &RateLimitHit,
        now: f64,
    ) {
        let mut h = RateLimitHit::new(Some(info.resets_at));
        h.kind = hit.kind;
        h.model_scoped = info.model_scoped;
        let _ = self.store.update(account_id, |p| p.rate_limit = Some(info));
        let decision = self.engine.on_rate_limit_hit(&self.store.file, &h, now);
        if let Err(e) = self.apply(decision, now) {
            println!("[mobius] 결정 실행 오류: {e}");
        }
    }

    /// 판정 못 하고 보관해 둔 트리거를 다시 판정한다.
    ///
    /// ★ 왜 보관하는가: 로그 hit 는 워처 오프셋이 전진해 **한 번만 배달**되고, 사용자는 한도 에러를 보면
    ///   타이핑을 멈춰 새 hit 이 오지 않는다. 조회 한 번 실패가 곧 영구 유실이다.
    /// ★ 활성 계정이 바뀌면 버린다: 판정은 그 계정의 토큰으로 조회해야 하는데 비활성 계정은 저장 토큰이
    ///   만료돼 refresh(토큰 회전)를 부르게 된다. 멀쩡한 폴백의 토큰을 한도 판정 때문에 회전시키지
    ///   않는다는 원칙이 우선이다.
    fn retry_pending_hit(&mut self, active_id: Option<&str>, now: f64) -> Result<()> {
        let Some((account_id, hit, first_seen)) = self.pending_hit.clone() else {
            return Ok(());
        };
        if active_id != Some(account_id.as_str()) {
            self.pending_hit = None;
            return Ok(());
        }
        if now - first_seen >= PENDING_HIT_TTL {
            self.pending_hit = None;
            println!(
                "[mobius] 한도 hit 판정 보류 만료 — {:.0}분간 usage 확인 실패로 폐기(귀속을 날조하지 않는다)",
                PENDING_HIT_TTL / 60.0
            );
            return Ok(());
        }
        let (verdict, info) = self.verify_hit(&account_id, &hit, now)?;
        if verdict == Verdict::Unknown {
            return Ok(()); // 계속 보관
        }
        self.pending_hit = None;
        if let (Verdict::Confirmed, Some(info)) = (verdict, info) {
            self.record_and_apply(&account_id, info, &hit, now);
        }
        Ok(())
    }

    /// 로그 hit 가 **정말 이 계정 것인지** usage API 로 확인한다.
    ///
    /// ★ 왜 필요한가 (실측 2026-08-15): 세션 로그의 rate-limit 라인에는 계정이 적혀 있지 않다. 실행 중
    ///   claude 세션은 자격증명을 메모리에 들고 있어 전환 뒤에도 **옛 계정의** 한도 에러를 계속 뱉는다.
    ///   그 사이 전환이 일어나면 한 계정의 소진이 다른 계정에 기록되고, 멀쩡한 폴백이 `is_limited` 로
    ///   후보에서 빠져 **자동 전환이 통째로 죽는다**. usage 는 **계정별 토큰으로 조회**하므로 오귀인이
    ///   구조적으로 불가능하다. 부수 효과: 리셋 시각도 API 의 실제 값을 쓴다.
    ///
    /// ★ **신선도는 나이가 아니라 순서로 판단한다.** "최근 확인했으면 스킵"은 40초 전 96% 였던 스냅샷으로
    ///   방금 100% 가 된 창을 "여유"라고 오판한다. 그래서 낡은 스냅샷을 재사용하지 않는다 — 매 판정은
    ///   **트리거보다 나중에** 뜬 조회로만 내리고, 조회를 못 하면 판정하지 않는다(Unknown).
    ///
    /// 네트워크 비용: 이미 기록이 있으면 0(버스트 전체가 공짜), 조회 간격 하한이 있고, 평시(hit 없음)에는
    /// 호출 자체가 없다.
    fn verify_hit(
        &mut self,
        account_id: &str,
        hit: &RateLimitHit,
        now: f64,
    ) -> Result<(Verdict, Option<RateLimitInfo>)> {
        let Some(profile) = self.store.file.accounts.iter().find(|a| a.id == account_id) else {
            return Ok((Verdict::Refuted, None));
        };
        if profile.is_limited(now) {
            return Ok((Verdict::Refuted, None)); // 이미 기록됨 — 같은 소진의 후속 hit 는 확인 불필요
        }
        let last = self
            .last_usage_verify
            .get(account_id)
            .copied()
            .unwrap_or(f64::NEG_INFINITY);
        if last >= now - USAGE_VERIFY_MIN_INTERVAL {
            return Ok((Verdict::Unknown, None)); // 조회 간격 하한 — 버리지 않고 보류한다
        }
        self.last_usage_verify.insert(account_id.to_string(), now);

        match profile.kind {
            AccountKind::Oauth => {}
            // api 계정은 사용량을 물을 곳이 없다 — 판정 보류.
            AccountKind::Api => return Ok((Verdict::Unknown, None)),
            AccountKind::OauthToken => {
                let Some(token) = self.store.env_secret(account_id)? else {
                    return Ok((Verdict::Unknown, None));
                };
                let usage_snap =
                    match token_usage::fetch(&token, now, self.token_usage_transport.as_deref()) {
                        Ok(Some(s)) => s,
                        _ => return Ok((Verdict::Unknown, None)),
                    };
                return Ok(confirmed_limit(&usage_snap, hit, now));
            }
        }

        // 활성 계정은 라이브 토큰으로 — claude 가 갱신하므로 저장 스냅샷은 낡아 401 오탐이 난다.
        let snap = if self.store.file.active_account_id.as_deref() == Some(account_id) {
            self.switcher.io.read_live_snapshot()?
        } else {
            self.store.secret(account_id)?
        };
        let Some(snap) = snap else {
            return Ok((Verdict::Unknown, None));
        };
        let usage_snap =
            match usage::fetch(&snap.credentials_blob, now, self.usage_transport.as_deref()) {
                Ok(Some(s)) => s,
                _ => return Ok((Verdict::Unknown, None)), // 네트워크/401/200 아님 — 한도에 대해 아무 말도 안 한다
            };

        Ok(confirmed_limit(&usage_snap, hit, now))
    }

    // ---------- 주기 점검 ----------

    /// needsReauth 딱지가 붙은 계정을 usage 조회로 재검사해, 살아있으면 딱지를 푼다.
    ///
    /// upstream 정본은 AppState.refreshUsageIfStale: 딱지 붙은 계정도 조회 대상에서 빼지 않고, 200 이 오면
    /// "잘못 남은 재로그인 마킹 자가 해제". 사용자가 `claude /login` 으로 직접 복구한 경우가 이 경로로만
    /// 감지된다.
    ///
    /// ★ 해제만 한다 — 401 을 딱지로 승격하지 않는다. 자연 만료 토큰의 401 은 오탐이고(upstream 이슈 #4:
    ///   오마킹 → 엔진이 멀쩡한 주계정을 밀어냄), 마킹 판정은 refresh 결과를 보는 FallbackAuthChecker 의 몫이다.
    fn recheck_flagged_accounts(&mut self, now: f64) {
        let active = self.store.file.active_account_id.clone();
        let flagged: Vec<(String, String)> = self
            .store
            .file
            .accounts
            .iter()
            .filter(|p| p.needs_reauth)
            .map(|p| (p.id.clone(), p.nickname.clone()))
            .collect();
        for (id, nickname) in flagged {
            let last = self
                .last_reauth_recheck
                .get(&id)
                .copied()
                .unwrap_or(f64::NEG_INFINITY);
            if last >= now - REAUTH_RECHECK_INTERVAL {
                continue;
            }
            self.last_reauth_recheck.insert(id.clone(), now);

            // 활성이면 라이브 토큰으로, 비활성이면 저장 스냅샷으로 조회한다 — claude 가 라이브 토큰을
            // 갱신하므로 활성 계정에 저장본을 쓰면 401 오탐이 난다.
            let snap = if active.as_deref() == Some(id.as_str()) {
                self.switcher.io.read_live_snapshot()
            } else {
                self.store.secret(&id)
            };
            let Ok(Some(snap)) = snap else { continue };
            // 200 아님/해석 실패, 401/403(여전히 죽음 — 마킹은 이미 돼 있다), 네트워크 오류 → 모두 건너뜀
            match usage::fetch(&snap.credentials_blob, now, self.usage_transport.as_deref()) {
                Ok(Some(_)) => {}
                _ => continue,
            }
            if self.store.set_needs_reauth(&id, false).is_err() {
                continue;
            }
            self.last_reauth_recheck.remove(&id);
            self.notify(
                "✅ 로그인 회복 감지",
                &format!("{nickname} 계정이 다시 사용 가능합니다."),
            );
        }
    }

    /// 리셋 시각이 지난 rateLimit 레코드를 지운다.
    ///
    /// is_limited() 는 resets_at 을 올바르게 비교하므로 판정 자체는 stale 레코드에도 맞다. 그러나 레코드가
    /// 남으면 primary 복귀 게이트(on_tick)와 `mobius list` 표시가 지난 한도를 계속 참조하고, 무엇이 실제로
    /// 소진 상태인지 사람이 볼 수 없게 된다.
    fn clear_expired_rate_limits(&mut self, now: f64) {
        let expired: Vec<(String, bool, bool)> = self
            .store
            .file
            .accounts
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    p.rate_limit.as_ref().is_some_and(|r| now >= r.resets_at),
                    p.codex_rate_limit
                        .as_ref()
                        .is_some_and(|r| now >= r.resets_at),
                )
            })
            .filter(|(_, a, b)| *a || *b)
            .collect();
        for (id, claude, codex) in expired {
            if claude {
                let _ = self.store.update(&id, |p| p.rate_limit = None);
            }
            if codex {
                let _ = self.store.update(&id, |p| p.codex_rate_limit = None);
            }
        }
    }

    fn preflight_fallback(&mut self, account_id: &str, now: f64) -> Result<bool> {
        let active = self.store.file.active_account_id.clone();
        let r = self.fallback_checker.check(
            &mut self.store,
            account_id,
            active.as_deref(),
            now,
            true,
        )?;
        if is_dead(r) {
            let name = self.nick(Some(account_id));
            self.notify(
                "재로그인 필요",
                &format!(
                    "{name} 계정의 로그인이 만료돼 전환을 건너뛰었어요. '다시 로그인' 하세요."
                ),
            );
            return Ok(false);
        }
        Ok(true) // refreshed_alive / transient / not_fallback → 전환 진행
    }

    fn proactive_refresh_expiring_fallbacks(&mut self, now: f64) -> Result<()> {
        let active = self.store.file.active_account_id.clone();
        let ids: Vec<(String, bool)> = self
            .store
            .file
            .accounts
            .iter()
            .map(|p| (p.id.clone(), p.needs_reauth))
            .collect();
        for (id, needs_reauth) in ids {
            if Some(&id) == active.as_ref() || needs_reauth {
                continue;
            }
            let Some(snap) = self.store.secret(&id)? else {
                continue;
            };
            // 폴백의 저장 사본은 claude 가 갱신해 주지 않는다 — 두 만료 중 하나라도 다가오면 미리 회전한다.
            // access 만 보는 쪽이 빠지면 전환 뒤 8시간이 지난 폴백은 list 에서 "저장된 토큰 만료" 로 남는다.
            let blob = &snap.credentials_blob;
            let access_due =
                credentials::expires_at(blob).is_some_and(|e| e - now < PROACTIVE_SWEEP_INTERVAL);
            let refresh_due = credentials::refresh_token_expires_at(blob)
                .is_some_and(|e| e - now < PROACTIVE_RENEW_WINDOW);
            if !access_due && !refresh_due {
                continue;
            }
            let last = self
                .last_proactive_refresh
                .get(&id)
                .copied()
                .unwrap_or(f64::NEG_INFINITY);
            if last >= now - PROACTIVE_PER_ACCOUNT_GATE {
                continue;
            }
            self.last_proactive_refresh.insert(id.clone(), now);
            let r =
                self.fallback_checker
                    .check(&mut self.store, &id, active.as_deref(), now, true)?;
            if is_dead(r) {
                let name = self.nick(Some(&id));
                self.notify(
                    "재로그인 필요",
                    &format!("{name} 계정의 로그인이 만료됐어요. '다시 로그인' 하세요."),
                );
            }
        }
        Ok(())
    }
}
