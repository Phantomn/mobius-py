---
kind: handoff
id: cliproxyapi-migration
title: mobius 에서 CLIProxyAPI 로 계정 전환 이관
status: closed
created: 2026-12-08
updated: 2026-12-22
authors: [phantomn]
---

# mobius 에서 CLIProxyAPI 로 계정 전환 이관

## 범위

Claude Code 세션별 모델 선택(Claude 구독, Codex, Raon)을 CLIProxyAPI 로 처리하려던 이관. 2026-12-22 에 반대 방향으로 종결했다: CLIProxyAPI 를 제거하고 mobius 가 setup-token 과 호환 API(Raon) 계정까지 맡는다. 결정 사유는 사용자 발화 "CLIProxyAPI 자체가 자동 스위칭도 안되고 사용량 측정도 UI를 들어가야확인가능해서 불편해".

## 다음 할 일

없음. 이 인계는 닫혔다. 이어지는 일은 mobius 쪽 명세 docs/spec/specs/accounts/spec.md 를 따른다.

## 마지막 상태

- cliproxyapi.service: disable, 정지. unit 파일, 계정 폴더(홈의 .cli-proxy-api), 소스(work 아래 CLIProxyAPI)는 harness-keep trash 로 휴지통에 있다(복구 가능)
- mobius: 데몬 active, 자동 전환 켜짐. 계정 순서 personal, developer@, team, setup-token, raon
- Raon 은 프록시 없이 Claude Code 에 직접 붙는다(ANTHROPIC_BASE_URL, ANTHROPIC_AUTH_TOKEN). 텍스트, Bash 도구, 서브에이전트 실측 성공
- `~/.zshrc` 의 cc() 는 `mobius env` 를 eval 해 claude 를 띄운다(cc, cc @raon, cc @setup-token)
- 위 항목 "다음 할 일" 의 옛 세 줄은 모두 무효가 됐다: 프록시 경유 시험은 프록시 제거로, mobius disable 여부는 mobius 유지로, cc 줄임말은 mobius env 로 대체

## 자료 위치

- docs/spec/specs/accounts/spec.md (ACCT-001, ACCT-002, ACCT-003, ACCT-004, ACCT-005, ACCT-006)
- PR #16 (setup-token, 호환 API 계정), PR #15 (토큰 선제 회전, list 속도)
- `~/.zshrc` 의 cc() (이전본 `~/.zshrc.bak-mobius-env-2026-12-22`)

## 주의

- Raon 은 count_tokens 가 404 다. Claude Code 는 이 경로가 없으면 글자 수로 문맥을 추정하므로 동작에 지장이 없다(code.claude.com/docs/en/llm-gateway-protocol)
- Claude Code 에서 gpt-* 를 쓰던 경로는 CLIProxyAPI 와 함께 없어졌다
