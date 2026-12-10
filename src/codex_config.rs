//! Codex CLI 의 ChatGPT OAuth 상태를 읽는다.
//!
//! 토큰은 ~/.codex/auth.json 에서 읽기만 하며, Mobius 저장소(accounts.json)에는 복사하지 않는다.

use crate::env::codex_auth_file;
use crate::error::{Error, Result};
use crate::fsutil::write_atomic;
use crate::models::CodexCredentialsSnapshot;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct CodexAuth {
    pub access_token: String,
    pub account_id: String,
    pub raw_blob: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct CodexConfigIO {
    pub home: PathBuf,
}

fn bad(msg: &str) -> Error {
    Error::CodexAuth(msg.to_string())
}

impl CodexConfigIO {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    pub fn auth_file(&self) -> PathBuf {
        codex_auth_file(&self.home)
    }

    pub fn read_auth(&self) -> Result<CodexAuth> {
        let data =
            fs::read(self.auth_file()).map_err(|_| bad("Codex 로그인 상태를 읽을 수 없습니다"))?;
        Self::parse_auth(&data)
    }

    pub fn parse_auth(data: &[u8]) -> Result<CodexAuth> {
        let obj: Value = serde_json::from_slice(data)
            .map_err(|_| bad("Codex 로그인 상태를 읽을 수 없습니다"))?;
        let tokens = obj.get("tokens").filter(|t| t.is_object());
        let field = |k: &str| {
            tokens
                .and_then(|t| t.get(k))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let access_token =
            field("access_token").ok_or_else(|| bad("Codex access token이 없습니다"))?;
        let account_id = field("account_id").ok_or_else(|| bad("Codex account id가 없습니다"))?;
        Ok(CodexAuth {
            access_token: access_token.to_string(),
            account_id: account_id.to_string(),
            raw_blob: data.to_vec(),
        })
    }

    pub fn write_auth(&self, raw_blob: &[u8]) -> Result<()> {
        write_atomic(raw_blob, &self.auth_file(), 0o600)?;
        Ok(())
    }

    pub fn read_snapshot(&self) -> Result<CodexCredentialsSnapshot> {
        let auth = self.read_auth()?;
        Ok(CodexCredentialsSnapshot {
            auth_blob: auth.raw_blob,
            account_id: auth.account_id,
            plan_type: String::new(),
        })
    }
}
