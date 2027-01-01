# Mobius (Linux) — Claude Code 계정 매니저 CLI

macOS 메뉴바 앱 **Mobius**의 코어를 Linux CLI로 포팅한 것. Claude Code 계정을
전환하고, primary 계정이 사용 한도에 도달하면 fallback 계정으로 **자동 전환**한 뒤
primary가 회복되면 되돌아온다. 단일 Rust 바이너리(약 4.6MB)이고, 데몬은 로그 크기와 무관하게 수 MB 메모리로 돈다.

## 원본 (upstream)

이 저장소는 **[chussum/mobius](https://github.com/chussum/mobius)** (Swift/macOS)의
비공식 Rust 포팅이다(2026-12-10 Python 구현을 Rust 로 교체했다). 원본과 이 포크 모두 MIT 라이선스이며, 원 저작권 고지는
[LICENSE](LICENSE)에 함께 담겨 있다.

| | |
|---|---|
| 원본 | https://github.com/chussum/mobius |
| 포팅 기준 | `v0.5.1` (`b6dcd0e`, 2026-08-10) |

포팅 범위는 **MobiusCore의 Claude 경로**로 한정된다. 메뉴바 UI·Claude Desktop 연동·
멀티 Mac 동기화, DMG 자동 업데이트는 macOS 전용이라 옮기지 않았다. 자동 전환은 데몬(`--watch` 또는 systemd)이 담당한다.

upstream 변경을 반영할 때는 [PORTING.md](PORTING.md)의 대응표를 갱신한다 —
어떤 커밋을 왜 적용했는지, 왜 적용하지 않았는지가 거기 기록된다.

## macOS 원본과의 차이

아래는 Linux 기준이다. macOS 에서 쓰는 법은 "macOS 에서 쓰기" 에 있다.

Linux의 Claude Code는 자격증명을 **Keychain이 아니라 `~/.claude/.credentials.json`
파일**에 저장한다. 따라서 계정 전환은 두 파일의 스왑으로 이뤄진다:

- `~/.claude/.credentials.json` (토큰 blob, 통째 교체)
- `~/.claude.json` 의 `oauthAccount` (이메일/조직 메타)

반대로 macOS 앱이 UI 이벤트(팝오버 열기)로 돌리던 주기
작업은 데몬의 시간 게이트로 옮겨야 한다.

### macOS 에서 쓰기

macOS 의 Claude Code 는 토큰을 로그인 키체인의 `Claude Code-credentials` 항목에 둔다. mobius 는 그 항목을
`/usr/bin/security` 로 읽고 쓴다(`src/keychain.rs`, 원본 `KeychainClient.swift` 의 규칙). 없던
`.credentials.json` 파일은 만들지 않는다. SSH 로 접속한 셸에서는 키체인이 잠겨 있어 실패하므로 맥 화면에서 연
터미널에서 쓴다. `MOBIUS_HOME` 을 주면 키체인을 건드리지 않고 그 홈의 파일만 쓴다.

다른 기계의 로그인 계정(`secrets/`)을 복사해 오지 않는다. 한쪽이 토큰을 갱신하면 다른 쪽 사본이 무효가 된다. 맥에서
`claude` 로 로그인한 뒤 `mobius capture <이름>` 으로 계정마다 등록한다.

`mobius auto --install-service` 는 launchd 에이전트(`~/Library/LaunchAgents/dev.mobius.auto.plist`)를 쓴다.

## 설치

```bash
git clone https://github.com/Phantomn/mobius-py.git
cd mobius-py
cargo install --path . --root ~/.local   # ~/.local/bin/mobius
```

rustc 1.100.1 에서 빌드를 확인했다. rustls 의 aws-lc-sys 때문에 C 컴파일러가 필요할 수 있다.
저장소 코드를 고친 뒤에는 같은 명령으로 다시 설치하고 `systemctl --user restart mobius`로 반영한다.

### Python 구현에서 옮겨 올 때

`accounts.json`, `secrets/` 형식은 같아 그대로 이어서 쓴다. Python 판 `mobius`(pip 설치)가 PATH 앞에 남아 있으면
`pip uninstall mobius-py` 로 지운다. 데몬 unit 은 `mobius auto --install-service` 로 다시 만들고
`systemctl --user daemon-reload && systemctl --user restart mobius` 한다.
Python 판 데몬이 Rust 판보다 무거웠던 이유와 실측은 [PORTING.md](PORTING.md) 에 있다.

## 사용법

```bash
mobius capture <이름>     # 현재 Claude 로그인을 계정으로 저장 (Claude 로그인이 없으면 Codex)
mobius capture <이름> --codex   # 현재 Codex 로그인을 그 계정에 붙이기
mobius list              # 등록된 계정 목록 (● = 현재 활성)
mobius switch <이름>      # 해당 계정으로 전환
mobius move <from> <to>  # fallback 순서 변경 (list의 fallback 번호, 예: move 3 1)
mobius remove <이름>      # 안 쓰는 계정 삭제 (활성 계정은 거부 — 먼저 switch)
mobius status            # 현재 활성 계정 + 자동 전환 상태
mobius auto on|off       # 자동 fallback 켜기/끄기
mobius advisory          # 한도 차기 전 미리 전환 설정 보기
mobius advisory on --threshold 90   # 켜기 + 임계값(50~95)
mobius auto --watch      # 자동 전환 데몬을 foreground 실행 (세션 로그 감시)
mobius auto --install-service   # systemd user unit 생성
```

### 계정 등록 절차

1. Claude에서 계정 A로 로그인 → `mobius capture 회사계정`
2. 다른 계정으로 로그인 → `mobius capture 개인계정`
3. `mobius list` 로 확인. 모든 계정은 하나의 primary/fallback 순서를 공유한다.

같은 이메일로 팀 조직과 개인 조직을 함께 쓰면 조직마다 따로 로그인해 각각 다른 이름으로 `capture`한다.
Claude 계정은 이메일과 `~/.claude.json` 의 `organizationUuid` 로 구분하며, `list` 에 조직 이름이 함께 보인다.

`capture`는 Claude 로그인만 저장한다. Codex 로그인도 함께 바꾸고 싶은 계정에만
`mobius capture <이름> --codex` 로 붙인다(다른 계정에 붙어 있던 같은 로그인은 옮겨 온다). `mobius switch <이름>`은 해당 프로필에 저장된 자격을
교체하며(바꾸기 전에 지금 쓰는 Codex 로그인을 되저장한다), Codex 플러그인은 다음 작업부터 교체된 `~/.codex/auth.json`을 사용한다.

### setup-token 과 호환 API 계정 (Raon 등)

`claude setup-token` 장기 토큰과 Anthropic Messages 호환 API 도 계정으로 등록한다. 토큰과 키는
표준 입력으로만 받아 `secrets/<id>.json`(0600)에 둔다. 명세: `docs/spec/specs/accounts/spec.md`.

```bash
mobius add work-token --oauth-token < token.txt
mobius add raon --api-base-url https://raon-api.krafton.ai --model raon-1-mini --context-tokens 262144 < key.txt
mobius env raon          # 그 계정으로 claude 를 띄울 export/unset 문장
```

이 계정들은 자격 파일이 아니라 세션 환경변수(`CLAUDE_CODE_OAUTH_TOKEN`, 또는 `ANTHROPIC_BASE_URL` 과
`ANTHROPIC_AUTH_TOKEN`)로 넘기므로, claude 를 띄우는 셸 함수가 `mobius env` 를 읽어야 한다.

```zsh
cc() {
  local who=
  [[ $1 == @* ]] && { who=${1#@}; shift; }
  local e; e=$(mobius env ${who:+"$who"}) || return 1
  ( eval "$e"; exec claude "$@" )
}
```

`cc` 는 활성 계정으로, `cc @raon` 은 그 세션만 raon 으로 연다. 로그인 자격 파일 계정은 전역 하나라
활성 계정일 때만 `cc` 로 쓸 수 있고, 다른 계정은 `mobius switch` 로 바꾼다. setup-token 계정의
사용량은 1토큰 요청의 `anthropic-ratelimit-unified-*` 응답 헤더로 읽고(사용량 API 는 이 토큰에 403),
호환 API 계정은 사용량을 표시하지 않는다.

### 자동 전환 상시 구동 (systemd)

```bash
mobius auto --install-service
systemctl --user daemon-reload
systemctl --user enable --now mobius
journalctl --user -u mobius -f      # 로그
```

데몬은 3초마다 `~/.claude/projects/**/*.jsonl` 세션 로그를 감시한다(네트워크 0).
활성 계정이 한도에 걸린 이벤트를 감지하면, 전환 직전 대상 fallback의 OAuth refresh로
생사를 확인한 뒤 살아있는 계정으로 전환한다. primary 리셋 시각이 지나면 자동 복귀한다.

### 한도 차기 전 미리 전환 (기본 꺼짐)

활성 계정의 5시간 사용량이 임계값(기본 90%)에 이르면 100%가 되기 전에 여유 있는 폴백으로
미리 옮긴다. 켜면 **5분마다 활성 계정 사용량을 조회한다**(네트워크) — 꺼져 있으면 조회 0.

```bash
mobius advisory on               # 임계값 90%로 켜기
mobius advisory --threshold 85   # 임계값만 조정
mobius advisory off
```

- 경고는 **소진과 별도 상태**다. `mobius list`의 "한도 소진" 표시나 자동 전환의 소진 판정에
  절대 섞이지 않는다 — 섞이면 표시와 알림이 거짓말을 하게 된다.
- 자동 전환(`mobius auto`)이 꺼져 있으면 **알림만** 오고 전환하지 않는다.
- 경고를 보고 나서 `mobius switch`로 그 계정에 **일부러 돌아오면 머문다.** 경고 이전에
  눌러둔 핀은 거부권이 없다(옛 핀이 새 경고를 영구히 막지 않도록).
- 갈 곳이 없으면 조용히 머문다. 후보를 못 찾으면 15분간 재탐색하지 않는다.
- 경계에서 깜빡이지 않도록 5포인트 히스테리시스를 쓴다(90%에 세우고 85% 이하에서 해제).

## 동작 원칙 (macOS 원본에서 계승)

- **활성 계정은 절대 OAuth refresh하지 않는다** — claude가 관리하는 토큰을 동시에
  로테이션하면 실행 중 세션이 깨진다. refresh는 폴백 계정 검증 전용.
- **전환 전 안정 읽기** — 토큰과 이메일을 간격 두고 두 번 읽어 일치할 때만 저장한다
  (로그인/전환 찰나의 "새 토큰 + 옛 이메일" 오염 방지).
- **관대한 디코드** — `accounts.json` 에 새 필드가 생겨도 구버전 파일이 깨지지 않고,
  손상 시 `accounts.corrupt.json` 으로 백업한 뒤 중단한다(데이터 유실 방지).
- **실행 중 claude 세션**에는 전환이 즉시 반영되지 않을 수 있다 — 새 세션부터 적용된다.

### Codex 사용량 조회

`mobius list`와 `mobius status`는 통합 계정 목록에서 Claude와 Codex 사용량을 해당 계정 아래에
표시한다. OAuth 토큰은 `accounts.json`에 저장하지 않고 0600 비밀 스냅샷으로만 보관한다.
자동 fallback은 Claude 세션과 Codex 플러그인의 사용량 신호를 각각 관찰하되 같은 계정 순서를
사용한다.

## 개발/테스트

```bash
MOBIUS_HOME=/tmp/mobtest mobius ...      # 실제 ~/.claude 를 건드리지 않고 격리 실행
cargo test                               # 유닛/통합 테스트
cargo clippy --all-targets && cargo fmt --check
```

## 구조

```
src/
  env.rs              경로 컨테이너 (MOBIUS_HOME override)
  models.rs           데이터 모델 (관대 디코드)
  credentials.rs      토큰 blob 파싱/재구성
  claude_config.rs    라이브 자격증명 읽기/쓰기 (안정 읽기)
  store.rs            프로필/비밀 스냅샷 영속 (0600)
  switcher.rs         전환/롤백/reconcile/adopt
  ratelimit_parser.rs 세션 로그 rate-limit 이벤트 파서
  log_watcher.rs      세션 로그 tail (오프셋 추적, 줄 단위 스트리밍)
  autoswitch.rs       자동 전환 상태머신
  token_refresher.rs  OAuth refresh (폴백 생사 판정)
  usage.rs            usage 엔드포인트 조회
  codex_config.rs     Codex auth.json 읽기/쓰기
  codex_usage.rs      Codex 사용량 창 조회
  fallback_check.rs   폴백 계정 생사 검증
  daemon.rs           자동 전환 틱 루프
  cli.rs, main.rs     CLI 진입점
  http.rs, notify.rs, fsutil.rs, timeutil.rs, error.rs  공용
tests/                모듈별 통합 시험 (tests/common 이 임시 홈 헬퍼)
```
