//! Claude Code 자격증명 2곳(.credentials.json / ~/.claude.json oauthAccount)의 읽기, 쓰기.
//!
//! ClaudeConfigIO.swift 포팅. 토큰의 진실의 원천은 Linux 에서 .credentials.json 파일이고, macOS 에서 로그인 키체인이다
//! (env.keychain). macOS 의 파일은 키체인 항목이 없을 때만 읽는다.

use crate::env::MobiusEnvironment;
use crate::error::{Error, Result};
use crate::fsutil::write_atomic;
use crate::models::{oauth_identity, CredentialsSnapshot};
use serde_json::{Map, Value};
use std::fs;
use std::time::Duration;

pub type Identity = (String, String);

#[derive(Clone, Debug)]
pub struct ClaudeConfigIO {
    pub env: MobiusEnvironment,
    /// 안정 읽기의 두 읽기 사이 간격. 시험은 0 으로 둔다.
    pub gap: Duration,
}

impl ClaudeConfigIO {
    pub fn new(env: MobiusEnvironment) -> Self {
        Self {
            env,
            gap: Duration::from_millis(700),
        }
    }

    // ---------- 읽기 ----------

    /// 현재 로그인 상태의 스냅샷. 로그아웃(자격증명 파일 없음, 빈 파일)이면 None.
    pub fn read_live_snapshot(&self) -> Result<Option<CredentialsSnapshot>> {
        let held = match &self.env.keychain {
            Some(keychain) => keychain.read()?,
            None => None,
        };
        let Some(blob) = held.or_else(|| fs::read(self.env.credentials_file()).ok()) else {
            return Ok(None);
        };
        if blob.is_empty() {
            return Ok(None);
        }
        Ok(Some(CredentialsSnapshot {
            credentials_blob: blob,
            oauth_account: self.read_oauth_account()?,
        }))
    }

    pub fn read_oauth_account(&self) -> Result<Option<Value>> {
        let Ok(data) = fs::read(self.env.claude_json()) else {
            return Ok(None);
        };
        let obj: Value = serde_json::from_slice(&data).map_err(|_| Error::MalformedClaudeJson)?;
        let Value::Object(mut m) = obj else {
            return Err(Error::MalformedClaudeJson);
        };
        Ok(m.remove("oauthAccount").filter(Value::is_object))
    }

    /// 라이브 로그인의 (이메일, 조직 UUID). 로그아웃이면 None.
    pub fn live_identity(&self) -> Result<Option<Identity>> {
        Ok(oauth_identity(self.read_oauth_account()?.as_ref()))
    }

    /// 토큰 + 이메일을 간격 두고 두 번 읽어 **값이 일치할 때만** 반환한다.
    ///
    /// 로그인/전환 도중 토큰과 이메일이 순차 갱신되는 찰나엔 두 읽기가 달라지므로 None 을 반환해
    /// "새 토큰 + 옛 이메일" 오저장을 막는다(실패기록 2, 9).
    pub fn read_stable_live_snapshot(&self) -> Result<Option<(CredentialsSnapshot, Identity)>> {
        self.read_stable_with(Self::read_live_snapshot)
    }

    /// 시험 주입 지점 — Python 시험이 read_live_snapshot 을 monkeypatch 하던 자리. 스냅샷 읽기 함수를 받는다.
    pub fn read_stable_with(
        &self,
        mut read: impl FnMut(&Self) -> Result<Option<CredentialsSnapshot>>,
    ) -> Result<Option<(CredentialsSnapshot, Identity)>> {
        let s1 = read(self)?;
        let Ok(e1) = self.live_identity() else {
            return Ok(None);
        };
        let (Some(s1), Some(e1)) = (s1, e1) else {
            return Ok(None);
        };
        std::thread::sleep(self.gap);
        let s2 = read(self)?;
        let Ok(e2) = self.live_identity() else {
            return Ok(None);
        };
        let (Some(s2), Some(e2)) = (s2, e2) else {
            return Ok(None);
        };
        if s1.credentials_blob != s2.credentials_blob || e1 != e2 {
            return Ok(None);
        }
        Ok(Some((s2, e2)))
    }

    // ---------- 쓰기 ----------

    pub fn write_live_snapshot(&self, snap: &CredentialsSnapshot) -> Result<()> {
        let file = self.env.credentials_file();
        if let Some(keychain) = &self.env.keychain {
            keychain.write(&snap.credentials_blob)?;
        }
        // macOS 에서는 없던 평문 토큰 파일을 만들지 않는다. 이미 있으면 낡은 토큰이 남지 않게 함께 바꾼다.
        if self.env.keychain.is_none() || file.exists() {
            write_atomic(&snap.credentials_blob, &file, 0o600)?;
        }
        self.patch_oauth_account(snap.oauth_account.as_ref())
    }

    fn patch_oauth_account(&self, oauth_account: Option<&Value>) -> Result<()> {
        let mut obj = Map::new();
        if let Ok(data) = fs::read(self.env.claude_json()) {
            if !data.is_empty() {
                match serde_json::from_slice::<Value>(&data) {
                    Ok(Value::Object(m)) => obj = m,
                    _ => return Err(Error::MalformedClaudeJson),
                }
            }
        }
        match oauth_account {
            Some(a) => {
                obj.insert("oauthAccount".into(), a.clone());
            }
            None => {
                obj.shift_remove("oauthAccount");
            }
        }
        let out = serde_json::to_vec(&sort_keys(Value::Object(obj)))?;
        write_atomic(&out, &self.env.claude_json(), 0o600)?;
        Ok(())
    }
}

/// Python `json.dumps(sort_keys=True)` 와 같은 키 순서를 재귀적으로 만든다.
fn sort_keys(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut entries: Vec<(String, Value)> = m.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k, sort_keys(v)))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.into_iter().map(sort_keys).collect()),
        other => other,
    }
}
