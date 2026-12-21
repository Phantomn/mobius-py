---
kind: handoff
id: mobius-env-accounts
title: mobius 단일화 후속 (토큰 재회전 확인, setup-token 주인, 토큰 파일 정리)
status: open
created: 2026-12-22
updated: 2026-12-22
authors: [phantomn]
---

# mobius 단일화 후속 (토큰 재회전 확인, setup-token 주인, 토큰 파일 정리)

## 범위

2026-12-22 세션에서 mobius 가 계정 전환을 단독으로 맡게 됐다(PR #15, PR #16, PR #17). 남은 일은 시간이 지나야 확인되는 것 하나와 사용자 결정 둘이다. 이전 인계 docs/spec/handoff/cliproxyapi-migration.md 는 닫혔다.

## 다음 할 일

- 데몬의 비활성 계정 토큰 재회전 확인: 2026-12-22 05:48 재시작 직후 team 계정 회전은 확인했다. 다음 회전은 각 비활성 oauth 계정의 access 만료 1시간 전이다. 완료 기준은 `mobius list` 에 비활성 oauth 계정이 "저장된 토큰 만료" 없이 나오고 `journalctl --user -u mobius` 에 재로그인 알림이 없는 것
- 사용자 결정: setup-token 계정의 주인과 이름. 응답 헤더 조직 id 는 adf31ebe-8169-4c7b-b8de-b4edb1d72acc 로 등록된 다른 계정과 다르다. 이름을 바꾸려면 `mobius remove setup-token` 뒤 `mobius add <이름> --oauth-token` 에 토큰을 표준 입력으로 준다
- 사용자 결정: 토큰 파일 정리. (1) `~/.claude-oauth-token.env` 의 OT_SECURITY 는 폐기된 토큰(401)이고, 같은 파일의 CLAUDE_CODE_OAUTH_TOKEN 은 mobius 에 등록됐다. 파일과 `~/.zshrc` 의 claude-tok 함수를 지울지. (2) /tmp/mobius-codex-move-2026-12-22.Nusn 은 Codex 를 team 으로 옮기기 전 백업이며 토큰이 들어 있다. 휴지통으로 보낼지

## 마지막 상태

- mobius 설치본은 main 과 같다. 데몬 active, 자동 전환 켜짐, advisory 꺼짐
- 계정 순서: personal(활성), developer@, team(Codex 자격 보유), setup-token, raon
- `~/.zshrc` 의 cc() 는 `mobius env` 를 eval 한다. cc @raon, cc @setup-token 실측 성공
- CLIProxyAPI 는 휴지통에 있다

## 자료 위치

- docs/spec/specs/accounts/spec.md
- src/daemon.rs 의 proactive_refresh_expiring_fallbacks, src/token_usage.rs, src/cli.rs 의 cmd_env
- 프로젝트 메모리 mobius-single-account-tool

## 주의

- 사용량 API(/api/oauth/usage)를 몇 분 사이에 반복 호출하면 429 가 난다(2026-12-22 실측, 8분에 12회). 확인은 한 번씩만 한다
- setup-token 사용량 조회는 1토큰 추론 요청을 보낸다(list 한 번에 한 번)
