---
kind: spec
id: ACCT
title: 계정 종류 확장 - setup-token 과 호환 API 계정
status: active
created: 2026-12-22
updated: 2026-12-22
authors: [phantomn]
---

# 계정 종류 확장 - setup-token 과 호환 API 계정

## Purpose

mobius 가 OAuth 로그인 계정 말고도 `claude setup-token` 장기 토큰과 Anthropic Messages 호환 API(Raon 등)를 계정으로 다뤄, CLIProxyAPI 없이 한 도구로 전환, 사용량 확인, 자동 전환을 하게 한다.

근거(2026-12-22 실측): Raon(`https://raon-api.krafton.ai`)에 Claude Code 를 `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN` 으로 직접 붙여 텍스트 응답과 Bash 도구 호출이 성공했다. Raon 은 `/v1/messages/count_tokens` 가 404 인데 공식 문서상 선택 경로다. setup-token 은 `/api/oauth/usage` 에 403(`user:profile` 범위 없음)이고, `/v1/messages` 응답의 `anthropic-ratelimit-unified-*` 헤더로 사용률을 준다. Claude Code 인증 순위는 `ANTHROPIC_AUTH_TOKEN` > `ANTHROPIC_API_KEY` > `apiKeyHelper` > `CLAUDE_CODE_OAUTH_TOKEN` > `/login` 자격 파일이다(code.claude.com/docs/en/authentication).

## Requirements

### Requirement: ACCT-001 계정 종류

언제나 mobius 는 각 계정을 `oauth`(자격 파일 교체), `oauthToken`(setup-token), `api`(호환 API의 base URL, 모델, 키) 중 하나로 읽어야 한다

kind 필드가 빠진 기존 프로필은 `oauth` 로 읽는다.

수용 명령: cargo test --test env_accounts legacy_profile_loads_as_oauth

#### Scenario: 기존 accounts.json 무손실 로드
- **WHEN** kind 필드가 빠진 accounts.json 을 읽으면
- **THEN** 모든 계정이 `oauth` 로 읽히고 다시 저장해도 기존 필드가 그대로다

### Requirement: ACCT-002 비밀은 secrets 파일에만

계정을 등록할 때, mobius 는 토큰과 API 키를 표준 입력으로 받아 `secrets/<id>.json`(0600)에만 저장해야 한다

accounts.json, `~/.claude/settings.json`, 명령줄 인자에는 비밀을 두지 않는다.

수용 명령: cargo test --test env_accounts add_api_keeps_key_in_secrets_only

#### Scenario: 표준 입력으로 등록
- **WHEN** `mobius add raon --api-base-url URL --model raon-1-mini` 에 키를 표준 입력으로 주면
- **THEN** 키는 secrets 파일에만 있고 accounts.json 에는 base URL 과 모델만 있다

### Requirement: ACCT-003 세션 환경 출력

`mobius env [이름]` 을 실행할 때, mobius 는 그 계정(생략 시 활성 계정)으로 claude 를 띄울 셸 문장을 출력하고 다른 종류의 인증 변수를 unset 해야 한다

oauth 계정은 자격 파일이 전역 하나라 활성 계정일 때만 허용한다.

수용 명령: cargo test --test env_accounts env_

#### Scenario: api 계정
- **WHEN** `mobius env raon`
- **THEN** `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_MODEL`, `ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU}_MODEL`, `CLAUDE_CODE_SUBAGENT_MODEL`, 등록된 문맥 창이 있으면 `CLAUDE_CODE_MAX_CONTEXT_TOKENS` 를 export 하고 `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY` 를 unset 한다

#### Scenario: 비활성 oauth 계정
- **WHEN** 활성 계정과 다른 oauth 계정으로 `mobius env`
- **THEN** 종료 1 과 "mobius switch 로 전환하라" 안내

### Requirement: ACCT-004 전환

oauthToken 이나 api 계정으로 전환할 때, mobius 는 활성 표시만 바꾸고 `~/.claude/.credentials.json` 과 Codex 인증 파일은 그대로 두어야 한다

이 계정들도 목록 순서대로 자동 전환 후보다.

수용 명령: cargo test --test env_accounts switch_to_api_keeps_credentials_file

#### Scenario: api 계정으로 전환
- **WHEN** `mobius switch raon`
- **THEN** 활성 계정은 raon 이고 자격 파일 바이트는 전환 전과 같다

### Requirement: ACCT-005 사용량

list 나 status 가 oauthToken 계정을 표시할 때, mobius 는 1토큰 `/v1/messages` 응답의 `anthropic-ratelimit-unified-{5h,7d}-{utilization,reset}` 헤더로 사용률을 보여야 한다

api 계정은 사용량 API 가 빠져 있다고 표시한다. 데몬의 한도 확인도 oauthToken 계정은 같은 헤더로 판정하고, api 계정은 판정을 보류한다.

수용 명령: cargo test --test env_accounts token_usage_

#### Scenario: 헤더 해석
- **WHEN** 응답 헤더가 `7d-utilization: 0.14`, `7d-reset: 1798174800` 이면
- **THEN** 7일 사용률 14% 와 그 리셋 시각을 표시한다

### Requirement: ACCT-006 토큰 회전 범위

데몬이 선제 회전과 재인증 판정을 고를 때, mobius 는 refresh 토큰을 가진 oauth 계정만 대상으로 골라야 한다



수용 명령: cargo test --test env_accounts sweep_ignores_env_accounts

#### Scenario: 선제 회전 스윕
- **WHEN** 비활성 api 계정과 oauthToken 계정이 있는 상태로 스윕이 돌면
- **THEN** refresh 요청은 0회다

## 범위 밖

- 비활성 oauth 계정을 세션별로 쓰기(CLAUDE_CONFIG_DIR 분리가 필요)
- api 계정의 사용량 측정
