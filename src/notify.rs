//! 알림 — Linux 는 notify-send(있으면), macOS 는 osascript. 늘 stderr 에도 쓴다.
//!
//! 앱, CLI 간 IPC 는 Linux CLI 에선 불필요하므로 없애고, 사용자 통지만 남겼다.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::LazyLock;

static HAS_NOTIFY_SEND: LazyLock<bool> = LazyLock::new(|| {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("notify-send").is_file()))
});

pub fn notify(title: &str, body: &str) {
    let line = if body.is_empty() {
        format!("[mobius] {title}")
    } else {
        format!("[mobius] {title} — {body}")
    };
    let _ = writeln!(std::io::stderr(), "{line}");
    if cfg!(target_os = "macos") {
        // 제목과 본문은 인자로 넘긴다 — 스크립트 글에 끼워 넣으면 그 안의 따옴표가 명령이 된다.
        let _ = Command::new("/usr/bin/osascript")
            .args(["-e", "on run argv"])
            .args([
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
            ])
            .args(["-e", "end run", title, body])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else if *HAS_NOTIFY_SEND {
        let _ = Command::new("notify-send")
            .args([title, body])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}
