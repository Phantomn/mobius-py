//! ~/.claude/projects/**/*.jsonl 을 주기 스캔해 "새로 추가된" rate-limit 이벤트만 돌려준다.
//!
//! SessionLogWatcher.swift 포팅. 네트워크 요청 없음. 첫 스캔에서는 기존 내용을 파싱하지 않고 오프셋만
//! 기록한다(과거 이벤트로 오탐 방지). 쓰기 도중인 부분 라인은 다음 스캔까지 대기.
//!
//! Python 판과 다른 점: 새로 나타난 큰 파일을 통째로 메모리에 올리지 않고 64KB 버퍼로 한 줄씩
//! 읽는다(Python 판은 데몬 RSS 최고치가 592MB 까지 올랐다 — 이 경로가 원인 후보).

use crate::env::MobiusEnvironment;
use crate::ratelimit_parser::{self, RateLimitHit};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const CHUNK: u64 = 64 * 1024;
/// 한 줄을 메모리에 담는 상한. 한도 이벤트와 턴 시작 라인은 이보다 훨씬 작다. 넘는 줄(수 MB 짜리 도구
/// 결과 등)은 개행까지 흘려보내기만 한다 — 줄 하나 때문에 RSS 가 줄 길이만큼 오르지 않게.
const MAX_LINE: usize = 16 * 1024 * 1024;

pub struct SessionLogWatcher {
    env: MobiusEnvironment,
    pub recent_window: f64,
    offsets: HashMap<String, u64>,
    /// 파일별 "마지막으로 본 턴 시작 시각" — hit 의 귀속 좌표(ratelimit_parser::turn_start_at).
    /// 스캔은 append 만 읽으므로 이 값을 스캔 사이에 이어 들어야 한다. 프라이밍으로 건너뛴 구간의
    /// 턴은 복원되지 않는다(None) — 그건 데몬이 usage 검증으로 넘긴다.
    turn_start: HashMap<String, f64>,
    primed: bool,
}

impl SessionLogWatcher {
    pub fn new(env: MobiusEnvironment) -> Self {
        Self {
            env,
            recent_window: 600.0,
            offsets: HashMap::new(),
            turn_start: HashMap::new(),
            primed: false,
        }
    }

    pub fn scan(&mut self, now: f64) -> Vec<RateLimitHit> {
        let mut hits = Vec::new();
        let mut stack = vec![self.env.projects_dir()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            for entry in rd.flatten() {
                let Ok(ft) = entry.file_type() else { continue };
                if ft.is_dir() {
                    stack.push(entry.path());
                } else if entry.file_name().as_encoded_bytes().ends_with(b".jsonl") {
                    self.scan_file(&entry.path(), now, &mut hits);
                }
            }
        }
        self.primed = true;
        hits
    }

    fn scan_file(&mut self, path: &Path, now: f64, hits: &mut Vec<RateLimitHit>) {
        let Ok(md) = fs::metadata(path) else { return };
        let key = path.to_string_lossy().into_owned();
        let seen = self.offsets.contains_key(&key);
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0.0, |d| d.as_secs_f64());
        // 최근 수정됐거나 아직 본 적 없는 파일만 본다.
        if !(mtime > now - self.recent_window || !seen) {
            return;
        }
        let Ok(mut f) = File::open(path) else { return };
        let Ok(end) = f.seek(SeekFrom::End(0)) else {
            return;
        };
        let start = self.offsets.get(&key).copied().unwrap_or(0);
        if start > end {
            // 파일이 잘렸으면(로테이션) 기준점만 리셋
            self.offsets.insert(key, end);
            return;
        }
        if start >= end {
            return; // 새 내용 없음
        }
        if !self.primed {
            // 첫 스캔: 파싱 없이 오프셋만 — 마지막 개행까지만 전진(부분 라인 남김)
            let off = offset_after_last_newline(&mut f, start, end);
            self.offsets.insert(key, off.unwrap_or(start));
            return;
        }
        if f.seek(SeekFrom::Start(start)).is_err() {
            return;
        }
        let mut reader = BufReader::with_capacity(CHUNK as usize, f.take(end - start));
        let (mut consumed, mut buf) = (0u64, Vec::new());
        while let Ok((n, complete, oversize)) = read_line_capped(&mut reader, &mut buf) {
            if n == 0 || !complete {
                break; // 끝이거나 쓰기 도중인 부분 라인 — 다음 스캔까지 대기
            }
            consumed += n;
            if oversize {
                continue; // 한도 이벤트가 MAX_LINE 을 넘을 수 없다 — 버퍼에 쌓지 않고 건너뛴다
            }
            // UTF-8 이 깨진 줄은 그 줄만 건너뛴다(Python 판은 구간 전체를 버렸다).
            let Ok(line) = std::str::from_utf8(&buf[..buf.len() - 1]) else {
                continue;
            };
            if line.is_empty() || !ratelimit_parser::may_matter(line) {
                continue;
            }
            let (hit, turn_start) = ratelimit_parser::scan_line(line, now);
            if let Some(mut h) = hit {
                h.bound_at = self.binding_lower_bound(&key);
                hits.push(h);
            }
            if let Some(t) = turn_start {
                self.turn_start.insert(key.clone(), t);
            }
        }
        if consumed > 0 {
            self.offsets.insert(key, start + consumed);
        }
    }

    /// 이 파일의 hit 이 자격증명에 묶였을 수 있는 **가장 이른** 시각.
    ///
    /// ★ 서브에이전트(`.../<sessionId>/subagents/**.jsonl`)는 부모와 **같은 CLI 프로세스**라
    ///   자격증명이 부모 턴에 묶인다. 자기 파일의 프롬프트 라인을 쓰면 좌표가 늦게 잡히는데(실측
    ///   2026-08-22: 부모 턴 시작과 p50 **21분**), **늦은 좌표 = 새 계정 = 이슈 #19 와 같은 방향의
    ///   오귀인**이다. 그래서 부모 세션 파일의 턴 시작까지 넓혀 둘 중 이른 쪽을 쓴다.
    ///   부모 쪽을 모르면 None — 추측하지 않고 usage 검증으로 넘긴다.
    fn binding_lower_bound(&self, path: &str) -> Option<f64> {
        let own = self.turn_start.get(path).copied();
        let Some(parent) = parent_session_path(path) else {
            return own;
        };
        match (own, self.turn_start.get(&parent).copied()) {
            (Some(o), Some(t)) => Some(o.min(t)), // 구간의 한쪽을 모르면 구간이 성립하지 않는다
            _ => None,
        }
    }
}

/// 한 줄을 읽는다(개행 포함). 반환: (소비한 바이트, 개행으로 끝났는가, MAX_LINE 초과로 버렸는가).
/// 초과한 줄은 buf 를 비우고 개행까지 읽어 넘긴다.
fn read_line_capped<R: BufRead>(
    r: &mut R,
    buf: &mut Vec<u8>,
) -> std::io::Result<(u64, bool, bool)> {
    buf.clear();
    let (mut total, mut oversize) = (0u64, false);
    loop {
        let chunk = r.fill_buf()?;
        if chunk.is_empty() {
            return Ok((total, false, oversize));
        }
        let (take, found) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        if !oversize {
            if buf.len() + take > MAX_LINE {
                oversize = true;
                buf.clear();
                buf.shrink_to_fit();
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        r.consume(take);
        total += take as u64;
        if found {
            return Ok((total, true, oversize));
        }
    }
}

/// 서브에이전트 로그면 부모 세션 파일 경로, 아니면 None.
/// `<proj>/<sessionId>/subagents/[...]/agent-*.jsonl` → `<proj>/<sessionId>.jsonl`.
/// 중첩(workflows/)도 **첫** subagents 를 기준으로 잘라 같은 부모를 가리킨다.
pub fn parent_session_path(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let idx = parts.iter().position(|p| *p == "subagents")?;
    if idx == 0 {
        return None;
    }
    Some(parts[..idx].join("/") + ".jsonl")
}

/// [start, end) 구간에서 마지막 개행 다음 오프셋. 큰 파일 대비 뒤에서부터 청크 역방향.
fn offset_after_last_newline(f: &mut File, start: u64, end: u64) -> Option<u64> {
    let mut high = end;
    let mut chunk = Vec::new();
    while high > start {
        let low = if high > start + CHUNK {
            high - CHUNK
        } else {
            start
        };
        f.seek(SeekFrom::Start(low)).ok()?;
        chunk.resize((high - low) as usize, 0);
        f.read_exact(&mut chunk).ok()?;
        if let Some(idx) = chunk.iter().rposition(|b| *b == b'\n') {
            return Some(low + idx as u64 + 1);
        }
        high = low;
    }
    None
}
