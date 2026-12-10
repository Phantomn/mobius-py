//! tests/test_cli_usage_fmt.py 의 1:1 포팅.
mod common;

use mobius::cli::fmt_in;
use mobius::timeutil::local_fmt;

const NOW: f64 = 1_700_000_000.0;

fn hm(epoch: f64) -> String {
    local_fmt(epoch, "%H:%M")
}

#[test]
fn test_fmt_in() {
    assert_eq!(fmt_in(None, NOW), "-");
    assert_eq!(fmt_in(Some(NOW - 1.0), NOW), "-");
    let e = NOW + 90.0 * 60.0;
    assert_eq!(fmt_in(Some(e), NOW), format!("1시간 30분 후 ({})", hm(e)));
    let e = NOW + ((2 * 1440 + 3 * 60 + 59) * 60) as f64;
    assert!(fmt_in(Some(e), NOW).starts_with("2일 3시간 59분 후 ("));
}
