//! Lightweight span recorder, RAII guard, optional Tracy hook, and loopback flush helper.

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::os::{round2, sample_os_metrics};
use crate::storage::PerfStorage;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerfSpan {
    pub session_id: String,
    pub role: String,
    pub span: String,
    pub t_ms: f64,
    pub dur_ms: f64,
    pub rss_mb: f64,
    #[serde(default)]
    pub rss_delta_mb: f64,
    pub cpu_ms: f64,
    pub cycles: u64,
    #[serde(default)]
    pub tid: u64,
    pub detail: String,
    pub ts: i64,
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn unix_now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn current_tid() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::thread::current().id().hash(&mut hasher);
    (hasher.finish() & 0x7FFF_FFFF).max(1)
}

struct PerfRecorder {
    role: &'static str,
    session_id: String,
    start: Instant,
    spans: Mutex<Vec<PerfSpan>>,
    flushed_idx: Mutex<usize>,
    last_raw_os: Mutex<crate::os::OsMetrics>,
}

static RECORDER: OnceLock<PerfRecorder> = OnceLock::new();

pub fn init(role: &'static str) {
    let _ = RECORDER.get_or_init(|| {
        let sid = format!("{role}-{}-{}", unix_now_ms(), std::process::id());
        let os = sample_os_metrics();
        PerfRecorder {
            role,
            session_id: sid.clone(),
            start: Instant::now(),
            spans: Mutex::new(vec![PerfSpan {
                session_id: sid,
                role: role.to_string(),
                span: "process_start".to_string(),
                t_ms: 0.0,
                dur_ms: 0.0,
                rss_mb: os.rss_mb,
                rss_delta_mb: 0.0,
                cpu_ms: 0.0,
                cycles: 0,
                tid: current_tid(),
                detail: format!("pid={}", std::process::id()),
                ts: unix_now_secs(),
            }]),
            flushed_idx: Mutex::new(0),
            last_raw_os: Mutex::new(os),
        }
    });
}

fn recorder() -> &'static PerfRecorder {
    RECORDER.get_or_init(|| {
        let sid = format!("unknown-{}-{}", unix_now_ms(), std::process::id());
        let os = sample_os_metrics();
        PerfRecorder {
            role: "unknown",
            session_id: sid,
            start: Instant::now(),
            spans: Mutex::new(Vec::new()),
            flushed_idx: Mutex::new(0),
            last_raw_os: Mutex::new(os),
        }
    })
}

pub fn session_id() -> String {
    recorder().session_id.clone()
}

pub fn role() -> &'static str {
    recorder().role
}

pub fn elapsed_ms() -> f64 {
    round2(recorder().start.elapsed().as_secs_f64() * 1000.0)
}

pub fn mark(span_name: &str, detail: impl Into<String>) {
    let rec = recorder();
    let os = sample_os_metrics();
    let row = PerfSpan {
        session_id: rec.session_id.clone(),
        role: rec.role.to_string(),
        span: span_name.to_string(),
        t_ms: round2(rec.start.elapsed().as_secs_f64() * 1000.0),
        dur_ms: 0.0,
        rss_mb: os.rss_mb,
        rss_delta_mb: 0.0,
        cpu_ms: 0.0,
        cycles: 0,
        tid: current_tid(),
        detail: detail.into(),
        ts: unix_now_secs(),
    };
    if let Ok(mut g) = rec.spans.lock() {
        g.push(row);
    }
}

/// Record a pre-measured span (for bridging existing timers like `StartupTimer`).
pub fn record_raw_span(span_name: &str, t_ms: f64, dur_ms: f64, detail: impl Into<String>) {
    let rec = recorder();
    let os = sample_os_metrics();
    let (rss_delta_mb, cpu_ms, cycles) = if let Ok(mut prev) = rec.last_raw_os.lock() {
        let rd = round2(os.rss_mb - prev.rss_mb);
        let cm = round2((os.total_cpu_ms() - prev.total_cpu_ms()).max(0.0));
        let cy = os.cycles.saturating_sub(prev.cycles);
        *prev = os;
        (rd, cm, cy)
    } else {
        (0.0, 0.0, 0)
    };
    let row = PerfSpan {
        session_id: rec.session_id.clone(),
        role: rec.role.to_string(),
        span: span_name.to_string(),
        t_ms: round2(t_ms),
        dur_ms: round2(dur_ms),
        rss_mb: os.rss_mb,
        rss_delta_mb,
        cpu_ms,
        cycles,
        tid: current_tid(),
        detail: detail.into(),
        ts: unix_now_secs(),
    };
    if let Ok(mut g) = rec.spans.lock() {
        g.push(row);
    }
}

pub struct SpanGuard {
    name: &'static str,
    t_ms: f64,
    start_inst: Instant,
    start_rss_mb: f64,
    start_cpu_ms: f64,
    start_cycles: u64,
    tid: u64,
    finished: bool,
    #[cfg(feature = "tracy")]
    _tracy: Option<tracy_client::Span>,
}

impl SpanGuard {
    pub fn finish(mut self, detail: impl Into<String>) {
        self.record(detail.into());
        self.finished = true;
    }

    fn record(&self, detail: String) {
        let rec = recorder();
        let dur_ms = round2(self.start_inst.elapsed().as_secs_f64() * 1000.0);
        let os = sample_os_metrics();
        let rss_delta_mb = round2(os.rss_mb - self.start_rss_mb);
        let cpu_ms = round2((os.total_cpu_ms() - self.start_cpu_ms).max(0.0));
        let cycles = os.cycles.saturating_sub(self.start_cycles);
        let row = PerfSpan {
            session_id: rec.session_id.clone(),
            role: rec.role.to_string(),
            span: self.name.to_string(),
            t_ms: self.t_ms,
            dur_ms,
            rss_mb: os.rss_mb,
            rss_delta_mb,
            cpu_ms,
            cycles,
            tid: self.tid,
            detail,
            ts: unix_now_secs(),
        };
        if let Ok(mut g) = rec.spans.lock() {
            g.push(row);
        }
    }
}

impl Drop for SpanGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.record(String::new());
        }
    }
}

pub fn span(name: &'static str) -> SpanGuard {
    let os = sample_os_metrics();
    #[cfg(feature = "tracy")]
    let _tracy =
        tracy_client::Client::running().map(|c| c.span_alloc(Some(name), "", file!(), line!(), 0));
    SpanGuard {
        name,
        t_ms: elapsed_ms(),
        start_inst: Instant::now(),
        start_rss_mb: os.rss_mb,
        start_cpu_ms: os.total_cpu_ms(),
        start_cycles: os.cycles,
        tid: current_tid(),
        finished: false,
        #[cfg(feature = "tracy")]
        _tracy,
    }
}

pub fn take_unflushed_spans() -> Vec<PerfSpan> {
    let rec = recorder();
    let Ok(g) = rec.spans.lock() else {
        return Vec::new();
    };
    let Ok(mut idx) = rec.flushed_idx.lock() else {
        return Vec::new();
    };
    if *idx >= g.len() {
        return Vec::new();
    }
    let slice = g[*idx..].to_vec();
    *idx = g.len();
    slice
}

pub fn snapshot_spans() -> Vec<PerfSpan> {
    recorder()
        .spans
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn flush_to_storage(store: &dyn PerfStorage) -> Result<usize, String> {
    let rows = take_unflushed_spans();
    if rows.is_empty() {
        return Ok(0);
    }
    let n = rows.len();
    store.record_spans(&rows)?;
    Ok(n)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn flush_to_api_async(port: u16, path: &'static str) {
    let rows = take_unflushed_spans();
    if rows.is_empty() {
        return;
    }
    let payload = json!({
        "session_id": session_id(),
        "role": role(),
        "spans": rows.into_iter().map(|r| json!({
            "span": r.span,
            "t_ms": r.t_ms,
            "dur_ms": r.dur_ms,
            "rss_mb": r.rss_mb,
            "rss_delta_mb": r.rss_delta_mb,
            "cpu_ms": r.cpu_ms,
            "cycles": r.cycles,
            "tid": r.tid,
            "detail": r.detail,
        })).collect::<Vec<_>>(),
    })
    .to_string();

    let _ = std::thread::Builder::new()
        .name("lw-perf-flush".into())
        .spawn(move || {
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) {
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let req = format!(
                    "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(req.as_bytes());
            }
        });
}
