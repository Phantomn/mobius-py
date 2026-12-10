//! tests/test_fallback_check.py 의 1:1 이식.
//! Python 의 FakeRefresher 는 refresh() 를 직접 가로채지만, Rust 판의 주입 지점은 전송 계층이다
//! (OAuthTokenRefresher::with_transport). 같은 결과를 내는 HTTP 응답으로 대신한다:
//!   result=tokens -> 200 JSON, InvalidGrant -> 400 {"error":"invalid_grant"}, Transient -> 503.

mod common;

use common::{Blob, TestEnv};
use mobius::fallback_check::{FallbackAuthChecker, FallbackCheckResult as R};
use mobius::models::CredentialsSnapshot;
use mobius::store::AccountStore;
use mobius::token_refresher::OAuthTokenRefresher;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const NOW: f64 = 1_700_000_000.0;

fn snap(email: &str, blob: Blob) -> CredentialsSnapshot {
    CredentialsSnapshot {
        credentials_blob: blob.build(),
        oauth_account: Some(json!({"emailAddress": email})),
    }
}

fn snap_a(email: &str) -> CredentialsSnapshot {
    snap(email, Blob::new("A"))
}

/// FakeRefresher 대응: 응답을 고정하고 호출 횟수를 센다.
fn fake(status: u16, body: Value) -> (OAuthTokenRefresher, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let body = serde_json::to_vec(&body).unwrap();
    let r = OAuthTokenRefresher::with_transport(Box::new(move |_req| {
        c.fetch_add(1, Ordering::SeqCst);
        Ok((status, body.clone()))
    }));
    (r, calls)
}

/// FakeRefresher() 기본값(호출되면 안 되는 시험용) — 호출 횟수만 센다.
fn idle() -> (OAuthTokenRefresher, Arc<AtomicUsize>) {
    fake(503, json!({}))
}

fn store_with(
    env: &TestEnv,
    snaps: Vec<(&str, CredentialsSnapshot)>,
) -> (AccountStore, HashMap<String, String>) {
    let mut store = AccountStore::new(env.env.clone()).unwrap();
    let mut ids = HashMap::new();
    for (email, s) in snaps {
        let p = store
            .upsert_profile(email.split('@').next().unwrap(), &s)
            .unwrap();
        ids.insert(email.to_string(), p.id);
    }
    (store, ids)
}

fn needs_reauth(store: &AccountStore, id: &str) -> bool {
    store
        .file
        .accounts
        .iter()
        .find(|a| a.id == id)
        .unwrap()
        .needs_reauth
}

#[test]
fn not_fallback_for_active() {
    let env = TestEnv::new();
    let (mut store, ids) = store_with(&env, vec![("a@x", snap_a("a@x"))]);
    let (r, _) = idle();
    let chk = FallbackAuthChecker::new(r);
    assert_eq!(
        chk.check(&mut store, &ids["a@x"], Some(&ids["a@x"]), NOW, true)
            .unwrap(),
        R::NotFallback
    );
}

#[test]
fn no_refresh_token_marks_reauth() {
    let env = TestEnv::new();
    let (mut store, ids) = store_with(
        &env,
        vec![
            ("a@x", snap_a("a@x")),
            ("b@x", snap("b@x", Blob::new("B").refresh_token(""))),
        ],
    );
    let (r, _) = idle();
    let chk = FallbackAuthChecker::new(r);
    assert_eq!(
        chk.check(&mut store, &ids["b@x"], Some(&ids["a@x"]), NOW, true)
            .unwrap(),
        R::NoRefreshToken
    );
    store.reload();
    assert!(needs_reauth(&store, &ids["b@x"]));
}

#[test]
fn locally_dead() {
    let env = TestEnv::new();
    let dead = snap(
        "b@x",
        Blob::new("B").rte_ms(((NOW - 100.0) * 1000.0) as i64),
    );
    let (mut store, ids) = store_with(&env, vec![("a@x", snap_a("a@x")), ("b@x", dead)]);
    let (r, _) = idle();
    let chk = FallbackAuthChecker::new(r);
    assert_eq!(
        chk.check(&mut store, &ids["b@x"], Some(&ids["a@x"]), NOW, true)
            .unwrap(),
        R::LocallyDead
    );
}

#[test]
fn refreshed_alive_stores_rotation() {
    let env = TestEnv::new();
    let (mut store, ids) = store_with(
        &env,
        vec![("a@x", snap_a("a@x")), ("b@x", snap("b@x", Blob::new("B")))],
    );
    // RefreshedTokens(access_token="NEW", refresh_token="ROT", ...) 에 해당하는 200 응답.
    let (r, _) = fake(
        200,
        json!({"access_token": "NEW", "refresh_token": "ROT", "expires_in": 3600,
               "refresh_token_expires_in": 99999, "scope": "s"}),
    );
    let chk = FallbackAuthChecker::new(r);
    assert_eq!(
        chk.check(&mut store, &ids["b@x"], Some(&ids["a@x"]), NOW, true)
            .unwrap(),
        R::RefreshedAlive
    );
    let saved: Value =
        serde_json::from_slice(&store.secret(&ids["b@x"]).unwrap().unwrap().credentials_blob)
            .unwrap();
    assert_eq!(saved["claudeAiOauth"]["accessToken"], "NEW");
    assert_eq!(saved["claudeAiOauth"]["refreshToken"], "ROT");
}

#[test]
fn dead_on_invalid_grant() {
    let env = TestEnv::new();
    let (mut store, ids) = store_with(
        &env,
        vec![("a@x", snap_a("a@x")), ("b@x", snap("b@x", Blob::new("B")))],
    );
    let (r, _) = fake(400, json!({"error": "invalid_grant"}));
    let chk = FallbackAuthChecker::new(r);
    assert_eq!(
        chk.check(&mut store, &ids["b@x"], Some(&ids["a@x"]), NOW, true)
            .unwrap(),
        R::Dead
    );
}

#[test]
fn transient_does_not_mark() {
    let env = TestEnv::new();
    let (mut store, ids) = store_with(
        &env,
        vec![("a@x", snap_a("a@x")), ("b@x", snap("b@x", Blob::new("B")))],
    );
    let (r, _) = fake(503, json!({}));
    let chk = FallbackAuthChecker::new(r);
    assert_eq!(
        chk.check(&mut store, &ids["b@x"], Some(&ids["a@x"]), NOW, true)
            .unwrap(),
        R::Transient
    );
    store.reload();
    assert!(!needs_reauth(&store, &ids["b@x"]));
}

#[test]
fn allow_network_false_local_only() {
    let env = TestEnv::new();
    let (mut store, ids) = store_with(
        &env,
        vec![("a@x", snap_a("a@x")), ("b@x", snap("b@x", Blob::new("B")))],
    );
    let (r, calls) = idle();
    let chk = FallbackAuthChecker::new(r);
    assert_eq!(
        chk.check(&mut store, &ids["b@x"], Some(&ids["a@x"]), NOW, false)
            .unwrap(),
        R::Transient
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0); // 네트워크 호출 없음
}
