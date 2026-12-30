//! 모든 파일 경로의 단일 출처 (MobiusEnvironment.swift 포팅).
//!
//! 테스트와 격리 실행은 MOBIUS_HOME 환경변수로 홈을 재지정한다. MOBIUS_HOME 이 설정되면
//! 앱 데이터(accounts.json, secrets/)도 그 홈 아래로 따라가 완전 격리된다.

use crate::keychain::Keychain;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct MobiusEnvironment {
    pub home: PathBuf,
    // 환경변수를 매번 읽지 않고 생성 시점에 굳힌다 — 시험이 프로세스 전역 env 를 건드리지 않게.
    data_root: PathBuf,
    /// macOS 의 claude 는 토큰을 로그인 키체인에 둔다. 격리 홈과 Linux 는 None(자격증명 파일).
    pub keychain: Option<Keychain>,
}

impl MobiusEnvironment {
    /// 격리 홈(시험, MOBIUS_HOME) — 앱 데이터는 항상 <home>/.local/share 아래다.
    pub fn with_home(home: impl Into<PathBuf>) -> Self {
        let home = home.into();
        let data_root = home.join(".local").join("share");
        Self {
            home,
            data_root,
            keychain: None,
        }
    }

    pub fn live() -> Self {
        if let Some(h) = std::env::var_os("MOBIUS_HOME").filter(|v| !v.is_empty()) {
            return Self::with_home(PathBuf::from(h));
        }
        #[allow(deprecated)]
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let data_root = match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            Some(x) => PathBuf::from(x),
            None => home.join(".local").join("share"),
        };
        Self {
            home,
            data_root,
            keychain: cfg!(target_os = "macos").then(Keychain::claude),
        }
    }

    pub fn claude_dir(&self) -> PathBuf {
        self.home.join(".claude")
    }

    /// ~/.claude.json — oauthAccount(이메일/조직 메타)가 여기 있다.
    pub fn claude_json(&self) -> PathBuf {
        self.home.join(".claude.json")
    }

    /// ~/.claude/.credentials.json (0600) — Linux 는 이 파일이 토큰의 진실의 원천. macOS 는 키체인이 비었을 때의 폴백.
    pub fn credentials_file(&self) -> PathBuf {
        self.claude_dir().join(".credentials.json")
    }

    pub fn projects_dir(&self) -> PathBuf {
        self.claude_dir().join("projects")
    }

    pub fn app_data_dir(&self) -> PathBuf {
        self.data_root.join("mobius")
    }

    pub fn accounts_file(&self) -> PathBuf {
        self.app_data_dir().join("accounts.json")
    }

    /// 계정별 자격증명 스냅샷 보관소(0700).
    pub fn secrets_dir(&self) -> PathBuf {
        self.app_data_dir().join("secrets")
    }

    pub fn secret_file(&self, account_id: &str) -> PathBuf {
        self.secrets_dir().join(format!("{account_id}.json"))
    }

    pub fn codex_auth_file(&self) -> PathBuf {
        codex_auth_file(&self.home)
    }
}

pub fn codex_auth_file(home: &Path) -> PathBuf {
    home.join(".codex").join("auth.json")
}
