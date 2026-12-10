---
kind: handoff
id: cliproxyapi-migration
title: mobius 에서 CLIProxyAPI 로 계정 전환 이관
status: open
created: 2026-12-08
updated: 2026-12-08
authors: [phantomn]
---

# mobius 에서 CLIProxyAPI 로 계정 전환 이관

## 범위

Claude Code 세션별 모델 선택(Claude 구독, Codex, Raon)을 CLIProxyAPI 로 처리한다. mobius-py 코드는 바꾸지 않았다.

## 다음 할 일

- 프록시 경유 Claude, Codex 세션 실사용 확인 (사용량 소모라 사용자 승인 후)
- 사용자 결정: `systemctl --user disable mobius` 여부
- 사용자 결정: cc 의 @codex 줄임말 모델, CC_DEFAULT 기본값 기능 필요 여부

## 마지막 상태

- mobius: stop, enabled 유지
- cliproxyapi.service: active, enabled, 127.0.0.1:8317, routing fill-first
- 계정: Claude 구독 3, Codex 1, Raon 키 1 (raon-1-mini)
- `cc @raon` 세션 성공 (사용자 확인). 프록시 경유 Claude, Codex 세션은 미시험

## 자료 위치

- `~/work/CLIProxyAPI/config.yaml` (백업 config.yaml.bak)
- `~/.config/systemd/user/cliproxyapi.service`
- `~/.zshrc` 의 cc() (백업 ~/.zshrc.bak-cc)
- `~/.cli-proxy-api/` 계정 파일

## 주의

- 같은 Claude 계정 refresh token 을 mobius 와 CLIProxyAPI 가 공유하지 않는다
- Raon 명세상 count_tokens 경로 없음, 이름 지정 tool_choice 400
