//! 시험 공용 헬퍼 — Python 판 tests/conftest.py 의 대응물.
//! 각 시험 파일은 `mod common;` 으로 쓴다. 쓰지 않는 헬퍼가 있어도 경고하지 않는다.
#![allow(dead_code)]

use mobius::env::MobiusEnvironment;
use serde_json::{json, Value};
use std::fs;
use std::ops::Deref;
use tempfile::TempDir;

/// 격리 홈. TempDir 이 살아 있는 동안만 경로가 유효하다 — 변수를 끝까지 들고 있을 것.
/// 프로세스 전역 환경변수는 건드리지 않는다(시험은 병렬 스레드로 돈다).
pub struct TestEnv {
    pub tmp: TempDir,
    pub env: MobiusEnvironment,
}

impl TestEnv {
    pub fn new() -> Self {
        // conftest._no_network 의 대응: 실제 HTTP 시도는 즉시 패닉한다.
        mobius::http::block_network();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        fs::create_dir_all(home.join(".claude")).expect("mkdir .claude");
        let env = MobiusEnvironment::with_home(home);
        Self { tmp, env }
    }
}

impl Default for TestEnv {
    fn default() -> Self {
        Self::new()
    }
}

impl Deref for TestEnv {
    type Target = MobiusEnvironment;
    fn deref(&self) -> &MobiusEnvironment {
        &self.env
    }
}

/// conftest.creds_blob — 같은 키 순서, 같은 기본값.
#[derive(Clone, Debug)]
pub struct Blob {
    pub tag: String,
    pub expires_ms: i64,
    pub refresh_token: Option<String>,
    pub rte_ms: Option<i64>,
    pub scopes: Vec<String>,
}

impl Blob {
    pub fn new(tag: &str) -> Self {
        Self {
            tag: tag.to_string(),
            expires_ms: 1_900_000_000_000,
            refresh_token: None,
            rte_ms: None,
            scopes: vec!["user:inference".into(), "user:profile".into()],
        }
    }
    pub fn expires_ms(mut self, v: i64) -> Self {
        self.expires_ms = v;
        self
    }
    pub fn refresh_token(mut self, v: &str) -> Self {
        self.refresh_token = Some(v.to_string());
        self
    }
    pub fn rte_ms(mut self, v: i64) -> Self {
        self.rte_ms = Some(v);
        self
    }
    pub fn build(&self) -> Vec<u8> {
        let rt = self
            .refresh_token
            .clone()
            .unwrap_or_else(|| format!("rt-{}", self.tag));
        let v = json!({
            "mcpOAuth": {"x": self.tag},
            "claudeAiOauth": {
                "accessToken": format!("at-{}", self.tag),
                "refreshToken": rt,
                "expiresAt": self.expires_ms,
                "refreshTokenExpiresAt": self.rte_ms.unwrap_or(self.expires_ms + 1_000_000),
                "scopes": self.scopes,
                "subscriptionType": "max",
            },
            "designOauth": {"y": self.tag},
        });
        serde_json::to_vec(&v).unwrap()
    }
}

/// conftest.creds_blob(tag) 와 같다.
pub fn creds_blob(tag: &str) -> Vec<u8> {
    Blob::new(tag).build()
}

/// conftest.write_live 의 키워드 인자들.
#[derive(Clone, Debug)]
pub struct Live {
    pub blob: Blob,
    pub email: String,
    pub org: String,
    pub tier_key: String,
    pub tier: String,
    pub org_uuid: Option<String>,
}

impl Live {
    pub fn new(tag: &str, email: &str) -> Self {
        Self {
            blob: Blob::new(tag),
            email: email.to_string(),
            org: "Org".into(),
            tier_key: "organizationRateLimitTier".into(),
            tier: "default_claude_max_20x".into(),
            org_uuid: None,
        }
    }
    pub fn org(mut self, v: &str) -> Self {
        self.org = v.to_string();
        self
    }
    pub fn tier(mut self, key: &str, v: &str) -> Self {
        self.tier_key = key.to_string();
        self.tier = v.to_string();
        self
    }
    pub fn org_uuid(mut self, v: &str) -> Self {
        self.org_uuid = Some(v.to_string());
        self
    }
    pub fn blob(mut self, b: Blob) -> Self {
        self.blob = b;
        self
    }
    /// ~/.claude/.credentials.json 과 ~/.claude.json({"oauthAccount": ..., "keep": "me"}) 을 쓴다.
    pub fn write(&self, env: &MobiusEnvironment) {
        fs::write(env.credentials_file(), self.blob.build()).unwrap();
        let mut acct = json!({"emailAddress": self.email, "organizationName": self.org});
        acct[&self.tier_key] = Value::String(self.tier.clone());
        if let Some(u) = &self.org_uuid {
            acct["organizationUuid"] = Value::String(u.clone());
        }
        fs::write(
            env.claude_json(),
            serde_json::to_vec(&json!({"oauthAccount": acct, "keep": "me"})).unwrap(),
        )
        .unwrap();
    }
}

/// conftest.write_live(env, tag=, email=) 의 가장 흔한 형태.
pub fn write_live(env: &MobiusEnvironment, tag: &str, email: &str) {
    Live::new(tag, email).write(env);
}
