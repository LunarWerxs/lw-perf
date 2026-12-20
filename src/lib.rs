//! Lightweight Lighthouse-style startup & runtime span profiler for Rust apps.
//!
//! Features:
//! - OS process metrics (RSS, peak RSS, private commit, CPU time, hardware cycles)
//! - Span tracing with `rss_delta_mb`, `cpu_ms`, `cycles`, and thread id (`tid`)
//! - Lighthouse-style 0–100 score, A+..F grade, and configurable budget audits
//! - Automatic regression detection against the median of prior sessions
//! - Perfetto / Chrome Trace JSON export (`https://ui.perfetto.dev`)
//! - Optional `sqlite` feature (`SqlitePerfStore` single-file database)
//! - Optional `tracy` feature (zero overhead when disabled)

pub mod os;
pub mod perfetto;
pub mod report;
pub mod span;
pub mod storage;

pub use os::{sample_os_metrics, OsMetrics};
pub use perfetto::export_perfetto_json;
pub use report::{
    build_lighthouse_report, detect_regressions, eval_audit_ms, latest_session_rows, score_audits,
    AuditRole, AuditSpec, RegressionAlert,
};
#[cfg(not(target_arch = "wasm32"))]
pub use span::flush_to_api_async;
pub use span::{
    elapsed_ms, flush_to_storage, init, mark, record_raw_span, role, session_id, snapshot_spans,
    span, take_unflushed_spans, PerfSpan, SpanGuard,
};
#[cfg(feature = "sqlite")]
pub use storage::SqlitePerfStore;
pub use storage::{PerfStorage, MAX_RETAINED_SESSIONS, SCHEMA_SQL};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn os_metrics_and_span_rss_delta() {
        init("test");
        let os = sample_os_metrics();
        #[cfg(windows)]
        assert!(os.rss_mb > 0.0, "expected positive RSS on Windows");
        let _ = os;

        let g = span("unit_test_span");
        std::thread::sleep(Duration::from_millis(5));
        g.finish("ok");

        let rows = take_unflushed_spans();
        assert!(rows
            .iter()
            .any(|r| r.span == "unit_test_span" && r.dur_ms >= 3.0 && r.tid > 0));
    }

    #[test]
    fn score_audits_grades_accurately() {
        let audits = vec![
            json!({ "status": "pass" }),
            json!({ "status": "pass" }),
            json!({ "status": "na" }),
        ];
        assert_eq!(score_audits(&audits), (100, "A+"));

        let mixed = vec![
            json!({ "status": "pass" }),
            json!({ "status": "warn" }),
            json!({ "status": "fail" }),
        ];
        let (s, g) = score_audits(&mixed);
        assert_eq!(s, 62);
        assert_eq!(g, "D");
    }

    #[test]
    fn detect_regressions_flags_slower_span() {
        let mk = |sid: &str, ts: i64, dur_ms: f64, rss_delta_mb: f64| PerfSpan {
            session_id: sid.to_string(),
            role: "service".to_string(),
            span: "boot".to_string(),
            t_ms: 0.0,
            dur_ms,
            rss_mb: 100.0,
            rss_delta_mb,
            cpu_ms: 10.0,
            cycles: 1000,
            tid: 1,
            detail: String::new(),
            ts,
        };
        let rows = vec![
            mk("s1", 100, 100.0, 5.0),
            mk("s2", 200, 102.0, 5.0),
            mk("s3", 300, 180.0, 6.0),
        ];
        let alerts = detect_regressions(&rows, "service");
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].span, "boot");
        assert!(alerts[0].pct_slower > 70.0);
    }

    #[test]
    fn perfetto_export_valid_json() {
        let spans = vec![
            PerfSpan {
                session_id: "svc-1".into(),
                role: "service".into(),
                span: "process_start".into(),
                t_ms: 0.0,
                dur_ms: 0.0,
                rss_mb: 10.0,
                rss_delta_mb: 0.0,
                cpu_ms: 0.0,
                cycles: 0,
                tid: 42,
                detail: "pid=123".into(),
                ts: 1000,
            },
            PerfSpan {
                session_id: "svc-1".into(),
                role: "service".into(),
                span: "api_bind".into(),
                t_ms: 1.5,
                dur_ms: 2.5,
                rss_mb: 12.0,
                rss_delta_mb: 2.0,
                cpu_ms: 1.0,
                cycles: 5000,
                tid: 42,
                detail: "127.0.0.1:17420".into(),
                ts: 1000,
            },
        ];
        let text = export_perfetto_json(&spans);
        let parsed: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
        let events = parsed["traceEvents"].as_array().expect("traceEvents array");
        assert!(events.iter().any(|e| e["ph"] == "X" && e["name"] == "api_bind"));
        assert!(events.iter().any(|e| e["ph"] == "i" && e["name"] == "process_start"));
        assert!(events.iter().any(|e| e["ph"] == "C" && e["name"] == "RSS (MB)"));
        assert!(events.iter().any(|e| e["ph"] == "M" && e["name"] == "process_name"));
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_store_roundtrip_and_pruning() {
        let tmp = std::env::temp_dir().join(format!("lw-perf-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let store = SqlitePerfStore::open(&tmp).expect("open sqlite store");

        for i in 0..30 {
            let row = PerfSpan {
                session_id: format!("sess-{i:02}"),
                role: "cli".into(),
                span: "step".into(),
                t_ms: 1.0,
                dur_ms: i as f64,
                rss_mb: 20.0,
                rss_delta_mb: 1.5,
                cpu_ms: 0.5,
                cycles: 100,
                tid: 7,
                detail: format!("run {i}"),
                ts: 1000 + i as i64,
            };
            store.record_spans(&[row]).expect("record span");
        }

        let recent = store.recent_spans(Some("cli"), 50).expect("recent spans");
        let unique_sessions: std::collections::BTreeSet<_> =
            recent.iter().map(|r| r.session_id.as_str()).collect();
        assert_eq!(unique_sessions.len(), MAX_RETAINED_SESSIONS);
        assert!(unique_sessions.contains("sess-29"));
        assert!(!unique_sessions.contains("sess-00"));

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn tid_is_positive_31bit() {
        init("test");
        mark("tid_check", "ok");
        let rows = snapshot_spans();
        assert!(!rows.is_empty());
        for r in rows {
            assert!(r.tid >= 1 && r.tid <= 0x7FFF_FFFF, "bad tid: {}", r.tid);
        }
    }

    #[test]
    fn record_raw_span_computes_deltas() {
        init("test");
        record_raw_span("raw_a", 0.0, 2.0, "first");
        record_raw_span("raw_b", 2.0, 3.0, "second");
        let rows = snapshot_spans();
        let a = rows.iter().find(|r| r.span == "raw_a").expect("raw_a");
        let b = rows.iter().find(|r| r.span == "raw_b").expect("raw_b");
        assert!(a.tid >= 1 && a.tid <= 0x7FFF_FFFF);
        assert!(b.tid >= 1 && b.tid <= 0x7FFF_FFFF);
        assert!(b.cpu_ms >= 0.0);
        // Cycles are per-phase deltas, never negative.
        let _ = b.cycles;
    }

    #[test]
    fn latest_session_prefers_multi_span_over_probe() {
        let mk = |sid: &str, ts: i64, span: &str| PerfSpan {
            session_id: sid.to_string(),
            role: "cli".to_string(),
            span: span.to_string(),
            t_ms: 0.0,
            dur_ms: 1.0,
            rss_mb: 10.0,
            rss_delta_mb: 0.0,
            cpu_ms: 0.0,
            cycles: 0,
            tid: 1,
            detail: String::new(),
            ts,
        };
        let rows = vec![
            mk("real-1", 100, "process_start"),
            mk("real-1", 100, "work"),
            mk("probe-2", 200, "process_start"),
        ];
        let (sid, picked) = latest_session_rows(&rows, "cli");
        assert_eq!(sid.as_deref(), Some("real-1"));
        assert_eq!(picked.len(), 2);
    }

    #[test]
    fn detect_regressions_ignores_zero_rss_baseline_migration() {
        let mk = |sid: &str, ts: i64, dur_ms: f64, rss_delta_mb: f64| PerfSpan {
            session_id: sid.to_string(),
            role: "service".to_string(),
            span: "prewarm".to_string(),
            t_ms: 0.0,
            dur_ms,
            rss_mb: 100.0,
            rss_delta_mb,
            cpu_ms: 10.0,
            cycles: 1000,
            tid: 1,
            detail: String::new(),
            ts,
        };
        let rows = vec![
            mk("old-1", 100, 100.0, 0.0),
            mk("old-2", 200, 100.0, 0.0),
            mk("new-3", 300, 105.0, 200.0),
        ];
        let alerts = detect_regressions(&rows, "service");
        assert!(alerts.is_empty(), "expected no RSS migration false positive: {alerts:?}");
    }
}
