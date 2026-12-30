//! macOS 자격증명 저장소. 가짜 `security` 로 규칙을 보고, 맥에서는 임시 키체인 파일에 진짜 `security` 를 쓴다.
//! 어느 쪽도 사용자의 로그인 키체인을 열지 않는다.

mod common;
use common::{creds_blob, write_live, TestEnv};
use mobius::claude_config::ClaudeConfigIO;
use mobius::keychain::Keychain;
use mobius::models::CredentialsSnapshot;
use mobius::store::AccountStore;
use mobius::switcher::Switcher;
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

/// 값을 파일 하나에 두는 가짜 security. exit 파일이 있으면 그 코드로 실패하고, calls 에 부른 형태만 적는다.
const FAKE: &str = r#"#!/bin/sh
d=$(dirname "$0"); echo "$1" >> "$d/calls"
[ -e "$d/exit" ] && exit "$(cat "$d/exit")"
case $1 in
  find-generic-password) [ -e "$d/value" ] || exit 44; cat "$d/value"; echo ;;
  add-generic-password) while [ $# -gt 0 ]; do [ "$1" = -X ] && h=$2; shift; done
    printf %s "$h" | xxd -r -p > "$d/value" ;;
  -i) sed -e 's/^.* -w "//' -e 's/"$//' -e 's/\\\(.\)/\1/g' | tr -d '\n' > "$d/value" ;;
esac
[ -e "$d/corrupt" ] && printf broken > "$d/value"
exit 0
"#;

fn fake(env: &mut TestEnv) -> PathBuf {
    let dir = env.tmp.path().join("bin");
    fs::create_dir_all(&dir).unwrap();
    let security = dir.join("security");
    fs::write(&security, FAKE).unwrap();
    fs::set_permissions(&security, fs::Permissions::from_mode(0o755)).unwrap();
    env.env.keychain = Some(Keychain {
        security,
        service: "s".into(),
        account: "a".into(),
        file: None,
    });
    dir
}

fn io_for(env: &TestEnv) -> ClaudeConfigIO {
    let mut io = ClaudeConfigIO::new(env.env.clone());
    io.gap = Duration::ZERO;
    io
}

fn snap(tag: &str, email: &str) -> CredentialsSnapshot {
    CredentialsSnapshot {
        credentials_blob: creds_blob(tag),
        oauth_account: Some(json!({"emailAddress": email})),
    }
}

#[test]
fn keychain_wins_over_the_file_and_the_file_is_the_fallback() {
    let mut env = TestEnv::new();
    let dir = fake(&mut env);
    write_live(&env, "file", "a@example.com");
    let io = io_for(&env);
    let read = || io.read_live_snapshot().unwrap().unwrap().credentials_blob;
    assert_eq!(read(), creds_blob("file"));
    fs::write(dir.join("value"), creds_blob("keychain")).unwrap();
    assert_eq!(read(), creds_blob("keychain"));
}

#[test]
fn a_locked_keychain_is_an_error_not_a_logout() {
    let mut env = TestEnv::new();
    let dir = fake(&mut env);
    write_live(&env, "file", "a@example.com");
    fs::write(dir.join("exit"), "36").unwrap();
    let error = io_for(&env).read_live_snapshot().unwrap_err().to_string();
    assert!(error.contains("잠겨"), "{error}");
}

#[test]
fn writing_makes_no_plaintext_file_but_updates_an_existing_one() {
    let mut env = TestEnv::new();
    let dir = fake(&mut env);
    let io = io_for(&env);
    io.write_live_snapshot(&snap("A", "a@example.com")).unwrap();
    assert_eq!(fs::read(dir.join("value")).unwrap(), creds_blob("A"));
    assert!(!env.credentials_file().exists());
    fs::write(env.credentials_file(), "old").unwrap();
    io.write_live_snapshot(&snap("B", "b@example.com")).unwrap();
    assert_eq!(fs::read(env.credentials_file()).unwrap(), creds_blob("B"));
    assert_eq!(io.live_identity().unwrap().unwrap().0, "b@example.com");
}

#[test]
fn a_switch_moves_the_login_and_a_failed_one_restores_it() {
    let mut env = TestEnv::new();
    let dir = fake(&mut env);
    let io = io_for(&env);
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let a = store
        .upsert_profile("a", &snap("A", "a@example.com"))
        .unwrap();
    let b = store
        .upsert_profile("b", &snap("B", "b@example.com"))
        .unwrap();
    io.write_live_snapshot(&snap("A2", "a@example.com"))
        .unwrap();
    store.set_active(Some(&a.id)).unwrap();
    let switcher = Switcher::new(io);

    switcher.switch_to(&mut store, &b.id).unwrap();
    assert_eq!(fs::read(dir.join("value")).unwrap(), creds_blob("B"));
    // 떠난 계정에는 그동안 갱신된 토큰이 저장돼 있다.
    let kept = store.secret(&a.id).unwrap().unwrap();
    assert_eq!(kept.credentials_blob, creds_blob("A2"));

    // ~/.claude.json 이 깨져 두 번째 쓰기가 실패하면 키체인을 되돌리고 활성 계정도 그대로다.
    fs::write(env.claude_json(), "[]").unwrap();
    assert!(switcher.switch_to(&mut store, &a.id).is_err());
    assert_eq!(fs::read(dir.join("value")).unwrap(), creds_blob("B"));
    assert_eq!(store.file.active_account_id.as_deref(), Some(b.id.as_str()));
}

#[test]
fn a_value_that_does_not_read_back_is_an_error() {
    let mut env = TestEnv::new();
    let dir = fake(&mut env);
    fs::write(dir.join("corrupt"), "").unwrap();
    let error = env.keychain.clone().unwrap().write(b"{}").unwrap_err();
    assert!(error.to_string().contains("다릅니다"), "{error}");
}

/// 진짜 security 와 임시 키체인 파일로 왕복을 본다: 짧은 값, 따옴표와 역슬래시, 16진수 모양의 평문, 한글, 개행, 4KB 넘는 값.
#[cfg(target_os = "macos")]
#[test]
fn the_real_security_tool_round_trips() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("test.keychain");
    let run = |args: &[&str]| {
        let status = Command::new("/usr/bin/security")
            .args(args)
            .arg(&file)
            .status();
        assert!(status.unwrap().success(), "{args:?}");
    };
    run(&["create-keychain", "-p", "test"]);
    run(&["unlock-keychain", "-p", "test"]);
    let item = Keychain {
        security: "/usr/bin/security".into(),
        service: "mobius test".into(),
        account: "me".into(),
        file: Some(file.clone()),
    };
    assert_eq!(item.read().unwrap(), None);
    let long = format!(r#"{{"k":"{}"}}"#, "x".repeat(9000));
    for value in [
        &br#"{"a":1}"#[..],
        br#"{"q":"a \"b\" \\ c' $HOME `id` %s"}"#,
        b"deadbeef",
        "{\"a\":\"한글\"}".as_bytes(),
        b"{\n \"a\": 1\n}",
        long.as_bytes(),
    ] {
        item.write(value).unwrap();
        assert_eq!(item.read().unwrap().as_deref(), Some(value));
    }
    run(&["lock-keychain"]);
    run(&["delete-keychain"]);
}
