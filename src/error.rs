//! 크레이트 공용 오류. Python 의 예외 클래스(AccountStoreError 계열 등)를 한 enum 으로 모았다.

use std::fmt;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Json(serde_json::Error),
    /// 스냅샷의 oauthAccount 에 이메일이 없다.
    SnapshotMissingEmail,
    /// primary(0번)는 fallback 순서 이동 대상이 아니다.
    CannotMovePrimary,
    UnknownAccount,
    /// 전환 대상에 저장된 자격증명이 없다.
    NoStoredSecret,
    /// ~/.claude.json 이 JSON 객체가 아니다 — 덮어쓰면 설정이 날아가므로 중단한다.
    MalformedClaudeJson,
    /// Codex auth.json 이 없거나 필요한 필드가 잘못됐다.
    CodexAuth(String),
    /// usage 엔드포인트가 토큰을 거부했다(401/403).
    Unauthorized,
    /// 전송 실패(연결, 타임아웃, TLS).
    Network(String),
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Json(e) => write!(f, "{e}"),
            Error::SnapshotMissingEmail => f.write_str("스냅샷에 이메일이 없습니다"),
            Error::CannotMovePrimary => f.write_str("primary 는 이동할 수 없습니다"),
            Error::UnknownAccount => f.write_str("알 수 없는 계정"),
            Error::NoStoredSecret => f.write_str("저장된 자격증명이 없습니다"),
            Error::MalformedClaudeJson => f.write_str("~/.claude.json 형식이 올바르지 않습니다"),
            Error::CodexAuth(m) | Error::Network(m) | Error::Other(m) => f.write_str(m),
            Error::Unauthorized => f.write_str("토큰 거부(401/403)"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}
