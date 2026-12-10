mod common;
use common::{creds_blob, write_live, TestEnv};
use mobius::claude_config::ClaudeConfigIO;

#[test]
fn helper_roundtrip_matches_conftest_shape() {
    let env = TestEnv::new();
    write_live(&env, "A", "a@example.com");
    let mut io = ClaudeConfigIO::new(env.env.clone());
    io.gap = std::time::Duration::ZERO;
    let snap = io.read_live_snapshot().unwrap().unwrap();
    assert_eq!(snap.credentials_blob, creds_blob("A"));
    assert_eq!(
        io.live_identity().unwrap(),
        Some(("a@example.com".into(), String::new()))
    );
}
