//! 알림 — notify-send(있으면) + stderr. macOS 의 DistributedNotificationCenter 대체.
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
    if *HAS_NOTIFY_SEND {
        let _ = Command::new("notify-send")
            .args([title, body])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}
