//! CLI — list / switch / status / capture / auto (Mobius.swift 포팅 + 데몬/서비스).
//!
//! auto on|off 는 자동 전환 플래그 토글, auto --watch 는 foreground 데몬, auto --install-service 는
//! systemd user unit(macOS 는 launchd 에이전트) 생성.

use crate::claude_config::ClaudeConfigIO;
use crate::codex_config::CodexConfigIO;
use crate::daemon::Daemon;
use crate::env::MobiusEnvironment;
use crate::error::{Error, Result};
use crate::models::AccountKind;
use crate::models::AccountProfile;
use crate::store::AccountStore;
use crate::store::EnvAccountSpec;
use crate::switcher::Switcher;
use crate::timeutil::{local_fmt, now};
use crate::{codex_usage, credentials, token_usage, usage};
use clap::{Parser, Subcommand, ValueEnum};
use std::cell::RefCell;
use std::io::Write;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "mobius", about = "Claude Code 계정 매니저 (뫼비우스)")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Clone, Copy, ValueEnum)]
enum OnOff {
    On,
    Off,
}

#[derive(Subcommand)]
enum Cmd {
    /// 계정 목록
    List,
    /// 계정 전환
    Switch {
        /// 전환할 계정 닉네임
        name: String,
    },
    /// 지정 계정을 주 계정(primary)으로 승격 — main/fallback 교체
    Primary {
        /// 주 계정으로 만들 닉네임
        name: String,
    },
    /// fallback 순서 변경 — `mobius list`의 fallback 번호 기준
    Move {
        /// 옮길 fallback 번호
        #[arg(allow_negative_numbers = true)]
        src: i64,
        /// 새 fallback 번호
        #[arg(allow_negative_numbers = true)]
        dst: i64,
    },
    /// 등록된 계정 프로필과 저장된 자격증명 사본 삭제
    Remove {
        /// 삭제할 계정 닉네임
        name: String,
    },
    /// 현재 상태
    Status,
    /// 현재 claude 로그인 계정을 프로필로 캡처 (claude 로그인이 없으면 Codex 로그인)
    Capture {
        /// 저장할 닉네임
        name: String,
        /// claude 대신 현재 Codex 로그인을 이 계정에 붙인다
        #[arg(long)]
        codex: bool,
    },
    /// setup-token 이나 호환 API(Raon 등)를 계정으로 등록 — 토큰이나 키는 표준 입력으로 받는다
    Add {
        /// 저장할 닉네임 (`cc @닉네임` 으로 고른다)
        name: String,
        /// `claude setup-token` 장기 토큰 계정 (CLAUDE_CODE_OAUTH_TOKEN)
        #[arg(long, conflicts_with = "api_base_url")]
        oauth_token: bool,
        /// Anthropic Messages 호환 API 의 base URL
        #[arg(long, value_name = "URL", requires = "model")]
        api_base_url: Option<String>,
        /// 호환 API 의 모델 이름
        #[arg(long, value_name = "MODEL")]
        model: Option<String>,
        /// 모델의 문맥 창(토큰) — CLAUDE_CODE_MAX_CONTEXT_TOKENS 로 넘긴다
        #[arg(long, value_name = "N")]
        context_tokens: Option<u64>,
    },
    /// 계정(생략 시 활성 계정)으로 claude 를 띄울 셸 문장 출력 — `eval "$(mobius env 이름)"`
    Env {
        /// 계정 닉네임
        name: Option<String>,
    },
    /// 한도 차기 전 미리 전환 (기본 꺼짐)
    Advisory {
        /// on 또는 off
        mode: Option<OnOff>,
        /// 선제 전환 임계값 % (50~95, 기본 90)
        #[arg(long, value_name = "PCT")]
        threshold: Option<f64>,
    },
    /// 자동 fallback 켜기/끄기/데몬
    Auto {
        /// on 또는 off
        mode: Option<OnOff>,
        /// foreground 자동 전환 데몬 실행
        #[arg(long)]
        watch: bool,
        /// systemd user unit 생성(macOS 는 launchd 에이전트)
        #[arg(long)]
        install_service: bool,
    },
}

/// 시험이 바꿔 끼우는 외부 의존. 기본값은 모두 실제 환경이다.
#[derive(Default)]
pub struct Deps {
    pub env: Option<MobiusEnvironment>,
    /// list 는 계정마다 스레드를 띄워 조회한다 — 그래서 transport 는 Send + Sync 여야 한다.
    pub usage_transport: Option<Box<usage::SyncTransport>>,
    pub codex_transport: Option<Box<codex_usage::SyncTransport>>,
    /// 안정 읽기의 두 읽기 사이 간격(None = 기본 700ms).
    pub gap: Option<Duration>,
    pub token_transport: Option<Box<token_usage::SyncTransport>>,
    /// add 의 표준 입력 대신 쓸 값(시험용).
    pub stdin: Option<String>,
}

struct Ctx {
    store: AccountStore,
    switcher: Switcher,
}

impl Ctx {
    fn new(deps: &Deps) -> Result<Self> {
        let env = deps.env.clone().unwrap_or_else(MobiusEnvironment::live);
        let store = AccountStore::new(env.clone())?;
        let mut io = ClaudeConfigIO::new(env);
        if let Some(g) = deps.gap {
            io.gap = g;
        }
        Ok(Self {
            store,
            switcher: Switcher::new(io),
        })
    }

    fn find_by_name(&self, name: &str) -> std::result::Result<AccountProfile, String> {
        self.store
            .file
            .accounts
            .iter()
            .find(|a| a.nickname == name)
            .cloned()
            .ok_or_else(|| {
                let names: Vec<&str> = self
                    .store
                    .file
                    .accounts
                    .iter()
                    .map(|a| a.nickname.as_str())
                    .collect();
                format!("'{name}' 계정 없음. 등록된 계정: {}", names.join(", "))
            })
    }
}

macro_rules! w {
    ($dst:expr, $($arg:tt)*) => {{ let _ = writeln!($dst, $($arg)*); }};
}

fn on_off(b: bool) -> &'static str {
    if b {
        "켜짐"
    } else {
        "꺼짐"
    }
}

/// Python `{x:g}` — 6자리 유효숫자, 끝의 0 제거.
fn fmt_g(x: f64) -> String {
    if x == x.trunc() && x.abs() < 1e15 {
        return format!("{}", x as i64);
    }
    let int_digits = if x.abs() >= 1.0 {
        x.abs().log10().floor() as i32 + 1
    } else {
        1
    };
    let dec = (6 - int_digits).max(0) as usize;
    let s = format!("{x:.dec$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

pub fn fmt_reset(p: &AccountProfile, now: f64) -> String {
    match &p.rate_limit {
        Some(rl) if rl.resets_at > now => {
            let mins = ((rl.resets_at - now) / 60.0) as i64;
            format!("  [한도 소진 {}시간 {}분 후 리셋]", mins / 60, mins % 60)
        }
        _ => String::new(),
    }
}

pub fn fmt_in(epoch: Option<f64>, now: f64) -> String {
    let Some(e) = epoch.filter(|e| *e > now) else {
        return "-".into();
    };
    let mins = ((e - now) / 60.0) as i64;
    let (d, rem) = (mins / 1440, mins % 1440);
    let hm = format!("{}시간 {}분", rem / 60, rem % 60);
    let when = local_fmt(e, if d == 0 { "%H:%M" } else { "%m/%d %H:%M" });
    if d > 0 {
        format!("{d}일 {hm} 후 ({when})")
    } else {
        format!("{hm} 후 ({when})")
    }
}

/// usage 조회가 실패한 이유를 사람 말로. responses 는 transport 가 본 응답 상태 코드들.
pub fn usage_failure(blob: &[u8], responses: &[u16], err: Option<&Error>, now: f64) -> String {
    if let Some(e) = err.filter(|e| !matches!(e, Error::Unauthorized)) {
        return format!("네트워크 오류 — {e}");
    }
    let Some(status) = responses.last().copied() else {
        return "저장된 토큰 없음".into();
    };
    // 만료 토큰에 서버는 401 이 아니라 429 를 주기도 한다(실측 2026-10-26) — 코드보다 만료를 먼저 본다.
    if credentials::expires_at(blob).is_some_and(|exp| exp <= now) {
        return "저장된 토큰 만료".into();
    }
    if err.is_some() {
        return "토큰 거부(401/403) — 재로그인 필요".into();
    }
    match status {
        429 => "요청 제한(429)".into(),
        200 => "응답 해석 실패".into(),
        s => format!("HTTP {s}"),
    }
}

fn usage_row(
    provider: &str,
    label: &str,
    percent: Option<f64>,
    resets_at: Option<f64>,
    now: f64,
) -> String {
    let p = percent.map_or("-".to_string(), |p| format!("{p:.0}%"));
    format!(
        "      {provider:<7}{label:<8}{p:>4}  리셋 {}",
        fmt_in(resets_at, now)
    )
}

fn render_usage_lines(s: &crate::models::UsageSnapshot, now: f64, provider: &str) -> Vec<String> {
    vec![
        usage_row(
            provider,
            "5시간",
            s.five_hour_percent,
            s.five_hour_resets_at,
            now,
        ),
        usage_row(
            provider,
            "7일",
            s.seven_day_percent,
            s.seven_day_resets_at,
            now,
        ),
    ]
}

/// 활성 계정의 라이브 자격증명 (계정 id, blob). 표시용 조회에만 쓴다.
///
/// 저장하지 않으므로 안정 읽기(700ms 간격 두 번 읽기)를 거치지 않는다 — 그 장치는 "새 토큰 + 옛
/// 이메일" 을 **저장**하지 않으려는 것이다. 저장은 데몬의 5분 싱크와 switch 의 되저장이 맡는다.
/// 로그인 도중이라 토큰의 계정이 저장 사본과 다르면 쓰지 않는다(저장 사본으로 조회).
fn live_active_blob(ctx: &Ctx) -> Option<(String, Vec<u8>)> {
    let ident = ctx.switcher.io.live_identity().ok()??;
    let id = ctx.store.find_claude_profile(&ident)?.id.clone();
    if ctx.store.file.active_account_id.as_deref() != Some(id.as_str()) {
        return None;
    }
    let live = ctx.switcher.io.read_live_snapshot().ok()??.credentials_blob;
    let stored = ctx.store.secret(&id).ok()??.credentials_blob;
    match (
        credentials::account_uuid(&live),
        credentials::account_uuid(&stored),
    ) {
        (Some(a), Some(b)) if a != b => None,
        _ => Some((id, live)),
    }
}

fn usage_lines(
    ctx: &Ctx,
    deps: &Deps,
    p: &AccountProfile,
    live: Option<&[u8]>,
    now: f64,
) -> Result<Vec<String>> {
    match p.kind {
        AccountKind::Oauth => {}
        AccountKind::OauthToken => return token_usage_lines(ctx, deps, p, now),
        AccountKind::Api => {
            return Ok(vec![format!(
                "      [사용량 API 없음: {} @ {}]",
                p.api_model, p.api_base_url
            )])
        }
    }
    let Some(mut snap) = ctx.store.secret(&p.id)?.filter(|_| !p.needs_reauth) else {
        return Ok(vec![]);
    };
    if let Some(blob) = live {
        snap.credentials_blob = blob.to_vec();
    }
    // fetch 는 실패를 전부 None 으로 접는다(데몬이 그 계약에 기댄다) — 원인 표시용으로 응답만 엿본다.
    let responses = RefCell::new(Vec::<u16>::new());
    let transport = |token: &str| {
        let r = match &deps.usage_transport {
            Some(t) => t(token),
            None => usage::default_transport(token),
        };
        if let Ok((status, _)) = &r {
            responses.borrow_mut().push(*status);
        }
        r
    };
    let (u, err) = match usage::fetch(&snap.credentials_blob, now, Some(&transport)) {
        Ok(u) => (u, None),
        Err(e) => (None, Some(e)),
    };
    Ok(match u {
        Some(u) => render_usage_lines(&u, now, "Claude"),
        None => {
            let reason = usage_failure(
                &snap.credentials_blob,
                &responses.borrow(),
                err.as_ref(),
                now,
            );
            vec![format!("      [사용량 조회 실패: {reason}]")]
        }
    })
}

/// setup-token 계정 — 1토큰 요청의 한도 헤더로 읽는다(token_usage 참조).
fn token_usage_lines(ctx: &Ctx, deps: &Deps, p: &AccountProfile, now: f64) -> Result<Vec<String>> {
    let fail = |m: String| Ok(vec![format!("      [사용량 조회 실패: {m}]")]);
    let Some(token) = ctx.store.env_secret(&p.id)? else {
        return fail("저장된 토큰 없음".into());
    };
    let transport = deps
        .token_transport
        .as_deref()
        .map(|t| -> &token_usage::Transport { t });
    match token_usage::fetch(&token, now, transport) {
        Ok(Some(u)) => Ok(render_usage_lines(&u, now, "Claude")),
        Ok(None) => fail("응답에 한도 헤더 없음".into()),
        Err(Error::Unauthorized) => {
            fail("토큰 거부(401/403) — claude setup-token 으로 재발급".into())
        }
        Err(e) => fail(format!("네트워크 오류 — {e}")),
    }
}

fn codex_snapshot_lines(
    ctx: &Ctx,
    deps: &Deps,
    p: &AccountProfile,
    now: f64,
) -> Result<Vec<String>> {
    let Some(stored) = ctx.store.codex_secret(&p.id)? else {
        return Ok(vec![]);
    };
    let fail = |m: String| Ok(vec![format!("      [사용량 조회 실패: {m}]")]);
    let auth = match CodexConfigIO::parse_auth(&stored.auth_blob) {
        Ok(a) => a,
        Err(_) => return fail("Codex 인증 형식 오류".into()),
    };
    let transport = deps
        .codex_transport
        .as_deref()
        .map(|t| -> &codex_usage::Transport { t });
    match codex_usage::fetch(&auth, now, transport) {
        Err(Error::Unauthorized) => fail("Codex 토큰 거부(재로그인 필요)".into()),
        Err(e) => fail(format!("네트워크 오류 — {e}")),
        Ok(None) => fail("Codex 응답 해석 실패".into()),
        Ok(Some(s)) => Ok(render_usage_lines(&s.as_usage_snapshot(), now, "Codex")),
    }
}

fn account_usage_lines(
    ctx: &Ctx,
    deps: &Deps,
    p: &AccountProfile,
    live: Option<&[u8]>,
    now: f64,
) -> Result<Vec<String>> {
    // Claude 와 Codex 조회는 서로 무관한 HTTP 왕복이다 — 동시에 보낸다.
    std::thread::scope(|s| {
        let codex = s.spawn(|| codex_snapshot_lines(ctx, deps, p, now));
        let mut v = usage_lines(ctx, deps, p, live, now)?;
        v.extend(join(codex)?);
        Ok(v)
    })
}

/// 스레드의 패닉은 그대로 다시 던진다(시험의 네트워크 차단 패닉이 묻히지 않게).
fn join<T>(h: std::thread::ScopedJoinHandle<'_, T>) -> T {
    h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// 조회 전에 계정 목록을 라이브 로그인과 맞춘다. 활성 계정의 낡은 토큰 사본(claude 가 교체한 뒤 데몬의
/// 5분 싱크 전)은 되저장하지 않고 조회 때 라이브 토큰으로 대신한다 — live_active_blob 참조.
fn sync_before_usage(ctx: &mut Ctx) -> Result<()> {
    ctx.switcher
        .adopt_codex_account_if_unregistered(&mut ctx.store)?;
    ctx.switcher.reconcile(&mut ctx.store)
}

fn cmd_list(ctx: &mut Ctx, deps: &Deps, out: &mut dyn Write) -> Result<i32> {
    sync_before_usage(ctx)?;
    let now = now();
    if ctx.store.file.accounts.is_empty() {
        w!(
            out,
            "등록된 계정이 없습니다. `mobius capture <이름>`으로 등록하세요."
        );
        return Ok(0);
    }
    let active_id = ctx.store.file.active_account_id.clone();
    let live = live_active_blob(ctx);
    // 계정마다 HTTP 왕복이 있다 — 모두 동시에 보내고, 출력은 계정 순서대로 한다.
    let ctx_ref: &Ctx = ctx;
    let usage: Vec<Result<Vec<String>>> = std::thread::scope(|s| {
        let handles: Vec<_> = ctx_ref
            .store
            .file
            .accounts
            .iter()
            .map(|p| {
                let live = live
                    .as_ref()
                    .filter(|(id, _)| *id == p.id)
                    .map(|(_, b)| b.as_slice());
                s.spawn(move || account_usage_lines(ctx_ref, deps, p, live, now))
            })
            .collect();
        handles.into_iter().map(join).collect()
    });
    for ((i, p), lines) in ctx.store.file.accounts.iter().enumerate().zip(usage) {
        let active = if Some(&p.id) == active_id.as_ref() {
            "●"
        } else {
            " "
        };
        let role = if i == 0 {
            "primary ".to_string()
        } else {
            format!("fallback{i}")
        };
        let reauth = if p.needs_reauth {
            "  [재로그인 필요]"
        } else {
            ""
        };
        let org = if p.organization_name.is_empty() {
            String::new()
        } else {
            format!("  [{}]", p.organization_name)
        };
        // setup-token, api 계정은 이메일을 모른다 — 빈 <> 대신 생략한다.
        let email = if p.email_address.is_empty() {
            String::new()
        } else {
            format!("  <{}>", p.email_address)
        };
        w!(
            out,
            "{active} {role}  {}{email}{org}  {}{}{reauth}",
            p.nickname,
            p.tier_description,
            fmt_reset(p, now)
        );
        for line in lines? {
            w!(out, "{line}");
        }
    }
    Ok(0)
}

fn cmd_switch(ctx: &mut Ctx, name: &str, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let target = match ctx.find_by_name(name) {
        Ok(t) => t,
        Err(m) => {
            w!(err, "{m}");
            return Ok(1);
        }
    };
    if let Err(e) = ctx.switcher.switch_to(&mut ctx.store, &target.id) {
        w!(err, "전환 실패: {e}");
        return Ok(1);
    }
    // 사용자가 직접 고른 계정 — 모델 전용 한도로 자동으로 밀어내지 않고, 자동 복귀 대상도 아니다.
    // 시각을 함께 찍는다: "경고를 보고 나서 돌아온 핀"만 advisory 전환 거부권을 갖는다.
    ctx.store.set_user_pinned(&target.id, now())?;
    ctx.store.set_auto_switched_from_primary(false, "claude")?;
    w!(
        out,
        "전환 완료 → {} <{}>",
        target.nickname,
        target.email_address
    );
    w!(out, "실행 중인 세션에는 즉시 적용되지 않을 수 있습니다 — 새 세션이나 새 Codex 작업부터 적용하세요.");
    if target.kind.is_env() {
        w!(out, "이 계정은 cc 로 연 새 세션에 적용됩니다 — 그냥 claude 로 열면 로그인 자격 파일의 계정을 씁니다.");
    }
    Ok(0)
}

fn cmd_primary(ctx: &mut Ctx, name: &str, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let target = match ctx.find_by_name(name) {
        Ok(t) => t,
        Err(m) => {
            w!(err, "{m}");
            return Ok(1);
        }
    };
    if ctx
        .store
        .file
        .accounts
        .first()
        .is_some_and(|a| a.id == target.id)
    {
        w!(
            out,
            "{} 은(는) 이미 primary(주 계정)입니다.",
            target.nickname
        );
        return Ok(0);
    }
    let old = ctx
        .store
        .file
        .accounts
        .first()
        .map_or("?", |a| a.nickname.as_str())
        .to_string();
    ctx.store.set_primary(&target.id)?;
    w!(
        out,
        "주 계정 변경: {old} → {} (기존 주 계정은 fallback으로 내려갑니다)",
        target.nickname
    );
    w!(
        out,
        "※ 이 명령은 우선순위만 바꿉니다. 지금 활성 계정을 바꾸려면 `mobius switch` 를 쓰세요."
    );
    Ok(0)
}

fn cmd_move(
    ctx: &mut Ctx,
    src: i64,
    dst: i64,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    match ctx.store.move_fallback(src, dst) {
        Err(Error::CannotMovePrimary) => {
            w!(
                err,
                "fallback 번호는 1~{} 사이여야 합니다 (primary 변경은 `mobius primary`).",
                ctx.store.file.accounts.len() as i64 - 1
            );
            return Ok(1);
        }
        r => r?,
    }
    w!(out, "순서 변경: fallback{src} → fallback{dst}");
    Ok(0)
}

fn cmd_remove(ctx: &mut Ctx, name: &str, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    ctx.switcher.reconcile(&mut ctx.store)?;
    let target = match ctx.find_by_name(name) {
        Ok(t) => t,
        Err(m) => {
            w!(err, "{m}");
            return Ok(1);
        }
    };
    // 활성 계정은 claude 에 로그인된 상태라 지워도 데몬이 미등록 라이브 계정으로 다시 등록한다.
    if ctx.store.file.active_account_id.as_deref() == Some(target.id.as_str()) {
        w!(err, "{} 은(는) 현재 활성 계정이라 삭제할 수 없습니다. 먼저 `mobius switch` 로 다른 계정으로 전환하세요.", target.nickname);
        return Ok(1);
    }
    ctx.switcher
        .dismiss_live_codex(&mut ctx.store, target.codex_account_id.as_deref())?;
    ctx.store.remove(&target.id)?;
    w!(
        out,
        "삭제 완료: {} <{}> (저장된 자격증명 사본도 삭제)",
        target.nickname,
        target.email_address
    );
    Ok(0)
}

fn cmd_status(ctx: &mut Ctx, deps: &Deps, out: &mut dyn Write) -> Result<i32> {
    sync_before_usage(ctx)?;
    let now = now();
    let Some(active) = ctx.store.file.active().cloned() else {
        w!(
            out,
            "활성 계정 없음 (claude 로그아웃 상태이거나 미등록 계정)"
        );
        return Ok(0);
    };
    let is_primary = ctx.store.file.primary().is_some_and(|p| p.id == active.id);
    let role = if is_primary { "primary" } else { "fallback" };
    w!(
        out,
        "활성: {} <{}> ({role}){}",
        active.nickname,
        active.email_address,
        fmt_reset(&active, now)
    );
    let live = live_active_blob(ctx).filter(|(id, _)| *id == active.id);
    for line in account_usage_lines(
        ctx,
        deps,
        &active,
        live.as_ref().map(|(_, b)| b.as_slice()),
        now,
    )? {
        w!(out, "{line}");
    }
    let f = &ctx.store.file;
    w!(out, "자동 전환: {}", on_off(f.auto_switch_enabled));
    if f.advisory_enabled {
        w!(
            out,
            "미리 전환: 켜짐 (임계값 {}%)",
            fmt_g(f.advisory_threshold)
        );
        if let Some(ad) = active
            .advisory
            .as_ref()
            .filter(|_| active.has_active_advisory(now))
        {
            w!(
                out,
                "  ⚠️ 현재 {}% — 한도가 가까워요",
                fmt_g(ad.utilization)
            );
        }
    } else {
        w!(out, "미리 전환: 꺼짐");
    }
    Ok(0)
}

fn cmd_advisory(
    ctx: &mut Ctx,
    mode: Option<OnOff>,
    threshold: Option<f64>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let f = &ctx.store.file;
    if mode.is_none() && threshold.is_none() {
        w!(
            out,
            "미리 전환: {} (임계값 {}%)",
            on_off(f.advisory_enabled),
            fmt_g(f.advisory_threshold)
        );
        w!(out, "사용법: mobius advisory on|off | --threshold <50~95>");
        return Ok(0);
    }
    if let Some(t) = threshold {
        if !(50.0..=95.0).contains(&t) {
            w!(err, "임계값은 50~95 사이여야 합니다.");
            return Ok(1);
        }
    }
    ctx.store
        .set_advisory_config(mode.map(|m| matches!(m, OnOff::On)), threshold)?;
    let f = &ctx.store.file;
    w!(
        out,
        "미리 전환: {} (임계값 {}%)",
        on_off(f.advisory_enabled),
        fmt_g(f.advisory_threshold)
    );
    if f.advisory_enabled {
        w!(out, "※ 활성 계정 사용량을 5분마다 조회합니다(네트워크). 자동 전환이 꺼져 있으면 알림만 옵니다.");
    }
    Ok(0)
}

fn cmd_capture(
    ctx: &mut Ctx,
    name: &str,
    codex: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    // 한 번에 한 로그인만 저장한다. 둘을 함께 저장하면 Claude 계정을 더할 때마다 같은 Codex 로그인이
    // 따라붙고, 그 로그인을 이미 가진 다른 계정이 활성으로 바뀐다.
    let claude_snap = if codex {
        None
    } else {
        ctx.switcher.io.read_live_snapshot()?
    };
    let mut released = Vec::new();
    let (made, kind) = match &claude_snap {
        Some(s) => (ctx.store.upsert_profile(name, s), "Claude"),
        None => {
            let Ok(c) = ctx.switcher.codex_io.read_snapshot() else {
                let what = if codex {
                    "Codex"
                } else {
                    "Claude 또는 Codex"
                };
                w!(err, "{what} 로그인 상태가 아닙니다.");
                return Ok(1);
            };
            let target = ctx
                .store
                .file
                .accounts
                .iter()
                .find(|a| codex && a.nickname == name)
                .map(|a| a.id.clone());
            let made = match target {
                Some(id) => ctx.store.attach_codex(&id, &c).map(|(p, from)| {
                    released = from;
                    p
                }),
                None => ctx.store.upsert_codex_profile(name, &c),
            };
            (made, "Codex")
        }
    };
    let p = match made {
        Ok(p) => p,
        Err(e) => {
            w!(err, "캡처 실패: {e}");
            return Ok(1);
        }
    };
    // --codex 는 로그인을 붙이기만 한다 — 지금 쓰는 Claude 계정 표시는 그대로 둔다.
    if !codex || ctx.store.file.active_account_id.is_none() {
        ctx.store.set_active(Some(&p.id))?;
    }
    w!(
        out,
        "캡처 완료: {} <{}> ({kind})",
        p.nickname,
        p.email_address
    );
    if !released.is_empty() {
        w!(
            out,
            "※ 이 Codex 로그인을 '{}' 에서 옮겨 왔습니다.",
            released.join("', '")
        );
    }
    if p.nickname != name {
        w!(
            out,
            "※ 이 로그인은 이미 '{}' 계정에 있어 그 계정을 갱신했습니다.",
            p.nickname
        );
    }
    Ok(0)
}

fn read_secret(deps: &Deps) -> Result<String> {
    let raw = match &deps.stdin {
        Some(s) => s.clone(),
        None => {
            let mut s = String::new();
            std::io::stdin().read_line(&mut s)?;
            s
        }
    };
    Ok(raw.trim().to_string())
}

fn cmd_add(
    ctx: &mut Ctx,
    deps: &Deps,
    spec: &EnvAccountSpec,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let secret = read_secret(deps)?;
    if secret.is_empty() {
        w!(
            err,
            "표준 입력으로 토큰이나 키를 주세요 (예: mobius add raon ... < key.txt)."
        );
        return Ok(1);
    }
    let p = match ctx.store.add_env_account(spec, &secret) {
        Ok(p) => p,
        Err(e) => {
            w!(err, "등록 실패: {e}");
            return Ok(1);
        }
    };
    w!(out, "등록 완료: {} ({})", p.nickname, p.tier_description);
    w!(
        out,
        "새 세션: cc @{} — 기본으로 쓰려면 mobius switch {}",
        p.nickname,
        p.nickname
    );
    Ok(0)
}

/// mobius env 가 다루는 인증, 모델 변수 — 계정 종류마다 이 중 일부를 export 하고 나머지는 unset 한다.
const SESSION_VARS: [&str; 10] = [
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
    "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
];

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// 계정 하나의 세션 변수. oauth 는 빈 목록(자격 파일을 쓴다).
pub fn session_exports(p: &AccountProfile, secret: Option<&str>) -> Vec<(&'static str, String)> {
    match p.kind {
        AccountKind::Oauth => vec![],
        AccountKind::OauthToken => {
            vec![(
                "CLAUDE_CODE_OAUTH_TOKEN",
                secret.unwrap_or_default().to_string(),
            )]
        }
        AccountKind::Api => {
            let m = p.api_model.clone();
            let mut v = vec![
                ("ANTHROPIC_BASE_URL", p.api_base_url.clone()),
                (
                    "ANTHROPIC_AUTH_TOKEN",
                    secret.unwrap_or_default().to_string(),
                ),
                ("ANTHROPIC_MODEL", m.clone()),
                ("ANTHROPIC_DEFAULT_OPUS_MODEL", m.clone()),
                ("ANTHROPIC_DEFAULT_SONNET_MODEL", m.clone()),
                ("ANTHROPIC_DEFAULT_HAIKU_MODEL", m.clone()),
                ("CLAUDE_CODE_SUBAGENT_MODEL", m),
            ];
            if let Some(n) = p.api_context_tokens {
                v.push(("CLAUDE_CODE_MAX_CONTEXT_TOKENS", n.to_string()));
            }
            v
        }
    }
}

fn cmd_env(ctx: &Ctx, name: Option<&str>, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let active = ctx.store.file.active_account_id.clone();
    let p = match name {
        Some(n) => match ctx.find_by_name(n) {
            Ok(p) => p,
            Err(m) => {
                w!(err, "{m}");
                return Ok(1);
            }
        },
        None => match ctx.store.file.active().cloned() {
            Some(p) => p,
            None => {
                w!(err, "활성 계정이 없습니다.");
                return Ok(1);
            }
        },
    };
    if p.kind == AccountKind::Oauth && active.as_deref() != Some(p.id.as_str()) {
        w!(
            err,
            "{} 은(는) 로그인 자격 파일을 쓰는 계정이라 세션별로 고를 수 없습니다 — mobius switch {} 로 전환하세요.",
            p.nickname,
            p.nickname
        );
        return Ok(1);
    }
    let secret = ctx.store.env_secret(&p.id)?;
    if p.kind.is_env() && secret.is_none() {
        w!(
            err,
            "{} 의 토큰이나 키가 저장돼 있지 않습니다 — mobius add 로 다시 등록하세요.",
            p.nickname
        );
        return Ok(1);
    }
    let exports = session_exports(&p, secret.as_deref());
    let unset: Vec<&str> = SESSION_VARS
        .iter()
        .copied()
        .filter(|v| !exports.iter().any(|(k, _)| k == v))
        .collect();
    if !unset.is_empty() {
        w!(out, "unset {}", unset.join(" "));
    }
    for (k, v) in &exports {
        w!(out, "export {k}={}", sh_quote(v));
    }
    Ok(0)
}

const SERVICE_UNIT: &str = "[Unit]
Description=Mobius — Claude Code 계정 자동 전환 데몬
After=network-online.target

[Service]
Type=simple
ExecStart={exec_start}
Restart=always
RestartSec=5

[Install]
WantedBy=default.target
";

const AGENT_LABEL: &str = "dev.mobius.auto";
// ProcessType 이 없으면 launchd 가 CPU 와 디스크를 줄인다. PATH 는 Codex 와 security 를 찾는 데 쓴다.
const AGENT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>auto</string>
    <string>--watch</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#;

/// launchd 에이전트의 plist. launchd 는 ~ 를 풀지 않으므로 절대 경로로 쓴다.
fn agent_plist(exe: &str, log: &str) -> String {
    let xml = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    AGENT
        .replace("{label}", AGENT_LABEL)
        .replace("{exe}", &xml(exe))
        .replace("{log}", &xml(log))
}

fn install_agent(exe: &str, out: &mut dyn Write) -> Result<i32> {
    #[allow(deprecated)]
    let library = std::env::home_dir().unwrap_or_default().join("Library");
    let agents = library.join("LaunchAgents");
    let log = library.join("Logs").join("mobius.log");
    std::fs::create_dir_all(&agents)?;
    let plist = agents.join(format!("{AGENT_LABEL}.plist"));
    std::fs::write(&plist, agent_plist(exe, &log.display().to_string()))?;
    w!(out, "launchd 에이전트 작성: {}", plist.display());
    w!(out, "활성화:");
    w!(
        out,
        "  launchctl bootstrap gui/$(id -u) {}",
        plist.display()
    );
    w!(out, "다시 띄우기:");
    w!(out, "  launchctl kickstart -k gui/$(id -u)/{AGENT_LABEL}");
    w!(out, "로그: tail -f {}", log.display());
    Ok(0)
}

fn install_service(out: &mut dyn Write) -> Result<i32> {
    let exe =
        std::env::current_exe().map_or_else(|_| "mobius".to_string(), |p| p.display().to_string());
    if cfg!(target_os = "macos") {
        return install_agent(&exe, out);
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            #[allow(deprecated)]
            let home = std::env::home_dir().unwrap_or_default();
            home.join(".config")
        });
    let unit_dir = config.join("systemd").join("user");
    std::fs::create_dir_all(&unit_dir)?;
    let unit_path = unit_dir.join("mobius.service");
    std::fs::write(
        &unit_path,
        SERVICE_UNIT.replace("{exec_start}", &format!("{exe} auto --watch")),
    )?;
    w!(out, "systemd user unit 작성: {}", unit_path.display());
    w!(out, "활성화:");
    w!(out, "  systemctl --user daemon-reload");
    w!(out, "  systemctl --user enable --now mobius");
    w!(out, "로그: journalctl --user -u mobius -f");
    Ok(0)
}

fn cmd_auto(
    deps: &Deps,
    mode: Option<OnOff>,
    watch: bool,
    install: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    if watch {
        let env = deps.env.clone().unwrap_or_else(MobiusEnvironment::live);
        Daemon::new(env)?.run();
        return Ok(0);
    }
    if install {
        return install_service(out);
    }
    if let Some(m) = mode {
        let on = matches!(m, OnOff::On);
        Ctx::new(deps)?.store.set_auto_switch(on)?;
        w!(out, "자동 전환: {}", on_off(on));
        return Ok(0);
    }
    w!(
        err,
        "사용법: mobius auto on|off | --watch | --install-service"
    );
    Ok(2)
}

/// 시험 가능한 진입점. 반환값이 프로세스 종료 코드다.
pub fn run_with(argv: &[String], deps: &Deps, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let cli = match Cli::try_parse_from(argv) {
        Ok(c) => c,
        Err(e) => {
            let sink: &mut dyn Write = if e.use_stderr() { &mut *err } else { &mut *out };
            let _ = write!(sink, "{e}");
            return e.exit_code();
        }
    };
    let result = (|| -> Result<i32> {
        if let Cmd::Auto {
            mode,
            watch,
            install_service,
        } = &cli.command
        {
            return cmd_auto(deps, *mode, *watch, *install_service, out, err);
        }
        let mut ctx = Ctx::new(deps)?;
        match cli.command {
            Cmd::List => cmd_list(&mut ctx, deps, out),
            Cmd::Switch { name } => cmd_switch(&mut ctx, &name, out, err),
            Cmd::Primary { name } => cmd_primary(&mut ctx, &name, out, err),
            Cmd::Move { src, dst } => cmd_move(&mut ctx, src, dst, out, err),
            Cmd::Remove { name } => cmd_remove(&mut ctx, &name, out, err),
            Cmd::Status => cmd_status(&mut ctx, deps, out),
            Cmd::Capture { name, codex } => cmd_capture(&mut ctx, &name, codex, out, err),
            Cmd::Advisory { mode, threshold } => cmd_advisory(&mut ctx, mode, threshold, out, err),
            Cmd::Add {
                name,
                oauth_token,
                api_base_url,
                model,
                context_tokens,
            } => {
                let spec = match (oauth_token, api_base_url) {
                    (true, _) => EnvAccountSpec {
                        nickname: name,
                        kind: AccountKind::OauthToken,
                        ..Default::default()
                    },
                    (false, Some(url)) => EnvAccountSpec {
                        nickname: name,
                        kind: AccountKind::Api,
                        base_url: url.trim_end_matches('/').to_string(),
                        model: model.unwrap_or_default(),
                        context_tokens,
                    },
                    (false, None) => {
                        w!(err, "--oauth-token 또는 --api-base-url URL --model MODEL 중 하나가 필요합니다.");
                        return Ok(2);
                    }
                };
                cmd_add(&mut ctx, deps, &spec, out, err)
            }
            Cmd::Env { name } => cmd_env(&ctx, name.as_deref(), out, err),
            Cmd::Auto { .. } => unreachable!("위에서 처리"),
        }
    })();
    result.unwrap_or_else(|e| {
        w!(err, "오류: {e}");
        1
    })
}

pub fn run(argv: &[String]) -> i32 {
    run_with(
        argv,
        &Deps::default(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}
