//! macOS 로그인 키체인의 Claude Code 자격증명 항목 — KeychainClient.swift 포팅.
//!
//! ★ 읽기도 쓰기도 `/usr/bin/security` 로만 한다. Security 프레임워크로 직접 쓰면 항목의 접근 허용 목록이 이 바이너리로
//!   바뀌어, claude 가 읽을 때마다 암호 창이 뜬다(upstream 실측 2026-07-11). upstream 의 네이티브 폴백은 그래서 옮기지
//!   않았다 — `security` 가 실패하면 오류로 끝낸다.

use crate::error::{Error, Result};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

/// `security -i` 가 읽는 명령 한 줄의 상한(바이트, 개행 제외). 넘으면 실패가 아니라 **잘린 값이 기록된다**
/// (upstream 실측 2026-08-10).
const INTERACTIVE_LIMIT: usize = 4096;
/// errSecItemNotFound 의 종료 코드.
const NOT_FOUND: i32 = 44;

#[derive(Clone, Debug)]
pub struct Keychain {
    pub security: PathBuf,
    pub service: String,
    pub account: String,
    /// 키체인 파일. None 이면 사용자의 기본 키체인이다. 시험은 임시 파일을 준다.
    pub file: Option<PathBuf>,
}

impl Keychain {
    /// Claude Code 가 쓰는 항목.
    pub fn claude() -> Self {
        Self {
            security: "/usr/bin/security".into(),
            service: "Claude Code-credentials".into(),
            account: std::env::var("USER").unwrap_or_default(),
            file: None,
        }
    }

    /// 항목이 없으면 None. 잠긴 키체인이나 거절은 로그아웃으로 보이지 않게 오류로 돌려준다.
    pub fn read(&self) -> Result<Option<Vec<u8>>> {
        let out = self.find("-w")?;
        match out.status.code() {
            Some(0) => {}
            Some(NOT_FOUND) => return Ok(None),
            _ => return Err(failed("읽지", &out)),
        }
        let mut value = out.stdout;
        if value.last() == Some(&b'\n') {
            value.pop();
        }
        // 비출력 바이트(개행, 한글 등)가 하나라도 있으면 -w 는 값 대신 16진수 글을 낸다. 모양만으로는 진짜 "deadbeef" 와
        // 가를 수 없어, 그 모양일 때만 -g 로 되묻는다. -g 는 이진값에만 0x 를 붙인다(upstream 실측 2026-08-10).
        if decode_hex(&value).is_some() {
            let dump = self.find("-g")?;
            if !dump.status.success() {
                return Err(failed("읽지", &dump));
            }
            if let Some(binary) = binary_password(&dump.stderr) {
                return Ok(Some(binary));
            }
        }
        Ok(Some(value))
    }

    /// 항목을 만들거나 바꾸고, 다시 읽어 같은지 확인한다.
    pub fn write(&self, value: &[u8]) -> Result<()> {
        let out = match self.interactive_command(value) {
            Some(command) => self.run_interactive(&command)?,
            // 값이 실행하는 동안 이 사용자의 ps 에 보인다. 긴 값에는 다른 길이 없고 claude 도 같은 형식을 쓴다.
            None => {
                let hex: String = value.iter().map(|b| format!("{b:02x}")).collect();
                let mut command = Command::new(&self.security);
                command
                    .args(["add-generic-password", "-U", "-s", &self.service])
                    .args(["-a", &self.account, "-X", &hex])
                    .args(&self.file);
                output(&mut command)?
            }
        };
        if !out.status.success() {
            return Err(failed("쓰지", &out));
        }
        if self.read()?.as_deref() != Some(value) {
            return Err(Error::Other(
                "키체인에 쓴 값이 다시 읽은 값과 다릅니다".into(),
            ));
        }
        Ok(())
    }

    fn find(&self, show: &str) -> Result<Output> {
        let mut command = Command::new(&self.security);
        command
            .args(["find-generic-password", "-s", &self.service])
            .args(["-a", &self.account, show])
            .args(&self.file);
        output(&mut command)
    }

    /// `security -i` 에 보낼 한 줄. 표준 입력으로 보내 값이 ps 에 보이지 않는다. 보낼 수 없는 값이면 None.
    fn interactive_command(&self, value: &[u8]) -> Option<String> {
        let value = std::str::from_utf8(value).ok()?;
        let mut line = format!(
            "add-generic-password -U -s {} -a {} -w {}",
            quote(&self.service),
            quote(&self.account),
            quote(value)
        );
        if let Some(file) = &self.file {
            line = format!("{line} {}", quote(file.to_str()?));
        }
        (!line.contains(['\n', '\r', '\0']) && line.len() <= INTERACTIVE_LIMIT).then_some(line)
    }

    fn run_interactive(&self, command: &str) -> Result<Output> {
        let mut child = Command::new(&self.security)
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        // stdin 은 이 문장이 끝나면 닫힌다.
        child
            .stdin
            .take()
            .expect("piped")
            .write_all(format!("{command}\n").as_bytes())?;
        Ok(child.wait_with_output()?)
    }
}

fn output(command: &mut Command) -> Result<Output> {
    Ok(command.stdin(Stdio::null()).output()?)
}

/// 표준 오류에는 값이 섞일 수 있어(-g) 종료 코드만 알린다.
fn failed(what: &str, out: &Output) -> Error {
    let code = out.status.code().unwrap_or(-1);
    let hint = match code {
        36 | 51 => " — 키체인이 잠겨 있습니다. 맥 화면에서 연 터미널에서 실행하세요",
        _ => "",
    };
    Error::Other(format!(
        "키체인을 {what} 못했습니다(security 종료 {code}){hint}"
    ))
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn decode_hex(text: &[u8]) -> Option<Vec<u8>> {
    if text.is_empty() || !text.len().is_multiple_of(2) {
        return None;
    }
    let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    text.chunks(2)
        .map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?))
        .collect()
}

/// `-g` 의 표준 오류에서 이진값을 꺼낸다. 평문이면 `password: "..."` 라 None 이다.
fn binary_password(stderr: &[u8]) -> Option<Vec<u8>> {
    let line = stderr
        .split(|b| *b == b'\n')
        .find_map(|line| line.strip_prefix(b"password: 0x"))?;
    let end = line
        .iter()
        .position(|b| !b.is_ascii_hexdigit())
        .unwrap_or(line.len());
    decode_hex(&line[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Keychain {
        Keychain {
            security: "/usr/bin/security".into(),
            service: "s".into(),
            account: "a".into(),
            file: None,
        }
    }

    #[test]
    fn interactive_command_quotes_and_stops_at_the_limit() {
        let head = "add-generic-password -U -s \"s\" -a \"a\" -w \"\"".len();
        assert_eq!(
            item().interactive_command(br#"{"k":"\"}"#).unwrap(),
            r#"add-generic-password -U -s "s" -a "a" -w "{\"k\":\"\\\"}""#
        );
        let fits = vec![b'x'; INTERACTIVE_LIMIT - head];
        assert_eq!(
            item().interactive_command(&fits).unwrap().len(),
            INTERACTIVE_LIMIT
        );
        assert!(item()
            .interactive_command(&[&fits[..], b"x"].concat())
            .is_none());
        assert!(item().interactive_command(b"a\nb").is_none());
        assert!(item().interactive_command(&[0xff]).is_none());
    }

    #[test]
    fn only_a_marked_dump_is_binary() {
        assert_eq!(
            binary_password(b"password: 0x7B22ED959C  \"{\\355\"\n").unwrap(),
            b"{\"\xed\x95\x9c"
        );
        assert_eq!(binary_password(b"password: 0xFF "), Some(vec![0xff]));
        assert_eq!(binary_password(b"password: \"deadbeef\"\n"), None);
        assert_eq!(binary_password(b"x password: 0xFF\n"), None);
    }
}
