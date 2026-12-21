//! 블로킹 HTTP 한 겹 — 전송 계층 주입을 위한 응답 형태 (상태 코드, 본문).
//!
//! 4xx/5xx 도 오류가 아니라 응답으로 돌려준다(Python 판의 HTTPError 처리와 같다). 연결, 타임아웃, TLS 실패만
//! Error::Network 다.

use crate::error::{Error, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static BLOCKED: AtomicBool = AtomicBool::new(false);

/// 시험 하네스용 — 켜면 이후 실제 HTTP 시도가 즉시 **패닉**한다.
///
/// ★ Err 가 아니라 패닉인 이유: 호출부 대부분이 전송 오류를 삼킨다(데몬은 조회 실패를 "판정 보류"로
///   접는다). Err 로 막으면 "네트워크로 나갔다"가 아니라 "전환이 안 됨" 같은 엉뚱한 증상으로 보여
///   원인을 우회로로 찾게 된다(Python 판 conftest 에서 실제로 밟았다).
pub fn block_network() {
    BLOCKED.store(true, Ordering::Relaxed);
}

fn guard(url: &str) {
    assert!(
        !BLOCKED.load(Ordering::Relaxed),
        "테스트가 실제 네트워크를 시도했다 — transport 를 주입할 것: {url}"
    );
}

pub type Response = (u16, Vec<u8>);

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(timeout))
            .build(),
    )
}

fn net(e: impl std::fmt::Display) -> Error {
    Error::Network(e.to_string())
}

pub fn get(url: &str, headers: &[(&str, &str)], timeout: Duration) -> Result<Response> {
    guard(url);
    let mut req = agent(timeout).get(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req.call().map_err(net)?;
    let status = resp.status().as_u16();
    Ok((status, resp.body_mut().read_to_vec().map_err(net)?))
}

/// (상태, 응답 헤더, 본문). 헤더 이름은 소문자.
pub type FullResponse = (u16, Vec<(String, String)>, Vec<u8>);

/// 응답 헤더까지 돌려주는 POST — setup-token 의 사용률은 헤더로만 온다.
pub fn post_with_headers(
    url: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
) -> Result<FullResponse> {
    guard(url);
    let mut req = agent(timeout).post(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req.send(body).map_err(net)?;
    let status = resp.status().as_u16();
    let hdrs = resp
        .headers()
        .iter()
        .filter_map(|(k, v)| {
            Some((
                k.as_str().to_ascii_lowercase(),
                v.to_str().ok()?.to_string(),
            ))
        })
        .collect();
    Ok((status, hdrs, resp.body_mut().read_to_vec().map_err(net)?))
}

pub fn post(
    url: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
) -> Result<Response> {
    guard(url);
    let mut req = agent(timeout).post(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req.send(body).map_err(net)?;
    let status = resp.status().as_u16();
    Ok((status, resp.body_mut().read_to_vec().map_err(net)?))
}
